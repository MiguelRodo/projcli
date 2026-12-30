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
    /// Same relative path and digest.
    pub identical: usize,
    /// Same path with a different digest.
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

/// A comparison accepts overrides. A replay already has the complete selection.
#[derive(Clone, Copy)]
pub(crate) enum Profiles<'a> {
    Query(Option<&'a str>),
    Recorded(&'a [String]),
}

/// Load the effective configuration from a specific checkout.
fn configuration(root: &Utf8Path, profile: Profiles<'_>) -> Result<serde_json::Value> {
    let selected;
    let profiles = match profile {
        Profiles::Query(value) => {
            selected = crate::run_context::configuration_profiles_from(root, value)?;
            &selected
        }
        Profiles::Recorded(names) => names,
    };
    crate::yml::require_active_configuration_for_profiles(root, profiles)?;
    crate::yml::get_combined_yml(Some(&profiles.join(",")), root)
}

/// Preserve the spelling needed for exact snapshot lookup, including legacy data rows.
fn output_labels(labels: impl IntoIterator<Item = String>) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for label in labels {
        let logical =
            if label.eq_ignore_ascii_case("data") || label.eq_ignore_ascii_case("output-r-data") {
                "output-r-data".to_owned()
            } else if is_managed_output(&label) {
                label.clone()
            } else {
                continue;
            };
        anyhow::ensure!(
            result.insert(logical, label).is_none(),
            "Ambiguous output label in release inventory or declarations"
        );
    }
    Ok(result)
}

fn declarations(raw: &serde_json::Value) -> Result<BTreeMap<String, String>> {
    let Some(dirs) = raw.get("directories") else {
        return Ok(BTreeMap::new());
    };
    output_labels(
        dirs.as_object()
            .context("Invalid baseline directories")?
            .keys()
            .cloned(),
    )
}

/// Read labels from the recorded configuration, or use checkout declarations
/// and the exact release's index for builds without a saved configuration.
fn baseline_labels(
    baseline: &Utf8Path,
    source: &get::Source,
    version: &str,
    profile: Profiles<'_>,
) -> Result<BTreeMap<String, String>> {
    let record = match get::local_buildlog_path(baseline)? {
        Some(path) => {
            get::buildlog_record(&crate::fs_utils::read_managed_text(path)?, Some(version))?
        }
        None => None,
    };
    let saved = record
        .as_ref()
        .and_then(|r| r.yml.as_ref())
        .filter(|yml| yml.get("directories").is_some());
    let mut labels = match saved {
        Some(yml) => declarations(yml)?,
        None => declarations(&configuration(baseline, profile)?)?,
    };
    for (logical, spelling) in output_labels(get::labels_at(source, version)?)? {
        if saved.is_none() || labels.contains_key(&logical) {
            labels.insert(logical, spelling);
        }
    }
    Ok(labels)
}

fn current_directories(
    root: &Utf8Path,
    profile: Profiles<'_>,
) -> Result<BTreeMap<String, Utf8PathBuf>> {
    if matches!(profile, Profiles::Query(None))
        && let Some(captured) = crate::run_context::captured_directories(root)?
    {
        return Ok(captured);
    }
    let raw = configuration(root, profile)?;
    let config = crate::yml::ProjConfig {
        directories: match raw.get("directories") {
            Some(dirs) => {
                serde_json::from_value(dirs.clone()).context("Invalid directory declarations")?
            }
            None => Default::default(),
        },
        ..Default::default()
    }
    .validate_and_resolve(root, false)?;
    config
        .directories
        .keys()
        .map(|label| Ok((label.clone(), config.get_path(root, label)?)))
        .collect()
}

/// A release's logical labels and exact Git-recorded snapshot identities and files.
pub(crate) struct Baseline {
    version: String,
    labels: BTreeMap<String, RecordedOutput>,
}

struct RecordedOutput {
    spelling: String,
    id: Option<String>,
    files: Option<get::Files>,
}

impl Baseline {
    /// Read the expected labels and files from the selected release checkout.
    pub(crate) fn read(root: &Utf8Path, version: &str, profile: Profiles<'_>) -> Result<Self> {
        let version = get::check_version(version)?;
        let source = get::metadata_source(root);
        let mut labels = BTreeMap::new();
        for (logical, spelling) in baseline_labels(root, &source, &version, profile)? {
            let snapshot =
                get::snapshot(&source.store, &source.csv, &spelling, &version)?.unwrap_or_default();
            labels.insert(
                logical,
                RecordedOutput {
                    spelling,
                    id: snapshot.id,
                    files: snapshot.files,
                },
            );
        }
        Ok(Self { version, labels })
    }

    /// Only snapshots with a recorded identity can be verified against archive metadata.
    pub(crate) fn needs_archive(&self) -> bool {
        self.labels
            .values()
            .any(|s| s.id.is_some() && s.files.is_none())
    }

    /// An exact archive entry must agree with Git. Other versions can provide
    /// the same immutable snapshot even if the archive lacks the original version.
    pub(crate) fn recover(&mut self, source: &get::Source) -> Result<()> {
        for recorded in self.labels.values_mut() {
            let label = &recorded.spelling;
            let Some(id) = recorded.id.as_deref() else {
                continue;
            };
            let exact = get::snapshot(&source.store, &source.csv, label, &self.version)?;
            if let Some(remote) = exact {
                anyhow::ensure!(
                    remote.id.as_deref() == Some(id),
                    "Project and archive disagree about {label} at {}",
                    self.version
                );
                if recorded.files.is_none() {
                    recorded.files = remote.files;
                }
            }
            if recorded.files.is_none() {
                recorded.files = get::matching_files(source, label, id)?;
            }
        }
        Ok(())
    }
}

/// Compare the current configured final output and docs directories under `root`
/// against the exact `version` in the local `baseline` project. An optional
/// profile selects checkout configuration when a recorded one is unavailable.
/// Both paths identify existing project directories. The caller supplies a
/// completed build's baseline checkout when its label declarations changed.
///
/// Compares release-manifest digests and relative paths. A missing file list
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
    let profile = Profiles::Query(profile);
    compare_baseline(&root, Baseline::read(&baseline, version, profile)?, profile)
}

/// Compare execution results to the file lists captured before replay.
pub(crate) fn compare_baseline(
    root: &Utf8Path,
    baseline: Baseline,
    profile: Profiles<'_>,
) -> Result<Comparison> {
    let Baseline {
        version,
        labels: recorded,
    } = baseline;
    let mut current = BTreeMap::new();
    for (label, path) in current_directories(root, profile)?
        .into_iter()
        .filter(|(label, _)| is_managed_output(label))
    {
        let path = crate::path_safety::resolve_path(path.as_std_path(), true)?;
        anyhow::ensure!(
            path.starts_with(root),
            "Comparison directory must be inside the checkout: {label}"
        );
        current.insert(label.clone(), Utf8PathBuf::try_from(path)?);
    }
    get::check_destinations(
        Some(root),
        &current.values().cloned().collect::<Vec<_>>(),
        &[],
    )?;
    let labels: BTreeSet<_> = recorded.keys().chain(current.keys()).collect();
    let mut directories = Vec::new();
    let mut files = Vec::new();
    for label in labels {
        let empty = Vec::new();
        let expected = match recorded.get(label) {
            Some(snapshot) => snapshot.files.as_ref(),
            None => Some(&empty),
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
            Some(path) if exists => get::hash_dir_like(path, label, expected)?,
            _ => Vec::new(),
        };
        let status = if !recorded.contains_key(label) {
            "extra_directory"
        } else if !exists {
            "missing_directory"
        } else {
            "compared"
        };
        let counts = compare_files(label, expected, &actual, &mut files);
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
