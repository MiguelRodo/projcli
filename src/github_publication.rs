//! Configured GitHub latest/archive publication with file/manifest/none inspection and all four strategies.
//! All selected bytes, merged data ZIPs and metadata stage before remote writes.
use crate::local_store::StoreStrategy;
use crate::{
    github_release::{GithubReleaseClient, ReleaseAsset},
    github_zip::{GithubStructure, MetadataKind},
};
use anyhow::Context;
use camino::{Utf8Path, Utf8PathBuf};
use serde_json::{Map, Value};
use std::{collections::BTreeSet, fs, io::Write};

/// Validated configuration without credentials, HTTP or local mutation.
pub(crate) struct Spec {
    title: String,
    /// Definition whose `repo`, `tag` and `branch` route the Release.
    routing: crate::restore::Definition,
    prefix: Option<String>,
    append: bool,
    latest: bool,
    strategy: StoreStrategy,
    inspection: String,
    always: bool,
    labels: Vec<(String, Utf8PathBuf)>,
    metadata: Option<crate::ordinary_manifest::Policy>,
}
/// Frozen repository, API origin, token and tag selected before hooks.
/// Deliberately has no Debug implementation: the client may contain credentials.
pub(crate) struct Target {
    spec: Spec,
    pub(crate) client: GithubReleaseClient,
    pub(crate) tag: String,
    pub(crate) repository: String,
    /// Existing Release that made branch resolution unnecessary.
    branch_release: Option<u64>,
    /// Release ID when this build created the Release up front.
    created: Option<u64>,
    /// Original Release and asset identities for a push-first latest send.
    generation: Option<String>,
}
impl Target {
    /// Whether sending writes projcli references under the project's
    /// `.projr/remotes/` (an opted-in `manifest` field).
    pub(crate) fn writes_project_metadata(&self) -> bool {
        self.spec.metadata.is_some()
    }
    /// Labels and the directories their files are read from.
    pub(crate) fn labels(&self) -> &[(String, Utf8PathBuf)] {
        &self.spec.labels
    }
    /// Reads every label from `sources` (a frozen publication payload).
    pub(crate) fn read_from(&mut self, sources: &std::collections::BTreeMap<String, Utf8PathBuf>) {
        for (label, source) in &mut self.spec.labels {
            if let Some(frozen) = sources.get(label) {
                *source = frozen.clone();
            }
        }
    }
    /// The settings that decide what a send does, without credentials.
    pub(crate) fn fingerprint(&self) -> serde_json::Value {
        let mut value = serde_json::json!({
            "title": self.spec.title,
            "api": self.client.api(),
            "repository": self.repository,
            "branch": self.spec.routing.branch,
            "metadata": self.spec.metadata.is_some(),
            "tag": self.tag,
            "labels": self.spec.labels,
            "prefix": self.spec.prefix,
            "append": self.spec.append,
            "latest": self.spec.latest,
            "strategy": self.spec.strategy,
            "inspection": self.spec.inspection,
            "always": self.spec.always,
        });
        if let Some(generation) = &self.generation {
            value["generation"] = generation.clone().into();
        }
        value
    }
    /// Freeze the push-first latest catalog before checking archive versions.
    /// A missing Release stays absent until this build creates it after recovery capture.
    pub(crate) fn capture_generation(&mut self) -> anyhow::Result<()> {
        if !self.spec.latest {
            return Ok(());
        }
        let release = if self.spec.routing.branch.is_some() {
            self.branch_release
        } else {
            self.client.release_note(&self.tag)?.map(|(id, _)| id)
        };
        if let Some(id) = release {
            let mut assets = self.unclaimed_assets(id)?;
            self.generation = Some(generation(id, &mut assets)?);
        }
        Ok(())
    }
    fn unclaimed_assets(&self, id: u64) -> anyhow::Result<Vec<ReleaseAsset>> {
        let assets = self.client.assets_for_release(id)?;
        anyhow::ensure!(
            !assets.iter().any(|asset| asset.name == MANIFEST_LOCK),
            "GitHub latest Release {} is busy",
            self.tag
        );
        Ok(assets)
    }
    /// Original latest generation, when this build saves a retry receipt.
    pub(crate) fn generation(&self) -> Option<String> {
        self.generation.clone()
    }
    /// Restore evidence in send-plan order before verifying the plan digest.
    pub(crate) fn restore_generation(
        &mut self,
        saved: &mut std::slice::Iter<'_, String>,
    ) -> anyhow::Result<()> {
        if self.spec.latest {
            let original = saved.next().context(
                "Missing GitHub latest publication history. Inspect the destination before sending",
            )?;
            self.generation = Some(original.clone());
        }
        Ok(())
    }
    fn check_generation(&self, release: u64, assets: &mut [ReleaseAsset]) -> anyhow::Result<()> {
        if let Some(expected) = &self.generation {
            anyhow::ensure!(
                *expected == generation(release, assets)?,
                "GitHub latest history changed for {}; inspect the Release before retrying",
                self.tag
            );
        }
        Ok(())
    }
    /// Configured entry name.
    pub(crate) fn title(&self) -> &str {
        &self.spec.title
    }
}
// A replacement gets a new asset ID even if its name and size stay the same.
fn generation(release: u64, assets: &mut [ReleaseAsset]) -> anyhow::Result<String> {
    assets.sort_unstable_by_key(|asset| asset.id);
    let mut digest = blake3::Hasher::new();
    serde_json::to_writer(&mut digest, &(release, assets))?;
    Ok(digest.finalize().to_hex().to_string())
}
pub(crate) fn tag_format(text: &str) -> String {
    text.trim_matches(' ').replace(' ', "-")
}
/// Release tag a GitHub entry of any structure plans to use, for collision checks
/// between ordinary and CAS/Xet store entries. Store entries use their entry name.
pub(crate) fn planned_tag(
    key: &str,
    value: &Value,
    templates: &crate::template::Templates,
) -> anyhow::Result<String> {
    if matches!(
        value.get("structure").and_then(Value::as_str),
        Some("cas" | "xet")
    ) {
        return Ok(tag_format(key));
    }
    release_tag(key, &crate::restore::definition(value)?, templates)
}
/// projr's release name: `tag`, else the registered title, with placeholders
/// expanded, outer spaces trimmed and inner spaces replaced by `-`
/// (SATVILab/projr@5f915ef `R/yml-dest.R:259-297`, `R/remote-github.R`).
pub(crate) fn release_tag(
    key: &str,
    definition: &crate::restore::Definition,
    templates: &crate::template::Templates,
) -> anyhow::Result<String> {
    let tag = tag_format(&templates.expand(definition.tag.as_deref().unwrap_or(key))?);
    anyhow::ensure!(
        !tag.is_empty() && !tag.chars().any(char::is_control),
        "Invalid GitHub Release tag"
    );
    Ok(tag)
}
fn folded(value: &str) -> String {
    icu_normalizer::ComposingNormalizer::new_nfc()
        .normalize(&value.to_uppercase())
        .into_owned()
}
fn name(spec: &Spec, label: &str, version: &str, empty: bool) -> anyhow::Result<String> {
    crate::github_zip::directory_asset_name(
        spec.prefix.as_deref(),
        spec.append,
        label,
        if spec.latest {
            GithubStructure::Latest
        } else {
            GithubStructure::Archive
        },
        Some(version),
        empty,
    )
}
/// Validate the executable inline subset without touching Git, HTTP or files.
pub(crate) fn validate(
    root: &Utf8Path,
    raw: Option<&Map<String, Value>>,
    config: &crate::yml::ValidatedConfig,
) -> anyhow::Result<Vec<Spec>> {
    let declared: Map<String, Value> = config
        .directories
        .keys()
        .map(|key| (key.clone(), Value::Null))
        .collect();
    let context = serde_json::json!({"directories":declared});
    let mut specs = Vec::new();
    let mut metadata_paths: Vec<Utf8PathBuf> = Vec::new();
    for (title, value) in raw.into_iter().flatten() {
        anyhow::ensure!(
            !title.trim_matches(' ').is_empty() && !title.chars().any(char::is_control),
            "Invalid GitHub destination title"
        );
        let definition = crate::restore::definition(value)?;
        let routing = definition.clone();
        let metadata = crate::ordinary_manifest::Policy::parse(&definition)?;
        let mut labels = if let Some(Value::Array(values)) = &definition.content {
            values
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .context("Content labels must be strings")
                })
                .collect::<anyhow::Result<Vec<_>>>()?
        } else {
            let mut labels = config
                .directories
                .keys()
                .filter_map(|label| {
                    match crate::restore::content_has(definition.content.as_ref(), label, &context)
                    {
                        Ok(true) => Some(Ok(label.clone())),
                        Ok(false) => None,
                        Err(error) => Some(Err(error)),
                    }
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            labels.sort();
            labels
        };
        for label in &labels {
            crate::restore::content_has(definition.content.as_ref(), label, &context)?;
        }
        crate::path_safety::validate_directory_labels(labels.iter().map(String::as_str))?;
        if labels.is_empty() {
            continue;
        }
        anyhow::ensure!(
            definition.cue.is_none(),
            "Use send.cue, not a title-level cue"
        );
        let send: crate::publication::Send =
            serde_json::from_value(definition.send.unwrap_or(serde_json::json!({})))?;
        let inspection = send.inspect.as_deref().unwrap_or("manifest");
        anyhow::ensure!(
            matches!(inspection, "none" | "file" | "manifest"),
            "send.inspect must be file, none or manifest"
        );
        let strategy = match send.strategy.as_deref().unwrap_or(if inspection == "none" {
            "upload-all"
        } else {
            "sync-diff"
        }) {
            "upload-all" => StoreStrategy::UploadAll,
            "upload-missing" => StoreStrategy::UploadMissing,
            "sync-diff" => StoreStrategy::SyncDiff,
            "sync-purge" => StoreStrategy::SyncPurge,
            _ => anyhow::bail!("Unknown GitHub send.strategy"),
        };
        anyhow::ensure!(
            matches!(
                send.cue.as_deref().unwrap_or("if-change"),
                "if-change" | "always"
            ),
            "send.cue must be if-change or always"
        );
        anyhow::ensure!(
            send.conflict.is_none(),
            "send.conflict has no working source consumer"
        );
        let mut selected = Vec::new();
        for label in labels.drain(..) {
            let directory = config
                .directories
                .get(&label)
                .context("GitHub publication label is undeclared")?;
            anyhow::ensure!(
                directory
                    .hash
                    .unwrap_or(!label.to_ascii_lowercase().starts_with("cache")),
                "GitHub publication requires CSV capture for {label}"
            );
            let path = Utf8PathBuf::try_from(crate::path_safety::resolve_path(
                config.get_path(root, &label)?.as_std_path(),
                true,
            )?)?;
            selected.push((label, path));
        }
        if metadata.is_some() {
            let project = crate::ordinary_manifest::project_metadata(root, "github", title)?;
            crate::github_manifest::project_preflight(root, &project)?;
            for previous in &metadata_paths {
                anyhow::ensure!(
                    !crate::path_safety::portable_paths_overlap(previous, &project),
                    "GitHub manifest namespaces overlap"
                );
            }
            for label in config.directories.keys() {
                let source = Utf8PathBuf::try_from(crate::path_safety::resolve_path(
                    config.get_path(root, label)?.as_std_path(),
                    true,
                )?)?;
                anyhow::ensure!(
                    !crate::path_safety::portable_paths_overlap(&source, &project),
                    "GitHub manifest metadata overlaps a declared resource"
                );
            }
            metadata_paths.push(project);
        }
        let spec = Spec {
            metadata,
            title: title.clone(),
            routing,
            prefix: definition.path,
            append: definition.path_append_label.unwrap_or(true),
            latest: matches!(definition.structure, Some(crate::restore::Layout::Latest)),
            strategy,
            inspection: inspection.into(),
            always: send.cue.as_deref() == Some("always"),
            labels: selected,
        };
        // Version suffix is constant across selected labels, so this catches
        // planned namespace aliases before the actual release version is known.
        let mut names = BTreeSet::from([
            folded("manifest.zip"),
            folded("VERSION.zip"),
            folded("CHANGELOG.zip"),
        ]);
        if spec.metadata.is_some() {
            names.insert(folded(crate::github_manifest::ASSET));
        }
        for (label, _) in &spec.labels {
            for empty in [false, true] {
                anyhow::ensure!(
                    names.insert(folded(&name(&spec, label, "v0.0.1", empty)?)),
                    "Configured GitHub asset namespace collision"
                );
            }
        }
        specs.push(spec);
    }
    Ok(specs)
}
/// Freeze all security-sensitive routing before hooks: repository, client, token,
/// expanded release tag and target branch. Read-only requests check that a missing
/// Release's `branch` exists and that no conflicting tag exists; nothing is written.
pub(crate) fn capture(
    root: &Utf8Path,
    specs: Vec<Spec>,
    environment: &crate::run_environment::RunEnvironment,
    templates: &crate::template::Templates,
) -> anyhow::Result<Vec<Target>> {
    let mut connections = std::collections::BTreeMap::<_, (String, GithubReleaseClient)>::new();
    let mut tags = BTreeSet::new();
    let mut targets = Vec::new();
    for spec in specs {
        let tag = release_tag(&spec.title, &spec.routing, templates)?;
        let route = (spec.routing.repo.clone(), spec.routing.token.clone());
        let (repository, mut client) = match connections.entry(route) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.get().clone(),
            std::collections::btree_map::Entry::Vacant(entry) => entry
                .insert(connection(
                    root,
                    environment,
                    spec.routing.repo.as_deref(),
                    spec.routing.token.as_deref(),
                )?)
                .clone(),
        };
        anyhow::ensure!(
            tags.insert((repository.to_ascii_lowercase(), tag.clone())),
            "Configured GitHub titles resolve to the same Release tag"
        );
        // As in projr, `branch` (and `@branch`) matter only when the Release is missing.
        let mut branch_release = None;
        if let Some(branch) = spec.routing.branch.as_deref() {
            branch_release = client.release_note(&tag)?.map(|(id, _)| id);
            if branch_release.is_none() {
                let branch = if branch == "@branch" {
                    templates.raw_branch()?
                } else {
                    branch.to_owned()
                };
                client.release_target(&branch, &tag)?;
                client = client.with_target_branch(Some(branch));
            }
        }
        targets.push(Target {
            spec,
            client,
            tag,
            repository,
            branch_release,
            created: None,
            generation: None,
        });
    }
    Ok(targets)
}
const PENDING_NOTE: &str = "Created by projcli before build ";
fn pending_note(version: &str) -> String {
    format!(
        "{PENDING_NOTE}{version}. That build has not finished publishing, so this release may be empty or incomplete."
    )
}
/// Create each missing Release once all read-only preflight checks have passed and
/// before any hook, as projr does (SATVILab/projr@5f915ef `R/dest-send-prepare.R:1-59`,
/// `R/build.R`). The new Release notes that a build is pending; a later failure
/// leaves it in place (possibly empty) and is never rolled back or deleted. An
/// existing Release still carrying a pending note (from an earlier failed build) is
/// also marked, so the next successful publication replaces that note. Every
/// Release to create must have a token before the first is created. Created tags are
/// appended to `created` as each one succeeds. Push-first builds and retries
/// verify the original latest catalog before any creation.
pub(crate) fn prepare_releases(
    targets: &mut [Target],
    version: &str,
    created: &mut Vec<crate::attempt_log::CreatedRelease>,
    push_first: bool,
) -> anyhow::Result<()> {
    let mut missing = Vec::new();
    for (index, target) in targets.iter_mut().enumerate() {
        match target.client.release_note(&target.tag)? {
            None => {
                anyhow::ensure!(
                    target.generation.is_none(),
                    "GitHub latest Release {} is missing",
                    target.tag
                );
                anyhow::ensure!(
                    target.branch_release.is_none(),
                    "GitHub Release {} disappeared after branch preflight",
                    target.tag
                );
                missing.push(index);
            }
            Some((id, note)) => {
                if target.spec.latest && (push_first || target.generation.is_some()) {
                    anyhow::ensure!(
                        target.generation.is_some(),
                        "GitHub latest Release {} appeared after preflight",
                        target.tag
                    );
                    let mut assets = target.unclaimed_assets(id)?;
                    target.check_generation(id, &mut assets)?;
                }
                if note.starts_with(PENDING_NOTE) {
                    target.created = Some(id);
                }
            }
        }
    }
    anyhow::ensure!(
        missing
            .iter()
            .all(|index| targets[*index].client.has_token()),
        "Creating a GitHub Release requires a token with write access to the destination repository"
    );
    for index in missing {
        let target = &mut targets[index];
        let id = target
            .client
            .create_release(&target.tag, &pending_note(version))
            .with_context(|| format!("Cannot create GitHub Release {}", target.tag))?;
        target.created = Some(id);
        if push_first && target.spec.latest {
            target.generation = Some(generation(id, &mut [])?);
        }
        created.push(crate::attempt_log::CreatedRelease {
            repository: target.repository.clone(),
            tag: target.tag.clone(),
        });
    }
    Ok(())
}
/// Read the project version advertised by a Release's `VERSION.zip` (projr
/// `R/get.R:354-392`, SATVILab/projr@5f915ef). `None` means no Release or no assets; populated Releases
/// without a valid `Project:` line are errors. Read-only.
pub(crate) fn project_version(
    client: &GithubReleaseClient,
    tag: &str,
) -> anyhow::Result<Option<String>> {
    let Some(assets) = client.assets_if_exists(tag)? else {
        return Ok(None);
    };
    let names: BTreeSet<String> = assets.into_iter().map(|asset| asset.name).collect();
    if names.is_empty() {
        return Ok(None);
    }
    let temporary = tempfile::Builder::new()
        .prefix("proj-version-check-")
        .tempdir_in(fs::canonicalize(std::env::temp_dir())?)?;
    let stage =
        Utf8Path::from_path(temporary.path()).context("Version staging path must be UTF-8")?;
    metadata(client, tag, MetadataKind::Version, stage, &names)?;
    let version = crate::publication::project_version(&stage.join("VERSION"))?;
    temporary.close()?;
    version.map(Some).context(
        "The destination contains files but has no valid project VERSION; inspect it for an incomplete upload before retrying",
    )
}
/// Shared frozen GitHub connection policy; never installs credentials.
pub(crate) fn connection(
    root: &Utf8Path,
    environment: &crate::run_environment::RunEnvironment,
    repository_override: Option<&str>,
    token_name: Option<&str>,
) -> anyhow::Result<(String, GithubReleaseClient)> {
    let api = environment
        .text("GITHUB_API_URL")
        .unwrap_or("https://api.github.com");
    let repository = crate::restore::repository_in(root, repository_override, api, environment)?;
    let token = crate::git::github_api_token(environment, api, token_name, true)?;
    Ok((
        repository.clone(),
        GithubReleaseClient::new(&repository, api, token)?,
    ))
}

/// projr's cooperative manifest writer claim (SATVILab/projr@ab3ce8a:R/remote-versions.R:34-52).
const MANIFEST_LOCK: &str = "projr-manifest.lock";

/// Claims the manifest writer lock with a non-overwriting upload and returns the
/// claimed asset ID. GitHub accepts only one asset per name, so an existing claim
/// means another writer is active. A missing Release is not created here (that
/// would leave an empty Release if preparation then failed); it has no manifest
/// to protect, and the first upload creates it.
fn claim_manifest_lock(target: &Target) -> anyhow::Result<Option<u64>> {
    if target.client.release_note(&target.tag)?.is_none() {
        return Ok(None);
    }
    let mut claim = tempfile::Builder::new()
        .prefix("proj-manifest-lock-")
        .tempfile_in(fs::canonicalize(std::env::temp_dir())?)?;
    let nonce = format!(
        "{:?}{}{}",
        std::time::SystemTime::now(),
        std::process::id(),
        claim.path().display()
    );
    writeln!(claim, "{}", blake3::hash(nonce.as_bytes()).to_hex())?;
    let path = Utf8Path::from_path(claim.path()).context("Lock staging path must be UTF-8")?;
    let claimed = target
        .client
        .upload_asset(&target.tag, MANIFEST_LOCK, path, false)
        .with_context(|| {
            format!(
                "Could not claim {MANIFEST_LOCK} at {}; retry after the active writer finishes",
                target.tag
            )
        })?;
    Ok(Some(claimed.id))
}

fn metadata(
    client: &GithubReleaseClient,
    tag: &str,
    kind: MetadataKind,
    stage: &Utf8Path,
    assets: &BTreeSet<String>,
) -> anyhow::Result<()> {
    let (name, member) = kind.names();
    if !assets.contains(name) {
        return Ok(());
    }
    let archive = stage.join(format!("{name}.download"));
    client.download_asset(stage, tag, name, &archive, 128 * 1024 * 1024)?;
    let extracted = crate::github_zip::extract_zip(&archive, 128 * 1024 * 1024)?;
    let result = (|| -> anyhow::Result<()> {
        let root =
            Utf8Path::from_path(extracted.path()).context("Metadata staging path must be UTF-8")?;
        if matches!(kind, MetadataKind::Manifest) {
            return crate::github_zip::install_manifest_tree(root, stage);
        }
        let entries = fs::read_dir(root)?.collect::<Result<Vec<_>, _>>()?;
        anyhow::ensure!(
            entries.len() == 1
                && entries[0].file_name() == std::ffi::OsStr::new(member)
                && entries[0].file_type()?.is_file(),
            "GitHub metadata ZIP must contain exactly {member}"
        );
        fs::copy(root.join(member), stage.join(member))?;
        Ok(())
    })();
    let cleanup = extracted.close();
    match (result, cleanup) {
        (Err(error), Err(cleanup)) => {
            Err(error.context(format!("Metadata cleanup also failed: {cleanup:#}")))
        }
        (Err(error), Ok(())) => Err(error),
        (Ok(()), result) => result,
    }
}
fn archive_version(
    spec: &Spec,
    label: &str,
    asset: &str,
) -> anyhow::Result<Option<(String, bool)>> {
    let stem = crate::github_zip::directory_asset_name(
        spec.prefix.as_deref(),
        spec.append,
        label,
        GithubStructure::Latest,
        None,
        false,
    )?;
    let prefix = folded(&(stem.strip_suffix(".zip").unwrap().to_owned() + "-v"));
    let asset = folded(asset);
    let Some(version) = asset
        .strip_prefix(&prefix)
        .and_then(|value| value.strip_suffix(".ZIP"))
    else {
        return Ok(None);
    };
    let empty = version.ends_with("-EMPTY");
    let version = version.strip_suffix("-EMPTY").unwrap_or(version);
    if !version.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return Ok(None);
    }
    crate::local_remote::version_numbers(version)
        .context("Invalid numeric GitHub archive asset")?;
    Ok(Some((format!("v{version}"), empty)))
}
fn current_archive(spec: &Spec, label: &str, current: &str, asset: &str) -> anyhow::Result<bool> {
    let Some((version, _)) = archive_version(spec, label, asset)? else {
        return Ok(false);
    };
    let numbers = crate::local_remote::version_numbers(&version).unwrap();
    let current =
        crate::local_remote::version_numbers(current).context("Invalid current archive version")?;
    Ok(crate::local_remote::compare_versions(&numbers, &current).is_eq())
}
// Only the current entry and newest eligible historical entry need physical
// bytes. Other versions remain untouched; no complete-history download.
fn newest_archive(
    spec: &Spec,
    label: &str,
    actual: &BTreeSet<String>,
) -> anyhow::Result<Option<(String, bool, String)>> {
    let mut entries = Vec::new();
    for asset in actual {
        if let Some((version, empty)) = archive_version(spec, label, asset)? {
            anyhow::ensure!(
                *asset == name(spec, label, &version, empty)?,
                "Historical GitHub asset namespace alias"
            );
            entries.push((version, empty, asset.clone()));
        }
    }
    entries.sort_by(|a, b| {
        crate::local_remote::compare_versions(
            &crate::local_remote::version_numbers(&b.0).unwrap(),
            &crate::local_remote::version_numbers(&a.0).unwrap(),
        )
    });
    if entries.len() > 1 {
        anyhow::ensure!(
            !crate::local_remote::compare_versions(
                &crate::local_remote::version_numbers(&entries[0].0).unwrap(),
                &crate::local_remote::version_numbers(&entries[1].0).unwrap()
            )
            .is_eq(),
            "Newest GitHub archive has ambiguous numeric or full/empty variants"
        );
    }
    Ok(entries.into_iter().next())
}
fn mirror_path(
    stage: &Utf8Path,
    spec: &Spec,
    label: &str,
    version: &str,
    empty: bool,
) -> Utf8PathBuf {
    let path = stage.join(label);
    let path = if spec.latest {
        path
    } else {
        path.join(version)
    };
    if empty {
        Utf8PathBuf::from(format!("{path}-empty"))
    } else {
        path
    }
}
fn download_data(
    target: &Target,
    stage: &Utf8Path,
    asset: &str,
    destination: &Utf8Path,
    empty: bool,
) -> anyhow::Result<()> {
    fs::create_dir_all(
        destination
            .parent()
            .context("Mirror target has no parent")?,
    )?;
    crate::github_zip::download_directory(
        &target.client,
        stage,
        &target.tag,
        asset,
        destination,
        128 * 1024 * 1024,
        128 * 1024 * 1024,
        true,
        empty,
    )?;
    Ok(())
}
/// Prepare all data/metadata archives, then upload data before shared metadata.
/// Existing canonical data merges selected bytes, retaining remote-only files.
/// Replacement is delete-then-upload, with honest partial/uncertain failure.
pub(crate) fn publish(
    root: &Utf8Path,
    targets: &[Target],
    version: &str,
    frozen: Option<&Utf8Path>,
) -> anyhow::Result<()> {
    if targets.is_empty() {
        return Ok(());
    }
    let history = crate::manifest_store::read_project(frozen.unwrap_or(root))?;
    let mut prepared: Vec<Vec<(String, Option<tempfile::NamedTempFile>, bool)>> = Vec::new();
    let mut records: Vec<Option<crate::github_manifest::Prepared>> = Vec::new();
    let mut metadata_ids: Vec<Option<u64>> = Vec::new();
    let mut claimed: Vec<(&Target, u64)> = Vec::new();
    let result = (|| -> anyhow::Result<()> {
        for target in targets {
            let claim = claim_manifest_lock(target)?;
            if let Some(id) = claim {
                claimed.push((target, id));
            }
            let catalog = if let Some((id, _)) = target.client.release_note(&target.tag)? {
                let mut assets = target.client.assets_for_release(id)?;
                if target.generation.is_some() {
                    anyhow::ensure!(
                        claim.is_some() && assets.iter().any(|asset| asset.name == MANIFEST_LOCK && Some(asset.id) == claim),
                        "Missing GitHub latest writer claim on {}", target.tag
                    );
                }
                assets.retain(|asset| asset.name != MANIFEST_LOCK || Some(asset.id) != claim);
                target.check_generation(id, &mut assets)?;
                assets
            } else {
                anyhow::ensure!(
                    target.generation.is_none(),
                    "GitHub latest Release {} is missing",
                    target.tag
                );
                Vec::new()
            };
            let mut actual = BTreeSet::new();
            for asset in &catalog {
                anyhow::ensure!(
                    actual.insert(asset.name.clone()),
                    "GitHub asset catalog contains duplicate names"
                );
            }
            let mut expected = vec![
                "manifest.zip".to_owned(),
                "VERSION.zip".to_owned(),
                "CHANGELOG.zip".to_owned(),
            ];
            if target.spec.metadata.is_some() {
                expected.push(crate::github_manifest::ASSET.into());
            }
            for (label, _) in &target.spec.labels {
                expected.push(name(&target.spec, label, version, false)?);
                expected.push(name(&target.spec, label, version, true)?);
            }
            for planned in &expected {
                for existing in &actual {
                    anyhow::ensure!(
                        planned == existing || folded(planned) != folded(existing),
                        "GitHub asset namespace alias: {planned}"
                    );
                }
            }
            for (label, _) in &target.spec.labels {
                for existing in &actual {
                    anyhow::ensure!(
                        target.spec.latest
                            || !current_archive(&target.spec, label, version, existing)?
                            || *existing == name(&target.spec, label, version, false)?
                            || *existing == name(&target.spec, label, version, true)?,
                        "Current GitHub archive already exists with another numeric spelling; no upload performed"
                    );
                }
                if label == "output-r-data" {
                    let legacy = crate::github_zip::directory_asset_name(
                        target.spec.prefix.as_deref(),
                        target.spec.append,
                        "data",
                        GithubStructure::Latest,
                        None,
                        false,
                    )?;
                    let canonical = crate::github_zip::directory_asset_name(
                        target.spec.prefix.as_deref(),
                        target.spec.append,
                        label,
                        GithubStructure::Latest,
                        None,
                        false,
                    )?;
                    if folded(&legacy) != folded(&canonical) {
                        let prefix = legacy.strip_suffix(".zip").unwrap().to_owned() + "-v";
                        let empty = legacy.strip_suffix(".zip").unwrap().to_owned() + "-empty.zip";
                        anyhow::ensure!(
                            !actual.iter().any(|name| if target.spec.latest {
                                folded(name) == folded(&legacy) || folded(name) == folded(&empty)
                            } else {
                                folded(name).starts_with(&folded(&prefix))
                            }),
                            "Legacy GitHub data namespace requires explicit migration"
                        );
                    }
                }
            }
            let temporary = tempfile::Builder::new()
                .prefix("proj-github-publication-")
                .tempdir_in(fs::canonicalize(std::env::temp_dir())?)?;
            let owner = Utf8Path::from_path(temporary.path())
                .context("GitHub staging path must be UTF-8")?;
            let stage_path = owner.join("mirror");
            fs::create_dir(&stage_path)?;
            let stage = stage_path.as_path();
            let bundle = owner.join("bundle");
            prepared.push(Vec::new());
            records.push(None);
            metadata_ids.push(
                catalog
                    .iter()
                    .find(|asset| asset.name == crate::github_manifest::ASSET)
                    .map(|asset| asset.id),
            );
            let uploads = prepared.last_mut().unwrap();
            let result = (|| -> anyhow::Result<()> {
                if target.spec.metadata.is_some() {
                    if actual.contains(crate::github_manifest::ASSET) {
                        crate::github_manifest::download(
                            &target.client,
                            &target.tag,
                            owner,
                            &bundle,
                        )?;
                    } else {
                        fs::create_dir(&bundle)?;
                    }
                }
                let mut materialized = BTreeSet::new();
                metadata(
                    &target.client,
                    &target.tag,
                    MetadataKind::Manifest,
                    stage,
                    &actual,
                )?;
                metadata(
                    &target.client,
                    &target.tag,
                    MetadataKind::Version,
                    stage,
                    &actual,
                )?;
                let rows = crate::manifest_store::read_or_legacy(
                    &stage.join("manifests"),
                    &stage.join("manifest.csv"),
                )?;
                let versions = crate::publication::version_entries(&stage.join("VERSION"))?;
                anyhow::ensure!(
                    !target
                        .spec
                        .labels
                        .iter()
                        .any(|(label, _)| label == "output-r-data")
                        || !versions
                            .iter()
                            .any(|(label, _)| label.eq_ignore_ascii_case("data")),
                    "Legacy GitHub data advertisement requires explicit migration"
                );
                for (label, _) in &target.spec.labels {
                    let full = name(&target.spec, label, version, false)?;
                    let empty = name(&target.spec, label, version, true)?;
                    anyhow::ensure!(
                        !(actual.contains(&full) && actual.contains(&empty)),
                        "Both full and empty GitHub assets exist for {label}; no replacement performed"
                    );
                    let exists = actual.contains(&full) || actual.contains(&empty);
                    if exists {
                        let is_empty = actual.contains(&empty);
                        let path = mirror_path(stage, &target.spec, label, version, is_empty);
                        download_data(
                            target,
                            stage,
                            if is_empty { &empty } else { &full },
                            &path,
                            is_empty,
                        )?;
                        materialized.insert(path);
                    }
                    if !target.spec.latest {
                        if let Some((latest, empty, asset)) =
                            newest_archive(&target.spec, label, &actual)?
                        {
                            let path = mirror_path(stage, &target.spec, label, &latest, empty);
                            if !path.try_exists()? {
                                let eligible = target.spec.inspection != "none"
                                    && !matches!(target.spec.strategy, StoreStrategy::UploadAll)
                                    && !(target.spec.always && !exists)
                                    && crate::publication::archive_history(
                                        &rows, &versions, &history, label, version, &latest,
                                    )
                                    .is_some();
                                if eligible {
                                    download_data(target, stage, &asset, &path, empty)?;
                                    materialized.insert(path.clone());
                                } else {
                                    // Catalog-only placeholder: the shared eligibility
                                    // check must reject it before reading its bytes.
                                    fs::create_dir_all(&path)?;
                                }
                            }
                        }
                    }
                }
                let mirror = crate::publication::staging_target(
                    stage.into(),
                    target.spec.labels.clone(),
                    !target.spec.latest,
                    target.spec.strategy,
                    target.spec.always,
                    &target.spec.inspection,
                );
                let effects = crate::publication::publish_local(
                    root,
                    &[mirror],
                    version,
                    None,
                    frozen,
                    None,
                )?;
                for label in &effects {
                    let full = mirror_path(stage, &target.spec, &label, version, false);
                    let empty_path = mirror_path(stage, &target.spec, &label, version, true);
                    let empty = empty_path.try_exists()?;
                    let data = if empty { &empty_path } else { &full };
                    let files = crate::manifest::inventory_directory(data, false)?
                        .into_iter()
                        .collect();
                    // Validate the FINAL union through our own extractor before
                    // enqueueing; local/native names can still alias in a ZIP.
                    let (zip, is_empty) = crate::github_zip::recorded_directory_zip(data, &files)?;
                    anyhow::ensure!(
                        empty == is_empty,
                        "Prepared GitHub empty variant disagrees with its file set"
                    );
                    let asset = name(&target.spec, &label, version, empty)?;
                    uploads.push((asset.clone(), Some(zip), true));
                    let obsolete = name(&target.spec, &label, version, !empty)?;
                    if actual.contains(&obsolete) {
                        uploads.push((obsolete, None, false));
                    }
                }
                if let Some(policy) = &target.spec.metadata {
                    let versions = crate::publication::version_entries(&stage.join("VERSION"))?;
                    let mut directories = Vec::new();
                    let mut payloads = Vec::new();
                    for (label, _) in &target.spec.labels {
                        let full = mirror_path(stage, &target.spec, label, version, false);
                        let empty = mirror_path(stage, &target.spec, label, version, true);
                        let advertised = versions
                            .iter()
                            .find(|(key, _)| key == label)
                            .map(|(_, value)| value.clone());
                        let (data, empty, data_version) = if full.try_exists()? {
                            (full, false, version.to_owned())
                        } else if empty.try_exists()? {
                            (empty, true, version.to_owned())
                        } else {
                            anyhow::ensure!(
                                !target.spec.latest,
                                "Latest GitHub payload is missing after preparation"
                            );
                            let selected = advertised
                                .as_deref()
                                .context("Reused GitHub archive has no data version")?
                                .trim_end_matches('*');
                            let selected = crate::local_remote::select_version(
                                stage,
                                label,
                                crate::local_remote::LocalStructure::Archive,
                                Some(selected),
                                true,
                            )?;
                            (selected.path, selected.empty, selected.version)
                        };
                        let asset = name(&target.spec, label, &data_version, empty)?;
                        // A catalog-only directory is never evidence of payload bytes.
                        if !effects.contains(label) && !materialized.contains(&data) {
                            anyhow::ensure!(
                                actual.contains(&asset),
                                "Reused GitHub payload asset is missing"
                            );
                            download_data(target, stage, &asset, &data, empty)?;
                            materialized.insert(data.clone());
                        }
                        let directory = if effects.contains(label) {
                            let zip = uploads
                                .iter()
                                .find(|(name, _, _)| name == &asset)
                                .and_then(|(_, zip, _)| zip.as_ref())
                                .context("Prepared GitHub payload ZIP is missing")?;
                            crate::github_manifest::observe_zip(zip, label, empty)?
                        } else {
                            crate::ordinary_manifest::observe(&data, label)?
                        };
                        directories.push(directory);
                        payloads.push(crate::github_manifest::Payload {
                            label: label.clone(),
                            inventory_hash: String::new(),
                            asset,
                            empty,
                            advertised_version: advertised,
                            tree: None,
                        });
                    }
                    let project = crate::ordinary_manifest::project_metadata(
                        root,
                        "github",
                        &target.spec.title,
                    )?;
                    let (record, zip) = crate::github_manifest::prepare(
                        root,
                        &project,
                        &bundle,
                        policy,
                        &target.repository,
                        &target.tag,
                        version,
                        target.spec.latest,
                        directories,
                        payloads,
                    )?;
                    *records.last_mut().unwrap() = Some(record);
                    // Enqueued below legacy metadata, after all data ZIPs.
                    if let Some(zip) = zip {
                        uploads.push((crate::github_manifest::ASSET.into(), Some(zip), true));
                    }
                }
                for kind in [MetadataKind::Manifest, MetadataKind::Version] {
                    uploads.push((
                        kind.names().0.into(),
                        Some(crate::github_zip::metadata_zip(stage, kind)?),
                        true,
                    ));
                }
                if stage.join("CHANGELOG.md").try_exists()? {
                    uploads.push((
                        "CHANGELOG.zip".into(),
                        Some(crate::github_zip::metadata_zip(
                            stage,
                            MetadataKind::Changelog,
                        )?),
                        true,
                    ));
                }
                if target.spec.metadata.is_some() {
                    if let Some(position) = uploads
                        .iter()
                        .position(|(name, _, _)| name == crate::github_manifest::ASSET)
                    {
                        let bundle = uploads.remove(position);
                        uploads.push(bundle);
                    }
                }
                Ok(())
            })();
            let cleanup_path = temporary.path().to_owned();
            let cleanup = match crate::fs_utils::prepare_owned_cleanup(&cleanup_path) {
                Ok(()) => temporary
                    .close()
                    .map_err(anyhow::Error::from)
                    .with_context(|| {
                        format!(
                            "Metadata staging cleanup failed at {}",
                            cleanup_path.display()
                        )
                    }),
                Err(error) => {
                    let retained = temporary.keep();
                    Err(error.context(format!(
                        "Metadata staging retained at {}",
                        retained.display()
                    )))
                }
            };
            match (result, cleanup) {
                (Err(error), Err(cleanup)) => {
                    return Err(
                        error.context(format!("Metadata staging cleanup also failed: {cleanup}"))
                    );
                }
                (Err(error), Ok(())) => return Err(error),
                (Ok(()), Err(error)) => return Err(error),
                (Ok(()), Ok(())) => {}
            }
        }
        for (index, (target, uploads)) in targets.iter().zip(&prepared).enumerate() {
            for (name, zip, replace) in uploads {
                let result = if let Some(zip) = zip {
                    let source = Utf8Path::from_path(zip.path())
                        .context("ZIP staging path must be UTF-8")?;
                    if target.spec.metadata.is_some() && name == crate::github_manifest::ASSET {
                        target.client.replace_observed_asset(
                            &target.tag,
                            name,
                            source,
                            metadata_ids[index],
                        )
                    } else if *replace {
                        target.client.replace_asset(&target.tag, name, source, true)
                    } else {
                        target.client.upload_asset(&target.tag, name, source, true)
                    }
                    .map(|_| ())
                } else {
                    target.client.delete_asset(&target.tag, name)
                };
                result.with_context(|| {
                    format!(
                        "GitHub Release {} may be partially published; inspect before retry",
                        target.tag
                    )
                })?;
            }
        }
        for record in records.iter().flatten() {
            record.finish_full(root).context("GitHub remote writes completed, but project full history may be incomplete; inspect before retry")?;
        }
        for record in records.iter().flatten() {
            record.finish_reference(root).context("GitHub full metadata completed, but project references may be incomplete; inspect before retry")?;
        }
        Ok(())
    })();
    let mut failures = Vec::new();
    for (target, id) in claimed {
        if let Err(error) =
            target
                .client
                .delete_asset_expected(&target.tag, MANIFEST_LOCK, Some(id))
        {
            failures.push(format!(
                "{MANIFEST_LOCK} on {} was not released ({error:#}); delete it after inspection",
                target.tag
            ));
        }
    }
    for uploads in prepared {
        for (_, zip, _) in uploads {
            if let Some(zip) = zip {
                let path = zip.path().to_owned();
                if let Err(error) = zip.close() {
                    failures.push(format!("{}: {error}", path.display()));
                }
            }
        }
    }
    for record in records.into_iter().flatten() {
        if let Err(error) = record.close() {
            failures.push(format!("Private GitHub record cleanup: {error:#}"));
        }
    }
    if !failures.is_empty() {
        return Err(result
            .err()
            .unwrap_or_else(|| anyhow::anyhow!("GitHub publication completed"))
            .context(format!("Cleanup failed: {}", failures.join("; "))));
    }
    if result.is_ok() {
        // Replace the pending note on Releases this build created. The files are
        // already published, so a failed note update is reported, not fatal.
        for target in targets {
            if let Some(id) = target.created
                && let Err(error) = target
                    .client
                    .set_release_note(id, &format!("Published by projcli build {version}."))
            {
                eprintln!(
                    "Warning: GitHub Release {} was published but its pending note was not replaced ({error:#})",
                    target.tag
                );
            }
        }
    }
    result
}
