//! projr 0.12 receiver-side directory includes, ordered before output inventory.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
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
    let mut seen = HashSet::new();
    for item in items {
        let label = item
            .as_str()
            .context("Directory include requires declared raw, docs or output labels")?;
        if seen.insert(label) {
            result.push(label.to_owned());
        }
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
        let list = sources(target, value)?;
        let mut portable = HashSet::new();
        for label in &list {
            ensure!(
                portable.insert(path_safety::portable_path_key(Utf8Path::new(label))),
                "Ambiguous include labels under {target}"
            );
            let lower = label.to_ascii_lowercase();
            ensure!(
                directories.contains_key(label)
                    && (output(label) || lower.starts_with("raw") || lower == "docs"),
                "Include for {target} must list declared raw, docs or output labels; found {label}"
            );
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

#[derive(PartialEq)]
struct Contents {
    files: Vec<(String, String)>,
    entries: Vec<Utf8PathBuf>,
}

fn observe(path: &Utf8Path) -> Result<Option<Contents>> {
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
    Ok(Some(Contents {
        files,
        entries: modes.into_keys().collect(),
    }))
}

/// Frozen source/destination pairs and pre-script contents of reserved subdirectories.
#[derive(Default)]
pub(crate) struct Includes {
    copies: Vec<(Utf8PathBuf, Utf8PathBuf)>,
    // A safe result persists across previews. An unchanged previous copy may be refreshed.
    reserved: Vec<(Utf8PathBuf, Option<Contents>, bool)>,
}

impl Includes {
    /// Check both final and selected safe locations before hooks or clears.
    pub(crate) fn capture(
        root: &Utf8Path,
        config: &ValidatedConfig,
        order: Vec<(String, Vec<String>)>,
        staged: Option<&Utf8Path>,
        production: bool,
    ) -> Result<Self> {
        let mut plan = Self::default();
        if order.is_empty() {
            return Ok(plan);
        }
        ensure!(
            production || staged.is_some(),
            "Directory includes in previews or output_run: false require an eligible cache"
        );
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
                let initial = observe(&final_dest)?;
                if production {
                    plan.reserved.push((final_dest.clone(), initial, true));
                    plan.copies.push((final_source.clone(), final_dest));
                }
                if let Some(staged) = staged {
                    let safe_dest = staged.join(&target).join(&label);
                    let initial = observe(&safe_dest)?;
                    plan.reserved.push((safe_dest.clone(), initial, false));
                    if !production {
                        let source = if crate::paths::is_managed_output(&label) {
                            staged.join(&label)
                        } else {
                            final_source
                        };
                        directory(&source)?;
                        plan.copies.push((source, safe_dest));
                    }
                }
            }
        }
        Ok(plan)
    }

    /// Reject script-owned entries before copying, clearing or promoting their bytes.
    pub(crate) fn check_script_outputs(&self, pre_cleared: bool) -> Result<()> {
        for (path, before, final_path) in &self.reserved {
            let expected = if *final_path && pre_cleared {
                None
            } else {
                before.as_ref()
            };
            ensure!(
                observe(path)?.as_ref() == expected,
                "Rendered output conflicts with a directory include: {path}"
            );
        }
        Ok(())
    }

    /// Mirror each included tree through the guarded staged installer. Missing sources produce an empty directory.
    pub(crate) fn install(&self, root: &Utf8Path) -> Result<()> {
        if self.copies.is_empty() {
            return Ok(());
        }
        let (_temp, empty) = crate::get::workspace()?;
        for (source, dest) in &self.copies {
            let parent = dest.parent().context("Missing include receiver")?;
            path_safety::resolve_path(parent.as_std_path(), true)?;
            let source = if directory(source)? { source } else { &empty };
            fs::create_dir_all(parent)?;
            crate::local_remote::install_directory(root, source, dest, true)?;
        }
        Ok(())
    }
}
