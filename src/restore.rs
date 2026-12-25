//! `proj restore`: restore a checkout's raw inputs from the build that produced
//! it (SATVILab/projr@5f915ef `R/restore-build.R`), plus the shared remote
//! definition parsing used by publication and the explicit CAS/Xet snapshot
//! restores. Registered remotes are lookups; upload selection never limits them.
use anyhow::Context;
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One explicit CAS/Xet snapshot restore result.
#[derive(Debug, Serialize)]
pub struct RestoreResult {
    /// Canonical configured label.
    pub label: String,
    /// Explicit final configured target.
    pub destination: Utf8PathBuf,
    /// Selected provider, absent when local history says nothing to restore.
    pub provider: Option<String>,
    /// Selected title, distinct from the transport's normalized tag.
    pub title: Option<String>,
    /// Selected version; not a CSV-integrity/trust guarantee.
    pub version: Option<String>,
    /// Whether transfer and installation completed.
    pub restored: bool,
    /// no-recorded-files or empty-remote, otherwise None.
    pub skipped: Option<String>,
    /// Exact content-addressed snapshot for explicit CAS recovery; absent for ordinary layouts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    /// Stored CAS format; absent for ordinary latest/archive restores.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_kind: Option<String>,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Layout {
    Latest,
    Archive,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Definition {
    pub(crate) path: Option<String>,
    pub(crate) structure: Option<Layout>,
    pub(crate) path_append_label: Option<bool>,
    pub(crate) content: Option<Value>,
    pub(crate) send: Option<Value>,
    pub(crate) get: Option<Value>,
    pub(crate) cue: Option<Value>,
    pub(crate) id: Option<Value>,
    pub(crate) manifest: Option<crate::cas_remote::Placement>,
    pub(crate) manifest_style: Option<crate::cas_remote::Style>,
    pub(crate) manifest_format: Option<crate::catalogue::Format>,
    /// GitHub destination repository (`owner/name`); defaults to the producing repository.
    pub(crate) repo: Option<String>,
    /// GitHub release name (tag and title); defaults to `title`, then the entry name.
    pub(crate) tag: Option<String>,
    /// GitHub branch whose head a newly created release targets (`@branch` = checkout).
    pub(crate) branch: Option<String>,
    /// Name of this remote’s GitHub credential in the environment or public Git credential store.
    pub(crate) token: Option<String>,
}
/// Reject GitHub-only fields on a local destination definition.
pub(crate) fn local_only_fields(value: &Value) -> anyhow::Result<()> {
    for key in ["repo", "tag", "branch", "token"] {
        anyhow::ensure!(
            value.get(key).is_none(),
            "{key} applies only to GitHub destinations"
        );
    }
    Ok(())
}
pub(crate) fn definition(value: &Value) -> anyhow::Result<Definition> {
    for key in ["manifest", "manifest-style", "manifest-format"] {
        anyhow::ensure!(
            !value.get(key).is_some_and(Value::is_null),
            "{key} must be supported or omitted"
        );
    }
    anyhow::ensure!(
        value.get("source").is_none(),
        "A remote's source field is no longer supported (projr 0.9); select sources with build.source"
    );
    crate::git::configured_token_name(value)?;
    let parsed: Definition =
        serde_json::from_value(value.clone()).context("Invalid ordinary remote definition")?;
    crate::ordinary_manifest::Policy::parse(&parsed)?;
    if let Some(repo) = &parsed.repo {
        let parts: Vec<_> = repo.split('/').collect();
        anyhow::ensure!(
            parts.len() == 2
                && parts.iter().all(|part| !part.is_empty()
                    && *part != "."
                    && *part != ".."
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))),
            "repo must be a GitHub owner/repository name"
        );
    }
    for (key, text) in [("tag", &parsed.tag), ("branch", &parsed.branch)] {
        if let Some(text) = text {
            anyhow::ensure!(
                !text.trim().is_empty() && !text.chars().any(char::is_control),
                "{key} must be nonempty printable text"
            );
        }
    }
    if let Some(get) = &parsed.get {
        // projr 0.9 fetch settings, used by build.source and proj source.
        let get = get.as_object().context("get must be a mapping")?;
        crate::source::check_fetch(get, "get")?;
    }
    // Restore does not execute upload policy. Keep those nodes typed but do not
    // silently enable them in builds (publication validates its executable subset).
    if let Some(send) = &parsed.send {
        anyhow::ensure!(send.is_object(), "send must be a mapping");
    }
    if let Some(cue) = &parsed.cue {
        anyhow::ensure!(cue.is_string(), "cue must be a string");
    }
    if let Some(id) = &parsed.id {
        anyhow::ensure!(id.is_string(), "id must be a string");
    }
    Ok(parsed)
}
pub(crate) fn content_has(value: Option<&Value>, label: &str, raw: &Value) -> anyhow::Result<bool> {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(false),
        Some(Value::Bool(true)) => Ok(!label.to_ascii_lowercase().starts_with("cache")),
        Some(Value::Array(labels)) => {
            let declared = raw["directories"]
                .as_object()
                .context("Directories must be a mapping")?;
            for label in labels {
                let label = label
                    .as_str()
                    .context("Remote content must contain label strings")?;
                anyhow::ensure!(
                    declared.contains_key(label),
                    "Remote content contains an undeclared label"
                );
            }
            Ok(labels.iter().any(|item| item.as_str() == Some(label)))
        }
        _ => anyhow::bail!("Remote content must be boolean or a label list"),
    }
}
/// Explicit immutable-store recovery settings; transport budgets are mandatory.
pub struct SnapshotRestoreOptions<'a> {
    /// Selected configuration profile, if any.
    pub profile: Option<&'a str>,
    /// Optional expected version; it must match the selected snapshot.
    pub remote_version: Option<&'a str>,
    /// Remove destination members absent from the verified snapshot.
    pub clear: bool,
    /// Maximum compressed store transfer length.
    pub max_bytes: u64,
    /// Maximum aggregate expanded archive length.
    pub max_expanded: u64,
}

pub(crate) fn projected_config(
    raw: &Value,
    root: &Utf8Path,
) -> anyhow::Result<crate::yml::ValidatedConfig> {
    validate_projection(raw.clone(), root)
}

// Project ordinary read settings onto the stricter publication schema.
fn project_github_read(value: &mut Value) -> anyhow::Result<()> {
    if value.is_null() {
        *value = serde_json::json!({});
    }
    if let Some(transport) = crate::get::unsupported_transport(value) {
        anyhow::bail!("Unsupported archive transport: {transport}");
    }
    let fields = value
        .as_object_mut()
        .context("Invalid active GitHub definition")?;
    crate::get::github_prefix(fields.remove("prefix").as_ref())?;
    fields.remove("transport");
    Ok(())
}

fn validate_projection(raw: Value, root: &Utf8Path) -> anyhow::Result<crate::yml::ValidatedConfig> {
    let mut config: crate::yml::ProjConfig =
        serde_json::from_value(raw).context("Invalid restore project configuration")?;
    crate::remote_registry::validate_names(&config)?;
    crate::remote_registry::reject_inline(&config)?;
    // Upload selection never limits restore sources.
    config.build.dest = None;
    config.validate_and_resolve(root, false)
}

/// An ordinary local repository may have no GitHub origin.
#[derive(Debug)]
pub(crate) struct NoGithubOrigin(&'static str);

impl std::fmt::Display for NoGithubOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for NoGithubOrigin {}

/// Resolve Git origin using an already captured environment and API host.
pub(crate) fn repository_in(
    root: &Utf8Path,
    explicit: Option<&str>,
    api: &str,
    environment: &crate::run_environment::RunEnvironment,
) -> anyhow::Result<String> {
    if let Some(repository) = explicit {
        return Ok(repository.into());
    }
    let mut command = crate::git::git_command_in(Some(root), environment)?;
    let output = command
        .current_dir(root)
        .args(["remote", "get-url", "origin"])
        // Capture the origin even when analysis subprocesses stream to stderr.
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()?;
    // git-remote reports a missing named remote with status 2.
    if output.status.code() == Some(2) {
        return Err(
            NoGithubOrigin("Cannot resolve Git origin; set the remote's repo field").into(),
        );
    }
    anyhow::ensure!(
        output.status.success(),
        "Cannot resolve Git origin; set the remote's repo field"
    );
    let url = std::str::from_utf8(&output.stdout)
        .context("Git origin is not UTF-8")?
        .trim();
    let (host, path) = if let Some(url) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("ssh://git@"))
    {
        url.split_once('/')
            .context("Git origin is not a repository URL")?
    } else if let Some(url) = url.strip_prefix("git@") {
        url.split_once(':')
            .context("Git origin is not an SSH repository URL")?
    } else {
        return Err(NoGithubOrigin("Unsupported Git origin; set the remote's repo field").into());
    };
    let api: ureq::http::Uri = api.parse().context("Invalid API base")?;
    let expected = if api
        .host()
        .is_some_and(|host| host.eq_ignore_ascii_case("api.github.com"))
    {
        "github.com"
    } else {
        api.host().context("API base has no host")?
    };
    anyhow::ensure!(
        host.eq_ignore_ascii_case(expected),
        NoGithubOrigin("Git origin does not match the API host; set the remote's repo field")
    );
    Ok(path.strip_suffix(".git").unwrap_or(path).into())
}

/// `proj restore` arguments (projr `projr_restore`).
#[derive(Default)]
pub struct RestoreRequest {
    /// Labels to restore; empty restores every declared raw directory.
    pub labels: Vec<String>,
    /// Exact build version; default is the checkout's completed build.
    pub version: Option<String>,
    /// A registered GitHub remote title, a concrete Release tag in the checkout's
    /// repository, or (projcli) `local:<title>` for a registered local remote.
    /// Defaults to `archive`.
    pub destination: Option<String>,
    /// Replace local files that differ from the snapshot, including extra files.
    pub clear: bool,
    /// Explicit active profiles.
    pub profile: Option<String>,
}

/// The verified outcome of `proj restore`.
#[derive(Debug, Serialize)]
pub struct RestoreOutcome {
    /// The build version restored; None when no raw directory is declared.
    pub version: Option<String>,
    /// The remote consulted (`github:owner/repo@tag` or `local:<title>`), if any;
    /// without a usable archive, the recorded `zenodo:<title>` origins used.
    pub source: Option<String>,
    /// Each label's final directory.
    pub labels: Vec<crate::get::Installed>,
}

/// Restores the raw inputs a checked-out build used (projr `projr_restore`,
/// SATVILab/projr@5f915ef `R/restore-build.R:27-170`).
///
/// The checkout's `.projr/manifests` (or a projr-written legacy `manifest.csv`)
/// names each label's files and digests at the build version. Directories that
/// already match are left alone and need no network access; recorded empty
/// directories need none either. Other labels come from the selected remote:
/// GitHub `archive` by default, a registered GitHub title (its destination as
/// recorded by that build, so `@version`, `@uuid` and `@branch` resolve), a
/// concrete tag in the checkout's repository, or a registered `local:<title>`.
/// An identical snapshot recorded under an earlier version is used when the exact
/// version's archive is missing. Every label is staged and verified before any
/// destination is replaced. Without `clear`, local changes are an error.
/// A remote snapshot missing from the checkout is recorded in its manifest store.
/// If VERSION is missing, restore creates it under its existing writer claim,
/// honoring the active profiles' DESCRIPTION synchronization policy.
pub fn restore(root: &Utf8Path, request: &RestoreRequest) -> anyhow::Result<RestoreOutcome> {
    anyhow::ensure!(
        !request
            .destination
            .as_deref()
            .is_some_and(|d| d.starts_with("zenodo:")),
        "Unsupported recorded archive transport: zenodo"
    );
    let profiles = crate::run_context::select_profiles(request.profile.as_deref(), root)?;
    crate::yml::require_active_configuration_for_profiles(root, &profiles)?;
    let raw = crate::yml::get_combined_yml(Some(&profiles.join(",")), root)?;
    // Keep the original prefix for archive_source. The shared publication
    // decoder deliberately rejects it until prefixed writes are supported.
    let mut projection = raw.clone();
    if let Some(remotes) = projection
        .pointer_mut("/remotes/github")
        .and_then(Value::as_object_mut)
    {
        for remote in remotes.values_mut() {
            if !matches!(remote["structure"].as_str(), Some("cas" | "xet")) {
                project_github_read(remote)?;
            }
        }
    }
    let config = validate_projection(projection, root)?;
    let declared: Vec<String> = raw
        .get("directories")
        .and_then(Value::as_object)
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();
    let mut labels: Vec<String> = Vec::new();
    if request.labels.is_empty() {
        labels.extend(
            declared
                .iter()
                .filter(|label| crate::get::is_raw(label))
                .cloned(),
        );
    } else {
        for label in &request.labels {
            anyhow::ensure!(
                declared.contains(label),
                "Restore label is not declared: {label}"
            );
            if !labels.contains(label) {
                labels.push(label.clone());
            }
        }
    }
    crate::get::check_labels(&labels)?;
    if labels.is_empty() {
        return Ok(RestoreOutcome {
            version: None,
            source: None,
            labels: Vec::new(),
        });
    }
    // The build writer claim keeps restore from racing a build or another
    // restore (projr locks the output directory, `R/get-install.R:69-75`). It
    // fails closed on an existing claim, including inside a running build.
    let _claim = crate::attempt::Attempt::acquire(root)
        .context("Cannot restore while another build or restore owns this project")?;
    let selected = match request.version.as_deref() {
        Some(version) => Some(crate::get::check_version(version)?),
        None => crate::get::completed_version_file(root)?,
    };
    let record = crate::get::download_record(root, selected.as_deref())?;
    let version = record
        .version
        .clone()
        .context("No completed build recorded in this checkout. Supply --version.")?;
    let sync = config.settings.sync_description_version.unwrap_or(true);
    let version_path = root.join("VERSION");
    let missing_version = if version_path.try_exists()? {
        None
    } else {
        crate::path_safety::resolve_path(version_path.as_std_path(), true)?;
        Some(crate::version::prepare_version_write(root, &version, sync)?)
    };
    let paths = labels
        .iter()
        .map(|label| config.get_path(root, label))
        .collect::<anyhow::Result<Vec<_>>>()?;
    crate::get::check_destinations(Some(root), &paths, &[])?;
    let project = crate::get::metadata_source(root);
    let mut snapshots = Vec::new();
    for label in &labels {
        snapshots.push(crate::get::snapshot(
            &project.store,
            &project.csv,
            label,
            &version,
        )?);
    }
    let mut todo = Vec::new();
    let mut release = Vec::new();
    for (index, snapshot) in snapshots.iter().enumerate() {
        let files = snapshot.as_ref().and_then(|s| s.files.as_ref());
        let matches = match files {
            Some(files) => {
                paths[index].is_dir()
                    && crate::get::hash_dir_like(&paths[index], &labels[index], files)? == *files
            }
            None => false,
        };
        todo.push(!matches);
        // Recorded empty directories need no remote access.
        release.push(!matches && files.is_none_or(|files| !files.is_empty()));
    }
    let (_guard, workspace) = crate::get::workspace()?;
    let transfer = crate::get::Transfer {
        workspace: &workspace,
    };
    let mut sources = vec![project];
    let mut consulted = None;
    let mut archive = None;
    let needs_payload = release.iter().any(|needed| *needed);
    // Even a recorded empty snapshot can delete its own archive with --clear.
    // Resolve the selected local address without fetching any payload.
    let local = request
        .destination
        .as_deref()
        .is_some_and(|s| s.starts_with("local:"));
    if !local && todo.contains(&true) {
        // A rejected transport or snapshot layout cannot authorize a clear,
        // even when there is no payload or Zenodo could supply every label.
        let destination = request.destination.as_deref().unwrap_or("archive");
        let title = destination.strip_prefix("github:").unwrap_or(destination);
        let github = selected_github(&raw, &record, title)?;
        // Preserve the snapshot guard when only a local default was registered.
        if request.destination.is_none() && github.is_none() && !record.github.contains_key(title) {
            let local_default = crate::get::recorded_view(&record, "local", title)?
                .or(crate::get::remote_view(&raw, "local", title)?);
            anyhow::ensure!(
                local_default.is_none_or(|view| view.ordinary),
                "CAS/Xet remotes restore explicit snapshots with proj remote restore --snapshot"
            );
        }
    }
    if needs_payload || (local && todo.contains(&true)) {
        let wanted: Vec<&str> = (0..labels.len())
            .filter(|i| release[*i])
            .map(|i| labels[i].as_str())
            .collect();
        // Without an explicit destination, the Zenodo record a build recorded
        // for a raw label is a fallback after the archive.
        let origins = match request.destination {
            None => {
                // projcli attempts keep raw origins in the accompanying Markdown log.
                let log = if record.uuid.is_some() {
                    crate::get::attempt_origins(root, &version)?
                } else {
                    None
                };
                zenodo_origins(log.as_ref().unwrap_or(&record), &raw, &wanted, &sources[0])
            }
            _ => Vec::new(),
        };
        let covered = !wanted.is_empty()
            && wanted
                .iter()
                .all(|label| origins.iter().any(|origin| origin_label(origin) == *label));
        match remote_source(root, &raw, &record, request, &transfer) {
            Ok(Some(source)) => {
                if let crate::get::Kind::Local { base, .. } = &source.kind {
                    crate::get::check_destinations(Some(root), &paths, std::slice::from_ref(base))?;
                }
                if needs_payload {
                    consulted = Some(source.name.clone());
                    archive = Some(sources.len());
                    sources.push(source);
                }
            }
            Ok(None) => {}
            // Every label has a recorded Zenodo origin, so the archive is optional.
            Err(_) if covered => {}
            Err(error) => return Err(error),
        }
        if consulted.is_none() && !origins.is_empty() {
            let mut names: Vec<&str> = origins.iter().map(|origin| origin.name.as_str()).collect();
            names.dedup();
            consulted = Some(names.join(", "));
        }
        sources.extend(origins);
    }
    // Collect snapshots recovered from the remote in the checkout's manifest store.
    let mut recovered = Vec::new();
    if let Some(at) = archive {
        let remote = &sources[at];
        let project = &sources[0];
        for index in 0..labels.len() {
            let known = snapshots[index]
                .as_ref()
                .is_some_and(|snapshot| snapshot.files.is_some());
            if !release[index] || known {
                continue;
            }
            let label = &labels[index];
            if let Some(id) = snapshots[index].as_ref().and_then(|s| s.id.as_ref()) {
                if let Some(files) = crate::get::matching_files(remote, label, id)? {
                    recovered.push(crate::manifest_store::RecoveredList {
                        archive: &remote.store,
                        label,
                        id: id.clone(),
                        files,
                        versions: Vec::new(),
                    });
                }
                continue;
            }
            let Some(snapshot) = crate::get::snapshot(&remote.store, &remote.csv, label, &version)?
            else {
                continue;
            };
            let (Some(id), Some(files)) = (snapshot.id, snapshot.files) else {
                continue;
            };
            let mut versions = vec![version.clone()];
            if let Some(first) = snapshot.versions.first()
                && *first != version
                && crate::get::snapshot(&project.store, &project.csv, label, first)?.is_none()
            {
                versions.push(first.clone());
            }
            recovered.push(crate::manifest_store::RecoveredList {
                archive: &remote.store,
                label,
                id,
                files,
                versions,
            });
        }
    }
    let selected: Vec<usize> = (0..labels.len()).filter(|i| todo[*i]).collect();
    let chosen_labels: Vec<String> = selected.iter().map(|i| labels[*i].clone()).collect();
    let chosen_paths: Vec<Utf8PathBuf> = selected.iter().map(|i| paths[*i].clone()).collect();
    // Even an empty install may need to seed VERSION.
    let mut installed = crate::get::install_with_finish(
        crate::get::Install {
            sources: &sources,
            labels: &chosen_labels,
            paths: &chosen_paths,
            version: &version,
            overwrite: request.clear,
            option: "--clear",
        },
        &transfer,
        || {
            let write_version = || {
                if let Some(missing) = missing_version
                    && !version_path.try_exists()?
                {
                    crate::version::version_set_at_with_sync(root, &missing, sync)?;
                }
                Ok(())
            };
            if recovered.is_empty() {
                return write_version();
            }
            let backup = crate::manifest_store::capture_project_write(root, &recovered)?;
            let finish = || {
                crate::manifest_store::write_recovered(root, &recovered)?;
                write_version()
            };
            finish().map_err(|error| backup.restore_changed(error, &[]))
        },
    )?;
    let mut outcomes = Vec::new();
    for (index, label) in labels.iter().enumerate() {
        match installed.iter().position(|item| item.label == *label) {
            Some(at) => outcomes.push(installed.remove(at)),
            None => outcomes.push(crate::get::Installed {
                label: label.clone(),
                path: paths[index].clone(),
                status: "verified",
            }),
        }
    }
    Ok(RestoreOutcome {
        version: Some(version),
        source: consulted,
        labels: outcomes,
    })
}

fn origin_label(source: &crate::get::Source) -> &str {
    match &source.kind {
        crate::get::Kind::Zenodo { label, .. } => label,
        _ => "",
    }
}

/// The recorded Zenodo origin of each raw label (projr 0.16.0
/// `.restore_zenodo_sources`, `R/restore-build.R`): the build log's raw-input
/// source names `zenodo:<title>` and a record ID or `draft:<id>`. The definition
/// comes from the build's logged configuration, else from
/// the current one, since projcli logs no raw configuration. Only that exact
/// record, or the same draft, is eligible; the checkout's manifest still decides
/// which files and bytes are installed.
fn zenodo_origins(
    record: &crate::get::Record,
    raw: &Value,
    labels: &[&str],
    project: &crate::get::Source,
) -> Vec<crate::get::Source> {
    let Some(recorded) = record.raw_sources.as_ref() else {
        return Vec::new();
    };
    let environment = crate::run_environment::RunEnvironment::inherited();
    let mut origins = Vec::new();
    for label in labels {
        let origin = &recorded[*label];
        let (Some(remote), Some(release)) = (
            origin.get("remote").and_then(Value::as_str),
            origin.get("version").and_then(Value::as_str),
        ) else {
            continue;
        };
        let Some(title) = remote.strip_prefix("zenodo:") else {
            continue;
        };
        let active = &raw["remotes"]["zenodo"][title];
        let config = record.yml.as_ref().unwrap_or(raw);
        let Some(mut value) = config["remotes"]["zenodo"].get(title).cloned() else {
            continue;
        };
        // A historical configuration can select files but cannot choose a named credential.
        if let Some(fields) = value.as_object_mut() {
            for field in ["token", "prefix", "send", "content", "structure"] {
                fields.remove(field);
            }
            if let Some(token) = active.get("token") {
                fields.insert("token".into(), token.clone());
            }
        }
        let Some(definition) = crate::source_zenodo::Definition::parse(&value)
            .ok()
            .and_then(|definition| definition.recorded(release))
        else {
            continue;
        };
        origins.push(crate::get::Source {
            kind: crate::get::Kind::Zenodo {
                label: (*label).to_owned(),
                definition: Box::new(definition),
                version: release.to_owned(),
                environment: Box::new(environment.clone()),
            },
            store: project.store.clone(),
            csv: project.csv.clone(),
            name: remote.to_owned(),
        });
    }
    origins
}

/// The remote `restore --destination` names. A registered GitHub title uses the
/// destination its build recorded; an unregistered name is a concrete tag in the
/// checkout's repository; `local:<title>` reads a registered local remote.
fn remote_source(
    root: &Utf8Path,
    raw: &Value,
    record: &crate::get::Record,
    request: &RestoreRequest,
    transfer: &crate::get::Transfer<'_>,
) -> anyhow::Result<Option<crate::get::Source>> {
    let head = crate::template::Templates::checkout(root);
    let templates =
        crate::template::Templates::for_record(record.version.clone(), head, record.uuid.clone());
    archive_source(
        root,
        raw,
        record,
        &templates,
        request.destination.as_deref().unwrap_or("archive"),
        crate::get::ReadCredentials::Registered(
            &crate::run_environment::RunEnvironment::inherited(),
        ),
        transfer,
    )
}

/// Select the build's Release layout without contacting a provider. The
/// current registration supplies the layout only when history omits it.
fn selected_github(
    raw: &Value,
    record: &crate::get::Record,
    title: &str,
) -> anyhow::Result<Option<crate::get::RemoteView>> {
    let recorded = crate::get::recorded_view(record, "github", title)?;
    let selected = if recorded.is_some() {
        recorded
    } else {
        let active = crate::get::remote_view(raw, "github", title)?;
        if active.as_ref().is_some_and(|view| view.ordinary) {
            let mut value = raw["remotes"]["github"][title].clone();
            project_github_read(&mut value)?;
            definition(&value)?;
        }
        active
    };
    if let Some(view) = &selected {
        anyhow::ensure!(
            view.ordinary,
            "CAS/Xet remotes restore explicit snapshots with proj remote restore --snapshot"
        );
    }
    Ok(selected)
}

/// Resolve a read-only archive location using an already selected build's
/// record, branch context and original repository for relative paths and origin.
pub(crate) fn archive_source(
    root: &Utf8Path,
    raw: &Value,
    record: &crate::get::Record,
    templates: &crate::template::Templates,
    destination: &str,
    credentials: crate::get::ReadCredentials<'_>,
    transfer: &crate::get::Transfer<'_>,
) -> anyhow::Result<Option<crate::get::Source>> {
    anyhow::ensure!(
        !destination.trim().is_empty() && !destination.chars().any(char::is_control),
        "Invalid restore destination"
    );
    if let Some(title) = destination.strip_prefix("local:") {
        let recorded = crate::get::recorded_view(record, "local", title)?;
        let active = crate::get::remote_view(raw, "local", title)?;
        let selected = recorded
            .as_ref()
            .or(active.as_ref())
            .with_context(|| format!("Unknown local remote: {title}"))?;
        anyhow::ensure!(
            selected.ordinary,
            "CAS/Xet remotes restore explicit snapshots with proj remote restore --snapshot"
        );
        if recorded.is_none() {
            definition(&raw["remotes"]["local"][title])?;
        }
        let base = match record.local.get(title) {
            Some(path) => record.local_path(root, path)?,
            None if recorded.is_some() => {
                let path = selected.path.as_deref().unwrap_or("_archive");
                record.local_path(root, &templates.expand(path)?)?
            }
            None => crate::publication::local_base(root, selected.path.as_deref(), templates)?.1,
        };
        return Ok(Some(crate::get::local_source(
            destination.to_owned(),
            base,
            selected.archive,
            selected.append,
        )));
    }
    let (title, explicit) = match destination.strip_prefix("github:") {
        Some(title) => (title, true),
        None => (destination, false),
    };
    let environment = credentials.environment();
    let origin = || repository_in(root, None, crate::get::github_api(environment), environment);
    // A title the build recorded is still its Release, even if the current
    // configuration no longer registers it (projr R/restore-build.R:101-103).
    let selected = selected_github(raw, record, title)?;
    let resolved = record.github.get(title);
    let direct_tag = resolved.is_none() && selected.is_none();
    anyhow::ensure!(!direct_tag || !explicit, "Unknown github remote: {title}");
    let view = selected.unwrap_or(crate::get::RemoteView {
        append: true,
        archive: true,
        ..Default::default()
    });
    let token = match credentials {
        crate::get::ReadCredentials::Registered(_) => {
            let active = &raw["remotes"]["github"][title];
            let token = crate::git::configured_token_name(active)?;
            anyhow::ensure!(
                token.is_none() || crate::get::unsupported_transport(active).is_none(),
                "Unsupported archive transport for the configured GitHub credential"
            );
            token.map(str::to_owned)
        }
        crate::get::ReadCredentials::Default(_) => None,
    };
    let (repository, tag) = match resolved {
        Some((repository, tag)) => (repository.clone(), tag.clone()),
        None if direct_tag => (None, title.to_owned()),
        None => {
            let template = view
                .tag
                .as_deref()
                .or(view.title.as_deref())
                .unwrap_or(title);
            let tag = crate::github_publication::tag_format(&templates.expand(template)?);
            anyhow::ensure!(
                !tag.is_empty() && !tag.chars().any(char::is_control),
                "Invalid GitHub Release tag"
            );
            (None, tag)
        }
    };
    let target = crate::get::GithubTarget {
        repository: match repository.or(view.repo) {
            Some(repository) => repository,
            None => origin()?,
        },
        tag,
        token,
        project_prefix: crate::get::github_prefix(view.project_prefix.as_ref())?,
        prefix: view.path,
        append: view.append,
        archive: view.archive,
        direct_tag,
    };
    crate::get::github_source(target, transfer, environment)
}
