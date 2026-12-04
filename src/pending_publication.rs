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
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write};

/// The checkout-relative directory holding pending receipts.
pub(crate) const DIRECTORY: &str = ".projr/pending-publications";
const FILE: &str = "publication.json";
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

fn write_private(path: &Utf8Path, receipt: &Receipt) -> Result<()> {
    let parent = path.parent().context("Receipt has no directory")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&serde_json::to_vec_pretty(receipt)?)?;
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
    pub(crate) fn create(root: &Utf8Path, receipt: Receipt) -> Result<Self> {
        anyhow::ensure!(
            valid_id(&receipt.id) && !receipt.destinations.is_empty(),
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
        receipt.format == 1 && path.file_name() == Some(receipt.id.as_str()),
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
             projcli cannot resend it yet (proj publish retry is planned): push the build \
             commit and send those destinations yourself, or accept that they stay \
             unsent. Then remove that directory before building again.",
            receipt.version,
            receipt.git.commit,
            pending.join(", ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_ids_must_be_uuids() {
        assert!(valid_id("0f8fad5b-d9cb-469f-a165-70867728950e"));
        assert!(!valid_id("0f8fad5b-d9cb-469f-a165-70867728950"));
        assert!(!valid_id("0f8fad5bxd9cb-469f-a165-70867728950e"));
        assert!(!valid_id("../8fad5b-d9cb-469f-a165-70867728950e"));
    }
}
