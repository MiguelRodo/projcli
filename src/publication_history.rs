//! Paired directory and completed-build records at an ordinary publication destination.
use anyhow::Context;
use camino::Utf8Path;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeSet;

pub(crate) const DIRS: &str = "VERSION-history.csv";
pub(crate) const BUILDS: &str = "BUILD-history.csv";
pub(crate) const SUMMARY: &str = "Version summary (read by projr)";
const LIMIT: u64 = 16 * 1024 * 1024;
const DIR_FIELDS: &[&str] = &[
    "build_version",
    "run_id",
    "directory",
    "directory_version",
    "availability",
    "status",
    "basis",
    "verified_at",
    "asset",
];
const BUILD_FIELDS: &[&str] = &[
    "build_version",
    "run_id",
    "started_at",
    "finished_at",
    "published_at",
    "source_commit",
    "source_branch",
    "source_upstream",
    "source_git_remotes",
];

/// A directory selection and the copy made available by one build.
#[derive(Clone, Deserialize, Serialize, Default)]
pub(crate) struct Directory {
    pub(crate) build_version: String,
    pub(crate) run_id: String,
    pub(crate) directory: String,
    pub(crate) directory_version: String,
    pub(crate) availability: String,
    pub(crate) status: String,
    pub(crate) basis: String,
    pub(crate) verified_at: String,
    pub(crate) asset: String,
}

/// A completed destination publication. New records omit repository URLs.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Build {
    pub(crate) build_version: String,
    pub(crate) run_id: String,
    pub(crate) started_at: String,
    pub(crate) finished_at: String,
    pub(crate) published_at: String,
    pub(crate) source_commit: String,
    pub(crate) source_branch: String,
    pub(crate) source_upstream: String,
    pub(crate) source_git_remotes: String,
}

/// Decoded preflight records and content identities for detecting intervening writes.
#[derive(Clone, Default)]
pub(crate) struct History {
    dirs: Vec<Directory>,
    builds: Vec<Build>,
    seen: [Option<blake3::Hash>; 3],
}

/// Preflight history of one local latest destination, without raw remote data.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Token {
    seen: [Option<String>; 3],
    builds: String,
    pub(crate) inventory: String,
}

// A successful send appends one completed build and can rewrite old directory rows.
fn build_digest(builds: &[Build]) -> anyhow::Result<String> {
    let mut hash = blake3::Hasher::new();
    serde_json::to_writer(&mut hash, builds)?;
    Ok(hash.finalize().to_hex().to_string())
}

fn read(base: &Utf8Path, name: &str) -> anyhow::Result<Option<Vec<u8>>> {
    let path = base.join(name);
    crate::path_safety::validate_native_names(base, name, false)?;
    crate::path_safety::resolve_path(path.as_std_path(), true)?;
    match std::fs::symlink_metadata(&path) {
        Ok(_) => Ok(Some(crate::fs_utils::read_managed_bounded(&path, LIMIT)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("Cannot inspect {path}")),
    }
}

fn decode<T: DeserializeOwned>(
    bytes: Option<&[u8]>,
    fields: &[&str],
    name: &str,
) -> anyhow::Result<Vec<T>> {
    let Some(bytes) = bytes else {
        return Ok(vec![]);
    };
    let mut reader = csv::Reader::from_reader(bytes);
    let header = reader.headers()?;
    anyhow::ensure!(
        header.len() == fields.len()
            && fields
                .iter()
                .all(|key| header.iter().any(|cell| cell == *key)),
        "Unexpected columns in {name}"
    );
    reader
        .deserialize()
        .collect::<Result<Vec<T>, _>>()
        .with_context(|| format!("Invalid {name}"))
}

fn encode<T: Serialize>(rows: &[T], fields: &[&str]) -> anyhow::Result<Vec<u8>> {
    let mut writer = csv::WriterBuilder::new()
        .has_headers(false)
        .quote_style(csv::QuoteStyle::Always)
        .from_writer(Vec::new());
    writer.write_record(fields)?;
    for row in rows {
        writer.serialize(row)?;
    }
    let bytes = writer.into_inner()?;
    anyhow::ensure!(
        bytes.len() as u64 <= LIMIT,
        "Destination publication history exceeds the metadata limit"
    );
    Ok(bytes)
}

impl History {
    /// Read both tables without creating the destination. Incomplete directory rows
    /// are permitted. Every completed build must have corresponding directory rows.
    pub(crate) fn capture(base: &Utf8Path) -> anyhow::Result<Self> {
        let d = read(base, DIRS)?;
        let b = read(base, BUILDS)?;
        anyhow::ensure!(b.is_none() || d.is_some(), "{BUILDS} exists without {DIRS}");
        let dirs: Vec<Directory> = decode(d.as_deref(), DIR_FIELDS, DIRS)?;
        let builds: Vec<Build> = decode(b.as_deref(), BUILD_FIELDS, BUILDS)?;
        let mut entries = BTreeSet::new();
        let mut dir_versions = std::collections::BTreeMap::new();
        for row in &dirs {
            anyhow::ensure!(
                !row.run_id.is_empty()
                    && !row.directory.is_empty()
                    && entries.insert((&row.run_id, &row.directory)),
                "Missing or duplicate directory identity in {DIRS}"
            );
            let version = |text: &str| crate::local_remote::version_numbers(text).is_some();
            anyhow::ensure!(
                version(&row.build_version),
                "Invalid build version in {DIRS}"
            );
            let valid = match row.availability.as_str() {
                "not_published" => row.directory_version.is_empty() && row.status.is_empty(),
                "available" | "replaced" | "empty" => {
                    matches!(
                        row.status.as_str(),
                        "trusted" | "verified" | "needs_checking"
                    ) && (version(&row.directory_version)
                        || row.directory_version.is_empty() && row.status == "needs_checking")
                }
                _ => false,
            };
            anyhow::ensure!(
                valid,
                "Invalid directory availability, version or status in {DIRS}"
            );
            if let Some(previous) = dir_versions.insert(&row.run_id, &row.build_version) {
                anyhow::ensure!(
                    previous == &row.build_version,
                    "Inconsistent build version in {DIRS}"
                );
            }
        }
        let mut runs = BTreeSet::new();
        for row in &builds {
            anyhow::ensure!(
                runs.insert(&row.run_id)
                    && dir_versions.get(&row.run_id) == Some(&&row.build_version),
                "Missing or inconsistent directory records for a build in {BUILDS}"
            );
        }
        Ok(Self {
            dirs,
            builds,
            seen: [
                d.as_deref().map(blake3::hash),
                b.as_deref().map(blake3::hash),
                read(base, "VERSION")?.as_deref().map(blake3::hash),
            ],
        })
    }

    /// Save the exact history bytes or absence and the ordered completed builds.
    pub(crate) fn token(&self, inventory: String) -> anyhow::Result<Token> {
        Ok(Token {
            seen: self.seen.map(|hash| hash.map(|h| h.to_hex().to_string())),
            builds: build_digest(&self.builds)?,
            inventory,
        })
    }

    /// Under the writer claim, allow the original generation or this build's
    /// still-latest completed publication. A partial history is a conflict.
    pub(crate) fn retry_completed(
        &self,
        expected: &Token,
        build: &Build,
        planned: Option<&[String; 3]>,
    ) -> anyhow::Result<bool> {
        let seen = self.seen.map(|hash| hash.map(|h| h.to_hex().to_string()));
        if planned.is_none()
            && seen == expected.seen
            && build_digest(&self.builds)? == expected.builds
        {
            anyhow::ensure!(
                !self.builds.iter().any(|prior| prior.run_id == build.run_id),
                "Destination already recorded this build at preflight"
            );
            return Ok(false);
        }
        // The sender decides which labels advance, keep an older advertisement
        // or remain unadvertised. Reconstructing those choices from changed
        // destination records could validate two mutually consistent edits.
        let conflict = "Destination history changed since this build's preflight";
        let (last, prior) = self.builds.split_last().context(conflict)?;
        let mut completed = build.clone();
        completed.published_at.clone_from(&last.published_at);
        anyhow::ensure!(
            last == &completed
                && build_digest(prior)? == expected.builds
                && planned.is_some_and(|hashes| seen == hashes.clone().map(Some)),
            conflict
        );
        Ok(true)
    }

    /// Check the observed bytes and absence under the destination's writer claim.
    pub(crate) fn verify(&self, base: &Utf8Path) -> anyhow::Result<()> {
        for (name, expected) in [DIRS, BUILDS, "VERSION"].into_iter().zip(self.seen) {
            anyhow::ensure!(
                read(base, name)?.as_deref().map(blake3::hash) == expected,
                "Destination {name} changed since preflight"
            );
        }
        Ok(())
    }

    /// Write directory history, then the completed build, then the readable summary.
    pub(crate) fn publish(
        mut self,
        base: &Utf8Path,
        publication: (&Build, &[String]),
        mut records: Vec<Directory>,
        latest: bool,
        legacy: &str,
        pending: Option<&mut crate::pending_publication::Pending>,
    ) -> anyhow::Result<()> {
        let (build, eligible) = publication;
        let completed: BTreeSet<_> = self.builds.iter().map(|b| &b.run_id).collect();
        anyhow::ensure!(
            !completed.contains(&build.run_id),
            "Destination already records this build UUID"
        );
        self.dirs.retain(|row| completed.contains(&row.run_id));
        for row in &mut records {
            row.build_version.clone_from(&build.build_version);
            row.run_id.clone_from(&build.run_id);
            let prior = if !row.directory_version.is_empty()
                && row.directory_version != build.build_version
            {
                self.dirs.iter().rev().find(|p| {
                    p.directory == row.directory
                        && p.directory_version == row.directory_version
                        && p.availability != "not_published"
                        && p.status == row.status
                })
            } else {
                None
            };
            if let Some(p) = prior {
                row.directory_version.clone_from(&p.directory_version);
                row.status.clone_from(&p.status);
                row.basis.clone_from(&p.basis);
                row.verified_at.clone_from(&p.verified_at);
                if row.asset.is_empty() {
                    row.asset.clone_from(&p.asset);
                }
            }
            if latest {
                for old in self.dirs.iter_mut().filter(|old| {
                    old.directory == row.directory
                        && old.directory_version != row.directory_version
                        && matches!(old.availability.as_str(), "available" | "empty")
                }) {
                    old.availability = "replaced".into();
                }
            }
        }
        for label in eligible {
            if label != "project"
                && !crate::script_selection::is_scripts(label)
                && !records.iter().any(|row| &row.directory == label)
            {
                records.push(Directory {
                    build_version: build.build_version.clone(),
                    run_id: build.run_id.clone(),
                    directory: label.clone(),
                    availability: "not_published".into(),
                    ..Default::default()
                });
            }
        }
        self.dirs.extend(records);
        let mut completed = build.clone();
        completed.published_at = chrono::Utc::now().to_rfc3339();
        self.builds.push(completed);
        let dirs = encode(&self.dirs, DIR_FIELDS)?;
        let builds = encode(&self.builds, BUILD_FIELDS)?;
        let summary = self.summary(legacy)?;
        self.verify(base)?;
        if latest && let Some(pending) = pending {
            pending.expect_latest(base, [&dirs, &builds, summary.as_bytes()])?;
        }
        crate::publication::write_bytes(&base.join(DIRS), &dirs)?;
        anyhow::ensure!(
            read(base, BUILDS)?.as_deref().map(blake3::hash) == self.seen[1],
            "Destination build history changed before completion"
        );
        crate::publication::write_bytes(&base.join(BUILDS), &builds)?;
        crate::publication::write_bytes(&base.join("VERSION"), summary.as_bytes())
    }

    fn summary(&self, legacy: &str) -> anyhow::Result<String> {
        let mut summary = String::from(
            "Generated by projcli after publication.\n\nDirectory history in VERSION-history.csv. Build history in BUILD-history.csv.\n\nRecent builds (UTC)\n===================\n",
        );
        for item in self.builds.iter().rev().take(10) {
            // Remote history may contain unrestricted text. Only show valid versions
            // and timestamps here, so no text can inject a summary advertisement.
            if crate::local_remote::version_numbers(&item.build_version).is_some()
                && let Ok(time) = chrono::DateTime::parse_from_rfc3339(&item.published_at)
            {
                summary.push_str(&format!(
                    "{}  {}\n",
                    item.build_version,
                    time.to_utc().format("%FT%TZ")
                ));
            }
        }
        summary.push_str(&format!("\n{SUMMARY}\n{}\n", "=".repeat(SUMMARY.len())));
        summary.push_str(legacy);
        anyhow::ensure!(
            summary.len() as u64 <= LIMIT,
            "Destination VERSION exceeds the metadata limit"
        );
        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_limit_includes_the_generated_header() {
        let history = History::default();
        let header = history.summary("").unwrap().len();
        let mut legacy = "0".repeat(LIMIT as usize - header);
        assert_eq!(history.summary(&legacy).unwrap().len() as u64, LIMIT);
        legacy.push('0');
        assert!(history.summary(&legacy).is_err());
    }
}
