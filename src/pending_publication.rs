//! Push-first publication receipts (projr 0.16.0 `R/publication-retry.R`,
//! SATVILab/projr@e619101f).
//!
//! A production build that commits and pushes sends its archives after the
//! build commit has been pushed. Between the commit and the last upload, an
//! untracked receipt under `.projr/pending-publications/<build-uuid>/` records
//! which destinations are still pending, so an interrupted publication is
//! visible and is never silently skipped by a later build. The receipt holds
//! only data: no credentials, URLs or command arguments (the Git remote is a
//! digest of its credential-free URL).
//!
//! Beside it, `files/` freezes what the build publishes, as projr's
//! `.pub_pending_start` does: every label's CSV-selected files, the build's
//! `.projr/manifests` and `CHANGELOG.md`. The first send and every
//! `proj publish retry` read only that copy, so a retry sends exactly the
//! bytes the build recorded.
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::{fs, io::Write};

/// The checkout-relative directory holding pending receipts.
pub(crate) const DIRECTORY: &str = ".projr/pending-publications";
const FILE: &str = "publication.json";
/// The frozen payload inside a receipt directory.
const PAYLOAD: &str = "files";
const LIMIT: u64 = 1_048_576;

/// The progress of one destination group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    /// Not yet entered.
    Pending,
    /// Entered; the remote may have changed.
    Started,
    /// Returned successfully.
    Done,
}

/// Nonempty provider groups in the order used to record and retry sends.
pub(crate) fn groups<'a>(local: usize, github: usize) -> impl Iterator<Item = (&'a str, usize)> {
    let groups: [(&'a str, usize); 2] = [("ordinary_local", local), ("github_release", github)];
    groups.into_iter().filter(|(_, targets)| *targets > 0)
}

/// One provider operation of the build's publication plan.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Destination {
    pub(crate) provider: String,
    pub(crate) targets: usize,
    pub(crate) state: State,
}

/// The Git publication a receipt belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GitTarget {
    pub(crate) branch: String,
    pub(crate) remote: String,
    pub(crate) reference: String,
    /// BLAKE3 of the remote's push URL without user information.
    pub(crate) remote_id: String,
    pub(crate) commit: String,
    /// The `v<version>` tag pushed with the commit (`build.git.tag`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) version_tag: Option<String>,
}

/// `publication.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    pub(crate) format: u32,
    pub(crate) id: String,
    pub(crate) attempt_id: String,
    pub(crate) version: String,
    pub(crate) git: GitTarget,
    pub(crate) destinations: Vec<Destination>,
    /// What `proj publish retry` needs to rebuild the same publication.
    /// Absent in receipts written before retry existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) retry: Option<Retry>,
}

impl Receipt {
    /// Older writers saved both sets of history only for latest destinations.
    fn valid_groups(&self) -> bool {
        !self.destinations.is_empty()
            && self.destinations.iter().all(|group| {
                group.provider != "ordinary_local"
                    || group.state != State::Done
                    || self.retry.as_ref().is_none_or(|retry| {
                        retry.expected_local_history.len() == retry.local_history.len()
                    })
            })
    }
}

/// The build context a retry restores; data only.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Retry {
    /// The selected projr profile, if any.
    pub(crate) profile: Option<String>,
    /// The checkout `HEAD` text the build's `@branch` placeholder used.
    pub(crate) head: Option<String>,
    pub(crate) started_at: String,
    pub(crate) finished_at: String,
    pub(crate) source_branch: String,
    /// The build's one-off archive request.
    pub(crate) archive: crate::one_off_archive::OneOffArchives,
    /// BLAKE3 of the destinations' send settings, local histories and GitHub latest catalogs.
    pub(crate) plan: String,
    /// Local histories in plan order. Keep the wire keys and plan digest
    /// compatible with receipts containing only latest destinations.
    #[serde(rename = "latest", default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) local_history: Vec<crate::publication_history::Token>,
    /// GitHub latest Release and asset fingerprints in send-plan order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) github_latest: Vec<String>,
    /// Expected directory history, build history and VERSION hashes by local base digest.
    #[serde(
        rename = "expected_latest",
        default,
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub(crate) expected_local_history: BTreeMap<String, [String; 3]>,
    /// BLAKE3 of the frozen payload.
    pub(crate) files: String,
}

fn local_key(base: &Utf8Path) -> String {
    blake3::hash(base.as_str().as_bytes()).to_hex().to_string()
}

impl Retry {
    /// The writer's intended metadata for this destination, absent before sending.
    pub(crate) fn expected_history(&self, base: &Utf8Path) -> Option<&[String; 3]> {
        self.expected_local_history.get(&local_key(base))
    }
}

/// A saved receipt and its directory.
pub(crate) struct Pending {
    path: Utf8PathBuf,
    receipt: Receipt,
}

fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            matches!(i, 8 | 13 | 18 | 23) == (b == b'-') && (b == b'-' || b.is_ascii_hexdigit())
        })
}

/// The pending directory, refusing a link anywhere on its path.
fn root_directory(root: &Utf8Path) -> Result<Utf8PathBuf> {
    let path = root.join(DIRECTORY);
    crate::path_safety::resolve_path(path.as_std_path(), true)
        .context("The pending publication directory must not be a link")?;
    Ok(path)
}

fn receipt_bytes(receipt: &Receipt) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec_pretty(receipt)?;
    anyhow::ensure!(
        bytes.len() as u64 <= LIMIT,
        "Pending receipt is too large (limit {LIMIT} bytes)"
    );
    Ok(bytes)
}

fn check_send_capacity(receipt: &Receipt) -> Result<()> {
    let mut full = receipt.clone();
    if let Some(retry) = &mut full.retry
        && !retry.local_history.is_empty()
    {
        // Pending and started are equally long. Only the fixed-width BLAKE3 entries grow.
        let hashes = std::array::from_fn(|_| "0".repeat(64));
        retry.expected_local_history = (0..retry.local_history.len())
            .map(|i| (format!("{i:064x}"), hashes.clone()))
            .collect();
        receipt_bytes(&full).context("Cannot fit all local history hashes before push")?;
    }
    Ok(())
}

fn write_private(path: &Utf8Path, receipt: &Receipt) -> Result<()> {
    let parent = path.parent().context("Receipt has no directory")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&receipt_bytes(receipt)?)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

impl Pending {
    /// Saves a new receipt for `receipt.id`, visible only once complete.
    ///
    /// # Errors
    ///
    /// An invalid or duplicate build ID, an empty plan, a linked directory or
    /// a write failure.
    pub(crate) fn create(
        root: &Utf8Path,
        mut receipt: Receipt,
        freeze: impl FnOnce(&Utf8Path) -> Result<()>,
    ) -> Result<Self> {
        anyhow::ensure!(
            valid_id(&receipt.id) && receipt.valid_groups(),
            "Invalid pending publication"
        );
        let directory = root_directory(root)?;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&directory)?;
        let path = directory.join(&receipt.id);
        anyhow::ensure!(
            fs::symlink_metadata(&path).is_err(),
            "Duplicate pending publication {}",
            receipt.id
        );
        let stage = tempfile::Builder::new()
            .prefix(".preparing-")
            .tempdir_in(&directory)?;
        let staged = Utf8Path::from_path(stage.path()).context("Receipt path must be UTF-8")?;
        let payload = staged.join(PAYLOAD);
        fs::create_dir(&payload)?;
        freeze(&payload)?;
        if let Some(retry) = &mut receipt.retry {
            retry.files = digest(&payload)?;
        }
        check_send_capacity(&receipt)?;
        write_private(&staged.join(FILE), &receipt)?;
        fs::rename(stage.path(), &path).context("Cannot install the pending publication")?;
        // The renamed directory is ours now; do not let the guard remove it.
        let _ = stage.keep();
        Ok(Self { path, receipt })
    }

    /// The receipt's directory, for messages.
    pub(crate) fn path(&self) -> &Utf8Path {
        &self.path
    }

    /// The frozen payload sends read from.
    pub(crate) fn payload(&self) -> Utf8PathBuf {
        self.path.join(PAYLOAD)
    }

    /// Opens a listed receipt to resume it.
    pub(crate) fn open(path: Utf8PathBuf, receipt: Receipt) -> Self {
        Self { path, receipt }
    }

    /// Durably moves the first unfinished `provider` entry to `state`.
    ///
    /// # Errors
    ///
    /// No such entry, or the receipt cannot be saved.
    pub(crate) fn mark(&mut self, provider: &str, state: State) -> Result<()> {
        let entry = self
            .receipt
            .destinations
            .iter_mut()
            .find(|entry| entry.provider == provider && entry.state != State::Done)
            .with_context(|| format!("{provider} is not in the pending publication plan"))?;
        entry.state = state;
        write_private(&self.path.join(FILE), &self.receipt)
    }

    /// Save the exact metadata the claimed writer is about to install. This
    /// alone is not proof that any of the three writes actually completed.
    pub(crate) fn expect_history(&mut self, base: &Utf8Path, files: [&[u8]; 3]) -> Result<()> {
        let retry = self
            .receipt
            .retry
            .as_mut()
            .context("Missing retry context")?;
        retry.expected_local_history.insert(
            local_key(base),
            files.map(|bytes| blake3::hash(bytes).to_hex().to_string()),
        );
        write_private(&self.path.join(FILE), &self.receipt)
            .context("Cannot save expected local publication history")
    }

    /// Removes the receipt once every destination is done.
    ///
    /// # Errors
    ///
    /// A destination is not done, or the directory cannot be removed.
    pub(crate) fn finish(self) -> Result<()> {
        anyhow::ensure!(
            self.receipt
                .destinations
                .iter()
                .all(|entry| entry.state == State::Done),
            "Publication is incomplete"
        );
        fs::remove_dir_all(&self.path)
            .with_context(|| format!("Cannot remove the completed receipt {}", self.path))?;
        // Leave no empty directory behind; another receipt keeps it.
        if let Some(parent) = self.path.parent() {
            let _ = fs::remove_dir(parent);
        }
        Ok(())
    }
}

/// BLAKE3 over a payload's relative paths, kinds and file bytes, in path
/// order. Links and special files are refused.
///
/// # Errors
///
/// A link, special file or unreadable entry.
pub(crate) fn digest(payload: &Utf8Path) -> Result<String> {
    fn visit(
        base: &Utf8Path,
        directory: &Utf8Path,
        entries: &mut Vec<(String, Option<blake3::Hash>)>,
    ) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = Utf8PathBuf::try_from(entry.path())?;
            let relative = path.strip_prefix(base)?.as_str().replace('\\', "/");
            let kind = entry.file_type()?;
            if kind.is_dir() {
                entries.push((relative, None));
                visit(base, &path, entries)?;
            } else {
                anyhow::ensure!(
                    kind.is_file(),
                    "The pending publication holds a link or special file: {relative}"
                );
                let mut hasher = blake3::Hasher::new();
                hasher.update_reader(fs::File::open(&path)?)?;
                entries.push((relative, Some(hasher.finalize())));
            }
        }
        Ok(())
    }
    let mut entries = Vec::new();
    visit(payload, payload, &mut entries)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = blake3::Hasher::new();
    for (path, hash) in entries {
        hasher.update(&(path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
        match hash {
            Some(hash) => hasher.update(b"f").update(hash.as_bytes()),
            None => hasher.update(b"d"),
        };
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Reads one pending receipt.
fn read(path: &Utf8Path) -> Result<Receipt> {
    use std::io::Read;
    let file = path.join(FILE);
    anyhow::ensure!(
        fs::symlink_metadata(&file).is_ok_and(|metadata| metadata.is_file()),
        "Invalid pending publication receipt {file}"
    );
    let mut bytes = Vec::new();
    fs::File::open(&file)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 <= LIMIT, "Pending receipt is too large");
    let receipt: Receipt = serde_json::from_slice(&bytes)
        .with_context(|| format!("Invalid pending receipt {file}"))?;
    anyhow::ensure!(
        receipt.format == 1
            && path.file_name() == Some(receipt.id.as_str())
            && receipt.valid_groups(),
        "Invalid pending receipt {file}"
    );
    Ok(receipt)
}

/// The checkout's pending receipts with their directories, oldest ID first.
/// Directories still being prepared (`.preparing-*`) are ignored.
///
/// # Errors
///
/// A linked directory, an unreadable entry or an invalid receipt.
pub(crate) fn list(root: &Utf8Path) -> Result<Vec<(Utf8PathBuf, Receipt)>> {
    let directory = root_directory(root)?;
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("Cannot list pending publications"),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !valid_id(&name) {
            continue;
        }
        let path = directory.join(&name);
        anyhow::ensure!(
            entry.file_type()?.is_dir(),
            "Invalid pending publication entry {path}"
        );
        let receipt = read(&path)?;
        found.push((path, receipt));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// Refuses a new production build while this checkout has a pending
/// publication, so it is never silently skipped.
///
/// # Errors
///
/// A pending receipt exists, or the directory cannot be read.
pub(crate) fn require_none(root: &Utf8Path) -> Result<()> {
    for (path, receipt) in list(root)? {
        let pending: Vec<&str> = receipt
            .destinations
            .iter()
            .filter(|entry| entry.state != State::Done)
            .map(|entry| entry.provider.as_str())
            .collect();
        // A receipt whose sends all completed only missed its cleanup.
        if pending.is_empty() {
            continue;
        }
        anyhow::bail!(
            "Publication of {} (build commit {}) is pending for {}. Its receipt is {path}. \
             Make sure the upstream branch contains the build commit, then run \
             `proj publish retry --version {}`. To give up on those destinations \
             instead, remove that directory before building again.",
            receipt.version,
            receipt.git.commit,
            pending.join(", "),
            receipt.version.trim_start_matches('v')
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_local_targets() -> Receipt {
        let hash = blake3::hash(b"").to_hex().to_string();
        let token =
            serde_json::json!({"seen": [hash, hash, hash], "builds": hash, "inventory": hash});
        serde_json::from_value(serde_json::json!({
            "format": 1, "id": "", "attempt_id": "", "version": "v1.2.4",
            "git": {"branch": "main", "remote": "origin", "reference": "", "remote_id": hash, "commit": ""},
            "destinations": [{"provider": "ordinary_local", "targets": 2, "state": "pending"}],
            "retry": {"started_at": "", "finished_at": "", "source_branch": "main",
                      "archive": crate::one_off_archive::OneOffArchives::default(),
                      "plan": hash, "latest": [token, token], "files": hash}
        })).unwrap()
    }

    #[test]
    fn completed_legacy_groups_count_only_recorded_latest_histories() {
        let mut receipt = two_local_targets();
        receipt.destinations[0].state = State::Done;
        // One latest and one archive, then two archives.
        let retry = receipt.retry.as_mut().unwrap();
        retry.local_history.truncate(1);
        retry.expected_local_history.insert(
            local_key(Utf8Path::new("first")),
            std::array::from_fn(|_| blake3::hash(b"").to_hex().to_string()),
        );
        assert!(receipt.valid_groups());
        receipt.retry.as_mut().unwrap().local_history.clear();
        assert!(!receipt.valid_groups());
        receipt
            .retry
            .as_mut()
            .unwrap()
            .expected_local_history
            .clear();
        assert!(receipt.valid_groups());
    }

    #[test]
    fn reserve_all_latest_hashes_within_the_receipt_limit() {
        let hash = blake3::hash(b"").to_hex().to_string();
        let mut receipt = two_local_targets();
        let mut full = receipt.clone();
        full.destinations[0].state = State::Started;
        for base in ["first", "second"] {
            full.retry.as_mut().unwrap().expected_local_history.insert(
                local_key(Utf8Path::new(base)),
                std::array::from_fn(|_| hash.clone()),
            );
        }
        let padding = "x".repeat(LIMIT as usize - receipt_bytes(&full).unwrap().len());
        receipt.git.branch.push_str(&padding);
        full.git.branch.push_str(&padding);
        assert_eq!(receipt_bytes(&full).unwrap().len() as u64, LIMIT);
        check_send_capacity(&receipt).unwrap();

        receipt.git.branch.push('x');
        full.git.branch.push('x');
        assert!(receipt_bytes(&receipt).is_ok());
        assert!(check_send_capacity(&receipt).is_err());
        assert!(receipt_bytes(&full).is_err());
    }

    #[test]
    fn build_ids_must_be_uuids() {
        assert!(valid_id("0f8fad5b-d9cb-469f-a165-70867728950e"));
        assert!(!valid_id("0f8fad5b-d9cb-469f-a165-70867728950"));
        assert!(!valid_id("0f8fad5bxd9cb-469f-a165-70867728950e"));
        assert!(!valid_id("../8fad5b-d9cb-469f-a165-70867728950e"));
    }
}
