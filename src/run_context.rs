//! Captured path/version inputs shared by a build and its child CLI queries.
use crate::{BuildMode, ProjVersion, yml::ValidatedConfig};
use anyhow::Context;
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
};

/// Per-command pointer to a private, versioned run-context snapshot.
/// Values contain resource paths and version inputs, never the full environment.
pub const RUN_CONTEXT_ENV: &str = "PROJ_RUN_CONTEXT";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunContext {
    schema_version: u32,
    root: Utf8PathBuf,
    profiles: Vec<String>,
    /// Configured Quarto render profiles frozen before hooks (empty when QUARTO_PROFILE is set).
    #[serde(default)]
    quarto_profiles: Vec<String>,
    directories: BTreeMap<String, Utf8PathBuf>,
    directory_order: Vec<String>,
    safe_cache: Option<String>,
    path_format: crate::paths::PathFormat,
    active_version: ProjVersion,
    development: bool,
    render: Option<RenderContext>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RenderEngine {
    Quarto,
    RMarkdown,
    Bookdown,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RenderContext {
    engine: RenderEngine,
    pub(crate) document: Option<Utf8PathBuf>,
}

pub(crate) struct ContextFile(tempfile::NamedTempFile);

impl ContextFile {
    pub(crate) fn capture(
        root: &Utf8Path,
        config: &ValidatedConfig,
        profiles: Vec<String>,
        quarto_profiles: Vec<String>,
        directory_order: Vec<String>,
        active_version: ProjVersion,
        development: bool,
    ) -> anyhow::Result<Self> {
        let directories = config
            .directories
            .keys()
            .map(|label| Ok((label.clone(), config.get_path(root, label)?)))
            .collect::<anyhow::Result<_>>()?;
        let safe_cache = crate::paths::select_safe_cache(
            config
                .directories
                .iter()
                .map(|(label, directory)| (label.as_str(), directory.safe)),
            &directory_order,
        )?;
        let context = RunContext {
            schema_version: 5,
            root: root.to_owned(),
            profiles,
            quarto_profiles,
            directories,
            directory_order,
            safe_cache,
            path_format: config
                .settings
                .path_representation
                .unwrap_or(crate::paths::PathFormat::Auto),
            active_version,
            development,
            render: None,
        };
        Self::save(context)
    }

    fn save(context: RunContext) -> anyhow::Result<Self> {
        let temporary = std::env::temp_dir()
            .canonicalize()
            .context("Cannot resolve run-context temporary directory")?;
        let mut file = tempfile::NamedTempFile::new_in(temporary)
            .context("Cannot create private run context")?;
        for (label, cache) in &context.directories {
            if !label.to_ascii_lowercase().starts_with("cache") {
                continue;
            }
            let cache = crate::path_safety::resolve_path(cache.as_std_path(), true)?;
            anyhow::ensure!(
                !file.path().starts_with(cache),
                "Run context cannot be stored in disposable cache"
            );
        }
        serde_json::to_writer(file.as_file_mut(), &context).context("Cannot write run context")?;
        file.flush().context("Cannot flush run context")?;
        Ok(Self(file))
    }

    pub(crate) fn for_render(
        path: &std::ffi::OsStr,
        engine: RenderEngine,
        document: Option<&Utf8Path>,
    ) -> anyhow::Result<Self> {
        let mut context = read_context(std::path::Path::new(path))?;
        let document = document
            .map(|path| {
                let path = crate::path_safety::resolve_path(path.as_std_path(), false)?;
                anyhow::ensure!(path.is_file(), "Render document must be an existing file");
                Utf8PathBuf::from_path_buf(path)
                    .map_err(|_| anyhow::anyhow!("Render document path must be UTF-8"))
            })
            .transpose()?;
        context.render = Some(RenderContext { engine, document });
        Self::save(context)
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        self.0.path()
    }
}

fn inherited() -> anyhow::Result<Option<RunContext>> {
    let Some(path) = std::env::var_os(RUN_CONTEXT_ENV) else {
        return Ok(None);
    };
    read_context(std::path::Path::new(&path)).map(Some)
}

fn read_context(path: &std::path::Path) -> anyhow::Result<RunContext> {
    anyhow::ensure!(path.is_absolute(), "Run context path must be absolute");
    let metadata = fs::symlink_metadata(&path).context("Cannot inspect inherited run context")?;
    anyhow::ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "Run context must be a regular file"
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(1_048_577)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= 1_048_576,
        "Run context exceeds the supported size"
    );
    let context: RunContext =
        serde_json::from_slice(&bytes).context("Invalid inherited run context")?;
    anyhow::ensure!(
        context.schema_version == 5,
        "Unsupported run-context schema"
    );
    anyhow::ensure!(
        context.root.is_absolute() && context.root.is_dir(),
        "Invalid captured project root"
    );
    crate::path_safety::validate_directory_labels(context.directories.keys().map(String::as_str))?;
    for path in context.directories.values() {
        anyhow::ensure!(
            path.is_absolute(),
            "Captured directory paths must be absolute"
        );
    }
    let order: std::collections::BTreeSet<_> = context.directory_order.iter().collect();
    anyhow::ensure!(
        order.len() == context.directories.len()
            && order.len() == context.directory_order.len()
            && order
                .iter()
                .all(|label| context.directories.contains_key(*label)),
        "Invalid captured directory order"
    );
    if let Some(label) = &context.safe_cache {
        anyhow::ensure!(
            label.to_ascii_lowercase().starts_with("cache")
                && context.directories.contains_key(label),
            "Invalid captured safe cache selection"
        );
    } else {
        anyhow::ensure!(
            !context
                .directories
                .keys()
                .any(|label| label.to_ascii_lowercase().starts_with("cache")),
            "Captured safe cache selection is missing"
        );
    }
    for profile in &context.profiles {
        anyhow::ensure!(
            normalized_profiles(profile)? == vec![profile.clone()],
            "Invalid captured profile list"
        );
    }
    if let Some(render) = &context.render {
        if let Some(document) = &render.document {
            anyhow::ensure!(
                document.is_absolute() && document.is_file(),
                "Invalid captured render document"
            );
        }
    }
    Ok(context)
}

/// Reads the captured representation policy, otherwise merged standalone settings.
/// Inherited children never reread mutable YAML for this default.
/// Invalid configuration/context is an error; no files are created.
pub fn default_path_format_from(root: &Utf8Path) -> anyhow::Result<crate::paths::PathFormat> {
    if let Some(context) = inherited_for(root)? {
        return Ok(context.path_format);
    }
    let profiles = select_profiles(None, root)?;
    let combined = crate::yml::get_combined_yml(Some(&profiles.join(",")), root)?;
    let config: crate::yml::ProjConfig = serde_json::from_value(combined)?;
    let config = config.validate_and_resolve(root, false)?;
    Ok(config
        .settings
        .path_representation
        .unwrap_or(crate::paths::PathFormat::Auto))
}

pub(crate) fn render_context() -> anyhow::Result<Option<RenderContext>> {
    // Caller rendering remains known even when it explicitly queries another project.
    Ok(inherited()?.and_then(|context| context.render))
}

pub(crate) fn inherited_root() -> anyhow::Result<Option<Utf8PathBuf>> {
    Ok(inherited()?.map(|context| context.root))
}

fn inherited_for(root: &Utf8Path) -> anyhow::Result<Option<RunContext>> {
    let Some(context) = inherited()? else {
        return Ok(None);
    };
    // Explicit selection of another project discards this run's snapshot.
    let same = fs::canonicalize(root)? == fs::canonicalize(&context.root)?;
    Ok(if same { Some(context) } else { None })
}

/// Directory mappings frozen for this checkout's managed run, when present.
pub(crate) fn captured_directories(
    root: &Utf8Path,
) -> anyhow::Result<Option<BTreeMap<String, Utf8PathBuf>>> {
    Ok(inherited_for(root)?.map(|context| context.directories))
}

/// Reads a configured final directory from the active run snapshot or standalone config.
/// This is not the logical safe-output resolver or a directory-creation operation.
/// Errors include invalid context, unknown labels and invalid configuration.
pub fn configured_path_from(root: &Utf8Path, label: &str) -> anyhow::Result<Utf8PathBuf> {
    role_target_from(root, label, false)
}

pub(crate) fn directory_order(combined: &serde_json::Value) -> Vec<String> {
    combined
        .get("directories")
        .and_then(serde_json::Value::as_object)
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default()
}

pub(crate) fn role_target_from(
    root: &Utf8Path,
    label: &str,
    safe: bool,
) -> anyhow::Result<Utf8PathBuf> {
    crate::path_safety::validate_directory_label(label)?;
    if label.eq_ignore_ascii_case("project") {
        return Ok(root.to_owned());
    }
    let (mut directories, safe_cache, version) = if let Some(context) = inherited_for(root)? {
        (
            context.directories,
            context.safe_cache,
            Some(context.active_version),
        )
    } else {
        let profiles = select_profiles(None, root)?;
        let combined = crate::yml::get_combined_yml(Some(&profiles.join(",")), root)?;
        let order = directory_order(&combined);
        let config: crate::yml::ProjConfig = serde_json::from_value(combined)?;
        let config = config.validate_and_resolve(root, false)?;
        let safe_cache = crate::paths::select_safe_cache(
            config
                .directories
                .iter()
                .map(|(label, directory)| (label.as_str(), directory.safe)),
            &order,
        )?;
        let directories = config
            .directories
            .keys()
            .map(|key| Ok((key.clone(), config.get_path(root, key)?)))
            .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
        (directories, safe_cache, crate::version_get_from(root))
    };
    if label.eq_ignore_ascii_case("output-r-data")
        && !directories
            .keys()
            .any(|key| key.eq_ignore_ascii_case("output-r-data"))
    {
        // Lookup availability is not activation: only explicitly declared roles
        // enter build cleanup, recovery, promotion and publication inventories.
        let fixed = root.join("data");
        crate::path_safety::resolve_path(fixed.as_std_path(), true)?;
        directories.insert("output-r-data".to_owned(), fixed);
    }
    let (canonical_label, configured) = directories
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(label))
        .with_context(|| format!("Directory label '{label}' is not declared"))?;
    if safe && crate::paths::is_managed_output(canonical_label) {
        let cache_label = safe_cache.context(
            "Safe output/data/docs lookup requires an eligible declared cache-class directory",
        )?;
        let cache = directories
            .get(&cache_label)
            .context("Captured cache mapping is missing")?;
        let version = version
            .context("Safe versioned lookup requires a valid VERSION or active run version")?;
        let target = cache
            .join("projr")
            .join(version.cache_key())
            .join(canonical_label);
        let target = crate::path_safety::resolve_path(target.as_std_path(), true)?;
        return Utf8PathBuf::from_path_buf(target)
            .map_err(|_| anyhow::anyhow!("Safe resource path must be UTF-8"));
    }
    Ok(configured.clone())
}

/// Reads the active managed-run version, otherwise the selected root's VERSION.
/// Child queries do not reread mutable VERSION during an inherited run.
pub fn run_version_from(root: &Utf8Path) -> anyhow::Result<ProjVersion> {
    if let Some(context) = inherited_for(root)? {
        return Ok(context.active_version);
    }
    crate::version_get_from(root).context("Cannot read a valid project version")
}

/// Selects query profiles without losing an inherited run's captured profile order.
pub(crate) fn configuration_profiles_from(
    root: &Utf8Path,
    explicit: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    if explicit.is_none() {
        if let Some(context) = inherited_for(root)? {
            return Ok(context.profiles);
        }
    }
    select_profiles(explicit, root)
}

/// projr profile precedence: explicit, nonempty `PROJR_PROFILE`, then the
/// `profile` key of the local file, then of the default file (projr `R/profile.R:223-252`).
pub(crate) fn select_profiles(
    explicit: Option<&str>,
    root: &Utf8Path,
) -> anyhow::Result<Vec<String>> {
    if let Some(value) = explicit {
        return normalized_profiles(value);
    }
    if let Some(value) = std::env::var_os("PROJR_PROFILE") {
        let value = value.to_str().context("Profile selection must be UTF-8")?;
        if !value.trim().is_empty() {
            return normalized_profiles(value);
        }
    }
    normalized_profiles(&crate::profile::configured_profiles(root)?.projr.join(","))
}

/// Quarto profiles from the configuration `profile` key, used only when the
/// run environment sets no `QUARTO_PROFILE` (Quarto reads that itself).
pub(crate) fn select_quarto_profiles(
    quarto_env: Option<&str>,
    root: &Utf8Path,
) -> anyhow::Result<Vec<String>> {
    if quarto_env.is_some_and(|value| !value.trim().is_empty()) {
        return Ok(Vec::new());
    }
    let configured = crate::profile::configured_profiles(root)?.quarto;
    anyhow::ensure!(
        configured
            .iter()
            .all(|name| !name.contains(['\n', '\r', '\0'])),
        "Invalid profile.quarto name"
    );
    Ok(configured)
}

fn normalized_profiles(value: &str) -> anyhow::Result<Vec<String>> {
    let mut profiles = Vec::new();
    for profile in value
        .split([',', ';'])
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        anyhow::ensure!(
            profile
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "Invalid active profile name"
        );
        if ["default", "local", "required"].contains(&profile) {
            continue;
        }
        if !profiles.iter().any(|value| value == profile) {
            profiles.push(profile.to_owned());
        }
    }
    Ok(profiles)
}

pub(crate) fn version_plan(
    mut version: ProjVersion,
    mode: BuildMode,
) -> anyhow::Result<(ProjVersion, ProjVersion)> {
    if mode == BuildMode::Dev {
        if version.dev == 0 {
            version.dev = 1;
        }
        return Ok((version.clone(), version));
    }
    match mode {
        BuildMode::ProdMajor => {
            version.major = version
                .major
                .checked_add(1)
                .context("Major version overflow")?;
            version.minor = 0;
            version.patch = 0;
        }
        BuildMode::ProdMinor => {
            version.minor = version
                .minor
                .checked_add(1)
                .context("Minor version overflow")?;
            version.patch = 0;
        }
        BuildMode::ProdPatch => {
            version.patch = version
                .patch
                .checked_add(1)
                .context("Patch version overflow")?;
        }
        BuildMode::Dev => unreachable!(),
    }
    version.dev = 0;
    let mut next = version.clone();
    next.dev = 1;
    Ok((version, next))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn active_and_next_versions_are_deliberate_and_checked() {
        let before = ProjVersion {
            major: 1,
            minor: 2,
            patch: 3,
            dev: 4,
        };
        let (active, next) = version_plan(before.clone(), BuildMode::ProdPatch).unwrap();
        assert_eq!(
            (active.patch, active.dev, next.patch, next.dev),
            (4, 0, 4, 1)
        );
        assert_eq!(
            version_plan(before.clone(), BuildMode::Dev).unwrap().0,
            before
        );
        assert_eq!(
            version_plan(ProjVersion { dev: 0, ..before }, BuildMode::Dev)
                .unwrap()
                .0
                .dev,
            1
        );
        assert!(
            version_plan(
                ProjVersion {
                    patch: u32::MAX,
                    major: 0,
                    minor: 0,
                    dev: 0
                },
                BuildMode::ProdPatch
            )
            .is_err()
        );
    }
}
