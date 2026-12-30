use crate::ignore::root;
use anyhow::Context;
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;

/// Represents the complete structure of a `_projr.yml` configuration file.
///
/// Contains dynamically user-defined directory labels mapping to specific system paths.
/// These paths adhere to required prefixes like `raw`, `output`, `cache`, or `docs`.
///
/// # Errors
///
/// Deserialization will fail if the provided YAML is structurally invalid or map
/// types are mismatched.
///
/// ```rust
/// use proj::yml::ProjConfig;
/// let config = ProjConfig::default();
/// assert!(config.directories.is_empty());
/// ```

#[derive(Debug, Default, Clone)]
pub struct RemotesConfig {
    /// Legacy flat CAS definitions; their accepted execution behavior is preserved.
    pub local: Option<HashMap<String, LocalRemoteConfig>>,
    /// Ordinary named definitions are available independently of upload selection.
    pub registry: crate::remote_registry::Registry,
}

#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum StorageStructure {
    Cas,
}

#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum InspectStrategy {
    Manifest,
    File,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct LocalRemoteConfig {
    pub path: Utf8PathBuf,
    pub structure: StorageStructure,
    pub content: Vec<String>,
    pub inspect: InspectStrategy,
}

#[derive(Deserialize, Debug, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct ProjConfig {
    #[serde(default)]
    pub remotes: RemotesConfig,
    #[serde(default)]
    pub config: GlobalConfig,
    #[serde(default)]
    pub settings: SettingsConfig,
    #[serde(default)]
    pub directories: HashMap<String, DirConfig>,
    #[serde(default)]
    pub build: BuildConfig,
    #[serde(default)]
    pub dev: DevConfig,
    /// Captures arbitrary parameters maps under any matching alias keys.
    /// Evaluates aliases in order: "parameters", "parameter", "params", "param".
    #[serde(
        alias = "parameter",
        alias = "params",
        alias = "param",
        default = "default_parameters"
    )]
    pub parameters: serde_yaml::Value,
    #[serde(default)]
    pub metadata: Option<Value>,
    /// Only base and local files select projr profiles. Named files may set
    /// `profile.quarto` and `profile.renv`. Each layer is validated when read.
    #[serde(default)]
    pub profile: Option<Value>,
    /// projr named pipelines, in YAML key order.
    #[serde(default)]
    pub pipelines: crate::pipeline::Pipelines,
}

/// Runtime policy is separate from build actions and analytical parameters.
#[derive(Deserialize, Debug, Default, Clone)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct SettingsConfig {
    /// Keep an existing DESCRIPTION Version aligned with VERSION (default true).
    pub sync_description_version: Option<bool>,
    pub output_clear_stage: Option<OutputClearStage>,
    /// Default standalone Quarto HTML to embedded resources when unspecified.
    pub self_contained_html: Option<bool>,
    /// Native runner cwd by default; explicit command policy takes precedence.
    pub execution_directory: Option<crate::build::ExecutionDirectory>,
    /// Auto path presentation by default, frozen into managed child contexts.
    pub path_representation: Option<crate::paths::PathFormat>,
    /// projr `settings.hashing`; validated, but projcli has one native MD5 engine.
    pub hashing: Option<HashingConfig>,
}

/// projr's `settings.hashing` (`R/yml-check.R:43-71`): accepted and validated.
///
/// Both approaches produce the same MD5 digests, so projcli's native hashing
/// serves either; `cores` is not yet acted on (hashing stays sequential).
#[derive(Deserialize, Debug, Default, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HashingConfig {
    /// `cpp` (default) or `legacy`.
    pub approach: Option<HashingApproach>,
    /// Number of hashing workers, at least 1.
    pub cores: Option<std::num::NonZeroU32>,
}

/// projr hashing implementations; both yield identical MD5 digests.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HashingApproach {
    /// projr's default compiled implementation.
    Cpp,
    /// projr's earlier R implementation.
    Legacy,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OutputClearStage {
    None,
    Pre,
    Post,
}

impl OutputClearStage {
    pub fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "none" | "never" => Ok(Self::None),
            "pre" => Ok(Self::Pre),
            "post" => Ok(Self::Post),
            _ => anyhow::bail!(
                "output-clear-stage must be none, pre or post (legacy never means none)"
            ),
        }
    }
}

impl SettingsConfig {
    pub(crate) fn clear_stage(
        &self,
        explicit: Option<OutputClearStage>,
        build_policy: Option<&str>,
        environment: Option<&str>,
    ) -> anyhow::Result<OutputClearStage> {
        if let Some(value) = explicit.or(self.output_clear_stage) {
            return Ok(value);
        }
        environment
            .filter(|value| !value.is_empty())
            .or(build_policy)
            .map(OutputClearStage::parse)
            .transpose()
            .map(|value| value.unwrap_or(OutputClearStage::None))
    }
}

fn default_parameters() -> serde_yaml::Value {
    serde_yaml::Value::Mapping(serde_yaml::Mapping::new())
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GitEngine {
    Auto,
    System,
}

/// Represents the top-level configuration key `config` in `_projr.yml`.
#[derive(Deserialize, Debug, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct GlobalConfig {
    #[serde(default)]
    pub git: GeneralGitConfig,
    /// Plain-R session policy and optional executable; renderer session semantics stay native.
    #[serde(default)]
    pub r: RConfig,
}

/// Plain R scripts use independent processes unless a shared child session is selected.
#[derive(Deserialize, Debug, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RSession {
    /// One fresh Rscript process per plain R script and hook.
    #[default]
    Isolated,
    /// One child session for plain analysis scripts; hooks remain isolated.
    Shared,
}

/// R configuration under config.r; paths are project-relative unless absolute.
#[derive(Deserialize, Debug, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct RConfig {
    /// Isolated by default; shared applies only to plain analysis scripts.
    #[serde(default)]
    pub session: RSession,
    /// Optional native Rscript executable, not a shell command or arguments.
    pub rscript: Option<Utf8PathBuf>,
}

impl RConfig {
    /// Resolve a configured executable without launching it or modifying the project.
    /// Omission retains PATH lookup. Missing/non-file paths and nonexecutables fail.
    pub fn executable(&self, root: &Utf8Path) -> anyhow::Result<Option<std::path::PathBuf>> {
        let Some(value) = &self.rscript else {
            return Ok(None);
        };
        anyhow::ensure!(
            !value.as_str().is_empty(),
            "config.r.rscript must be a nonempty executable path"
        );
        let path = if value.is_absolute() {
            value.clone()
        } else {
            root.join(value)
        };
        let path =
            std::fs::canonicalize(path).context("Cannot resolve config.r.rscript executable")?;
        anyhow::ensure!(
            path.is_file(),
            "config.r.rscript must name an executable file"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            anyhow::ensure!(
                std::fs::metadata(&path)?.permissions().mode() & 0o111 != 0,
                "config.r.rscript is not executable"
            );
        }
        #[cfg(windows)]
        anyhow::ensure!(
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
            "config.r.rscript must name a native .exe, not a command script"
        );
        Ok(Some(path))
    }
}

fn default_git_engine() -> GitEngine {
    GitEngine::Auto
}

/// Represents general git settings inside `config.git`.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct GeneralGitConfig {
    #[serde(default = "default_use_proj_cred_helper")]
    pub use_proj_cred_helper: bool,
    #[serde(default = "default_git_engine")]
    pub engine: GitEngine,
}

impl Default for GeneralGitConfig {
    fn default() -> Self {
        Self {
            use_proj_cred_helper: false,
            engine: GitEngine::Auto,
        }
    }
}

fn default_use_proj_cred_helper() -> bool {
    false
}

/// Opt-in production R actions, independent of config.r execution policy.
#[derive(Deserialize, Debug, Default, Clone, Copy, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RBuildConfig {
    /// Generate R package documentation with devtools::document after analysis.
    #[serde(default)]
    pub document: bool,
    /// Snapshot an existing renv project before and after production analysis.
    #[serde(default, rename = "renv-snapshot")]
    pub renv_snapshot: bool,
}

/// Represents the build configuration options within `_projr.yml`.
#[derive(Deserialize, Debug, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct BuildConfig {
    /// Snapshot phases for production output builds with an initialized renv project.
    #[serde(default, deserialize_with = "renv_setting")]
    pub renv: RenvSnapshot,
    /// Additional production-only R housekeeping.
    #[serde(default)]
    pub r: RBuildConfig,
    /// projr 0.16 `build.readme`: render the root README.Rmd after analysis in
    /// production output builds. Absent selects an existing README.Rmd; `false`
    /// skips it; `true` requires it. The earlier `build.r.readme` spelling is
    /// normalised to this key within its configuration layer.
    #[serde(default, deserialize_with = "deserialize_explicit_bool")]
    pub readme: Option<bool>,
    /// Removed in projr 0.9: inline archives. Present values are rejected with
    /// guidance to define `remotes.local.<title>` and list it under `build.dest`.
    pub local: Option<Value>,
    /// Removed in projr 0.9; see `local`.
    pub github: Option<Value>,
    /// projr 0.9 `build.dest`: remote names (`archive`, `github:archive`), a list,
    /// or a mapping with global and per-archive `content`/`cue`/`inspect`/`strategy`.
    pub dest: Option<Value>,
    /// projr 0.9 `build.source`: the remotes that supply raw inputs, in the
    /// `build.dest` forms with `content`/`version`/`cue`/`inspect`/`strategy`/
    /// `conflict` settings. Production builds fetch before hooks.
    pub source: Option<Value>,
    #[serde(default, deserialize_with = "script_list")]
    pub scripts: Option<Vec<String>>,
    /// Ordered script selectors and pipeline references. An empty list disables discovery.
    pub steps: Option<crate::pipeline::Steps>,
    #[serde(default)]
    pub hooks: HooksConfig,
    /// projr `build.pipeline`: names or globs under `pipelines`, or `false`.
    pub pipeline: Option<crate::pipeline::Selection>,
    #[serde(default)]
    pub git: GitConfigOpt,
    /// Existing citation files to update with the production release version.
    pub cite: Option<CiteConfig>,
    /// Obsolete projr key, dropped on read since projr 0.16.1; accepted and ignored.
    /// Select `package` as destination content to publish an R source package.
    pub package: Option<Value>,
    #[serde(default)]
    pub restrictions: RestrictionsConfig,
    /// Final-output clearing policy for a production build.
    #[serde(rename = "clear-output", alias = "clear_output")]
    pub clear_output: Option<String>,
    pub output_run: Option<bool>,
}

/// Select when to snapshot an initialized renv project during production.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum RenvSnapshot {
    /// Snapshot before start hooks only.
    Pre,
    /// Check dependencies before start hooks and snapshot after analysis.
    Post,
    /// Snapshot before start hooks and after analysis. This is the default.
    #[default]
    PreAndPost,
    /// Skip snapshots and their dependency checks.
    Never,
}

/// Decode the snapshot policy for both pre-starter checks and the full build configuration.
pub(crate) fn renv_setting<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<RenvSnapshot, D::Error> {
    match Value::deserialize(deserializer)? {
        Value::Null | Value::Bool(true) => Ok(RenvSnapshot::PreAndPost),
        Value::Bool(false) => Ok(RenvSnapshot::Never),
        Value::String(value) => match value.as_str() {
            "auto" | "pre-and-post" => Ok(RenvSnapshot::PreAndPost),
            "pre" => Ok(RenvSnapshot::Pre),
            "post" => Ok(RenvSnapshot::Post),
            "never" => Ok(RenvSnapshot::Never),
            _ => Err(serde::de::Error::custom(RENV_SETTING_ERROR)),
        },
        _ => Err(serde::de::Error::custom(RENV_SETTING_ERROR)),
    }
}

const RENV_SETTING_ERROR: &str =
    "build.renv must be pre, post, pre-and-post, never, auto, true or false";

/// projr `build.cite`: `true`/`false` or per-file flags (`R/yml-check.R:613-644`).
#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub enum CiteConfig {
    /// Every citation file on or off.
    All(bool),
    /// Individual citation files.
    Files(CiteFiles),
}

/// Per-file `build.cite` flags.
#[derive(Deserialize, Debug, Default, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CiteFiles {
    /// `codemeta.json`.
    pub codemeta: Option<bool>,
    /// `CITATION.cff`.
    pub cff: Option<bool>,
    /// `inst/CITATION`.
    #[serde(rename = "inst-citation")]
    pub inst_citation: Option<bool>,
}

#[derive(Deserialize, Debug, Default, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HooksConfig {
    #[serde(default, deserialize_with = "hook_list")]
    pub pre: Option<Vec<String>>,
    #[serde(default, deserialize_with = "hook_list")]
    pub post: Option<Vec<String>>,
    #[serde(default, deserialize_with = "hook_list")]
    pub both: Option<Vec<String>>,
}

// Preserve literal hook paths in existing lists, including leading spaces.
fn hook_list<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    match Option::<Value>::deserialize(deserializer)? {
        None => Ok(None),
        Some(Value::String(path)) => Ok(Some(vec![path])),
        Some(value) => serde_json::from_value(value)
            .map(Some)
            .map_err(serde::de::Error::custom),
    }
}

/// Production-build restrictions using projr's `build.restrictions` keys.
///
/// `branch` omitted or `true` allows any branch; `false` or `[]` allows none; a
/// list allows only the named branches. `not_behind_git` (earlier projr spelling
/// `not_behind`; setting both is an error) defaults to checking that the current
/// branch is not behind its tracking upstream whenever one exists.
/// `not_behind_remote` (default true) checks archive versions before rendering;
/// `rule` selects whether the local base or only the proposed version is compared.
///
/// ```rust
/// use proj::yml::{BranchRestriction, RemoteCheck, RestrictionsConfig, VersionRule};
/// let restrictions: RestrictionsConfig =
///     serde_yaml::from_str("branch: [main]\nnot_behind: false\nnot_behind_remote: [reports]\nrule: target\n").unwrap();
/// assert_eq!(restrictions.branch, Some(BranchRestriction::Only(vec!["main".into()])));
/// assert_eq!(restrictions.not_behind_git().unwrap(), Some(false));
/// assert_eq!(restrictions.not_behind_remote, Some(RemoteCheck::Titles(vec!["reports".into()])));
/// assert_eq!(restrictions.rule, Some(VersionRule::Target));
/// ```
#[derive(Deserialize, Debug, Default, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RestrictionsConfig {
    /// Allowed branches; omitted means any branch.
    pub branch: Option<BranchRestriction>,
    /// Explicit upstream check; omitted means check when a tracking upstream exists.
    pub not_behind_git: Option<bool>,
    /// Earlier projr spelling of `not_behind_git`.
    pub not_behind: Option<bool>,
    /// Archive version check: omitted/true checks selected publication targets,
    /// false skips, titles (optionally grouped by type) check those remotes.
    pub not_behind_remote: Option<RemoteCheck>,
    /// Version comparison rule; omitted means `base_version_not_behind`.
    pub rule: Option<VersionRule>,
}

/// projr `build.restrictions.not_behind_remote` values.
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(try_from = "RemoteCheckValue")]
pub enum RemoteCheck {
    /// `true` checks the destinations this build publishes to; `false` skips.
    All(bool),
    /// Remote names registered under `remotes`; `github:reports` qualifies a title
    /// registered under both types.
    Titles(Vec<String>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RemoteCheckValue {
    All(bool),
    One(String),
    Many(Vec<String>),
    Other(serde::de::IgnoredAny),
}

impl TryFrom<RemoteCheckValue> for RemoteCheck {
    type Error = String;
    fn try_from(value: RemoteCheckValue) -> Result<Self, String> {
        match value {
            RemoteCheckValue::All(all) => Ok(Self::All(all)),
            RemoteCheckValue::One(title) => Ok(Self::Titles(vec![title])),
            RemoteCheckValue::Many(titles) => Ok(Self::Titles(titles)),
            RemoteCheckValue::Other(_) => Err(
                "build.restrictions.not_behind_remote lists remote names. Write an ambiguous title as <type>:<title>, for example github:reports".into(),
            ),
        }
    }
}

/// projr `build.restrictions.rule`.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionRule {
    /// The last completed local version must not be behind the archive (default).
    #[serde(rename = "base_version_not_behind", alias = "base")]
    Base,
    /// Only the proposed version must be newer than the archive.
    #[serde(rename = "target_version_not_behind", alias = "target")]
    Target,
}

/// Allowed production-build branches: `true`/`false` or explicit names. As in
/// projr, a single name may be written as a scalar (`branch: main`).
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(from = "BranchValue")]
pub enum BranchRestriction {
    /// `true` allows every branch; `false` allows none.
    Any(bool),
    /// Only these branch names; an empty list allows none.
    Only(Vec<String>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum BranchValue {
    Any(bool),
    One(String),
    Only(Vec<String>),
}

impl From<BranchValue> for BranchRestriction {
    fn from(value: BranchValue) -> Self {
        match value {
            BranchValue::Any(any) => Self::Any(any),
            BranchValue::One(name) => Self::Only(vec![name]),
            BranchValue::Only(names) => Self::Only(names),
        }
    }
}

impl RestrictionsConfig {
    /// Explicit `not_behind_git` value, accepting the earlier `not_behind` spelling.
    ///
    /// # Errors
    ///
    /// Returns an error when both spellings are set.
    pub fn not_behind_git(&self) -> anyhow::Result<Option<bool>> {
        match (self.not_behind_git, self.not_behind) {
            (Some(_), Some(_)) => anyhow::bail!(
                "Set only one of build.restrictions.not_behind_git and its earlier spelling not_behind"
            ),
            (value, legacy) => Ok(value.or(legacy)),
        }
    }
}

/// Reads projr script entries: a path/glob string or `{exclude: path}`, normalised to `!path`.
pub(crate) fn script_list<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    // projr also accepts a single scalar entry (`scripts: analysis.R`).
    let entries = match Option::<Value>::deserialize(deserializer)? {
        None => return Ok(None),
        Some(Value::Array(entries)) => entries,
        Some(entry @ Value::String(_)) => vec![entry],
        Some(_) => {
            return Err(D::Error::custom(
                "Scripts must be a path/glob or a list of paths, globs and 'exclude' entries",
            ));
        }
    };
    entries
        .into_iter()
        .map(|entry| script_entry(entry).map_err(D::Error::custom))
        .collect::<Result<_, _>>()
        .map(Some)
}

pub(crate) fn script_entry(entry: Value) -> Result<String, &'static str> {
    match entry {
        // projr trims entries (`.scripts_get_final`).
        Value::String(path) if !path.trim().is_empty() => Ok(path.trim().to_owned()),
        Value::Object(map) if map.len() == 1 => match map.get("exclude") {
            Some(Value::String(path)) if !path.trim().is_empty() => Ok(format!("!{}", path.trim())),
            _ => Err("An 'exclude' script entry needs one non-empty path or glob"),
        },
        Value::Null | Value::String(_) => Err(
            "Empty script entry. Quote exclusions such as \"!skip.R\", use '- exclude: skip.R', or use scripts: [] to run nothing",
        ),
        _ => Err(
            "Each script entry must be a path/glob or an 'exclude' mapping with one non-empty path or glob",
        ),
    }
}

#[derive(Deserialize, Debug, Default, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DevConfig {
    #[serde(default, deserialize_with = "script_list")]
    pub scripts: Option<Vec<String>>,
    /// Ordered script selectors and pipeline references. An empty list disables discovery.
    pub steps: Option<crate::pipeline::Steps>,
    pub hooks: Option<HooksConfig>,
    /// projr `dev.pipeline`; when omitted, development builds inherit
    /// `build.pipeline`'s scripts but not its hooks.
    pub pipeline: Option<crate::pipeline::Selection>,
    /// projcli: `true` lets development builds fetch `build.source` inputs; they
    /// do not by default (decision D3, a deliberate difference from projr).
    pub source: Option<bool>,
    pub old_dev_remove: Option<bool>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(untagged)]
pub enum GitConfigOpt {
    Boolean(bool),
    Detailed(GitConfig),
}

impl Default for GitConfigOpt {
    fn default() -> Self {
        // By default, acts as a detailed block with empty entries to evaluate run-time fallbacks
        GitConfigOpt::Detailed(GitConfig::default())
    }
}

#[derive(Deserialize, Debug, Default, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GitConfig {
    pub commit: Option<bool>,
    pub push: Option<bool>,
    /// projr `add-untracked`; validated, but builds always stage new files.
    #[serde(rename = "add-untracked")]
    pub add_untracked: Option<bool>,
    /// projr 0.16.1 `build.git.tag`: push a `v<version>` tag atomically with
    /// the build commit. Acts only when pushing.
    pub tag: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedGitConfig {
    pub commit: bool,
    pub push: bool,
    /// Push the build's `v<version>` tag with the commit (only when pushing).
    pub tag: bool,
}

/// Represents the configuration for a single directory entry within `_projr.yml`.
///
/// Each layer may omit a path for inheritance. Ordinary merged entries require a
/// nonempty explicit path; output-r-data may omit it because its final path is
/// fixed to project/data. Ordinary ignore rules sync with `.gitignore` and
/// `.Rbuildignore`.
///
/// # Errors
///
/// Fails to parse if the `path` key holds a non-string format.
///
/// ```rust
/// use proj::yml::{DirConfig, IgnoreConfig};
/// let dir: DirConfig = serde_yaml::from_str("ignore-git: manual").unwrap();
/// assert_eq!(dir.ignore_git, Some(false));
/// assert_eq!(dir.ignore_rbuild, None);
/// assert_eq!(dir.ignore, IgnoreConfig::Unspecified);
/// ```
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct DirConfig {
    pub path: Option<Utf8PathBuf>,
    /// Removed in projr 0.9: present (even null) means an error pointing to `build.source`.
    #[serde(default, deserialize_with = "deserialize_present")]
    pub source: Option<Value>,
    /// Declared raw, docs or output labels copied below this output by label.
    #[serde(default, deserialize_with = "deserialize_present")]
    pub include: Option<Value>,
    /// Override the internal build directory with this cache when the projr marker is true.
    #[serde(
        default,
        rename = "projr",
        alias = "safe",
        deserialize_with = "deserialize_explicit_bool"
    )]
    pub safe: Option<bool>,
    /// Include this label in the projr-compatible inventory (default: all except cache).
    #[serde(default, deserialize_with = "deserialize_explicit_bool")]
    pub hash: Option<bool>,
    #[serde(default = "default_ignore")]
    pub ignore: IgnoreConfig,
    /// Explicit Git rule for this directory, if supplied.
    #[serde(default, rename = "ignore-git", deserialize_with = "ignore_flag")]
    pub ignore_git: Option<bool>,
    /// Explicit R package rule for this directory, if supplied.
    #[serde(default, rename = "ignore-rbuild", deserialize_with = "ignore_flag")]
    pub ignore_rbuild: Option<bool>,
}

fn deserialize_present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

fn deserialize_explicit_bool<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    // Missing is unspecified; explicitly present null/string/number is not a boolean.
    bool::deserialize(deserializer).map(Some)
}

/// Defines auto-generated ignore rules applied to tracked directories.
///
/// Scalar `true` and `ignore` select both targets. Scalar `false`, `no-ignore`
/// and `manual` select neither. Lists contain only legacy target names, checked
/// when the project configuration is validated.
///
/// ```rust
/// use proj::yml::IgnoreConfig;
/// assert_eq!(serde_json::from_str::<IgnoreConfig>("false").unwrap(),
///            IgnoreConfig::Multiple(vec![]));
/// ```
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(untagged, from = "IgnoreValue")]
pub enum IgnoreConfig {
    /// Use the directory's default policy, including generated-only Git rules for scripts.
    Unspecified,
    /// One legacy target name.
    Single(String),
    /// Legacy target names, or an empty list to suppress automatic directory rules.
    Multiple(Vec<String>),
    /// Independent target settings. An omitted target keeps its directory default.
    Targeted {
        git: Option<bool>,
        rbuild: Option<bool>,
    },
}

/// Accepted directory policy shapes before resolving scalar aliases.
#[derive(Deserialize)]
#[serde(untagged)]
enum IgnoreValue {
    Flag(bool),
    One(String),
    List(Vec<String>),
}

fn ignore_word(name: &str) -> Option<bool> {
    match name {
        "ignore" => Some(true),
        "no-ignore" | "manual" => Some(false),
        _ => None,
    }
}

fn ignore_flag<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    let flag = match IgnoreValue::deserialize(deserializer)? {
        IgnoreValue::Flag(flag) => Some(flag),
        IgnoreValue::One(name) => ignore_word(&name),
        IgnoreValue::List(_) => None,
    };
    flag.map(Some).ok_or_else(|| {
        serde::de::Error::custom(
            "ignore-git and ignore-rbuild accept true, false, ignore, no-ignore or manual",
        )
    })
}

impl From<IgnoreValue> for IgnoreConfig {
    fn from(value: IgnoreValue) -> Self {
        let enabled = match value {
            IgnoreValue::Flag(flag) => flag,
            IgnoreValue::One(name) => match ignore_word(&name) {
                Some(flag) => flag,
                None => return Self::Single(name),
            },
            IgnoreValue::List(names) => return Self::Multiple(names),
        };
        if enabled {
            Self::Single("all".into())
        } else {
            Self::Multiple(Vec::new())
        }
    }
}

pub(crate) fn validate_clear_output(value: Option<&str>) -> anyhow::Result<()> {
    if value.is_some_and(|value| !["pre", "post", "never"].contains(&value)) {
        anyhow::bail!("clear_output must be pre, post, or never");
    }
    Ok(())
}

impl IgnoreConfig {
    /// Validate legacy targets and retain omitted settings for directory-specific defaults.
    pub(crate) fn targets(&self) -> anyhow::Result<(Option<bool>, Option<bool>)> {
        let values = match self {
            Self::Single(value) => std::slice::from_ref(value),
            Self::Multiple(values) => values,
            Self::Unspecified => return Ok((None, None)),
            Self::Targeted { git, rbuild } => return Ok((*git, *rbuild)),
        };
        let mut git = false;
        let mut rbuild = false;
        for value in values {
            if value.eq_ignore_ascii_case("all") {
                git = true;
                rbuild = true;
            } else if value.eq_ignore_ascii_case("git") {
                git = true;
            } else if value.eq_ignore_ascii_case("rbuild") {
                rbuild = true;
            } else {
                anyhow::bail!(
                    "Directory ignore accepts true, false, ignore, no-ignore, manual, or targets all, git, rbuild. Lists accept only targets or []"
                );
            }
        }
        Ok((Some(git), Some(rbuild)))
    }
}

impl DirConfig {
    /// Check agreement between general and per-target rules before any starter writes.
    pub(crate) fn resolved_ignore(&self, label: &str) -> anyhow::Result<IgnoreConfig> {
        let (git, rbuild) = self.ignore.targets()?;
        if self.ignore_git.is_none() && self.ignore_rbuild.is_none() {
            return Ok(self.ignore.clone());
        }
        for (key, general, specific) in [
            ("ignore-git", git, self.ignore_git),
            ("ignore-rbuild", rbuild, self.ignore_rbuild),
        ] {
            if let (Some(general), Some(specific)) = (general, specific) {
                anyhow::ensure!(
                    general == specific,
                    "Inconsistent ignore settings for label '{label}': {key} conflicts with ignore"
                );
            }
        }
        Ok(IgnoreConfig::Targeted {
            git: self.ignore_git.or(git),
            rbuild: self.ignore_rbuild.or(rbuild),
        })
    }
}

fn default_ignore() -> IgnoreConfig {
    IgnoreConfig::Unspecified
}

/// The fully resolved and validated project configuration.
///
/// Resource mappings and legacy CAS paths are resolved against the selected project.
/// Ordinary registry definitions retain their declarative values; selected publication
/// plans separately freeze physical routing before hooks. Resource names/paths follow
/// their explicit role rules (including the fixed output-r-data role). No base targets
/// are injected.
///
/// # Panics
///
/// None expected as this acts purely as an internal verified state container.
///
/// ```rust
/// use std::collections::HashMap;
/// use proj::yml::{ValidatedConfig, ResolvedGitConfig, RestrictionsConfig, GlobalConfig};
/// let config = ValidatedConfig {
///     remotes: Default::default(),
///     dest: vec![],
///     config: GlobalConfig::default(),
///     settings: Default::default(),
///     directories: HashMap::new(),
///     git: ResolvedGitConfig { commit: false, push: false, tag: false },
///     restrictions: RestrictionsConfig::default(),
///     clear_output: None,
///     output_run: None,
///     old_dev_remove: None,
///     parameters: Default::default()
/// };
/// ```
#[derive(Debug)]
pub struct ValidatedConfig {
    pub remotes: RemotesConfig,
    pub dest: Vec<String>,
    pub config: GlobalConfig,
    pub settings: SettingsConfig,
    pub directories: HashMap<String, ResolvedDir>,
    pub git: ResolvedGitConfig,
    pub restrictions: RestrictionsConfig,
    pub clear_output: Option<String>,
    pub output_run: Option<bool>,
    pub old_dev_remove: Option<bool>,
    pub parameters: serde_yaml::Value,
}

/// Represents a validated directory with an absolute or properly referenced system path.
///
/// Holds the final calculated path alongside its resolved `IgnoreConfig` rule set.
///
/// ```rust
/// use camino::{Utf8Path, Utf8PathBuf};
/// use proj::yml::{ResolvedDir, IgnoreConfig};
/// let resolved = ResolvedDir { path: Utf8PathBuf::from("_raw"), safe: None, hash: None, ignore: IgnoreConfig::Single("all".to_string()) };
/// ```
#[derive(Debug)]
pub struct ResolvedDir {
    pub path: Utf8PathBuf,
    /// Validated optional safe-cache selection marker.
    pub safe: Option<bool>,
    /// Explicit inventory override; unspecified defaults to false for cache, true otherwise.
    pub hash: Option<bool>,
    pub ignore: IgnoreConfig,
}

impl ProjConfig {
    /// Validates explicit directory paths without injecting missing mappings.
    ///
    /// It iterates through all specified configuration blocks to ensure custom label names
    /// use cache/raw/output/docs prefixes or scripts[-name] source groups.
    ///
    /// # Errors
    ///
    /// Returns a validation error `String` if a defined directory label uses an
    /// unsupported prefix layout.
    ///
    /// ```rust
    /// use proj::yml::ProjConfig;
    /// use camino::{Utf8Path, Utf8PathBuf};
    /// let config = ProjConfig::default();
    /// let validated = config.validate_and_resolve(&Utf8PathBuf::from("."), false).unwrap();
    /// assert!(validated.directories.is_empty());
    /// ```
    pub fn validate_and_resolve(
        &self,
        project_root: &Utf8Path,
        is_dev: bool,
    ) -> anyhow::Result<ValidatedConfig> {
        validate_clear_output(self.build.clear_output.as_deref())?;
        self.config.r.executable(project_root)?;
        let mut resolved = HashMap::new();
        crate::path_safety::validate_directory_labels(self.directories.keys().map(String::as_str))?;
        crate::paths::selected_cache(
            self.directories
                .iter()
                .map(|(label, directory)| (label.as_str(), directory.safe)),
        )?;

        // Names/subsets fail before any build mutation; transport credentials are not loaded.
        let destinations = crate::remote_registry::selected(self)?;
        crate::pipeline::validate(self)?;
        crate::source::configured(self)?;
        crate::directory_include::ordered(&self.directories)?;

        // 1. Process explicit user configurations
        for (label, config) in &self.directories {
            let ignore = config.resolved_ignore(label)?;
            let lower_label = label.to_lowercase();

            // Validate prefix rules
            if !lower_label.starts_with("cache")
                && !lower_label.starts_with("raw")
                && !lower_label.starts_with("output")
                && !lower_label.starts_with("docs")
                && !crate::script_selection::is_scripts(label)
            {
                anyhow::bail!(
                    "Invalid directory label '{}' found in _projr.yml. \
                    All custom labels must begin with 'raw', 'output', 'docs', 'cache', or scripts[-name].",
                    label
                );
            }

            let path = if lower_label == "output-r-data" {
                let fixed = project_root.join("data");
                if let Some(path) = &config.path {
                    anyhow::ensure!(
                        crate::path_safety::resolve_path(
                            make_absolute(project_root, path).as_std_path(),
                            true
                        )? == crate::path_safety::resolve_path(fixed.as_std_path(), true)?,
                        "output-r-data has the fixed final destination <project>/data; redirection is forbidden"
                    );
                }
                Utf8PathBuf::from("data")
            } else {
                config
                    .path
                    .as_ref()
                    .with_context(|| format!("Directory '{label}' requires an explicit path"))?
                    .clone()
            };
            if path.as_str().trim().is_empty() {
                anyhow::bail!("Directory '{label}' requires a nonempty explicit path");
            }

            resolved.insert(
                label.clone(),
                ResolvedDir {
                    path,
                    safe: config.safe,
                    hash: config.hash,
                    ignore,
                },
            );
        }

        // Normalize explicit storage locations against this captured project root.
        let mut remotes = self.remotes.clone();
        if let Some(local) = &mut remotes.local {
            for (name, content) in &destinations.legacy_content {
                local
                    .get_mut(name)
                    .context("Selected legacy CAS target disappeared")?
                    .content = content.clone();
            }
        }
        if let Some(local) = &mut remotes.local {
            for (name, remote) in local {
                if remote.path.as_str().trim().is_empty() {
                    anyhow::bail!("Remote '{name}' requires an explicit nonempty path");
                }
                remote.path = make_absolute(project_root, &remote.path);
                for label in &remote.content {
                    if !self
                        .directories
                        .keys()
                        .any(|declared| declared.eq_ignore_ascii_case(label))
                    {
                        anyhow::bail!(
                            "Remote '{name}' content label '{label}' is not declared in directories"
                        );
                    }
                }
            }
        }

        // 3. Resolve Git configuration

        let mut resolved_git = ResolvedGitConfig {
            commit: false,
            push: false,
            tag: false,
        };

        if is_dev {
            // Dev builds bypass git
            resolved_git.commit = false;
            resolved_git.push = false;
        } else {
            match &self.build.git {
                GitConfigOpt::Boolean(false) => {
                    resolved_git.commit = false;
                    resolved_git.push = false;
                }
                GitConfigOpt::Boolean(true) => {
                    resolved_git.commit = true;
                    resolved_git.push = false;
                }
                GitConfigOpt::Detailed(detail) => {
                    resolved_git.commit = detail.commit.unwrap_or(false);
                    resolved_git.push = detail.push.unwrap_or(false);
                    // projr's `.yml_git_get_tag`: a tag needs pushing.
                    resolved_git.tag = detail.tag.unwrap_or(false) && resolved_git.push;
                }
            }
        }

        if resolved_git.push && !resolved_git.commit {
            anyhow::bail!("Configuration error: 'push' cannot be true if 'commit' is false.");
        }
        self.build.restrictions.not_behind_git()?;

        let validated = ValidatedConfig {
            remotes,
            dest: destinations.legacy_cas,
            config: self.config.clone(),
            settings: self.settings.clone(),
            directories: resolved,
            git: resolved_git,
            restrictions: self.build.restrictions.clone(),
            clear_output: self.build.clear_output.clone(),
            output_run: self.build.output_run,
            old_dev_remove: self.dev.old_dev_remove,
            parameters: self.parameters.clone(),
        };
        let ordinary = crate::publication::configured(
            project_root,
            destinations.local.as_ref(),
            &validated,
            &crate::template::Templates::validation(),
        )?;
        crate::github_publication::validate(
            project_root,
            destinations.github.as_ref(),
            &validated,
        )?;
        crate::cas_remote::configured(project_root, &destinations.cas, &validated, &ordinary)?;
        Ok(validated)
    }
}

impl ValidatedConfig {
    /// Select the framework staging root independently of ordinary cache labels.
    pub(crate) fn build_root(&self, project: &Utf8Path) -> anyhow::Result<Utf8PathBuf> {
        let cache = crate::paths::selected_cache(
            self.directories
                .iter()
                .map(|(label, dir)| (label.as_str(), dir.safe)),
        )?
        .map(|label| self.get_path(project, label))
        .transpose()?;
        Ok(crate::paths::build_root(project, cache.as_deref()))
    }

    /// Resolves a declared label against the captured project root.
    ///
    /// ASCII case is ignored, but undeclared labels and suffixes are errors.
    /// Relative paths are anchored at the supplied root; external mappings are allowed.
    ///
    /// # Errors
    ///
    /// Returns an error if the requested label completely fails prefix structural checks.
    ///
    /// ```rust
    /// use camino::{Utf8Path, Utf8PathBuf};
    /// use std::collections::HashMap;
    /// use proj::yml::{ValidatedConfig, ResolvedDir, IgnoreConfig, ResolvedGitConfig, RestrictionsConfig, GlobalConfig};
    ///
    /// let mut dirs = HashMap::new();
    /// dirs.insert("raw-data".to_string(), ResolvedDir {
    ///     safe: None, hash: None,
    ///     path: Utf8PathBuf::from("_raw_data"),
    ///     ignore: IgnoreConfig::Single("all".to_string())
    /// });
    ///
    /// let config = ValidatedConfig {
    ///     remotes: Default::default(),
    ///     dest: vec![],
    ///     config: GlobalConfig::default(),
    ///     settings: Default::default(),
    ///     directories: dirs,
    ///     git: ResolvedGitConfig { commit: false, push: false, tag: false },
    ///     restrictions: RestrictionsConfig::default(),
    ///     clear_output: None,
    ///     output_run: None,
    ///     old_dev_remove: None,
    ///     parameters: Default::default()
    /// };
    /// let path = config.get_path(&Utf8PathBuf::from("/mock/root"), "raw-data").unwrap();
    /// assert_eq!(path, Utf8PathBuf::from("/mock/root/_raw_data"));
    /// ```
    pub fn get_path(&self, project_root: &Utf8Path, label: &str) -> anyhow::Result<Utf8PathBuf> {
        crate::path_safety::validate_directory_label(label)?;
        let directory = self
            .directories
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(label))
            .map(|(_, directory)| directory)
            .with_context(|| {
                format!(
                    "Directory label '{label}' is not declared; add an explicit directories mapping"
                )
            })?;
        Ok(make_absolute(project_root, &directory.path))
    }
}

fn make_absolute(root: &Utf8Path, path: &Utf8Path) -> Utf8PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

/// Merge a higher-precedence configuration layer. As in projr, a layer's
/// `build.dest` or `build.source` replaces the whole lower value rather than
/// merging mappings (SATVILab/projr@5f915ef `R/yml.R:79-88`).
fn merge_layer(mut target: Value, source: Value) -> Value {
    for key in ["dest", "source"] {
        if source
            .get("build")
            .and_then(|build| build.get(key))
            .is_some_and(|value| !value.is_null())
            && let Some(build) = target.get_mut("build").and_then(Value::as_object_mut)
        {
            build.remove(key);
        }
    }
    deep_merge(target, source)
}

/// Deep merges `source` into `target`.
pub fn deep_merge(target: Value, source: Value) -> Value {
    match (target.clone(), source.clone()) {
        (_, Value::Null) => target,
        (Value::Object(mut target_map), Value::Object(source_map)) => {
            for (k, v) in source_map {
                if let Some(existing) = target_map.get_mut(&k) {
                    let previous = std::mem::replace(existing, Value::Null);
                    *existing = deep_merge(previous, v);
                } else {
                    target_map.insert(k, v);
                }
            }
            Value::Object(target_map)
        }
        (_, _) => source,
    }
}

/// Strictly filters out any top-level namespace not in permitted keys.
pub fn yml_get_filter_top_level(value: Value) -> Value {
    if let Value::Object(map) = value {
        let mut new_map = serde_json::Map::new();
        let allowed_keys = [
            "directories",
            "build",
            "dev",
            "metadata",
            "remotes",
            "config",
        ];
        for (k, v) in map {
            if allowed_keys.contains(&k.as_str()) {
                new_map.insert(k, v);
            }
        }
        Value::Object(new_map)
    } else {
        value
    }
}

/// Checks file-entry presence without hiding dangling links or permission errors.
pub(crate) fn configuration_entry_exists(path: &Utf8Path) -> anyhow::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("Cannot inspect configuration {path}")),
    }
}

/// The base `_projr.yml`, at the root or in `.projr/config/` (root wins).
pub(crate) fn base_configuration_path(base_dir: &Utf8Path) -> anyhow::Result<Option<Utf8PathBuf>> {
    crate::profile::existing_config(base_dir, "default")
}

pub(crate) fn read_configuration_file(path: &Utf8Path) -> anyhow::Result<Value> {
    anyhow::ensure!(
        fs::metadata(path)
            .with_context(|| format!("Failed to read configuration {path}"))?
            .is_file(),
        "Configuration must resolve to a regular file: {path}"
    );
    let content =
        fs::read_to_string(path).with_context(|| format!("Failed to read configuration {path}"))?;
    // YAML's mapping visitor rejects duplicate keys; JSON's visitor overwrites them.
    let yaml: serde_yaml::Value = serde_yaml::from_str(&content)
        .with_context(|| format!("Failed to parse configuration {path}"))?;
    let mut value: Value = serde_json::to_value(yaml)
        .with_context(|| format!("Failed to convert configuration {path}"))?;
    normalize_r_data_layer(&mut value, path)?;
    if let Some(build) = value.get_mut("build").and_then(Value::as_object_mut)
        && let Some(legacy) = build.shift_remove("clear_output")
    {
        anyhow::ensure!(
            !build.contains_key("clear-output"),
            "Specify only one spelling of build.clear-output in {path}"
        );
        build.insert("clear-output".into(), legacy);
    }
    if let Some(key) = value.get("profile") {
        crate::profile::parse_profile_key(key)
            .with_context(|| format!("Invalid profile key in {path}"))?;
    }
    // projr's original `settings.hash-engine` spelling (`R/yml.R:206-217`).
    if let Some(settings) = value.get_mut("settings").and_then(Value::as_object_mut)
        && let Some(engine) = settings.remove("hash-engine")
        && let Some(hashing) = {
            // projr treats a null hashing block as an empty one.
            let hashing = settings.entry("hashing").or_insert(Value::Null);
            if hashing.is_null() {
                *hashing = Value::Object(Default::default());
            }
            hashing.as_object_mut()
        }
    {
        hashing.entry("approach").or_insert(engine);
    }
    // projr 0.16 spells the README action `build.readme`; move the earlier
    // `build.r.readme` within this layer so normal profile precedence applies.
    if let Some(build) = value.get_mut("build").and_then(Value::as_object_mut) {
        if let Some(legacy) = build
            .get_mut("r")
            .and_then(Value::as_object_mut)
            .and_then(|actions| actions.remove("readme"))
        {
            anyhow::ensure!(
                !build.contains_key("readme"),
                "Set only one of build.readme and build.r.readme in {path}"
            );
            build.insert("readme".into(), legacy);
        }
        // Explicit nulls must not disappear through profile null-inheritance.
        if let Some(readme) = build.get("readme") {
            anyhow::ensure!(
                readme.is_boolean(),
                "Invalid build.readme in {path}: expected true or false"
            );
        }
    }
    // Explicit action nulls must not disappear through profile null-inheritance.
    if let Some(actions) = value.pointer("/build/r") {
        let _: RBuildConfig = serde_json::from_value(actions.clone())
            .with_context(|| format!("Invalid build.r action selection in {path}"))?;
    }
    // Resolve the earlier spelling within each layer so normal profile precedence applies.
    if let Some(build) = value.get_mut("build").and_then(Value::as_object_mut) {
        if let Some(legacy) = build
            .get_mut("r")
            .and_then(Value::as_object_mut)
            .and_then(|actions| actions.remove("renv-snapshot"))
        {
            anyhow::ensure!(
                !build.contains_key("renv"),
                "Set only one of build.renv and build.r.renv-snapshot in {path}"
            );
            build.insert("renv".into(), legacy);
        }
        if let Some(setting) = build.get("renv") {
            renv_setting(setting.clone())
                .with_context(|| format!("Invalid build.renv in {path}"))?;
        }
    }
    // Validate explicit markers before deep_merge's null-inheritance rule can hide them.
    if let Some(directories) = value.get_mut("directories").and_then(Value::as_object_mut) {
        for (label, directory) in directories {
            if let Some(include) = directory.get("include") {
                crate::directory_include::sources(label, include)
                    .with_context(|| format!("Invalid directory include in {path}"))?;
            }
            if let Some(map) = directory.as_object_mut()
                && let Some(legacy) = map.shift_remove("safe")
            {
                anyhow::ensure!(
                    !map.contains_key("projr"),
                    "Specify only one staging selector for directory {label} in {path}"
                );
                map.insert("projr".into(), legacy);
            }
            for key in ["projr", "hash"] {
                if let Some(marker) = directory.get(key) {
                    anyhow::ensure!(
                        marker.is_boolean(),
                        "Directory '{label}' {key} selection must be boolean in {path}"
                    );
                }
            }
        }
    }
    if let Some(settings) = value.get("settings") {
        let _: SettingsConfig = serde_json::from_value(settings.clone())
            .with_context(|| format!("Invalid settings in {path}"))?;
        for key in ["sync-description-version", "self-contained-html"] {
            if let Some(marker) = settings.get(key) {
                anyhow::ensure!(
                    marker.is_boolean(),
                    "settings.{key} must be boolean in {path}"
                );
            }
        }
        for key in [
            "output-clear-stage",
            "execution-directory",
            "path-representation",
        ] {
            if let Some(marker) = settings.get(key) {
                anyhow::ensure!(
                    marker.is_string(),
                    "settings.{key} must be a string in {path}"
                );
            }
        }
    }
    let aliases = ["parameters", "parameter", "params", "param"];
    if aliases
        .iter()
        .filter(|key| value.get(**key).is_some())
        .count()
        > 1
    {
        anyhow::bail!("Configuration error: multiple 'parameters' aliases found in {path}.");
    }
    if let Value::Object(map) = &mut value {
        for alias in ["parameter", "params", "param"] {
            if let Some(parameters) = map.remove(alias) {
                map.insert("parameters".to_string(), parameters);
                break;
            }
        }
    }
    Ok(value)
}

/// Merges the base configuration, active profiles, and local overrides.
///
/// An explicit list supplies the exact layers, including any always profiles.
/// With no list, resolve the current selection. Local overrides win over profiles and
/// earlier-listed profiles win over later profiles, and profiles win over the base.
/// Named files may set `profile.quarto` and `profile.renv`. Only base and local files may select
/// projr profiles. Reading never modifies project files.
pub fn get_combined_yml(
    explicit_profile: Option<&str>,
    base_dir: &Utf8Path,
) -> anyhow::Result<Value> {
    get_combined_layers(explicit_profile, base_dir).map(|(merged, _)| merged)
}

/// As [`get_combined_yml`], also returning each layer as read, in precedence
/// order (local, profiles as listed, base), with its YAML key order intact.
/// Pipeline placement reads key order per layer, since merging reorders keys.
pub fn get_combined_layers(
    explicit_profile: Option<&str>,
    base_dir: &Utf8Path,
) -> anyhow::Result<(Value, Vec<Value>)> {
    let (merged, layers) = load_layers(explicit_profile, base_dir)?;
    for layer in &layers {
        if let Some(policy) = layer.pointer("/build/clear-output") {
            validate_clear_output(Some(
                policy
                    .as_str()
                    .context("build.clear-output must be a string")?,
            ))
            .context("Invalid build.clear-output")?;
        }
    }
    Ok((merged, layers))
}

fn load_layers(
    explicit_profile: Option<&str>,
    base_dir: &Utf8Path,
) -> anyhow::Result<(Value, Vec<Value>)> {
    let mut layers = Vec::new();
    let mut base_val = match base_configuration_path(base_dir)? {
        Some(path) => read_configuration_file(&path)?,
        None => Value::Object(serde_json::Map::new()),
    };
    layers.push(base_val.clone());
    let profiles = if let Some(explicit) = explicit_profile {
        explicit
            .split([',', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "default" && *s != "local")
            .map(str::to_string)
            .collect()
    } else {
        crate::run_context::configuration_profiles_from(base_dir, None)?
    };
    if profiles.iter().any(|name| {
        !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    }) {
        anyhow::bail!("Invalid active profile name.");
    }
    for profile in profiles.into_iter().rev() {
        if let Some(path) = crate::profile::existing_config(base_dir, &profile)? {
            let layer = read_configuration_file(&path)?;
            anyhow::ensure!(
                layer
                    .get("profile")
                    .is_none_or(
                        |key| key.as_object().is_some_and(|fields| !fields.is_empty()
                            && fields
                                .keys()
                                .all(|name| matches!(name.as_str(), "quarto" | "renv")))
                    ),
                "Only the default and local files can select projr profiles. Use profile.quarto or profile.renv in {}.",
                path.file_name().unwrap_or_default()
            );
            layers.push(layer.clone());
            base_val = merge_layer(base_val, layer);
        }
    }
    if let Some(local) = crate::profile::existing_config(base_dir, "local")? {
        let layer = read_configuration_file(&local)?;
        layers.push(layer.clone());
        base_val = merge_layer(base_val, layer);
    }
    layers.reverse();
    Ok((base_val, layers))
}

/// Read Quarto settings independently of projr selection, in active layer order.
/// A null inherits, while an explicit empty list clears lower-priority settings.
pub(crate) fn configured_quarto_profiles(
    root: &Utf8Path,
    active: &str,
) -> anyhow::Result<Vec<String>> {
    let (_, layers) = load_layers(Some(active), root)?;
    for layer in layers {
        if let Some(key) = layer.get("profile")
            && key.get("quarto").is_some_and(|value| !value.is_null())
        {
            return Ok(crate::profile::parse_profile_key(key)?.quarto);
        }
    }
    Ok(Vec::new())
}

/// Returns the selected merged configuration without creating files or directories.
///
/// The profile argument selects merged overlays, not an isolated legacy R layer.
/// An omitted profile retains the captured run's profile order for the same project;
/// configuration contents are read now, not frozen by provenance.
/// The check flag additionally applies existing runtime schema and path validation.
/// Returned values may contain secrets: this is an explicit data query, not a log.
/// Errors include alias conflicts, malformed files, invalid profiles and, when
/// checking, unsupported runtime configuration.
pub fn merged_configuration_from(
    root: &Utf8Path,
    profile: Option<&str>,
    check: bool,
) -> anyhow::Result<Value> {
    let profiles = crate::run_context::configuration_profiles_from(root, profile)?;
    let profiles = profiles.join(",");
    let (combined, _) = if check {
        get_combined_layers(Some(&profiles), root)?
    } else {
        load_layers(Some(&profiles), root)?
    };
    anyhow::ensure!(
        combined.is_object(),
        "Project configuration must be a mapping"
    );
    if check {
        let config: ProjConfig = serde_json::from_value(combined.clone())
            .context("Cannot decode selected runtime configuration")?;
        config.validate_and_resolve(root, false)?;
    }
    Ok(combined)
}

/// Reads a parameter by exact mapping keys from selected runtime configuration.
///
/// Selectors are literal strings: no R expressions, dotted-path evaluation or
/// array indexing is performed. Empty selectors return the whole parameter value;
/// an omitted block or a missing key returns JSON null. Runtime validation and parameter
/// aliases apply. No files, ignore rules, directories or dependencies are changed.
pub fn parameter_value_from(
    root: &Utf8Path,
    profile: Option<&str>,
    keys: &[String],
) -> anyhow::Result<Value> {
    let profiles = crate::run_context::configuration_profiles_from(root, profile)?;
    let combined = get_combined_yml(Some(&profiles.join(",")), root)?;
    // Decoding supplies an empty map for builds, even when every layer omitted it.
    let has_parameters = combined.get("parameters").is_some();
    let config: ProjConfig =
        serde_json::from_value(combined).context("Cannot decode selected runtime configuration")?;
    let validated = config.validate_and_resolve(root, false)?;
    if !has_parameters {
        return Ok(Value::Null);
    }
    let keys: Vec<_> = keys.iter().map(String::as_str).collect();
    match get_parameter(&validated, &keys) {
        Some(value) => {
            serde_json::to_value(value).context("Parameter is not representable as JSON")
        }
        None => Ok(Value::Null),
    }
}

/// Requires a base file or an explicitly active profile configuration before building.
/// Local overrides and inactive profiles alone do not establish an active configuration.
pub(crate) fn require_active_configuration_for_profiles(
    base_dir: &Utf8Path,
    profiles: &[String],
) -> anyhow::Result<()> {
    if base_configuration_path(base_dir)?.is_some() {
        return Ok(());
    }
    for profile in profiles {
        if crate::profile::existing_config(base_dir, profile)?.is_some() {
            return Ok(());
        }
    }
    anyhow::bail!(
        "This command requires project configuration: _projr.yml at the project root or in .projr/config/, or an activated profile file."
    );
}

/// Reads, merges and validates configuration without modifying the filesystem.
///
/// Missing configuration has no directory mappings; malformed or unsupported values return
/// errors from parsing or validation. `is_dev` selects development Git settings.
/// Ignore synchronization is an explicit responsibility of mutating operations.
///
/// ```rust
/// let project = tempfile::tempdir().unwrap();
/// let root = camino::Utf8Path::from_path(project.path()).unwrap();
/// let config = proj::yml_read_from(root, false).unwrap();
/// assert!(config.directories.is_empty());
/// assert!(config.get_path(root, "output").is_err());
/// assert!(!root.join(".gitignore").exists());
/// ```
pub fn yml_read_from(project_root: &Utf8Path, is_dev: bool) -> anyhow::Result<ValidatedConfig> {
    let combined_val = get_combined_yml(None, project_root)?;
    let config: ProjConfig = serde_json::from_value(combined_val)
        .context("Failed to deserialize combined configuration.")?;
    let validated = config.validate_and_resolve(project_root, is_dev)?;
    Ok(validated)
}

/// Extracts a deeply nested parameter value from the loaded project configuration.
pub fn get_parameter(validated: &ValidatedConfig, keys: &[&str]) -> Option<serde_yaml::Value> {
    let mut current = &validated.parameters;

    if keys.is_empty() {
        return Some(current.clone());
    }

    for key in keys {
        if let serde_yaml::Value::Mapping(map) = current {
            let yml_key = serde_yaml::Value::String((*key).to_string());
            if let Some(next) = map.get(&yml_key) {
                current = next;
            } else {
                return None;
            }
        } else {
            return None;
        }
    }
    Some(current.clone())
}

/// Scans the target configuration file and injects an empty parameters block if missing.
pub fn add_empty_parameters_block(project_root: &Utf8Path) -> anyhow::Result<bool> {
    let Some(yml_path) = base_configuration_path(project_root)? else {
        return Ok(false);
    };

    let content = fs::read_to_string(&yml_path).context("Failed to read project configuration.")?;
    let raw_value: serde_yaml::Value =
        serde_yaml::from_str(&content).context("Failed to parse project configuration.")?;

    if let serde_yaml::Value::Mapping(mut map) = raw_value {
        let aliases = ["parameters", "parameter", "params", "param"];
        let found = aliases
            .iter()
            .any(|&a| map.contains_key(&serde_yaml::Value::String(a.to_string())));

        if found {
            return Ok(false);
        }

        map.insert(
            serde_yaml::Value::String("parameters".to_string()),
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        );

        let new_content =
            serde_yaml::to_string(&map).context("Failed to serialize configuration.")?;
        fs::write(&yml_path, new_content).context("Failed to write configuration.")?;
        Ok(true)
    } else {
        let mut map = serde_yaml::Mapping::new();
        map.insert(
            serde_yaml::Value::String("parameters".to_string()),
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        );
        let new_content =
            serde_yaml::to_string(&map).context("Failed to serialize new configuration.")?;
        fs::write(&yml_path, new_content).context("Failed to write updated configuration.")?;
        Ok(true)
    }
}

pub fn yml_read(is_dev: bool) -> anyhow::Result<ValidatedConfig> {
    let project_root = root().context("Could not find project root.")?;
    let project_root =
        Utf8PathBuf::try_from(project_root).context("Project root is not valid UTF-8.")?;
    yml_read_from(&project_root, is_dev)
}

pub fn yml_get() -> String {
    "projr yml content".to_string()
}

fn normalize_r_data_layer(value: &mut Value, file: &Utf8Path) -> anyhow::Result<()> {
    if let Some(directories) = value.get_mut("directories").and_then(Value::as_object_mut) {
        let aliases: Vec<_> = directories
            .keys()
            .filter(|label| {
                label.eq_ignore_ascii_case("data") || label.eq_ignore_ascii_case("output-r-data")
            })
            .cloned()
            .collect();
        anyhow::ensure!(
            aliases.len() <= 1,
            "Conflicting data/output-r-data declarations in {file}"
        );
        if let Some(label) = aliases.first() {
            let mut directory = directories
                .get(label)
                .unwrap()
                .as_object()
                .context("output-r-data declaration must be a mapping")?
                .clone();
            if let Some(path) = directory.get("path") {
                let path = path
                    .as_str()
                    .context("output-r-data path must be a string when present")?;
                let root = file.parent().context("Configuration has no project root")?;
                anyhow::ensure!(
                    crate::path_safety::resolve_path(
                        make_absolute(root, Utf8Path::new(path)).as_std_path(),
                        true
                    )? == crate::path_safety::resolve_path(root.join("data").as_std_path(), true)?,
                    "output-r-data has fixed final destination <project>/data in {file}"
                );
            }
            directory.insert("path".to_owned(), Value::String("data".to_owned()));
            let original = std::mem::take(directories);
            for (key, entry) in original {
                if &key == label {
                    directories
                        .insert("output-r-data".to_owned(), Value::Object(directory.clone()));
                } else {
                    directories.insert(key, entry);
                }
            }
        }
    }
    // projr's `data` label is an alias of the fixed output-r-data role.
    {
        if let Some(remotes) = value
            .get_mut("remotes")
            .and_then(|value| value.get_mut("local"))
            .and_then(Value::as_object_mut)
        {
            for remote in remotes.values_mut() {
                if let Some(content) = remote.get_mut("content").and_then(Value::as_array_mut) {
                    for label in content {
                        if label
                            .as_str()
                            .is_some_and(|label| label.eq_ignore_ascii_case("data"))
                        {
                            *label = Value::String("output-r-data".to_owned());
                        }
                    }
                }
            }
        }
    }
    {
        fn remote_labels(remote: &mut Value) {
            for key in ["content", "source"] {
                if let Some(labels) = remote.get_mut(key).and_then(Value::as_array_mut) {
                    for label in labels {
                        if label
                            .as_str()
                            .is_some_and(|v| v.eq_ignore_ascii_case("data"))
                        {
                            *label = Value::String("output-r-data".into());
                        }
                    }
                }
            }
        }
        if let Some(build) = value.get_mut("build").and_then(Value::as_object_mut) {
            for provider in ["local", "github"] {
                if let Some(remotes) = build.get_mut(provider).and_then(Value::as_object_mut) {
                    for remote in remotes.values_mut() {
                        remote_labels(remote);
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_yml_get() {
        assert_eq!(yml_get(), "projr yml content");
    }

    #[test]
    fn test_git_config_opt_parsing() {
        let yaml_bool_true = "
directories: {}
build:
  git: true
";
        let config_true: ProjConfig = serde_yaml::from_str(yaml_bool_true).unwrap();
        assert_eq!(config_true.build.git, GitConfigOpt::Boolean(true));

        let yaml_bool_false = "
directories: {}
build:
  git: false
";
        let config_false: ProjConfig = serde_yaml::from_str(yaml_bool_false).unwrap();
        assert_eq!(config_false.build.git, GitConfigOpt::Boolean(false));

        let yaml_detailed = "
directories: {}
build:
  git:
    commit: true
    push: false
";
        let config_detailed: ProjConfig = serde_yaml::from_str(yaml_detailed).unwrap();
        assert_eq!(
            config_detailed.build.git,
            GitConfigOpt::Detailed(GitConfig {
                commit: Some(true),
                push: Some(false),
                add_untracked: None,
                tag: None,
            })
        );
    }

    #[test]
    fn targeted_ignore_rbuild_keeps_generated_git_rules_distinct_from_opt_out() {
        for (yaml, git) in [
            ("ignore-rbuild: false", None),
            ("ignore-rbuild: false\nignore-git: manual", Some(false)),
        ] {
            let dir: DirConfig = serde_yaml::from_str(yaml).unwrap();
            let policy = dir.resolved_ignore("scripts").unwrap();
            assert_eq!(policy.targets().unwrap(), (git, Some(false)));
        }
    }

    #[test]
    fn projr_accepted_keys_validate_values() {
        let config: ProjConfig = serde_yaml::from_str(
            "settings:\n  hashing:\n    approach: legacy\n    cores: 2\nbuild:\n  cite: {cff: true, inst-citation: false}\n  package: anything\n  git: {commit: true, add-untracked: false}\n",
        )
        .unwrap();
        let hashing = config.settings.hashing.unwrap();
        assert_eq!(hashing.approach, Some(HashingApproach::Legacy));
        assert_eq!(hashing.cores.map(|cores| cores.get()), Some(2));
        assert!(matches!(
            config.build.cite,
            Some(CiteConfig::Files(CiteFiles {
                cff: Some(true),
                ..
            }))
        ));
        assert!(matches!(
            config.build.git,
            GitConfigOpt::Detailed(GitConfig {
                add_untracked: Some(false),
                ..
            })
        ));
        let cite: ProjConfig = serde_yaml::from_str("build:\n  cite: false\n").unwrap();
        assert_eq!(cite.build.cite, Some(CiteConfig::All(false)));
        for bad in [
            "settings:\n  hashing:\n    approach: fast\n",
            "settings:\n  hashing:\n    cores: 0\n",
            "settings:\n  hashing:\n    threads: 2\n",
            "build:\n  cite: {bib: true}\n",
            "build:\n  cite: yes-please\n",
            "build:\n  git: {add-untracked: maybe}\n",
            "build:\n  git: {tag: maybe}\n",
            "build:\n  profile: other\n",
        ] {
            assert!(serde_yaml::from_str::<ProjConfig>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn scalar_and_list_hooks_preserve_literal_paths() {
        let hooks: HooksConfig = serde_yaml::from_str("pre: ' a.py'\npost: [' a.py']").unwrap();
        assert_eq!(hooks.pre, Some(vec![" a.py".to_string()]));
        assert_eq!(hooks.post, hooks.pre);
    }

    #[test]
    fn script_lists_accept_projr_exclude_entries_and_reject_empty_entries() {
        let config: ProjConfig = serde_yaml::from_str(
            "build:\n  scripts:\n    - a.R\n    - exclude: ' scratch.R '\n    - '!b.R'\ndev:\n  scripts:\n    - exclude: '*.qmd'\n",
        )
        .unwrap();
        assert_eq!(config.build.scripts.unwrap(), ["a.R", "!scratch.R", "!b.R"]);
        assert_eq!(config.dev.scripts.unwrap(), ["!*.qmd"]);
        for bad in [
            "build:\n  scripts:\n    -\n",
            "build:\n  scripts: ['  ']\n",
            "build:\n  scripts:\n    - exclude: ''\n",
            "build:\n  scripts:\n    - include: a.R\n",
            "build:\n  scripts:\n    - {exclude: a.R, other: b.R}\n",
            "build:\n  scripts:\n    - 3\n",
        ] {
            assert!(serde_yaml::from_str::<ProjConfig>(bad).is_err(), "{bad}");
        }
        let scalar: ProjConfig = serde_yaml::from_str("build:\n  scripts: ' a.R '\n").unwrap();
        assert_eq!(scalar.build.scripts.unwrap(), ["a.R"]);
        assert!(serde_yaml::from_str::<ProjConfig>("build:\n  scripts: {a: b}\n").is_err());
        let empty: ProjConfig = serde_yaml::from_str("build:\n  scripts: []\n").unwrap();
        assert_eq!(empty.build.scripts, Some(vec![]));
        let omitted: ProjConfig = serde_yaml::from_str("build: {}\n").unwrap();
        assert_eq!(omitted.build.scripts, None);
    }

    #[test]
    fn restrictions_use_projr_keys() {
        let parse = |text: &str| serde_yaml::from_str::<RestrictionsConfig>(text);
        assert_eq!(
            parse("branch: true\n").unwrap().branch,
            Some(BranchRestriction::Any(true))
        );
        assert_eq!(
            parse("branch: false\n").unwrap().branch,
            Some(BranchRestriction::Any(false))
        );
        assert_eq!(
            parse("branch: main\n").unwrap().branch,
            Some(BranchRestriction::Only(vec!["main".into()]))
        );
        assert!(parse("branch: 3\n").is_err());
        assert_eq!(
            parse("branch: []\n").unwrap().branch,
            Some(BranchRestriction::Only(vec![]))
        );
        assert_eq!(parse("{}\n").unwrap().not_behind_git().unwrap(), None);
        assert_eq!(
            parse("not_behind_git: true\n")
                .unwrap()
                .not_behind_git()
                .unwrap(),
            Some(true)
        );
        assert_eq!(
            parse("not_behind: false\n")
                .unwrap()
                .not_behind_git()
                .unwrap(),
            Some(false)
        );
        assert!(
            parse("not_behind: false\nnot_behind_git: false\n")
                .unwrap()
                .not_behind_git()
                .is_err()
        );
        assert_eq!(parse("rule: base\n").unwrap().rule, Some(VersionRule::Base));
        assert_eq!(
            parse("rule: target_version_not_behind\n").unwrap().rule,
            Some(VersionRule::Target)
        );
        assert_eq!(
            parse("not_behind_remote: false\n")
                .unwrap()
                .not_behind_remote,
            Some(RemoteCheck::All(false))
        );
        assert_eq!(
            parse("not_behind_remote: reports\n")
                .unwrap()
                .not_behind_remote,
            Some(RemoteCheck::Titles(vec!["reports".into()]))
        );
        assert_eq!(
            parse("not_behind_remote: [github:reports, backup]\n")
                .unwrap()
                .not_behind_remote,
            Some(RemoteCheck::Titles(vec![
                "github:reports".into(),
                "backup".into()
            ]))
        );
        assert!(
            parse("not_behind_remote: {github: [reports]}\n")
                .unwrap_err()
                .to_string()
                .contains("<type>:<title>")
        );
        for removed in [
            "only_branches: [main]\n",
            "not_branches: [x]\n",
            "rule: newest\n",
            "not_behind_remote: 3\n",
        ] {
            assert!(parse(removed).is_err(), "{removed}");
        }
    }
}

#[cfg(test)]
mod parameter_tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn test_parameter_aliases() {
        let yaml_params = "
params:
  key1: val1
";
        let config: ProjConfig = serde_yaml::from_str(yaml_params).unwrap();
        assert_eq!(config.parameters["key1"], "val1");
    }

    #[test]
    fn test_multiple_aliases_conflict() {
        let temp = TempDir::new().unwrap();
        let root_path = temp.path();
        fs::write(root_path.join("VERSION"), "v1.0.0").unwrap();
        let yaml_conflict = "
parameters:
  key1: val1
params:
  key2: val2
";
        fs::write(root_path.join("_projr.yml"), yaml_conflict).unwrap();
        let result = yml_read_from(camino::Utf8Path::from_path(root_path).unwrap(), false);
        assert!(result.is_err());
    }
}
