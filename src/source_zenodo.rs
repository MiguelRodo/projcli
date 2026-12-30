//! Read-only `zenodo` remotes for `build.source` (projr 0.15/0.16
//! `R/remote-download.R`, SATVILab/projr@e619101f): a published record, the
//! latest version of a concept, or an unpublished draft deposition supplies
//! every selected raw label. Metadata names each file and its checksum; files
//! are downloaded and verified with the shared url fetcher.
//!
//! The API base comes from `PROJR_ZENODO_API` in the process environment only,
//! never from a project's `_environment` files, so a checkout cannot redirect
//! credentials (projr 0.16.0 `R/env.R`). A token is sent only to the API's own
//! origin and never forwarded to a redirect. Errors name the remote, not URLs.
use crate::get::ReadCredentials;
use crate::source_url::{Checksum, RemoteFile, https_or_loopback, portable};
use anyhow::{Context, Result};
use camino::Utf8PathBuf;
use serde_json::Value;
use std::io::Read;
use ureq::http::Uri;

const FIELDS: [&str; 7] = [
    "record", "concept", "draft", "files", "token", "extract", "get",
];
const DEFAULT_API: &str = "https://zenodo.org/api";
/// Bound on the metadata response held in memory.
const METADATA_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Selector {
    Record(String),
    Concept(String),
    Draft(String),
}

/// A validated `remotes.zenodo.<title>` definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Definition {
    selector: Selector,
    files: Option<Vec<String>>,
    token: Option<String>,
    extract: bool,
}

fn identifier(value: &Value, field: &str) -> Result<String> {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) if number.is_u64() => number.to_string(),
        _ => String::new(),
    };
    anyhow::ensure!(
        !text.is_empty() && text.len() <= 20 && text.bytes().all(|b| b.is_ascii_digit()),
        "{field} must be a Zenodo identifier consisting of digits"
    );
    Ok(text)
}

impl Definition {
    /// Validates a definition: exactly one of `record`, `concept` or `draft`
    /// (digits), optional `files` (a name or list of names), optional `token`
    /// (a credential name, read from `ZENODO_TOKEN_<NAME>`), optional
    /// `extract` (boolean) and the shared `get` settings.
    ///
    /// # Errors
    ///
    /// Unknown fields, zero or several selectors, non-digit identifiers,
    /// unsafe or repeated file names, an invalid token name or invalid `get` settings.
    pub(crate) fn parse(value: &Value) -> Result<Self> {
        let map = value
            .as_object()
            .context("a zenodo remote must be a mapping")?;
        if let Some(field) = map.keys().find(|key| !FIELDS.contains(&key.as_str())) {
            anyhow::bail!(
                "unknown field {field}; zenodo remotes accept record, concept, draft, files, token, extract and get"
            );
        }
        let present: Vec<&str> = ["record", "concept", "draft"]
            .into_iter()
            .filter(|field| map.get(*field).is_some_and(|value| !value.is_null()))
            .collect();
        anyhow::ensure!(
            present.len() == 1,
            "needs exactly one of record, concept or draft"
        );
        let id = identifier(&map[present[0]], present[0])?;
        let selector = match present[0] {
            "record" => Selector::Record(id),
            "concept" => Selector::Concept(id),
            _ => Selector::Draft(id),
        };
        let files = match map.get("files") {
            None | Some(Value::Null) => None,
            Some(Value::String(name)) => Some(vec![name.clone()]),
            Some(Value::Array(names)) if names.is_empty() => None,
            Some(Value::Array(names)) => Some(
                names
                    .iter()
                    .map(|name| name.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                    .context("files must be file names")?,
            ),
            Some(_) => anyhow::bail!("files must be a file name or a list of them"),
        };
        let mut seen = std::collections::HashSet::new();
        for name in files.iter().flatten() {
            portable(name).with_context(|| format!("files: {name}"))?;
            anyhow::ensure!(seen.insert(name), "Duplicate Zenodo file in files: {name}");
        }
        let token = crate::git::configured_token_name(value)
            .map_err(|_| {
                anyhow::anyhow!("token must be a credential name, never the token itself")
            })?
            .map(str::to_owned);
        let extract = match map.get("extract") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(extract)) => *extract,
            Some(_) => anyhow::bail!("extract must be true or false"),
        };
        if let Some(get) = map.get("get").filter(|get| !get.is_null()) {
            let get = get.as_object().context("get must be a mapping")?;
            crate::source::check_fetch(get, "get")?;
        }
        Ok(Self {
            selector,
            files,
            token,
            extract,
        })
    }

    /// Whether downloaded ZIP files are unzipped in place.
    pub(crate) fn extract(&self) -> bool {
        self.extract
    }

    /// The definition that fetches exactly the `version` a build recorded:
    /// a record ID (from a record or a concept), or `draft:<id>` only for this
    /// same draft (projr 0.16.0 `.restore_zenodo_sources`). `None` when the
    /// version is malformed or names another draft.
    pub(crate) fn recorded(&self, version: &str) -> Option<Self> {
        let (draft, id) = match version.strip_prefix("draft:") {
            Some(id) => (true, id),
            None => (false, version),
        };
        if id.is_empty() || id.len() > 20 || !id.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let selector = match (&self.selector, draft) {
            (Selector::Draft(own), true) if own == id => Selector::Draft(id.to_owned()),
            (_, true) => return None,
            (_, false) => Selector::Record(id.to_owned()),
        };
        Some(Self {
            selector,
            ..self.clone()
        })
    }
}

/// Metadata resolved before any file download.
pub(crate) struct Resolved {
    /// The API base that supplied this record, independent of file download links.
    pub(crate) api: String,
    /// The record ID, or `draft:<id>` for a draft (projr's fetch-record version).
    pub(crate) version: String,
    /// A draft can change, so it is never reused without downloading.
    pub(crate) mutable: bool,
    pub(crate) files: Vec<RemoteFile>,
}

fn origin(uri: &Uri) -> Option<String> {
    Some(format!(
        "{}://{}",
        uri.scheme_str()?.to_ascii_lowercase(),
        uri.authority()?.as_str().to_ascii_lowercase()
    ))
}

fn api_base() -> Result<(String, Uri)> {
    let base = std::env::var("PROJR_ZENODO_API")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_API.into());
    let base = base.trim_end_matches('/').to_owned();
    anyhow::ensure!(
        !base.contains(['?', '#']),
        "The Zenodo API URL must omit queries and fragments"
    );
    let uri: Uri = base
        .parse()
        .ok()
        .filter(https_or_loopback)
        .context("The Zenodo API URL must use HTTPS")?;
    Ok((base, uri))
}

fn token(definition: &Definition, credentials: ReadCredentials<'_>) -> Result<Option<String>> {
    let environment = credentials.environment();
    // An automatic fetch from a fresh clone uses only the default credential.
    let name = match credentials {
        ReadCredentials::Registered(_) => definition.token.as_deref(),
        ReadCredentials::Default(_) => None,
    };
    let variable = match name {
        Some(name) => format!(
            "ZENODO_TOKEN_{}",
            name.chars()
                .map(|c| if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                })
                .collect::<String>()
        ),
        None => "ZENODO_TOKEN".into(),
    };
    let value = environment
        .text(&variable)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    anyhow::ensure!(
        value
            .as_deref()
            .is_none_or(|value| !value.chars().any(char::is_control)),
        "Invalid Zenodo token format"
    );
    if let (None, Some(name)) = (&value, name) {
        anyhow::bail!("Set {variable} for the Zenodo token named {name}");
    }
    Ok(value)
}

/// Reads JSON metadata, following up to five redirects within the API origin
/// (Zenodo answers a concept's `versions/latest` with a redirect to the record).
fn metadata(id: &str, url: &str, token: Option<&str>) -> Result<Value> {
    let agent = crate::source_url::agent();
    let mut current: Uri = url.parse().context("Invalid Zenodo URL")?;
    let api_origin = origin(&current);
    let mut response = None;
    for _ in 0..=5 {
        let mut request = agent
            .get(current.to_string())
            .header("Accept", "application/json");
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let answer = request
            .call()
            .map_err(|_| anyhow::anyhow!("{id}: the Zenodo request failed"))?;
        let status = answer.status().as_u16();
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            anyhow::ensure!(status == 200, "{id}: Zenodo returned HTTP {status}");
            response = Some(answer);
            break;
        }
        let next = answer
            .headers()
            .get("Location")
            .and_then(|value| value.to_str().ok())
            .and_then(|location| crate::source_url::redirect_target(&current, location))
            .with_context(|| format!("{id}: Zenodo redirected without a valid location"))?;
        anyhow::ensure!(
            origin(&next) == api_origin,
            "{id}: Zenodo redirected metadata outside its API"
        );
        current = next;
    }
    let response = response.with_context(|| format!("{id}: too many Zenodo redirects"))?;
    let mut body = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(METADATA_LIMIT + 1)
        .read_to_end(&mut body)
        .map_err(|_| anyhow::anyhow!("{id}: the Zenodo response was interrupted"))?;
    anyhow::ensure!(
        body.len() as u64 <= METADATA_LIMIT,
        "{id}: the Zenodo metadata is too large"
    );
    serde_json::from_slice(&body).map_err(|_| anyhow::anyhow!("{id}: Zenodo returned invalid JSON"))
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
            output.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).ok()
}

fn checksum(text: &str, id: &str, name: &str) -> Result<Option<Checksum>> {
    if text.is_empty() {
        return Ok(None);
    }
    let (algorithm, hash) = text
        .split_once(':')
        .with_context(|| format!("{id}: invalid checksum for {name}"))?;
    let hash = hash.to_ascii_lowercase();
    let hex = |length: usize| hash.len() == length && hash.bytes().all(|b| b.is_ascii_hexdigit());
    match algorithm {
        "md5" if hex(32) => Ok(Some(Checksum::Md5(hash))),
        "sha256" if hex(64) => Ok(Some(Checksum::Sha256(hash))),
        _ => anyhow::bail!("{id}: unsupported or invalid checksum for {name}"),
    }
}

/// Reads the selected record, concept or draft metadata and lists the files to
/// download (projr `.download_target`).
///
/// # Errors
///
/// A missing required token, HTTP or JSON failures, a draft that is not the
/// requested unsubmitted deposition, requested files that are absent, unsafe
/// names, invalid checksums or draft download URLs outside the API.
pub(crate) fn resolve(
    id: &str,
    definition: &Definition,
    credentials: ReadCredentials<'_>,
) -> Result<Resolved> {
    let (base, api) = api_base()?;
    let token = token(definition, credentials)?;
    let (path, draft) = match &definition.selector {
        Selector::Draft(draft) => {
            anyhow::ensure!(
                token.is_some(),
                "Set ZENODO_TOKEN to download Zenodo draft {draft}"
            );
            (format!("deposit/depositions/{draft}"), Some(draft))
        }
        Selector::Record(record) => (format!("records/{record}"), None),
        Selector::Concept(concept) => (format!("records/{concept}/versions/latest"), None),
    };
    let record = metadata(id, &format!("{base}/{path}"), token.as_deref())?;
    let record_id = match record.get("id") {
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    };
    anyhow::ensure!(
        !record_id.is_empty() && record_id.bytes().all(|b| b.is_ascii_digit()),
        "{id}: Zenodo returned no record identifier"
    );
    if let Some(draft) = draft {
        anyhow::ensure!(
            record_id == *draft && record.get("submitted") == Some(&Value::Bool(false)),
            "{id}: Zenodo deposition {draft} is not the requested unpublished draft"
        );
    }
    let kind = if draft.is_some() { "draft" } else { "record" };
    let listed = record
        .get("files")
        .and_then(Value::as_array)
        .filter(|files| !files.is_empty())
        .with_context(|| format!("{id}: Zenodo {kind} {record_id} lists no files"))?;
    let (name_field, link_field) = if draft.is_some() {
        ("filename", "download")
    } else {
        ("key", "self")
    };
    let mut available = Vec::new();
    for file in listed {
        let name = file
            .get(name_field)
            .and_then(Value::as_str)
            .with_context(|| format!("{id}: Zenodo listed a file without a name"))?;
        anyhow::ensure!(
            !available.iter().any(|(known, _)| known == name),
            "{id}: Zenodo lists {name} twice"
        );
        available.push((name.to_owned(), file));
    }
    let wanted: Vec<String> = match &definition.files {
        Some(files) => files.clone(),
        None => available.iter().map(|(name, _)| name.clone()).collect(),
    };
    let missing: Vec<&str> = wanted
        .iter()
        .filter(|name| !available.iter().any(|(known, _)| known == *name))
        .map(String::as_str)
        .collect();
    anyhow::ensure!(
        missing.is_empty(),
        "{id}: Zenodo {kind} {record_id} has no {}",
        missing.join(", ")
    );
    let api_origin = origin(&api);
    let api_prefix = format!("{}/", api.path().trim_end_matches('/'));
    let mut files = Vec::new();
    for name in &wanted {
        let file = available
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, file)| *file)
            .context("Missing listed file")?;
        let path: Utf8PathBuf =
            portable(name).with_context(|| format!("{id}: unsafe Zenodo file name {name}"))?;
        let url = file
            .pointer(&format!("/links/{link_field}"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let uri: Uri = url
            .parse()
            .ok()
            .filter(https_or_loopback)
            .filter(|uri: &Uri| uri.host().is_some())
            .with_context(|| format!("{id}: invalid download URL for {name}"))?;
        let same_origin = origin(&uri) == api_origin;
        let mut text = file
            .get("checksum")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if draft.is_some() {
            // Depositions return MD5 with or without the algorithm prefix.
            if text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
                text = format!("md5:{text}");
            }
            anyhow::ensure!(
                text.starts_with("md5:"),
                "{id}: missing or invalid file checksum for Zenodo draft {record_id}"
            );
            let relative = uri
                .path()
                .strip_prefix(&api_prefix)
                .and_then(percent_decode)
                .filter(|relative| {
                    !relative.is_empty()
                        && relative
                            .split('/')
                            .all(|part| !part.is_empty() && part != "." && part != "..")
                });
            anyhow::ensure!(
                same_origin && relative.is_some(),
                "{id}: invalid file download URL for Zenodo draft {record_id}"
            );
        }
        files.push(RemoteFile {
            url: url.to_owned(),
            path,
            checksum: checksum(&text, id, name)?,
            bearer: token.clone().filter(|_| same_origin),
        });
    }
    Ok(Resolved {
        api: base,
        version: if draft.is_some() {
            format!("draft:{record_id}")
        } else {
            record_id
        },
        mutable: draft.is_some(),
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_need_one_digit_selector_and_safe_names() {
        let parse = |value: Value| Definition::parse(&value);
        assert!(parse(serde_json::json!({"record": 123})).is_ok());
        assert!(
            parse(serde_json::json!({"concept": "45", "files": "a.csv", "token": "lab"})).is_ok()
        );
        assert!(
            parse(
                serde_json::json!({"draft": "9", "files": ["a.csv", "b/c.zip"], "extract": true})
            )
            .is_ok()
        );
        for bad in [
            serde_json::json!({}),
            serde_json::json!({"record": 1, "concept": 2}),
            serde_json::json!({"record": "1a"}),
            serde_json::json!({"record": -1}),
            serde_json::json!({"record": 1, "files": ["../x"]}),
            serde_json::json!({"record": 1, "files": [1]}),
            serde_json::json!({"record": 1, "token": "ghp_secret"}),
            serde_json::json!({"record": 1, "url": "https://x"}),
            serde_json::json!({"record": 1, "extract": "yes"}),
            serde_json::json!({"record": 1, "get": {"cue": "bogus"}}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn recorded_versions_pin_a_record_or_the_same_draft() {
        let parse = |value: Value| Definition::parse(&value).unwrap();
        let concept = parse(serde_json::json!({"concept": 45, "files": "a.csv"}));
        let pinned = concept.recorded("123").unwrap();
        assert_eq!(pinned.selector, Selector::Record("123".into()));
        assert_eq!(pinned.files, concept.files);
        assert!(concept.recorded("draft:7").is_none());
        assert!(concept.recorded("1.2.3").is_none());
        assert!(concept.recorded("draft:").is_none());
        let draft = parse(serde_json::json!({"draft": 7}));
        assert_eq!(
            draft.recorded("draft:7").unwrap().selector,
            Selector::Draft("7".into())
        );
        assert!(draft.recorded("draft:8").is_none());
        assert_eq!(
            draft.recorded("9").unwrap().selector,
            Selector::Record("9".into())
        );
    }

    #[test]
    fn checksums_and_paths_decode_strictly() {
        assert_eq!(
            checksum(&format!("md5:{}", "A".repeat(32)), "z", "f").unwrap(),
            Some(Checksum::Md5("a".repeat(32)))
        );
        assert!(checksum("", "z", "f").unwrap().is_none());
        assert!(checksum("sha1:abc", "z", "f").is_err());
        assert!(checksum("md5:abc", "z", "f").is_err());
        assert_eq!(percent_decode("a%2Fb").unwrap(), "a/b");
        assert!(percent_decode("a%zz").is_none());
    }
}
