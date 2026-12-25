//! Ordered analysis selection from explicit files, source directories and globs.
use crate::path_safety::retained_output;
use anyhow::Context;
use camino::{Utf8Path, Utf8PathBuf};

pub(crate) fn is_scripts(label: &str) -> bool {
    label.eq_ignore_ascii_case("scripts")
        || label
            .to_ascii_lowercase()
            .strip_prefix("scripts-")
            .is_some_and(|name| !name.is_empty())
}

fn metadata_component(value: &str) -> bool {
    [".git", ".projr"].iter().any(|name| {
        if cfg!(windows) {
            value.eq_ignore_ascii_case(name)
        } else {
            value == *name
        }
    })
}

enum Exclusion {
    Path(Utf8PathBuf),
    Pattern(Utf8PathBuf, glob::Pattern),
}

pub(crate) fn supported(path: &Utf8Path) -> bool {
    matches!(path.extension(), Some("R" | "r" | "qmd" | "Rmd" | "rmd"))
        || path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("py"))
}

fn portable(value: &str) -> anyhow::Result<String> {
    let value = if cfg!(windows) {
        value.replace('\\', "/")
    } else {
        value.to_owned()
    };
    anyhow::ensure!(
        !value.is_empty()
            && !value.contains('\\')
            && !value.contains(':')
            && !value.chars().any(char::is_control)
            && Utf8Path::new(&value).components().all(|part| matches!(
                part,
                camino::Utf8Component::Normal(_) | camino::Utf8Component::CurDir
            )),
        "Script patterns must be nonempty project-relative paths without parent traversal"
    );
    let normalized = Utf8Path::new(&value)
        .components()
        .filter_map(|part| match part {
            camino::Utf8Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    Ok(if normalized.is_empty() {
        ".".to_owned()
    } else {
        normalized
    })
}

fn walk(
    directory: &Utf8Path,
    depth: Option<usize>,
    blocked: &[Utf8PathBuf],
    files: &mut Vec<Utf8PathBuf>,
) -> anyhow::Result<()> {
    if retained_output(directory.as_std_path()) {
        return Ok(());
    }
    let mut entries = std::fs::read_dir(directory)
        .with_context(|| format!("Cannot enumerate script directory {directory}"))?
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("Cannot read script entry at {directory}"))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if entry.file_name().to_str().is_some_and(metadata_component) {
            continue;
        }
        let path = Utf8PathBuf::from_path_buf(entry.path())
            .map_err(|_| anyhow::anyhow!("Script paths must be UTF-8"))?;
        if blocked.iter().any(|base| path.starts_with(base)) {
            continue;
        }
        let kind = entry
            .file_type()
            .with_context(|| format!("Cannot inspect script entry {path}"))?;
        anyhow::ensure!(
            !kind.is_symlink(),
            "Script discovery does not follow symbolic links: {path}"
        );
        if kind.is_file() && supported(&path) {
            files.push(path);
        } else if kind.is_dir() && depth != Some(0) {
            walk(&path, depth.map(|value| value - 1), blocked, files)?;
        }
    }
    Ok(())
}

/// Keep the declared directory literal and apply glob syntax only to its suffix.
pub(crate) fn directory_reference(
    root: &Utf8Path,
    config: &crate::yml::ValidatedConfig,
    value: &str,
    allow_bare: bool,
) -> anyhow::Result<Option<(Utf8PathBuf, String)>> {
    let explicit = value.strip_prefix('@');
    let (label, rest) = match explicit {
        Some(body) => body.split_once(['/', '\\']).unwrap_or((body, "")),
        None if allow_bare => (value, ""),
        None => return Ok(None),
    };
    if !is_scripts(label) {
        anyhow::ensure!(
            explicit.is_none() || !label.to_ascii_lowercase().starts_with("scripts"),
            "Invalid script directory reference @{label}: use @scripts or @scripts-<name>"
        );
        return Ok(None);
    }
    // An undeclared bare name can still be a literal project path.
    if explicit.is_none()
        && !config
            .directories
            .keys()
            .any(|key| key.eq_ignore_ascii_case(label))
    {
        return Ok(None);
    }
    let path = Utf8PathBuf::from_path_buf(crate::path_safety::resolve_path(
        config.get_path(root, label)?.as_std_path(),
        true,
    )?)
    .map_err(|_| anyhow::anyhow!("Scripts path must be UTF-8"))?;
    anyhow::ensure!(
        path.starts_with(root) && path != root,
        "Scripts directory must be inside the project: {label}"
    );
    let pattern = if rest.is_empty() {
        ".".to_owned()
    } else {
        portable(&rest.replace('\\', "/"))?
    };
    Ok(Some((path, pattern)))
}

/// Resolve each list independently, then interleave whole include matches.
/// An outer exclusion beside a pipeline never triggers discovery.
pub(crate) fn resolve(
    root: &Utf8Path,
    plan: &crate::pipeline::Plan,
    config: &crate::yml::ValidatedConfig,
    discover: impl Fn() -> anyhow::Result<Vec<Utf8PathBuf>>,
) -> anyhow::Result<Vec<Utf8PathBuf>> {
    let Some(entries) = &plan.scripts else {
        return discover();
    };
    let repeats = plan.step_pipelines.is_some();
    let mut outer = resolve_list(root, entries, config, repeats, || {
        if repeats && !plan.names.is_empty() {
            Ok(Vec::new())
        } else {
            discover()
        }
    })?
    .into_iter();
    let mut files = Vec::new();
    let mut position = 0;
    for (index, pipeline) in plan.step_pipelines.iter().flatten() {
        files.extend(outer.by_ref().take(index - position).flatten());
        position = *index;
        let entries = pipeline.steps.as_deref().unwrap_or_default();
        files.extend(
            resolve_list(root, entries, config, true, &discover)?
                .into_iter()
                .flatten(),
        );
    }
    files.extend(outer.flatten());
    Ok(files)
}

/// Frozen directory declarations resolve names; ordinary relative patterns use the project root.
/// An exclusion-only selection filters `discover()` (automatic discovery), as in projr.
fn resolve_list(
    root: &Utf8Path,
    selection: &[String],
    config: &crate::yml::ValidatedConfig,
    repeats: bool,
    discover: impl FnOnce() -> anyhow::Result<Vec<Utf8PathBuf>>,
) -> anyhow::Result<Vec<Vec<Utf8PathBuf>>> {
    let metadata_directory = |path: &Utf8Path| {
        path.strip_prefix(root).is_ok_and(|relative| {
            relative
                .components()
                .any(|part| metadata_component(part.as_str()))
        })
    };
    let mut blocked = vec![root.join(".git"), root.join(".projr")];
    for label in config.directories.keys() {
        if label.to_ascii_lowercase().starts_with("cache") || crate::paths::is_managed_output(label)
        {
            blocked.push(
                Utf8PathBuf::from_path_buf(crate::path_safety::resolve_path(
                    config.get_path(root, label)?.as_std_path(),
                    true,
                )?)
                .map_err(|_| anyhow::anyhow!("Directory path must be UTF-8"))?,
            );
        }
    }
    let text = |value: &str| -> anyhow::Result<(Utf8PathBuf, String)> {
        if let Some(reference) = directory_reference(root, config, value, true)? {
            return Ok(reference);
        }
        if root.join(value).is_file() {
            let path = Utf8PathBuf::from_path_buf(crate::path_safety::resolve_path(
                root.join(value).as_std_path(),
                true,
            )?)
            .map_err(|_| anyhow::anyhow!("Script path must be UTF-8"))?;
            return Ok((
                root.to_owned(),
                path.strip_prefix(root)
                    .unwrap_or(&path)
                    .to_owned()
                    .into_string(),
            ));
        }
        Ok((root.to_owned(), portable(value)?))
    };
    let options = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: true,
    };
    // Parse every exclusion first, even an exclusion-only selection.
    let mut exclusions = Vec::new();
    for value in selection.iter().filter_map(|value| value.strip_prefix('!')) {
        let (base, value) = text(value)?;
        let target = base.join(&value);
        if target.is_file() || target.is_dir() {
            // A literal directory excludes every descendant, even hidden entries.
            exclusions.push(Exclusion::Path(
                Utf8PathBuf::from_path_buf(crate::path_safety::resolve_path(
                    target.as_std_path(),
                    true,
                )?)
                .map_err(|_| anyhow::anyhow!("Script path must be UTF-8"))?,
            ));
        } else {
            exclusions.push(Exclusion::Pattern(
                base,
                glob::Pattern::new(&value)
                    .with_context(|| format!("Invalid script/hook exclusion pattern '!{value}'"))?,
            ));
        }
    }
    let excluded = |file: &Utf8Path| {
        exclusions.iter().any(|exclude| match exclude {
            Exclusion::Path(path) => file.starts_with(path),
            Exclusion::Pattern(base, pattern) => file
                .strip_prefix(base)
                .is_ok_and(|relative| pattern.matches_path_with(relative.as_std_path(), options)),
        })
    };
    if !exclusions.is_empty() && selection.iter().all(|value| value.starts_with('!')) {
        let mut discovered = discover()?;
        discovered.retain(|file| !excluded(file));
        return Ok(vec![discovered]);
    }
    let resolve_source = |path: &Utf8Path| -> anyhow::Result<Utf8PathBuf> {
        let resolved = crate::path_safety::resolve_path(path.as_std_path(), true)?;
        anyhow::ensure!(
            !retained_output(&resolved),
            "Cannot run a retained output as a script: {path}"
        );
        Utf8PathBuf::from_path_buf(resolved)
            .map_err(|_| anyhow::anyhow!("Script path must be UTF-8"))
    };
    let mut selected = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut literals = std::collections::HashSet::new();
    for value in selection.iter().filter(|value| !value.starts_with('!')) {
        let (base, value) = text(value)?;
        let target = base.join(&value);
        let mut files = Vec::new();
        let mut literal = false;
        if target.exists() {
            resolve_source(&target)?;
            if target.is_dir() {
                anyhow::ensure!(
                    !metadata_directory(&target),
                    "Script directory selection enters project metadata: {value}"
                );
                anyhow::ensure!(
                    !blocked.iter().any(|base| target.starts_with(base)),
                    "Script directory selection overlaps generated output or project state: {value}"
                );
                walk(&target, None, &blocked, &mut files)?;
            } else {
                anyhow::ensure!(
                    target.is_file() && supported(&target),
                    "Unsupported selected script: {value}"
                );
                literal = true;
                files.push(target);
            }
        } else {
            let pattern = glob::Pattern::new(&value)
                .with_context(|| format!("Invalid script pattern '{value}'"))?;
            let parts: Vec<_> = value.split('/').collect();
            let first = parts
                .iter()
                .position(|part| part.chars().any(|c| matches!(c, '*' | '?' | '[')))
                .unwrap_or(parts.len().saturating_sub(1));
            let mut directory = base.clone();
            for part in &parts[..first] {
                directory.push(part);
            }
            resolve_source(&directory)?;
            anyhow::ensure!(
                !metadata_directory(&directory),
                "Script glob selection enters project metadata: {value}"
            );
            if directory.is_dir() && !blocked.iter().any(|base| directory.starts_with(base)) {
                let remainder = &parts[first..];
                let depth = if remainder.contains(&"**") {
                    None
                } else {
                    Some(remainder.len().saturating_sub(1))
                };
                walk(&directory, depth, &blocked, &mut files)?;
                files.retain(|file| {
                    pattern
                        .matches_path_with(file.strip_prefix(&base).unwrap().as_std_path(), options)
                });
            }
        }
        anyhow::ensure!(
            !files.is_empty(),
            "Explicit script/hook pattern matched no files (no supported sources): {value}"
        );
        // Each include expands lexically; explicit include order remains authoritative.
        files = files
            .into_iter()
            .map(|file| resolve_source(&file))
            .collect::<anyhow::Result<Vec<_>>>()?;
        // Within an include the prefix is common. Compare UTF-8 bytes with '/' separators.
        #[cfg(not(windows))]
        files.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        #[cfg(windows)]
        files.sort_by_cached_key(|file| file.as_str().replace('\\', "/"));
        // A glob match does not count as an earlier literal.
        files.retain(|file| {
            let repeated = repeats && literal && !literals.insert(file.clone());
            (seen.insert(file.clone()) || repeated) && !excluded(file)
        });
        selected.push(files);
    }
    Ok(selected)
}

/// Routes independent documents within the one configured docs destination.
pub(crate) fn document_directory(
    root: &Utf8Path,
    file: &Utf8Path,
    docs: &Utf8Path,
    config: &crate::yml::ValidatedConfig,
) -> anyhow::Result<Utf8PathBuf> {
    let mut groups = Vec::new();
    for label in config.directories.keys() {
        if !is_scripts(label) {
            continue;
        }
        let source = Utf8PathBuf::from_path_buf(crate::path_safety::resolve_path(
            config.get_path(root, label)?.as_std_path(),
            true,
        )?)
        .map_err(|_| anyhow::anyhow!("Scripts path must be UTF-8"))?;
        if let Ok(relative) = file.strip_prefix(&source) {
            let mut directory = docs.to_owned();
            if !label.eq_ignore_ascii_case("scripts") {
                directory.push(&label["scripts-".len()..]);
            }
            if let Some(parent) = relative.parent() {
                directory.push(parent);
            }
            groups.push(directory);
        }
    }
    anyhow::ensure!(
        groups.len() <= 1,
        "Selected document belongs to overlapping scripts directories: {file}"
    );
    Ok(groups.pop().unwrap_or_else(|| docs.to_owned()))
}
