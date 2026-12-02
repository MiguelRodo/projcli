//! Compare the final directories of an executed checkout to a recorded release inventory.
use crate::{get, paths::is_managed_output};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Local comparison against the release manifest at one exact build version.
#[derive(Serialize)]
pub struct Comparison {
    /// Recorded build version with its leading `v`.
    pub version: String,
    /// True only when every directory matches and at least one was compared.
    pub exact: bool,
    /// Totals for each output or documentation label, sorted by label.
    pub directories: Vec<DirectoryComparison>,
    /// File details in label and relative path order.
    pub files: Vec<FileComparison>,
}

/// Result for one directory. Counts are absent when no baseline file list is available.
#[derive(Serialize)]
pub struct DirectoryComparison {
    /// Logical output or documentation label.
    pub label: String,
    /// `compared`, `missing_directory`, `extra_directory` or `unrecorded`.
    pub status: &'static str,
    /// True when the directory exists and its complete file list matches.
    pub exact: bool,
    /// File counts, flattened into this directory's result when known.
    #[serde(flatten)]
    pub counts: Option<FileCounts>,
}

/// Number of files with each comparison status.
#[derive(Default, Serialize)]
pub struct FileCounts {
    /// Same relative path and MD5.
    pub identical: usize,
    /// Same path with a different MD5.
    pub changed: usize,
    /// Recorded path absent from the current checkout.
    pub missing: usize,
    /// Current path absent from the recorded directory.
    pub extra: usize,
}

/// Status of a single relative path in a directory with a known baseline or a new label.
#[derive(Serialize)]
pub struct FileComparison {
    /// Logical directory label.
    pub label: String,
    /// Slash-separated path within the directory.
    pub path: String,
    /// `identical`, `changed`, `missing` or `extra`.
    pub status: &'static str,
}

/// Load the effective configuration from a specific checkout.
fn configuration(root: &Utf8Path, profile: Option<&str>) -> Result<serde_json::Value> {
    let profiles = crate::run_context::select_profiles(profile, root)?;
    crate::yml::require_active_configuration_for_profiles(root, &profiles)?;
    crate::yml::get_combined_yml(Some(&profiles.join(",")), root)
}

/// Read labels from the recorded configuration, or use current declarations
/// and the exact release's index for builds without a saved configuration.
fn baseline_labels(
    baseline: &Utf8Path,
    source: &get::Source,
    version: &str,
    profile: Option<&str>,
) -> Result<BTreeSet<String>> {
    let log = baseline.join(".projr/BUILDLOG.md");
    let record = if crate::yml::configuration_entry_exists(&log)? {
        get::buildlog_record(&crate::fs_utils::read_managed_text(&log)?, Some(version))?
    } else {
        None
    };
    let saved = record
        .as_ref()
        .and_then(|record| record.yml.as_ref())
        .and_then(|yml| yml.get("directories"));
    let mut labels = BTreeSet::new();
    if let Some(dirs) = saved {
        labels.extend(
            dirs.as_object()
                .context("Invalid recorded directories")?
                .keys()
                .cloned(),
        );
    } else {
        let raw = configuration(baseline, profile)?;
        if let Some(dirs) = raw.get("directories") {
            labels.extend(
                dirs.as_object()
                    .context("Invalid baseline directories")?
                    .keys()
                    .cloned(),
            );
        }
        labels.extend(get::labels_at(source, version)?);
    }
    labels.retain(|label| is_managed_output(label));
    Ok(labels)
}

/// Compare the current configured final output and docs directories under `root`
/// against the exact `version` in the local `baseline` project. An optional
/// profile selects checkout configuration when a recorded one is unavailable.
/// Both paths identify existing project directories. The caller supplies a
/// completed build's baseline checkout when its label declarations changed.
///
/// Compares release-manifest MD5s and relative paths. A missing file list
/// produces an unrecorded label. Malformed records, unreadable files and
/// unsafe directory mappings return an error. No analysis or transfer runs.
pub fn compare(
    root: &Utf8Path,
    baseline: &Utf8Path,
    version: &str,
    profile: Option<&str>,
) -> Result<Comparison> {
    let root = crate::resolve_project_root(Some(root))?;
    let baseline = crate::resolve_project_root(Some(baseline))?;
    let version = get::check_version(version)?;
    let source = get::metadata_source(&baseline);
    let recorded = baseline_labels(&baseline, &source, &version, profile)?;
    let config = crate::restore::projected_config(&configuration(&root, profile)?, &root)?;
    let mut current = BTreeMap::new();
    for label in config
        .directories
        .keys()
        .filter(|label| is_managed_output(label))
    {
        let path = config.get_path(&root, label)?;
        let path = crate::path_safety::resolve_path(path.as_std_path(), true)?;
        anyhow::ensure!(
            path.starts_with(&root),
            "Comparison directory must be inside the checkout: {label}"
        );
        current.insert(label.clone(), Utf8PathBuf::try_from(path)?);
    }
    get::check_destinations(
        Some(&root),
        &current.values().cloned().collect::<Vec<_>>(),
        &[],
    )?;
    let labels: BTreeSet<_> = recorded.iter().chain(current.keys()).collect();
    let mut directories = Vec::new();
    let mut files = Vec::new();
    for label in labels {
        let expected = if recorded.contains(label) {
            get::snapshot(&source.store, &source.csv, label, &version)?.and_then(|s| s.files)
        } else {
            Some(Vec::new())
        };
        let Some(expected) = expected else {
            directories.push(DirectoryComparison {
                label: label.clone(),
                status: "unrecorded",
                exact: false,
                counts: None,
            });
            continue;
        };
        let path = current.get(label);
        let exists = path
            .map(|path| path.try_exists())
            .transpose()?
            .unwrap_or(false);
        let actual = match path {
            Some(path) if exists => get::hash_dir(path, label)?,
            _ => Vec::new(),
        };
        let status = if !recorded.contains(label) {
            "extra_directory"
        } else if !exists {
            "missing_directory"
        } else {
            "compared"
        };
        let counts = compare_files(label, &expected, &actual, &mut files);
        let exact = status == "compared" && counts.changed + counts.extra + counts.missing == 0;
        directories.push(DirectoryComparison {
            label: label.clone(),
            status,
            exact,
            counts: Some(counts),
        });
    }
    let exact = !directories.is_empty() && directories.iter().all(|directory| directory.exact);
    Ok(Comparison {
        version,
        exact,
        directories,
        files,
    })
}

fn compare_files(
    label: &str,
    expected: &get::Files,
    actual: &get::Files,
    files: &mut Vec<FileComparison>,
) -> FileCounts {
    let mut paths = BTreeMap::new();
    for (path, hash) in expected {
        paths.insert(path, (Some(hash), None));
    }
    for (path, hash) in actual {
        paths.entry(path).or_default().1 = Some(hash);
    }
    let mut counts = FileCounts::default();
    for (path, hashes) in paths {
        let (count, status) = match hashes {
            (None, _) => (&mut counts.extra, "extra"),
            (_, None) => (&mut counts.missing, "missing"),
            (a, b) if a != b => (&mut counts.changed, "changed"),
            _ => (&mut counts.identical, "identical"),
        };
        *count += 1;
        files.push(FileComparison {
            label: label.to_owned(),
            path: path.clone(),
            status,
        });
    }
    counts
}
