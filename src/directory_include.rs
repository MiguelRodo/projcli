//! projr 0.12 receiver-side directory includes, ordered before output inventory.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Write,
};

use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use serde_json::Value;

use crate::{
    path_safety,
    yml::{DirConfig, ValidatedConfig},
};

fn output(label: &str) -> bool {
    crate::paths::is_generated_output(label) && !label.eq_ignore_ascii_case("output-r-data")
}

/// Parse one layer's scalar or sequence, retaining the declared source order.
pub(crate) fn sources(target: &str, value: &Value) -> Result<Vec<String>> {
    ensure!(
        output(target),
        "Only output directories can specify include: {target}"
    );
    let items = value
        .as_array()
        .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
    let mut result = Vec::new();
    for item in items {
        let label = item
            .as_str()
            .context("Directory include requires declared raw, docs or output labels")?;
        result.push(label.to_owned());
    }
    Ok(result)
}

/// Order receivers after all included outputs that themselves have includes.
pub(crate) fn ordered(
    directories: &HashMap<String, DirConfig>,
) -> Result<Vec<(String, Vec<String>)>> {
    let mut remaining = BTreeMap::new();
    for (target, dir) in directories {
        let Some(value) = &dir.include else { continue };
        let mut list = Vec::new();
        let mut portable = HashSet::new();
        for requested in sources(target, value)? {
            let label = directories.keys().find(|key| key.eq_ignore_ascii_case(&requested))
                .with_context(|| format!("Include for {target} must list declared raw, docs or output labels; found {requested}"))?;
            if list.contains(label) {
                continue;
            }
            ensure!(
                portable.insert(path_safety::portable_path_key(Utf8Path::new(label))),
                "Ambiguous include labels under {target}"
            );
            let lower = label.to_ascii_lowercase();
            ensure!(
                output(label) || lower.starts_with("raw") || lower == "docs",
                "Include for {target} must list declared raw, docs or output labels; found {label}"
            );
            list.push(label.clone());
        }
        if !list.is_empty() {
            remaining.insert(target.clone(), list);
        }
    }
    let mut ordered = Vec::new();
    while !remaining.is_empty() {
        let target = remaining
            .iter()
            .find(|(_, list)| list.iter().all(|label| !remaining.contains_key(label)))
            .map(|(target, _)| target.clone())
            .context("Cycle in output directory includes")?;
        ordered.push(remaining.remove_entry(&target).unwrap());
    }
    Ok(ordered)
}

fn directory(path: &Utf8Path) -> Result<bool> {
    path_safety::resolve_path(path.as_std_path(), true)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir(),
                "File conflicts with directory include at {path}"
            );
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => {
            Err(error).with_context(|| format!("Cannot inspect directory include at {path}"))
        }
    }
}

fn observe(path: &Utf8Path) -> Result<Option<String>> {
    let parent = path.parent().context("Missing include receiver")?;
    if !directory(parent)? {
        return Ok(None);
    }
    let key = path_safety::portable_path_key(path);
    for entry in fs::read_dir(parent)? {
        let entry = Utf8PathBuf::try_from(entry?.path())?;
        ensure!(
            entry == path || path_safety::portable_path_key(&entry) != key,
            "Ambiguous spelling of directory include: {entry} and {path}"
        );
    }
    if !directory(path)? {
        return Ok(None);
    }
    // Manifest hashes capture file changes. The installer inventory also sees empty directories.
    let files = crate::manifest::inventory_directory(path, false)?;
    let mut modes = BTreeMap::new();
    crate::local_remote::download_permissions(path, Utf8Path::new(""), &mut modes)?;
    let mut entries: Vec<_> = modes
        .keys()
        .map(|name| name.as_str().replace(std::path::MAIN_SEPARATOR, "/"))
        .collect();
    entries.sort();
    let mut hash = blake3::Hasher::new();
    serde_json::to_writer(&mut hash, &(files, entries))?;
    Ok(Some(hash.finalize().to_hex().to_string()))
}

struct Reserved {
    path: Utf8PathBuf,
    record: Utf8PathBuf,
    before: Option<String>,
    final_path: bool,
    source: Option<Utf8PathBuf>,
}

/// Frozen source/destination pairs and pre-script contents of reserved subdirectories.
#[derive(Default)]
pub(crate) struct Includes {
    reserved: Vec<Reserved>,
}

impl Includes {
    /// Check both final and selected safe locations before hooks or clears.
    pub(crate) fn capture(
        root: &Utf8Path,
        config: &ValidatedConfig,
        order: Vec<(String, Vec<String>)>,
        staged: &Utf8Path,
        production: bool,
    ) -> Result<Self> {
        let mut plan = Self::default();
        if order.is_empty() {
            return Ok(plan);
        }
        for (target, labels) in order {
            let final_root = config.get_path(root, &target)?;
            // Guard portable aliases of logical roots, including absent paths.
            for other in config.directories.keys().filter(|other| *other != &target) {
                ensure!(
                    !path_safety::portable_paths_overlap(
                        &final_root,
                        &config.get_path(root, other)?
                    ),
                    "Directory include receiver {target} overlaps declared directory {other}"
                );
            }
            for label in labels {
                let final_source = config.get_path(root, &label)?;
                directory(&final_source)?;
                let final_dest = final_root.join(&label);
                if production {
                    plan.reserve(
                        root,
                        root.join(".projr/includes"),
                        final_dest,
                        Some(final_source.clone()),
                        true,
                    )?;
                } else {
                    directory(&final_dest)?;
                }
                let safe_dest = staged.join(&target).join(&label);
                let source = if !production {
                    let from = if crate::paths::is_managed_output(&label) {
                        staged.join(&label)
                    } else {
                        final_source
                    };
                    directory(&from)?;
                    Some(from)
                } else {
                    None
                };
                plan.reserve(root, staged.join(".includes"), safe_dest, source, false)?;
            }
        }
        Ok(plan)
    }

    fn reserve(
        &mut self,
        root: &Utf8Path,
        records: Utf8PathBuf,
        path: Utf8PathBuf,
        source: Option<Utf8PathBuf>,
        final_path: bool,
    ) -> Result<()> {
        if let Some(from) = &source {
            ensure!(
                !path_safety::portable_paths_overlap(&records, from),
                "Directory include source overlaps its ownership records: {from}"
            );
        }
        let identity = Utf8PathBuf::try_from(path_safety::resolve_path(path.as_std_path(), true)?)?;
        let root = Utf8PathBuf::try_from(path_safety::resolve_path(root.as_std_path(), true)?)?;
        // Project-relative identities remain valid when a checkout moves to a different machine.
        let key = identity
            .strip_prefix(&root)
            .unwrap_or(&identity)
            .as_str()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let record = records.join(blake3::hash(key.as_bytes()).to_hex().as_str());
        path_safety::resolve_path(record.as_std_path(), true)?;
        let before = observe(&path)?;
        if let Some(digest) = &before {
            ensure!(
                record.try_exists()?
                    && crate::fs_utils::read_managed_bounded(&record, 64)? == digest.as_bytes(),
                "Unowned or modified directory conflicts with a directory include: {path}"
            );
        }
        self.reserved.push(Reserved {
            path,
            record,
            before,
            final_path,
            source,
        });
        Ok(())
    }

    /// Include sources and all destinations reserved for ownership checks.
    pub(crate) fn paths(&self) -> impl Iterator<Item = &Utf8Path> {
        self.reserved
            .iter()
            .flat_map(|entry| entry.source.iter().chain([&entry.path]))
            .map(Utf8PathBuf::as_path)
    }

    /// Restrict rollback to production ownership records; safe results survive previews and failures.
    pub(crate) fn manages_final(&self) -> bool {
        self.reserved
            .iter()
            .any(|entry| entry.final_path && entry.source.is_some())
    }

    /// Staged includes moved with the prior output trees. Final ownership is unchanged.
    pub(crate) fn reset_staged_outputs(&mut self) {
        for entry in &mut self.reserved {
            if !entry.final_path {
                entry.before = None;
            }
        }
    }

    /// Reject script-owned entries before copying, clearing or promoting their bytes.
    pub(crate) fn check_script_outputs(&self, pre_cleared: bool) -> Result<()> {
        for entry in &self.reserved {
            let expected = if entry.final_path && pre_cleared {
                None
            } else {
                entry.before.as_ref()
            };
            ensure!(
                observe(&entry.path)?.as_ref() == expected,
                "Rendered output conflicts with a directory include: {}",
                entry.path
            );
        }
        Ok(())
    }

    /// Mirror each included tree through the guarded installer. Record its bytes only after installation.
    pub(crate) fn install(&self, root: &Utf8Path) -> Result<()> {
        if self.reserved.is_empty() {
            return Ok(());
        }
        let (_temp, empty) = crate::get::workspace()?;
        for entry in &self.reserved {
            let Some(source) = &entry.source else {
                continue;
            };
            let dest = &entry.path;
            let parent = dest.parent().context("Missing include receiver")?;
            path_safety::resolve_path(parent.as_std_path(), true)?;
            let source = if directory(source)? { source } else { &empty };
            fs::create_dir_all(parent)?;
            crate::local_remote::install_build_include(root, source, dest)?;
            let digest = observe(dest)?.context("Installed directory include disappeared")?;
            path_safety::resolve_path(entry.record.as_std_path(), true)?;
            let parent = entry
                .record
                .parent()
                .context("Missing include record directory")?;
            fs::create_dir_all(parent)?;
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            file.write_all(digest.as_bytes())?;
            file.persist(&entry.record).map_err(|e| e.error)?;
        }
        Ok(())
    }
}
