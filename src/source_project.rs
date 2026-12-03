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
    /// Read only the producer's configuration and version. The consumer's run context
    /// and environment profiles never select a producer profile.
    pub(crate) fn open(consumer: &Utf8Path, definition: &Definition) -> Result<Self> {
        let path = definition
            .path
            .as_ref()
            .context("A dev source requires a local producer path")?;
        let root = physical(&if path.is_absolute() {
            path.clone()
        } else {
            consumer.join(path)
        })?;
        anyhow::ensure!(
            path_safety::portable_path_key(consumer) != path_safety::portable_path_key(&root),
            "A producer project cannot be the consumer checkout"
        );
        anyhow::ensure!(
            root.is_dir() && yml::base_configuration_path(&root)?.is_some(),
            "Producer path is not the root of a projr project: {root}"
        );
        check_claim(&root)?;
        let profile = match &definition.profile {
            Some(Profiles::One(value)) => value.clone(),
            Some(Profiles::Many(values)) => values.join(","),
            None => profile::configured_profiles(&root)?.projr.join(","),
        };
        let profiles = run_context::select_profiles(Some(&profile), &root)?;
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
        let stage = paths::version_stage(
            &config.build_root(&root)?,
            checkout_version.as_ref().map(|_| &version),
        );
        let stage = physical(&stage)?;
        anyhow::ensure!(
            stage != root && stage.starts_with(&root),
            "Producer dev staging must be inside its checkout"
        );
        Ok(Self {
            root,
            stage,
            version,
            checkout_version,
            config,
        })
    }

    /// The producer's captured development version, including its leading v.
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
        let dir = physical(&self.stage.join(label))?;
        match fs::symlink_metadata(&dir) {
            Ok(metadata) if metadata.is_dir() => Ok(Some(dir)),
            Ok(_) => anyhow::bail!("Producer dev output is not a directory: {dir}"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => {
                Err(error).with_context(|| format!("Cannot inspect producer dev output {dir}"))
            }
        }
    }

    /// Refuse to install raw inputs into or over any part of the producer.
    pub(crate) fn check_destination(&self, path: &Utf8Path) -> Result<()> {
        anyhow::ensure!(
            !path_safety::portable_paths_overlap(&self.root, &physical(path)?),
            "Raw-input destination overlaps the producer project"
        );
        Ok(())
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
