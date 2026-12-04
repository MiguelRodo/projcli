//! projr 0.9's one-off build archives (`archive_github`, `archive_local` and
//! `always_archive`; SATVILab/projr@5f915ef `R/dest-send.R:142-215,309-520`,
//! `R/yml-dest.R:180-240`, `R/build-pre.R:558-595`). A production build may
//! send to the title `archive` without selecting it under `build.dest`; the
//! title is then registered under `remotes.<type>` (never `build.dest`) so later
//! restores find it.
use crate::yml::ProjConfig;
use anyhow::{Context, Result};
use camino::Utf8Path;
use serde_json::{Map, Value};

/// The title one-off archives use (projr's fixed `archive`).
pub const TITLE: &str = "archive";

/// Which directories a one-off archive sends.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveContent {
    /// projr's `TRUE`: every output, raw and docs class label.
    All,
    /// Explicit declared directory labels.
    Labels(Vec<String>),
}

/// `proj build --archive-local/--archive-github/--always-archive`.
///
/// `None` is projr's `FALSE`. `always` (default `true`) gives the generated
/// archive `send.cue: always`, else `if-change`; a registered `send.cue` wins.
/// Ignored for a type whose `build.dest` already selects the title `archive`.
///
/// ```rust
/// let request = proj::one_off_archive::OneOffArchives::default();
/// assert!(request.always && !request.is_requested());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OneOffArchives {
    /// Local archive request (projr `archive_local`).
    pub local: Option<ArchiveContent>,
    /// GitHub Release archive request (projr `archive_github`).
    pub github: Option<ArchiveContent>,
    /// projr `always_archive`.
    pub always: bool,
}

impl Default for OneOffArchives {
    fn default() -> Self {
        Self {
            local: None,
            github: None,
            always: true,
        }
    }
}

impl OneOffArchives {
    /// Whether either type requests an archive.
    pub fn is_requested(&self) -> bool {
        self.local.is_some() || self.github.is_some()
    }
}

/// projr's registration: local `{path: _archive}`, GitHub an empty mapping.
fn registration(provider: &str) -> Value {
    if provider == "local" {
        serde_json::json!({"path": "_archive"})
    } else {
        Value::Object(Map::new())
    }
}

/// projr's `.dest_send_title_get_content_auto`: output, then raw, then docs
/// class labels, each in declaration order.
fn all_labels(order: &[String]) -> Vec<String> {
    let class = |label: &str| label.replace(['-', '_'], "").to_lowercase();
    let mut labels = Vec::new();
    for matches in [
        &(|name: &str| name.starts_with("output")) as &dyn Fn(&str) -> bool,
        &|name: &str| name.starts_with("raw"),
        &|name: &str| name == "docs",
    ] {
        labels.extend(order.iter().filter(|label| matches(&class(label))).cloned());
    }
    labels
}

/// The selected `archive` definitions a request adds, as `(type, definition)`,
/// before any filesystem or transport effect. A registered definition keeps its
/// fields with the requested content and its own `send.cue`, if any.
pub(crate) fn selected(
    config: &ProjConfig,
    order: &[String],
    request: &OneOffArchives,
) -> Result<Vec<(&'static str, Value)>> {
    let mut result = Vec::new();
    for (provider, content) in [("local", &request.local), ("github", &request.github)] {
        let Some(content) = content else { continue };
        if crate::remote_registry::selects(config, provider, TITLE)? {
            eprintln!(
                "build.dest selects {provider}:{TITLE}; --archive-{provider} and --always-archive are ignored for it"
            );
            continue;
        }
        let mut labels = match content {
            ArchiveContent::All => all_labels(order),
            ArchiveContent::Labels(labels) => labels.clone(),
        };
        // GitHub provides source archives on the release tag itself.
        if provider == "github" && !config.directories.contains_key("code") {
            labels.retain(|label| label != "code");
        }
        crate::path_safety::validate_directory_labels(labels.iter().map(String::as_str))
            .with_context(|| format!("Invalid --archive-{provider} labels"))?;
        for label in &labels {
            anyhow::ensure!(
                config.directories.contains_key(label),
                "--archive-{provider} names {label}, which is not a declared directory label"
            );
        }
        // Legacy flat CAS definitions live outside the ordinary registry.
        anyhow::ensure!(
            provider != "local"
                || !config
                    .remotes
                    .local
                    .as_ref()
                    .is_some_and(|legacy| legacy.contains_key(TITLE)),
            "--archive-{provider} needs remotes.{provider}.{TITLE} to be an ordinary archive, not a CAS/Xet store"
        );
        let mut value = crate::remote_registry::definition_of(config, provider, TITLE)
            .cloned()
            .unwrap_or_else(|| registration(provider));
        anyhow::ensure!(
            !matches!(
                value.get("structure").and_then(Value::as_str),
                Some("cas" | "xet")
            ),
            "--archive-{provider} needs remotes.{provider}.{TITLE} to be an ordinary archive, not a CAS/Xet store"
        );
        let mapping = value
            .as_object_mut()
            .with_context(|| format!("remotes.{provider}.{TITLE} must be a mapping"))?;
        mapping.insert("content".into(), serde_json::to_value(labels)?);
        mapping
            .entry("send")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .context("send must be a mapping")?
            .entry("cue")
            .or_insert_with(|| {
                if request.always {
                    "always"
                } else {
                    "if-change"
                }
                .into()
            });
        crate::remote_registry::validate_definition(&value)?;
        result.push((provider, value));
    }
    Ok(result)
}

/// Make each one-off title resolvable in `config`, as the pre-render archive
/// version check sees it in projr; existing definitions are untouched.
pub(crate) fn register_in(config: &mut ProjConfig, added: &[(&'static str, Value)]) {
    for (provider, _) in added {
        if crate::remote_registry::definition_of(config, provider, TITLE).is_none() {
            let registry = &mut config.remotes.registry;
            let map = if *provider == "local" {
                &mut registry.local
            } else {
                &mut registry.github
            };
            map.insert(TITLE.into(), registration(provider));
        }
    }
}

/// A base-file registration prepared during preflight and written before hooks.
pub(crate) struct Registration {
    path: camino::Utf8PathBuf,
    original: String,
    updated: String,
    added: Vec<String>,
}

/// Prepare `remotes.<type>.archive` for the base configuration file for each
/// type lacking it there (`.build_pre_register_archives`), without touching
/// `build.dest`. Existing bytes and comments are kept where a block-style edit
/// verifiably yields the intended mapping; otherwise the file is re-serialised,
/// as projr's `.yml_set` does. Read-only, so it can fail before any remote effect.
pub(crate) fn prepare(root: &Utf8Path, providers: &[&str]) -> Result<Option<Registration>> {
    if providers.is_empty() {
        return Ok(None);
    }
    let path = crate::yml::base_configuration_path(root)?
        .context("A one-off archive needs a base _projr.yml to register it in")?;
    let original = crate::fs_utils::read_managed_text(&path)?;
    let (updated, added) = register_text(&original, providers)
        .with_context(|| format!("Cannot register one-off archives in {path}"))?;
    Ok((!added.is_empty()).then_some(Registration {
        path,
        original,
        updated,
        added,
    }))
}

/// Write a prepared registration, refusing a base file changed since preflight.
pub(crate) fn register(registration: Option<&Registration>) -> Result<()> {
    let Some(registration) = registration else {
        return Ok(());
    };
    anyhow::ensure!(
        crate::fs_utils::read_managed_text(&registration.path)? == registration.original,
        "{} changed during the build before one-off archives were registered",
        registration.path
    );
    crate::fs_utils::write_managed_file(&registration.path, &registration.updated)?;
    eprintln!(
        "Registered one-off archive{} under remotes: {}",
        if registration.added.len() == 1 {
            ""
        } else {
            "s"
        },
        registration.added.join(", ")
    );
    Ok(())
}

/// The configuration text with `remotes.<type>.archive` added where absent.
fn register_text(text: &str, providers: &[&str]) -> Result<(String, Vec<String>)> {
    let original: serde_yaml::Value = serde_yaml::from_str(text)?;
    let mut expected = match original {
        serde_yaml::Value::Null => serde_yaml::Mapping::new(),
        serde_yaml::Value::Mapping(map) => map,
        _ => anyhow::bail!("The base configuration must be a mapping"),
    };
    let mut updated = text.to_owned();
    let mut added = Vec::new();
    for provider in providers {
        let remotes = expected
            .entry("remotes".into())
            .or_insert_with(|| serde_yaml::Mapping::new().into());
        if remotes.is_null() {
            *remotes = serde_yaml::Mapping::new().into();
        }
        let types = remotes
            .as_mapping_mut()
            .context("remotes must be a mapping")?
            .entry((*provider).into())
            .or_insert_with(|| serde_yaml::Mapping::new().into());
        if types.is_null() {
            *types = serde_yaml::Mapping::new().into();
        }
        let titles = types
            .as_mapping_mut()
            .with_context(|| format!("remotes.{provider} must be a mapping"))?;
        if titles.contains_key(TITLE) {
            continue;
        }
        titles.insert(TITLE.into(), serde_yaml::to_value(registration(provider))?);
        added.push(format!("{provider}:{TITLE}"));
        updated = insert_text(&updated, provider).unwrap_or_default();
    }
    let expected = serde_yaml::Value::Mapping(expected);
    if serde_yaml::from_str::<serde_yaml::Value>(&updated).ok() != Some(expected.clone()) {
        // ponytail: flow-style or unusual layouts are re-serialised (comments lost), like projr.
        updated = serde_yaml::to_string(&expected)?;
    }
    Ok((updated, added))
}

/// Insert the registration into block-style YAML text; `None` when the layout
/// is not recognised. The caller verifies the parsed result.
fn insert_text(text: &str, provider: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
    let body = |line: &str| line.trim_end_matches(['\r', '\n']).to_owned();
    let content = |line: &str| {
        let trimmed = line.trim();
        !trimmed.is_empty() && !trimmed.starts_with('#')
    };
    let indent = |line: &str| line.len() - line.trim_start_matches(' ').len();
    let key = |line: &str, name: &str| {
        let line = body(line);
        line.trim_start()
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix(':'))
            .is_some_and(|rest| {
                let rest = rest.trim_start();
                rest.is_empty() || rest.starts_with('#')
            })
    };
    let entry = |at: usize, unit: usize| {
        let pad = " ".repeat(at);
        if provider == "local" {
            format!(
                "{pad}{TITLE}:{newline}{pad}{}path: _archive{newline}",
                " ".repeat(unit)
            )
        } else {
            format!("{pad}{TITLE}: {{}}{newline}")
        }
    };
    let insert_after = |lines: &mut Vec<String>, index: usize, text: String| {
        if !lines[index].ends_with('\n') {
            lines[index].push_str(newline);
        }
        lines.insert(index + 1, text);
    };
    if text.contains('\t')
        || text
            .lines()
            .any(|line| line.trim() == "---" || line.trim() == "...")
    {
        return None;
    }
    let Some(remotes) = lines
        .iter()
        .position(|line| indent(line) == 0 && key(line, "remotes"))
    else {
        let last = lines.len() - 1;
        insert_after(
            &mut lines,
            last,
            format!("remotes:{newline}  {provider}:{newline}{}", entry(4, 2)),
        );
        return Some(lines.concat());
    };
    let end = (remotes + 1..lines.len())
        .find(|&index| content(&lines[index]) && indent(&lines[index]) == 0)
        .unwrap_or(lines.len());
    let child = (remotes + 1..end)
        .find(|&index| content(&lines[index]))
        .map(|index| indent(&lines[index]))
        .unwrap_or(2);
    match (remotes + 1..end)
        .find(|&index| indent(&lines[index]) == child && key(&lines[index], provider))
    {
        Some(found) => {
            let titles = (found + 1..end)
                .find(|&index| content(&lines[index]))
                .map(|index| indent(&lines[index]))
                .filter(|&at| at > child)
                .unwrap_or(2 * child);
            insert_after(&mut lines, found, entry(titles, titles - child));
        }
        None => {
            let pad = " ".repeat(child);
            insert_after(
                &mut lines,
                remotes,
                format!("{pad}{provider}:{newline}{}", entry(2 * child, child)),
            );
        }
    }
    Some(lines.concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(value: Value) -> ProjConfig {
        serde_json::from_value(value).unwrap()
    }

    fn order() -> Vec<String> {
        [
            "docs",
            "raw-data",
            "cache",
            "output",
            "output-extra",
            "code",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    #[test]
    fn all_labels_follow_projr_class_order() {
        assert_eq!(
            all_labels(&order()),
            ["output", "output-extra", "raw-data", "docs"]
        );
        assert_eq!(
            all_labels(&["Out_put".into(), "RAW".into()]),
            ["Out_put", "RAW"]
        );
    }

    #[test]
    fn selection_builds_defaults_registered_definitions_and_ignores_selected_titles() {
        let mut project = config(serde_json::json!({
            "directories":{"output":{"path":"o"},"raw-data":{"path":"r"},"docs":{"path":"d"}}
        }));
        let order = ["output", "raw-data", "docs"].map(str::to_owned);
        let request = OneOffArchives {
            local: Some(ArchiveContent::All),
            github: Some(ArchiveContent::Labels(vec![
                "raw-data".into(),
                "code".into(),
            ])),
            always: false,
        };
        let added = selected(&project, &order, &request).unwrap();
        assert_eq!(
            added,
            [
                (
                    "local",
                    serde_json::json!({"path":"_archive","content":["output","raw-data","docs"],"send":{"cue":"if-change"}})
                ),
                (
                    "github",
                    serde_json::json!({"content":["raw-data"],"send":{"cue":"if-change"}})
                ),
            ]
        );
        // A registered definition keeps its fields and cue; content comes from the request.
        project.remotes.registry.local.insert(
            TITLE.into(),
            serde_json::json!({"path":"../keep","content":["docs"],"send":{"cue":"always","inspect":"file"}}),
        );
        let added = selected(&project, &order, &request).unwrap();
        assert_eq!(
            added[0].1,
            serde_json::json!({"path":"../keep","content":["output","raw-data","docs"],"send":{"cue":"always","inspect":"file"}})
        );
        // build.dest selecting local:archive wins for that type only.
        project.build.dest = Some(serde_json::json!({"local:archive":{"content":[]}}));
        let added = selected(&project, &order, &request).unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].0, "github");
        let mut resolvable = project.clone();
        register_in(&mut resolvable, &added);
        assert_eq!(
            resolvable.remotes.registry.github[TITLE],
            serde_json::json!({})
        );
        assert_eq!(resolvable.remotes.registry.local[TITLE]["path"], "../keep");
    }

    #[test]
    fn undeclared_labels_and_stores_are_rejected() {
        let project = config(serde_json::json!({"directories":{"output":{"path":"o"}}}));
        for labels in [vec!["missing"], vec!["output", "output"], vec!["code"]] {
            let request = OneOffArchives {
                local: Some(ArchiveContent::Labels(
                    labels.iter().map(|label| label.to_string()).collect(),
                )),
                ..Default::default()
            };
            assert!(selected(&project, &[], &request).is_err(), "{labels:?}");
        }
        let mut store = project.clone();
        store.remotes.registry.cas.insert(
            TITLE.into(),
            serde_json::json!({"path":"../s","structure":"cas"}),
        );
        let request = OneOffArchives {
            local: Some(ArchiveContent::All),
            ..Default::default()
        };
        assert!(selected(&store, &[], &request).is_err());
        assert!(
            selected(&project, &[], &OneOffArchives::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn registration_preserves_block_text_and_comments() {
        let text = "# project\ndirectories:\n  output:\n    path: o # kept\nremotes:\n    github:\n        reports: {}\n";
        let (updated, added) = register_text(text, &["local", "github"]).unwrap();
        assert_eq!(added, ["local:archive", "github:archive"]);
        assert_eq!(
            updated,
            "# project\ndirectories:\n  output:\n    path: o # kept\nremotes:\n    local:\n        archive:\n            path: _archive\n    github:\n        archive: {}\n        reports: {}\n"
        );
        let (again, added) = register_text(&updated, &["local", "github"]).unwrap();
        assert!(added.is_empty());
        assert_eq!(again, updated);
        let (appended, _) = register_text("build:\n  git: false", &["local"]).unwrap();
        assert_eq!(
            appended,
            "build:\n  git: false\nremotes:\n  local:\n    archive:\n      path: _archive\n"
        );
        let (crlf, _) =
            register_text("remotes:\r\n  local:\r\n    a: {path: x}\r\n", &["local"]).unwrap();
        assert_eq!(
            crlf,
            "remotes:\r\n  local:\r\n    archive:\r\n      path: _archive\r\n    a: {path: x}\r\n"
        );
    }

    #[test]
    fn unusual_layouts_are_reserialised_with_the_same_meaning() {
        for text in [
            "{\"directories\": {\"output\": {\"path\": \"o\"}}}",
            "remotes: {local: {}}\n",
            "remotes:\n  local: ~\n",
            "",
        ] {
            let (updated, added) = register_text(text, &["local"]).unwrap();
            assert_eq!(added, ["local:archive"]);
            let value: serde_yaml::Value = serde_yaml::from_str(&updated).unwrap();
            assert_eq!(
                value["remotes"]["local"]["archive"]["path"], "_archive",
                "{text}"
            );
        }
        assert!(register_text("- a\n", &["local"]).is_err());
    }
}
