//! Per-build environment values. Never mutates the parent process environment.
use anyhow::Context;
use camino::Utf8Path;
use std::{
    collections::{BTreeMap, HashSet},
    ffi::{OsStr, OsString},
    fs,
    process::Command,
};

/// Keys a checkout's `_environment` files cannot set: approval locations and
/// destinations for API credentials belong to the user (projr 0.16.0 `R/env.R`
/// `.env_var_set_line`). Matched case-insensitively, as on Windows.
const USER_ONLY: [&str; 8] = [
    "R_USER_CONFIG_DIR",
    "XDG_CONFIG_HOME",
    "PROJR_RUN_CONFIG",
    "PROJR_MAX_DOWNLOAD_SIZE",
    "PROJR_UV_VERSION",
    "GITHUB_API_URL",
    "PROJR_ZENODO_API",
    "HF_ENDPOINT",
];

pub(crate) fn user_only(key: &str) -> bool {
    let key = key.to_ascii_uppercase();
    key.starts_with("PROJR_BUILD_") || USER_ONLY.contains(&key.as_str())
}

// Intentionally no Debug implementation: values may include credentials.
#[derive(Clone)]
pub(crate) struct RunEnvironment {
    values: BTreeMap<OsString, OsString>,
    /// Owned by this build. Inherited variables cannot select Git exclusions.
    pub(crate) build_context: Option<std::path::PathBuf>,
    working_directory: Option<std::path::PathBuf>,
    rscript: Option<std::path::PathBuf>,
    runner_logs_to_stderr: bool,
    /// Configured `profile.quarto` names, given only to Quarto commands.
    pub(crate) quarto_profiles: Vec<String>,
    /// Frozen standalone Quarto HTML embedding fallback.
    pub(crate) self_contained_html: bool,
}

impl RunEnvironment {
    pub(crate) fn inherited() -> Self {
        Self {
            values: std::env::vars_os()
                .map(|(key, value)| (normalize_key(&key), value))
                .collect(),
            build_context: None,
            working_directory: None,
            rscript: None,
            runner_logs_to_stderr: false,
            quarto_profiles: Vec::new(),
            self_contained_html: true,
        }
    }

    pub(crate) fn resolve(explicit: Option<&str>, root: &Utf8Path) -> anyhow::Result<Self> {
        let mut environment = Self::inherited();
        // A supplied list already includes all active layers, even when empty.
        match explicit {
            Some(profile) => environment.set("PROJR_PROFILE", profile),
            None => environment.set(
                "PROJR_PROFILE",
                crate::run_context::configuration_profiles_from(root, None)?.join(","),
            ),
        }
        // Only the inherited and local values select files (projr R/env.R:75-84).
        environment.load_file(&root.join("_environment.local"))?;
        let active = environment.text("PROJR_PROFILE").unwrap_or_default();
        let quarto = match environment.quarto_override() {
            Some(value) => value
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect(),
            None => crate::yml::configured_quarto_profiles(root, active)?,
        };
        anyhow::ensure!(
            quarto.iter().all(|name| name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')),
            "Invalid environment profile name"
        );
        let projr = crate::profile::parse_active_profiles(active);
        let mut seen = HashSet::new();
        for profile in quarto.iter().chain(&projr) {
            if profile != "required" && seen.insert(profile) {
                environment.load_file(&root.join(format!("_environment-{profile}")))?;
            }
        }
        environment.load_file(&root.join("_environment"))?;
        // A native override loaded from an environment file also controls rendering.
        if !environment.quarto_profile_active() {
            environment.quarto_profiles = quarto;
        }
        let required = root.join("_environment.required");
        if crate::yml::configuration_entry_exists(&required)? {
            let text =
                fs::read_to_string(&required).context("Cannot read required environment file")?;
            for (index, key) in crate::env::required_environment_keys(&text)? {
                if environment.value(&key).is_none() {
                    anyhow::bail!(
                        "Required environment variable is missing (entry {} in {required})",
                        index + 1
                    );
                }
            }
        }
        Ok(environment)
    }

    fn load_file(&mut self, file: &Utf8Path) -> anyhow::Result<()> {
        if crate::yml::configuration_entry_exists(file)? {
            for (key, value) in crate::env::read_environment_file(file)? {
                if user_only(&key) {
                    continue;
                }
                let key = normalize_key(OsStr::new(&key));
                // projr ignores empty assignments but can fill an empty override (R/env.R:155,197).
                let tool_profile = key == "QUARTO_PROFILE" || key == "RENV_PROFILE";
                if tool_profile && value.is_empty() {
                    continue;
                }
                if self
                    .values
                    .get(&key)
                    .is_none_or(|current| tool_profile && current.is_empty())
                {
                    self.values.insert(key, value.into());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn value(&self, key: &str) -> Option<&OsStr> {
        self.values
            .get(&normalize_key(OsStr::new(key)))
            .map(OsString::as_os_str)
    }

    pub(crate) fn text(&self, key: &str) -> Option<&str> {
        self.value(key).and_then(OsStr::to_str)
    }

    pub(crate) fn set(&mut self, key: &str, value: impl Into<OsString>) {
        self.values
            .insert(normalize_key(OsStr::new(key)), value.into());
    }

    pub(crate) fn set_working_directory(&mut self, directory: std::path::PathBuf) {
        self.working_directory = Some(directory);
    }

    /// Keep native replay diagnostics on stderr so stdout can hold one result.
    pub(crate) fn replay_at(&mut self, root: &Utf8Path) {
        self.values.retain(|key, _| {
            !key.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
        });
        self.set("GIT_ALLOW_PROTOCOL", "file");
        self.set("GIT_TERMINAL_PROMPT", "0");
        self.set(crate::NON_INTERACTIVE_ENV, "true");
        self.set(crate::PROJECT_ROOT_ENV, root.as_str());
        self.set("PROJR_AUTO_INSTALL", "false");
        self.set_working_directory(root.as_std_path().to_owned());
        self.runner_logs_to_stderr = true;
    }

    pub(crate) fn set_rscript(&mut self, path: Option<std::path::PathBuf>) {
        self.rscript = path;
    }

    /// Applies configured `profile.quarto` names to every `quarto` command, as
    /// projr passes them to `quarto::quarto_render(profile =)`
    /// (SATVILab/projr@5f915ef `R/build-engines.R:29-51`). The caller selects them
    /// when `QUARTO_PROFILE` is unset or empty. An explicit engine argument
    /// takes precedence. Scripts and hooks are unaffected.
    pub(crate) fn set_quarto_profiles(&mut self, profiles: &[String]) {
        self.quarto_profiles = profiles.to_vec();
    }

    // projr checks the raw value before trimming individual names (R/env.R:103-109).
    fn quarto_override(&self) -> Option<&str> {
        self.text("QUARTO_PROFILE")
            .filter(|value| !value.is_empty())
    }

    /// Whether Quarto commands run with a profile (`QUARTO_PROFILE` or `profile.quarto`).
    pub(crate) fn quarto_profile_active(&self) -> bool {
        !self.quarto_profiles.is_empty() || self.quarto_override().is_some()
    }

    pub(crate) fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let program = program.as_ref();
        let selected = if program == OsStr::new("Rscript") {
            self.rscript
                .as_deref()
                .map(std::path::Path::as_os_str)
                .unwrap_or(program)
        } else {
            program
        };
        let mut command = Command::new(selected);
        command.env_clear().envs(&self.values);
        if !self.quarto_profiles.is_empty() && program == OsStr::new("quarto") {
            command.env("QUARTO_PROFILE", self.quarto_profiles.join(","));
        }
        if let Some(directory) = &self.working_directory {
            command.current_dir(directory);
        }
        if self.runner_logs_to_stderr {
            command.stdout(std::process::Stdio::from(std::io::stderr()));
        }
        if self.non_interactive() {
            command.stdin(std::process::Stdio::null());
        }
        command
    }

    pub(crate) fn non_interactive(&self) -> bool {
        self.text(crate::NON_INTERACTIVE_ENV)
            .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
    }
}

fn normalize_key(key: &OsStr) -> OsString {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        // Preserve non-Unicode native keys; normalize the conventional ASCII key alphabet.
        OsString::from_wide(
            &key.encode_wide()
                .map(|value| {
                    if (97..=122).contains(&value) {
                        value - 32
                    } else {
                        value
                    }
                })
                .collect::<Vec<_>>(),
        )
    }
    #[cfg(not(windows))]
    {
        key.to_owned()
    }
}
