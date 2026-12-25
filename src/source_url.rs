//! Read-only `url` remotes for `build.source` (projr 0.15/0.16
//! `R/remote-download.R`, SATVILab/projr@e619101f): one HTTPS file, optionally
//! pinned by SHA-256 and optionally a ZIP to extract, supplies every selected
//! raw label. There is no remote manifest; the downloaded tree is inventoried
//! like a producer's dev output and staged with the shared verified copy.
//!
//! No credential is ever sent, redirects are followed manually and may not leave
//! HTTPS, and errors name the remote, never its URL (which may carry a signed
//! query). There is no projcli size limit on the download (user decision of
//! 28 November 2026 for restored and fetched data).
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use serde_json::Value;
use std::{fs, io::Read, io::Write, time::Duration};
use ureq::http::Uri;

/// A validated `remotes.url.<title>` definition. The saved file name defaults to
/// the URL's last path segment, without its query or fragment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Definition {
    url: String,
    path: Utf8PathBuf,
    sha256: Option<String>,
    extract: bool,
}

const FIELDS: [&str; 5] = ["url", "path", "sha256", "extract", "get"];

pub(crate) fn https_or_loopback(uri: &Uri) -> bool {
    let loopback = uri
        .host()
        .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
        .and_then(|host| host.parse::<std::net::IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback());
    uri.scheme_str() == Some("https") || (uri.scheme_str() == Some("http") && loopback)
}

pub(crate) fn portable(path: &str) -> Result<Utf8PathBuf> {
    let candidate = Utf8Path::new(path);
    anyhow::ensure!(
        !path.is_empty()
            && !path.contains(['\\', ':'])
            && !path.chars().any(char::is_control)
            && candidate.is_relative() && candidate.components().all(|component| {
            matches!(component, camino::Utf8Component::Normal(name) if name != "." && name != "..")
        }),
        "must be a relative file path without '..', ':' or backslashes"
    );
    anyhow::ensure!(!path.ends_with('/'), "must name a file, not a directory");
    crate::path_safety::portable_relative(path)
}

impl Definition {
    /// Validates a definition: `url` (HTTPS; literal loopback HTTP is reserved
    /// for fixtures; no user information), optional `path` (a safe relative file
    /// name; defaults to the URL's last path segment), optional `sha256` (64 hex
    /// digits), optional `extract` (boolean) and the shared `get` settings.
    ///
    /// # Errors
    ///
    /// Unknown fields, a non-HTTPS URL, credentials in the URL, an unsafe or
    /// underivable `path`, a malformed `sha256` or a non-boolean `extract`.
    pub(crate) fn parse(value: &Value) -> Result<Self> {
        let map = value
            .as_object()
            .context("a url remote must be a mapping")?;
        if let Some(field) = map.keys().find(|key| !FIELDS.contains(&key.as_str())) {
            anyhow::bail!(
                "unknown field {field}; url remotes accept url, path, sha256, extract and get"
            );
        }
        let url = map
            .get("url")
            .and_then(Value::as_str)
            .context("url must be an https:// address")?
            .to_owned();
        let uri: Uri = url
            .parse()
            .ok()
            .context("url must be an https:// address")?;
        anyhow::ensure!(
            https_or_loopback(&uri) && uri.host().is_some_and(|host| !host.is_empty()),
            "url must be an https:// address"
        );
        anyhow::ensure!(
            uri.authority()
                .is_none_or(|authority| !authority.as_str().contains('@')),
            "url must not contain credentials"
        );
        let path = match map.get("path") {
            None | Some(Value::Null) => {
                let segment = uri.path().rsplit('/').next().unwrap_or_default();
                portable(segment).context("set path: the url does not end in a file name")?
            }
            Some(Value::String(path)) => portable(path).context("path")?,
            Some(_) => anyhow::bail!("path must be a string"),
        };
        let sha256 = match map.get("sha256") {
            None | Some(Value::Null) => None,
            Some(Value::String(hash))
                if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                Some(hash.to_ascii_lowercase())
            }
            Some(_) => anyhow::bail!("sha256 must be 64 hexadecimal digits"),
        };
        let extract = match map.get("extract") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(extract)) => *extract,
            Some(_) => anyhow::bail!("extract must be true or false"),
        };
        if let Some(get) = map.get("get").filter(|get| !get.is_null()) {
            let get = get.as_object().context("get must be a mapping")?;
            crate::source::check_fetch(get, "get")?;
        }
        let definition = Self {
            url,
            path,
            sha256,
            extract,
        };
        anyhow::ensure!(
            !definition.extracts()
                || definition
                    .path
                    .parent()
                    .is_none_or(|p| p.as_str().is_empty()),
            "extract needs path to be a file name without directories"
        );
        Ok(definition)
    }

    /// The fetch record's version: the SHA-256 pin, else `latest` (projr's
    /// `target$id %||% "latest"`).
    pub(crate) fn version(&self) -> String {
        self.sha256.clone().unwrap_or_else(|| "latest".into())
    }

    /// Stable address for matching a checksum pin, excluding signed queries and fragments.
    pub(crate) fn location(&self) -> &str {
        self.url.split(['?', '#']).next().unwrap_or_default()
    }

    /// The relative file name the download is saved as.
    pub(crate) fn path(&self) -> &Utf8Path {
        &self.path
    }

    /// Whether a SHA-256 pin identifies the content.
    pub(crate) fn pinned(&self) -> bool {
        self.sha256.is_some()
    }

    pub(crate) fn extracts(&self) -> bool {
        self.extract
            && self
                .path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
    }
}

/// A downloaded (and possibly extracted) private tree.
pub(crate) struct Download {
    directory: Utf8PathBuf,
}

impl Download {
    /// The tree that supplies every selected label.
    pub(crate) fn directory(&self) -> &Utf8Path {
        &self.directory
    }
}

const REDIRECTS: usize = 10;

/// Agent shared by source downloads and metadata reads: no automatic redirects,
/// bounded connection and response-header waits, no whole-body cap.
pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(120)))
        .user_agent(concat!("projcli/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// GET `url`, following redirects manually. `bearer` goes only to the first
/// request and is never forwarded to a redirect target.
fn get(id: &str, url: &str, bearer: Option<&str>) -> Result<ureq::http::Response<ureq::Body>> {
    let agent = agent();
    let mut current: Uri = url.parse().context("Invalid url")?;
    let mut bearer = bearer;
    for _ in 0..=REDIRECTS {
        let mut request = agent.get(current.to_string());
        if let Some(token) = bearer.take() {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let response = request
            .call()
            .map_err(|_| anyhow::anyhow!("{id}: the download request failed"))?;
        let status = response.status().as_u16();
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            anyhow::ensure!(status == 200, "{id}: the download failed (HTTP {status})");
            return Ok(response);
        }
        let location = response
            .headers()
            .get("Location")
            .and_then(|value| value.to_str().ok())
            .with_context(|| format!("{id}: a redirect has no valid location"))?;
        let next = redirect_target(&current, location)
            .with_context(|| format!("{id}: a redirect has no valid location"))?;
        anyhow::ensure!(
            https_or_loopback(&next)
                && (next.scheme_str() == Some("https") || current.scheme_str() == Some("http")),
            "{id}: a redirect cannot leave HTTPS"
        );
        current = next;
    }
    anyhow::bail!("{id}: too many redirects")
}

/// Resolves a `Location` value against the current request URI (RFC 3986
/// section 5.2): absolute, protocol-relative, absolute-path and relative forms.
pub(crate) fn redirect_target(current: &Uri, location: &str) -> Option<Uri> {
    if location.contains("://") {
        return location
            .parse()
            .ok()
            .filter(|uri: &Uri| uri.scheme().is_some() && uri.host().is_some());
    }
    let scheme = current.scheme_str()?;
    if let Some(rest) = location.strip_prefix("//") {
        return format!("{scheme}://{rest}")
            .parse()
            .ok()
            .filter(|uri: &Uri| uri.host().is_some());
    }
    let authority = current.authority()?.as_str();
    let path = if location.starts_with('/') {
        location.to_owned()
    } else {
        let base = current.path();
        let mut segments: Vec<&str> = base[..base.rfind('/').unwrap_or(0)].split('/').collect();
        let split = location.find(['?', '#']).unwrap_or(location.len());
        let (relative, query) = location.split_at(split);
        for segment in relative.split('/') {
            match segment {
                "." => {}
                ".." => {
                    if segments.len() > 1 {
                        segments.pop();
                    }
                }
                other => segments.push(other),
            }
        }
        if segments.len() == 1 {
            segments.push("");
        }
        format!("{}{query}", segments.join("/"))
    };
    format!("{scheme}://{authority}{path}").parse().ok()
}

/// A published checksum for one downloaded file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Checksum {
    /// Lowercase hexadecimal SHA-256.
    Sha256(String),
    /// Lowercase hexadecimal MD5.
    Md5(String),
}

/// One file to download into the private tree.
pub(crate) struct RemoteFile {
    pub(crate) url: String,
    pub(crate) path: Utf8PathBuf,
    pub(crate) checksum: Option<Checksum>,
    /// Bearer token for this file's first request only.
    pub(crate) bearer: Option<String>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Downloads `files` into a new directory under `workspace`, verifies each
/// published checksum (warning when there is none) and, with `extract`, unzips
/// each `.zip` into its own directory in place of the archive (projr
/// `.download_fetch`). The `hint` names how to add a checksum in the warning.
///
/// # Errors
///
/// Network or HTTP failures, a checksum mismatch, an unsafe ZIP, or extracted
/// entries that collide with other downloaded files.
pub(crate) fn fetch_files(
    id: &str,
    files: &[RemoteFile],
    extract: bool,
    workspace: &Utf8Path,
    hint: &str,
) -> Result<Download> {
    let directory = tempfile::Builder::new()
        .prefix("download-")
        .tempdir_in(workspace)?
        .keep();
    let directory = Utf8PathBuf::try_from(directory).context("Workspace must be UTF-8")?;
    for file in files {
        let destination = directory.join(&file.path);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        let response = get(id, &file.url, file.bearer.as_deref())?;
        let mut reader = response.into_body().into_reader();
        let mut output = fs::File::create_new(&destination)
            .with_context(|| format!("{id}: {} is listed twice", file.path))?;
        let mut sha256 = ring::digest::Context::new(&ring::digest::SHA256);
        let mut md5 = md5::Context::new();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let read = reader
                .read(&mut buffer)
                .map_err(|_| anyhow::anyhow!("{id}: the download was interrupted"))?;
            if read == 0 {
                break;
            }
            match &file.checksum {
                Some(Checksum::Md5(_)) => md5.consume(&buffer[..read]),
                _ => sha256.update(&buffer[..read]),
            }
            output.write_all(&buffer[..read])?;
        }
        output.sync_all()?;
        drop(output);
        let matches = match &file.checksum {
            Some(Checksum::Sha256(expected)) => *expected == hex(sha256.finish().as_ref()),
            Some(Checksum::Md5(expected)) => *expected == hex(&md5.finalize().0),
            None => {
                eprintln!(
                    "Downloaded {} from {id} without a checksum. {hint}",
                    file.path
                );
                true
            }
        };
        anyhow::ensure!(matches, "{id}: checksum mismatch for {}", file.path);
        if extract
            && file
                .path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
        {
            let extracted = crate::github_zip::extract_zip(&destination, u64::MAX)
                .with_context(|| format!("{id}: cannot extract {}", file.path))?;
            fs::remove_file(&destination)?;
            let parent = destination.parent().context("Download has no directory")?;
            // Moving a directory needs write access to it, and the private tree
            // must stay removable: restore owner access before placing entries.
            crate::github_zip::writable_owned_directories(extracted.path())?;
            for entry in fs::read_dir(extracted.path())? {
                let entry = entry?;
                let target = parent.as_std_path().join(entry.file_name());
                anyhow::ensure!(
                    fs::symlink_metadata(&target).is_err(),
                    "{id}: {} extracts over another downloaded file",
                    file.path
                );
                fs::rename(entry.path(), &target).with_context(|| {
                    format!("{id}: cannot place the extracted contents of {}", file.path)
                })?;
            }
            extracted.close()?;
        }
    }
    Ok(Download { directory })
}

/// Downloads a url `definition` (see [`fetch_files`]).
pub(crate) fn fetch(id: &str, definition: &Definition, workspace: &Utf8Path) -> Result<Download> {
    fetch_files(
        id,
        &[RemoteFile {
            url: definition.url.clone(),
            path: definition.path.clone(),
            checksum: definition.sha256.clone().map(Checksum::Sha256),
            bearer: None,
        }],
        definition.extracts(),
        workspace,
        "Set sha256 on the remote to verify it.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_require_https_and_derive_safe_paths() {
        let parse = |value: Value| Definition::parse(&value);
        let ok = parse(serde_json::json!({"url": "https://example.org/a/data.csv?x=1#f"})).unwrap();
        assert_eq!(ok.path, "data.csv");
        assert_eq!(ok.version(), "latest");
        let pinned = parse(serde_json::json!({
            "url": "https://example.org/z", "path": "z.zip", "sha256": "AB".repeat(32), "extract": true
        }))
        .unwrap();
        assert_eq!(pinned.version(), "ab".repeat(32));
        assert!(pinned.pinned() && pinned.extracts());
        assert!(parse(serde_json::json!({"url": "http://127.0.0.1:9/f.csv"})).is_ok());
        for bad in [
            serde_json::json!({"url": "http://example.org/f.csv"}),
            serde_json::json!({"url": "ftp://example.org/f.csv"}),
            serde_json::json!({"url": "https://user:pw@example.org/f.csv"}),
            serde_json::json!({"url": "https://example.org/"}),
            serde_json::json!({"url": "https://example.org/f", "path": "../f"}),
            serde_json::json!({"url": "https://example.org/f", "path": "/f"}),
            serde_json::json!({"url": "https://example.org/f", "path": "a\\f"}),
            serde_json::json!({"url": "https://example.org/f", "sha256": "abc"}),
            serde_json::json!({"url": "https://example.org/f", "extract": "yes"}),
            serde_json::json!({"url": "https://example.org/f", "token": "x"}),
            serde_json::json!({"url": "https://example.org/aux.csv"}),
            serde_json::json!({"url": "https://example.org/f", "path": "sub/x.zip", "extract": true}),
            serde_json::json!({"url": "https://example.org/f", "get": {"cue": "bogus"}}),
            serde_json::json!({"path": "f"}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn redirects_resolve_like_a_browser() {
        let base: Uri = "https://host.example/a/b/file.csv?x=1".parse().unwrap();
        let resolve = |location: &str| redirect_target(&base, location).unwrap().to_string();
        assert_eq!(resolve("data.csv"), "https://host.example/a/b/data.csv");
        assert_eq!(
            resolve("../v2/d.csv?s=1"),
            "https://host.example/a/v2/d.csv?s=1"
        );
        assert_eq!(resolve("/root.csv"), "https://host.example/root.csv");
        assert_eq!(resolve("//cdn.example/x"), "https://cdn.example/x");
        assert_eq!(resolve("http://other.example/y"), "http://other.example/y");
        assert_eq!(resolve("../../../../z"), "https://host.example/z");
    }
}
