//! Exact-byte backups for the explicitly owned local build state.
//! No filesystem atomicity, external-script rollback or concurrent-writer guarantee.
use crate::attempt::DestinationClaim;
use anyhow::Context;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) struct BuildState {
    backup: tempfile::TempDir,
    entries: Vec<(PathBuf, Option<PathBuf>)>,
    claims: Vec<DestinationClaim>,
}

impl BuildState {
    pub(crate) fn capture(caches: &[PathBuf], paths: &[PathBuf]) -> anyhow::Result<Self> {
        Self::capture_with_claims(caches, paths, &[], || Ok(Vec::new()))
    }

    /// Capture destination contents while retaining exclusive ownership through recovery.
    pub(crate) fn capture_with_claims(
        caches: &[PathBuf],
        paths: &[PathBuf],
        source_paths: &[crate::source::SourcePaths<'_>],
        acquire_claims: impl FnOnce() -> anyhow::Result<Vec<DestinationClaim>>,
    ) -> anyhow::Result<Self> {
        // Disposable project cache is not a safe location for recovery bytes.
        let system_temp = fs::canonicalize(std::env::temp_dir())
            .context("Cannot resolve system temporary directory")?;
        let backup = crate::path_safety::private_directory(&system_temp, "proj-build-recovery-")?;
        let recovery =
            fs::canonicalize(backup.path()).context("Cannot resolve private recovery storage")?;
        let caches = caches
            .iter()
            .map(|path| crate::path_safety::resolve_path(path, true))
            .collect::<anyhow::Result<Vec<_>>>()?;
        for cache in &caches {
            if recovery_paths_overlap(cache, &recovery)? {
                anyhow::bail!("Private recovery storage overlaps disposable project cache");
            }
        }
        let roots = recovery_roots(&caches, paths, &recovery, source_paths)?;
        // Validate the originally absent parents against caches before claims
        // create a store. Then capture only while the store claims are live.
        let claims = acquire_claims()?;
        let roots = if claims.is_empty() {
            roots
        } else {
            // Parent creation may narrow the actual recovery paths. Never
            // restore a shared ancestor of a store whose claim we hold.
            recovery_roots(&caches, paths, &recovery, source_paths)?
        };
        let mut state = Self {
            backup,
            entries: Vec::new(),
            claims,
        };
        for target in roots {
            for claim in &state.claims {
                let store = claim
                    .attempt()
                    .claim_path()
                    .ancestors()
                    .nth(2)
                    .context("Missing claimed CAS store")?;
                anyhow::ensure!(
                    !store.starts_with(&target) || store == target,
                    "Preview recovery would replace an ancestor of a claimed CAS store"
                );
            }
            let saved = state.backup.path().join(state.entries.len().to_string());
            let original = match fs::symlink_metadata(&target) {
                Ok(_) => {
                    copy_exact(&target, &saved, &state.claims)?;
                    Some(saved)
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("Cannot inspect managed state {}", target.display())
                    });
                }
            };
            state.entries.push((target, original));
        }
        Ok(state)
    }

    /// Remove the private recovery copy, including read-only directories.
    /// Only discard it after successful recovery or when rollback is no longer possible.
    pub(crate) fn discard(self) -> anyhow::Result<()> {
        crate::fs_utils::close_owned_staging(self.backup)
    }

    /// Restore all entries even if one fails. Keep recovery bytes and both diagnostics.
    pub(crate) fn restore(self, primary: anyhow::Error) -> anyhow::Error {
        self.restore_result(Err(primary))
            .expect_err("A primary failure remains a failure")
    }

    /// On early native-check failure, keep entries with the original bytes and modes in place.
    /// An unreadable or changed entry still goes through the normal recovery path.
    pub(crate) fn restore_changed(
        mut self,
        primary: anyhow::Error,
        unlinked_paths: &[PathBuf],
    ) -> anyhow::Error {
        let retained_claims: Vec<_> = self
            .claims
            .iter()
            .map(DestinationClaim::attempt)
            .filter(|attempt| attempt.owns_claim())
            .map(crate::attempt::Attempt::claim_path)
            .collect();
        self.entries.retain(|(target, saved)| {
            if crate::path_safety::resolve_path(target, true).is_err() {
                return true;
            }
            let matches = match saved {
                Some(saved) => crate::fs_utils::same_managed_tree(
                    target,
                    saved,
                    unlinked_paths,
                    &retained_claims,
                ),
                None => match fs::symlink_metadata(target) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
                    result => result.map(|_| false),
                },
            };
            !matches.unwrap_or(false)
        });
        self.restore(primary)
    }

    /// Previews restore captured state after success as well as failure.
    pub(crate) fn restore_result(self, result: anyhow::Result<()>) -> anyhow::Result<()> {
        let mut failures = Vec::new();
        for (target, saved) in &self.entries {
            if let Err(error) = restore_entry(target, saved.as_deref(), &self.claims) {
                failures.push(format!("{}: {error:#}", target.display()));
            }
        }
        if failures.is_empty() {
            match (result, self.discard()) {
                (Err(primary), Err(cleanup)) => {
                    Err(primary
                        .context(format!("Recovery backup cleanup also failed: {cleanup:#}")))
                }
                (Err(primary), _) => Err(primary),
                (Ok(()), cleanup) => cleanup,
            }
        } else {
            let diagnostic = if self.backup.path().is_dir() {
                let retained = self.backup.keep();
                format!(
                    "Managed-state restoration also failed: {}; recovery backup retained at {}",
                    failures.join("; "),
                    retained.display()
                )
            } else {
                format!(
                    "Managed-state restoration also failed: {}; recovery backup is unavailable",
                    failures.join("; ")
                )
            };
            Err(match result {
                Err(primary) => primary.context(diagnostic),
                Ok(()) => anyhow::anyhow!(diagnostic),
            })
        }
    }
}

fn recovery_roots(
    caches: &[PathBuf],
    paths: &[PathBuf],
    recovery: &Path,
    source_paths: &[crate::source::SourcePaths<'_>],
) -> anyhow::Result<Vec<PathBuf>> {
    // Callers provide the concrete managed files/directories, not a whole-project copy.
    let mut selected: Vec<(PathBuf, PathBuf)> = paths
        .iter()
        .map(|path| {
            let mut target = crate::path_safety::resolve_path(path, true)?;
            // Also remove parent directories created solely for a previously absent target.
            'expand: while !target.try_exists()? {
                let parent = target
                    .parent()
                    .context("Managed target has no existing ancestor")?;
                if parent.try_exists()? {
                    break;
                }
                // A first fetch can create this same parent after capture.
                for source in source_paths {
                    if source_paths_overlap(parent, &source.root)? {
                        break 'expand;
                    }
                }
                target = parent.to_owned();
            }
            Ok((recovery_path_identity(&target)?, target))
        })
        .collect::<anyhow::Result<_>>()?;
    selected.sort();
    selected.dedup();
    let mut roots: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (identity, target) in selected {
        if let Some((parent_identity, parent_path)) = roots
            .iter()
            .find(|(parent, _)| identity.starts_with(parent))
        {
            if !target.starts_with(parent_path) {
                anyhow::bail!(
                    "Ambiguous case-alias managed recovery paths overlap: {} and {}",
                    parent_path.display(),
                    target.display()
                );
            }
            debug_assert!(identity.starts_with(parent_identity));
            continue;
        }
        for source in source_paths {
            if source_paths_overlap(&source.root, &target)? {
                for change in source.changes() {
                    anyhow::ensure!(
                        !source_paths_overlap(&change, &target)?,
                        "Planned source change {} overlaps managed recovery target {}",
                        change.display(),
                        target.display()
                    );
                }
            }
        }
        for cache in caches {
            if recovery_paths_overlap(cache, &target)? {
                anyhow::bail!("Managed build backup overlaps cache: {}", target.display());
            }
        }
        if recovery_paths_overlap(&target, recovery)? {
            anyhow::bail!("Managed build backup overlaps cache: {}", target.display());
        }
        roots.push((identity, target));
    }
    Ok(roots.into_iter().map(|(_, path)| path).collect())
}

// Comparison-only identity, never a filesystem operation path. ASCII folding
// conservatively rejects absent aliases on Windows/default macOS (and on Linux).
fn recovery_path_identity(path: &Path) -> anyhow::Result<PathBuf> {
    let mut identity = PathBuf::new();
    for component in path.components() {
        if let std::path::Component::Normal(name) = component {
            identity.push(
                name.to_str()
                    .context("Non-UTF-8 recovery path is unsupported")?
                    .to_ascii_lowercase(),
            );
        } else {
            identity.push(component.as_os_str());
        }
    }
    Ok(identity)
}

// A fetch can replace a selected file even when both Unicode spellings exist.
fn source_paths_overlap(left: &Path, right: &Path) -> anyhow::Result<bool> {
    if let (Some(left), Some(right)) = (
        camino::Utf8Path::from_path(left),
        camino::Utf8Path::from_path(right),
    ) && (!left.as_str().is_ascii() || !right.as_str().is_ascii())
        && crate::path_safety::portable_paths_overlap(left, right)
    {
        return Ok(true);
    }
    recovery_paths_overlap(left, right)
}

// Only reject unmodeled Unicode aliases when the comparison actually reaches an
// ambiguous missing component. Disjoint existing/ASCII directory prefixes already
// rule out overlap, so an ordinary Unicode output leaf remains supported.
fn recovery_paths_overlap(left: &Path, right: &Path) -> anyhow::Result<bool> {
    let mut left_prefix = PathBuf::new();
    let mut right_prefix = PathBuf::new();
    for (left, right) in left.components().zip(right.components()) {
        left_prefix.push(left.as_os_str());
        right_prefix.push(right.as_os_str());
        let left = left
            .as_os_str()
            .to_str()
            .context("Non-UTF-8 recovery path is unsupported")?;
        let right = right
            .as_os_str()
            .to_str()
            .context("Non-UTF-8 recovery path is unsupported")?;
        if left.eq_ignore_ascii_case(right) {
            continue;
        }
        // A differing ASCII character before any differing Unicode scalar rules
        // out native case/canonical-Unicode aliases for this component.
        let mut pairs = left.chars().zip(right.chars());
        let differing = pairs.find(|(left, right)| !left.eq_ignore_ascii_case(right));
        let definitely_different = match differing {
            Some((left, right)) => left.is_ascii() && right.is_ascii(),
            None => left.is_ascii() && right.is_ascii(),
        };
        if definitely_different || (left_prefix.try_exists()? && right_prefix.try_exists()?) {
            return Ok(false);
        }
        anyhow::bail!("Ambiguous missing Unicode components in recovery overlap comparison");
    }
    Ok(true)
}

fn copy_exact(
    source: &Path,
    destination: &Path,
    claims: &[DestinationClaim],
) -> anyhow::Result<()> {
    if claims
        .iter()
        .any(|claim| claim.attempt().claim_path() == source)
    {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        anyhow::bail!("Cannot back up linked managed state: {}", source.display());
    }
    if metadata.is_file() {
        fs::copy(source, destination)?;
    } else if metadata.is_dir() {
        fs::create_dir(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_exact(&entry.path(), &destination.join(entry.file_name()), claims)?;
        }
    } else {
        anyhow::bail!("Unsupported managed-state entry: {}", source.display());
    }
    fs::set_permissions(destination, metadata.permissions())?;
    Ok(())
}

fn restore_entry(
    target: &Path,
    saved: Option<&Path>,
    claims: &[DestinationClaim],
) -> anyhow::Result<()> {
    let parent = target.parent().context("Managed state has no parent")?;
    crate::path_safety::resolve_path(parent, true)?;
    if claims
        .iter()
        .any(|claim| claim.attempt().claim_path().starts_with(target))
    {
        return restore_claimed(target, saved, claims);
    }
    // Stage every recovery byte before replacing the current entry.
    if let Some(saved) = saved {
        fs::create_dir_all(parent)?;
        let staged = tempfile::Builder::new()
            .prefix(".proj-restore-")
            .tempdir_in(parent)?;
        let entry = staged.path().join("entry");
        copy_exact(saved, &entry, &[])?;
        install_recovery(target, Some(&entry), false)
    } else {
        install_recovery(target, None, false)
    }
}

fn restore_claimed(
    target: &Path,
    saved: Option<&Path>,
    claims: &[DestinationClaim],
) -> anyhow::Result<()> {
    let under_claim = |path: &Path| {
        claims
            .iter()
            .any(|claim| claim.attempt().claim_path().starts_with(path))
    };
    for claim in claims {
        let attempt = claim.attempt();
        let path = attempt.claim_path();
        if path.starts_with(target) {
            anyhow::ensure!(
                attempt.owns_claim(),
                "CAS destination claim changed during preview"
            );
            let root_parent = path
                .ancestors()
                .nth(3)
                .context("Missing CAS destination parent")?;
            crate::path_safety::validate_native_names(
                camino::Utf8Path::from_path(root_parent)
                    .context("CAS destination must be UTF-8")?,
                path.strip_prefix(root_parent)?
                    .to_str()
                    .context("CAS claim must be UTF-8")?,
                false,
            )?;
            if path == target {
                return Ok(());
            }
        }
    }

    let saved = saved.context("Missing recovery copy of claimed directory")?;
    let names = |path: &Path| -> std::io::Result<std::collections::BTreeSet<_>> {
        fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect()
    };
    let current = names(target)?;
    let original = names(saved)?;
    let changed: std::collections::BTreeSet<_> = original
        .iter()
        .filter(|name| {
            let path = target.join(name);
            !under_claim(&path)
                && (!current.contains(*name)
                    || !crate::fs_utils::same_managed_tree(&path, &saved.join(name), &[], &[])
                        .unwrap_or(false))
        })
        .collect();
    let staged = if changed.is_empty() {
        None
    } else {
        let stage = tempfile::Builder::new()
            .prefix(".proj-restore-")
            .tempdir_in(target)?;
        for name in &changed {
            copy_exact(&saved.join(name), &stage.path().join(name), &[])?;
        }
        Some(stage)
    };

    // Remove new spellings after staging the originals so case aliases cannot
    // delete freshly restored bytes on a case-insensitive filesystem.
    let mut failures = Vec::new();
    for name in current.difference(&original) {
        let path = target.join(name);
        if !under_claim(&path)
            && let Err(error) = install_recovery(&path, None, true)
        {
            failures.push(format!("{name:?}: {error:#}"));
        }
    }
    for name in &original {
        let path = target.join(name);
        let result = if under_claim(&path) {
            restore_entry(&path, Some(&saved.join(name)), claims)
        } else if let Some(staged) = staged.as_ref().filter(|_| changed.contains(name)) {
            install_recovery(&path, Some(&staged.path().join(name)), true)
        } else {
            continue;
        };
        if let Err(error) = result {
            failures.push(format!("{name:?}: {error:#}"));
        }
    }
    anyhow::ensure!(
        failures.is_empty(),
        "Cannot restore claimed directory entries: {}",
        failures.join(", ")
    );
    if let Some(staged) = staged {
        staged.close()?;
    }
    let permissions = fs::metadata(saved)?.permissions();
    if fs::metadata(target)?.permissions() != permissions {
        fs::set_permissions(target, permissions)?;
    }
    Ok(())
}

fn install_recovery(
    target: &Path,
    prepared: Option<&Path>,
    allow_link_removal: bool,
) -> anyhow::Result<()> {
    let parent = target.parent().context("Managed state has no parent")?;
    crate::path_safety::resolve_path(parent, true)?;
    match fs::symlink_metadata(target) {
        Ok(metadata) => {
            // Refuse substituted links, including directory junctions, rather than following them.
            if metadata.file_type().is_symlink() {
                anyhow::ensure!(
                    allow_link_removal,
                    "Managed state was replaced with a symlink"
                );
                #[cfg(windows)]
                {
                    use std::os::windows::fs::FileTypeExt;
                    if metadata.file_type().is_symlink_dir() {
                        fs::remove_dir(target)?;
                    } else {
                        fs::remove_file(target)?;
                    }
                }
                #[cfg(not(windows))]
                fs::remove_file(target)?;
            } else if metadata.is_dir() {
                fs::remove_dir_all(target)?;
            } else if metadata.is_file() {
                fs::remove_file(target)?;
            } else {
                anyhow::bail!("Managed state was replaced with an unsupported entry");
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if let Some(prepared) = prepared {
        fs::rename(prepared, target)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_preserves_bytes_absence_empty_directories_and_external_resources() {
        let project = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        let docs = external.path().canonicalize().unwrap().join("published");
        fs::create_dir_all(docs.join("empty")).unwrap();
        fs::write(docs.join("report.html"), b"old\0bytes").unwrap();
        fs::write(
            root.join("_quarto.yml"),
            "# exact comments\nproject:\n  type: default\n",
        )
        .unwrap();
        let absent = root.join("new-parent/nested/result");
        let paths = vec![
            docs.clone(),
            root.join("VERSION"),
            root.join("_quarto.yml"),
            absent.clone(),
        ];
        let state = BuildState::capture(&[root.join("cache")], &paths).unwrap();
        fs::remove_dir_all(&docs).unwrap();
        fs::create_dir(&docs).unwrap();
        fs::write(docs.join("new.html"), "new").unwrap();
        fs::create_dir_all(absent.parent().unwrap()).unwrap();
        fs::write(&absent, "new").unwrap();
        fs::write(root.join("VERSION"), "v9.0.0").unwrap();
        fs::write(root.join("_quarto.yml"), "changed").unwrap();
        let error = state.restore(anyhow::anyhow!("render failed"));
        assert_eq!(error.to_string(), "render failed");
        assert_eq!(fs::read(docs.join("report.html")).unwrap(), b"old\0bytes");
        assert!(docs.join("empty").is_dir());
        assert!(!docs.join("new.html").exists());
        assert!(!root.join("VERSION").exists());
        assert!(!root.join("new-parent").exists());
        assert_eq!(
            fs::read_to_string(root.join("_quarto.yml")).unwrap(),
            "# exact comments\nproject:\n  type: default\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn failed_restore_preserves_primary_error_backup_and_external_sentinel() {
        let project = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        let output = root.join("output");
        fs::create_dir(&output).unwrap();
        fs::write(output.join("previous"), "release").unwrap();
        let state = BuildState::capture(&[root.join("cache")], &[output.clone()]).unwrap();
        let backup_path = state.backup.path().to_owned();
        fs::remove_dir_all(&output).unwrap();
        fs::write(external.path().join("keep"), "external").unwrap();
        std::os::unix::fs::symlink(external.path(), &output).unwrap();
        let error = state.restore(anyhow::anyhow!("analysis exited 17"));
        let diagnostic = format!("{error:#}");
        assert!(diagnostic.contains("analysis exited 17"));
        assert!(diagnostic.contains("restoration also failed"));
        assert!(backup_path.is_dir());
        assert_eq!(
            fs::read_to_string(backup_path.join("0/previous")).unwrap(),
            "release"
        );
        assert_eq!(
            fs::read_to_string(external.path().join("keep")).unwrap(),
            "external"
        );
    }

    #[test]
    fn successful_preview_is_failure_if_recovery_is_unavailable_without_deleting_current_bytes() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        let target = root.join("VERSION");
        fs::write(&target, "original version").unwrap();
        let state = BuildState::capture(&[], &[target.clone()]).unwrap();
        fs::remove_dir_all(state.backup.path()).unwrap();
        let error = state.restore_result(Ok(())).unwrap_err();
        assert!(format!("{error:#}").contains("recovery backup is unavailable"));
        assert_eq!(fs::read_to_string(target).unwrap(), "original version");
    }

    #[test]
    fn unavailable_backup_does_not_delete_intact_current_state() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        let target = root.join("VERSION");
        fs::write(&target, "v1.2.3\n").unwrap();
        let state = BuildState::capture(&[], &[target.clone()]).unwrap();
        fs::remove_dir_all(state.backup.path()).unwrap();
        let error = state.restore(anyhow::anyhow!("analysis failed"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "v1.2.3\n");
        let message = format!("{error:#}");
        assert!(message.contains("analysis failed"));
        assert!(message.contains("backup is unavailable"));
        assert!(!message.contains("backup retained"));
    }
}
