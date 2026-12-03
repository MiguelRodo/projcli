//! Read a local producer's current development output without executing its project.
use crate::{ProjVersion, get, path_safety, paths, profile, run_context, version, yml};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::fs;

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum Profiles {
    One(String),
    Many(Vec<String>),
}

/// A projr producer registration. This slice selects only local development reads.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Definition {
    path: Option<Utf8PathBuf>,
    repo: Option<String>,
    profile: Option<Profiles>,
    stage: Option<String>,
    get: Option<Map<String, Value>>,
}

impl Definition {
    /// Parse a registered definition without accessing either project.
    pub(crate) fn parse(value: &Value) -> Result<Self> {
        let definition: Self = serde_json::from_value(value.clone())?;
        anyhow::ensure!(
            definition.path.is_some() != definition.repo.is_some(),
            "A project remote requires exactly one of path and repo"
        );
        anyhow::ensure!(
            definition
                .path
                .as_ref()
                .is_none_or(|path| !path.as_str().trim().is_empty()),
            "A producer project path must be nonempty"
        );
        anyhow::ensure!(
            matches!(definition.stage.as_deref(), None | Some("output" | "dev")),
            "A project remote stage must be output or dev"
        );
        anyhow::ensure!(
            definition.path.is_some() || (!definition.is_dev() && definition.profile.is_none()),
            "A project remote requires path to select stage: dev or a producer profile"
        );
        if let Some(get) = &definition.get {
            crate::source::check_fetch(get, "project remote get")?;
        }
        Ok(definition)
    }

    fn path_from(&self, consumer: &Utf8Path) -> Result<Utf8PathBuf> {
        let path = self
            .path
            .as_ref()
            .context("A dev source requires a local producer path")?;
        Ok(consumer.join(path))
    }

    /// Whether the definition selects a local producer's preview output.
    pub(crate) fn is_dev(&self) -> bool {
        self.stage.as_deref() == Some("dev")
    }
}

fn physical(path: &Utf8Path) -> Result<Utf8PathBuf> {
    Utf8PathBuf::try_from(path_safety::resolve_path(path.as_std_path(), true)?)
        .context("Producer project path must be UTF-8")
}

/// One captured producer checkout, profile, and development working directory.
pub(crate) struct Producer {
    root: Utf8PathBuf,
    stage: Utf8PathBuf,
    version: ProjVersion,
    checkout_version: Option<ProjVersion>,
    config: yml::ValidatedConfig,
}

impl Producer {
    /// Open the producer's configuration and version, protecting its entire checkout
    /// from writes by any source selected by the consumer.
    pub(crate) fn open(root: Utf8PathBuf, definition: &Definition) -> Result<Self> {
        anyhow::ensure!(root.is_dir(), "Producer path is not a directory: {root}");
        check_claim(&root)?;
        for directory in profile::CONFIG_DIRS {
            physical(&root.join(directory))?;
        }
        anyhow::ensure!(
            checked_config(&root, "default")?,
            "Producer path is not the root of a projr project: {root}"
        );
        checked_config(&root, "local")?;
        let profile = match &definition.profile {
            Some(Profiles::One(value)) => value.clone(),
            Some(Profiles::Many(values)) => values.join(","),
            None => profile::configured_profiles(&root)?.projr.join(","),
        };
        let profiles = run_context::select_profiles(Some(&profile), &root)?;
        for profile in &profiles {
            checked_config(&root, profile)?;
        }
        let raw = yml::get_combined_yml(Some(&profiles.join(",")), &root)?;
        let config = crate::restore::projected_config(&raw, &root)?;
        let checkout_version = version::checkout_version(&root)?;
        let initial = checkout_version.clone().unwrap_or(ProjVersion {
            major: 0,
            minor: 0,
            patch: 1,
            dev: 0,
        });
        let (version, _) = run_context::version_plan(initial, crate::build::BuildMode::Dev)?;
        let build_root = physical(&config.build_root(&root)?)?;
        anyhow::ensure!(
            build_root.starts_with(&root),
            "Producer dev staging must be inside its checkout"
        );
        let mut stage = physical(&paths::version_stage(
            &build_root,
            checkout_version.as_ref().map(|_| &version),
        ))?;
        let mut version = version;
        // projr previews retain the exact checkout version, including a release
        // number. Prefer the projcli preview when both stages exist.
        if let Some(checkout) = &checkout_version
            && checkout != &version
            && !yml::configuration_entry_exists(&stage)?
        {
            let native = physical(&paths::version_stage(&build_root, Some(checkout)))?;
            if yml::configuration_entry_exists(&native)? {
                stage = native;
                version = checkout.clone();
            }
        }
        Ok(Self {
            root,
            stage,
            version,
            checkout_version,
            config,
        })
    }

    /// Version of the chosen producer preview directory, including its leading v.
    pub(crate) fn version(&self) -> String {
        self.version.cache_key()
    }

    /// Locate a selected generated output in the captured stage, never in the final tree.
    /// Absence is distinct from an empty, existing output directory.
    pub(crate) fn directory(&self, label: &str) -> Result<Option<Utf8PathBuf>> {
        let Some(label) = self
            .config
            .directories
            .keys()
            .find(|key| key.eq_ignore_ascii_case(label))
        else {
            return Ok(None);
        };
        if !paths::is_managed_output(label) {
            return Ok(None);
        }
        let directory = physical(&self.stage.join(label))?;
        if label == "docs" && !yml::configuration_entry_exists(&directory)? {
            // Native projr uses the configured project-relative docs path.
            let configured = self.config.get_path(&self.root, label)?;
            if let Some(relative) = docs_suffix(&configured, &self.root)? {
                anyhow::ensure!(
                    self.config.directories.keys().all(|key| {
                        key == "docs"
                            || !paths::is_managed_output(key)
                            || !path_safety::portable_paths_overlap(Utf8Path::new(key), &relative)
                    }),
                    "Producer's native docs path overlaps another staged output"
                );
                let native = physical(&self.stage.join(relative))?;
                anyhow::ensure!(
                    native.starts_with(&self.stage),
                    "Producer docs staging must be inside its preview directory"
                );
                return existing_directory(native);
            }
        }
        existing_directory(directory)
    }

    /// Check for a producer writer or version transition after staging the reads.
    pub(crate) fn finish(&self) -> Result<()> {
        check_claim(&self.root)?;
        anyhow::ensure!(
            version::checkout_version(&self.root)? == self.checkout_version,
            "Producer version changed while reading dev outputs"
        );
        Ok(())
    }
}

/// Resolve a producer's path before checking all consumer destinations.
pub(crate) fn root(
    consumer: &Utf8Path,
    definition: &Definition,
    destinations: &[Utf8PathBuf],
) -> Result<Utf8PathBuf> {
    let root = physical(&definition.path_from(consumer)?)?;
    check_destinations(consumer, &root, destinations)?;
    Ok(root)
}

/// Protect an offline producer from writes made by a different source.
/// Resolve its identity without opening its configuration or output files.
pub(crate) fn protect(
    consumer: &Utf8Path,
    definition: &Definition,
    destinations: &[Utf8PathBuf],
) -> Result<()> {
    let root = offline_identity(definition.path_from(consumer)?)?;
    check_destinations(consumer, &root, destinations)
}

fn docs_suffix(path: &Utf8Path, root: &Utf8Path) -> Result<Option<Utf8PathBuf>> {
    let configured = lexical(Utf8Path::new(&path_safety::tool_path_text(path)?));
    let root_text = path_safety::tool_path_text(root)?;
    let root_path = Utf8Path::new(&root_text);
    if let Ok(suffix) = configured.strip_prefix(root_path) {
        return Ok((!suffix.as_str().is_empty()).then(|| suffix.to_owned()));
    }
    // Verify just the candidate checkout prefix when its native case differs.
    let mut parts = configured.components();
    let mut prefix = Utf8PathBuf::new();
    for _ in root_path.components() {
        let Some(part) = parts.next() else {
            return Ok(None);
        };
        prefix.push(part.as_str());
    }
    let suffix = parts.as_path();
    if !suffix.as_str().is_empty()
        && path_safety::portable_path_key(&prefix) == path_safety::portable_path_key(root_path)
        && physical(&prefix).is_ok_and(|path| path == root)
    {
        return Ok(Some(suffix.to_owned()));
    }
    Ok(None)
}

// Normalize an absolute spelling without reading the configured final tree.
fn lexical(path: &Utf8Path) -> Utf8PathBuf {
    use camino::Utf8Component;
    let mut normalized = Utf8PathBuf::new();
    for part in path.components() {
        match part {
            Utf8Component::CurDir => {}
            Utf8Component::ParentDir => {
                normalized.pop();
            }
            _ => normalized.push(part.as_str()),
        }
    }
    normalized
}

fn offline_identity(mut path: Utf8PathBuf) -> Result<Utf8PathBuf> {
    for _ in 0..40 {
        let fail = match path_safety::resolve_path(path.as_std_path(), false) {
            Ok(resolved) => return Ok(Utf8PathBuf::try_from(resolved)?),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                error
            }
            Err(error) => return Err(error),
        };
        // A dangling link still identifies a location that another fetch must
        // leave alone, even when the producer itself needs no read.
        let Some(link) = path.ancestors().find(|ancestor| {
            fs::symlink_metadata(ancestor).is_ok_and(|metadata| metadata.is_symlink())
                && !ancestor.exists()
        }) else {
            return Err(fail);
        };
        let target = Utf8PathBuf::try_from(fs::read_link(link)?)?;
        let parent = link.parent().context("Producer link has no parent")?;
        path = parent.join(target).join(path.strip_prefix(link)?);
    }
    anyhow::bail!("Too many links resolving the offline producer")
}

fn check_destinations(
    consumer: &Utf8Path,
    root: &Utf8Path,
    destinations: &[Utf8PathBuf],
) -> Result<()> {
    anyhow::ensure!(
        !path_safety::portable_path_key(consumer).starts_with(path_safety::portable_path_key(root)),
        "A producer project cannot contain the consumer checkout"
    );
    for destination in destinations {
        anyhow::ensure!(
            !path_safety::portable_paths_overlap(root, &physical(destination)?),
            "Raw-input destination overlaps the producer project"
        );
    }
    Ok(())
}

fn checked_config(root: &Utf8Path, name: &str) -> Result<bool> {
    let Some(path) = profile::existing_config(root, name)? else {
        return Ok(false);
    };
    physical(&path)?;
    anyhow::ensure!(
        fs::symlink_metadata(&path)?.is_file(),
        "Producer configuration is not a regular file: {path}"
    );
    Ok(true)
}

/// Recheck that an observed producer directory still exists and is link free.
pub(crate) fn require_directory(path: &Utf8Path) -> Result<()> {
    physical(path)?;
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("Cannot recheck producer dev output {path}"))?;
    anyhow::ensure!(
        metadata.is_dir(),
        "Producer dev output changed type: {path}"
    );
    Ok(())
}

fn existing_directory(dir: Utf8PathBuf) -> Result<Option<Utf8PathBuf>> {
    match fs::symlink_metadata(&dir) {
        Ok(metadata) if metadata.is_dir() => Ok(Some(dir)),
        Ok(_) => anyhow::bail!("Producer dev output is not a directory: {dir}"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(error).with_context(|| format!("Cannot inspect producer dev output {dir}"))
        }
    }
}

fn check_claim(root: &Utf8Path) -> Result<()> {
    let claim = root.join(".projr/build.lock");
    path_safety::validate_native_names(root, ".projr/build.lock", false)?;
    path_safety::resolve_path(claim.as_std_path(), true)?;
    anyhow::ensure!(
        !yml::configuration_entry_exists(&claim)?,
        "Producer has an active build claim: {root}"
    );
    Ok(())
}

/// Copy the observed producer bytes to a private stage and verify their inventory.
pub(crate) fn stage(
    path: &Utf8Path,
    destination: &Utf8Path,
    label: &str,
    files: &get::Files,
) -> Result<()> {
    anyhow::ensure!(
        get::copy_verified(path, destination, label, files)?,
        "Producer dev output changed while staging {label}"
    );
    Ok(())
}
