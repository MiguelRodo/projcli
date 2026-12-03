//! Read-only views over per-attempt evidence; never edits a catalogue or changelog.
use crate::attempt_log::{self, FinalOutputs, InventoryFingerprint, Receipt, Record, Status};
use anyhow::Context;
use camino::Utf8Path;
use serde::Serialize;

/// A bounded newest-first view, serializable for the machine protocol.
#[derive(Serialize)]
pub struct History {
    entries: Vec<Entry>,
}

/// Safe summary fields only: arbitrary configuration, URLs and vendor output are not forwarded.
#[derive(Serialize)]
struct Entry {
    attempt_id: String,
    started_at: String,
    release_version: Option<String>,
    status: String,
    local_only: bool,
    stage: String,
    git: crate::attempt_log::GitOutcome,
    distribution_may_have_started: bool,
    final_files: Option<Files>,
}
/// A verified CSV snapshot is an observation, not proof that files still exist.
#[derive(Serialize)]
struct Files {
    source: &'static str,
    rows: Vec<crate::manifest::ManifestRow>,
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.starts_with("attempt-")
        && id.len() == 32
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
fn terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed")
}

/// The release version of the most recently started production attempt whose local
/// release completed, as projr reads the first BUILDLOG
/// header. A Git-committing build's snapshot stays "unresolved" in a fresh clone until
/// its untracked receipt is committed by the next build, so it counts too; failed and
/// local-only attempts do not.
pub(crate) fn last_completed(root: &Utf8Path) -> anyhow::Result<Option<String>> {
    Ok(read_records(root, None)?
        .entries
        .into_iter()
        .filter(|entry| {
            matches!(entry.status.as_str(), "completed" | "unresolved") && !entry.local_only
        })
        .find_map(|entry| entry.release_version))
}

/// The destinations recorded by the newest completed production attempt for
/// `version`, as projr reads a BUILDLOG entry's
/// resolved archive destinations (SATVILab/projr@5f915ef `R/get-project.R:1-48`).
pub(crate) fn recorded_destinations(
    root: &Utf8Path,
    version: &str,
) -> anyhow::Result<Option<attempt_log::Destinations>> {
    let Some(entry) = read_records(root, None)?.entries.into_iter().find(|entry| {
        matches!(entry.status.as_str(), "completed" | "unresolved")
            && !entry.local_only
            && entry.release_version.as_deref() == Some(version)
    }) else {
        return Ok(None);
    };
    let bytes = attempt_log::read(
        &root
            .join(".projr/attempts")
            .join(format!("{}.json", entry.attempt_id)),
    )?;
    let record: Record = serde_json::from_slice(&bytes).context("Invalid attempt record")?;
    Ok(record.destinations)
}

/// Read summaries or one attempt's exact final rows without configuration, Git, locks or writes.
/// IDs are validated before joining paths. Missing/malformed/linked evidence fails closed;
/// a missing post-Git receipt is unresolved. Limits: 10,000 directory entries, 64 MiB
/// total JSON, 1 MiB per JSON, 16 MiB/100,000 rows per selected CSV; limit is 1..=100.
pub fn read(root: &Utf8Path, attempt: Option<&str>, limit: usize) -> anyhow::Result<History> {
    anyhow::ensure!(
        (1..=100).contains(&limit),
        "History limit must be between 1 and 100"
    );
    let mut history = read_records(root, attempt)?;
    history.entries.truncate(limit);
    Ok(history)
}

// Internal build and restore lookups need every admissible record. The public
// display limit is independent of the directory and byte limits below.
fn read_records(root: &Utf8Path, attempt: Option<&str>) -> anyhow::Result<History> {
    if let Some(id) = attempt {
        anyhow::ensure!(valid_id(id), "Invalid attempt ID");
    }
    let directory = root.join(".projr/attempts");
    let failures = root.join(".projr/logs/local-failures");
    let has_records = crate::yml::configuration_entry_exists(&directory)?;
    if !has_records && !crate::yml::configuration_entry_exists(&failures)? {
        anyhow::ensure!(attempt.is_none(), "Requested attempt does not exist");
        return Ok(History {
            entries: Vec::new(),
        });
    }
    let mut ids = Vec::new();
    if has_records {
        crate::path_safety::resolve_path(directory.as_std_path(), true)?;
        anyhow::ensure!(
            std::fs::symlink_metadata(&directory)?.is_dir(),
            "History is not a directory"
        );
    }
    let listing = if has_records {
        Some(std::fs::read_dir(&directory)?)
    } else {
        None
    };
    for (count, item) in listing.into_iter().flatten().enumerate() {
        anyhow::ensure!(count < 10_000, "History directory exceeds 10,000 entries");
        let name = item?.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if valid_id(id) && attempt.is_none_or(|wanted| wanted == id) {
            ids.push(id.to_owned());
        }
    }

    let mut budget = 64 * 1024 * 1024usize;
    let mut entries = Vec::new();
    for id in ids {
        let bytes = attempt_log::read(&directory.join(format!("{id}.json")))?;
        budget = budget
            .checked_sub(bytes.len())
            .context("History exceeds total JSON read budget")?;
        let record: Record = serde_json::from_slice(&bytes).context("Invalid attempt record")?;
        anyhow::ensure!(
            record.schema_version == 1
                && record.attempt_id == id
                && record.local_build == "completed",
            "Attempt identity/schema mismatch"
        );
        anyhow::ensure!(
            terminal(&record.status)
                || matches!(record.status.as_str(), "in_progress" | "pre_git_snapshot"),
            "Unknown attempt outcome"
        );
        anyhow::ensure!(
            matches!(
                record.stage.as_str(),
                "local_release" | "distribution" | "git" | "end_hooks_and_next_dev"
            ),
            "Unknown attempt stage"
        );
        let started = chrono::DateTime::parse_from_rfc3339(&record.started_at)
            .context("Invalid attempt time")?;
        let version = crate::version::ProjVersion::parse(&record.release_version)
            .context("Invalid release version")?;
        anyhow::ensure!(
            version.dev == 0 && version.to_string(true) == record.release_version,
            "Invalid release version"
        );
        let receipt_path = directory.join(format!("{id}.git.json"));
        let receipt = if crate::yml::configuration_entry_exists(&receipt_path)? {
            let receipt_bytes = attempt_log::read(&receipt_path)?;
            budget = budget
                .checked_sub(receipt_bytes.len())
                .context("History exceeds total JSON read budget")?;
            let value: Receipt =
                serde_json::from_slice(&receipt_bytes).context("Invalid attempt receipt")?;
            anyhow::ensure!(
                value.schema_version == 1
                    && value.attempt_id == id
                    && value.stage == "git_and_finalization"
                    && terminal(&value.status)
                    && record.status == "pre_git_snapshot"
                    && value.snapshot_hash == blake3::hash(&bytes).to_hex().as_str(),
                "Receipt does not match snapshot"
            );
            Some(value)
        } else {
            None
        };
        let status = receipt
            .as_ref()
            .map(|r| r.status.as_str())
            .unwrap_or(&record.status);
        let status = if terminal(status) {
            status.to_owned()
        } else {
            "unresolved".into()
        };
        let outputs = receipt
            .as_ref()
            .and_then(|r| r.final_outputs.as_ref())
            .or(record.final_outputs.as_ref());
        let files = if attempt.is_some() {
            files(root, &id, outputs, &record.release_version)?
        } else {
            None
        };
        let git = receipt.map(|r| r.git).unwrap_or(record.git);
        anyhow::ensure!(
            git.head
                .as_ref()
                .is_none_or(|head| matches!(head.len(), 40 | 64)
                    && head.bytes().all(|b| b.is_ascii_hexdigit())),
            "Invalid recorded Git object ID"
        );
        entries.push((
            started,
            Entry {
                attempt_id: id,
                started_at: record.started_at,
                release_version: Some(record.release_version),
                status,
                git,
                local_only: false,
                stage: record.stage,
                distribution_may_have_started: record.distribution_may_have_started,
                final_files: files,
            },
        ));
    }
    if crate::yml::configuration_entry_exists(&failures)? {
        crate::path_safety::resolve_path(failures.as_std_path(), true)?;
        anyhow::ensure!(
            std::fs::symlink_metadata(&failures)?.is_dir(),
            "Local diagnostics must be a directory"
        );
        for (count, item) in std::fs::read_dir(&failures)?.enumerate() {
            anyhow::ensure!(count < 10_000, "Local diagnostics exceed 10,000 entries");
            let name = item?.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|n| n.strip_suffix(".json"))
                .filter(|id| valid_id(id))
            else {
                continue;
            };
            if attempt.is_some_and(|wanted| wanted != id) {
                continue;
            }
            let bytes = attempt_log::read(&failures.join(format!("{id}.json")))?;
            budget = budget
                .checked_sub(bytes.len())
                .context("History exceeds total JSON read budget")?;
            let value: attempt_log::LocalFailure =
                serde_json::from_slice(&bytes).context("Invalid local failure diagnostic")?;
            anyhow::ensure!(
                value.schema_version == 1
                    && value.attempt_id == id
                    && value.status == "failed"
                    && !value.distribution_may_have_started
                    && matches!(
                        value.stage.as_str(),
                        "preflight" | "local_build" | "finalization" | "publication_preparation"
                    ),
                "Invalid local failure identity/outcome"
            );
            for version in [&value.version_before, &value.version_after]
                .into_iter()
                .flatten()
            {
                anyhow::ensure!(
                    crate::version::ProjVersion::parse(version)
                        .context("Invalid diagnostic version")?
                        .to_string(true)
                        == *version,
                    "Invalid diagnostic version"
                );
            }
            let started = chrono::DateTime::parse_from_rfc3339(&value.started_at)?;
            anyhow::ensure!(
                !entries.iter().any(|(_, entry)| entry.attempt_id == id),
                "Duplicate attempt identity"
            );
            entries.push((
                started,
                Entry {
                    attempt_id: value.attempt_id,
                    started_at: value.started_at,
                    release_version: None,
                    status: "failed".into(),
                    git: crate::attempt_log::GitOutcome::requested(false, false),
                    distribution_may_have_started: false,
                    final_files: None,
                    local_only: true,
                    stage: value.stage,
                },
            ));
        }
    }
    if attempt.is_some() {
        anyhow::ensure!(entries.len() == 1, "Requested attempt does not exist");
    }
    entries.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.attempt_id.cmp(&a.1.attempt_id))
    });
    Ok(History {
        entries: entries.into_iter().map(|(_, entry)| entry).collect(),
    })
}
fn files(
    root: &Utf8Path,
    id: &str,
    outputs: Option<&FinalOutputs>,
    version: &str,
) -> anyhow::Result<Option<Files>> {
    let Some(outputs) = outputs else {
        return Ok(None);
    };
    if outputs.rows.is_some() {
        anyhow::ensure!(
            outputs.status == Status::Completed,
            "Final observation did not complete"
        );
        return Ok(Some(Files {
            source: "retained_csv",
            rows: attempt_log::final_rows(root, id, outputs, version)?,
        }));
    }
    // Old records only have fingerprints: use historical rows only on an exact match.
    let Some(expected) = outputs
        .inventory
        .as_ref()
        .filter(|_| outputs.status == Status::Completed)
    else {
        return Ok(None);
    };
    // Before the first store write, a projr-written root manifest.csv holds history.
    let store = crate::manifest_store::project_store(root);
    let legacy = root.join("manifest.csv");
    let candidates: Vec<crate::manifest::ManifestRow> = if crate::manifest_store::ready(&store)? {
        crate::manifest_store::read(&store, None, Some(version))?
    } else if crate::yml::configuration_entry_exists(&legacy)? {
        let bytes = attempt_log::read_bounded(&legacy, attempt_log::FINAL_CSV_LIMIT)?;
        crate::manifest_csv::decode_bounded(&bytes, attempt_log::FINAL_ROW_LIMIT)?
            .into_iter()
            .filter(|row| row.version == version)
            .collect()
    } else {
        return Ok(None);
    };
    let rows: Vec<_> = candidates
        .into_iter()
        .filter(|row| expected.labels.contains(&row.label))
        .collect();
    anyhow::ensure!(
        rows.len() <= attempt_log::FINAL_ROW_LIMIT,
        "Project manifest rows exceed the history row limit"
    );
    if InventoryFingerprint::capture(&rows, version)? != *expected {
        return Ok(None);
    }
    Ok(Some(Files {
        source: "project_manifest",
        rows,
    }))
}

// Escape untrusted filenames as literal table text, retaining Unicode without raw markup/control bytes.
fn literal(text: &str) -> String {
    let mut result = String::new();
    for c in text.chars() {
        if c.is_control() {
            result.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else if c.is_ascii_punctuation() {
            result.push_str(&format!("&#{};", c as u32));
        } else {
            result.push(c)
        }
    }
    result
}
impl History {
    /// Generate human-readable Markdown from the same safe projection as machine JSON.
    /// No file is written; unavailable final rows and unresolved attempts remain explicit.
    pub fn markdown(&self) -> String {
        let mut text = String::from(
            "# Build history\n\n| Attempt | Started | Release | Outcome |\n| --- | --- | --- | --- |\n",
        );
        for entry in &self.entries {
            text.push_str(&format!(
                "| {} | {} | {} | {} |\n",
                entry.attempt_id,
                entry.started_at,
                entry
                    .release_version
                    .as_deref()
                    .unwrap_or("no successful release"),
                entry.status
            ));
        }
        for entry in &self.entries {
            text.push_str(&format!("\n## {}\n\n", entry.attempt_id));
            if let Some(files) = &entry.final_files {
                text.push_str(&format!(
                    "Final observation ({}):\n\n| Label | File | MD5 |\n| --- | --- | --- |\n",
                    literal(files.source)
                ));
                for row in &files.rows {
                    text.push_str(&format!(
                        "| {} | {} | {} |\n",
                        literal(&row.label),
                        literal(&row.r#fn),
                        literal(&row.hash)
                    ));
                }
                text.push('\n');
            } else {
                text.push_str("Final rows not loaded or unavailable; use --attempt for details.\n");
            }
        }
        text
    }
}
