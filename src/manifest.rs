//! Projr-compatible build inventories, independent of CAS remote objects.
//! MD5 is retained for compatibility, not used as a security/authenticity proof.
use anyhow::Context;
use camino::Utf8Path;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
};

/// One historical projr inventory row. Empty labels use blank fn/hash strings;
/// versions include a leading v, and file rows carry a lowercase content digest.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ManifestRow {
    /// Explicit directory label.
    pub label: String,
    /// Slash-separated filename relative to that directory; blank for empty.
    pub r#fn: String,
    /// Build release version, including leading v.
    pub version: String,
    /// Bare MD5 or tagged md5, blake3 or sha256 file digest; blank only with an empty filename.
    pub hash: String,
}

impl ManifestRow {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        crate::path_safety::validate_directory_label(&self.label)?;
        anyhow::ensure!(
            self.version.starts_with('v')
                && self.version.len() > 1
                && !self.version.chars().any(char::is_control),
            "Invalid manifest version"
        );
        if self.r#fn.is_empty() {
            anyhow::ensure!(
                self.hash.is_empty(),
                "Empty manifest marker must have an empty hash"
            );
        } else {
            anyhow::ensure!(
                !self.r#fn.contains(['\\', ':', '\0'])
                    && self
                        .r#fn
                        .split('/')
                        .all(|part| !part.is_empty() && part != "." && part != ".."),
                "Unsafe manifest filename"
            );
            digest_format(&self.hash)?;
        }
        Ok(())
    }
}

/// The format of one ordinary file digest. Tags are part of the snapshot bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DigestFormat {
    Md5,
    TaggedMd5,
    Blake3,
    Sha256,
}

pub(crate) fn digest_format(hash: &str) -> anyhow::Result<DigestFormat> {
    let (format, hex, length) = match hash.split_once(':') {
        None => (DigestFormat::Md5, hash, 32),
        Some(("md5", hex)) => (DigestFormat::TaggedMd5, hex, 32),
        Some(("blake3", hex)) => (DigestFormat::Blake3, hex, 64),
        Some(("sha256", hex)) => (DigestFormat::Sha256, hex, 64),
        _ => anyhow::bail!("Unknown manifest file digest"),
    };
    anyhow::ensure!(
        hex.len() == length
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "Invalid manifest file digest"
    );
    Ok(format)
}

/// Compare an inventoried local file with its previous source record. Only
/// a change of algorithm requires reading the file again.
pub(crate) fn matches_record(
    path: &Utf8Path,
    observed: &str,
    previous: &str,
) -> anyhow::Result<bool> {
    fn bare(hash: &str) -> &str {
        hash.strip_prefix("md5:").unwrap_or(hash)
    }
    let previous = bare(previous);
    let observed = bare(observed);
    let format = digest_format(previous)?;
    if format == digest_format(observed)? {
        return Ok(previous == observed);
    }
    crate::path_safety::resolve_path(path.as_std_path(), true)?;
    anyhow::ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "Expected regular file: {path}"
    );
    Ok(hash_file(path, format, &mut vec![0; 65536])? == previous)
}

fn hash_file(path: &Utf8Path, format: DigestFormat, buffer: &mut [u8]) -> anyhow::Result<String> {
    let mut file =
        fs::File::open(path).with_context(|| format!("Cannot open manifest source {path}"))?;
    let mut stream = |consume: &mut dyn FnMut(&[u8])| -> anyhow::Result<()> {
        loop {
            let n = file
                .read(buffer)
                .with_context(|| format!("Cannot hash manifest source {path}"))?;
            if n == 0 {
                return Ok(());
            }
            consume(&buffer[..n]);
        }
    };
    Ok(match format {
        DigestFormat::Md5 | DigestFormat::TaggedMd5 => {
            let mut digest = md5::Context::new();
            stream(&mut |bytes| digest.consume(bytes))?;
            let tag = if format == DigestFormat::Md5 {
                ""
            } else {
                "md5:"
            };
            format!("{tag}{:x}", digest.finalize())
        }
        DigestFormat::Blake3 => {
            let mut digest = blake3::Hasher::new();
            stream(&mut |bytes| {
                digest.update(bytes);
            })?;
            format!("blake3:{}", digest.finalize())
        }
        DigestFormat::Sha256 => {
            let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
            stream(&mut |bytes| digest.update(bytes))?;
            format!(
                "sha256:{}",
                crate::manifest_store::hex(digest.finish().as_ref())
            )
        }
    })
}

/// Reads existing history, returning no rows only for an absent file.
/// Links, special files, malformed schemas and invalid rows fail closed.
pub fn read(path: &Utf8Path) -> anyhow::Result<Vec<ManifestRow>> {
    crate::path_safety::resolve_path(path.as_std_path(), true)?;
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
        Ok(metadata) => {
            anyhow::ensure!(
                metadata.is_file(),
                "Manifest must be a regular file: {path}"
            );
            crate::manifest_csv::decode(&fs::read(path)?)
                .with_context(|| format!("Cannot read manifest history {path}"))
        }
    }
}

/// Replaces a CSV using a same-directory temporary file and new inode, preserving
/// existing permissions and hard-link aliases. The parent must already exist.
/// Validates rows and destination guards before writing; errors preserve history.
pub fn write(path: &Utf8Path, rows: &[ManifestRow]) -> anyhow::Result<()> {
    let bytes = crate::manifest_csv::encode(rows)?;
    crate::path_safety::resolve_path(path.as_std_path(), true)?;
    let permissions = match fs::symlink_metadata(path) {
        Ok(metadata) => {
            anyhow::ensure!(
                metadata.is_file(),
                "Manifest must be a regular file: {path}"
            );
            Some(metadata.permissions())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let parent = path.parent().context("Manifest has no parent directory")?;
    let mut staged = tempfile::Builder::new()
        .prefix(".proj-manifest-")
        .tempfile_in(parent)?;
    staged.write_all(&bytes)?;
    if let Some(permissions) = permissions {
        fs::set_permissions(staged.path(), permissions)?;
    }
    staged.flush()?;
    crate::path_safety::resolve_path(path.as_std_path(), true)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) => anyhow::ensure!(metadata.is_file(), "Manifest destination changed: {path}"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    staged
        .persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("Cannot replace manifest {path}"))?;
    Ok(())
}

/// Retains first occurrences of exact rows in supplied order. Unlike concatenated
/// string keys, tuple equality cannot collapse distinct filenames/labels.
pub fn deduplicate(rows: impl IntoIterator<Item = ManifestRow>) -> Vec<ManifestRow> {
    let mut seen = HashSet::new();
    rows.into_iter()
        .filter(|row| seen.insert(row.clone()))
        .collect()
}

/// Decide at each entry before descending. Staging can belong to another
/// checkout or an inactive profile, even when no cache is selected here.
pub(crate) fn cache_payload(relative: &Utf8Path) -> anyhow::Result<bool> {
    if relative == "projr" {
        return Ok(false);
    }
    if relative
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("staging"))
        && let Some(parent) = relative.parent()
        && parent
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(".projr"))
    {
        anyhow::ensure!(
            parent.components().count() == 1,
            "Cache contains nested build staging at {relative}. Choose a separate directory."
        );
        return Ok(false);
    }
    Ok(true)
}

/// Older histories can name staging files even after inventory rules change.
pub(crate) fn check_send_row(row: &ManifestRow) -> anyhow::Result<()> {
    if crate::get::is_cache(&row.label) {
        for path in Utf8Path::new(&row.r#fn).ancestors() {
            anyhow::ensure!(
                cache_payload(path)?,
                "Cannot publish private build staging in {}",
                row.label
            );
        }
    }
    Ok(())
}

/// Recheck staging after analysis. A whole-tree transfer cannot skip private entries.
pub(crate) fn check_cache_tree(label: &str, path: &Utf8Path, whole: bool) -> anyhow::Result<()> {
    if crate::get::is_cache(label) && path.try_exists()? {
        crate::fs_utils::validate_copy_source_tree(path, &|child| {
            let include = cache_payload(child.strip_prefix(path)?)?;
            anyhow::ensure!(
                include || !whole,
                "Cannot publish {label} as a complete snapshot with private build staging at {child}"
            );
            Ok(include)
        })?;
    }
    Ok(())
}

// Shared physical file inventory; no version/label or persistence policy.
pub(crate) fn inventory_directory(
    directory: &Utf8Path,
    cache: bool,
) -> anyhow::Result<Vec<(String, String)>> {
    inventory(directory, cache, true, &[])
}

/// Read an existing directory. Absence, including disappearance before enumeration, is an error.
pub(crate) fn inventory_required(
    directory: &Utf8Path,
    cache: bool,
) -> anyhow::Result<Vec<(String, String)>> {
    inventory(directory, cache, false, &[])
}

// For verification, select the digest by path in the sorted snapshot.
// Additional files and new captures keep the legacy bare MD5 default.
pub(crate) fn inventory(
    directory: &Utf8Path,
    cache: bool,
    allow_missing: bool,
    expected: &[(String, String)],
) -> anyhow::Result<Vec<(String, String)>> {
    fn visit(
        root: &Utf8Path,
        path: &Utf8Path,
        cache: bool,
        allow_missing: bool,
        expected: &[(String, String)],
        files: &mut Vec<(String, String)>,
        buffer: &mut [u8],
    ) -> anyhow::Result<()> {
        crate::path_safety::resolve_path(path.as_std_path(), true)?;
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && allow_missing => {
                return Ok(());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot inspect source {path}"));
            }
        };
        anyhow::ensure!(
            metadata.is_dir(),
            "Manifest source must be a real directory: {path}"
        );
        for entry in fs::read_dir(path)
            .with_context(|| format!("Cannot enumerate manifest source {path}"))?
        {
            let entry =
                entry.with_context(|| format!("Cannot inspect manifest entry in {path}"))?;
            let child = camino::Utf8PathBuf::try_from(entry.path())
                .context("Manifest filename must be UTF-8")?;
            let relative = child.strip_prefix(root)?;
            if cache && !cache_payload(relative)? {
                continue;
            }
            let relative = relative.as_str().replace(std::path::MAIN_SEPARATOR, "/");
            let ty = entry
                .file_type()
                .with_context(|| format!("Cannot inspect manifest source type {child}"))?;
            if ty.is_dir() {
                visit(root, &child, cache, false, expected, files, buffer)?;
            } else {
                anyhow::ensure!(
                    ty.is_file(),
                    "Manifest source must contain only real files/directories: {child}"
                );
                crate::path_safety::resolve_path(child.as_std_path(), true)?;
                let format = match expected.binary_search_by(|(name, _)| name.cmp(&relative)) {
                    Ok(index) => digest_format(&expected[index].1)?,
                    Err(_) => DigestFormat::Md5,
                };
                files.push((relative, hash_file(&child, format, buffer)?));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    // Reuse one heap buffer: a large local in recursive visit reserves it at every depth.
    let mut buffer = vec![0u8; 65536];
    visit(
        directory,
        directory,
        cache,
        allow_missing,
        expected,
        &mut files,
        &mut buffer,
    )?;
    files.sort();
    Ok(files)
}

/// Recursively inventories regular files using streaming MD5. Missing/empty
/// directories get an empty marker; inspection/read failures propagate.
/// Cache captures exclude projr/ and .projr/staging/ and reject nested staging.
/// Links and special files are rejected; no file is executed or mutated.
pub fn capture_directory(
    label: &str,
    directory: &Utf8Path,
    version: &str,
    cache: bool,
) -> anyhow::Result<Vec<ManifestRow>> {
    let mut files = inventory_directory(directory, cache)?;
    if files.is_empty() {
        files.push((String::new(), String::new()));
    }
    files
        .into_iter()
        .map(|(r#fn, hash)| {
            let row = ManifestRow {
                label: label.to_owned(),
                r#fn,
                version: version.to_owned(),
                hash,
            };
            row.validate()?;
            Ok(row)
        })
        .collect()
}

fn build_labels(config: &crate::yml::ValidatedConfig) -> impl Iterator<Item = (&str, bool)> {
    config.directories.iter().filter_map(|(label, directory)| {
        let cache = label.to_ascii_lowercase().starts_with("cache");
        directory
            .hash
            .unwrap_or(!cache)
            .then_some((label.as_str(), cache))
    })
}

/// Reject private storage under any tree the build inventories or copies.
pub(crate) fn validate_temporary_directory<'a>(
    root: &Utf8Path,
    config: &crate::yml::ValidatedConfig,
    includes: &crate::directory_include::Includes,
    is_dev: bool,
    transfer_sources: impl Iterator<Item = &'a camino::Utf8PathBuf>,
) -> anyhow::Result<()> {
    let check = crate::path_safety::temporary_directory_check()?;
    // Includes still copy into staging during previews and output-disabled builds.
    for path in includes.paths() {
        check(path).with_context(|| {
            format!("Cannot use directory include source or destination {path}")
        })?;
    }
    if is_dev {
        return Ok(());
    }
    if config.output_run.unwrap_or(true) {
        for (label, _) in build_labels(config) {
            check(&config.get_path(root, label)?)
                .with_context(|| format!("Cannot use inventoried directory '{label}'"))?;
        }
    }
    // Legacy local CAS uses configured content directly, without a tree plan.
    if let Some(remotes) = &config.remotes.local {
        for target in &config.dest {
            let remote = remotes
                .get(target)
                .context("Validated publication target disappeared")?;
            for label in &remote.content {
                check(&config.get_path(root, label)?)?;
            }
        }
    }
    for path in transfer_sources {
        check(path)?;
    }
    Ok(())
}

pub(crate) fn capture_build(
    root: &Utf8Path,
    config: &crate::yml::ValidatedConfig,
    version: &str,
    pre: bool,
) -> anyhow::Result<Vec<ManifestRow>> {
    let mut labels: Vec<_> = build_labels(config).collect();
    labels.sort_by_key(|(label, _)| *label);
    let mut rows = Vec::new();
    for (label, cache) in labels {
        if (label.to_ascii_lowercase().starts_with("raw") || cache) != pre {
            continue;
        }
        rows.extend(capture_directory(
            label,
            &config.get_path(root, label)?,
            version,
            cache,
        )?);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_digests_require_an_exact_tag_length_and_lowercase_hex() {
        for (tag, length) in [("", 32), ("md5:", 32), ("sha256:", 64), ("blake3:", 64)] {
            let hex = "a".repeat(length);
            assert!(digest_format(&format!("{tag}{hex}")).is_ok());
            for invalid in [
                &hex[1..],
                &format!("{hex}a"),
                &hex.to_uppercase(),
                &format!("g{}", &hex[1..]),
            ] {
                assert!(digest_format(&format!("{tag}{invalid}")).is_err());
            }
        }
        for tag in ["SHA256:", "sha-256:", "unknown:", "", "blake3::"] {
            assert!(digest_format(&format!("{tag}{}", "0".repeat(64))).is_err());
        }
    }
}
