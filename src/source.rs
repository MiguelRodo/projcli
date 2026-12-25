//! Raw-input sources: `build.source` and `proj source` (SATVILab/projr@5f915ef
//! `R/source.R`, `R/yml-dest.R:699-747`), plus `proj restore-repo`
//! (`R/restore-repo.R`).
//!
//! A source is a registered remote. Its `get` settings, then `build.source`'s
//! global options, then the per-remote entry choose the version (`latest`, `x`,
//! `x.y` or `x.y.z`), cue, inspect, strategy and conflict policy. Planning reads
//! remote metadata and downloads into a private workspace, verifying every file
//! against the remote's build snapshot, and changes nothing locally; local edits
//! since the last fetch (recorded in projr's Git-ignored `.projr/source/<label>.json`)
//! are conflicts. Installation then stages each changed label's new or changed
//! files beside its directory and applies every label's writes and deletions
//! file by file with the shared [`crate::get`] commit, so a failure part-way
//! undoes the earlier changes and unchanged files are never touched.
use crate::get::{self, Files, ReadCredentials};
use crate::run_environment::RunEnvironment;
use crate::source_project::{self, Producer};
use crate::source_url;
use crate::source_zenodo;
use crate::yml::ProjConfig;
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;
use serde_json::{Map, Value};
use std::{collections::BTreeMap, fs};

/// Fetch settings and their allowed values, the default first (projr
/// `.opt_remote_fetch_get`, SATVILab/projr@5f915ef `R/misc.R:787-797`).
const FETCH: [(&str, &[&str]); 4] = [
    ("cue", &["if-empty", "never", "if-change", "always"]),
    ("inspect", &["manifest", "file", "none"]),
    (
        "strategy",
        &[
            "sync-diff",
            "sync-purge",
            "download-all",
            "download-missing",
        ],
    ),
    ("conflict", &["error", "local", "remote"]),
];

/// Keys `build.source` accepts globally or per remote.
const OPTIONS: [&str; 6] = [
    "content", "version", "cue", "inspect", "strategy", "conflict",
];

fn version_request(text: &str) -> bool {
    text == "latest"
        || (text.split('.').count() <= 3
            && text
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())))
}

/// Only a validated three-component request identifies a single producer build.
fn exact_pin(requested: &str) -> Option<&str> {
    (requested.split('.').count() == 3).then_some(requested)
}

/// Ordered consumer labels and their exact producer labels. Lists preserve identity.
fn content_labels(value: &Value, key: &str) -> Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    let text = |item: &Value| {
        item.as_str()
            .map(str::to_owned)
            .with_context(|| format!("{key}.content must contain directory label strings"))
    };
    for item in value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(std::slice::from_ref(value))
    {
        if let Some(map) = item.as_object() {
            for (ours, remote) in map {
                pairs.push((ours.clone(), text(remote)?));
            }
        } else {
            let label = text(item)?;
            pairs.push((label.clone(), label));
        }
    }
    let local: Vec<_> = pairs.iter().map(|(ours, _)| ours.clone()).collect();
    get::check_labels(&local)?;
    let mut remote: Vec<_> = pairs.iter().map(|(_, from)| from.clone()).collect();
    remote.sort();
    remote.dedup();
    get::check_labels(&remote)?;
    for label in &remote {
        crate::path_safety::portable_relative(label)?;
    }
    Ok(pairs)
}

/// Validates fetch settings (`remotes.<type>.<title>.get` or one `build.source`
/// remote): `version` is `latest` or an `x`, `x.y` or `x.y.z` version; the others
/// take projr's values (SATVILab/projr@5f915ef `R/yml-check.R:437-456`).
pub(crate) fn check_fetch(settings: &Map<String, Value>, key: &str) -> Result<()> {
    for (name, value) in settings {
        if value.is_null() {
            continue;
        }
        if name == "content" {
            content_labels(value, key)?;
            continue;
        }
        let text = value.as_str().with_context(|| {
            format!("{key}.{name} must be a string (quote versions such as \"1.2\")")
        })?;
        if name == "version" {
            anyhow::ensure!(
                version_request(text),
                "{key}.version must be latest or an x, x.y or x.y.z version"
            );
            continue;
        }
        let allowed = FETCH
            .iter()
            .find(|(option, _)| option == name)
            .map(|(_, allowed)| *allowed)
            .with_context(|| {
                format!("{key} accepts version, cue, inspect, strategy and conflict")
            })?;
        anyhow::ensure!(
            allowed.contains(&text),
            "{key}.{name} must be one of {}",
            allowed.join(", ")
        );
    }
    Ok(())
}

/// Effective fetch settings for one source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Settings {
    /// `latest`, `x`, `x.y` or `x.y.z`.
    pub version: String,
    /// `if-empty`, `never`, `if-change` or `always`.
    pub cue: String,
    /// `manifest`, `file` or `none`.
    pub inspect: String,
    /// `sync-diff`, `sync-purge`, `download-all` or `download-missing`.
    pub strategy: String,
    /// `error`, `local` or `remote`.
    pub conflict: String,
}

impl Settings {
    fn apply(&mut self, layer: &Map<String, Value>) {
        for (name, value) in layer {
            let Some(text) = value.as_str() else { continue };
            let slot = match name.as_str() {
                "version" => &mut self.version,
                "cue" => &mut self.cue,
                "inspect" => &mut self.inspect,
                "strategy" => &mut self.strategy,
                "conflict" => &mut self.conflict,
                _ => continue,
            };
            *slot = text.to_owned();
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: "latest".into(),
            cue: "if-empty".into(),
            inspect: "manifest".into(),
            strategy: "sync-diff".into(),
            conflict: "error".into(),
        }
    }
}

/// A read-only download remote without build versions (projr `url`/`zenodo`).
#[derive(Clone, Debug)]
enum DownloadSource {
    Url(source_url::Definition),
    Zenodo(source_zenodo::Definition),
}

/// One remote that supplies raw inputs, keyed `<type>:<title>`.
#[derive(Clone, Debug)]
pub(crate) struct Target {
    provider: &'static str,
    title: String,
    /// Labels fetched from this remote.
    content: Vec<String>,
    from: BTreeMap<String, String>,
    project: Option<source_project::Definition>,
    download: Option<DownloadSource>,
    /// Whether the labels were named (a label missing at the remote is then an error).
    explicit: bool,
    settings: Settings,
}

impl Target {
    fn producer_label<'a>(&'a self, local: &'a str) -> &'a str {
        self.from.get(local).map(String::as_str).unwrap_or(local)
    }

    fn id(&self) -> String {
        format!("{}:{}", self.provider, self.title)
    }
}

fn raw_labels(config: &ProjConfig) -> Vec<String> {
    config
        .directories
        .keys()
        .filter(|label| get::is_raw(label))
        .cloned()
        .collect()
}

fn ordinary(config: &ProjConfig, provider: &str, title: &str) -> bool {
    crate::remote_registry::definition_of(config, provider, title).is_some_and(|value| {
        !matches!(
            value.get("structure").and_then(Value::as_str),
            Some("cas" | "xet")
        )
    }) && !(provider == "local"
        && config
            .remotes
            .local
            .as_ref()
            .is_some_and(|legacy| legacy.contains_key(title)))
}

/// Resolves a `build.source`-shaped value to its targets (projr
/// `.yml_build_source_get` and `.yml_build_check_source`). Precedence: the
/// per-remote entry, then the global options, then the remote's `get`, then
/// projr's defaults. Content defaults to every declared raw directory.
fn targets(config: &ProjConfig, value: &Value) -> Result<Vec<Target>> {
    let (global, entries) = crate::remote_registry::role_parse(value, "build.source", &OPTIONS)?;
    let raw = raw_labels(config);
    let mut result: Vec<Target> = Vec::new();
    for (reference, entry) in entries {
        let (provider, title) =
            crate::remote_registry::resolve(config, &reference, "build.source")?;
        let id = format!("{provider}:{title}");
        anyhow::ensure!(
            !result.iter().any(|target| target.id() == id),
            "build.source names remote {id} more than once"
        );
        let project = if provider == "project" {
            let definition =
                source_project::Definition::parse(&config.remotes.registry.project[&title])?;
            anyhow::ensure!(
                definition.is_dev(),
                "{id} requires stage: dev for producer-project sources in this version"
            );
            Some(definition)
        } else {
            None
        };
        let download = match provider {
            "url" => Some(DownloadSource::Url(source_url::Definition::parse(
                &config.remotes.registry.url[&title],
            )?)),
            "zenodo" => Some(DownloadSource::Zenodo(source_zenodo::Definition::parse(
                &config.remotes.registry.zenodo[&title],
            )?)),
            _ => None,
        };
        anyhow::ensure!(
            project.is_some() || download.is_some() || ordinary(config, provider, &title),
            "build.source names {id}, which is a CAS or Xet store; raw inputs come from ordinary local or GitHub archives"
        );
        let get = crate::remote_registry::definition_of(config, provider, &title)
            .and_then(|definition| definition.get("get"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let key = format!("build.source.{id}");
        let mut merged = get;
        for layer in [&global, &entry] {
            for (name, value) in layer {
                if !value.is_null() {
                    merged.insert(name.clone(), value.clone());
                }
            }
        }
        check_fetch(&merged, &key)?;
        let mut settings = Settings::default();
        settings.apply(&merged);
        anyhow::ensure!(
            project.is_none() || settings.version == "latest",
            "{key}.version must be latest for a producer dev source"
        );
        anyhow::ensure!(
            download.is_none() || settings.version == "latest",
            "{key}: this remote has no build versions, so version must be latest. Pin a url with sha256 or a Zenodo record with record."
        );
        let value = merged.get("content").filter(|value| !value.is_null());
        let (content, from) = if let Some(value) = value {
            let pairs = content_labels(value, &key)?;
            let labels = pairs.iter().map(|(ours, _)| ours.clone()).collect();
            (
                labels,
                pairs
                    .into_iter()
                    .filter(|(ours, theirs)| ours != theirs)
                    .collect(),
            )
        } else {
            (raw.clone(), BTreeMap::new())
        };
        for label in &content {
            anyhow::ensure!(
                raw.contains(label),
                "{key}.content must name declared raw directories; {label} is not one"
            );
        }
        anyhow::ensure!(
            download.is_none() || from.is_empty(),
            "{key}.content: a {provider} remote has no labels to map; list our labels only"
        );
        result.push(Target {
            provider,
            title,
            content,
            explicit: value.is_some(),
            from,
            project,
            download,
            settings,
        });
    }
    Ok(result)
}

/// The remotes selected under `build.source`, validated without any transport.
pub(crate) fn configured(config: &ProjConfig) -> Result<Vec<Target>> {
    match &config.build.source {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(value) => targets(config, value),
    }
}

/// projr's fetch record, `.projr/source/<label>.json` (Git-ignored).
#[derive(Default)]
struct Record {
    source_id: Option<String>,
    /// Only a previous fetch can establish a change in producer label or scope.
    selection_changed: bool,
    remote: Option<String>,
    version: Option<String>,
    identity: Option<String>,
    files: Option<Files>,
    history: Map<String, Value>,
}

fn record_path(root: &Utf8Path, label: &str) -> Utf8PathBuf {
    root.join(".projr/source").join(format!("{label}.json"))
}

/// projr's .source_location hashes the resolved path relative to the checkout
/// when possible. digest skips the R v2 header for this one-element string.
fn source_location(root: &Utf8Path, directory: &Utf8Path) -> Result<String> {
    let root = crate::path_safety::resolve_path(root.as_std_path(), false)?;
    let path = crate::path_safety::resolve_path(directory.as_std_path(), true)?;
    let path = path.strip_prefix(&root).unwrap_or(&path);
    let path = Utf8Path::from_path(path).context("Non-UTF-8 source location")?;
    let name = crate::path_safety::tool_path_text(path)?;
    #[cfg(windows)]
    let name = name.replace('\\', "/");
    // STRSXP, length one, CHARSXP with the ASCII or UTF-8 encoding flag.
    let flags = if name.is_ascii() { 0x40009 } else { 0x8009 };
    let mut bytes = Vec::with_capacity(16 + name.len());
    for word in [16, 1, flags, i32::try_from(name.len())?] {
        bytes.extend_from_slice(&word.to_be_bytes());
    }
    bytes.extend_from_slice(name.as_bytes());
    Ok(crate::manifest_store::sha256_hex(&bytes))
}

/// Reads a fetch record written by projr or projcli. A malformed record is an
/// error rather than a silently missing baseline.
fn read_record(
    root: &Utf8Path,
    config: &crate::yml::ValidatedConfig,
    label: &str,
    producer: &str,
) -> Result<Record> {
    let path = record_path(root, label);
    if !crate::yml::configuration_entry_exists(&path)? {
        return Ok(Record::default());
    }
    let text = crate::fs_utils::read_managed_text(&path)?;
    let value: Value =
        serde_json::from_str(&text).with_context(|| format!("Invalid fetch record {path}"))?;
    let invalid = || format!("Invalid fetch record {path}");
    if !value["location"].is_null() {
        let saved = value["location"].as_str().with_context(invalid)?;
        if saved != source_location(root, &config.get_path(root, label)?)? {
            return Ok(Record::default());
        }
    }
    let mut history = match &value["history"] {
        Value::Object(entries) => entries.clone(),
        Value::Null => Map::new(),
        Value::Array(items) if items.is_empty() => Map::new(),
        _ => anyhow::bail!(invalid()),
    };
    for origin in history.values() {
        anyhow::ensure!(origin.is_object(), invalid());
        if !origin["hash"].is_null() {
            anyhow::ensure!(origin["unknown"].is_null(), invalid());
            let hash = origin["hash"].as_str().with_context(invalid)?;
            crate::manifest::digest_format(hash).with_context(invalid)?;
        }
    }
    // Legacy records can identify kept files without a prior fetch hash.
    let kept = match &value["kept"] {
        Value::Null => &[][..],
        Value::String(_) => std::slice::from_ref(&value["kept"]),
        Value::Array(items) => items.as_slice(),
        _ => anyhow::bail!(invalid()),
    };
    for name in kept {
        history
            .entry(name.as_str().with_context(invalid)?)
            .or_insert_with(|| serde_json::json!({"unknown": true}));
    }
    let files = match value.get("files") {
        None | Some(Value::Null) => None,
        // jsonlite writes an empty named list as [].
        Some(Value::Array(items)) if items.is_empty() => Some(Vec::new()),
        Some(Value::Object(map)) => {
            let mut files = Vec::new();
            for (name, hash) in map {
                let hash = hash.as_str().with_context(invalid)?;
                crate::manifest::digest_format(hash).with_context(invalid)?;
                files.push((name.clone(), hash.to_owned()));
            }
            files.sort();
            Some(files)
        }
        Some(_) => anyhow::bail!(invalid()),
    };
    let from = match value.get("from") {
        Some(Value::String(from)) => from.as_str(),
        None | Some(Value::Null) => label,
        Some(_) => anyhow::bail!(invalid()),
    };
    let optional_string = |field: &str| match &value[field] {
        Value::String(text) => Ok(Some(text.clone())),
        Value::Null => Ok(None),
        _ => anyhow::bail!(invalid()),
    };
    Ok(Record {
        source_id: optional_string("source_id")?,
        selection_changed: from != producer
            || !value["selection"].is_null()
            || !value["receiver"].is_null(),
        remote: value
            .get("remote")
            .and_then(Value::as_str)
            .map(str::to_owned),
        version: optional_string("version")?,
        identity: optional_string("identity")?,
        files,
        history,
    })
}

/// Serializes a fetch record without touching the active baseline.
fn record_bytes(plan: &LabelPlan) -> Result<Vec<u8>> {
    let files: Map<String, Value> = plan
        .files
        .iter()
        .flatten()
        .map(|(name, hash)| (name.clone(), Value::String(hash.clone())))
        .collect();
    let mut record = serde_json::json!({
        "label": plan.label,
        "location": plan.location,
        "history": plan.history,
        "remote": plan.remote,
        "version": plan.version,
        "snapshot": plan.snapshot,
        "fetched": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "kept": if plan.kept.is_empty() { Value::Null } else { serde_json::to_value(&plan.kept)? },
        "files": files,
    });
    if let Some(source_id) = &plan.source_id {
        record["source_id"] = Value::String(source_id.clone());
    }
    if let Some(from) = &plan.from {
        record["from"] = Value::String(from.clone());
    }
    let mut bytes = serde_json::to_vec_pretty(&record)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// What a label's fetch does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    /// `if-empty` with local files: left alone.
    Present,
    /// The pin and local files match. Zenodo still reads record metadata.
    Pinned,
    /// Already matches the remote.
    Current,
    /// Files are written or removed.
    Update,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Pinned => "pinned",
            Self::Current => "current",
            Self::Update => "update",
        }
    }
}

/// One planned label and the evidence saved on a successful fetch.
struct LabelPlan {
    source_id: Option<String>,
    label: String,
    from: Option<String>,
    remote: String,
    path: Utf8PathBuf,
    version: Option<String>,
    previous: Option<String>,
    status: Status,
    snapshot: Option<String>,
    /// The remote's files (for the record).
    files: Option<Files>,
    /// For updates, every local file when planned. Installation fails if they change.
    local: Files,
    write: Vec<String>,
    delete: Vec<String>,
    kept: Vec<String>,
    history: Map<String, Value>,
    location: String,
    staging: Option<Utf8PathBuf>,
}

/// A checked fetch plan. Its private workspace holds the verified downloads
/// until [`install`] applies them.
pub(crate) struct Plan {
    labels: Vec<LabelPlan>,
    workspace: Option<tempfile::TempDir>,
}

/// Resolved input root and the files a build fetch will change under it.
pub(crate) struct SourcePaths<'a> {
    pub(crate) root: std::path::PathBuf,
    plan: &'a LabelPlan,
}

impl SourcePaths<'_> {
    /// Planned replacements and removals after applying the conflict policy.
    pub(crate) fn changes(&self) -> impl Iterator<Item = std::path::PathBuf> {
        self.plan
            .write
            .iter()
            .chain(&self.plan.delete)
            .map(|name| self.root.join(name))
    }
}

impl Plan {
    /// Physical input directories selected for this fetch, including verified no-ops.
    pub(crate) fn destinations(&self) -> impl Iterator<Item = &Utf8PathBuf> {
        self.labels.iter().map(|label| &label.path)
    }

    /// Resolve each root once for managed and native artifact recovery.
    pub(crate) fn recovery_inputs(&self) -> Result<Vec<SourcePaths<'_>>> {
        self.labels
            .iter()
            .map(|plan| {
                Ok(SourcePaths {
                    root: crate::path_safety::resolve_path(plan.path.as_std_path(), true)?,
                    plan,
                })
            })
            .collect()
    }

    /// A plan that fetches nothing.
    pub(crate) fn empty() -> Self {
        Self {
            labels: Vec::new(),
            workspace: None,
        }
    }
}

/// Local edits that a fetch would overwrite or delete, under `conflict: error`.
#[derive(Debug)]
pub struct Conflict(String);

impl std::fmt::Display for Conflict {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Conflict {}

fn versions_of(source: &get::Source, label: Option<&str>) -> Result<Vec<String>> {
    let mut versions: Vec<String> = if crate::manifest_store::ready(&source.store)? {
        crate::manifest_store::read_index(&source.store, label)?
            .into_iter()
            .map(|entry| entry.version)
            .collect()
    } else {
        crate::manifest::read(&source.csv)?
            .into_iter()
            .filter(|row| label.is_none_or(|label| row.label == label))
            .map(|row| row.version)
            .collect()
    };
    versions.sort_by_key(|version| get::version_key(version));
    versions.dedup();
    Ok(versions)
}

/// The newest completed version within a requested major (`x`), minor (`x.y`)
/// or exact (`x.y.z`) version (projr `.source_version_match`).
fn version_match(source: &get::Source, requested: &str, id: &str) -> Result<String> {
    let prefix = get::version_key(requested);
    versions_of(source, None)?
        .into_iter()
        .rfind(|version| {
            let parts = get::version_key(version);
            if prefix.len() == 3 {
                parts == prefix
            } else {
                parts.len() >= prefix.len() && parts[..prefix.len()] == prefix[..]
            }
        })
        .with_context(|| {
            format!("build.source: {id} has no completed build matching version {requested}.")
        })
}

/// The label's state at `version`: its own row, or the newest earlier row when
/// that build did not resend an unchanged label (projr `.source_label_version`).
fn label_version(source: &get::Source, label: &str, version: &str) -> Result<Option<String>> {
    let limit = get::version_key(version);
    Ok(versions_of(source, Some(label))?
        .into_iter()
        .rfind(|candidate| get::version_key(candidate) <= limit))
}

struct Planning<'a> {
    credentials: ReadCredentials<'a>,
    root: &'a Utf8Path,
    config: &'a crate::yml::ValidatedConfig,
    profile: Option<&'a str>,
    workspace: &'a Utf8Path,
    destinations: &'a [Utf8PathBuf],
    present: std::collections::HashSet<&'a str>,
}

// Only the digest of the resolved, credential-free fields enters the fetch record.
fn source_id(parts: impl Serialize) -> Result<String> {
    Ok(crate::manifest_store::sha256_hex(&serde_json::to_vec(
        &parts,
    )?))
}

fn archive_id(archive: &get::Archive, environment: &RunEnvironment) -> Result<String> {
    match archive {
        get::Archive::Local {
            base,
            archive,
            append,
        } => {
            let path = crate::path_safety::resolve_path(base.as_std_path(), false)?;
            source_id(("local", path, archive, append))
        }
        get::Archive::Github(target) => source_id((
            "github",
            get::github_api(environment),
            &target.repository,
            &target.tag,
            &target.prefix,
            target.append,
            target.archive,
        )),
    }
}

impl Record {
    fn matches_pin(&self, id: &str, version: &str, source_id: &str) -> bool {
        self.source_id.as_deref() == Some(source_id)
            && self.remote.as_deref() == Some(id)
            && !self.selection_changed
            && self.version.as_deref() == Some(version)
    }
}

fn plan_remote(
    context: &Planning<'_>,
    target: &Target,
    local_archive: Option<get::Archive>,
    plans: &mut Vec<LabelPlan>,
    conflicts: &mut Vec<String>,
) -> Result<()> {
    let id = target.id();
    let settings = &target.settings;
    let bare = |label: &str, status: Status| -> Result<LabelPlan> {
        let path = context.config.get_path(context.root, label)?;
        Ok(LabelPlan {
            source_id: None,
            label: label.to_owned(),
            from: target.from.get(label).cloned(),
            remote: id.clone(),
            location: source_location(context.root, &path)?,
            path,
            version: None,
            previous: None,
            status,
            snapshot: None,
            files: None,
            local: Vec::new(),
            write: Vec::new(),
            delete: Vec::new(),
            kept: Vec::new(),
            history: Map::new(),
            staging: None,
        })
    };
    if target.project.is_some() {
        anyhow::ensure!(
            matches!(context.credentials, ReadCredentials::Registered(_)),
            "An automatic fetch from a newly cloned project cannot read a local producer"
        );
        anyhow::ensure!(
            settings.version == "latest",
            "A producer dev source only supports version latest"
        );
    }
    if settings.cue == "if-empty"
        && target
            .content
            .iter()
            .all(|label| context.present.contains(label.as_str()))
    {
        for label in &target.content {
            plans.push(bare(label, Status::Present)?);
        }
        return Ok(());
    }
    if let Some(definition) = &target.project {
        let root = source_project::root(context.root, definition, context.destinations)?;
        let producer = Producer::open(root, definition)?;
        let version = producer.version();
        let mut directories = Vec::new();
        for label in &target.content {
            if context.present.contains(label.as_str()) {
                plans.push(bare(label, Status::Present)?);
                continue;
            }
            let from = target.producer_label(label);
            let directory = producer.directory(from)?.with_context(|| {
                format!("{id} has no dev build of {from}. Run a preview in the producer first.")
            })?;
            let plan = plan_label(
                context,
                target,
                label,
                &version,
                None,
                Payload::Producer(&directory),
            )?;
            if let Some(conflict) = plan.1 {
                conflicts.push(conflict);
            }
            plans.push(plan.0);
            directories.push(directory);
        }
        for directory in &directories {
            source_project::require_directory(directory)?;
        }
        return producer.finish();
    }
    let pinned = |version: &str,
                  source_id: &str,
                  download: Option<(&[source_url::RemoteFile], bool)>,
                  plans: &mut Vec<LabelPlan>|
     -> Result<bool> {
        if settings.cue != "if-change" {
            return Ok(false);
        }
        let mut matched = Vec::new();
        for label in &target.content {
            let record = read_record(
                context.root,
                context.config,
                label,
                target.producer_label(label),
            )?;
            if !record.matches_pin(&id, version, source_id) {
                return Ok(false);
            }
            let mut plan = bare(label, Status::Pinned)?;
            let Some(files) = &record.files else {
                return Ok(false);
            };
            let same = match download {
                Some((selected, extract)) => {
                    same_selection(&plan.path, label, files, selected, extract)?
                }
                None => get::hash_dir_like(&plan.path, label, files)? == *files,
            };
            if !same {
                return Ok(false);
            }
            plan.version = Some(version.to_owned());
            matched.push(plan);
        }
        plans.extend(matched);
        Ok(true)
    };
    if let Some(source) = &target.download {
        anyhow::ensure!(
            settings.version == "latest",
            "{id} has no build versions, so version must be latest. Pin a url with sha256 or a Zenodo record with record."
        );
        // Zenodo metadata names the record (and so the version) before any file download.
        let (version, reusable, source_id, selected, extract, hint) = match source {
            DownloadSource::Url(definition) => {
                let file = definition.file();
                (
                    definition.version(),
                    definition.pinned(),
                    source_id((
                        "url",
                        definition.location(),
                        &file.path,
                        definition.extracts(),
                    ))?,
                    vec![file],
                    definition.extracts(),
                    "Set sha256 on the remote to verify it.",
                )
            }
            DownloadSource::Zenodo(definition) => {
                let resolved = source_zenodo::resolve(&id, definition, context.credentials)?;
                let names: Vec<_> = resolved.files.iter().map(|file| &file.path).collect();
                (
                    resolved.version,
                    !resolved.mutable,
                    source_id(("zenodo", &resolved.api, names, definition.extract()))?,
                    resolved.files,
                    definition.extract(),
                    "Zenodo published no checksum for it.",
                )
            }
        };
        if reusable && pinned(&version, &source_id, Some((&selected, extract)), plans)? {
            return Ok(());
        }
        // One download serves every selected label (projr `.source_plan_download`).
        let download = source_url::fetch_files(&id, &selected, extract, context.workspace, hint)?;
        for label in &target.content {
            let plan = plan_label(
                context,
                target,
                label,
                &version,
                Some(&source_id),
                Payload::Download(download.directory()),
            )?;
            if let Some(conflict) = plan.1 {
                conflicts.push(conflict);
            }
            plans.push(plan.0);
        }
        return Ok(());
    }
    // An extra label selected on the CLI can collide with a configured mapping.
    let mut producer_labels = target
        .content
        .iter()
        .map(|label| target.producer_label(label).to_owned())
        .collect::<Vec<_>>();
    producer_labels.sort();
    producer_labels.dedup();
    get::check_labels(&producer_labels)?;
    let archive = match local_archive {
        Some(archive) => archive,
        None => get::source_archive(
            context.root,
            target.provider,
            &target.title,
            context.profile,
            context.credentials,
            false,
        )?
        .context("Missing source destination")?,
    };
    let environment = context.credentials.environment();
    let source_id = archive_id(&archive, environment)?;
    let requested = &settings.version;
    let pin = exact_pin(requested);
    if pin.is_some() && pinned(&get::v_add(requested), &source_id, None, plans)? {
        return Ok(());
    }
    let transfer = get::Transfer {
        workspace: context.workspace,
    };
    let (store, latest) = archive
        .read(&target.title, pin, &transfer, environment)?
        .with_context(|| format!("build.source: {id} has not published a manifest."))?;
    let version = if requested == "latest" {
        latest
    } else {
        version_match(&store, requested, &id)?
    };
    for label in &target.content {
        let from = target.producer_label(label);
        let Some(at) = label_version(&store, from, &version)? else {
            let message = format!("{id} has no {from} in build {version}.");
            anyhow::ensure!(!target.explicit, "build.source: {message}");
            eprintln!("Skipping {label}: {message}");
            continue;
        };
        if at != version {
            eprintln!("{id} last published {from} in {at}; using it for build {version}.");
        }
        let plan = plan_label(
            context,
            target,
            label,
            &version,
            Some(&source_id),
            Payload::Archive(&store, &at),
        )?;
        if let Some(conflict) = plan.1 {
            conflicts.push(conflict);
        }
        plans.push(plan.0);
    }
    Ok(())
}

/// A saved name may have been an extracted member rather than the download.
fn same_selection(
    path: &Utf8Path,
    label: &str,
    files: &Files,
    selected: &[source_url::RemoteFile],
    extract: bool,
) -> Result<bool> {
    use source_url::Checksum;
    let extracts = |file: &source_url::RemoteFile| extract && source_url::is_zip(&file.path);
    let tagged = files.iter().any(|(_, hash)| hash.contains(':'));
    // Member names cannot prove ZIP identity. Keep the old heuristic only for bare MD5.
    let has_zip = selected.iter().any(extracts);
    if (has_zip && tagged)
        || (!has_zip && files.len() != selected.len())
        || get::hash_dir_like(path, label, files)? != *files
    {
        return Ok(false);
    }
    for file in selected {
        let found = files.binary_search_by(|(name, _)| name.as_str().cmp(file.path.as_str()));
        if extracts(file) {
            if found.is_ok() {
                return Ok(false);
            }
            continue;
        }
        let Ok(at) = found else { return Ok(false) };
        let checksum = match &file.checksum {
            Some(Checksum::Sha256(hash)) => format!("sha256:{hash}"),
            Some(Checksum::Md5(hash)) => hash.clone(),
            None if tagged => return Ok(false),
            None => continue,
        };
        if !crate::manifest::matches_record(&path.join(&file.path), &files[at].1, &checksum)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Verified source of a label's files.
enum Payload<'a> {
    /// The label's snapshot can predate the selected build.
    Archive(&'a get::Source, &'a str),
    Producer(&'a Utf8Path),
    /// A private tree downloaded from a url or Zenodo remote.
    Download(&'a Utf8Path),
}

fn plan_label(
    context: &Planning<'_>,
    target: &Target,
    label: &str,
    version: &str,
    source_id: Option<&str>,
    payload: Payload<'_>,
) -> Result<(LabelPlan, Option<String>)> {
    let settings = &target.settings;
    let id = target.id();
    let path = context.config.get_path(context.root, label)?;
    let from = target.producer_label(label);
    let record = read_record(context.root, context.config, label, from)?;
    let mut plan = LabelPlan {
        source_id: source_id.map(str::to_owned),
        label: label.to_owned(),
        from: target.from.get(label).cloned(),
        remote: id.clone(),
        location: source_location(context.root, &path)?,
        path,
        version: Some(version.to_owned()),
        previous: record.version.clone(),
        status: Status::Current,
        snapshot: None,
        files: None,
        local: Vec::new(),
        write: Vec::new(),
        delete: Vec::new(),
        kept: Vec::new(),
        history: Map::new(),
        staging: None,
    };
    if settings.cue == "if-empty" {
        plan.local = get::hash_dir(&plan.path, label)?;
    }
    if !plan.local.is_empty() {
        plan.status = Status::Present;
        plan.version = None;
        plan.previous = None;
        return Ok((plan, None));
    }
    let (snapshot_id, expected) = match payload {
        Payload::Archive(store, at) => {
            let snapshot = get::snapshot(&store.store, &store.csv, from, at)?
                .with_context(|| format!("{id} has no {from} snapshot at {at}."))?;
            (snapshot.id, snapshot.files)
        }
        Payload::Producer(directory) | Payload::Download(directory) => {
            let files = crate::manifest::inventory_required(directory, false)?;
            (Some(get::snapshot_id(&files)), Some(files))
        }
    };
    let formats = expected.as_deref().unwrap_or_default();
    plan.local = get::hash_dir_like(&plan.path, label, formats)?;
    let local = &plan.local;
    plan.snapshot = snapshot_id;
    let staging = context.workspace.join("files").join(label);
    let mut downloaded = false;
    let download = |downloaded: &mut bool| -> Result<()> {
        if !*downloaded {
            fs::create_dir_all(context.workspace.join("files"))?;
            match payload {
                Payload::Archive(store, at) => {
                    get::install(
                        get::Install {
                            sources: std::slice::from_ref(store),
                            labels: &[from.to_owned()],
                            paths: std::slice::from_ref(&staging),
                            version: at,
                            overwrite: true,
                            option: "--conflict remote",
                        },
                        &get::Transfer {
                            workspace: context.workspace,
                        },
                    )?;
                }
                Payload::Download(directory) => {
                    anyhow::ensure!(
                        get::copy_verified(
                            directory,
                            &staging,
                            label,
                            expected
                                .as_ref()
                                .context("Missing observed download inventory")?,
                        )?,
                        "Downloaded files changed while staging {label}"
                    );
                }
                Payload::Producer(directory) => {
                    source_project::stage(
                        directory,
                        &staging,
                        from,
                        expected
                            .as_ref()
                            .context("Missing observed producer inventory")?,
                    )?;
                }
            }
            *downloaded = true;
        }
        Ok(())
    };
    // A dev source observes physical files even when manifest inspection was requested.
    let remote = match (&expected, settings.inspect.as_str(), &payload) {
        (Some(files), "manifest", _)
        | (Some(files), _, Payload::Producer(_) | Payload::Download(_)) => files.clone(),
        _ => {
            download(&mut downloaded)?;
            get::hash_dir_like(&staging, from, formats)?
        }
    };
    plan.files = Some(remote.clone());
    let remote_map: BTreeMap<&str, &str> = remote
        .iter()
        .map(|(name, hash)| (name.as_str(), hash.as_str()))
        .collect();
    let local_map: BTreeMap<&str, &str> = local
        .iter()
        .map(|(name, hash)| (name.as_str(), hash.as_str()))
        .collect();
    let changed: Vec<String> = remote
        .iter()
        .filter(|(name, hash)| local_map.get(name.as_str()) != Some(&hash.as_str()))
        .map(|(name, _)| name.clone())
        .collect();
    let mut write: Vec<String> = if settings.strategy == "download-missing" {
        remote
            .iter()
            .filter(|(name, _)| !local_map.contains_key(name.as_str()))
            .map(|(name, _)| name.clone())
            .collect()
    } else {
        changed
    };
    // sync-purge behaves as sync-diff: the resulting files are the same (projr).
    let mut delete: Vec<String> =
        if !record.selection_changed && settings.strategy.starts_with("sync-") {
            local
                .iter()
                .filter(|(name, _)| !remote_map.contains_key(name.as_str()))
                .map(|(name, _)| name.clone())
                .collect()
        } else {
            Vec::new()
        };
    let touched: Vec<&String> = write
        .iter()
        .filter(|name| local_map.contains_key(name.as_str()))
        .chain(delete.iter())
        .collect();
    // The requested inventory establishes a pin. Only the last actual fetch
    // establishes ownership of bytes retained across a sync.
    let requested: BTreeMap<&str, &str> = record
        .files
        .iter()
        .flatten()
        .map(|(name, hash)| (name.as_str(), hash.as_str()))
        .collect();
    let mut edited = Vec::new();
    for name in touched {
        let previous = match record.history.get(name) {
            Some(origin) => origin["hash"].as_str(),
            None => requested.get(name.as_str()).copied(),
        };
        if let Some(previous) = previous
            && crate::manifest::matches_record(
                &plan.path.join(name),
                local_map[name.as_str()],
                previous,
            )?
        {
            continue;
        }
        edited.push(name.clone());
    }
    let mut conflict = None;
    if !edited.is_empty() {
        match settings.conflict.as_str() {
            "error" => {
                let more = if edited.len() > 5 {
                    format!(" and {} more", edited.len() - 5)
                } else {
                    String::new()
                };
                conflict = Some(format!(
                    "{label} ({id}): local changes would be overwritten or deleted: {}{more}.",
                    edited
                        .iter()
                        .take(5)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            "local" => {
                write.retain(|name| !edited.contains(name));
                delete.retain(|name| !edited.contains(name));
                plan.kept = edited;
            }
            _ => {}
        }
    }
    plan.status = if write.is_empty() && delete.is_empty() {
        Status::Current
    } else {
        Status::Update
    };
    if !write.is_empty() && conflict.is_none() {
        download(&mut downloaded)?;
        plan.staging = Some(staging);
    }
    let replaced: std::collections::BTreeSet<_> = write.iter().chain(&delete).collect();
    // Compare projcli addresses separately from projr producer identities.
    let same_origin = !record.selection_changed
        && record.remote.as_ref() == Some(&plan.remote)
        && record.version == plan.version
        && record.source_id == plan.source_id
        && record.identity.is_none();
    for (name, local_hash) in local {
        if replaced.contains(name) {
            continue;
        }
        let origin = if let Some(origin) = record.history.get(name) {
            origin.clone()
        } else if let Some(hash) = requested.get(name.as_str()) {
            if same_origin && local_hash == *hash && remote_map.get(name.as_str()) == Some(hash) {
                continue;
            }
            serde_json::json!({
                "hash": hash, "remote": record.remote, "version": record.version,
                "identity": record.identity, "source_id": record.source_id
            })
        } else if remote_map.contains_key(name.as_str()) {
            serde_json::json!({"unknown": true})
        } else {
            continue;
        };
        plan.history.insert(name.clone(), origin);
    }
    plan.write = write;
    plan.delete = delete;
    Ok((plan, conflict))
}

/// Plans a fetch for `targets` (projr `.source_plan`): checks every selected
/// label and downloads what is needed into a private workspace, verified
/// against the remote's build snapshot. Nothing local changes. Labels supplied
/// by two remotes, or overlapping directories, are errors; so are local edits
/// under `conflict: error` (a [`Conflict`]). The caller supplies the credential
/// policy for its own project or the automatic fetch of a newly cloned producer.
/// Builds include managed output and staging paths in archive protection.
pub(crate) fn plan(
    root: &Utf8Path,
    config: &crate::yml::ValidatedConfig,
    profile: Option<&str>,
    targets: &[Target],
    managed_outputs: impl IntoIterator<Item = Utf8PathBuf>,
    credentials: ReadCredentials<'_>,
) -> Result<Plan> {
    let targets: Vec<&Target> = targets
        .iter()
        .filter(|target| {
            target.settings.cue != "never"
                && (target.project.is_none() || !target.content.is_empty())
        })
        .collect();
    if targets.is_empty() {
        return Ok(Plan::empty());
    }
    eprintln!("Checking raw-input sources");
    let mut labels: Vec<&String> = Vec::new();
    for target in &targets {
        for label in &target.content {
            anyhow::ensure!(
                target.project.is_none() || get::is_raw(label),
                "A producer dev source can only fetch to a declared raw directory: {label}"
            );
            anyhow::ensure!(
                !labels.contains(&label),
                "build.source selects {label} from more than one remote."
            );
            labels.push(label);
        }
    }
    let owned: Vec<String> = labels.iter().map(|label| (*label).clone()).collect();
    get::check_labels(&owned)?;
    let paths = owned
        .iter()
        .map(|label| config.get_path(root, label))
        .collect::<Result<Vec<_>>>()?;
    get::check_destinations(Some(root), &paths, &[])
        .context("build.source selects overlapping or protected directories")?;
    // A download under a destination would count as local data on the next cue check.
    let check = crate::path_safety::temporary_directory_check()?;
    for path in &paths {
        check(path)?;
    }
    let (guard, workspace) = get::workspace()?;
    let mut context = Planning {
        credentials,
        root,
        config,
        profile,
        workspace: &workspace,
        destinations: &paths,
        present: Default::default(),
    };
    // A skipped fetch may lack a template value, such as an unrecorded UUID.
    for target in &targets {
        if target.settings.cue == "if-empty" {
            for label in &target.content {
                if !get::hash_dir(&config.get_path(root, label)?, label)?.is_empty() {
                    context.present.insert(label.as_str());
                }
            }
        }
    }
    let fetch = context.present.len() != labels.len();
    // A different label can overwrite an archive even when its own fetch is skipped.
    // Even with all labels present a build can clear outputs or replace its stage.
    let mut writes: Vec<_> = managed_outputs.into_iter().collect();
    if fetch {
        writes.extend_from_slice(&paths);
    }
    let mut bases = Vec::new();
    let mut local_archives = Vec::new();
    for target in &targets {
        let local = if !writes.is_empty() && target.provider == "local" {
            get::source_archive(
                root,
                target.provider,
                &target.title,
                profile,
                credentials,
                !fetch,
            )?
        } else {
            None
        };
        if let Some(get::Archive::Local {
            base,
            archive,
            append,
        }) = &local
        {
            // A skipped fetch bypasses the manifest reader's no-link check.
            crate::path_safety::resolve_path(base.as_std_path(), true).with_context(|| {
                format!("Cannot verify build.source archive path {base} is free of symlinks")
            })?;
            for label in &target.content {
                get::check_archive_label(
                    base,
                    target.producer_label(label),
                    *archive,
                    *append,
                    None,
                    &writes,
                )?;
                if !append {
                    break;
                }
            }
            bases.push(base.clone());
        }
        local_archives.push(local);
    }
    if !bases.is_empty() {
        get::check_destinations(None, &writes, &bases)
            .context("build.source destinations must not overlap local archives")?;
    }
    let mut plans = Vec::new();
    let mut conflicts = Vec::new();
    for (target, archive) in targets.iter().zip(local_archives) {
        plan_remote(&context, target, archive, &mut plans, &mut conflicts)?;
    }
    let installs = plans
        .iter()
        .filter(|label| label.status == Status::Update)
        .map(|label| label.path.clone())
        .collect::<Vec<_>>();
    if !installs.is_empty() {
        for definition in targets.iter().filter_map(|target| target.project.as_ref()) {
            source_project::protect(root, definition, &installs)?;
        }
    }
    if !conflicts.is_empty() {
        return Err(Conflict(format!(
            "{}\nRun proj source to choose, or set conflict: local to keep these files or conflict: remote to replace them.",
            conflicts.join("\n")
        ))
        .into());
    }
    Ok(Plan {
        labels: plans,
        workspace: Some(guard),
    })
}

/// One label's fetch outcome.
#[derive(Debug, Serialize)]
pub struct LabelOutcome {
    /// Producer directory label when mapped from a differently named local label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Directory label.
    pub label: String,
    /// The remote, `<type>:<title>`.
    pub remote: String,
    /// The build the files come from; None when the label was left alone.
    pub version: Option<String>,
    /// `present`, `pinned`, `current` or `update`.
    pub status: &'static str,
    /// Files written.
    pub written: usize,
    /// Files removed.
    pub removed: usize,
    /// Changed local files kept under `conflict: local`.
    pub kept: usize,
}

/// Prepare the records as the last destination in the same install as the
/// data. A failed rename here can still restore every earlier label.
fn stage_records(root: &Utf8Path, plan: &Plan, index: usize) -> Result<Option<get::Stage>> {
    let mut records = plan
        .labels
        .iter()
        .filter(|label| matches!(label.status, Status::Current | Status::Update))
        .peekable();
    if records.peek().is_none() {
        return Ok(None);
    }
    let directory = root.join(".projr/source");
    let existing = get::hash_dir(&directory, "source")?;
    let mut stage = get::Stage::beside(&directory, index, existing)?;
    let new = stage.new_dir()?;
    fs::create_dir(&new)?;
    for label in records {
        let name = format!("{}.json", label.label);
        let path = directory.join(&name);
        let staged = new.join(&name);
        fs::write(&staged, record_bytes(label)?)?;
        if crate::yml::configuration_entry_exists(&path)? {
            // A rename alone can bypass write restrictions on the old file.
            crate::path_safety::resolve_path(path.as_std_path(), true)?;
            let metadata = fs::symlink_metadata(&path)?;
            anyhow::ensure!(
                metadata.is_file(),
                "Expected a regular fetch record: {path}"
            );
            fs::File::options()
                .write(true)
                .open(&path)
                .with_context(|| format!("Cannot write fetch record {path}"))?;
            fs::set_permissions(&staged, metadata.permissions())?;
        }
        stage.write.push(name);
    }
    Ok(Some(stage))
}

/// Applies a checked plan (projr `.source_install`): every changed label's new
/// or changed files are copied from the verified download to a stage beside its
/// directory and checked again, then every label's writes and deletions are
/// applied file by file; unchanged files are not touched. A directory that
/// changed since planning stops the fetch before anything changes, and a failure
/// part-way undoes the earlier changes, including the fetch records for current
/// and updated labels. Consume the plan so private downloads are removed
/// before hooks or Git staging. Cleanup errors leave installed inputs in place.
pub(crate) fn install(root: &Utf8Path, plan: Plan) -> Result<Vec<LabelOutcome>> {
    let mut stages = Vec::new();
    let mut labels: Vec<String> = plan.labels.iter().map(|p| p.label.clone()).collect();
    let mut paths: Vec<Utf8PathBuf> = plan.labels.iter().map(|p| p.path.clone()).collect();
    for (index, label) in plan.labels.iter().enumerate() {
        if label.status == Status::Current {
            anyhow::ensure!(
                get::hash_dir_like(&label.path, &label.label, &label.local)? == label.local,
                "{} changed while fetching; nothing was replaced",
                label.path
            );
        }
        if label.status != Status::Update {
            continue;
        }
        let mut stage = get::Stage::beside(&label.path, index, label.local.clone())?;
        let new = stage.new_dir()?;
        fs::create_dir(&new)?;
        let remote: BTreeMap<&str, &str> = label
            .files
            .iter()
            .flatten()
            .map(|(name, hash)| (name.as_str(), hash.as_str()))
            .collect();
        let mut expected = Files::new();
        for name in &label.write {
            let staging = label
                .staging
                .as_ref()
                .context("Missing verified download")?;
            let target = new.join(name);
            fs::create_dir_all(target.parent().context("Invalid file path")?)?;
            fs::copy(staging.join(name), &target)
                .with_context(|| format!("Cannot stage {name}"))?;
            expected.push((name.clone(), remote[name.as_str()].to_owned()));
        }
        expected.sort();
        anyhow::ensure!(
            get::hash_dir_like(&new, &label.label, &expected)? == expected,
            "Staged {} does not match the planned files; nothing was replaced",
            label.label
        );
        stage.write = label.write.clone();
        stage.delete = label.delete.clone();
        stages.push(stage);
    }
    if let Some(stage) = stage_records(root, &plan, labels.len())? {
        labels.push("source".into());
        paths.push(root.join(".projr/source"));
        stages.push(stage);
    }
    get::commit(stages, &labels, &paths)?;
    let mut outcomes = Vec::new();
    for label in &plan.labels {
        if label.status == Status::Update {
            eprintln!(
                "Updated {} from {}: {} -> {} ({} written, {} removed{}).",
                label.label,
                label.remote,
                label.previous.as_deref().unwrap_or("none"),
                label.version.as_deref().unwrap_or("unknown"),
                label.write.len(),
                label.delete.len(),
                if label.kept.is_empty() {
                    String::new()
                } else {
                    format!(", {} local kept", label.kept.len())
                }
            );
        }
        outcomes.push(LabelOutcome {
            from: label.from.clone(),
            label: label.label.clone(),
            remote: label.remote.clone(),
            version: label.version.clone(),
            status: label.status.name(),
            written: label.write.len(),
            removed: label.delete.len(),
            kept: label.kept.len(),
        });
    }
    if let Some(workspace) = plan.workspace {
        let path = workspace.path().to_owned();
        workspace.close().with_context(|| {
            format!(
                "Source installation finished but could not remove private downloads at {}",
                path.display()
            )
        })?;
    }
    Ok(outcomes)
}

/// `proj source` arguments (projr `projr_source`).
#[derive(Default)]
pub struct SourceRequest {
    /// Labels to fetch; empty uses each source's selection.
    pub labels: Vec<String>,
    /// A registered remote, `title` or `<type>:<title>`.
    pub remote: Option<String>,
    /// `latest`, `x`, `x.y`, `x.y.z` or `current`.
    pub version: Option<String>,
    /// Overrides the configured cue; default `if-change`.
    pub cue: Option<String>,
    /// Overrides the configured strategy.
    pub strategy: Option<String>,
    /// Overrides the configured inspect setting.
    pub inspect: Option<String>,
    /// Overrides the configured conflict policy; when absent, a terminal asks.
    pub conflict: Option<String>,
    /// Explicit active profiles.
    pub profile: Option<String>,
}

/// The result of `proj source`.
#[derive(Debug, Serialize)]
pub struct SourceOutcome {
    /// Each selected label.
    pub labels: Vec<LabelOutcome>,
}

/// Loads the project configuration for source and restore-style commands,
/// ignoring upload selection (it never limits sources).
fn load(
    root: &Utf8Path,
    profile: Option<&str>,
) -> Result<(Vec<String>, ProjConfig, crate::yml::ValidatedConfig)> {
    let profiles = crate::run_context::select_profiles(profile, root)?;
    crate::yml::require_active_configuration_for_profiles(root, &profiles)?;
    let raw = crate::yml::get_combined_yml(Some(&profiles.join(",")), root)?;
    let config: ProjConfig =
        serde_json::from_value(raw.clone()).context("Invalid project configuration")?;
    let validated = crate::restore::projected_config(&raw, root)?;
    Ok((profiles, config, validated))
}

/// Matching records identify the sole publisher. Planning still verifies local bytes.
fn recorded_publisher(
    root: &Utf8Path,
    validated: &crate::yml::ValidatedConfig,
    labels: &[String],
    target: &Target,
    id: &str,
    version: &str,
    source_id: &str,
) -> Result<bool> {
    for label in labels {
        if !target.content.contains(label) {
            return Ok(false);
        }
        let record = read_record(root, validated, label, target.producer_label(label))?;
        if !record.matches_pin(id, version, source_id) {
            return Ok(false);
        }
    }
    Ok(!labels.is_empty())
}

/// Without `build.source` or a named remote, each label comes from the one
/// registered remote that has published it (projr `.source_targets_discover`).
/// Listing errors propagate (decision D5). Missing Releases or archives are unpublished.
fn discover(
    root: &Utf8Path,
    validated: &crate::yml::ValidatedConfig,
    config: &ProjConfig,
    request: &SourceRequest,
    credentials: ReadCredentials<'_>,
) -> Result<Vec<Target>> {
    let labels = &request.labels;
    let profile = request.profile.as_deref();
    let wanted = if labels.is_empty() {
        raw_labels(config)
    } else {
        labels.to_vec()
    };
    let mut ids = Vec::new();
    for title in config.remotes.registry.local.keys() {
        ids.push(("local", title.clone()));
    }
    for (title, value) in &config.remotes.registry.github {
        if !matches!(
            value.get("structure").and_then(Value::as_str),
            Some("cas" | "xet")
        ) {
            ids.push(("github", title.clone()));
        }
    }
    if matches!(credentials, ReadCredentials::Registered(_)) {
        for (title, value) in &config.remotes.registry.project {
            if source_project::Definition::parse(value)?.is_dev() {
                ids.push(("project", title.clone()));
            }
        }
    }
    anyhow::ensure!(!ids.is_empty(), "No remotes are registered under remotes.");
    let (_guard, workspace) = get::workspace()?;
    let mut holders: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let sole = ids.len() == 1;
    for (provider, title) in ids {
        let id = format!("{provider}:{title}");
        let target = targets(config, &Value::String(id.clone()))?
            .pop()
            .context("Missing registered source")?;
        if let Some(definition) = &target.project {
            if !target.content.iter().any(|label| wanted.contains(label)) {
                continue;
            }
            let producer =
                Producer::open(source_project::root(root, definition, &[])?, definition)?;
            for local in &target.content {
                if wanted.contains(local)
                    && producer.directory(target.producer_label(local))?.is_some()
                {
                    holders.entry(local.clone()).or_default().push(id.clone());
                }
            }
            producer.finish()?;
            continue;
        }
        let pin = exact_pin(
            request
                .version
                .as_deref()
                .unwrap_or(&target.settings.version),
        );
        let archive = get::source_archive(root, provider, &title, profile, credentials, false)
            .with_context(|| format!("Cannot list {id}"))?
            .context("Missing source destination")?;
        let environment = credentials.environment();
        if sole
            && let Some(pin) = pin
            && recorded_publisher(
                root,
                validated,
                &wanted,
                &target,
                &id,
                &get::v_add(pin),
                &archive_id(&archive, environment)?,
            )?
        {
            let mut target = target;
            target.content = wanted;
            target.explicit = !labels.is_empty();
            return Ok(vec![target]);
        }
        let directory = tempfile::Builder::new()
            .prefix("discover-")
            .tempdir_in(&workspace)?;
        let transfer = get::Transfer {
            workspace: Utf8Path::from_path(directory.path()).context("Workspace must be UTF-8")?,
        };
        let published = archive
            .read(&title, pin, &transfer, environment)
            .and_then(|source| match source {
                Some((store, version)) => {
                    let limit = get::version_key(&version);
                    let labels = get::labels_matching(&store, |candidate| {
                        get::version_key(candidate) <= limit
                    })?;
                    get::check_labels(&labels)?;
                    Ok(labels)
                }
                None => Ok(Vec::new()),
            })
            .with_context(|| format!("Cannot list {id}"))?;
        for local in &target.content {
            if wanted.contains(local)
                && published
                    .iter()
                    .any(|label| label == target.producer_label(local))
            {
                holders.entry(local.clone()).or_default().push(id.clone());
            }
        }
    }
    let missing: Vec<&String> = wanted
        .iter()
        .filter(|label| !holders.contains_key(*label))
        .collect();
    if !labels.is_empty() && !missing.is_empty() {
        anyhow::bail!(
            "No registered remote has published {}.",
            missing
                .iter()
                .map(|label| label.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let shared: Vec<String> = holders
        .iter()
        .filter(|(_, ids)| ids.len() > 1)
        .map(|(label, ids)| format!("{label} is published by {}", ids.join(" and ")))
        .collect();
    anyhow::ensure!(
        shared.is_empty(),
        "{}. Choose one with --remote.",
        shared.join("; ")
    );
    anyhow::ensure!(
        !holders.is_empty(),
        "No registered remote has published these labels."
    );
    let mut assigned: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for label in &wanted {
        if let Some(ids) = holders.get(label) {
            assigned
                .entry(ids[0].clone())
                .or_default()
                .push(label.clone());
        }
    }
    let mut result = Vec::new();
    for (id, content) in assigned {
        let mut target = targets(config, &Value::String(id))?
            .pop()
            .context("Missing discovered source")?;
        target.content = content;
        target.explicit = !labels.is_empty();
        result.push(target);
    }
    Ok(result)
}

/// The sources a `proj source` call fetches from (projr `.source_targets`).
fn request_targets(
    root: &Utf8Path,
    validated: &crate::yml::ValidatedConfig,
    config: &ProjConfig,
    request: &SourceRequest,
    credentials: ReadCredentials<'_>,
) -> Result<Vec<Target>> {
    let configured = configured(config)?;
    if let Some(remote) = &request.remote {
        let (provider, title) = crate::remote_registry::resolve(config, remote, "--remote")?;
        let id = format!("{provider}:{title}");
        let mut target = match configured.into_iter().find(|target| target.id() == id) {
            Some(target) => target,
            None => targets(config, &Value::String(id.clone()))?
                .pop()
                .context("Missing source")?,
        };
        if !request.labels.is_empty() {
            target.content = request.labels.clone();
            target.explicit = true;
        }
        return Ok(vec![target]);
    }
    if !configured.is_empty() {
        if request.labels.is_empty() {
            return Ok(configured);
        }
        let mut result = Vec::new();
        for mut target in configured {
            target
                .content
                .retain(|label| request.labels.contains(label));
            target.explicit = true;
            if !target.content.is_empty() {
                result.push(target);
            }
        }
        let missing: Vec<&str> = request
            .labels
            .iter()
            .filter(|label| !result.iter().any(|target| target.content.contains(label)))
            .map(String::as_str)
            .collect();
        anyhow::ensure!(
            missing.is_empty(),
            "build.source does not supply {}. Name a remote.",
            missing.join(", ")
        );
        return Ok(result);
    }
    discover(root, validated, config, request, credentials)
}

fn check_choice(value: &Option<String>, name: &str) -> Result<()> {
    if let Some(value) = value {
        let allowed = FETCH
            .iter()
            .find(|(option, _)| *option == name)
            .map(|(_, allowed)| *allowed)
            .unwrap_or_default();
        anyhow::ensure!(
            allowed.contains(&value.as_str()),
            "--{name} must be one of {}",
            allowed.join(", ")
        );
    }
    Ok(())
}

/// Asks on a terminal how to handle conflicting local files; None cancels.
fn ask(message: &str) -> Result<Option<String>> {
    use std::io::{BufRead, Write};
    let mut stderr = std::io::stderr();
    writeln!(
        stderr,
        "{message}\nHow should these files be handled?\n1: Keep my local files\n2: Replace them with the remote's\n3: Cancel"
    )?;
    write!(stderr, "Selection: ")?;
    stderr.flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(match line.trim() {
        "1" => Some("local".into()),
        "2" => Some("remote".into()),
        _ => None,
    })
}

/// Checks and fetches raw inputs from their remotes, outside a build (projr
/// `projr_source`, SATVILab/projr@5f915ef `R/source.R:39-103`).
///
/// Without `remote`, the remotes under `build.source` are used, else each label
/// comes from the one registered remote that published it. Arguments override
/// the configured `get` settings; the cue defaults to `if-change`. Files that
/// still match the last fetch are updated; files changed locally since then are
/// conflicts: a terminal asks whether to keep or replace them, and otherwise
/// `conflict` decides. Nothing changes until every selected label has been
/// checked. `version: current` restores the inputs recorded for this checkout's
/// build with [`crate::restore::restore`]. Holds `.projr/build.lock`.
pub fn source(
    root: &Utf8Path,
    request: &SourceRequest,
    interactive: bool,
) -> Result<SourceOutcome> {
    source_with_credentials(
        root,
        request,
        interactive,
        ReadCredentials::Registered(&RunEnvironment::inherited()),
    )
}

fn source_with_credentials(
    root: &Utf8Path,
    request: &SourceRequest,
    interactive: bool,
    credentials: ReadCredentials<'_>,
) -> Result<SourceOutcome> {
    if let Some(version) = &request.version {
        anyhow::ensure!(
            version == "current" || version_request(version),
            "--version must be latest, current or an x, x.y or x.y.z version."
        );
    }
    for (value, name) in [
        (&request.cue, "cue"),
        (&request.strategy, "strategy"),
        (&request.inspect, "inspect"),
        (&request.conflict, "conflict"),
    ] {
        check_choice(value, name)?;
    }
    get::check_labels(&request.labels)?;
    let (profiles, config, validated) = load(root, request.profile.as_deref())?;
    let profile = profiles.join(",");
    let never = request.cue.as_deref() == Some("never");
    if !never && request.version.as_deref() == Some("current") {
        return current(root, &config, request);
    }
    let _claim = crate::attempt::Attempt::acquire(root)
        .context("Cannot fetch sources while another build or restore owns this project")?;
    if never {
        return Ok(SourceOutcome { labels: Vec::new() });
    }
    let mut targets = request_targets(root, &validated, &config, request, credentials)?;
    for target in &mut targets {
        let settings = &mut target.settings;
        if let Some(version) = &request.version {
            settings.version = version.clone();
        }
        settings.cue = request.cue.clone().unwrap_or_else(|| "if-change".into());
        for (value, slot) in [
            (&request.strategy, &mut settings.strategy),
            (&request.inspect, &mut settings.inspect),
            (&request.conflict, &mut settings.conflict),
        ] {
            if let Some(value) = value {
                *slot = value.clone();
            }
        }
    }
    let prepare =
        |targets: &[Target]| plan(root, &validated, Some(&profile), targets, [], credentials);
    let plan = match prepare(&targets) {
        Err(error) if error.is::<Conflict>() && request.conflict.is_none() && interactive => {
            let Some(choice) = ask(&error.to_string())? else {
                anyhow::bail!("Cancelled. No files were changed.");
            };
            for target in &mut targets {
                target.settings.conflict = choice.clone();
            }
            prepare(&targets)?
        }
        other => other?,
    };
    Ok(SourceOutcome {
        labels: install(root, plan)?,
    })
}

/// `version: current` restores the inputs this checkout recorded (projr
/// `.source_current`). projcli also accepts a registered local remote, as
/// `proj restore --destination local:<title>` does.
fn current(root: &Utf8Path, config: &ProjConfig, request: &SourceRequest) -> Result<SourceOutcome> {
    if let Some(strategy) = &request.strategy {
        anyhow::ensure!(
            !strategy.starts_with("download-"),
            "--version current cannot apply --strategy {strategy}."
        );
    }
    anyhow::ensure!(
        request.conflict.as_deref() != Some("local"),
        "--version current restores the recorded files; use --conflict error or remote."
    );
    // No --remote is restore's default, so recorded Zenodo origins apply (projr
    // `.source_current` passes no destination).
    let destination = match &request.remote {
        None => None,
        Some(remote) => Some(
            match crate::remote_registry::resolve(config, remote, "--remote")? {
                ("github", title) => title,
                ("project", _) => {
                    anyhow::bail!("Producer dev sources cannot restore a recorded release")
                }
                ("url" | "zenodo", _) => {
                    anyhow::bail!("A download source cannot restore a recorded release")
                }
                (_, title) => format!("local:{title}"),
            },
        ),
    };
    let if_empty = request.cue.as_deref() == Some("if-empty");
    let outcome = crate::restore::restore_with_cue(
        root,
        &crate::restore::RestoreRequest {
            labels: request.labels.clone(),
            version: None,
            destination: destination.clone(),
            clear: !if_empty && request.conflict.as_deref() == Some("remote"),
            profile: request.profile.clone(),
        },
        if_empty,
    )?;
    Ok(SourceOutcome {
        labels: outcome
            .labels
            .into_iter()
            .map(|installed| LabelOutcome {
                from: None,
                remote: outcome
                    .source
                    .clone()
                    .or_else(|| destination.clone())
                    .unwrap_or_else(|| "archive".to_owned()),
                version: if installed.status == "present" {
                    None
                } else {
                    outcome.version.clone()
                },
                status: match installed.status {
                    "installed" => "update",
                    "present" => "present",
                    _ => "current",
                },
                label: installed.label,
                written: 0,
                removed: 0,
                kept: 0,
            })
            .collect(),
    })
}

/// `proj restore-repo` arguments (projr `projr_restore_repo`).
pub struct RestoreRepoRequest {
    /// `owner/repo`, or `repo` for one owned by the authenticated user.
    pub repo: String,
    /// Directory to clone into; defaults to the repository name.
    pub path: Option<Utf8PathBuf>,
    /// Labels to fetch.
    pub labels: Vec<String>,
    /// A registered remote, `title` or `<type>:<title>`.
    pub remote: Option<String>,
}

/// The result of `proj restore-repo`.
#[derive(Debug, Serialize)]
pub struct RestoreRepoOutcome {
    /// The clone.
    pub path: Utf8PathBuf,
    /// The fetch.
    pub source: SourceOutcome,
}

/// Clones a GitHub repository with the installed `git`, then fetches its raw
/// inputs with `cue: always` and `conflict: error` (projr `projr_restore_repo`,
/// SATVILab/projr@5f915ef `R/restore-repo.R`, with projr 6acb9b8's `remote`).
/// The clone URL is `<GITHUB_SERVER_URL or https://github.com>/<owner>/<repo>.git`;
/// Git's own credential configuration applies. A failure is reported, not
/// turned into a `FALSE` return as in projr; a completed clone is left in place.
pub fn restore_repo(request: &RestoreRepoRequest) -> Result<RestoreRepoOutcome> {
    let environment = RunEnvironment::inherited();
    let repo = if request.repo.contains('/') {
        request.repo.clone()
    } else {
        let token = ["GITHUB_PAT", "GH_TOKEN", "GITHUB_TOKEN"]
            .iter()
            .find_map(|key| std::env::var(key).ok().filter(|v| !v.trim().is_empty()))
            .context("A repository without an owner needs a GitHub token to find the authenticated user; name it as owner/repo")?;
        // The client needs a repository; /user does not use it.
        let login = crate::github_release::GithubReleaseClient::new(
            "user/login",
            get::github_api(&environment),
            Some(token),
        )?
        .login()?;
        format!("{login}/{}", request.repo)
    };
    let parts: Vec<&str> = repo.split('/').collect();
    anyhow::ensure!(
        parts.len() == 2
            && parts.iter().all(|part| {
                !part.is_empty()
                    && *part != "."
                    && *part != ".."
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            }),
        "--repo must be owner/repo or repo."
    );
    let path = request
        .path
        .clone()
        .unwrap_or_else(|| Utf8PathBuf::from(parts[1]));
    let server = std::env::var("GITHUB_SERVER_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "https://github.com".into());
    let url = format!("{}/{repo}.git", server.trim_end_matches('/'));
    let mut command = crate::git::git_command_in(None, &environment)?;
    if crate::is_non_interactive() {
        // A noninteractive call never waits for a credential prompt.
        // Credential managers and askpass helpers are told not to prompt either.
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env_remove("GIT_ASKPASS")
            .env_remove("SSH_ASKPASS");
    }
    let status = command
        .args(["clone", "--quiet", "--"])
        .arg(&url)
        .arg(path.as_std_path())
        .status()
        .context("Cannot run git")?;
    anyhow::ensure!(status.success(), "git clone of {repo} failed");
    let root =
        Utf8PathBuf::try_from(fs::canonicalize(&path)?).context("Clone path must be UTF-8")?;
    let outcome = source_with_credentials(
        &root,
        &SourceRequest {
            labels: request.labels.clone(),
            remote: request.remote.clone(),
            cue: Some("always".into()),
            conflict: Some("error".into()),
            ..Default::default()
        },
        false,
        ReadCredentials::Default(&environment),
    )
    .with_context(|| format!("Cloned into {path}, but fetching its inputs failed"))?;
    Ok(RestoreRepoOutcome {
        path: root,
        source: outcome,
    })
}
