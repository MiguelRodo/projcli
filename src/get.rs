//! Shared verified download backend for `proj restore` and `proj get`.
//!
//! Follows SATVILab/projr@5f915ef `R/get.R`, `R/get-install.R`,
//! `R/get-project.R` and `R/restore-build.R`. Every selected label's files are
//! checked against a build's `.projr/manifests` snapshot (recorded file digest) before
//! any destination changes. Each label is staged beside its destination and all
//! labels are staged before the first changes. A changed destination is then
//! updated file by file: only new or changed files move in and only files the
//! snapshot lacks are removed (when allowed), so unchanged files keep their
//! inode, timestamps and hard links. Each overwritten or deleted file is first
//! moved aside; if installation fails every change is undone, and an original
//! that cannot be moved back is kept and its path reported. This is not crash
//! atomic: an interrupted process can leave a label partly updated.
//!
//! projcli keeps its stronger guards: link and special-file rejection on both
//! sides, bounded GitHub transfers and ZIP extraction, no credentials in errors,
//! and no Authorization header on download redirects. It does not lock the
//! output directory against concurrent writers.
use crate::github_release::{GithubReleaseClient, ReleaseAsset};
use crate::github_zip::{GithubStructure, directory_asset_name};
use crate::manifest::ManifestRow;
use crate::manifest_store;
use crate::run_environment::RunEnvironment;
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
};

/// A snapshot's files: sorted `(path, digest)` pairs.
pub(crate) type Files = Vec<(String, String)>;

/// One label's recorded file list at one build version.
#[derive(Clone, Default)]
pub(crate) struct Snapshot {
    /// None when the index names a snapshot whose file list is unavailable.
    pub(crate) files: Option<Files>,
    /// Versions with this file list up to and including the requested one.
    pub(crate) versions: Vec<String>,
    /// SHA-256 of the exact indexed CSV or the canonical legacy list.
    pub(crate) id: Option<String>,
}

/// One installed or verified label.
#[derive(Debug, Serialize)]
pub struct Installed {
    /// Directory label.
    pub label: String,
    /// Final directory.
    pub path: Utf8PathBuf,
    /// `verified` when the directory already matched, `installed` otherwise.
    pub status: &'static str,
}

/// Adds exactly one leading `v`.
pub(crate) fn v_add(version: &str) -> String {
    format!("v{}", version.strip_prefix('v').unwrap_or(version))
}

/// Validates a build version (`^v?[0-9]+([.-][0-9]+)*$`) and adds a leading `v`.
pub(crate) fn check_version(version: &str) -> Result<String> {
    let bare = version.strip_prefix('v').unwrap_or(version);
    anyhow::ensure!(
        bare.split(['.', '-'])
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())),
        "Invalid build version: {version}"
    );
    Ok(v_add(bare))
}

/// Numeric version components for ordering (`v1.2.3-1` -> `[1, 2, 3, 1]`).
pub(crate) fn version_key(version: &str) -> Vec<u64> {
    version
        .strip_prefix('v')
        .unwrap_or(version)
        .split(['.', '-'])
        .map(|part| part.parse().unwrap_or(u64::MAX))
        .collect()
}

fn sort_versions(versions: &mut Vec<String>) {
    versions.sort_by(|a, b| version_key(a).cmp(&version_key(b)).then(a.cmp(b)));
    versions.dedup();
}

/// projr's `.restore_build_files`: a lone blank row is an empty directory;
/// otherwise paths must be unique, relative and normalized, hashes valid.
pub(crate) fn files_of(rows: &[ManifestRow]) -> Result<Files> {
    if rows.len() == 1 && rows[0].r#fn.is_empty() && rows[0].hash.is_empty() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for row in rows {
        let name = &row.r#fn;
        anyhow::ensure!(
            !name.is_empty()
                && !name.starts_with('/')
                && !name.contains('\\')
                && !name.contains("//")
                && !name.ends_with('/')
                && name.as_bytes().get(1) != Some(&b':')
                && name.split('/').all(|part| part != "." && part != "..")
                && crate::manifest::digest_format(&row.hash).is_ok(),
            "Invalid file list in build snapshot."
        );
        files.push((name.clone(), row.hash.clone()));
    }
    files.sort();
    anyhow::ensure!(
        files.windows(2).all(|pair| pair[0].0 != pair[1].0),
        "Invalid file list in build snapshot."
    );
    Ok(files)
}

/// Whether `path` is a directory holding any non-directory entry, at any depth.
/// Writing a file there would discard those entries, so callers refuse it.
fn holds_files(path: &Utf8Path) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("Cannot inspect {path}")),
    };
    if !metadata.is_dir() {
        return Ok(false);
    }
    for entry in fs::read_dir(path).with_context(|| format!("Cannot list {path}"))? {
        let entry = entry.with_context(|| format!("Cannot list {path}"))?;
        let child = Utf8PathBuf::from_path_buf(entry.path())
            .map_err(|_| anyhow::anyhow!("Non-UTF-8 path under {path}"))?;
        if !entry.file_type()?.is_dir() || holds_files(&child)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn refuse_directory_overwrite(target: &Utf8Path) -> Result<()> {
    anyhow::ensure!(
        !holds_files(target)?,
        "{target} is a local directory with files, but the remote has a file there; \
         move or remove the directory first. Nothing was replaced"
    );
    Ok(())
}

fn missing(path: &Utf8Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error).with_context(|| format!("Cannot inspect {path}")),
    }
}

fn legacy_groups(csv: &Utf8Path, label: &str) -> Result<BTreeMap<String, Vec<ManifestRow>>> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for row in crate::manifest::read(csv)?
        .into_iter()
        .filter(|r| r.label == label)
    {
        groups.entry(row.version.clone()).or_default().push(row);
    }
    Ok(groups)
}

/// Reads one label's snapshot at `version` from a `.projr/manifests` store, or
/// from a legacy four-column `manifest.csv` when the store is not ready
/// (projr `.restore_build_snapshot`). None when the version is not recorded.
pub(crate) fn snapshot(
    store: &Utf8Path,
    csv: &Utf8Path,
    label: &str,
    version: &str,
) -> Result<Option<Snapshot>> {
    let (files, id, mut versions) = if manifest_store::ready(store)? {
        let index = manifest_store::read_index(store, Some(label))?;
        let Some(hit) = index.iter().find(|entry| entry.version == version) else {
            return Ok(None);
        };
        let files = if missing(&store.join(manifest_store::snapshot_path(hit)))? {
            None
        } else {
            let rows = manifest_store::expand(store, std::slice::from_ref(hit))?;
            Some(files_of(&rows)?)
        };
        let versions = index
            .iter()
            .filter(|entry| entry.snapshot == hit.snapshot)
            .map(|entry| entry.version.clone())
            .collect();
        (files, hit.snapshot.clone(), versions)
    } else {
        let groups = legacy_groups(csv, label)?;
        let Some(rows) = groups.get(version) else {
            return Ok(None);
        };
        let files = files_of(rows)?;
        let id = snapshot_id(&files);
        let versions = groups
            .into_iter()
            .filter(|(_, group)| files_of(group).is_ok_and(|other| other == files))
            .map(|(version, _)| version)
            .collect();
        (Some(files), id, versions)
    };
    sort_versions(&mut versions);
    if let Some(position) = versions.iter().position(|v| v == version) {
        versions.truncate(position + 1);
    }
    Ok(Some(Snapshot {
        files,
        versions,
        id: Some(id),
    }))
}

/// Load the archived file list whose identity was recorded by Git, at any version.
pub(crate) fn matching_files(source: &Source, label: &str, id: &str) -> Result<Option<Files>> {
    if manifest_store::ready(&source.store)? {
        let index = manifest_store::read_index(&source.store, Some(label))?;
        if let Some(entry) = index.iter().find(|entry| entry.snapshot == id)
            && !missing(&source.store.join(manifest_store::snapshot_path(entry)))?
        {
            // Expand this very entry: its content hash is checked without reopening the index.
            let rows = manifest_store::expand(&source.store, std::slice::from_ref(entry))?;
            return Ok(Some(files_of(&rows)?));
        }
    } else {
        for rows in legacy_groups(&source.csv, label)?.values() {
            let files = files_of(rows)?;
            if snapshot_id(&files) == id {
                return Ok(Some(files));
            }
        }
    }
    Ok(None)
}

/// Find the first archived list matching the project's snapshot identity.
pub(crate) fn matching_archive_files(
    sources: &[Source],
    label: &str,
    id: &str,
) -> Result<Option<Files>> {
    sources
        .iter()
        .filter(|source| matches!(source.kind, Kind::Local { .. } | Kind::Github { .. }))
        .find_map(|source| matching_files(source, label, id).transpose())
        .transpose()
}

/// Versions in this archive with the same indexed or legacy file list.
fn matching_versions(source: &Source, label: &str, id: Option<&str>) -> Result<Vec<String>> {
    let Some(id) = id else {
        return Ok(Vec::new());
    };
    if manifest_store::ready(&source.store)? {
        return Ok(manifest_store::read_index(&source.store, Some(label))?
            .into_iter()
            .filter(|entry| entry.snapshot == id)
            .map(|entry| entry.version)
            .collect());
    }
    let mut versions = Vec::new();
    for (version, rows) in legacy_groups(&source.csv, label)? {
        if snapshot_id(&files_of(&rows)?) == id {
            versions.push(version);
        }
    }
    Ok(versions)
}

/// MD5 of every regular file below `path`; links and special files are errors.
/// A cache label's framework-owned `projr/` subdirectory is excluded, as projr's
/// `.build_label_get_dir_exc` does.
pub(crate) fn hash_dir(path: &Utf8Path, label: &str) -> Result<Files> {
    hash_dir_like(path, label, &[])
}

/// Recompute local digests with each file's recorded format in a sorted snapshot.
pub(crate) fn hash_dir_like(
    path: &Utf8Path,
    label: &str,
    expected: &[(String, String)],
) -> Result<Files> {
    if missing(path)? {
        return Ok(Vec::new());
    }
    crate::manifest::inventory(path, is_cache(label), true, expected)
}

/// projr's label class tests strip `-` and `_` and ignore case (`R/dir.R:162-165`).
fn stripped(label: &str) -> String {
    label.replace(['-', '_'], "").to_ascii_lowercase()
}

/// Whether a label is a raw-data label (projr `.yml_dir_label_class_detect_raw`).
pub(crate) fn is_raw(label: &str) -> bool {
    stripped(label).starts_with("raw")
}

fn is_cache(label: &str) -> bool {
    stripped(label).starts_with("cache")
}

/// projr's `.assert_directory_labels` (`R/check.R:223-231`): each label must be a
/// distinct directory name, so remote metadata cannot name `.git`, a reserved
/// character or two labels that collide on a case-insensitive filesystem.
pub(crate) fn check_labels(labels: &[String]) -> Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    for label in labels {
        anyhow::ensure!(
            !label.is_empty()
                && !label.starts_with('.')
                && !label.ends_with(['.', ' '])
                && !label
                    .chars()
                    .any(|c| c.is_control() || "/\\:*?\"<>|".contains(c))
                && seen.insert(label.to_lowercase()),
            "Each label must be a distinct directory name."
        );
        crate::path_safety::validate_directory_label(label)?;
    }
    Ok(())
}

/// Where a source's files come from.
pub(crate) enum Kind {
    /// A checkout's (or producer's) own manifest store: snapshots only, and the
    /// payload of a recorded empty directory.
    Metadata,
    /// A producing project's own directories (`get local --path`).
    Project {
        protected: Vec<Utf8PathBuf>,
        dirs: BTreeMap<String, Vec<Utf8PathBuf>>,
    },
    /// A local remote's `<base>/<label>/<version>` hierarchy.
    Local {
        base: Utf8PathBuf,
        archive: bool,
        append: bool,
    },
    /// A GitHub Release's flat ZIP assets.
    Github {
        client: Box<GithubReleaseClient>,
        assets: BTreeMap<String, ReleaseAsset>,
        prefix: Option<String>,
        append: bool,
        archive: bool,
        direct_tag: bool,
    },
    /// The Zenodo record or draft a build recorded for one raw label, consulted
    /// after every archive (projr 0.16.0 `.restore_zenodo_sources`). Its
    /// snapshot is the checkout's own manifest.
    Zenodo {
        label: String,
        definition: Box<crate::source_zenodo::Definition>,
        version: String,
        environment: Box<RunEnvironment>,
    },
}

/// One manifest source in priority order.
pub(crate) struct Source {
    pub(crate) kind: Kind,
    pub(crate) store: Utf8PathBuf,
    pub(crate) csv: Utf8PathBuf,
    /// A short description for results; never a URL or credential.
    pub(crate) name: String,
}

impl Source {
    fn metadata_like(&self) -> bool {
        matches!(self.kind, Kind::Metadata | Kind::Project { .. })
    }
}

/// The private workspace for one call. Payload downloads have no projcli size cap
/// (user decision, 28 November 2026): GitHub's own asset limit and the disk apply.
/// Metadata read into memory keeps the fixed bounds below.
pub(crate) struct Transfer<'a> {
    pub(crate) workspace: &'a Utf8Path,
}

/// Bounds for a remote's manifest metadata, which is parsed in memory.
const MANIFEST_ZIP_LIMIT: u64 = 256 * 1024 * 1024;
const MANIFEST_EXPANDED_LIMIT: u64 = 1024 * 1024 * 1024;

/// A private, canonical temporary workspace (macOS temp paths cross a symlink).
pub(crate) fn workspace() -> Result<(tempfile::TempDir, Utf8PathBuf)> {
    let directory = crate::path_safety::private_directory(
        &fs::canonicalize(std::env::temp_dir())?,
        "projr-get-",
    )?;
    let path = Utf8PathBuf::try_from(fs::canonicalize(directory.path())?)
        .context("Temporary path must be UTF-8")?;
    Ok((directory, path))
}

/// The GitHub API base and environment token used by restore and get.
pub(crate) fn github_client(
    repository: &str,
    name: Option<&str>,
    environment: &RunEnvironment,
) -> Result<GithubReleaseClient> {
    let api = github_api(environment);
    let token = crate::git::github_api_token(environment, api, name, false)?;
    GithubReleaseClient::new(repository, api, token)
}

/// `GITHUB_API_URL`, else the public API.
pub(crate) fn github_api(environment: &RunEnvironment) -> &str {
    environment
        .text("GITHUB_API_URL")
        .unwrap_or("https://api.github.com")
}

/// A GitHub Release target before any network request.
pub(crate) struct GithubTarget {
    /// Selected remote credential name.
    pub(crate) token: Option<String>,
    pub(crate) repository: String,
    pub(crate) tag: String,
    /// projr's project-wide prefix, independent of the payload path below.
    pub(crate) project_prefix: Option<String>,
    pub(crate) prefix: Option<String>,
    pub(crate) append: bool,
    pub(crate) archive: bool,
    pub(crate) direct_tag: bool,
}

/// Validate an optional ordinary GitHub read prefix under projr 0.27 R/yml-check.R.
pub(crate) fn github_prefix(configured: Option<&Value>) -> Result<Option<String>> {
    if let Some(value) = configured.filter(|value| !value.is_null()) {
        let prefix = value.as_str().context("GitHub prefix must be a string")?;
        anyhow::ensure!(
            prefix.starts_with(|c: char| c.is_ascii_alphanumeric())
                && prefix.ends_with(|c: char| c.is_ascii_alphanumeric())
                && prefix
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
            "Invalid GitHub project prefix"
        );
        Ok(Some(prefix.to_owned()))
    } else {
        Ok(None)
    }
}

/// Select one project's logical names while retaining the actual asset IDs.
/// projr 0.27 R/get-github-release.R gives bare metadata precedence over inference.
fn project_assets(
    assets: Vec<ReleaseAsset>,
    configured: Option<&str>,
) -> Result<BTreeMap<String, ReleaseAsset>> {
    anyhow::ensure!(
        !assets
            .iter()
            .any(|asset| asset.name == "projr-manifest.lock"),
        "GitHub Release has a pending publication (projr-manifest.lock)"
    );
    let prefix = if configured.is_some() {
        configured
    } else if assets.iter().any(|asset| {
        matches!(
            asset.name.as_str(),
            "projr.zip" | "manifest.zip" | "manifest.csv" | "VERSION.zip"
        )
    }) {
        None
    } else {
        let mut candidates = assets.iter().filter_map(|asset| {
            asset
                .name
                .strip_suffix("-projr.zip")
                .or_else(|| asset.name.strip_suffix("-manifest.zip"))
                .filter(|prefix| !prefix.is_empty())
        });
        let first = candidates.next();
        anyhow::ensure!(
            candidates.all(|prefix| Some(prefix) == first),
            "GitHub Release holds several projects. Set the remote's prefix."
        );
        first
    };
    let start = prefix
        .map(|prefix| format!("{prefix}-"))
        .unwrap_or_default();
    let mut selected = BTreeMap::new();
    for asset in assets {
        if let Some(name) = asset.name.strip_prefix(&start) {
            anyhow::ensure!(
                selected.insert(name.to_owned(), asset).is_none(),
                "Ambiguous GitHub Release asset name"
            );
        }
    }
    anyhow::ensure!(
        configured.is_none() || !selected.is_empty(),
        "No assets for the selected GitHub project prefix"
    );
    Ok(selected)
}

/// Check metadata before extraction because the ZIP name index collapses duplicates.
fn extract_metadata(
    archive: &Utf8Path,
    limit: u64,
    members: usize,
) -> Result<crate::github_zip::ExtractedZip> {
    let mut zip = zip::ZipArchive::new(fs::File::open(archive)?)?;
    anyhow::ensure!(zip.len() <= members, "Too many GitHub metadata ZIP members");
    zip.validate_header_consistency()?;
    drop(zip);
    crate::github_zip::extract_zip(archive, limit)
}

/// Keep the two nested ZIPs used by ordinary reads together in the transfer workspace.
fn unpack_metadata_bundle(metadata: &Utf8Path) -> Result<()> {
    let extracted = extract_metadata(&metadata.join("projr.zip"), MANIFEST_EXPANDED_LIMIT, 5)?;
    for entry in fs::read_dir(extracted.path())? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().context("Invalid projr.zip member name")?;
        anyhow::ensure!(
            entry.file_type()?.is_file(),
            "Expected flat projr.zip members"
        );
        let limit = match name {
            "manifest.zip" => MANIFEST_ZIP_LIMIT,
            "VERSION.zip" => METADATA_LIMIT,
            "CHANGELOG.zip" | "VERSION-history.csv" | "BUILD-history.csv" => continue,
            _ => anyhow::bail!("Unknown projr.zip member"),
        };
        anyhow::ensure!(
            entry.metadata()?.len() <= limit,
            "Bundled metadata exceeds byte limit"
        );
        fs::copy(entry.path(), metadata.join(name))?;
    }
    extracted.close()?;
    anyhow::ensure!(
        metadata.join("manifest.zip").try_exists()?,
        "Missing manifest.zip in projr.zip"
    );
    Ok(())
}

/// Lists a Release and downloads its manifest metadata into the workspace.
/// None when the Release does not exist.
pub(crate) fn github_source(
    target: GithubTarget,
    transfer: &Transfer<'_>,
    environment: &RunEnvironment,
) -> Result<Option<Source>> {
    let client = github_client(&target.repository, target.token.as_deref(), environment)?;
    let Some(assets) = client.assets_if_exists(&target.tag)? else {
        return Ok(None);
    };
    let assets = project_assets(assets, target.project_prefix.as_deref())?;
    let metadata = tempfile::Builder::new()
        .prefix("metadata-")
        .tempdir_in(transfer.workspace)?
        .keep();
    let metadata = Utf8PathBuf::try_from(metadata).context("Workspace path must be UTF-8")?;
    let zip = metadata.join("manifest.zip");
    if let Some(bundle) = assets.get("projr.zip") {
        anyhow::ensure!(
            target.archive || target.append || target.prefix.as_deref() != Some("projr"),
            "projr.zip is reserved for GitHub project metadata. Choose another path for the latest payload."
        );
        client.download_listed(
            transfer.workspace,
            bundle,
            &metadata.join("projr.zip"),
            MANIFEST_ZIP_LIMIT,
        )?;
        unpack_metadata_bundle(&metadata)?;
    } else if let Some(asset) = assets.get("manifest.zip") {
        client.download_listed(transfer.workspace, asset, &zip, MANIFEST_ZIP_LIMIT)?;
    } else if let Some(asset) = assets.get("manifest.csv") {
        client.download_listed(
            transfer.workspace,
            asset,
            &metadata.join("manifest.csv"),
            MANIFEST_ZIP_LIMIT,
        )?;
    }
    if zip.try_exists()? {
        let extracted = extract_metadata(&zip, MANIFEST_EXPANDED_LIMIT, 100_000)?;
        let installed = Utf8Path::from_path(extracted.path())
            .context("Extraction path must be UTF-8")
            .and_then(|path| crate::github_zip::install_manifest_tree(path, &metadata));
        extracted.close()?;
        installed?;
    }
    Ok(Some(Source {
        name: format!("github:{}@{}", target.repository, target.tag),
        store: metadata.join("manifests"),
        csv: metadata.join("manifest.csv"),
        kind: Kind::Github {
            client: Box::new(client),
            assets,
            prefix: target.prefix,
            append: target.append,
            archive: target.archive,
            direct_tag: target.direct_tag,
        },
    }))
}

/// A local remote's sources at `base` (`manifests/` store or legacy CSV).
pub(crate) fn local_source(name: String, base: Utf8PathBuf, archive: bool, append: bool) -> Source {
    Source {
        name,
        store: base.join("manifests"),
        csv: base.join("manifest.csv"),
        kind: Kind::Local {
            base,
            archive,
            append,
        },
    }
}

/// A checkout's own manifest store.
pub(crate) fn metadata_source(root: &Utf8Path) -> Source {
    Source {
        name: "project".into(),
        store: manifest_store::project_store(root),
        csv: root.join("manifest.csv"),
        kind: Kind::Metadata,
    }
}

/// Copy a guarded directory and verify its staged inventory.
pub(crate) fn copy_verified(
    source: &Utf8Path,
    dest: &Utf8Path,
    label: &str,
    expected: &Files,
) -> Result<bool> {
    crate::fs_utils::copy_dir_recursive(source, dest)?;
    // A cache label's own `projr/` subdirectory is not part of its snapshot.
    if is_cache(label) && fs::symlink_metadata(dest.join("projr")).is_ok() {
        fs::remove_dir_all(dest.join("projr"))?;
    }
    if hash_dir_like(dest, label, expected)? == *expected {
        return Ok(true);
    }
    for entry in fs::read_dir(dest)? {
        let path = entry?.path();
        if fs::symlink_metadata(&path)?.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    Ok(false)
}

/// SHA-256 of the canonical sorted file list, including an empty snapshot.
pub(crate) fn snapshot_id(files: &Files) -> String {
    manifest_store::sha256_hex(&manifest_store::encode_list(files))
}

fn same_names(left: &Files, right: &Files) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| a.0 == b.0)
}

/// Copies the first candidate directory whose file list matches `expected`.
fn fetch_directories(
    candidates: &[Utf8PathBuf],
    dest: &Utf8Path,
    label: &str,
    expected: &Files,
) -> Result<bool> {
    for path in candidates {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(metadata) if metadata.file_type().is_symlink() => {
                anyhow::bail!("Cannot verify symbolic links in {path}.")
            }
            _ => continue,
        }
        let real =
            Utf8PathBuf::try_from(fs::canonicalize(path)?).context("Source path must be UTF-8")?;
        let files = crate::manifest::inventory_directory(&real, is_cache(label))
            .with_context(|| format!("Cannot verify {path}"))?;
        if !same_names(&files, expected) {
            continue;
        }
        if copy_verified(&real, dest, label, expected)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn fetch(
    source: &Source,
    label: &str,
    version: &str,
    snapshot: &Snapshot,
    source_has_record: bool,
    expected: &Files,
    dest: &Utf8Path,
    transfer: &Transfer<'_>,
) -> Result<bool> {
    let mut versions = vec![version.to_owned()];
    for other in &snapshot.versions {
        // Versions come from remote metadata; only well-formed ones become paths.
        if check_version(other).ok().as_ref() == Some(other) && !versions.contains(other) {
            versions.push(other.clone());
        }
    }
    match &source.kind {
        Kind::Metadata => Ok(true),
        Kind::Zenodo {
            definition,
            version: recorded,
            environment,
            ..
        } => {
            if expected.is_empty() {
                return Ok(true);
            }
            let resolved = crate::source_zenodo::resolve(
                &source.name,
                definition,
                ReadCredentials::Registered(environment),
            )?;
            anyhow::ensure!(
                resolved.version == *recorded,
                "Zenodo did not return the recorded version for {label}."
            );
            let download = crate::source_url::fetch_files(
                &source.name,
                &resolved.files,
                definition.extract(),
                transfer.workspace,
                "Zenodo published no checksum for it.",
            )?;
            anyhow::ensure!(
                copy_verified(download.directory(), dest, label, expected)?,
                "Zenodo {recorded} files for {label} do not match the build manifest."
            );
            Ok(true)
        }
        Kind::Project { dirs, .. } => {
            let Some(paths) = dirs.get(label) else {
                return Ok(false);
            };
            if expected.is_empty()
                && let Some(primary) = paths.first()
                && missing(primary)?
            {
                return Ok(true);
            }
            fetch_directories(paths, dest, label, expected)
        }
        Kind::Local {
            base,
            archive,
            append,
        } => {
            // A latest layout without a label directory mixes data with remote
            // metadata; projcli does not read it.
            if !append && !archive {
                return Ok(false);
            }
            let mut candidates = Vec::new();
            for version in &versions {
                let mut path = base.clone();
                if *append {
                    path.push(label);
                }
                if *archive {
                    path.push(version);
                }
                if expected.is_empty() {
                    path = Utf8PathBuf::from(format!("{path}-empty"));
                }
                if *archive && source_has_record && candidates.is_empty() && !missing(&path)? {
                    anyhow::ensure!(
                        fetch_directories(std::slice::from_ref(&path), dest, label, expected)?,
                        "No matching files for {label}: the exact archive payload contradicts its recorded manifest"
                    );
                    return Ok(true);
                }
                if !candidates.contains(&path) {
                    candidates.push(path);
                }
            }
            fetch_directories(&candidates, dest, label, expected)
        }
        Kind::Github {
            client,
            assets,
            prefix,
            append,
            archive,
            direct_tag,
        } => {
            // A recorded empty directory has no payload to transfer.
            if expected.is_empty() {
                return Ok(true);
            }
            let structure = if *archive {
                GithubStructure::Archive
            } else {
                GithubStructure::Latest
            };
            let mut candidates = Vec::new();
            for version in &versions {
                candidates.push(directory_asset_name(
                    prefix.as_deref(),
                    *append,
                    label,
                    structure,
                    Some(version),
                    false,
                )?);
            }
            // A concrete tag identifies a Release directly, including its latest layout.
            if *direct_tag {
                candidates.push(directory_asset_name(
                    None,
                    true,
                    label,
                    GithubStructure::Latest,
                    None,
                    false,
                )?);
            }
            let Some(asset) = candidates.iter().find_map(|name| assets.get(name)) else {
                return Ok(false);
            };
            let download = tempfile::Builder::new()
                .prefix("asset-")
                .tempdir_in(transfer.workspace)?;
            let zip = Utf8Path::from_path(download.path())
                .context("Workspace path must be UTF-8")?
                .join("asset.zip");
            client.download_listed(transfer.workspace, asset, &zip, u64::MAX)?;
            let extracted = crate::github_zip::extract_zip(&zip, u64::MAX)?;
            let result = (|| {
                let root = Utf8Path::from_path(extracted.path())
                    .context("Extraction path must be UTF-8")?;
                anyhow::ensure!(
                    same_names(
                        &crate::manifest::inventory_directory(root, false)?,
                        expected
                    ),
                    "Archive file list does not match the selected build snapshot."
                );
                anyhow::ensure!(
                    copy_verified(root, dest, label, expected)?,
                    "Archive file hash does not match the selected build snapshot."
                );
                Ok(true)
            })();
            let cleanup = extracted.close();
            let result = result?;
            cleanup?;
            Ok(result)
        }
    }
}

/// Record directories needed to open a link even though a later `..`
/// removes them from its canonical target. Expand nested links in path order.
fn link_directories(
    link: &Utf8Path,
    directories: &mut Vec<Utf8PathBuf>,
    depth: usize,
) -> Result<()> {
    anyhow::ensure!(depth < 64, "Too many links resolving {link}");
    let target = Utf8PathBuf::try_from(fs::read_link(link)?)?;
    let mut path = link
        .parent()
        .context("Metadata link has no parent")?
        .to_owned();
    for part in target.components() {
        match part {
            camino::Utf8Component::ParentDir => {
                directories.push(crate::path_safety::portable_path_key(
                    &path.canonicalize_utf8()?,
                ));
                path.push("..");
            }
            camino::Utf8Component::Normal(name) => {
                path.push(name);
                if fs::symlink_metadata(&path)?.is_symlink() {
                    link_directories(&path, directories, depth + 1)?;
                }
            }
            _ => path.push(part.as_str()),
        }
    }
    Ok(())
}

/// Rejects destinations that are files or links, contain the project root,
/// fall inside project metadata, overlap one another or overlap
/// `protected` source paths (projr `.restore_build_check_paths` and the
/// overlap checks of `.get_install`).
pub(crate) fn check_destinations(
    root: Option<&Utf8Path>,
    paths: &[Utf8PathBuf],
    protected: &[Utf8PathBuf],
) -> Result<()> {
    let overlaps = |a: &std::path::Path, b: &std::path::Path| a.starts_with(b) || b.starts_with(a);
    let mut identities = Vec::new();
    for path in paths {
        if let Ok(metadata) = fs::symlink_metadata(path) {
            anyhow::ensure!(
                metadata.is_dir(),
                "Restore destination is a file or link: {path}"
            );
        }
        identities.push(crate::path_safety::resolve_path(path.as_std_path(), true)?);
    }
    if let Some(root) = root {
        let root =
            Utf8PathBuf::try_from(crate::path_safety::resolve_path(root.as_std_path(), false)?)?;
        // Clearing a directory can break a live metadata link outside it.
        let mut metadata = Vec::new();
        let mut traversed = Vec::new();
        for name in ["VERSION", "DESCRIPTION"] {
            let path = root.join(name);
            let target = crate::path_safety::resolve_path(path.as_std_path(), false)?;
            if path.try_exists()? && fs::symlink_metadata(&path)?.is_symlink() {
                link_directories(&path, &mut traversed, 0)?;
            }
            metadata.push(crate::path_safety::portable_path_key(
                &Utf8PathBuf::try_from(target)?,
            ));
        }
        let root = crate::path_safety::portable_path_key(&root);
        let protected = |identity: &Utf8Path| {
            [".GIT", ".PROJR", "_PROJR", "VERSION", "DESCRIPTION"]
                .iter()
                .any(|name| identity.starts_with(root.join(name)))
                || traversed.iter().any(|dir| dir.starts_with(identity))
                || metadata
                    .iter()
                    .any(|target| target.starts_with(identity) || identity.starts_with(target))
        };
        for (path, identity) in paths.iter().zip(&identities) {
            let identity = crate::path_safety::portable_path_key(
                Utf8Path::from_path(identity).context("Restore path must be UTF-8")?,
            );
            anyhow::ensure!(
                !root.starts_with(&identity) && !protected(&identity),
                "Overlapping or protected restore directory: {path}"
            );
            // Stage::beside creates missing parents even when a later .. backs out.
            for step in path.ancestors().filter(|step| step.ends_with("..")) {
                let parent = step.parent().context("Restore path has no parent")?;
                if !parent.try_exists()? {
                    let resolved = Utf8PathBuf::try_from(crate::path_safety::resolve_path(
                        parent.as_std_path(),
                        true,
                    )?)?;
                    anyhow::ensure!(
                        !protected(&crate::path_safety::portable_path_key(&resolved)),
                        "Overlapping or protected restore directory: {path}"
                    );
                }
            }
        }
    }
    for (index, identity) in identities.iter().enumerate() {
        for other in &identities[index + 1..] {
            anyhow::ensure!(
                !overlaps(identity, other),
                "Overlapping or protected restore directory: {}",
                paths[index]
            );
        }
        for path in protected {
            let protected = crate::path_safety::resolve_path(path.as_std_path(), false)?;
            anyhow::ensure!(
                !overlaps(identity, &protected),
                "The download destination overlaps the source: {path}"
            );
        }
    }
    Ok(())
}

/// One label's install request.
pub(crate) struct Install<'a> {
    pub(crate) sources: &'a [Source],
    pub(crate) labels: &'a [String],
    pub(crate) paths: &'a [Utf8PathBuf],
    pub(crate) version: &'a str,
    pub(crate) overwrite: bool,
    /// The flag that allows replacing local changes, for messages.
    pub(crate) option: &'a str,
}

/// One destination's per-file update, staged beside the destination:
/// `<directory>/new` holds the verified files named in `write`, and
/// `<directory>/aside` receives local files before they are overwritten or
/// deleted. `existing` records the destination's files when staging began.
pub(crate) struct Stage {
    pub(crate) index: usize,
    pub(crate) directory: tempfile::TempDir,
    pub(crate) existing: Files,
    /// New or changed files to move in from `<directory>/new`.
    pub(crate) write: Vec<String>,
    /// Local files to remove, in the same sorted order as `existing`.
    pub(crate) delete: Vec<String>,
}

impl Stage {
    /// A private staging directory beside `path`, on the same filesystem as the
    /// destination's parent so files move in and aside by rename.
    pub(crate) fn beside(path: &Utf8Path, index: usize, existing: Files) -> Result<Self> {
        let parent = path.parent().context("Destination has no parent")?;
        fs::create_dir_all(parent).with_context(|| format!("Cannot create {parent}"))?;
        crate::path_safety::resolve_path(parent.as_std_path(), true)?;
        Ok(Self {
            index,
            directory: crate::path_safety::private_directory(parent.as_std_path(), ".projr-get-")?,
            existing,
            write: Vec::new(),
            delete: Vec::new(),
        })
    }

    /// The staged files directory (`<directory>/new`).
    pub(crate) fn new_dir(&self) -> Result<Utf8PathBuf> {
        Utf8PathBuf::try_from(self.directory.path().join("new"))
            .context("Staging path must be UTF-8")
    }
}

/// One local change made by [`commit`], undone in reverse order on failure.
enum Change {
    /// A directory that did not exist.
    Created(Utf8PathBuf),
    /// A local file (or empty directory) moved from `path` to `aside` inside
    /// stage number `stage`.
    Aside {
        stage: usize,
        path: Utf8PathBuf,
        aside: Utf8PathBuf,
    },
    /// A staged file moved to this path.
    Placed(Utf8PathBuf),
}

/// Creates `path` and its missing ancestors, recording each one created.
fn create_dirs(path: &Utf8Path, changes: &mut Vec<Change>) -> Result<()> {
    let mut absent = Vec::new();
    let mut current = Some(path);
    while let Some(directory) = current {
        if !missing(directory)? {
            break;
        }
        absent.push(directory.to_owned());
        current = directory.parent();
    }
    for directory in absent.into_iter().rev() {
        fs::create_dir(&directory).with_context(|| format!("Cannot create {directory}"))?;
        changes.push(Change::Created(directory));
    }
    Ok(())
}

/// Applies stage number `position` to `path`: deletions first, then writes. A
/// local file is moved aside before it is overwritten or deleted.
fn apply(position: usize, stage: &Stage, path: &Utf8Path, changes: &mut Vec<Change>) -> Result<()> {
    let base = Utf8Path::from_path(stage.directory.path()).context("Staging path must be UTF-8")?;
    let set_aside = |name: &str, changes: &mut Vec<Change>| -> Result<()> {
        let target = path.join(name);
        let mut aside = base.join("aside").join(name);
        // A directory replaced by a file can collide with its own children
        // already set aside; give it a fresh private root.
        if !missing(&aside)? {
            aside = base.join(format!("aside-{}", changes.len())).join(name);
        }
        fs::create_dir_all(aside.parent().context("Invalid file path")?)?;
        fs::rename(&target, &aside).with_context(|| format!("Cannot move {target} aside"))?;
        changes.push(Change::Aside {
            stage: position,
            path: target,
            aside,
        });
        Ok(())
    };
    // Keep parents needed by incoming files, even when deletion of the
    // last old file temporarily leaves a private directory empty.
    // Even without deletions, existing empty folders can alias incoming parents.
    let parents: HashSet<_> = if stage.delete.is_empty() && missing(path)? {
        HashSet::new()
    } else {
        stage
            .write
            .iter()
            .flat_map(|name| Utf8Path::new(name).ancestors().skip(1))
            .collect()
    };
    if !parents.is_empty() {
        // The rechecked inventory already supplies exact native spellings.
        let known: HashSet<_> = stage
            .existing
            .iter()
            .flat_map(|(name, _)| Utf8Path::new(name).ancestors().skip(1))
            .collect();
        // An empty directory at a file target also needs its exact name
        // for rollback. Share one listing across all unknown siblings.
        let targets = stage.write.iter().map(Utf8Path::new);
        let mut siblings = HashMap::<_, HashSet<_>>::new();
        for component in parents.iter().copied().chain(targets) {
            if known.contains(component) {
                continue;
            }
            let Some(name) = component.file_name() else {
                continue;
            };
            let mut target = path.join(component);
            // A missing parent cannot alias a native entry. Mirror writes
            // may also replace a file blocking this path.
            match fs::symlink_metadata(&target) {
                // Regular file targets are checked against the inventory at replacement.
                Ok(meta) if !meta.is_dir() && !parents.contains(component) => continue,
                Ok(_) => {
                    target.pop();
                    siblings.entry(target).or_default().insert(name);
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("Cannot inspect {target}"));
                }
            }
        }
        for (directory, mut names) in siblings {
            for entry in fs::read_dir(&directory)
                .with_context(|| format!("Cannot inspect native names at {directory}"))?
            {
                let entry =
                    entry.with_context(|| format!("Cannot read native name at {directory}"))?;
                if let Some(name) = entry.file_name().to_str() {
                    names.remove(name);
                }
            }
            if let Some(alias) = names.into_iter().next() {
                anyhow::bail!(
                    "Ambiguous native filesystem alias in store destination: {}",
                    directory.join(alias)
                );
            }
        }
    }
    create_dirs(path, changes)?;
    for name in &stage.delete {
        set_aside(name, changes)?;
        // Move empty parents too. Recreating them on rollback can expose
        // previously private files through the default directory mode.
        for parent in Utf8Path::new(name).ancestors().skip(1) {
            if parent.as_str().is_empty()
                || parents.contains(parent)
                || fs::read_dir(path.join(parent))?.next().is_some()
            {
                break;
            }
            set_aside(parent.as_str(), changes)?;
        }
    }
    let new = base.join("new");
    for name in &stage.write {
        let target = path.join(name);
        create_dirs(target.parent().context("Invalid file path")?, changes)?;
        crate::path_safety::resolve_path(target.as_std_path(), true)?;
        if !missing(&target)? {
            if fs::symlink_metadata(&target)?.is_dir() {
                refuse_directory_overwrite(&target)?;
            } else {
                anyhow::ensure!(
                    stage
                        .existing
                        .binary_search_by(|(file, _)| file.cmp(name))
                        .is_ok(),
                    "Ambiguous native filesystem alias in store destination: {target}"
                );
            }
            set_aside(name, changes)?;
        }
        fs::rename(new.join(name), &target).with_context(|| format!("Cannot install {target}"))?;
        changes.push(Change::Placed(target));
    }
    Ok(())
}

/// Updates every staged destination file by file, after checking that none
/// changed since it was staged. Only the stages' new or changed files move in
/// and only their deletions are removed; unchanged files are not touched. Each
/// overwritten or deleted local file is first moved aside beside its
/// destination. If installation fails, every change is undone in reverse order;
/// an original that cannot be moved back is kept and its location reported. An
/// interrupted process (as opposed to an error) can leave a destination partly
/// updated. A cleanup warning leaves the completed installation in place.
pub(crate) fn commit(stages: Vec<Stage>, labels: &[String], paths: &[Utf8PathBuf]) -> Result<()> {
    commit_with_finish(stages, labels, paths, || Ok(()))
}

/// Keep destination originals until the caller's final metadata writes succeed.
fn commit_with_finish(
    stages: Vec<Stage>,
    labels: &[String],
    paths: &[Utf8PathBuf],
    finish: impl FnOnce() -> Result<()>,
) -> Result<()> {
    for stage in &stages {
        let path = &paths[stage.index];
        anyhow::ensure!(
            hash_dir_like(path, &labels[stage.index], &stage.existing)? == stage.existing,
            "{path} changed while restoring; nothing was replaced"
        );
        // Deletions run first, so a write onto a directory is safe only when
        // every file under that directory is itself being deleted.
        for name in &stage.write {
            let prefix = format!("{name}/");
            let start = stage.existing.partition_point(|(file, _)| file < &prefix);
            let kept = stage.existing[start..]
                .iter()
                .take_while(|(file, _)| file.starts_with(&prefix))
                .any(|(file, _)| stage.delete.binary_search(file).is_err());
            anyhow::ensure!(
                !kept,
                "{} is a local directory with files, but the remote has a file there; \
                 move or remove the directory first. Nothing was replaced",
                path.join(name)
            );
        }
    }
    let mut changes = Vec::new();
    let result = stages.iter().enumerate().try_for_each(|(position, stage)| {
        apply(position, stage, &paths[stage.index], &mut changes)
    });
    let applied = result.is_ok();
    let Err(failure) = result.and_then(|()| finish()) else {
        // Removing the stages discards the set-aside originals.
        for stage in stages {
            let directory = stage.directory.path().display().to_string();
            if stage.directory.close().is_err() {
                eprintln!("Could not remove the private staging folder {directory}.");
            }
        }
        return Ok(());
    };
    let mut kept = std::collections::BTreeSet::new();
    let mut left = Vec::new();
    for change in changes.into_iter().rev() {
        match change {
            Change::Placed(path) => {
                if fs::remove_file(&path).is_err() {
                    left.push(path);
                }
            }
            Change::Created(directory) => {
                if fs::remove_dir(&directory).is_err() {
                    left.push(directory);
                }
            }
            Change::Aside { stage, path, aside } => {
                // Parents roll back first. Never recreate a missing one with default permissions.
                if fs::rename(&aside, &path).is_err() {
                    kept.insert(stage);
                }
            }
        }
    }
    let mut failure = failure;
    if !left.is_empty() {
        let left: Vec<String> = left.iter().map(ToString::to_string).collect();
        failure = failure.context(format!("Could not remove installed {}", left.join(", ")));
    }
    if kept.is_empty() {
        return Err(if left.is_empty() && applied {
            // Metadata recovery reports its own failures separately.
            failure.context("Every destination change was undone")
        } else if left.is_empty() {
            failure.context("Every local change was undone")
        } else {
            failure
        });
    }
    let kept: Vec<String> = stages
        .into_iter()
        .enumerate()
        .filter(|(position, _)| kept.contains(position))
        .map(|(_, stage)| format!("{}", stage.directory.keep().display()))
        .collect();
    Err(failure.context(format!("Original files retained in {}", kept.join(", "))))
}

/// No source had payload bytes agreeing with the selected snapshot. Replay
/// may fall back to a different provider only for this outcome.
#[derive(Debug)]
pub(crate) struct NoMatchingFiles(String);

impl std::fmt::Display for NoMatchingFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoMatchingFiles {}

/// Stages every label beside its destination, verifying each file's digest against
/// the snapshot, before changing any destination (projr `.get_install`), then
/// updates each changed destination file by file with [`commit`].
/// Matching directories are left untouched. Without `overwrite`, local files that
/// differ from the snapshot (including extra files) are an error; files that match
/// are kept. Sources are tried in order, metadata first. Two sources with
/// different snapshots for one label are an error.
pub(crate) fn install(request: Install<'_>, transfer: &Transfer<'_>) -> Result<Vec<Installed>> {
    install_with_finish(request, transfer, || Ok(()))
}

/// Keep destination originals until the caller's final metadata writes succeed.
pub(crate) fn install_with_finish(
    request: Install<'_>,
    transfer: &Transfer<'_>,
    finish: impl FnOnce() -> Result<()>,
) -> Result<Vec<Installed>> {
    let mut stages: Vec<Stage> = Vec::new();
    let mut outcomes = Vec::new();
    for (index, label) in request.labels.iter().enumerate() {
        let path = &request.paths[index];
        let present = !missing(path)?;
        let mut expected: Option<Files> = None;
        let mut project: Option<Snapshot> = None;
        let mut found = false;
        let mut staged = false;
        let mut snapshots = request
            .sources
            .iter()
            .map(|source| snapshot(&source.store, &source.csv, label, request.version))
            .collect::<Result<Vec<_>>>()?;
        let mut ids = snapshots
            .iter()
            .flatten()
            .filter_map(|snap| snap.id.as_deref());
        if let Some(id) = ids.next() {
            anyhow::ensure!(
                ids.all(|other| other == id),
                "Sources disagree about {label} at {}.",
                request.version
            );
        }
        // The producer may have the payload but only an ID for its list.
        // Prefer an agreed exact-version list before searching other versions.
        if request.sources.first().is_some_and(Source::metadata_like)
            && let Some((Some(project), others)) = snapshots.split_first_mut()
            && project.files.is_none()
            && let Some(id) = &project.id
        {
            project.files = match others.iter().flatten().find_map(|snap| snap.files.as_ref()) {
                Some(files) => Some(files.clone()),
                None => matching_archive_files(request.sources, label, id)?,
            };
        }
        let formats = snapshots
            .iter()
            .flatten()
            .find_map(|s| s.files.as_deref())
            .unwrap_or_default();
        let existing = hash_dir_like(path, label, formats)?;
        for (source, snapshot) in request.sources.iter().zip(snapshots) {
            if let Kind::Zenodo { label: own, .. } = &source.kind
                && own != label
            {
                continue;
            }
            let source_has_record = snapshot.is_some();
            let mut snap = snapshot.unwrap_or_default();
            if source.metadata_like() {
                if snap.files.is_none()
                    && snap
                        .id
                        .as_ref()
                        .is_some_and(|id| *id == snapshot_id(&existing))
                {
                    snap.files = Some(existing.clone());
                }
                project = Some(snap.clone());
            }
            match (&snap.files, project.as_ref().and_then(|p| p.files.as_ref())) {
                (None, None) => continue,
                (None, Some(_)) => snap = project.clone().unwrap_or_default(),
                (Some(_), _) => {
                    if let Some(project) = &project {
                        snap.versions.extend(project.versions.iter().cloned());
                        sort_versions(&mut snap.versions);
                    }
                }
            }
            let files = snap.files.clone().unwrap_or_default();
            if let Some(expected) = &expected {
                anyhow::ensure!(
                    *expected == files,
                    "Sources disagree about {label} at {}.",
                    request.version
                );
            }
            expected = Some(files.clone());
            if present && existing == files {
                found = true;
                break;
            }
            // A recorded empty directory needs no payload from any source.
            if matches!(source.kind, Kind::Metadata) && !files.is_empty() {
                continue;
            }
            if !source.metadata_like() {
                snap.versions
                    .extend(matching_versions(source, label, snap.id.as_deref())?);
                sort_versions(&mut snap.versions);
            }
            if !request.overwrite
                && existing.iter().any(|(name, hash)| {
                    files
                        .binary_search_by(|(other, _)| other.cmp(name))
                        .map_or(true, |at| files[at].1 != *hash)
                })
            {
                anyhow::bail!(
                    "Local files in {path} differ from {}. Use {} to replace them.",
                    request.version,
                    request.option
                );
            }
            if !staged {
                stages.push(Stage::beside(path, index, existing.clone())?);
                staged = true;
            }
            let dest = stages.last().unwrap().new_dir()?;
            fs::create_dir(&dest)?;
            if fetch(
                source,
                label,
                request.version,
                &snap,
                source_has_record,
                &files,
                &dest,
                transfer,
            )? {
                found = true;
                break;
            }
            fs::remove_dir_all(&dest)?;
        }
        anyhow::ensure!(
            found,
            NoMatchingFiles(format!(
                "No matching files for {label} at {}. No matching archive was found.",
                request.version
            ))
        );
        let staged_new = stages.last().is_some_and(|stage| {
            stage.index == index && stage.directory.path().join("new").is_dir()
        });
        if !staged_new {
            if staged {
                stages.pop();
            }
            outcomes.push(Installed {
                label: label.clone(),
                path: path.clone(),
                status: "verified",
            });
        } else {
            // Move in only new or changed files; remove local files the snapshot
            // lacks (only possible with `overwrite`, checked above).
            let files = expected.unwrap_or_default();
            let stage = stages.last_mut().context("Missing stage")?;
            stage.write = files
                .iter()
                .filter(|file| existing.binary_search(file).is_err())
                .map(|(name, _)| name.clone())
                .collect();
            stage.delete = existing
                .iter()
                .filter(|(name, _)| {
                    files
                        .binary_search_by(|(other, _)| other.cmp(name))
                        .is_err()
                })
                .map(|(name, _)| name.clone())
                .collect();
            outcomes.push(Installed {
                label: label.clone(),
                path: path.clone(),
                status: "installed",
            });
        }
    }
    // Every label is staged and verified; nothing local has changed yet.
    commit_with_finish(stages, request.labels, request.paths, finish)?;
    Ok(outcomes)
}

/// A lenient view of a remote definition in a producer's configuration: only the
/// fields get needs, so another tool's extra keys do not block a download.
#[derive(Default)]
pub(crate) struct RemoteView {
    pub(crate) path: Option<String>,
    pub(crate) project_prefix: Option<Value>,
    pub(crate) tag: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) repo: Option<String>,
    pub(crate) archive: bool,
    pub(crate) append: bool,
    pub(crate) disabled: bool,
    pub(crate) ordinary: bool,
}

/// The definition registered as `remotes.<provider>.<title>` in `yml`.
pub(crate) fn remote_view(yml: &Value, provider: &str, title: &str) -> Result<Option<RemoteView>> {
    let Some(value) = yml["remotes"][provider].get(title) else {
        return Ok(None);
    };
    if provider == "github" {
        anyhow::ensure!(
            value.is_null() || value.is_object(),
            "Invalid active GitHub definition"
        );
        if let Some(transport) = unsupported_transport(value) {
            anyhow::bail!("Unsupported archive transport: {transport}");
        }
    }
    Ok(Some(remote_definition(value)))
}

// Inline definitions are historical only. A registered title wins even when null.
fn recorded_registries<'a>(record: &'a Record, provider: &str) -> [&'a Value; 2] {
    let yml = record.yml.as_ref().unwrap_or(&Value::Null);
    [&yml["remotes"][provider], &yml["build"][provider]]
}

fn remote_definition(value: &Value) -> RemoteView {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    RemoteView {
        path: text("path"),
        project_prefix: value.get("prefix").cloned(),
        tag: text("tag"),
        title: text("title"),
        repo: text("repo"),
        archive: text("structure").as_deref() != Some("latest"),
        append: value
            .get("path-append-label")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        ordinary: !matches!(text("structure").as_deref(), Some("cas" | "xet")),
        disabled: value.get("source") == Some(&Value::Bool(false)),
    }
}

/// Never echo arbitrary transport values from producer metadata.
pub(crate) fn unsupported_transport(entry: &Value) -> Option<&'static str> {
    match entry.get("transport") {
        None | Some(Value::Null) => None,
        Some(value) if value == "github" => None,
        Some(value) if value == "zenodo" => Some("zenodo"),
        Some(_) => Some("unknown"),
    }
}

impl Record {
    // Defer validation until this title is used. Other providers remain independent.
    fn accept_github_destination(&mut self, title: &str, entry: &Value) -> bool {
        if let Some(transport) = unsupported_transport(entry) {
            self.unsupported_github.insert(title.to_owned(), transport);
            return false;
        }
        if !entry["prefix"].is_null() {
            self.github_prefixes
                .insert(title.to_owned(), entry["prefix"].clone());
        }
        true
    }

    fn check_destination(&self, title: &str) -> Result<()> {
        if let Some(transport) = self.unsupported_github.get(title) {
            anyhow::bail!("Unsupported recorded archive transport: {transport}");
        }
        Ok(())
    }
}

/// Check the selected historical layout before applying any missing-field defaults.
pub(crate) fn recorded_view(
    record: &Record,
    provider: &str,
    title: &str,
) -> Result<Option<RemoteView>> {
    let definition = recorded_registries(record, provider)
        .into_iter()
        .find_map(|registry| registry.get(title));
    if provider == "local"
        && !record.local.contains_key(title)
        && let Some(path) = definition.and_then(|v| v["path"].as_str())
    {
        anyhow::ensure!(
            !crate::template::needs_git_tag(path),
            "Unsupported local archive placeholder: @git-tag"
        );
    }
    if provider == "github" {
        record.check_destination(title)?;
        if let Some(transport) = definition.and_then(unsupported_transport) {
            anyhow::bail!("Unsupported recorded archive transport: {transport}");
        }
    }
    let destination_prefix = record
        .github_prefixes
        .get(title)
        .filter(|_| provider == "github");
    let Some(value) = definition.or(destination_prefix.map(|_| &Value::Null)) else {
        return Ok(None);
    };
    let printable = |field: &Value| {
        field
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
    };
    if provider == "github" {
        anyhow::ensure!(
            value
                .get("repo")
                .is_none_or(|repo| repo.as_str().is_some_and(repository_name))
                && value.get("tag").is_none_or(printable)
                && value.get("title").is_none_or(printable),
            "Invalid recorded GitHub Release selector"
        );
    }
    anyhow::ensure!(
        (value.is_null()
            || value.is_object()
            || (record.native_json && value.as_array().is_some_and(Vec::is_empty)))
            && value.get("path").is_none_or(printable)
            && value.get("structure").is_none_or(|layout| {
                matches!(layout.as_str(), Some("archive" | "latest" | "cas" | "xet"))
            })
            && value.get("path-append-label").is_none_or(Value::is_boolean),
        "Invalid recorded {provider} layout"
    );
    let mut view = remote_definition(value);
    if provider == "github" {
        let configured = github_prefix(view.project_prefix.as_ref())?;
        if let Some(prefix) = github_prefix(destination_prefix)? {
            anyhow::ensure!(
                configured.is_none_or(|name| name == prefix),
                "Conflicting recorded GitHub project prefixes"
            );
            view.project_prefix = Some(Value::String(prefix));
        }
    }
    Ok(Some(view))
}

/// A build's recorded identity: its version and the destinations it resolved.
#[derive(Default)]
pub(crate) struct Record {
    pub(crate) version: Option<String>,
    // Only native R JSON encodes an empty registration as an empty array.
    native_json: bool,
    pub(crate) uuid: Option<String>,
    /// GitHub title -> (repository, tag).
    pub(crate) github: BTreeMap<String, (Option<String>, String)>,
    /// Selected destinations that cannot safely use the ordinary Release reader.
    unsupported_github: BTreeMap<String, &'static str>,
    github_prefixes: BTreeMap<String, Value>,
    /// Local title -> recorded path (relative to the project, or projr's absolute).
    pub(crate) local: BTreeMap<String, String>,
    /// The build's merged configuration (projr history only).
    pub(crate) yml: Option<Value>,
    /// Each raw label's recorded source: `remote`, `version` (projr history only).
    pub(crate) raw_sources: Option<Value>,
}

fn buildlog_version(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    if !(2..=4).contains(&hashes) {
        return None;
    }
    let (version, _) = line[hashes..].strip_prefix(' ')?.split_once(':')?;
    (version.starts_with('v') && check_version(version).is_ok()).then_some(version)
}

/// A dated release header and its body, up to the next such entry.
pub(crate) struct BuildlogEntry<'a> {
    pub(crate) header: &'a str,
    pub(crate) version: &'a str,
    pub(crate) body: Vec<&'a str>,
}

/// Return whether the scanner is outside a Markdown fence after each line.
fn outside_fences() -> impl FnMut(&str) -> bool {
    let mut fence: Option<(char, usize)> = None;
    let mut list_indents = Vec::new();
    move |line| {
        let mut text = line.trim_start_matches(' ');
        let indent = line.len() - text.len();
        // Blank lines and fenced content leave the enclosing list levels intact.
        if fence.is_none() && !text.trim().is_empty() {
            while list_indents.last().is_some_and(|&level| level > indent) {
                list_indents.pop();
            }
        }
        let mut list_indent = list_indents.last().copied().unwrap_or(0);
        while fence.is_none()
            && indent <= list_indent + 3
            && let Some((bullet, rest)) = text.split_once([' ', '\t'])
            && (matches!(bullet, "-" | "*" | "+")
                || bullet.strip_suffix(['.', ')']).is_some_and(|n| {
                    (1..=9).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit())
                }))
        {
            text = rest.trim_start_matches([' ', '\t']);
            list_indent = line.len() - text.len();
            list_indents.push(list_indent);
        }
        if indent <= list_indent + 3
            && let Some(marker @ ('`' | '~')) = text.chars().next()
        {
            let length = text.chars().take_while(|c| *c == marker).count();
            if length >= 3 {
                match fence {
                    None if marker != '`' || !text[length..].contains('`') => {
                        fence = Some((marker, length))
                    }
                    Some((open, n))
                        if open == marker && length >= n && text[length..].trim().is_empty() =>
                    {
                        fence = None
                    }
                    _ => {}
                }
            }
        }
        fence.is_none()
    }
}

/// Iterate over a projr Markdown build log in its recorded order.
pub(crate) fn buildlog_entries(text: &str) -> impl Iterator<Item = BuildlogEntry<'_>> {
    let mut outside = outside_fences();
    let mut lines = text
        .lines()
        .map(move |line| {
            let version = if outside(line) {
                buildlog_version(line)
            } else {
                None
            };
            (line, version)
        })
        .peekable();
    std::iter::from_fn(move || {
        let (header, version) = lines
            .by_ref()
            .find_map(|(line, version)| version.map(|v| (line, v)))?;
        let mut body = Vec::new();
        while let Some((line, _)) = lines.next_if(|(_, version)| version.is_none()) {
            body.push(line);
        }
        Some(BuildlogEntry {
            header,
            version,
            body,
        })
    })
}

fn is_buildlog_heading(line: &str) -> bool {
    line.starts_with("**") && line.ends_with("**")
}

impl BuildlogEntry<'_> {
    /// An attempt marker inside a fenced example belongs to the example.
    pub(crate) fn has_attempt_marker(&self) -> bool {
        let mut outside = outside_fences();
        self.body
            .iter()
            .any(|line| outside(line) && line.starts_with("- Attempt: attempt-"))
    }

    /// Generated section titles and Markdown titles in authored text outside code fences.
    fn headings(&self) -> impl Iterator<Item = (usize, &str)> {
        let mut outside = outside_fences();
        self.body
            .iter()
            .copied()
            .enumerate()
            .filter(move |(_, line)| outside(line) && is_buildlog_heading(line))
    }

    /// The generated Metadata heading follows the entire free-form build description.
    pub(crate) fn metadata_start(&self) -> Option<usize> {
        self.headings()
            .filter_map(|(index, line)| (line == "**Metadata**").then_some(index))
            .last()
    }

    /// An unfinished example can hide generated YAML even when no heading is visible.
    pub(crate) fn has_unfinished_example_with(&self, heading: &str) -> bool {
        let mut outside = outside_fences();
        let mut hidden = false;
        let mut lines = self
            .body
            .iter()
            .copied()
            .filter(|line| !line.trim().is_empty())
            .peekable();
        while let Some(line) = lines.next() {
            if outside(line) {
                hidden = false;
            } else if hidden
                && line == "----"
                && lines
                    .peek()
                    .is_some_and(|next| buildlog_version(next).is_some())
            {
                // A fence in an older release cannot close this release's example.
                return true;
            } else if is_buildlog_heading(line) && lines.next_if_eq(&"```yaml").is_some() {
                hidden |= line == heading;
                // The YAML terminator cannot also close the enclosing example.
                for yaml in lines.by_ref() {
                    if yaml == "```" {
                        break;
                    }
                    if outside(yaml) {
                        hidden = false;
                        break;
                    }
                }
            }
        }
        hidden
    }

    /// Read the fenced YAML belonging to a generated heading of this release.
    pub(crate) fn yaml_block(&self, heading: &str) -> Result<Option<Value>> {
        let start = self.metadata_start();
        let mut found = None;
        let mut description = false;
        for (index, title) in self.headings().filter(|(i, _)| *i >= start.unwrap_or(0)) {
            if title == "**Description**" {
                description = true;
            }
            if title == heading {
                anyhow::ensure!(
                    found.replace(index).is_none(),
                    "Duplicate {heading} in the build log for {}.",
                    self.version
                );
            }
        }
        anyhow::ensure!(
            found.is_none() || !description || start.is_some(),
            "Cannot distinguish {heading} from the build description without its Metadata section"
        );
        let Some(at) = found else { return Ok(None) };
        let mut lines = self.body[at + 1..]
            .iter()
            .copied()
            .skip_while(|line| line.trim().is_empty());
        anyhow::ensure!(
            lines.next() == Some("```yaml"),
            "Missing YAML for {heading} in the build log for {}.",
            self.version
        );
        let mut yaml = Vec::new();
        for line in lines {
            if line == "```" {
                return Ok(Some(serde_yaml::from_str(&yaml.join("\n")).with_context(
                    || {
                        format!(
                            "Invalid YAML for {heading} in the build log for {}.",
                            self.version
                        )
                    },
                )?));
            }
            yaml.push(line);
        }
        anyhow::bail!("Incomplete YAML in the build log for {}.", self.version)
    }
}

/// Reads a projr `.projr/BUILDLOG.md` entry: the newest one, or `version`'s
/// (SATVILab/projr@5f915ef `R/get-project.R:1-48`). Its YAML blocks give the
/// build's configuration and the destinations resolved from placeholders.
pub(crate) fn buildlog_record(text: &str, version: Option<&str>) -> Result<Option<Record>> {
    let Some(entry) =
        buildlog_entries(text).find(|entry| version.is_none_or(|v| v == entry.version))
    else {
        return Ok(None);
    };
    let found = entry.version;
    let mut record = Record {
        version: Some(found.to_owned()),
        yml: entry.yaml_block("**`projr` config**")?,
        raw_sources: entry.yaml_block("**Raw-input sources**")?,
        ..Default::default()
    };
    if let Some(destinations) = entry.yaml_block("**Resolved archive destinations**")? {
        let recorded = |provider: &str| -> Vec<(String, String)> {
            destinations
                .get(provider)
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(title, value)| {
                    let destination = value.get("destination")?.as_str()?;
                    Some((title.clone(), destination.to_owned()))
                })
                .collect()
        };
        for (title, tag) in recorded("github") {
            if !record.accept_github_destination(&title, &destinations["github"][&title]) {
                continue;
            }
            let repository = destinations["github"][&title]
                .get("repo")
                .map(|value| {
                    let repo = value
                        .as_str()
                        .filter(|name| repository_name(name))
                        .context("Invalid recorded GitHub repository in BUILDLOG")?;
                    Ok::<_, anyhow::Error>(repo.to_owned())
                })
                .transpose()?;
            record.github.insert(title, (repository, tag));
        }
        record.local.extend(recorded("local"));
    }
    Ok(Some(record))
}

/// Checkout and replay use the first existing log, even if it lacks the requested entry.
pub(crate) const LOG_PATHS: [&str; 2] = [".projr/BUILDLOG.md", "BUILDLOG.md"];

/// Locate the checkout's preferred log, propagating inspection errors.
pub(crate) fn local_buildlog_path(root: &Utf8Path) -> Result<Option<Utf8PathBuf>> {
    for name in LOG_PATHS {
        let path = root.join(name);
        if crate::yml::configuration_entry_exists(&path)? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

// projr 0.27 searches the migrated log first, then both original locations.
fn markdown_record(
    version: Option<&str>,
    read: impl Fn(&str) -> Result<Option<String>>,
) -> Result<Option<Record>> {
    for path in [
        ".projr/legacy/BUILDLOG.md",
        ".projr/BUILDLOG.md",
        "BUILDLOG.md",
    ] {
        if let Some(text) = read(path)?
            && let Some(record) = buildlog_record(&text, version)?
        {
            return Ok(Some(record));
        }
    }
    Ok(None)
}

/// Read the selected Markdown entry, including logs moved during migration.
/// Without a selected version, refuse to guess when JSON history exists.
pub(crate) fn local_buildlog_record(
    root: &Utf8Path,
    version: Option<&str>,
) -> Result<Option<Record>> {
    if version.is_none() {
        reject_implicit_json_history(root)?;
    }
    markdown_record(version, |name| {
        let path = root.join(name);
        if missing(&path)? {
            return Ok(None);
        }
        crate::fs_utils::read_managed_text(path).map(Some)
    })
}

/// Read the first completed release header without parsing the logged configuration.
pub(crate) fn buildlog_base(root: &Utf8Path) -> Result<Option<String>> {
    use std::io::{BufRead, BufReader, Read};
    let Some(path) = local_buildlog_path(root)? else {
        return Ok(None);
    };
    crate::path_safety::resolve_path(path.as_std_path(), true)?;
    anyhow::ensure!(
        fs::symlink_metadata(&path)?.is_file(),
        "BUILDLOG must be a regular file"
    );
    let mut reader = BufReader::new(fs::File::open(&path)?).take(METADATA_LIMIT + 1);
    let mut line = String::new();
    let mut outside = outside_fences();
    while reader.read_line(&mut line)? != 0 {
        anyhow::ensure!(
            reader.limit() != 0,
            "BUILDLOG release header search exceeds the metadata limit"
        );
        let content = line.trim_end_matches(['\r', '\n']);
        if outside(content)
            && let Some(version) = buildlog_version(content)
            && version.split('.').count() == 3
            && !version.contains('-')
        {
            return Ok(Some(version.to_owned()));
        }
        line.clear();
    }
    Ok(None)
}

/// jsonlite writes empty unnamed lists as [] and named lists as objects.
fn recorded_map(value: &Value) -> Result<Option<&serde_json::Map<String, Value>>> {
    match value {
        Value::Null => Ok(None),
        Value::Array(values) if values.is_empty() => Ok(None),
        Value::Object(values) => Ok(Some(values)),
        _ => anyhow::bail!("Expected recorded mapping"),
    }
}

/// Read only the fields needed by local downloads. Do not echo configuration in errors.
fn native_record(bytes: &[u8], version: &str) -> Result<Record> {
    let mut json: Value = serde_json::from_slice(bytes)?;
    anyhow::ensure!(
        json["version"].as_str() == Some(version),
        "Version mismatch"
    );
    let mut record = Record {
        version: Some(version.to_owned()),
        native_json: true,
        ..Default::default()
    };
    if recorded_map(&json["yml"])?.is_some() {
        record.yml = Some(json["yml"].take());
    }
    if recorded_map(&json["raw_sources"])?.is_some() {
        record.raw_sources = Some(json["raw_sources"].take());
    }
    let Some(providers) = recorded_map(&json["destinations"])? else {
        return Ok(record);
    };
    for provider in ["local", "github"] {
        let Some(entries) = providers.get(provider) else {
            continue;
        };
        for (title, entry) in recorded_map(entries)?.into_iter().flatten() {
            let target = entry["destination"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
                .context("Missing destination")?
                .to_owned();
            if provider == "local" {
                record.local.insert(title.clone(), target);
            } else {
                if !record.accept_github_destination(title, entry) {
                    continue;
                }
                let repo = match &entry["repo"] {
                    Value::Null => None,
                    Value::String(repo) if repository_name(repo) => Some(repo.clone()),
                    _ => anyhow::bail!("Invalid repository"),
                };
                record.github.insert(title.clone(), (repo, target));
            }
        }
    }
    Ok(record)
}

/// Select the highest numeric version without reading unrelated records into memory.
fn newest_record_version(dir: &Utf8Path) -> Result<Option<String>> {
    let mut newest = None;
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        let Some(version) = name.to_str().and_then(|s| s.strip_suffix(".json")) else {
            continue;
        };
        if version.starts_with('v') && check_version(version).is_ok() {
            newest = newest.max(Some((version_key(version), version.to_owned())));
        }
    }
    Ok(newest.map(|(_, version)| version))
}

/// projr 0.27 reads the selected JSON first, then searches each legacy log for a match.
fn local_history(root: &Utf8Path, version: Option<&str>) -> Result<Option<Record>> {
    let dir = root.join(".projr/builds");
    crate::path_safety::resolve_path(dir.as_std_path(), true)?;
    if !missing(&dir)? {
        let selected = match version {
            Some(v) => Some(check_version(v)?),
            None => newest_record_version(&dir)?,
        };
        if let Some(selected) = selected {
            let path = dir.join(format!("{selected}.json"));
            if version.is_none() || !missing(&path)? {
                let bytes = crate::fs_utils::read_managed_bounded(&path, METADATA_LIMIT)
                    .with_context(|| format!("Cannot read build record for {selected}"))?;
                return native_record(&bytes, &selected)
                    .map(Some)
                    .map_err(|_| anyhow::anyhow!("Invalid build record for {selected}"));
            }
        }
    }
    for name in [
        ".projr/legacy/BUILDLOG.md",
        ".projr/BUILDLOG.md",
        "BUILDLOG.md",
    ] {
        let path = root.join(name);
        crate::path_safety::resolve_path(path.as_std_path(), true)?;
        if !missing(&path)?
            && let Some(record) = bounded_buildlog(&path, version)?
        {
            return Ok(Some(record));
        }
    }
    Ok(None)
}

fn bounded_buildlog(path: &Utf8Path, version: Option<&str>) -> Result<Option<Record>> {
    let bytes = crate::fs_utils::read_managed_bounded(path, METADATA_LIMIT)?;
    buildlog_record(std::str::from_utf8(&bytes)?, version)
}

/// Completed projcli attempts keep origins in their own companion Markdown log.
pub(crate) fn attempt_origins(root: &Utf8Path, version: &str) -> Result<Option<Record>> {
    let Some(path) = local_buildlog_path(root)? else {
        return Ok(None);
    };
    bounded_buildlog(&path, Some(version))
}

/// Replay and source still use the original Markdown lookup after attempts.
pub(crate) fn project_record(root: &Utf8Path, version: Option<&str>) -> Result<Record> {
    record_with_history(root, version, local_buildlog_record)
}

/// The fallback applies only when attempts did not supply destinations.
type HistoryReader = fn(&Utf8Path, Option<&str>) -> Result<Option<Record>>;

fn record_with_history(
    root: &Utf8Path,
    version: Option<&str>,
    history: HistoryReader,
) -> Result<Record> {
    let version = match version {
        Some(version) => Some(version.to_owned()),
        None => crate::history::last_completed(root)?,
    };
    if let Some(version) = &version
        && let Some(destinations) = crate::history::recorded_destinations(root, version)?
    {
        let mut record = Record {
            version: Some(version.clone()),
            uuid: Some(destinations.uuid),
            ..Default::default()
        };
        for target in destinations.targets {
            match (target.provider.as_str(), target.tag, target.path) {
                ("github", Some(tag), _) => {
                    record.github.insert(target.title, (target.repository, tag));
                }
                ("local", _, Some(path)) => {
                    record.local.insert(target.title, path);
                }
                _ => {}
            }
        }
        return Ok(record);
    }
    if let Some(record) = history(root, version.as_deref())? {
        return Ok(record);
    }
    Ok(Record {
        version,
        ..Default::default()
    })
}

/// Read the selected local build, giving completed attempt destinations priority.
pub(crate) fn download_record(root: &Utf8Path, version: Option<&str>) -> Result<Record> {
    record_with_history(root, version, local_history)
}

/// The checkout's VERSION when it names a completed (non-development) build.
pub(crate) fn completed_version_file(root: &Utf8Path) -> Result<Option<String>> {
    Ok(crate::version::checked_version_file(root)?
        .filter(|version| version.dev == 0)
        .map(|version| version.to_string(true)))
}

/// The provider `proj get` reads from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    /// Another local analysis or a registered local remote.
    Local,
    /// A GitHub repository's Releases or a registered GitHub remote.
    Github,
}

/// `proj get local|github` arguments (projr `projr_get_local/github`).
pub struct GetRequest {
    /// `--path` (local) or `--repo owner/repo[@branch]` (GitHub).
    pub direct: Option<String>,
    /// A remote title in the current project's configuration.
    pub remote: Option<String>,
    /// A concrete GitHub Release tag.
    pub tag: Option<String>,
    /// Labels to copy; empty copies the labels recorded for the build.
    pub labels: Vec<String>,
    /// Exact build version.
    pub version: Option<String>,
    /// Directory receiving `<out>/<label>/`.
    pub out: Utf8PathBuf,
    /// Allow replacing changed or extra files in the selected output directories.
    pub overwrite: bool,
    /// Profiles for the current project's configuration (`--remote`).
    pub profile: Option<String>,
}

/// The verified result of `proj get`.
#[derive(Debug, Serialize)]
pub struct GetOutcome {
    /// The build version copied.
    pub version: String,
    /// Each label's final directory.
    pub labels: Vec<Installed>,
}

struct Producer {
    root: Option<Utf8PathBuf>,
    yml: Value,
    record: Record,
    version: Option<String>,
    head: Option<String>,
    repository: Option<String>,
    metadata: Option<Source>,
}

pub(crate) const METADATA_LIMIT: u64 = 16 * 1024 * 1024;

// shortcut: refuse the selected JSON until its recorded configuration can be read.
fn reject_json_record(version: &str, exists: impl FnOnce(&str) -> Result<bool>) -> Result<()> {
    let path = format!(".projr/builds/{}.json", check_version(version)?);
    anyhow::ensure!(
        !exists(&path)?,
        "The projr build record {path} is unsupported for GitHub reads"
    );
    Ok(())
}

fn json_record_name(name: &str) -> bool {
    name.strip_suffix(".json")
        .is_some_and(|version| version.starts_with('v') && check_version(version).is_ok())
}

/// Do not select an older Markdown release when projr would use its JSON history.
fn reject_implicit_json_history(root: &Utf8Path) -> Result<()> {
    let dir = root.join(".projr/builds");
    crate::path_safety::resolve_path(dir.as_std_path(), true)?;
    if !missing(&dir)? {
        for entry in fs::read_dir(dir)? {
            anyhow::ensure!(
                !entry?.file_name().to_str().is_some_and(json_record_name),
                "Source lookup cannot select an implicit build from projr JSON history."
            );
        }
    }
    Ok(())
}

/// Reads a producer's metadata from one commit of a GitHub repository: its
/// configuration, BUILDLOG and the manifest indexes and snapshots for the build
/// (SATVILab/projr@5f915ef `R/get-project.R:99-230`).
fn github_producer(
    repository: &str,
    branch: Option<&str>,
    version: Option<&str>,
    labels: &[String],
    workspace: &Utf8Path,
) -> Result<Producer> {
    let client = github_client(
        repository,
        None,
        &crate::run_environment::RunEnvironment::inherited(),
    )?;
    let branch = match branch {
        Some(branch) => branch.to_owned(),
        None => client.default_branch()?,
    };
    let commit = client.branch_commit(&branch)?;
    let read = |path: &str| client.file_at(path, &commit, METADATA_LIMIT);
    if let Some(version) = version {
        reject_json_record(version, |path| Ok(read(path)?.is_some()))?;
    } else {
        let entries = client.entries_at(".projr/builds", &commit)?;
        anyhow::ensure!(
            entries.len() < 1000,
            "Cannot guarantee a complete GitHub build listing. Supply --version."
        );
        for entry in entries {
            if entry.kind == "file" && json_record_name(&entry.name) {
                anyhow::bail!(
                    "The projr build record .projr/builds/{} is unsupported for GitHub reads",
                    entry.name
                );
            }
        }
    }
    let record = markdown_record(version, |path| {
        read(path)?
            .map(String::from_utf8)
            .transpose()
            .context("BUILDLOG is not UTF-8")
    })?
    .unwrap_or(Record {
        version: version.map(str::to_owned),
        ..Default::default()
    });
    let mut config = None;
    for path in [
        "_projr.yml",
        ".projr/config/_projr.yml",
        ".projr/config/default.yml",
        "_projr/config/_projr.yml",
        "_projr/config/default.yml",
    ] {
        if let Some(bytes) = read(path)? {
            config = Some(
                serde_yaml::from_slice::<Value>(&bytes)
                    .context("Invalid producer configuration")?,
            );
            break;
        }
    }
    let mut version = version.map(str::to_owned).or(record.version.clone());
    if version.is_none()
        && let Some(bytes) = read("VERSION")?
    {
        let text = String::from_utf8_lossy(&bytes).trim().to_owned();
        let bare = text.strip_prefix('v').unwrap_or(&text);
        if !bare.is_empty()
            && bare
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        {
            version = Some(v_add(bare));
        }
    }
    let yml = config.or_else(|| record.yml.clone()).with_context(|| {
        format!(
            "No projr configuration in {repository} on {branch}. Supply --tag to read a release directly."
        )
    })?;
    let mut metadata = None;
    if let Some(version) = &version {
        let base = workspace.join("producer");
        let store = base.join("manifests");
        fs::create_dir_all(&store)?;
        let mut prefix = ".projr/manifests";
        let mut marker = read(&format!("{prefix}/FORMAT"))?;
        if marker.is_none() {
            prefix = "_projr/manifests";
            marker = read(&format!("{prefix}/FORMAT"))?;
        }
        if let Some(marker) = marker {
            fs::write(store.join("FORMAT"), marker)?;
            let directories: Vec<String> = if labels.is_empty() {
                client
                    .entries_at(prefix, &commit)?
                    .into_iter()
                    .filter(|entry| entry.kind == "dir")
                    .map(|entry| entry.name)
                    .filter(|name| {
                        !name.is_empty()
                            && name.bytes().all(|b| {
                                b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b)
                            })
                    })
                    .collect()
            } else {
                labels
                    .iter()
                    .map(|label| manifest_store::encode_component(label))
                    .collect()
            };
            let fetch = |file: &str| -> Result<()> {
                if let Some(bytes) = read(&format!("{prefix}/{file}"))? {
                    let target = store.join(file);
                    fs::create_dir_all(target.parent().context("Invalid manifest path")?)?;
                    fs::write(target, bytes)?;
                }
                Ok(())
            };
            for directory in &directories {
                fetch(&format!("{directory}/versions.csv"))?;
            }
            for entry in manifest_store::read_index(&store, None)? {
                if &entry.version == version {
                    fetch(&manifest_store::snapshot_path(&entry))?;
                }
            }
        } else if let Some(legacy) = read("manifest.csv")? {
            fs::write(base.join("manifest.csv"), legacy)?;
        }
        metadata = Some(Source {
            name: "producer".into(),
            store,
            csv: base.join("manifest.csv"),
            kind: Kind::Metadata,
        });
    }
    Ok(Producer {
        root: None,
        yml,
        record,
        version,
        head: Some(format!("ref: refs/heads/{branch}")),
        repository: Some(repository.to_owned()),
        metadata,
    })
}

fn local_producer(
    root: &Utf8Path,
    profile: Option<&str>,
    version: Option<&str>,
    history: HistoryReader,
) -> Result<Producer> {
    let record = record_with_history(root, version, history)?;
    let version = version.or(record.version.as_deref()).map(str::to_owned);
    Ok(Producer {
        root: Some(root.to_owned()),
        yml: crate::yml::get_combined_yml(profile, root)?,
        record,
        version,
        head: crate::template::Templates::checkout(root),
        repository: None,
        metadata: None,
    })
}

/// Reads `VERSION` from a remote: an older single-version file or a `Project:` line.
fn archive_version(text: &str) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let value = if lines.len() == 1 && !lines[0].contains(':') {
        lines[0].to_owned()
    } else {
        let projects: Vec<_> = lines
            .iter()
            .filter_map(|line| line.strip_prefix("Project:"))
            .map(str::trim)
            .collect();
        if projects.len() != 1 {
            return None;
        }
        projects[0].to_owned()
    };
    check_version(value.strip_suffix('*').unwrap_or(&value)).ok()
}

fn source_version(source: &Source, transfer: &Transfer<'_>) -> Result<Option<String>> {
    match &source.kind {
        Kind::Github { client, assets, .. } => {
            let zip = source.csv.with_file_name("VERSION.zip");
            if assets.contains_key("projr.zip") {
                if !zip.try_exists()? {
                    return Ok(None);
                }
            } else if let Some(asset) = assets.get("VERSION.zip") {
                client.download_listed(transfer.workspace, asset, &zip, METADATA_LIMIT)?;
            } else {
                return Ok(None);
            }
            let extracted = extract_metadata(&zip, METADATA_LIMIT, 100_000)?;
            let path = Utf8Path::from_path(extracted.path())
                .context("Extraction path must be UTF-8")?
                .join("VERSION");
            let text = if path.is_file() {
                Some(crate::fs_utils::read_managed_text(&path)?)
            } else {
                None
            };
            extracted.close()?;
            Ok(text.as_deref().and_then(archive_version))
        }
        Kind::Local { base, .. } => {
            let path = base.join("VERSION");
            if !crate::yml::configuration_entry_exists(&path)? {
                return Ok(None);
            }
            Ok(archive_version(&crate::fs_utils::read_managed_text(&path)?))
        }
        _ => Ok(None),
    }
}

pub(crate) fn labels_at(source: &Source, version: &str) -> Result<Vec<String>> {
    let mut labels: Vec<String> = Vec::new();
    let found: Vec<String> = if manifest_store::ready(&source.store)? {
        manifest_store::read_index(&source.store, None)?
            .into_iter()
            .filter(|entry| entry.version == version)
            .map(|entry| entry.label)
            .collect()
    } else {
        crate::manifest::read(&source.csv)?
            .into_iter()
            .filter(|row| row.version == version)
            .map(|row| row.label)
            .collect()
    };
    for label in found {
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    Ok(labels)
}

/// An absolute path whose existing prefix is canonical (macOS temporary paths
/// cross a symlink), without creating anything.
fn physical(path: &Utf8Path) -> Result<Utf8PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        Utf8PathBuf::try_from(std::env::current_dir()?)
            .context("Working directory must be UTF-8")?
            .join(path)
    };
    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    while missing(existing)? {
        rest.push(existing.file_name().context("Invalid output path")?);
        existing = existing.parent().context("Invalid output path")?;
    }
    let mut result =
        Utf8PathBuf::try_from(fs::canonicalize(existing)?).context("Output path must be UTF-8")?;
    for part in rest.into_iter().rev() {
        result.push(part);
    }
    Ok(result)
}

fn expand_home(path: &str) -> Result<Utf8PathBuf> {
    if path == "~" || path.starts_with("~/") {
        let home = std::env::var("HOME").context("Cannot resolve home-relative producer path")?;
        anyhow::ensure!(Utf8Path::new(&home).is_absolute(), "HOME must be absolute");
        return Ok(Utf8PathBuf::from(format!("{home}{}", &path[1..])));
    }
    Ok(Utf8PathBuf::from(path))
}

impl Record {
    /// Anchor a read at the producer. A projcli attempt stores literal paths.
    pub(crate) fn local_path(&self, root: &Utf8Path, target: &str) -> Result<Utf8PathBuf> {
        if self.uuid.is_some() {
            Ok(root.join(target))
        } else {
            Ok(root.join(expand_home(target)?))
        }
    }
}

/// Resolve a remote's recorded path or tag, falling back to its template.
/// With `optional`, a template that needs an
/// unrecorded `@uuid`, an unknown `@version` or a missing branch is skipped
/// (SATVILab/projr@5f915ef `R/get-project.R:50-97`).
fn remote_target(
    provider: Provider,
    title: &str,
    view: Option<&RemoteView>,
    producer: &Producer,
    version: Option<&str>,
    optional: bool,
) -> Result<Option<String>> {
    let recorded = match provider {
        Provider::Github => producer.record.github.get(title).map(|(_, tag)| tag),
        Provider::Local => producer.record.local.get(title),
    };
    if let Some(target) = recorded {
        return Ok(Some(target.clone()));
    }
    let template = match provider {
        Provider::Local => view
            .and_then(|view| view.path.clone())
            .unwrap_or_else(|| "_archive".into()),
        Provider::Github => view
            .and_then(|view| view.tag.clone().or(view.title.clone()))
            .unwrap_or_else(|| title.to_owned()),
    };
    let version = match (version, producer.root.as_deref()) {
        (None, Some(root)) if !optional && crate::template::needs_version(&template) => {
            completed_version_file(root)?
        }
        _ => version.map(str::to_owned),
    };
    let templates = crate::template::Templates::for_record(
        version,
        producer.head.clone(),
        producer.record.uuid.clone(),
    );
    match templates.expand(&template) {
        Ok(target) if provider == Provider::Github => {
            Ok(Some(crate::github_publication::tag_format(&target)))
        }
        Ok(target) => Ok(Some(target)),
        Err(_) if optional => Ok(None),
        Err(error) => Err(error.context(format!("Cannot resolve the destination of {title}"))),
    }
}

fn repository_name(text: &str) -> bool {
    let parts: Vec<_> = text.split('/').collect();
    parts.len() == 2
        && parts.iter().all(|part| {
            !part.is_empty()
                && *part != "."
                && *part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        })
}

/// Copies directories from another build into `<out>/<label>/` after verifying
/// every file against that build's manifest (projr `projr_get_local` and
/// `projr_get_github`, SATVILab/projr@5f915ef `R/get.R`).
///
/// A local `--path` must be the producing analysis's root; its own directories
/// and registered local remotes (plus the default `_archive`) are searched. A
/// GitHub `--repo` reads the producer's configuration, BUILDLOG and manifests
/// from one commit of its branch, then its registered GitHub remotes (plus
/// `archive`). `--remote` names a remote in the current project; `--tag` reads a
/// Release directly. Without `--version`, the producer's completed build (or the
/// remote's advertised project version) is used.
pub fn get(root: &Utf8Path, provider: Provider, request: &GetRequest) -> Result<GetOutcome> {
    let (_guard, workspace) = workspace()?;
    let transfer = Transfer {
        workspace: &workspace,
    };
    let Resolved {
        sources,
        version,
        labels,
    } = resolve_with_history(
        root,
        provider,
        request,
        &transfer,
        ReadCredentials::Registered(&RunEnvironment::inherited()),
        match provider {
            Provider::Local if request.remote.is_some() && request.version.is_none() => {
                // Use the current registration but keep any concrete destination.
                |root, version| {
                    Ok(local_history(root, version)?.map(|record| Record {
                        yml: None,
                        ..record
                    }))
                }
            }
            _ => local_history,
        },
    )?
    .context("No published manifest found for the selected source.")?;
    anyhow::ensure!(!labels.is_empty(), "No published labels for {version}.");
    let out = physical(&request.out)?;
    let paths: Vec<Utf8PathBuf> = labels.iter().map(|label| out.join(label)).collect();
    let mut protected = Vec::new();
    for source in &sources {
        match &source.kind {
            Kind::Local { base, .. } => protected.push(base.clone()),
            Kind::Project {
                protected: paths,
                dirs,
            } => {
                protected.extend(paths.iter().cloned());
                protected.extend(dirs.values().flatten().cloned());
            }
            _ => {}
        }
    }
    // Keep downloads out of the current project's metadata.
    check_destinations(Some(root), &paths, &protected)?;
    fs::create_dir_all(&out).with_context(|| format!("Cannot create {out}"))?;
    let labels = install(
        Install {
            sources: &sources,
            labels: &labels,
            paths: &paths,
            version: &version,
            overwrite: request.overwrite,
            option: "--overwrite",
        },
        &transfer,
    )?;
    Ok(GetOutcome { version, labels })
}

/// The manifest sources, completed version and labels a read uses, with only
/// metadata downloaded into the workspace (projr `.get_resolve`,
/// SATVILab/projr@5f915ef `R/get.R:95-340`).
pub(crate) struct Resolved {
    /// Manifest sources in priority order.
    pub(crate) sources: Vec<Source>,
    /// The requested version, else the producer's completed build, else the
    /// first source's advertised project version.
    pub(crate) version: String,
    /// The requested labels, else those recorded at `version`.
    pub(crate) labels: Vec<String>,
}

fn remote_titles(record: &Record, current: &Value, provider_key: &str) -> Vec<String> {
    let mut titles: Vec<String> = Vec::new();
    let [registered, inline] = recorded_registries(record, provider_key);
    for value in [registered, inline, &current["remotes"][provider_key]] {
        for title in value.as_object().into_iter().flat_map(|map| map.keys()) {
            if !titles.contains(title) {
                titles.push(title.clone());
            }
        }
    }
    if !titles.iter().any(|title| title == "archive") {
        titles.push("archive".into());
    }
    titles
}

/// Resolve all eligible local archive locations from the selected commit's
/// configuration and build record. Relative paths belong to the original local
/// producer. A detached scratch worktree cannot resolve the build's branch.
pub(crate) fn replay_local_archives(
    baseline: &Utf8Path,
    producer_root: &Utf8Path,
    version: &str,
    branch: &str,
    profile: &str,
) -> Result<Vec<Source>> {
    let mut producer = local_producer(
        baseline,
        Some(profile),
        Some(version),
        local_buildlog_record,
    )?;
    producer.head = Some(format!("ref: refs/heads/{branch}"));
    let mut sources = Vec::new();
    for title in remote_titles(&producer.record, &producer.yml, "local") {
        let view = recorded_view(&producer.record, "local", &title)?.or(remote_view(
            &producer.yml,
            "local",
            &title,
        )?);
        if view.as_ref().is_some_and(|v| v.disabled || !v.ordinary) {
            continue;
        }
        let Some(target) = remote_target(
            Provider::Local,
            &title,
            view.as_ref(),
            &producer,
            Some(version),
            true,
        )?
        else {
            continue;
        };
        let path = producer.record.local_path(producer_root, &target)?;
        sources.push(local_source(
            format!("local:{title}"),
            path,
            view.as_ref().is_none_or(|v| v.archive),
            view.as_ref().is_none_or(|v| v.append),
        ));
    }
    Ok(sources)
}

/// Caller environment used by GitHub reads. Only an active registration in
/// the caller's project can choose a named credential.
#[derive(Clone, Copy)]
pub(crate) enum ReadCredentials<'a> {
    /// Use the token name from an active remote registration.
    Registered(&'a RunEnvironment),
    /// Allow only the caller's default credentials when fetching a foreign project.
    Default(&'a RunEnvironment),
}

impl<'a> ReadCredentials<'a> {
    /// The caller's environment for resolving the API endpoint and credentials.
    pub(crate) fn environment(self) -> &'a RunEnvironment {
        match self {
            Self::Registered(env) | Self::Default(env) => env,
        }
    }
}

/// Resolves a `proj get` request without installing anything. None when no
/// selected source has published a manifest (a missing Release or local
/// archive); listing, download and parse failures are errors. A trusted project
/// supplies its credential environment. An automatic fetch from a fresh clone
/// uses only the caller’s default credentials.
pub(crate) fn resolve(
    root: &Utf8Path,
    provider: Provider,
    request: &GetRequest,
    transfer: &Transfer<'_>,
    credentials: ReadCredentials<'_>,
) -> Result<Option<Resolved>> {
    resolve_with_history(
        root,
        provider,
        request,
        transfer,
        credentials,
        local_buildlog_record,
    )
}

fn resolve_with_history(
    root: &Utf8Path,
    provider: Provider,
    request: &GetRequest,
    transfer: &Transfer<'_>,
    credentials: ReadCredentials<'_>,
    history: HistoryReader,
) -> Result<Option<Resolved>> {
    let direct_flag = if provider == Provider::Local {
        "--path"
    } else {
        "--repo"
    };
    anyhow::ensure!(
        request.direct.is_some() != request.remote.is_some(),
        "Supply exactly one of {direct_flag} and --remote."
    );
    anyhow::ensure!(
        provider == Provider::Github || request.tag.is_none(),
        "--tag applies only to GitHub"
    );
    check_labels(&request.labels)?;
    let version = request.version.as_deref().map(check_version).transpose()?;
    let workspace = transfer.workspace;
    let mut producer = if request.remote.is_some() {
        let profiles = crate::run_context::select_profiles(request.profile.as_deref(), root)?;
        local_producer(root, Some(&profiles.join(",")), version.as_deref(), history)?
    } else if provider == Provider::Local {
        let direct = request.direct.as_deref().unwrap_or_default();
        let path = Utf8PathBuf::try_from(
            fs::canonicalize(direct).context("Cannot find the producing analysis")?,
        )
        .context("Producer path must be UTF-8")?;
        anyhow::ensure!(
            crate::ignore::root_from(&path).as_deref() == Some(path.as_path()),
            "--path must be the root of the producing projr analysis."
        );
        let mut producer = local_producer(&path, None, version.as_deref(), history)?;
        if producer.version.is_none() {
            producer.version = completed_version_file(&path)?;
        }
        producer
    } else {
        let direct = request.direct.as_deref().unwrap_or_default();
        let (repository, branch) = match direct.split_once('@') {
            Some((repository, branch)) => (repository, Some(branch)),
            None => (direct, None),
        };
        anyhow::ensure!(
            repository_name(repository)
                && branch.is_none_or(|b| !b.is_empty() && !b.chars().any(char::is_whitespace)),
            "--repo must be owner/repo or owner/repo@branch."
        );
        if request.tag.is_none() {
            github_producer(
                repository,
                branch,
                version.as_deref(),
                &request.labels,
                workspace,
            )?
        } else {
            Producer {
                root: None,
                yml: Value::Null,
                record: Record::default(),
                version: None,
                head: None,
                repository: Some(repository.to_owned()),
                metadata: None,
            }
        }
    };
    let direct_source = request.remote.is_none() && request.tag.is_none();
    let mut version = if direct_source {
        version.or(producer.version.clone())
    } else {
        version
    };
    let mut sources = Vec::new();
    if provider == Provider::Local
        && request.remote.is_none()
        && let Some(producer_root) = &producer.root
    {
        let config = crate::restore::projected_config(&producer.yml, producer_root)?;
        let templates = crate::template::Templates::for_record(
            version.clone(),
            producer.head.clone(),
            producer.record.uuid.clone(),
        );
        let producer_path = |path: &Utf8Path| -> Result<Utf8PathBuf> {
            anyhow::ensure!(
                !crate::template::needs_git_tag(path.as_str()),
                "Unsupported producer directory placeholder: @git-tag"
            );
            Ok(producer_root.join(expand_home(&templates.expand(path.as_str())?)?))
        };
        let mut dirs = BTreeMap::new();
        let mut protected = vec![producer_root.clone()];
        // A historical lookup can bypass the current archive entirely. Keep both
        // locations protected without changing the manifest search order.
        let mut protect_record = |record: &Record| -> Result<()> {
            for target in record.local.values() {
                protected.push(record.local_path(producer_root, target)?);
            }
            Ok(())
        };
        protect_record(&producer.record)?;
        if request.version.is_some() {
            // The selected version cannot reconstruct a later build's @version or @uuid.
            protect_record(&record_with_history(producer_root, None, history)?)?;
        }
        if let Some(active) = producer.yml["remotes"]["local"].as_object() {
            for entry in active.values() {
                if let Some(path) = entry["path"].as_str()
                    && !path.trim().is_empty()
                    && let Ok(target) = templates.expand(path)
                {
                    protected.push(producer_root.join(&target));
                    if producer.record.uuid.is_none()
                        && target.starts_with('~')
                        && let Ok(expanded) = expand_home(&target)
                        && expanded.is_absolute()
                    {
                        protected.push(expanded);
                    }
                }
            }
        }
        for (label, directory) in &config.directories {
            // The build inventories the active path literally, even with placeholders.
            let literal = config.get_path(producer_root, label)?;
            let path = directory.path.as_str();
            let mut candidates = if templates.head().is_none()
                && crate::template::needs_branch(path)
                && !crate::template::needs_git_tag(path)
            {
                Vec::new()
            } else {
                vec![producer_path(&directory.path)?]
            };
            if !candidates.contains(&literal) {
                candidates.push(literal);
            }
            dirs.insert(label.clone(), candidates);
        }
        if let Some(yml) = &producer.record.yml
            && let Some(recorded) = recorded_map(&yml["directories"])?
        {
            // Validate just the paths. A native record may include unrelated R settings.
            let mut paths = serde_json::Map::new();
            for (label, directory) in recorded {
                if let Some(path) = directory.get("path").filter(|path| !path.is_null()) {
                    paths.insert(label.clone(), serde_json::json!({"path": path}));
                }
            }
            let original = crate::restore::projected_config(
                &serde_json::json!({"directories": paths}),
                producer_root,
            )?;
            for (label, directory) in original.directories {
                let path = producer_path(&directory.path)?;
                if let Some(current) = dirs.insert(label, vec![path]) {
                    protected.extend(current);
                }
            }
        }
        sources.push(Source {
            name: "project".into(),
            store: manifest_store::project_store(producer_root),
            csv: producer_root.join("manifest.csv"),
            kind: Kind::Project { protected, dirs },
        });
    }
    let has_metadata = producer.metadata.is_some();
    if let Some(metadata) = producer.metadata.take() {
        sources = vec![metadata];
    }
    let provider_key = if provider == Provider::Local {
        "local"
    } else {
        "github"
    };
    let active_github =
        provider == Provider::Github && request.remote.is_some() && request.version.is_none();
    let titles: Vec<String> = if let Some(remote) = &request.remote {
        let bare = match remote.split_once(':') {
            Some((kind, rest)) if kind == provider_key && !rest.is_empty() => rest,
            _ => remote.as_str(),
        };
        vec![bare.to_owned()]
    } else if let Some(tag) = &request.tag {
        vec![tag.clone()]
    } else {
        remote_titles(&producer.record, &producer.yml, provider_key)
    };
    let environment = credentials.environment();
    let mut producer_archive_selected = false;
    for title in titles {
        let view = if request.tag.is_some() && request.remote.is_none() {
            None
        } else if !active_github
            && let Some(recorded) = recorded_view(&producer.record, provider_key, &title)?
        {
            Some(recorded)
        } else {
            remote_view(&producer.yml, provider_key, &title)?
        };
        anyhow::ensure!(
            view.is_some() || request.remote.is_none(),
            "Unknown {provider_key} remote: {title}"
        );
        if let Some(view) = &view {
            if direct_source && (view.disabled || !view.ordinary) {
                continue;
            }
            anyhow::ensure!(
                view.ordinary,
                "CAS/Xet remotes require an explicit snapshot"
            );
        }
        // remote_titles appends an implicit archive after all configured projects.
        if producer_archive_selected
            && title == "archive"
            && view.is_none()
            && !producer.record.github.contains_key(&title)
        {
            continue;
        }
        let target = match &request.tag {
            Some(tag) => Some(tag.clone()),
            None => remote_target(
                provider,
                &title,
                view.as_ref(),
                &producer,
                version.as_deref().or(producer.version.as_deref()),
                direct_source,
            )?,
        };
        let Some(target) = target else {
            continue;
        };
        let view = view.unwrap_or(RemoteView {
            archive: true,
            append: true,
            ..Default::default()
        });
        match provider {
            Provider::Local => {
                let base = producer
                    .record
                    .local_path(producer.root.as_deref().unwrap_or(root), &target)?;
                let source =
                    local_source(format!("local:{title}"), base, view.archive, view.append);
                if manifest_store::ready(&source.store)? || !missing(&source.csv)? || has_metadata {
                    sources.push(source);
                } else if let Some(Source {
                    kind: Kind::Project { protected, .. },
                    ..
                }) = sources.first_mut()
                    && let Kind::Local { base, .. } = source.kind
                {
                    protected.push(base);
                }
            }
            Provider::Github => {
                if active_github && request.tag.is_none() {
                    producer.record.check_destination(&title)?;
                }
                let repository = match producer
                    .record
                    .github
                    .get(&title)
                    .filter(|_| !active_github)
                    .and_then(|(repository, _)| repository.clone())
                    .or(view.repo.clone())
                    .or(producer.repository.clone())
                {
                    Some(repository) => repository,
                    None => crate::restore::repository_in(
                        root,
                        None,
                        github_api(environment),
                        environment,
                    )?,
                };
                anyhow::ensure!(
                    repository_name(&repository),
                    "Invalid GitHub repository: {repository}"
                );
                if direct_source
                    && target == "archive"
                    && producer
                        .repository
                        .as_ref()
                        .is_some_and(|repo| repo.eq_ignore_ascii_case(&repository))
                {
                    producer_archive_selected = true;
                }
                let token = if matches!(credentials, ReadCredentials::Registered(_))
                    && request.remote.is_some()
                {
                    let active = &producer.yml["remotes"][provider_key][&title];
                    let token = crate::git::configured_token_name(active)?;
                    anyhow::ensure!(
                        token.is_none() || unsupported_transport(active).is_none(),
                        "Unsupported archive transport for the configured GitHub credential"
                    );
                    token.map(str::to_owned)
                } else {
                    None
                };
                if let Some(source) = github_source(
                    GithubTarget {
                        token,
                        repository,
                        tag: target,
                        project_prefix: github_prefix(view.project_prefix.as_ref())?,
                        prefix: view.path.clone(),
                        append: view.append,
                        archive: view.archive,
                        direct_tag: request.tag.is_some() && request.remote.is_none(),
                    },
                    transfer,
                    environment,
                )? {
                    sources.push(source);
                }
            }
        }
    }
    if sources.is_empty() {
        return Ok(None);
    }
    if version.is_none() {
        version = source_version(&sources[0], transfer)?;
    }
    let version =
        version.context("No completed build recorded at this source. Supply --version.")?;
    let mut labels = request.labels.clone();
    if labels.is_empty() {
        for source in sources
            .iter()
            .filter(|source| !matches!(source.kind, Kind::Metadata))
        {
            for label in labels_at(source, &version)? {
                if !labels.contains(&label) {
                    labels.push(label);
                }
            }
        }
        if has_metadata {
            let metadata = &sources[0];
            for label in labels_at(metadata, &version)? {
                if labels.contains(&label) {
                    continue;
                }
                let Some(snap) = snapshot(&metadata.store, &metadata.csv, &label, &version)? else {
                    continue;
                };
                let mut present = false;
                for source in &sources[1..] {
                    present |= !matching_versions(source, &label, snap.id.as_deref())?.is_empty();
                }
                if !present {
                    for source in &sources[1..] {
                        for other in &snap.versions {
                            present |= labels_at(source, other)?.contains(&label);
                        }
                    }
                }
                if present {
                    labels.push(label);
                }
            }
        }
    }
    check_labels(&labels)?;
    Ok(Some(Resolved {
        sources,
        version,
        labels,
    }))
}
