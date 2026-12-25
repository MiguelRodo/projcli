//! Bounded, redacted fingerprints of merged analysis configuration; no retained config copy.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Write};
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_NODES: usize = 100_000;
const MAX_DEPTH: usize = 64;

/// Opaque startup evidence, with explicit omissions and no partial digest on limits.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Fingerprint {
    scope: String,
    status: String,
    blake3: Option<String>,
    redacted_values: usize,
}

/// Stream only bounded typed canonical tokens into BLAKE3, never into a retained config buffer.
struct Canonical {
    hash: blake3::Hasher,
    bytes: usize,
    nodes: usize,
    redactions: usize,
}
fn limit() -> io::Error {
    io::Error::other("Configuration fingerprint limit")
}
impl Write for Canonical {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes = self.bytes.checked_add(bytes.len()).ok_or_else(limit)?;
        if self.bytes > MAX_BYTES {
            return Err(limit());
        }
        self.hash.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn sensitive(key: &str) -> bool {
    let key: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    [
        "token",
        "password",
        "passwd",
        "secret",
        "credential",
        "credentials",
        "signature",
    ]
    .iter()
    .any(|suffix| key.ends_with(suffix))
        || matches!(
            key.as_str(),
            "auth"
                | "pass"
                | "bearer"
                | "pwd"
                | "authorization"
                | "key"
                | "apikey"
                | "privatekey"
                | "accesskey"
                | "accesskeyid"
                | "awsaccesskeyid"
                | "sig"
        )
}
fn query_key(key: &str) -> Option<String> {
    if key.len() > 256 {
        return None;
    }
    let mut decoded = Vec::new();
    let mut bytes = key.bytes();
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            let a = (bytes.next()? as char).to_digit(16)?;
            let b = (bytes.next()? as char).to_digit(16)?;
            (a * 16 + b) as u8
        } else {
            byte
        });
    }
    String::from_utf8(decoded).ok()
}
fn private_url(text: &str) -> bool {
    let rest = if let Some(rest) = text.strip_prefix("//") {
        rest
    } else if let Some((scheme, rest)) = text.split_once("://") {
        if scheme.is_empty()
            || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            || !scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return true;
        }
        rest
    } else {
        if let Some((scheme, tail)) = text.split_once(':') {
            // Native absolute Windows paths are configuration paths, not uncertain URI forms.
            if scheme.len() == 1
                && scheme.as_bytes()[0].is_ascii_alphabetic()
                && tail.starts_with(['/', '\\'])
            {
                return false;
            }
            return !scheme.is_empty()
                && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        }
        return false;
    };
    if text.chars().any(|c| c.is_control() || c.is_whitespace()) || text.contains('\\') {
        return true;
    }
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%'
            && (!bytes.next().is_some_and(|b| b.is_ascii_hexdigit())
                || !bytes.next().is_some_and(|b| b.is_ascii_hexdigit()))
        {
            return true;
        }
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return true;
    }
    if authority.starts_with('[') {
        let Some((_, tail)) = authority.split_once(']') else {
            return true;
        };
        if !tail.is_empty()
            && !tail
                .strip_prefix(':')
                .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
        {
            return true;
        }
    } else if let Some((_, port)) = authority.split_once(':')
        && (port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()))
    {
        return true;
    }
    rest.split(['?', '#']).skip(1).any(|part| {
        part.split('&').any(|pair| {
            if !pair.is_empty() && !pair.contains('=') {
                return true;
            }
            let key = pair.split('=').next().unwrap_or("");
            query_key(key).is_none_or(|key| sensitive(&key))
        })
    })
}
impl Canonical {
    fn string(&mut self, text: &str) -> io::Result<()> {
        if text.len() > MAX_BYTES {
            return Err(limit());
        }
        serde_json::to_writer(self, text).map_err(|_| limit())
    }
    fn node(&mut self, depth: usize) -> io::Result<()> {
        self.nodes = self.nodes.checked_add(1).ok_or_else(limit)?;
        if depth > MAX_DEPTH || self.nodes > MAX_NODES {
            return Err(limit());
        }
        Ok(())
    }
    fn value(&mut self, value: &Value, depth: usize, secret_keys: bool) -> io::Result<()> {
        self.node(depth)?;
        match value {
            Value::Object(map) => {
                if map.len() > MAX_NODES - self.nodes {
                    return Err(limit());
                }
                self.write_all(b"{")?;
                let mut keys: Vec<_> = map.keys().collect();
                keys.sort_unstable();
                for key in keys {
                    self.string(key)?;
                    self.write_all(b":")?;
                    if secret_keys && sensitive(key) {
                        self.node(depth + 1)?;
                        self.redactions += 1;
                        self.write_all(b"r")?
                    } else {
                        self.value(&map[key], depth + 1, secret_keys)?
                    }
                    self.write_all(b";")?;
                }
                self.write_all(b"}")
            }
            Value::Array(values) => {
                if values.len() > MAX_NODES - self.nodes {
                    return Err(limit());
                }
                self.write_all(b"[")?;
                for value in values {
                    self.value(value, depth + 1, secret_keys)?;
                }
                self.write_all(b"]")
            }
            Value::String(text) => {
                if text.len() > MAX_BYTES {
                    return Err(limit());
                }
                if private_url(text) {
                    self.redactions += 1;
                    self.write_all(b"r")
                } else {
                    self.write_all(b"s")?;
                    self.string(text)
                }
            }
            Value::Number(number) => {
                self.write_all(b"d")?;
                self.write_all(number.to_string().as_bytes())?;
                self.write_all(b";")
            }
            Value::Bool(value) => self.write_all(if *value { b"t" } else { b"f" }),
            Value::Null => self.write_all(b"n"),
        }
    }
}
impl Fingerprint {
    /// Fingerprint alias-normalized merged parameters, directories, ordered scripts/hooks,
    /// the production pipeline selection and definitions, `build.source` with the
    /// remotes' own `get` settings (and url sources' pin, name and extraction, never their URL), and directory and pipeline declaration order. Omit provider/auth/metadata/dev-only config. Redact sensitive
    /// parameter subtrees and credential-bearing/uncertain URLs before hashing. No raw value,
    /// key, path or URL is retained. This recognizer is not universal secret detection.
    pub(crate) fn capture(combined: &Value) -> Self {
        Self::capture_fields(combined, true)
    }

    /// Verify an earlier fingerprint from before build.renv entered the field list.
    /// A disabled or absent setting can use that encoding for script-only replay.
    pub(crate) fn matches_pre_renv(&self, combined: &Value, policy: &str) -> bool {
        self.blake3.is_some()
            && matches!(
                combined.pointer("/build/renv"),
                None | Some(Value::Bool(false))
            )
            && *self == Self::capture_fields(combined, false).bind_policy(policy)
    }

    /// Verify records from before the `safe` selector was normalized to `projr`.
    pub(crate) fn matches_legacy_staging(&self, combined: &Value, policy: &str) -> bool {
        if self.blake3.is_none()
            || !combined
                .get("directories")
                .and_then(Value::as_object)
                .is_some_and(|dirs| dirs.values().any(|dir| dir.get("projr").is_some()))
        {
            return false;
        }
        let mut legacy = combined.clone();
        for dir in legacy["directories"].as_object_mut().unwrap().values_mut() {
            if let Some(fields) = dir.as_object_mut()
                && let Some(value) = fields.shift_remove("projr")
            {
                fields.insert("safe".into(), value);
            }
        }
        *self == Self::capture(&legacy).bind_policy(policy)
            || self.matches_pre_renv(&legacy, policy)
    }

    fn capture_fields(combined: &Value, include_renv: bool) -> Self {
        let mut writer = Canonical {
            hash: blake3::Hasher::new_derive_key("projcli merged analysis configuration v1"),
            bytes: 0,
            nodes: 0,
            redactions: 0,
        };
        let empty = serde_json::json!({});
        let null = Value::Null;
        let isolated = Value::String("isolated".into());
        let result = (|| -> io::Result<()> {
            for path in [
                "/directories",
                "/parameters",
                "/build/scripts",
                "/build/hooks/pre",
                "/build/hooks/both",
                "/build/hooks/post",
                "/build/pipeline",
                "/pipelines",
                "/build/source",
                "/config/r/session",
                "/config/r/rscript",
                "/build/r",
                "/build/renv",
                "/settings/sync-description-version",
            ] {
                if path == "/build/renv" && !include_renv {
                    continue;
                }
                writer.string(path)?;
                let default = if matches!(path, "/directories" | "/parameters") {
                    &empty
                } else if path == "/config/r/session" {
                    &isolated
                } else {
                    &null
                };
                // projr 0.16's build.readme hashes at its earlier build.r.readme
                // position so fingerprints recorded before the rename still match.
                let r_actions;
                let value = match (path, combined.pointer("/build/readme")) {
                    ("/build/r", Some(readme)) => {
                        let mut actions = combined
                            .pointer(path)
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        actions.insert("readme".into(), readme.clone());
                        r_actions = Value::Object(actions);
                        &r_actions
                    }
                    _ => combined.pointer(path).unwrap_or(default),
                };
                writer.value(value, 0, path == "/parameters")?;
            }
            // Preserve the exact historical encoding when steps are absent.
            if let Some(steps) = combined.pointer("/build/steps") {
                writer.string("/build/steps")?;
                writer.value(steps, 0, false)?;
            }
            if let Some(cite) = combined.pointer("/build/cite")
                && (cite.as_bool() == Some(true)
                    || cite.as_object().is_some_and(|settings| {
                        settings.values().any(|v| v.as_bool() == Some(true))
                    }))
            {
                writer.string("/build/cite")?;
                writer.value(cite, 0, false)?;
            }
            // Only an opt-out changes the pre-existing effective HTML policy.
            if combined.pointer("/settings/self-contained-html") == Some(&Value::Bool(false)) {
                writer.string("/settings/self-contained-html")?;
                writer.value(&Value::Bool(false), 0, false)?;
            }
            writer.write_all(b"directory_order[")?;
            if let Some(map) = combined.get("directories").and_then(Value::as_object) {
                for key in map.keys() {
                    writer.node(1)?;
                    writer.string(key)?;
                    writer.write_all(b";")?;
                }
            }
            writer.write_all(b"]")?;
            // Glob matches follow definition order, which canonical maps sort away.
            writer.write_all(b"pipeline_order[")?;
            if let Some(map) = combined.get("pipelines").and_then(Value::as_object) {
                for key in map.keys() {
                    writer.node(1)?;
                    writer.string(key)?;
                    writer.write_all(b";")?;
                }
            }
            writer.write_all(b"]")?;
            // build.source falls back to each remote's own `get` settings.
            // Hashed as one canonical (key-sorted) object: declaration order is irrelevant.
            let mut gets = serde_json::Map::new();
            for provider in ["local", "github"] {
                let titles = combined.pointer(&format!("/remotes/{provider}"));
                let mut found = serde_json::Map::new();
                for (title, definition) in titles.and_then(Value::as_object).into_iter().flatten() {
                    if let Some(get) = definition.get("get") {
                        found.insert(title.clone(), get.clone());
                    }
                }
                gets.insert(provider.into(), Value::Object(found));
            }
            writer.write_all(b"source_get")?;
            writer.value(&Value::Object(gets), 0, false)?;
            if let Some(projects) = combined
                .pointer("/remotes/project")
                .and_then(Value::as_object)
                && !projects.is_empty()
            {
                let reads = projects
                    .iter()
                    .map(|(title, definition)| {
                        let settings = ["profile", "stage", "get"]
                            .into_iter()
                            .filter_map(|field| {
                                definition
                                    .get(field)
                                    .map(|value| (field.to_owned(), value.clone()))
                            })
                            .collect();
                        (title.clone(), Value::Object(settings))
                    })
                    .collect();
                writer.write_all(b"source_projects")?;
                writer.value(&Value::Object(reads), 0, false)?;
            }
            // url sources: pin, saved name, extraction and fetch settings; never
            // the URL itself, which can carry a signed query.
            if let Some(urls) = combined.pointer("/remotes/url").and_then(Value::as_object)
                && !urls.is_empty()
            {
                let reads = urls
                    .iter()
                    .map(|(title, definition)| {
                        let settings = ["sha256", "path", "extract", "get"]
                            .into_iter()
                            .filter_map(|field| {
                                definition
                                    .get(field)
                                    .map(|value| (field.to_owned(), value.clone()))
                            })
                            .collect();
                        (title.clone(), Value::Object(settings))
                    })
                    .collect();
                writer.write_all(b"source_urls")?;
                writer.value(&Value::Object(reads), 0, false)?;
            }
            // Zenodo sources: selector, files, extraction and fetch settings.
            // The credential name selects access, not analysis input, so it is omitted.
            if let Some(zenodo) = combined
                .pointer("/remotes/zenodo")
                .and_then(Value::as_object)
                && !zenodo.is_empty()
            {
                let reads = zenodo
                    .iter()
                    .map(|(title, definition)| {
                        let settings = ["record", "concept", "draft", "files", "extract", "get"]
                            .into_iter()
                            .filter_map(|field| {
                                definition
                                    .get(field)
                                    .map(|value| (field.to_owned(), value.clone()))
                            })
                            .collect();
                        (title.clone(), Value::Object(settings))
                    })
                    .collect();
                writer.write_all(b"source_zenodo")?;
                writer.value(&Value::Object(reads), 0, false)?;
            }
            Ok(())
        })();
        Self {
            scope: "merged_analysis_and_effective_policy_v1".into(),
            status: if result.is_err() {
                "limit"
            } else if writer.redactions > 0 {
                "observed_redacted"
            } else {
                "observed"
            }
            .into(),
            blake3: result
                .ok()
                .map(|_| writer.hash.finalize().to_hex().to_string()),
            redacted_values: writer.redactions,
        }
    }

    /// Bind effective CLI/merged policies without re-reading mutable YAML or retaining parameters.
    pub(crate) fn bind_policy(mut self, policy: &str) -> Self {
        if let Some(analysis) = self.blake3.take() {
            let mut hash =
                blake3::Hasher::new_derive_key("projcli effective analysis configuration v1");
            hash.update(analysis.as_bytes());
            hash.update(policy.as_bytes());
            self.blake3 = Some(hash.finalize().to_hex().to_string());
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pre_renv_fingerprint_requires_identical_fields_and_inactive_policy() {
        // Produced with the field encoder in c906d62^ (before projcli PR #269).
        let recorded = Fingerprint {
            scope: "merged_analysis_and_effective_policy_v1".into(),
            status: "observed".into(),
            blake3: Some("93be17598191bc94ba7d31f0a2b063ab50df7a534bac1e151ff148db62f13468".into()),
            redacted_values: 0,
        };
        let mut raw = serde_json::json!({"parameters": {"alpha": 3}});
        assert!(recorded.matches_pre_renv(&raw, "policy"));
        assert!(recorded != Fingerprint::capture(&raw).bind_policy("policy"));
        raw["build"]["renv"] = false.into();
        assert!(recorded.matches_pre_renv(&raw, "policy"));
        assert!(!recorded.matches_pre_renv(&raw, "other policy"));
        raw["build"]["renv"] = true.into();
        assert!(!recorded.matches_pre_renv(&raw, "policy"));
        raw["build"]["renv"] = false.into();
        raw["parameters"]["alpha"] = 4.into();
        assert!(!recorded.matches_pre_renv(&raw, "policy"));
    }

    fn hash(value: &Value) -> Option<String> {
        Fingerprint::capture(value).bind_policy("policy").blake3
    }
    #[test]
    fn html_embedding_only_changes_the_fingerprint_on_opt_out() {
        let prior = hash(&serde_json::json!({})).unwrap();
        assert_eq!(
            hash(&serde_json::json!({"settings":{"self-contained-html":true}})).as_ref(),
            Some(&prior)
        );
        assert_ne!(
            hash(&serde_json::json!({"settings":{"self-contained-html":false}})).as_ref(),
            Some(&prior)
        );
    }

    #[test]
    fn r_housekeeping_actions_are_bound_to_the_effective_fingerprint() {
        for action in ["document", "renv-snapshot"] {
            let mut enabled = serde_json::json!({"build":{"r":{}}});
            enabled["build"]["r"][action] = Value::Bool(true);
            let mut disabled = enabled.clone();
            disabled["build"]["r"][action] = Value::Bool(false);
            assert_ne!(hash(&enabled), hash(&disabled), "{action}");
        }
        let enabled = serde_json::json!({"build":{"readme":true}});
        let disabled = serde_json::json!({"build":{"readme":false}});
        assert_ne!(hash(&enabled), hash(&disabled));
        // Records written under the earlier build.r.readme spelling still match.
        for (current, earlier) in [
            (
                serde_json::json!({"build":{"readme":false}}),
                serde_json::json!({"build":{"r":{"readme":false}}}),
            ),
            (
                serde_json::json!({"build":{"readme":true,"r":{"document":true}}}),
                serde_json::json!({"build":{"r":{"document":true,"readme":true}}}),
            ),
        ] {
            assert_eq!(hash(&current), hash(&earlier));
        }
    }

    #[test]
    fn url_source_settings_are_bound_but_the_url_is_not() {
        let base = serde_json::json!({
            "remotes": {"url": {"d": {"url": "https://h/x?sig=1", "sha256": "a", "get": {"cue": "if-change"}}}}
        });
        let mut url = base.clone();
        url["remotes"]["url"]["d"]["url"] = Value::String("https://h/x?sig=2".into());
        assert_eq!(hash(&base), hash(&url));
        for (field, value) in [
            ("sha256", serde_json::json!("b")),
            ("extract", serde_json::json!(true)),
            ("path", serde_json::json!("y")),
            ("get", serde_json::json!({"cue": "always"})),
        ] {
            let mut changed = base.clone();
            changed["remotes"]["url"]["d"][field] = value;
            assert_ne!(hash(&base), hash(&changed), "{field}");
        }
        assert_eq!(
            hash(&serde_json::json!({})),
            hash(&serde_json::json!({"remotes": {"url": {}}}))
        );
        let zenodo = serde_json::json!({"remotes": {"zenodo": {"z": {"record": 1, "token": "a"}}}});
        let mut renamed = zenodo.clone();
        renamed["remotes"]["zenodo"]["z"]["token"] = Value::String("b".into());
        assert_eq!(hash(&zenodo), hash(&renamed));
        let mut record = zenodo.clone();
        record["remotes"]["zenodo"]["z"]["record"] = 2.into();
        assert_ne!(hash(&zenodo), hash(&record));
    }

    #[test]
    fn production_steps_bind_repetitions_and_positions_but_skip_dev() {
        let base = serde_json::json!({"build":{"steps":["a.R", {"pipeline":"p"}]}});
        for steps in [
            serde_json::json!([{"pipeline":"p"}, "a.R"]),
            serde_json::json!(["a.R", {"pipeline":"p"}, "a.R"]),
        ] {
            assert_ne!(
                hash(&base),
                hash(&serde_json::json!({"build":{"steps":steps}}))
            );
        }
        assert_eq!(
            hash(&serde_json::json!({})),
            hash(&serde_json::json!({"dev":{"steps":[]}}))
        );
        assert_ne!(
            hash(&serde_json::json!({})),
            hash(&serde_json::json!({"build":{"steps":[]}}))
        );
    }

    #[test]
    fn pipeline_selection_bodies_and_definition_order_are_bound() {
        let base = serde_json::json!({
            "pipelines": {"a1": {"scripts": ["x.R"]}, "a2": {}},
            "build": {"pipeline": "a*"}
        });
        let mut body = base.clone();
        body["pipelines"]["a1"]["hooks"] = serde_json::json!({"pre": ["h.R"]});
        let mut selection = base.clone();
        selection["build"]["pipeline"] = Value::String("a1".into());
        let reordered = serde_json::json!({
            "pipelines": {"a2": {}, "a1": {"scripts": ["x.R"]}},
            "build": {"pipeline": "a*"}
        });
        for changed in [body, selection, reordered] {
            assert_ne!(hash(&base), hash(&changed));
        }
    }

    #[test]
    fn enabled_citation_files_bind_the_effective_policy() {
        let absent = hash(&serde_json::json!({}));
        for off in [serde_json::json!(false), serde_json::json!({"cff":false})] {
            assert_eq!(
                hash(&serde_json::json!({"build":{"cite":off}})).as_ref(),
                absent.as_ref()
            );
        }
        assert_ne!(
            hash(&serde_json::json!({"build":{"cite":{"cff":true}}})).as_ref(),
            absent.as_ref()
        );
    }

    #[test]
    fn build_source_and_remote_get_settings_are_bound() {
        let base = serde_json::json!({
            "build": {"source": {"arch": {"version": "1.2.4"}}},
            "remotes": {"local": {"arch": {"path": "store", "get": {"cue": "if-change"}}}}
        });
        let mut version = base.clone();
        version["build"]["source"]["arch"]["version"] = Value::String("1".into());
        let mut get = base.clone();
        get["remotes"]["local"]["arch"]["get"]["cue"] = Value::String("always".into());
        let mut path = base.clone();
        path["remotes"]["local"]["arch"]["path"] = Value::String("elsewhere".into());
        let mut none = base.clone();
        none["build"].as_object_mut().unwrap().remove("source");
        assert_ne!(hash(&base), hash(&version));
        assert_ne!(hash(&base), hash(&get));
        assert_ne!(hash(&base), hash(&none));
        assert_eq!(hash(&base), hash(&path), "remote locations stay out");
        let a: Value = serde_json::from_str(
            r#"{"remotes":{"local":{"x":{"get":{"cue":"always"}},"y":{"get":{"cue":"never"}}}}}"#,
        )
        .unwrap();
        let b: Value = serde_json::from_str(
            r#"{"remotes":{"local":{"y":{"get":{"cue":"never"}},"x":{"get":{"cue":"always"}}}}}"#,
        )
        .unwrap();
        assert_eq!(hash(&a), hash(&b), "remote declaration order is irrelevant");
    }

    #[test]
    fn canonical_order_types_sequences_and_redactions_are_unambiguous() {
        let a: Value = serde_json::from_str(r#"{"parameters":{"b":2,"a":1}}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"parameters":{"a":1,"b":2}}"#).unwrap();
        assert_eq!(hash(&a), hash(&b));
        assert_ne!(
            hash(&a),
            hash(&serde_json::json!({"parameters":{"b":2,"a":"1"}}))
        );
        assert_ne!(
            hash(&serde_json::json!({"build":{"scripts":["a.py","b.py"]}})),
            hash(&serde_json::json!({"build":{"scripts":["b.py","a.py"]}}))
        );
        let dirs_a: Value = serde_json::from_str(
            r#"{"directories":{"cache-a":{"path":"a"},"cache-b":{"path":"b"}}}"#,
        )
        .unwrap();
        let dirs_b: Value = serde_json::from_str(
            r#"{"directories":{"cache-b":{"path":"b"},"cache-a":{"path":"a"}}}"#,
        )
        .unwrap();
        assert_ne!(hash(&dirs_a), hash(&dirs_b));
        for url in [
            "https://user:secret@private.invalid/a",
            "https://host/a?%74oken=secret",
            "https://host/a?X-Amz-Credential=secret",
            "https://host/a#access_token=secret",
            "https://host/a?sig=secret",
            "//user:password@host/path",
            "https:credential",
            "https://host/a%zz",
            "https://user:password/a",
        ] {
            assert!(private_url(url));
        }
        assert_ne!(
            hash(&serde_json::json!({"parameters":{"url":"https://host/data?id=1"}})),
            hash(&serde_json::json!({"parameters":{"url":"https://host/data?id=2"}}))
        );
        let secret = serde_json::json!({"parameters":{"token":{"anything":"SECRET"},"url":"https://u:p@host/a"}});
        let changed =
            serde_json::json!({"parameters":{"token":"DIFFERENT","url":"https://a:b@other/b"}});
        assert_eq!(hash(&secret), hash(&changed));
        assert_eq!(Fingerprint::capture(&secret).redacted_values, 2);
        for (a, b) in [
            ("//u:pass@host/a", "//v:other@host/a"),
            ("https:password", "https:other"),
            ("https://host/a%zz?token=x", "https://host/a%qq?token=y"),
        ] {
            assert_eq!(
                hash(&serde_json::json!({"parameters":{"url":a}})),
                hash(&serde_json::json!({"parameters":{"url":b}}))
            );
        }
        assert_ne!(
            hash(&secret),
            hash(&serde_json::json!({"parameters":{"token":"SECRET","url":"[redacted]"}}))
        );
        assert!(
            !serde_json::to_string(&Fingerprint::capture(&secret))
                .unwrap()
                .contains("SECRET")
        );
        assert_ne!(
            Fingerprint::capture(&a).bind_policy("one").blake3,
            Fingerprint::capture(&a).bind_policy("two").blake3
        );
    }
    #[test]
    fn r_session_and_executable_selection_are_bound_without_retaining_paths() {
        let default = serde_json::json!({});
        let isolated = serde_json::json!({"config":{"r":{"session":"isolated"}}});
        let shared = serde_json::json!({"config":{"r":{"session":"shared"}}});
        assert_eq!(hash(&default), hash(&isolated));
        assert_ne!(hash(&isolated), hash(&shared));
        let selected = serde_json::json!({"config":{"r":{"rscript":"/private-machine/Rscript"}}});
        assert_ne!(hash(&default), hash(&selected));
        let text = serde_json::to_string(&Fingerprint::capture(&selected)).unwrap();
        assert!(!text.contains("private-machine"));
    }
    #[test]
    fn limits_never_publish_a_prefix_digest() {
        let mut deep = Value::Null;
        for _ in 0..MAX_DEPTH + 2 {
            deep = Value::Array(vec![deep]);
        }
        let redacted = Value::Array(vec![
            serde_json::json!({"auth":1,"pass":2,"bearer":3});
            MAX_NODES / 4
        ]);
        for value in [
            deep,
            redacted,
            Value::Array(vec![Value::Null; MAX_NODES + 1]),
            Value::String("x".repeat(MAX_BYTES + 1)),
        ] {
            let evidence = Fingerprint::capture(&serde_json::json!({"parameters":value}))
                .bind_policy("policy");
            assert_eq!(evidence.status, "limit");
            assert!(evidence.blake3.is_none());
        }
    }
}
