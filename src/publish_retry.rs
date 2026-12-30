//! `proj publish retry` (projr 0.16.0 `projr_publish_retry`,
//! SATVILab/projr@859d7ca1 `R/publication-retry.R`).
//!
//! A pushed production build whose sends failed leaves a receipt under
//! `.projr/pending-publications/<build-uuid>/` with a frozen copy of what it
//! publishes. A retry checks that copy against the pushed build commit,
//! rebuilds the same ordinary local and GitHub destinations from the current
//! configuration (refusing changed send settings), and sends the destinations
//! still pending. It runs no scripts or hooks and leaves the checkout version
//! alone.
use crate::pending_publication::{self, Pending, State};
use crate::run_environment::RunEnvironment;
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use std::collections::BTreeMap;
use std::fs;

const RESTORE_SETTINGS: &str =
    "Restore the original destination settings for this build before retrying publication";

/// Where label files sit inside a frozen payload.
const LABELS: &str = "labels";

/// The ordinary local and GitHub destinations of one build.
pub(crate) struct Targets {
    pub(crate) ordinary: Vec<crate::publication::LocalPublication>,
    pub(crate) github: Vec<crate::github_publication::Target>,
}

impl Targets {
    /// BLAKE3 of the version, ordered send settings and original local histories.
    pub(crate) fn plan(
        &self,
        version: &str,
        local_history: &[crate::publication_history::Token],
    ) -> Result<String> {
        let mut value = serde_json::json!({
            "version": version,
            "ordinary": self.ordinary.iter().map(|t| t.fingerprint()).collect::<Vec<_>>(),
            "github": self.github.iter().map(|t| t.fingerprint()).collect::<Vec<_>>(),
        });
        if !local_history.is_empty() {
            value["latest"] = serde_json::to_value(local_history)?;
        }
        Ok(blake3::hash(&serde_json::to_vec(&value)?)
            .to_hex()
            .to_string())
    }

    /// Each label once, with the directory the build publishes it from.
    fn labels(&self) -> Result<BTreeMap<String, Utf8PathBuf>> {
        let mut labels = BTreeMap::new();
        let all = self
            .ordinary
            .iter()
            .flat_map(|t| t.labels())
            .chain(self.github.iter().flat_map(|t| t.labels()));
        for (label, source) in all {
            if let Some(previous) = labels.insert(label.clone(), source.clone()) {
                anyhow::ensure!(
                    previous == *source,
                    "Label {label} is published from two directories"
                );
            }
        }
        Ok(labels)
    }

    /// The generated `code`/`package` labels any destination sends, sorted.
    pub(crate) fn generated(&self) -> Vec<String> {
        generated(&self.ordinary)
    }

    /// Makes every destination read its labels from `payload`.
    pub(crate) fn read_from(&mut self, payload: &Utf8Path) -> Result<()> {
        let sources: BTreeMap<_, _> = self
            .labels()?
            .into_keys()
            .map(|label| {
                let frozen = payload
                    .join(LABELS)
                    .join(crate::manifest_store::encode_component(&label));
                (label, frozen)
            })
            .collect();
        for target in &mut self.ordinary {
            target.read_from(&sources);
        }
        for target in &mut self.github {
            target.read_from(&sources);
        }
        Ok(())
    }

    /// Copies what the build publishes into `payload`: each label's files
    /// recorded for `version` in the project CSV (verified by MD5), the
    /// project's `.projr/manifests` and `CHANGELOG.md`, then generates the
    /// `code`/`package` artifacts from `commit` (see [`stage_artifacts`]).
    ///
    /// # Errors
    ///
    /// A link or special file, a file that differs from its recorded hash, a
    /// copy failure or a failed artifact build.
    pub(crate) fn freeze(
        &self,
        root: &Utf8Path,
        payload: &Utf8Path,
        version: &str,
        environment: &RunEnvironment,
        commit: Option<&str>,
    ) -> Result<()> {
        let history = crate::manifest_store::read_project(root)?;
        let generated = self.generated();
        for (label, source) in self.labels()? {
            if generated.contains(&label) {
                continue;
            }
            let destination = payload
                .join(LABELS)
                .join(crate::manifest_store::encode_component(&label));
            fs::create_dir_all(&destination)?;
            let mut directories = std::collections::BTreeSet::from([Utf8PathBuf::new()]);
            let mut expected = Vec::new();
            for row in history
                .iter()
                .filter(|row| row.label == label && row.version == version && !row.r#fn.is_empty())
            {
                let from = source.join(&row.r#fn);
                crate::path_safety::resolve_path(from.as_std_path(), true)?;
                anyhow::ensure!(
                    fs::symlink_metadata(&from)?.is_file(),
                    "Cannot freeze {label}/{}: not a regular file",
                    row.r#fn
                );
                let to = destination.join(&row.r#fn);
                fs::create_dir_all(to.parent().context("Frozen file has no directory")?)?;
                let mut relative = Utf8Path::new(&row.r#fn).parent();
                while let Some(directory) = relative.filter(|d| !d.as_str().is_empty()) {
                    directories.insert(directory.to_owned());
                    relative = directory.parent();
                }
                fs::copy(&from, &to).with_context(|| format!("Cannot freeze {from}"))?;
                expected.push((row.r#fn.clone(), row.hash.clone()));
            }
            // Sends copy directory modes from their source, which is now
            // this copy; apply them once every file is in place.
            for directory in directories.iter().rev() {
                copy_mode(&source.join(directory), &destination.join(directory))?;
            }
            expected.sort();
            let mut actual = crate::manifest::inventory_directory(&destination, false)?;
            actual.sort();
            anyhow::ensure!(
                actual == expected,
                "Files of {label} changed after the build recorded its manifest"
            );
        }
        stage_artifacts(root, payload, environment, commit, version, &generated)
    }
}

/// The generated `code`/`package` labels of `targets`, sorted and unique.
pub(crate) fn generated(targets: &[crate::publication::LocalPublication]) -> Vec<String> {
    let labels: std::collections::BTreeSet<_> = targets
        .iter()
        .flat_map(|target| target.generated().iter().cloned())
        .collect();
    labels.into_iter().collect()
}

/// Copies the project's `.projr/manifests` and `CHANGELOG.md` into
/// `workspace`, then writes the `generated` artifacts under
/// `workspace/labels/` and records them in the workspace manifests only
/// (projr `.build_publication_artifacts`). Sends of those labels read from
/// the workspace; the project's own manifests never record them.
///
/// # Errors
///
/// A linked or special metadata file, a copy failure or a failed artifact build.
pub(crate) fn stage_artifacts(
    root: &Utf8Path,
    workspace: &Utf8Path,
    environment: &RunEnvironment,
    commit: Option<&str>,
    version: &str,
    generated: &[String],
) -> Result<()> {
    copy_tree(
        &root.join(".projr/manifests"),
        &workspace.join(".projr/manifests"),
    )?;
    let changelog = root.join("CHANGELOG.md");
    if fs::symlink_metadata(&changelog).is_ok() {
        crate::path_safety::resolve_path(changelog.as_std_path(), true)?;
        anyhow::ensure!(
            fs::symlink_metadata(&changelog)?.is_file(),
            "CHANGELOG.md must be a regular file"
        );
        fs::copy(&changelog, workspace.join("CHANGELOG.md"))?;
    }
    crate::release_artifacts::generate(root, environment, commit, version, generated, workspace)
}

/// Makes `targets` read their generated labels from `workspace`.
pub(crate) fn read_generated_from(
    targets: &mut [crate::publication::LocalPublication],
    workspace: &Utf8Path,
) {
    let sources: BTreeMap<_, _> = generated(targets)
        .into_iter()
        .map(|label| {
            let path = workspace
                .join(LABELS)
                .join(crate::manifest_store::encode_component(&label));
            (label, path)
        })
        .collect();
    for target in targets {
        target.read_from(&sources);
    }
}

/// Gives `to` the permissions of the directory `from`, when it exists, keeping
/// the owner's write access so the receipt can still be removed.
fn copy_mode(from: &Utf8Path, to: &Utf8Path) -> Result<()> {
    match fs::symlink_metadata(from) {
        Ok(metadata) if metadata.is_dir() => {
            let mut permissions = metadata.permissions();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                permissions.set_mode(permissions.mode() | 0o200);
            }
            #[cfg(not(unix))]
            permissions.set_readonly(false);
            Ok(fs::set_permissions(to, permissions)?)
        }
        Ok(_) => anyhow::bail!("Publication source {from} must be a directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Copies a directory of regular files, refusing links and special files.
fn copy_tree(from: &Utf8Path, to: &Utf8Path) -> Result<()> {
    if fs::symlink_metadata(from).is_err() {
        return Ok(());
    }
    crate::path_safety::resolve_path(from.as_std_path(), true)?;
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Manifest names must be UTF-8"))?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&from.join(&name), &to.join(&name))?;
        } else {
            anyhow::ensure!(
                kind.is_file(),
                "Cannot freeze a linked or special manifest file {name}"
            );
            fs::copy(from.join(&name), to.join(&name))?;
        }
    }
    Ok(())
}

/// The ordinary local and GitHub destinations the configuration selects for
/// one production build, resolved as the build resolves them.
pub(crate) fn configured(
    root: &Utf8Path,
    environment: &RunEnvironment,
    archive: &crate::one_off_archive::OneOffArchives,
    templates: &crate::template::Templates,
) -> Result<(Targets, Vec<String>)> {
    let selected_profile = environment.text("PROJR_PROFILE").unwrap_or_default();
    let (combined, _) = crate::yml::get_combined_layers(Some(selected_profile), root)
        .context("Failed to read project configuration")?;
    let directory_order = crate::run_context::directory_order(&combined);
    let project_config: crate::yml::ProjConfig =
        serde_json::from_value(combined).context("Failed to deserialize combined configuration")?;
    let config = project_config.validate_and_resolve(root, false)?;
    let mut destinations = crate::remote_registry::selected(&project_config)?;
    let one_off = crate::one_off_archive::selected(&project_config, &directory_order, archive)?;
    for (provider, value) in &one_off {
        let selected = if *provider == "local" {
            &mut destinations.local
        } else {
            &mut destinations.github
        };
        selected
            .get_or_insert_default()
            .insert(crate::one_off_archive::TITLE.into(), value.clone());
    }
    anyhow::ensure!(
        config.dest.is_empty() && destinations.legacy_cas.is_empty(),
        RESTORE_SETTINGS
    );
    // Build skips CAS and Xet stores with no selected labels. Resolve the same
    // content here without opening stores, starting helpers or requesting tokens.
    let require_empty = |content: &serde_json::Value| -> Result<()> {
        anyhow::ensure!(
            crate::cas_remote::selected_labels(&config, content)?.is_empty(),
            RESTORE_SETTINGS
        );
        Ok(())
    };
    for store in &destinations.cas {
        require_empty(&store.definition.content)?;
    }
    for store in &destinations.xet {
        require_empty(&store.definition.content)?;
    }
    for store in destinations
        .github_cas
        .values()
        .chain(destinations.github_xet.values())
    {
        require_empty(store.get("content").context(RESTORE_SETTINGS)?)?;
    }
    let ordinary =
        crate::publication::configured(root, destinations.local.as_ref(), &config, templates)?;
    let specs = crate::github_publication::validate(root, destinations.github.as_ref(), &config)?;
    let github = crate::github_publication::capture(root, specs, environment, templates)?;
    let eligible = config.directories.keys().cloned().collect();
    Ok((Targets { ordinary, github }, eligible))
}

fn git(root: &Utf8Path, environment: &RunEnvironment, args: &[&str]) -> Result<Vec<u8>> {
    let output = crate::git::git_command_in(Some(root), environment)?
        .current_dir(root)
        .args(args)
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "Git {} failed",
        args.first().copied().unwrap_or_default()
    );
    Ok(output.stdout)
}

/// The project-relative files under `directory` in a payload.
fn files(base: &Utf8Path, directory: &Utf8Path, found: &mut Vec<String>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let path = Utf8PathBuf::try_from(entry?.path())?;
        if path.is_dir() {
            files(base, &path, found)?;
        } else {
            found.push(path.strip_prefix(base)?.as_str().replace('\\', "/"));
        }
    }
    Ok(())
}

/// Compare Git's check-in conversion only for a CRLF difference in known
/// text controls. All other payload files, including CSVs, need exact bytes.
fn matches_build(
    root: &Utf8Path,
    environment: &RunEnvironment,
    payload: &Utf8Path,
    commit: &str,
    path: &str,
) -> Result<bool> {
    let object = format!("{commit}:./{path}");
    let committed = git(root, environment, &["show", &object])?;
    let frozen = payload.join(path);
    let saved = fs::read(&frozen)?;
    if saved == committed {
        return Ok(true);
    }
    let normalized = saved.iter().enumerate().filter_map(|(i, &byte)| {
        (byte != b'\r' || saved.get(i + 1) != Some(&b'\n')).then_some(byte)
    });
    if !matches!(
        path,
        "CHANGELOG.md" | ".projr/manifests/FORMAT" | ".projr/manifests/.gitattributes"
    ) || !normalized.eq(committed)
    {
        return Ok(false);
    }
    // check-attr can fall back to indexed attributes missing on disk.
    // hash-object can see only the working tree. Require both views to agree.
    let check = ["check-attr", "-z", "--all", "--", path];
    let attributes = git(root, environment, &check)?;
    let scratch = tempfile::tempdir()?;
    let mut unindexed = environment.clone();
    unindexed.set(
        "GIT_INDEX_FILE",
        std::path::absolute(scratch.path())?.join("index"),
    );
    if attributes != git(root, &unindexed, &check)? {
        return Ok(false);
    }
    // --all omits unspecified attributes, even distinguishing them from a
    // filter literally named "unspecified". Never run a clean driver here.
    if attributes
        .split(|b| *b == 0)
        .skip(1)
        .step_by(3)
        .any(|key| matches!(key, b"filter" | b"working-tree-encoding"))
    {
        return Ok(false);
    }
    // The path selects the repository's text rules. Hash the frozen copy,
    // never the user's current file. Without -w Git creates no object.
    let converted = git(
        root,
        &unindexed,
        &[
            "hash-object",
            &format!("--path={path}"),
            "--",
            &crate::path_safety::tool_path_text(&frozen)?,
        ],
    )?;
    Ok(converted == git(root, environment, &["rev-parse", "--verify", &object])?)
}

/// projr's `.pub_pending_verify_build`: the frozen manifests and changelog
/// are those of the build commit. Generated artifacts were made after that
/// commit, so their files must instead match the payload's manifest rows.
fn verify_build(
    root: &Utf8Path,
    environment: &RunEnvironment,
    payload: &Utf8Path,
    receipt: &pending_publication::Receipt,
    generated: &[String],
) -> Result<()> {
    let commit = &receipt.git.commit;
    let subject = git(root, environment, &["show", "-s", "--format=%s", commit])?;
    let subject = String::from_utf8_lossy(&subject);
    let subject = subject.trim_end();
    let expected = format!("Build {}", receipt.version);
    anyhow::ensure!(
        subject == expected || subject.starts_with(&format!("{expected}:")),
        "The saved version differs from the original Git build"
    );
    let tracked = git(
        root,
        environment,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            "-z",
            commit,
            "--",
            ".projr/manifests",
            "CHANGELOG.md",
        ],
    )?;
    let artifact = |path: &String| {
        generated.iter().any(|label| {
            path.starts_with(&format!(
                ".projr/manifests/{}/",
                crate::manifest_store::encode_component(label)
            ))
        })
    };
    let mut tracked: Vec<String> = tracked
        .split(|b| *b == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .filter(|path| !artifact(path))
        .collect();
    tracked.sort();
    let mut saved = Vec::new();
    let manifests = payload.join(".projr/manifests");
    if manifests.is_dir() {
        files(payload, &manifests, &mut saved)?;
    }
    // A native projr checkout can have an ignored coordination file in the
    // store. The payload digest still covers every byte, including the lock.
    saved.retain(|path| {
        !artifact(path) && (path != ".projr/manifests/.versions.lock" || tracked.contains(path))
    });
    if payload.join("CHANGELOG.md").is_file() {
        saved.push("CHANGELOG.md".into());
    }
    saved.sort();
    anyhow::ensure!(
        tracked == saved,
        "The saved manifests or changelog differ from the Git build"
    );
    for path in &saved {
        anyhow::ensure!(
            matches_build(root, environment, payload, commit, path)?,
            "The saved manifests or changelog differ from the Git build"
        );
    }
    for label in generated {
        let mut expected: Vec<_> =
            crate::manifest_store::read(&manifests, Some(label), Some(&receipt.version))?
                .into_iter()
                .map(|row| (row.r#fn, row.hash))
                .collect();
        expected.sort();
        let directory = payload
            .join(LABELS)
            .join(crate::manifest_store::encode_component(label));
        let mut actual = if directory.is_dir() {
            crate::manifest::inventory_directory(&directory, false)?
        } else {
            Vec::new()
        };
        actual.sort();
        anyhow::ensure!(
            !expected.is_empty() && actual == expected,
            "The saved {label} artifact differs from its manifest"
        );
    }
    Ok(())
}

/// The upstream branch contains the build commit (projr's
/// `.git_publication_accepted`).
fn accepted(
    root: &Utf8Path,
    environment: &RunEnvironment,
    git_target: &pending_publication::GitTarget,
) -> Result<bool> {
    git(
        root,
        environment,
        &[
            "fetch",
            "--no-tags",
            "--recurse-submodules=no",
            "--",
            &git_target.remote,
            &git_target.reference,
        ],
    )
    .context("Cannot fetch the upstream branch")?;
    let status = crate::git::git_command_in(Some(root), environment)?
        .current_dir(root)
        .args([
            "merge-base",
            "--is-ancestor",
            &git_target.commit,
            "FETCH_HEAD",
        ])
        .status()?;
    let contained = match status.code() {
        Some(0) => true,
        Some(1) => false,
        _ => anyhow::bail!("Could not verify the published build commit"),
    };
    let Some(tag) = git_target.version_tag.as_deref().filter(|_| contained) else {
        return Ok(contained);
    };
    // projr's `.git_publication_tag_accepted`: the remote tag names the
    // build commit, directly or once peeled.
    let reference = format!("refs/tags/{tag}");
    let peeled = format!("{reference}^{{}}");
    let listed = git(
        root,
        environment,
        &["ls-remote", "--", &git_target.remote, &reference, &peeled],
    )
    .context("Cannot list the upstream version tag")?;
    let listed = String::from_utf8_lossy(&listed);
    Ok(listed.lines().any(|line| {
        line == format!("{}\t{reference}", git_target.commit)
            || line == format!("{}\t{peeled}", git_target.commit)
    }))
}

/// Sends the destinations a pushed build left pending and returns its
/// version.
///
/// `version` selects the receipt when this branch has several. Holds the
/// project's build claim throughout. Runs no scripts or hooks and leaves the
/// checkout version unchanged.
///
/// # Errors
///
/// No (or more than one) matching receipt, a tracked or changed payload, a
/// build commit the upstream branch does not contain, changed destination
/// settings, missing or conflicting local history, or a failed send.
/// An unresolved publication keeps its receipt.
///
/// ```no_run
/// proj::publish_retry::retry(camino::Utf8Path::new("."), Some("1.2.3")).unwrap();
/// ```
pub fn retry(project_root: &Utf8Path, version: Option<&str>) -> Result<String> {
    let resolved = crate::project::resolve_project_root(Some(project_root))?;
    let root = resolved.as_path();
    let _attempt = crate::attempt::Attempt::acquire(root)
        .with_context(|| format!("Cannot acquire build writer ownership at {root}"))?;
    let probe = RunEnvironment::resolve(None, root)?;
    // Receipts belong to the checkout that built them, never to a clone.
    anyhow::ensure!(
        git(
            root,
            &probe,
            &["ls-files", "--", pending_publication::DIRECTORY]
        )?
        .is_empty(),
        "Pending publication state must be untracked"
    );
    let branch = String::from_utf8(git(
        root,
        &probe,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )?)?
    .trim()
    .to_owned();
    let wanted = version.map(|v| format!("v{}", v.trim_start_matches('v')));
    let mut matching: Vec<_> = pending_publication::list(root)?
        .into_iter()
        .filter(|(_, receipt)| {
            receipt.git.branch == branch && wanted.as_ref().is_none_or(|v| *v == receipt.version)
        })
        .collect();
    anyhow::ensure!(
        !matching.is_empty(),
        "No pending publication for this branch and version"
    );
    anyhow::ensure!(
        matching.len() == 1,
        "Multiple pending publications. Supply the build version"
    );
    let (path, receipt) = matching.remove(0);
    let saved = receipt.retry.clone().context(
        "This pending publication predates proj publish retry; send it yourself and remove its receipt",
    )?;
    let mut pending = Pending::open(path, receipt.clone());
    let payload = pending.payload();
    anyhow::ensure!(
        pending_publication::digest(&payload)? == saved.files,
        "The saved publication files have changed. Nothing was sent"
    );
    let mut environment = RunEnvironment::resolve(saved.profile.as_deref(), root)
        .context("Failed to resolve the build environment")?;
    environment.set(crate::PROJECT_ROOT_ENV, root.as_str());
    let templates = crate::template::Templates::for_record(
        Some(receipt.version.clone()),
        saved.head.clone(),
        Some(receipt.id.clone()),
    );
    let (mut targets, eligible) = configured(root, &environment, &saved.archive, &templates)?;
    anyhow::ensure!(
        receipt
            .destinations
            .iter()
            .map(|group| (group.provider.as_str(), group.targets))
            .eq(pending_publication::groups(
                targets.ordinary.len(),
                targets.github.len()
            )),
        "Pending publication groups differ from the configured destinations"
    );
    let local_pending = receipt.destinations.iter().any(|destination| {
        destination.provider == "ordinary_local" && destination.state != State::Done
    });
    if local_pending {
        anyhow::ensure!(
            saved.local_history.len() == targets.ordinary.len(),
            "Missing or unexpected original local publication history"
        );
    }
    anyhow::ensure!(
        targets.plan(&receipt.version, &saved.local_history)? == saved.plan
            && !targets.ordinary.iter().any(|t| t.writes_project_metadata())
            && !targets.github.iter().any(|t| t.writes_project_metadata()),
        RESTORE_SETTINGS
    );
    verify_build(root, &environment, &payload, &receipt, &targets.generated())?;
    let current = crate::git::push_target_in(root, &environment)?;
    anyhow::ensure!(
        current.branch() == receipt.git.branch
            && current.remote == receipt.git.remote
            && current.reference == receipt.git.reference
            && current.remote_id() == receipt.git.remote_id,
        "Retry on the original branch with its original upstream"
    );
    anyhow::ensure!(
        receipt
            .git
            .version_tag
            .as_ref()
            .is_none_or(|tag| *tag == receipt.version),
        "Invalid pending publication version tag"
    );
    anyhow::ensure!(
        accepted(root, &environment, &receipt.git)?,
        "The original upstream branch must contain build commit {}{} before publication",
        receipt.git.commit,
        receipt
            .git
            .version_tag
            .as_ref()
            .map(|tag| format!(" and tag {tag}"))
            .unwrap_or_default()
    );
    targets.read_from(&payload)?;
    let build = crate::publication_history::Build {
        build_version: receipt.version.trim_start_matches('v').to_owned(),
        run_id: receipt.id.clone(),
        started_at: saved.started_at.clone(),
        finished_at: saved.finished_at.clone(),
        published_at: String::new(),
        source_commit: receipt.git.commit.clone(),
        source_branch: saved.source_branch.clone(),
        source_upstream: String::new(),
        source_git_remotes: "{}".into(),
    };
    if local_pending {
        for (mut target, token) in std::mem::take(&mut targets.ordinary)
            .into_iter()
            .zip(&saved.local_history)
        {
            if !target.retry_completed(token, &build, &saved)? {
                targets.ordinary.push(target);
            }
        }
    }
    crate::github_publication::prepare_releases(
        &mut targets.github,
        &receipt.version,
        &mut Vec::new(),
    )?;
    for destination in &receipt.destinations {
        if destination.state == State::Done {
            continue;
        }
        pending.mark(&destination.provider, State::Started)?;
        match destination.provider.as_str() {
            "ordinary_local" => {
                crate::publication::publish_local(
                    root,
                    &targets.ordinary,
                    &receipt.version,
                    Some((&build, &eligible)),
                    Some(&payload),
                    Some(&mut pending),
                )?;
            }
            "github_release" => crate::github_publication::publish(
                root,
                &targets.github,
                &receipt.version,
                Some(&payload),
            )?,
            other => anyhow::bail!("Unknown pending destination {other}"),
        }
        pending.mark(&destination.provider, State::Done)?;
    }
    pending.finish()?;
    Ok(receipt.version)
}
