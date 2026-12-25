use crate::ignore::root;
use anyhow::Context;
use camino::Utf8Path;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;

/// Represents the project version separated into standard semantic components.
///
/// This structure holds the `major`, `minor`, `patch`, and an optional `dev` field.
/// The `dev` field accommodates build cycles or pre-release versioning natively supported
/// by certain runtime dependencies.
///
/// # Errors
///
/// Serialization and deserialization operations might fail if the input JSON
/// doesn't contain valid numbers for the corresponding fields.
///
/// ```rust
/// use proj::version::ProjVersion;
/// let version = ProjVersion { major: 1, minor: 2, patch: 3, dev: 0 };
/// assert_eq!(version.major, 1);
/// ```
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ProjVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    #[serde(default)]
    pub dev: u32,
}

impl ProjVersion {
    /// Formats the version as a standard string identifier.
    ///
    /// It can optionally prefix the string with a "v" character. The `dev` component
    /// is included only if it is strictly greater than 0.
    ///
    /// # Errors
    ///
    /// This method is infallible and should not produce an error under normal memory conditions.
    ///
    /// ```rust
    /// use proj::version::ProjVersion;
    /// let version = ProjVersion { major: 1, minor: 2, patch: 3, dev: 4 };
    /// assert_eq!(version.to_string(true), "v1.2.3.4");
    /// assert_eq!(version.to_string(false), "1.2.3.4");
    /// ```
    pub fn to_string(&self, include_v: bool) -> String {
        let prefix = if include_v { "v" } else { "" };
        if self.dev > 0 {
            format!(
                "{}{}.{}.{}.{}",
                prefix, self.major, self.minor, self.patch, self.dev
            )
        } else {
            format!("{}{}.{}.{}", prefix, self.major, self.minor, self.patch)
        }
    }

    /// Canonical versioned-cache key: leading v and a hyphenated dev component.
    /// Existing version text APIs retain their accepted dotted spelling.
    /// ```rust
    /// let version = proj::ProjVersion { major: 1, minor: 2, patch: 3, dev: 4 };
    /// assert_eq!(version.cache_key(), "v1.2.3-4");
    /// ```
    pub fn cache_key(&self) -> String {
        let release = format!("v{}.{}.{}", self.major, self.minor, self.patch);
        if self.dev > 0 {
            format!("{release}-{}", self.dev)
        } else {
            release
        }
    }

    /// Parses a raw string into a structured `ProjVersion`.
    ///
    /// This handles multiple variations of string formatting, including JSON formatted
    /// structures and various text formats like "v1.2.3.4", "v1.2.3-4", and "1.2.3".
    ///
    /// # Errors
    ///
    /// Returns `None` for malformed JSON, unsupported suffixes, extra text
    /// or components outside the range of a `u32`. Surrounding whitespace is ignored.
    ///
    /// ```rust
    /// use proj::version::ProjVersion;
    /// let version = ProjVersion::parse("v1.2.3.4").unwrap();
    /// assert_eq!(version.major, 1);
    /// assert_eq!(version.dev, 4);
    /// ```
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.starts_with('{') {
            return serde_json::from_str(s).ok();
        }
        let re =
            Regex::new(r"(?i)\A(?:Version:\s*)?v?([0-9]+)\.([0-9]+)\.([0-9]+)(?:[.\-]([0-9]+))?\z")
                .ok()?;
        let caps = re.captures(s)?;

        let major: u32 = caps.get(1)?.as_str().parse().ok()?;
        let minor: u32 = caps.get(2)?.as_str().parse().ok()?;
        let patch: u32 = caps.get(3)?.as_str().parse().ok()?;
        let dev: u32 = match caps.get(4) {
            Some(value) => value.as_str().parse().ok()?,
            None => 0,
        };

        Some(ProjVersion {
            major,
            minor,
            patch,
            dev,
        })
    }
}

/// Retrieves the current project version from the `VERSION` file.
///
/// Scans upward from the current working directory to locate the project root containing
/// the `VERSION` file. If found, it reads the content and parses it into a `ProjVersion`.
///
/// # Errors
///
/// Returns `None` if the project root cannot be detected, the `VERSION` file is unreadable,
/// or the file content cannot be parsed successfully.
///
/// ```rust
/// use std::fs;
/// use tempfile::TempDir;
/// use camino::Utf8Path;
/// use proj::version::{ProjVersion, version_get_from};
///
/// let temp = TempDir::new().unwrap();
/// let temp_utf8 = Utf8Path::from_path(temp.path()).unwrap();
/// let version_path = temp_utf8.join("VERSION");
/// fs::write(&version_path, "Version: v1.0.0").unwrap();
///
/// let version = version_get_from(&temp_utf8).unwrap();
/// assert_eq!(version.major, 1);
/// assert_eq!(version.minor, 0);
/// assert_eq!(version.patch, 0);
/// ```
pub fn version_get_from(root: &Utf8Path) -> Option<ProjVersion> {
    checked_version_file(root).ok().flatten()
}

/// A read-only selection may follow a VERSION link. A dangling link is an
/// invalid authority, not permission to select an older build.
pub(crate) fn checked_version_file(root: &Utf8Path) -> anyhow::Result<Option<ProjVersion>> {
    let path = root.join("VERSION");
    if !crate::yml::configuration_entry_exists(&path)? {
        return Ok(None);
    }
    let target = fs::canonicalize(&path).with_context(|| format!("Cannot resolve {path}"))?;
    let content = crate::fs_utils::read_managed_text(target)
        .with_context(|| format!("Cannot read {path}"))?;
    parse_version_file(&content).map(Some)
}

fn parse_version_file(text: &str) -> anyhow::Result<ProjVersion> {
    ProjVersion::parse(text).context("VERSION exists but is invalid: expected a version")
}

/// Read the checkout version for staging before a build starts. VERSION takes
/// precedence over the optional Version field in DESCRIPTION.
pub(crate) fn checkout_version(root: &Utf8Path) -> anyhow::Result<Option<ProjVersion>> {
    if let Some(text) = read_version_metadata(&root.join("VERSION"))? {
        return parse_version_file(&text).map(Some);
    }
    let Some(content) = read_version_metadata(&root.join("DESCRIPTION"))? else {
        return Ok(None);
    };
    content
        .lines()
        .find_map(|line| line.strip_prefix("Version:"))
        .map(|value| {
            ProjVersion::parse(value)
                .context("DESCRIPTION exists but is invalid: expected a version")
        })
        .transpose()
}

/// Thin production wrapper: Retrieves the current project version from the `VERSION` file using implicit system environment to find root.
///
/// # Errors
///
/// Returns `None` if the root cannot be detected or if the `VERSION` file is invalid.
///
/// ```rust,ignore
/// use proj::version::version_get;
/// let version = version_get();
/// ```
pub fn version_get() -> Option<ProjVersion> {
    let root = root()?;
    version_get_from(&root)
}

/// Set the project's `VERSION` while holding its exclusive `.projr/build.lock`.
///
/// Accepts a literal version string or structured JSON. The selected settings
/// determine whether to synchronize an existing `DESCRIPTION` (on by default).
///
/// # Errors
///
/// Fails if the writer claim is unavailable, settings or version metadata
/// are invalid, or a file cannot be written.
///
/// ```rust
/// use std::fs;
/// use tempfile::TempDir;
/// use camino::Utf8Path;
/// use proj::version::{ProjVersion, version_set_at};
///
/// let temp = TempDir::new().unwrap();
/// let canonical_root = temp.path().canonicalize().unwrap();
/// let temp_utf8 = Utf8Path::from_path(&canonical_root).unwrap();
/// let version_path = temp_utf8.join("VERSION");
/// fs::write(&version_path, "v1.0.0").unwrap();
///
/// version_set_at(&temp_utf8, "v1.2.0").unwrap();
/// let new_version = fs::read_to_string(&version_path).unwrap();
/// assert_eq!(new_version, "v1.2.0\n");
/// ```
pub fn version_set_at(root: &Utf8Path, version_str: &str) -> anyhow::Result<()> {
    let (_claim, sync) = claim_version_writer(root)?;
    let version = prepare_version_write(root, version_str, sync)?;
    version_set_at_with_sync(root, &version, sync)
}

/// Claim the project before reading its DESCRIPTION synchronization policy.
/// Standalone setters and initialization keep this claim through both writes.
pub(crate) fn claim_version_writer(
    root: &Utf8Path,
) -> anyhow::Result<(crate::attempt::Attempt, bool)> {
    let claim = crate::attempt::Attempt::acquire(root)?;
    let combined = crate::yml::merged_configuration_from(root, None, false)?;
    let settings: crate::yml::SettingsConfig = combined
        .get("settings")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    Ok((claim, settings.sync_description_version.unwrap_or(true)))
}

/// Check the requested version and any synchronized metadata under the caller's
/// writer claim so restore can reject invalid inputs before installing files.
pub(crate) fn prepare_version_write(
    root: &Utf8Path,
    version_str: &str,
    sync: bool,
) -> anyhow::Result<ProjVersion> {
    let version = ProjVersion::parse(version_str)
        .with_context(|| format!("Could not parse version: {version_str}"))?;
    diagnose_description(root, sync)?;
    Ok(version)
}

/// Only a missing entry permits seeding or skipping version metadata.
pub(crate) fn read_version_metadata(path: &Utf8Path) -> anyhow::Result<Option<String>> {
    if !crate::yml::configuration_entry_exists(path)? {
        return Ok(None);
    }
    crate::fs_utils::read_managed_text(path).map(Some)
}

/// Validate the existing DESCRIPTION and prepare only its Version field.
/// Other bytes (including line endings, field order and continuation text) survive.
pub(crate) fn description_bytes(
    root: &Utf8Path,
    version: &ProjVersion,
) -> anyhow::Result<Option<Vec<u8>>> {
    let Some(text) = read_version_metadata(&root.join("DESCRIPTION"))? else {
        return Ok(None);
    };
    let mut output = String::new();
    let mut found = false;
    let mut previous_version = false;
    let mut has_field = false;
    let mut separator = None;
    let literal = Regex::new(r"(?i)^v?\d+\.\d+\.\d+(?:[.-]\d+)?$").expect("Static version grammar");
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        if body.starts_with([' ', '\t']) {
            anyhow::ensure!(
                has_field && separator.is_none(),
                "DESCRIPTION has an orphan continuation line"
            );
            anyhow::ensure!(
                !previous_version,
                "DESCRIPTION Version must be a single-line field"
            );
        } else if !body.is_empty() {
            anyhow::ensure!(
                separator.is_none(),
                "DESCRIPTION must contain one DCF record"
            );
            has_field = true;
            let (key, value) = body
                .split_once(':')
                .context("Invalid DESCRIPTION field: expected name: value")?;
            anyhow::ensure!(
                !key.is_empty() && key.chars().all(|c| !c.is_whitespace() && !c.is_control()),
                "Invalid DESCRIPTION field name"
            );
            previous_version = key == "Version";
            if previous_version {
                anyhow::ensure!(!found, "DESCRIPTION has duplicate Version fields");
                found = true;
                if literal.is_match(value.trim())
                    && ProjVersion::parse(value.trim()).as_ref() == Some(version)
                {
                    output.push_str(line);
                    continue;
                }
                output.push_str("Version: ");
                output.push_str(&version.to_string(false));
                output.push_str(if line.ends_with("\r\n") {
                    "\r\n"
                } else if line.ends_with('\n') {
                    "\n"
                } else {
                    ""
                });
                continue;
            }
        } else {
            if has_field && separator.is_none() {
                separator = Some(output.len());
            }
            previous_version = false;
        }
        output.push_str(line);
    }
    anyhow::ensure!(has_field, "DESCRIPTION contains no fields");
    if !found {
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let at = separator.unwrap_or(output.len());
        let prefix = if at > 0 && !output[..at].ends_with('\n') {
            newline
        } else {
            ""
        };
        output.insert_str(
            at,
            &format!("{prefix}Version: {}{newline}", version.to_string(false)),
        );
    }
    Ok(Some(output.into_bytes()))
}

/// Check description structure before hooks; VERSION wins when two valid versions differ.
pub(crate) fn diagnose_description(root: &Utf8Path, sync: bool) -> anyhow::Result<()> {
    if !sync {
        return Ok(());
    }
    let authority = read_version_metadata(&root.join("VERSION"))?
        .as_deref()
        .and_then(ProjVersion::parse);
    let expected = authority.as_ref().unwrap_or(&ProjVersion {
        major: 0,
        minor: 0,
        patch: 1,
        dev: 0,
    });
    if description_bytes(root, expected)?.is_some() {
        let text = crate::fs_utils::read_managed_text(root.join("DESCRIPTION"))?;
        if let Some(current) = text.lines().find_map(|line| line.strip_prefix("Version:"))
            && let Some(authority) = authority
            && ProjVersion::parse(current) != Some(authority)
        {
            eprintln!(
                "DESCRIPTION Version differs from VERSION; VERSION is authoritative and production writes will synchronize it (settings.sync-description-version=false disables this)."
            );
        }
    }
    Ok(())
}

/// Write VERSION and optionally an existing DESCRIPTION using the caller's
/// writer claim and frozen synchronization policy.
/// Two guarded replacements have exact local failure recovery, not crash atomicity.
pub(crate) fn version_set_at_with_sync(
    root: &Utf8Path,
    version: &ProjVersion,
    sync: bool,
) -> anyhow::Result<()> {
    let description = if sync {
        description_bytes(root, version)?
    } else {
        None
    };
    let path = root.join("VERSION");
    let mut targets = vec![path.clone().into_std_path_buf()];
    if description.is_some() {
        targets.push(root.join("DESCRIPTION").into_std_path_buf());
    }
    let backup = crate::build_state::BuildState::capture(&[], &targets)?;
    let result = (|| {
        if let Some(bytes) = description
            && fs::read(root.join("DESCRIPTION"))? != bytes
        {
            crate::fs_utils::replace_managed_file(&root.join("DESCRIPTION"), bytes)?;
        }
        if path.exists() {
            crate::fs_utils::replace_managed_file(&path, version_file_content(version))?;
        } else {
            use std::io::Write;
            crate::path_safety::resolve_path(path.as_std_path(), true)?;
            let mut staged = tempfile::NamedTempFile::new_in(root)?;
            staged.write_all(version_file_content(version).as_bytes())?;
            staged
                .persist_noclobber(&path)
                .map_err(|error| error.error)?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => Ok(()),
        Err(error) => Err(backup.restore_changed(error, &[])),
    }
}

/// Resolve the project root and set its version through [`version_set_at`].
///
/// # Errors
///
/// Fails if the root cannot be resolved, another writer owns the project,
/// or version validation or writing fails.
///
/// ```rust,ignore
/// use proj::version::version_set;
/// version_set("1.0.0").unwrap();
/// ```
pub fn version_set(version_str: &str) -> anyhow::Result<()> {
    let root = root().context("Could not find project root containing VERSION file")?;
    version_set_at(&root, version_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_projversion_parse() {
        let v1 = ProjVersion::parse("Version: v1.2.3.4").unwrap();
        assert_eq!(v1.major, 1);
        assert_eq!(v1.minor, 2);
        assert_eq!(v1.patch, 3);
        assert_eq!(v1.dev, 4);

        let v2 = ProjVersion::parse("v1.2.3-4").unwrap();
        assert_eq!(v2.major, 1);
        assert_eq!(v2.minor, 2);
        assert_eq!(v2.patch, 3);
        assert_eq!(v2.dev, 4);

        let v3 = ProjVersion::parse("1.2.3").unwrap();
        assert_eq!(v3.major, 1);
        assert_eq!(v3.minor, 2);
        assert_eq!(v3.patch, 3);
        assert_eq!(v3.dev, 0);

        let v4 = ProjVersion::parse(r#"{"major":1,"minor":2,"patch":3,"dev":5}"#).unwrap();
        assert_eq!(v4.major, 1);
        assert_eq!(v4.minor, 2);
        assert_eq!(v4.patch, 3);
        assert_eq!(v4.dev, 5);
    }

    #[test]
    fn complete_versions_only() {
        for value in [
            "1.2.3-rc.2",
            "1.2.3.4.5",
            "version 1.2.3",
            "1.2.3-",
            "1.2.3\n4.5.6",
            "1.2.3.4294967296",
            r#"{"version":"1.2.3"}"#,
            r#"{"major":1,"minor":2,"patch":3,"dev":"1.2.3"}"#,
        ] {
            assert_eq!(ProjVersion::parse(value), None, "{value}");
        }
        let expected = ProjVersion::parse("v1.2.3-4").unwrap();
        for value in [" Version: V1.2.3.4\r\n", "1.2.3-4", "v1.2.3.4"] {
            assert_eq!(ProjVersion::parse(value).as_ref(), Some(&expected));
        }
    }

    #[test]
    fn test_projversion_to_string() {
        let v = ProjVersion {
            major: 1,
            minor: 2,
            patch: 3,
            dev: 4,
        };
        assert_eq!(v.to_string(true), "v1.2.3.4");
        assert_eq!(v.to_string(false), "1.2.3.4");

        let v2 = ProjVersion {
            major: 1,
            minor: 2,
            patch: 3,
            dev: 0,
        };
        assert_eq!(v2.to_string(true), "v1.2.3");
        assert_eq!(v2.to_string(false), "1.2.3");
    }
}

pub(crate) fn version_file_content(version: &ProjVersion) -> String {
    format!("{}\n", version.cache_key())
}
