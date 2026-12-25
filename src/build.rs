use crate::path_safety::retained_output;
use crate::version::{version_get_from, version_set_at_with_sync};
use crate::yml::ProjConfig;
use std::fs;
use std::io::ErrorKind::{NotADirectory, NotFound};
use std::path::Path;

/// Defines the mode of the build cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildMode {
    /// Development run (`proj build-dev`)
    Dev,
    /// Production run, bumping major version (`proj build --major`)
    ProdMajor,
    /// Production run, bumping minor version (`proj build --minor`)
    ProdMinor,
    /// Production run, bumping patch version (`proj build --patch` or default)
    ProdPatch,
}

/// Execution-directory policy, independent of captured project identity and paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionDirectory {
    /// Scripts inherit the invocation cwd; document renderers retain native defaults.
    Native,
    /// Explicit project-root cwd for supported script/Quarto/individual Rmd runners.
    Project,
}

use crate::build_pre::run_pre_flight_checks_in;
/// Runs the build pipeline for the project within the provided `project_root`.
///
/// Ensures mutual exclusion rules are enforced regarding `_quarto.yml` and `_bookdown.yml`,
/// resolves targets using explicit `build.scripts` configuration or fallback auto-discovery,
/// reorders execution according to constraints, and delegates script execution.
///
/// # Errors
///
/// Returns an error if structural validation constraints fail (e.g., both Quarto and Bookdown configs are present and script configs conflict),
/// if the scripts fail to execute, or if IO operations fail.
///
/// ```rust
/// use std::path::PathBuf;
/// use proj::build::{build_project, BuildMode};
/// use tempfile::TempDir;
///
/// let temp = TempDir::new().unwrap();
/// std::fs::write(temp.path().join("VERSION"), "Version: v1.0.0").unwrap();
/// // Create a dummy _projr.yml to avoid fallback searching which executes everything
/// // We set push: false so we don't trigger GitHub token lookups in CI without env vars
/// std::fs::write(temp.path().join("_projr.yml"), "directories:\n  cache:\n    path: _tmp\nbuild:\n  scripts: []\n  git:\n    commit: false\n    push: false\nconfig:\n  git:\n    use_proj_cred_helper: false").unwrap();
/// build_project(camino::Utf8Path::from_path(temp.path()).unwrap(), BuildMode::ProdPatch, None, None).unwrap();
/// ```
use crate::git::{check_git_profile_in, create_git_provider_in, is_git_installed_in};
use crate::run_environment::RunEnvironment;
use crate::yml::GlobalConfig;

pub fn post_build_sync(config: &GlobalConfig, repo_dir: camino::Utf8PathBuf) -> anyhow::Result<()> {
    post_build_sync_in(config, &repo_dir, &RunEnvironment::inherited())
}

fn post_build_sync_in(
    config: &GlobalConfig,
    root: &camino::Utf8Path,
    inherited: &RunEnvironment,
) -> anyhow::Result<()> {
    let mut environment = inherited.clone();
    environment.set(
        "PROJCLI_GIT_TOKEN_OVERRIDE",
        config.git.use_proj_cred_helper.to_string(),
    );
    let target = crate::git::push_target_in(root, &environment)?;
    publish_git_in(
        root,
        &environment,
        config.git.engine,
        "chore: automated workspace build update",
        Some(&target),
    )
}

fn publish_git_in(
    root: &camino::Utf8Path,
    environment: &RunEnvironment,
    engine: crate::yml::GitEngine,
    message: &str,
    target: Option<&crate::git::PushTarget>,
) -> anyhow::Result<()> {
    publish_git_recorded_in(root, environment, engine, message, target, None, None)
}

fn publish_git_recorded_in(
    root: &camino::Utf8Path,
    environment: &RunEnvironment,
    engine: crate::yml::GitEngine,
    message: &str,
    target: Option<&crate::git::PushTarget>,
    tag: Option<&str>,
    mut outcome: Option<&mut crate::attempt_log::GitOutcome>,
) -> anyhow::Result<()> {
    use crate::attempt_log::Status;
    let provider = create_git_provider_in(engine, root.to_owned(), environment)?;
    if let Some(target) = target {
        crate::git::validate_push_target_in(root, environment, target)?;
    }
    if let Some(outcome) = outcome.as_deref_mut() {
        outcome.commit = Status::Started;
    }
    let committed = provider.commit_all(message);
    if let Some(outcome) = outcome.as_deref_mut() {
        outcome.commit = if committed.is_ok() {
            Status::Completed
        } else {
            Status::Failed
        };
        if committed.is_ok() {
            outcome.head = crate::git::head_in(root, environment);
        }
    }
    committed?;
    if let Some(target) = target {
        push_recorded_in(root, environment, provider.as_ref(), target, tag, outcome)?;
    }
    Ok(())
}

/// Push the current commit to the captured upstream, recording the outcome.
/// With `tag` (projr 0.16.1 `build.git.tag`), the commit and
/// `refs/tags/<tag>` are pushed atomically: both land or neither does.
fn push_recorded_in(
    root: &camino::Utf8Path,
    environment: &RunEnvironment,
    provider: &dyn crate::git::GitProvider,
    target: &crate::git::PushTarget,
    tag: Option<&str>,
    outcome: Option<&mut crate::attempt_log::GitOutcome>,
) -> anyhow::Result<()> {
    use crate::attempt_log::Status;
    crate::git::validate_push_target_in(root, environment, target)?;
    let mut outcome = outcome;
    if let Some(outcome) = outcome.as_deref_mut() {
        outcome.push = Status::Started;
    }
    // Push the recorded build commit explicitly, as projr does, so the pushed
    // commit and the receipt's match even if a hook moved HEAD.
    let source = outcome
        .as_deref()
        .and_then(|outcome| outcome.head.clone())
        .unwrap_or_else(|| "HEAD".into());
    let branch = format!("{source}:{}", target.reference);
    let pushed = match tag {
        Some(tag) => provider.push_refs(
            &target.remote,
            &[&branch, &format!("{source}:refs/tags/{tag}")],
            true,
        ),
        None => provider.push(&target.remote, &branch),
    };
    if let Some(outcome) = outcome {
        outcome.push = if pushed.is_ok() {
            Status::Completed
        } else {
            Status::Failed
        };
    }
    pushed
}

pub fn build_project(
    project_root: &camino::Utf8Path,
    mode: BuildMode,
    cli_profile: Option<&str>,
    description: Option<&str>,
) -> anyhow::Result<()> {
    build_project_with_policies(
        project_root,
        mode,
        cli_profile,
        description,
        None,
        None,
        &BuildSelection::default(),
    )
}

/// Command-line script, pipeline and one-off archive choices for one build.
///
/// `pipeline` (`--pipeline`) replaces `build.pipeline`/`dev.pipeline`, and
/// `scripts` (`--scripts`) replaces the inline scripts while still combining with
/// a selected pipeline, as projr's `pipeline` and `scripts` arguments do.
///
/// ```rust
/// let selection = proj::BuildSelection::default();
/// assert!(selection.pipeline.is_none() && selection.scripts.is_none());
/// ```
#[derive(Debug, Default, Clone, PartialEq)]
pub struct BuildSelection {
    /// Pipeline names or globs, or `Selection::None` for no pipeline.
    pub pipeline: Option<crate::pipeline::Selection>,
    /// Script entries in place of the configured inline scripts.
    pub scripts: Option<Vec<String>>,
    /// One-off archives (`--archive-local`, `--archive-github`, `--always-archive`);
    /// production builds only.
    pub archive: crate::one_off_archive::OneOffArchives,
    /// Per-engine renderer options (`--args-engine`, projr's `args_engine`);
    /// see [`crate::engines::EngineArgs::resolve`].
    pub args_engine: Option<serde_json::Value>,
}

/// Runs a build with an explicit execution-directory policy.
/// Native captures invocation cwd once without mutating process cwd. Project
/// overrides supported runners; project-wide Bookdown override is unsupported.
/// Root/profile/version context remains independent. Errors preserve the same
/// managed-state boundary as build_project; arbitrary external script effects are
/// not a sandbox guarantee.
pub fn build_project_with_execution(
    project_root: &camino::Utf8Path,
    mode: BuildMode,
    cli_profile: Option<&str>,
    description: Option<&str>,
    execution: ExecutionDirectory,
) -> anyhow::Result<()> {
    build_project_with_clear_stage(
        project_root,
        mode,
        cli_profile,
        description,
        execution,
        None,
    )
}

/// Adds an explicit clear-stage override above merged settings and legacy environment.
pub fn build_project_with_clear_stage(
    project_root: &camino::Utf8Path,
    mode: BuildMode,
    cli_profile: Option<&str>,
    description: Option<&str>,
    execution: ExecutionDirectory,
    clear_stage: Option<crate::yml::OutputClearStage>,
) -> anyhow::Result<()> {
    build_project_with_policies(
        project_root,
        mode,
        cli_profile,
        description,
        Some(execution),
        clear_stage,
        &BuildSelection::default(),
    )
}

/// Applies explicit command overrides above merged runtime settings.
/// An explicitly empty profile is invalid. Omit it to use the configured selection.
pub fn build_project_with_policies(
    project_root: &camino::Utf8Path,
    mode: BuildMode,
    cli_profile: Option<&str>,
    description: Option<&str>,
    execution_override: Option<ExecutionDirectory>,
    clear_stage: Option<crate::yml::OutputClearStage>,
    selection: &BuildSelection,
) -> anyhow::Result<()> {
    let caller_directory =
        std::env::current_dir().context("Cannot capture invocation working directory")?;
    let resolved_root = crate::project::resolve_project_root(Some(project_root))?;
    let project_root = resolved_root.as_path();
    let attempt = crate::attempt::Attempt::acquire(project_root)
        .with_context(|| format!("Cannot acquire build writer ownership at {project_root}"))?;
    let diagnostic_before = crate::attempt_log::diagnostic_version(project_root);
    let mut diagnostic_stage = "preflight";
    let mut distribution_started = false;
    // GitHub Releases this build created before hooks; reported if it then fails.
    let mut created_releases: Vec<crate::attempt_log::CreatedRelease> = Vec::new();
    let mut diagnostic_allowed = true;
    let result = (|| -> anyhow::Result<()> {
        let is_dev = mode == BuildMode::Dev;
        let is_prod_run = matches!(
            mode,
            BuildMode::ProdMajor | BuildMode::ProdMinor | BuildMode::ProdPatch
        );

        // ==========================================
        // STEP A: Resolve Per-Run Environment
        // ==========================================
        // Configuration errors preserve project inputs; owned production failures retain local diagnostics.
        anyhow::ensure!(cli_profile != Some(""), "Build profile must not be empty");
        let profiles = crate::run_context::build_profiles(cli_profile, project_root)?;
        let profile_text = profiles.active.join(",");
        let mut environment = RunEnvironment::resolve(Some(&profile_text), project_root)
            .context("Failed to resolve build environment")?;
        environment.set(crate::PROJECT_ROOT_ENV, project_root.as_str());
        let quarto_profiles = environment.quarto_profiles.clone();

        // ==========================================
        // STEP B: Pre-Build Validation & Execution
        // ==========================================

        // Validate renv before seeding a project that only has local or named layers.
        let read_configuration = || -> anyhow::Result<_> {
            let (combined, layers) =
                crate::yml::get_combined_layers(Some(&profile_text), project_root)
                    .context("Failed to read project configuration")?;
            let renv =
                crate::r_housekeeping::selected_profile(project_root, &layers, &environment)?;
            if !is_dev && renv.as_deref().is_some_and(|name| name != "default") {
                let build = &combined["build"];
                anyhow::ensure!(
                    build["output_run"].as_bool() == Some(false)
                        || crate::yml::renv_setting(&build["renv"])?
                            == crate::yml::RenvSnapshot::Never,
                    "Named renv snapshots are not supported. Set build.renv: false or use the default profile"
                );
            }
            Ok((combined, layers, renv))
        };
        let mut settings = read_configuration()?;
        if crate::profile::write_starter(project_root, &environment)? {
            settings = read_configuration()?;
        }
        // Null directory overrides can inherit their mappings from the starter.
        let (combined, layers, renv_profile) = settings;
        let directory_order = crate::run_context::directory_order(&combined);
        let analysis_configuration =
            (!is_dev).then(|| crate::config_evidence::Fingerprint::capture(&combined));
        let project_config: ProjConfig = serde_json::from_value(combined)
            .context("Failed to deserialize combined configuration")?;
        if let Some(name) = &renv_profile {
            environment.set("RENV_PROFILE", name.as_str());
        }
        crate::yml::require_active_configuration_for_profiles(project_root, &profiles.active)?;
        let config = project_config.validate_and_resolve(project_root, is_dev)?;
        let managed_destination = |path: &camino::Utf8Path| -> anyhow::Result<camino::Utf8PathBuf> {
            let physical =
                crate::path_safety::resolve_path(project_root.join(path).as_std_path(), true)?;
            let base = camino::Utf8PathBuf::from_path_buf(physical)
                .map_err(|_| anyhow::anyhow!("Destination path must be UTF-8"))?;
            if renv_profile.is_some() {
                for protected in ["renv", "renv.lock"] {
                    anyhow::ensure!(
                        !crate::path_safety::portable_paths_overlap(
                            &project_root.join(protected),
                            &base
                        ),
                        "Managed destination overlaps selected renv state"
                    );
                }
            }
            Ok(base)
        };
        // Preview recovery captures every legacy store. Production writes selected
        // stores even with output_run disabled. Check both before tool probes.
        let selected_stores = config.dest.iter().filter_map(|name| {
            config
                .remotes
                .local
                .as_ref()?
                .get(name)
                .map(|store| &store.path)
        });
        if renv_profile.is_some() {
            if is_dev {
                for store in config
                    .remotes
                    .local
                    .iter()
                    .flat_map(|stores| stores.values())
                {
                    managed_destination(&store.path)?;
                }
            } else {
                for path in selected_stores.clone() {
                    managed_destination(path)?;
                }
            }
        }
        environment.self_contained_html = config.settings.self_contained_html.unwrap_or(true);
        let rscript = project_config.config.r.executable(project_root)?;
        environment.set_rscript(rscript.clone());
        let mut destinations = crate::remote_registry::selected(&project_config)?;
        // build.source: production builds fetch raw inputs before hooks; development
        // builds only with dev.source: true (decision D3, unlike projr).
        let source_targets = if !is_dev || project_config.dev.source == Some(true) {
            crate::source::configured(&project_config)?
        } else {
            Vec::new()
        };
        // projr's one-off archives join the selected destinations before any plan
        // is frozen; they act only in production builds that publish.
        let one_off = if !is_dev && config.output_run.unwrap_or(true) {
            crate::one_off_archive::selected(&project_config, &directory_order, &selection.archive)?
        } else {
            anyhow::ensure!(
                !is_dev || !selection.archive.is_requested(),
                "One-off archives (--archive-local, --archive-github) apply to production builds only"
            );
            Vec::new()
        };
        for (provider, value) in &one_off {
            let selected = if *provider == "local" {
                &mut destinations.local
            } else {
                &mut destinations.github
            };
            selected
                .get_or_insert_default()
                .insert(crate::one_off_archive::TITLE.into(), value.clone());
        }
        // Remote titles stay available to the pre-render archive version check.
        let mut remote_config = project_config.clone();
        crate::one_off_archive::register_in(&mut remote_config, &one_off);
        // The registered title must satisfy the same name rules later builds apply.
        crate::remote_registry::validate_names(&remote_config)
            .context("A one-off archive would register a conflicting remote name")?;
        let execution = execution_override
            .or(config.settings.execution_directory)
            .unwrap_or(ExecutionDirectory::Native);
        let execution_cwd = match execution {
            ExecutionDirectory::Native => caller_directory.as_path(),
            ExecutionDirectory::Project => project_root.as_std_path(),
        };
        environment.set_working_directory(execution_cwd.to_owned());
        let clear_stage = config.settings.clear_stage(
            clear_stage,
            config.clear_output.as_deref(),
            environment.text("PROJR_CLEAR_OUTPUT"),
        )?;
        if !is_dev && config.old_dev_remove == Some(true) {
            anyhow::bail!(
                "Automatic old development-cache removal is unsupported with safe routing; disable dev.old_dev_remove"
            );
        }
        let selected_cache = crate::paths::selected_cache(
            config
                .directories
                .iter()
                .map(|(label, directory)| (label.as_str(), directory.safe)),
        )?;
        environment.set(
            "PROJCLI_GIT_TOKEN_OVERRIDE",
            config.config.git.use_proj_cred_helper.to_string(),
        );
        let push_target = if config.git.push {
            Some(crate::git::push_target_in(project_root, &environment)?)
        } else {
            None
        };

        // 2. Git Capability Audit
        if config.git.commit {
            if !is_git_installed_in(&environment) {
                anyhow::bail!("Git is required for commit but not found on system PATH");
            }
            // TODO: migrate to camino
            check_git_profile_in(Some(project_root), &environment)
                .context("Failed to check Git profile capability")?;
            crate::git::require_clean_git_in(project_root, &environment)?;
        }
        if !is_dev {
            crate::pending_publication::require_none(project_root)?;
        }

        // 3. Resolve configs and hooks
        let quarto_exists = project_root.join("_quarto.yml").exists();
        let bookdown_exists = project_root.join("_bookdown.yml").exists();

        // Pipelines resolve before any hook; an unmatched entry fails here. Dev
        // builds run only dev.hooks unless a pipeline is selected explicitly
        // (decision D4); production hooks may publish or notify.
        let pipeline_plan = crate::pipeline::plan(
            &project_config,
            &layers,
            is_dev,
            selection.pipeline.as_ref(),
            selection.scripts.clone(),
        )?;
        if !pipeline_plan.names.is_empty() {
            eprintln!("Pipeline {}", pipeline_plan.names.join(", "));
        }
        // Hook files from either build mode or any pipeline never count as
        // discovered analysis (projr).
        let all_hooks = crate::pipeline::hook_groups(&project_config);
        let include_order = crate::directory_include::ordered(&project_config.directories)?;
        let build = project_config.build;
        let profile = Some(profile_text.clone());
        let build_scripts = &pipeline_plan.scripts;
        // Pre-flight Environment Verification
        let exclusions_only = |scripts: &[String]| {
            !scripts.is_empty() && scripts.iter().all(|item| item.starts_with('!'))
        };
        let outer_exclusions = build_scripts.as_deref().is_some_and(exclusions_only)
            && (pipeline_plan.step_pipelines.is_none() || pipeline_plan.names.is_empty());
        let quarto_exclusions = outer_exclusions && quarto_exists && !bookdown_exists;
        if bookdown_exists && outer_exclusions {
            anyhow::bail!(
                "Exclusion-only script lists are not supported with a Bookdown project; list the selected scripts and documents explicitly"
            );
        }
        if (bookdown_exists || quarto_exists)
            && pipeline_plan
                .step_pipelines
                .iter()
                .flatten()
                .any(|(_, pipeline)| pipeline.steps.as_deref().is_some_and(exclusions_only))
        {
            anyhow::bail!(
                "Exclusion-only pipeline steps require explicit chapters in a Quarto or Bookdown project"
            );
        }
        let mut resolved_files =
            crate::script_selection::resolve(project_root, &pipeline_plan, &config, || {
                let mut files = resolve_fallback_scripts(project_root, &all_hooks, &config)?;
                if quarto_exists || bookdown_exists {
                    files.retain(|file| !crate::engines::is_document(file));
                }
                Ok(files)
            })?;
        let (native_inspection, native_chapters) = if quarto_exclusions {
            // Selecting the effective profile can change which project inputs exist.
            // Validate the complete engine options once the surviving steps are known.
            if let Some(profile) = selection.args_engine.as_ref().and_then(|options| {
                options
                    .get("quarto_project")
                    .unwrap_or(options)
                    .get("profile")
            }) {
                let project = Some(crate::engines::ProjectEngine::Quarto);
                let args = crate::engines::EngineArgs::resolve(
                    &serde_json::json!({"profile": profile}),
                    &[crate::engines::Step::Project],
                    project,
                )?;
                if let Some(profiles) = args.quarto_profile() {
                    environment.set_quarto_profiles(profiles);
                }
            }
            let inspection = crate::embedding::inspect(project_root, project_root, &environment)?;
            let chapters =
                crate::script_selection::resolve(project_root, &pipeline_plan, &config, || {
                    let mut inputs =
                        crate::embedding::project_paths(project_root, &inspection, "input")?;
                    let readme = project_root.join("README.Rmd");
                    inputs.retain(|p| p != &readme);
                    Ok(inputs)
                })?;
            (Some(inspection), Some(chapters))
        } else {
            (None, None)
        };
        // The root README.Rmd is never analysis, even when selected (projr).
        resolved_files.retain(|file| {
            !file
                .strip_prefix(project_root)
                .is_ok_and(|relative| relative.as_str() == "README.Rmd")
        });

        if is_dev {
            eprintln!(
                "Selected analysis scripts (include order; project documents render together at the last one):"
            );
            for file in &resolved_files {
                eprintln!("  {}", file.strip_prefix(project_root).unwrap_or(file));
            }
        }

        let resolved_hooks = startup_hooks(project_root, &pipeline_plan, &config)?;

        if quarto_exists
            && bookdown_exists
            && (build_scripts.is_none()
                || resolved_files
                    .iter()
                    .any(|file| crate::engines::is_document(file)))
        {
            anyhow::bail!(
                "Mutual Exclusion Error: Both _quarto.yml and _bookdown.yml exist in the workspace, and the build.scripts key in _projr.yml is omitted or includes .qmd or .Rmd files. Aborting build."
            );
        }
        // A project renders when the build is automatic or selects one of its
        // documents (.qmd for Quarto, .Rmd for Bookdown). Other selected documents
        // render standalone, as in projr (`R/engines.R:57-85`).
        let present_project = match (quarto_exists, bookdown_exists) {
            (true, false) => Some(crate::engines::ProjectEngine::Quarto),
            (false, true) => Some(crate::engines::ProjectEngine::Bookdown),
            _ => None,
        };
        let project_engine = present_project.filter(|project| {
            build_scripts.is_none()
                || native_chapters
                    .as_ref()
                    .is_some_and(|chapters| !chapters.is_empty())
                || resolved_files.iter().any(|file| project.owns(file))
        });
        let chapters: Vec<camino::Utf8PathBuf> = native_chapters.unwrap_or_else(|| {
            resolved_files
                .iter()
                .filter(|file| project_engine.is_some_and(|project| project.owns(file)))
                .cloned()
                .collect()
        });
        let mut seen_chapters = std::collections::HashSet::new();
        for chapter in &chapters {
            anyhow::ensure!(
                seen_chapters.insert(chapter),
                "Quarto and Bookdown projects do not support repeated renders of individual documents: {chapter}"
            );
        }
        let standalone_documents: Vec<camino::Utf8PathBuf> = resolved_files
            .iter()
            .filter(|file| crate::engines::is_document(file) && !seen_chapters.contains(file))
            .cloned()
            .collect();
        let quarto_exists = project_engine == Some(crate::engines::ProjectEngine::Quarto);
        let bookdown_exists = project_engine == Some(crate::engines::ProjectEngine::Bookdown);
        let steps = crate::engines::plan(
            &resolved_files,
            build_scripts.is_some() && !quarto_exclusions,
            project_engine,
        );
        // Discovery can select nothing, or just a project render with no root scripts.
        let run_analysis = !steps.is_empty();
        let engine_args = match &selection.args_engine {
            Some(value) => crate::engines::EngineArgs::resolve(value, &steps, project_engine)?,
            None => crate::engines::EngineArgs::default(),
        };
        // projr: an args_engine profile wins over QUARTO_PROFILE and profile.quarto.
        if let Some(profiles) = engine_args.quarto_profile() {
            environment.set_quarto_profiles(profiles);
        }
        if bookdown_exists && execution == ExecutionDirectory::Project {
            anyhow::bail!(
                "Project-root execution override is not supported for project-wide Bookdown; use native execution"
            );
        }

        let has_document_analysis =
            quarto_exists || bookdown_exists || !standalone_documents.is_empty();
        if has_document_analysis {
            config
                .get_path(project_root, "docs")
                .context("Document rendering requires a declared docs directory")?;
        }
        let mut validation_files = resolved_files.clone();
        validation_files.extend(resolved_hooks.protected.iter().cloned());
        for file in &validation_files {
            if !crate::script_selection::supported(file) {
                anyhow::bail!(
                    "Unsupported selected script extension; select R, Python, QMD or R Markdown inputs"
                );
            }
        }
        if resolved_hooks
            .protected
            .iter()
            .any(|file| matches!(file.extension(), Some("qmd" | "Rmd" | "rmd")))
        {
            anyhow::bail!(
                "Document-rendering hooks have no supported output plan; use R/Python hooks and select documents as analysis"
            );
        }

        for file in &validation_files {
            if file.extension() == Some("qmd") {
                validate_quarto_input(project_root, file)?;
            }
        }
        if quarto_exists && build_scripts.is_none() {
            validate_implicit_quarto_roots(project_root, &config)?;
        }
        // Distinct inputs must not silently overwrite a shared final file or asset tree.
        if !standalone_documents.is_empty() {
            let mut destinations: Vec<camino::Utf8PathBuf> = Vec::new();
            let docs_root = config.get_path(project_root, "docs")?;
            for file in &standalone_documents {
                let docs = crate::script_selection::document_directory(
                    project_root,
                    file,
                    &docs_root,
                    &config,
                )?;
                let plan = document_output_paths(file, &docs, project_root)?;
                if renv_profile.is_some() {
                    for path in [&plan.target, &plan.assets]
                        .into_iter()
                        .chain(plan.intermediate.iter())
                    {
                        managed_destination(path)?;
                    }
                }
                for target in [&plan.destination, &plan.destination_assets] {
                    let identity = managed_destination(target)?;
                    anyhow::ensure!(
                        !destinations.iter().any(|previous| {
                            crate::path_safety::portable_paths_overlap(previous, &identity)
                        }),
                        "Selected documents collide at final output: {target}"
                    );
                    destinations.push(identity);
                }
            }
        }

        let restricted = if quarto_exists && build_scripts.is_some() {
            let inspection = match native_inspection {
                Some(info) => info,
                None => crate::embedding::inspect(project_root, project_root, &environment)?,
            };
            Some(crate::quarto_selection::Selection::capture(
                project_root,
                &inspection,
                &chapters,
            )?)
        } else {
            None
        };
        let r_actions = if is_dev {
            crate::r_housekeeping::Actions::default()
        } else {
            crate::r_housekeeping::production_actions(
                project_root,
                &build,
                config.output_run.unwrap_or(true),
            )?
        };
        crate::r_housekeeping::preflight(project_root, r_actions, &environment)?;

        let sync_description = config.settings.sync_description_version.unwrap_or(true);
        crate::version::diagnose_description(project_root, sync_description)?;

        // 4. VERSION Initialization Check
        let checkout_version = crate::version::checkout_version(project_root)?;
        let original_version = checkout_version.clone().unwrap_or(crate::ProjVersion {
            major: 0,
            minor: 0,
            patch: 1,
            dev: 0,
        });

        let version_before = original_version.to_string(true);
        let seed_preview_version = is_dev
            && original_version.dev == 0
            && project_root.join("VERSION").try_exists()?
            && crate::get::buildlog_base(project_root)?.as_deref() == Some(version_before.as_str());
        let (initial_version, next_version) =
            crate::run_context::version_plan(original_version.clone(), mode)?;
        // projr placeholders resolve once, before hooks, and stay frozen for the build.
        // Builds that publish nothing (previews, output_run: false) validate with inert values.
        let publishing = !is_dev && config.output_run.unwrap_or(true);
        let templates = if publishing {
            crate::template::Templates::for_build(project_root, &initial_version.to_string(true))?
        } else {
            crate::template::Templates::validation()
        };
        let mut ordinary = crate::publication::configured(
            project_root,
            destinations.local.as_ref(),
            &config,
            &templates,
        )?;
        // projr Git-ignores every local destination the build sends to, including
        // the one-off archive, even when it sends nothing this build
        // (`.ignore_auto_dest_local`). A destination inside the project is then
        // never left untracked after a commit-first build sends to it.
        let mut archive_ignores = one_off
            .iter()
            .filter(|(provider, _)| *provider == "local")
            .map(|(_, value)| {
                crate::publication::local_base(
                    project_root,
                    value.get("path").and_then(serde_json::Value::as_str),
                    &templates,
                )
                .map(|(_, base)| base)
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        for target in &ordinary {
            // History capture can claim a latest destination before the later collision checks.
            if renv_profile.is_some() {
                managed_destination(&target.base)?;
            }
            let (_, base) =
                crate::publication::local_base(project_root, Some(&target.path), &templates)?;
            if !archive_ignores.contains(&base) {
                archive_ignores.push(base);
            }
        }
        let github_specs = crate::github_publication::validate(
            project_root,
            destinations.github.as_ref(),
            &config,
        )?;
        let cas_trees =
            crate::cas_remote::configured(project_root, &destinations.cas, &config, &ordinary)?;
        let xet = crate::xet_remote::configured(
            project_root,
            &destinations.xet,
            &config,
            &ordinary,
            &cas_trees,
            &environment,
            is_dev,
        )?;
        let mut github = if !is_dev && config.output_run.unwrap_or(true) {
            crate::github_publication::capture(
                project_root,
                github_specs,
                &environment,
                &templates,
            )?
        } else {
            Vec::new()
        };
        let mut xet_others = destinations.github.clone().unwrap_or_default();
        xet_others.extend(destinations.github_cas.clone());
        let github_xet = crate::configured_xet_github::capture(
            project_root,
            &destinations.github_xet,
            &config,
            &environment,
            is_dev || !config.output_run.unwrap_or(true),
            Some(&xet_others),
            &templates,
        )?;
        let mut cas_others = destinations.github.clone().unwrap_or_default();
        cas_others.extend(destinations.github_xet.clone());
        let github_cas = crate::configured_cas_github::capture(
            project_root,
            &destinations.github_cas,
            &config,
            &environment,
            is_dev || !config.output_run.unwrap_or(true),
            Some(&cas_others),
            &templates,
        )?;
        // projr 0.16.1 `.build_release_check`: refuse `code`/`package` content
        // the build cannot generate before any hook runs. Builds that commit
        // send only after the commit unless a destination writes project
        // references (the `commit_first` condition below).
        let generated = crate::publish_retry::generated(&ordinary);
        let commit_before_send = !ordinary
            .iter()
            .any(|target| target.writes_project_metadata())
            && !github.iter().any(|target| target.writes_project_metadata())
            && config.dest.is_empty()
            && cas_trees.is_empty()
            && xet.is_empty()
            && github_xet.is_empty()
            && github_cas.is_empty();
        if publishing && !generated.is_empty() {
            crate::release_artifacts::check(
                project_root,
                &environment,
                &generated,
                config.git.commit,
                commit_before_send,
            )?;
        }
        if publishing {
            for target in &mut ordinary {
                target.capture_history(
                    commit_before_send && config.git.commit && push_target.is_some(),
                )?;
            }
            let archives = crate::archive_check::selected(
                project_root,
                &remote_config,
                &ordinary,
                &github,
                &templates,
                &environment,
            )?;
            crate::archive_check::check(
                &archives,
                &initial_version.to_string(true),
                remote_config
                    .build
                    .restrictions
                    .rule
                    .unwrap_or(crate::yml::VersionRule::Base),
                || {
                    // projr's `.version_completed_file()`: an existing VERSION
                    // without a development component, never DESCRIPTION or 0.0.1.
                    if let Some(version) = crate::history::last_completed(project_root)? {
                        return Ok(Some(version));
                    }
                    Ok(crate::get::buildlog_base(project_root)?.or_else(|| {
                        version_get_from(project_root)
                            .filter(|version| version.dev == 0)
                            .map(|version| version.to_string(true))
                    }))
                },
            )?;
        }
        let output_build = !is_dev && config.output_run.unwrap_or(true);
        let staging_version = if !is_dev || checkout_version.is_some() {
            Some(initial_version.clone())
        } else {
            None
        };
        let version_stage = crate::paths::version_stage(
            &config.build_root(project_root)?,
            staging_version.as_ref(),
        );
        crate::path_safety::resolve_path(version_stage.as_std_path(), true)?;
        anyhow::ensure!(
            !version_stage.try_exists()? || version_stage.is_dir(),
            "Build staging path is not a directory: {version_stage}"
        );
        // Recovery can replace managed outputs even in a preview.
        let managed_outputs = config
            .directories
            .keys()
            .filter(|label| crate::paths::is_managed_output(label))
            .map(|label| config.get_path(project_root, label))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let mut staged_outputs = Vec::new();
        let mut moving = Vec::new();
        if !is_dev && run_analysis {
            for label in config
                .directories
                .keys()
                .filter(|label| crate::paths::is_generated_output(label))
            {
                let staged = version_stage.join(label);
                let identity = crate::path_safety::resolve_path(staged.as_std_path(), true)?;
                if staged.try_exists()? {
                    anyhow::ensure!(
                        staged.is_dir(),
                        "Staged output is not a directory: {staged}"
                    );
                    moving.push(identity);
                }
                staged_outputs.push((staged, config.get_path(project_root, label)?));
            }
        }
        if !moving.is_empty() {
            let check = |path: &Path| crate::path_safety::resolve_avoiding(path, false, &moving);
            check(&caller_directory)?;
            check(&std::env::temp_dir()).context(
                "System temporary directory overlaps a staged output or its path is inaccessible",
            )?;
            if let Some(path) = &rscript {
                check(path)?;
            }
            // Joining onto a verbatim Windows root would erase ".." before the prefix check.
            let mapping_root = crate::path_safety::tool_path_text(project_root)?;
            for directory in config.directories.values() {
                check(&Path::new(&mapping_root).join(&directory.path))?;
            }
        }
        let mut includes = crate::directory_include::Includes::capture(
            project_root,
            &config,
            include_order,
            &version_stage,
            output_build,
        )?;
        let publication_sources = cas_trees
            .iter()
            .flat_map(|target| &target.labels)
            .chain(github_cas.iter().flat_map(|target| &target.sources))
            .chain(xet.iter().flat_map(|target| &target.sources))
            .chain(github_xet.iter().flat_map(|target| &target.sources));
        crate::manifest::validate_temporary_directory(
            project_root,
            &config,
            &includes,
            is_dev,
            publication_sources.map(|(_, source)| source),
            staged_outputs
                .iter()
                .map(|(staged, _)| staged)
                // Even a no-op send can inventory the existing local destination.
                .chain(
                    ordinary
                        .iter()
                        .filter(|_| output_build)
                        .map(|target| &target.base),
                ),
        )?;
        // Plan raw-input fetches before any project or remote change, as projr does:
        // verified downloads go to private staging only, and local edits since the
        // last fetch stop the build here (SATVILab/projr@5f915ef `R/build.R:563-566`).
        let source_plan = crate::source::plan(
            project_root,
            &config,
            Some(&profile_text),
            &source_targets,
            managed_outputs.iter().chain([&version_stage]).cloned(),
            crate::get::ReadCredentials::Registered(&environment),
        )?;
        let run_context = crate::run_context::ContextFile::capture(
            project_root,
            &config,
            &profiles,
            quarto_profiles,
            staging_version,
            initial_version.clone(),
            is_dev,
        )?;
        environment.set(crate::RUN_CONTEXT_ENV, run_context.path().as_os_str());
        environment.build_context = Some(run_context.path().to_owned());
        environment.set("PROJR_BUILD_VERSION", initial_version.to_string(true));
        let citations = crate::citations::Citations::prepare(
            project_root,
            if publishing {
                build.cite.as_ref()
            } else {
                None
            },
            &initial_version.to_string(false),
            &environment,
        )?;
        // Recovery removes/replaces managed destinations too, so preview needs the
        // same root/overlap/link guards even though it never performs release cleanup.
        let mut selected_sources = validation_files.clone();
        if quarto_exclusions {
            for input in &chapters {
                validate_quarto_input(project_root, input)?;
            }
            selected_sources.extend(chapters.iter().cloned());
        }
        let mut protected_inputs = selected_sources.clone();
        if let Some(plan) = &restricted {
            protected_inputs.extend(plan.dependencies().cloned());
        }
        if publishing || renv_profile.is_some() {
            let changelog = project_root.join("CHANGELOG.md");
            for base in ordinary
                .iter()
                .map(|target| &target.base)
                .chain(cas_trees.iter().map(|target| &target.base))
                .chain(xet.iter().map(|target| &target.base))
                .chain(source_plan.destinations())
                .chain(config.directories.iter().filter_map(|(label, dir)| {
                    (crate::paths::is_managed_output(label)
                        || label.to_ascii_lowercase().starts_with("cache"))
                    .then_some(&dir.path)
                }))
                .chain(selected_stores.filter(|_| publishing))
            {
                let physical = managed_destination(base)?;
                let base = physical.as_path();
                anyhow::ensure!(
                    !publishing || !crate::path_safety::portable_paths_overlap(&changelog, base),
                    "Managed destination overlaps project CHANGELOG.md"
                );
                for path in citations.paths() {
                    anyhow::ensure!(
                        !crate::path_safety::portable_paths_overlap(path, base),
                        "Managed destination overlaps citation file {path}"
                    );
                }
            }
        }
        if r_actions.readme {
            protected_inputs.push(project_root.join("README.Rmd"));
        }
        if r_actions.document {
            protected_inputs.extend([project_root.join("R"), project_root.join("DESCRIPTION")]);
        }
        if r_actions.uses_renv() {
            protected_inputs.extend([
                project_root.join("renv.lock"),
                project_root.join("renv/activate.R"),
            ]);
        }
        crate::path_safety::validate_build_paths(project_root, &config, &protected_inputs)?;
        if !moving.is_empty() {
            for input in &protected_inputs {
                crate::path_safety::resolve_avoiding(input.as_std_path(), false, &moving)?;
            }
        }
        if run_analysis {
            {
                if quarto_exists || bookdown_exists {
                    crate::path_safety::validate_project_source_overlap(project_root, &config)?;
                }
                {
                    for file in &standalone_documents {
                        {
                            let outputs = document_output_paths(
                                file,
                                &crate::script_selection::document_directory(
                                    project_root,
                                    file,
                                    &config.get_path(project_root, "docs")?,
                                    &config,
                                )?,
                                project_root,
                            )?;
                            for input in &validation_files {
                                let identity =
                                    crate::path_safety::resolve_path(input.as_std_path(), false)?;
                                for target in [
                                    &outputs.target,
                                    &outputs.destination,
                                    &outputs.assets,
                                    &outputs.destination_assets,
                                ]
                                .into_iter()
                                .chain(outputs.intermediate.iter())
                                {
                                    if identity.starts_with(crate::path_safety::resolve_path(
                                        target.as_std_path(),
                                        true,
                                    )?) {
                                        anyhow::bail!(
                                            "Rendered output overwrites protected input script/hook: {input}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let (_resolved_token, resolved_python_cmd, runner_evidence) = run_pre_flight_checks_in(
            project_root,
            &config,
            is_prod_run,
            &validation_files,
            quarto_exists,
            bookdown_exists,
            &environment,
        )?;

        if !moving.is_empty()
            && let Some(python) = resolved_python_cmd.as_deref().map(Path::new)
            && python.components().count() > 1
        {
            crate::path_safety::resolve_avoiding(&execution_cwd.join(python), false, &moving)?;
        }

        let observed_head = if !is_dev
            && (config.git.commit
                || publishing && !ordinary.is_empty() && project_root.join(".git").try_exists()?)
        {
            crate::git::head_in(project_root, &environment)
        } else {
            None
        };
        let startup_provenance = if !is_dev {
            Some(crate::provenance::Snapshot::capture(
                project_root,
                &selected_sources,
                (quarto_exists || bookdown_exists) && build_scripts.is_none(),
                observed_head.clone().filter(|_| config.git.commit),
                config.git.commit,
                runner_evidence,
                crate::provenance::ConfigurationEvidence::capture(
                    &config,
                    execution,
                    clear_stage,
                    selected_cache.is_some(),
                    (
                        project_root,
                        pipeline_plan
                            .step_pipelines
                            .is_some()
                            .then_some(resolved_files.as_slice()),
                        &resolved_hooks,
                    ),
                    analysis_configuration,
                    renv_profile.as_deref(),
                ),
            ))
        } else {
            None
        };
        // Parse existing history before hooks or any managed mutation. Preview and
        // disabled output builds neither read nor write the production manifest store.
        let record_manifest = !is_dev && config.output_run.unwrap_or(true);
        let markdown = if record_manifest {
            crate::manifest_store::read_project(project_root)?;
            Some(crate::markdown_history::HistoryFiles::read(project_root)?)
        } else {
            None
        };
        let resolved_destinations = templates
            .uuid()
            .filter(|_| publishing)
            .map(|uuid| crate::attempt_log::Destinations::resolved(uuid, &ordinary, &github));
        // Capture exact local state before the first controlled project mutation.
        let mut managed = vec![];
        if includes.manages_final() {
            managed.push(project_root.join(".projr/includes").into_std_path_buf());
        }
        let mut native_artifacts = Vec::new();
        let mut native_layouts = Vec::new();
        let frozen_book_assets = if bookdown_exists {
            Some(bookdown_asset_paths(project_root, &config.get_path(project_root, "docs")?)?.0)
        } else {
            None
        };
        managed.push(crate::manifest_store::project_store(project_root).into_std_path_buf());
        for name in [
            "VERSION",
            "manifest.csv",
            ".gitignore",
            ".Rbuildignore",
            "_projr.yml",
            "_projr-local.yml",
            ".projr/config",
            "_projr/config",
            "DESCRIPTION",
            "_quarto.yml",
            "_bookdown.yml",
        ] {
            managed.push(project_root.join(name).into_std_path_buf());
        }
        managed.extend(citations.paths().map(|path| path.as_std_path().to_owned()));
        if markdown.is_some() {
            managed.push(project_root.join("CHANGELOG.md").into_std_path_buf());
            managed.push(project_root.join(".projr/BUILDLOG.md").into_std_path_buf());
        }
        managed.extend(crate::r_housekeeping::managed_paths(
            project_root,
            r_actions,
        ));
        for entry in fs::read_dir(project_root)
            .with_context(|| format!("Cannot enumerate managed project state at {project_root}"))?
        {
            let entry = entry.with_context(|| {
                format!("Cannot read managed project-state directory entry at {project_root}")
            })?;
            if entry
                .file_type()
                .with_context(|| {
                    format!(
                        "Cannot inspect managed project entry {}",
                        entry.path().display()
                    )
                })?
                .is_file()
            {
                managed.push(entry.path());
            }
        }
        managed.extend(
            managed_outputs
                .into_iter()
                .map(camino::Utf8PathBuf::into_std_path_buf),
        );
        let root_identity = crate::path_safety::resolve_path(project_root.as_std_path(), false)?;
        for input in &selected_sources {
            // Reject links along the original path before canonicalizing its namespace.
            let identity = crate::path_safety::resolve_path(input.as_std_path(), true)?;
            if is_dev || identity.starts_with(&root_identity) {
                managed.push(identity);
            }
        }
        if bookdown_exists {
            let (assets, destination) =
                bookdown_asset_paths(project_root, &config.get_path(project_root, "docs")?)?;
            let asset_identity = crate::path_safety::resolve_path(assets.as_std_path(), true)?;
            for input in &validation_files {
                if crate::path_safety::resolve_path(input.as_std_path(), true)?
                    .starts_with(&asset_identity)
                {
                    anyhow::bail!("Bookdown assets contain a selected input");
                }
            }
            native_artifacts.push(assets.clone().into_std_path_buf());
            managed.push(assets.into_std_path_buf());
            managed.push(destination.into_std_path_buf());
        }
        if !standalone_documents.is_empty() {
            let docs = config.get_path(project_root, "docs")?;
            for file in &standalone_documents {
                {
                    let paths = document_output_paths(
                        file,
                        &crate::script_selection::document_directory(
                            project_root,
                            file,
                            &docs,
                            &config,
                        )?,
                        project_root,
                    )?;
                    native_layouts.push((
                        file.clone(),
                        paths.target.clone(),
                        paths.assets.clone(),
                        paths.intermediate.clone(),
                    ));
                    if let Some(intermediate) = &paths.intermediate {
                        native_artifacts.push(intermediate.clone().into_std_path_buf());
                        managed.push(intermediate.clone().into_std_path_buf());
                    }
                    let artifacts = [
                        paths.target.into_std_path_buf(),
                        paths.assets.into_std_path_buf(),
                    ];
                    native_artifacts.extend(artifacts.iter().cloned());
                    managed.extend(artifacts);
                }
            }
        }
        let mut preview_stores = Vec::new();
        if is_dev {
            for target in &ordinary {
                managed.push(target.base.clone().into_std_path_buf());
            }
            for target in &cas_trees {
                managed.push(target.base.clone().into_std_path_buf());
                preview_stores.push(target.base.clone());
            }
            if !cas_trees.is_empty()
                || !xet.is_empty()
                || !destinations.github_xet.is_empty()
                || !destinations.github_cas.is_empty()
            {
                managed.push(project_root.join(".projr/remotes").into_std_path_buf());
            }
            // Capture configured local publication stores without invoking publication.
            if let Some(remotes) = &config.remotes.local {
                for remote in remotes.values() {
                    let destination = camino::Utf8PathBuf::try_from(
                        crate::path_safety::resolve_path(remote.path.as_std_path(), true)?,
                    )?;
                    crate::cas_tree::project_target(project_root, &destination, false)?;
                    managed.push(destination.clone().into_std_path_buf());
                    preview_stores.push(destination);
                }
            }
            for name in [".git", ".hg", ".svn"] {
                let path = project_root.join(name);
                match fs::symlink_metadata(&path) {
                    Ok(metadata) if metadata.is_file() => anyhow::bail!(
                        "Preview recovery does not support linked/worktree version-control metadata"
                    ),
                    Ok(_) => managed.push(path.into_std_path_buf()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        managed.push(path.into_std_path_buf())
                    }
                    Err(error) => {
                        return Err(error).context("Cannot inspect preview version-control state");
                    }
                }
            }
        }
        let recovery_caches = config
            .directories
            .keys()
            .filter(|label| label.to_ascii_lowercase().starts_with("cache"))
            .map(|label| {
                config
                    .get_path(project_root, label)
                    .map(|path| path.into_std_path_buf())
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        // A clone of a recorded release may lack its post-build development bump.
        // Its repaired version is the baseline restored by a subsequent preview failure.
        if seed_preview_version {
            crate::git::repair_preview_version(
                project_root,
                &environment,
                &original_version,
                &initial_version,
                sync_description,
            )?;
        }
        if let Some(plan) = &restricted {
            managed.extend(
                plan.dependencies()
                    .filter(|path| path.starts_with(project_root))
                    .map(|path| path.as_std_path().to_owned()),
            );
        }
        let source_paths = source_plan.recovery_inputs()?;
        let backup = crate::build_state::BuildState::capture_with_claims(
            &recovery_caches,
            &managed,
            &source_paths,
            || crate::cas_remote::preview_claims(preview_stores),
        )?;
        // Native tools may emit beside their input. Restore those original compiled
        // artifacts after staging on success too, so Git never sweeps up scratch output.
        let mut native_backup = if native_artifacts.is_empty() {
            None
        } else {
            Some(crate::build_state::BuildState::capture_with_claims(
                &recovery_caches,
                &native_artifacts,
                &source_paths,
                || Ok(Vec::new()),
            )?)
        };
        let mut engine_originals = Vec::new();
        for (active, name) in [
            (quarto_exists, "_quarto.yml"),
            (bookdown_exists, "_bookdown.yml"),
        ] {
            if active {
                let path = project_root.join(name);
                crate::path_safety::resolve_path(path.as_std_path(), true)?;
                let bytes = fs::read(&path)?;
                let parsed: serde_yaml::Value = serde_yaml::from_slice(&bytes)
                    .with_context(|| format!("Invalid renderer configuration {name}"))?;
                if !parsed.is_mapping() {
                    anyhow::bail!("Renderer configuration {name} must be a mapping");
                }
                engine_originals.push((path, bytes));
            }
        }
        if let Some(plan) = &restricted {
            engine_originals.extend(
                plan.originals(project_root)
                    .filter(|(path, _)| *path != project_root.join("_quarto.yml"))
                    .map(|(path, original)| (path.to_owned(), original.as_bytes().to_vec())),
            );
        }
        let restore_engines = || -> anyhow::Result<()> {
            for (path, bytes) in &engine_originals {
                crate::path_safety::resolve_path(path.as_std_path(), true)?;
                match fs::symlink_metadata(path) {
                    Ok(meta) => {
                        anyhow::ensure!(
                            meta.is_file(),
                            "Cannot restore non-file renderer configuration {path}"
                        );
                        if fs::read(path)? != *bytes {
                            crate::fs_utils::replace_managed_file(path, bytes)?;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        std::io::Write::write_all(&mut fs::File::create_new(path)?, bytes)?
                    }
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("Cannot restore exact renderer configuration {path}")
                        });
                    }
                }
            }
            Ok(())
        };
        // build.git.tag: the atomic push needs `v<version>` free upstream, so a
        // predictable rejection fails here, before hooks and before any send.
        // projr creates a Release whose tag is `@version` only after the push;
        // projcli creates missing Releases before hooks, which would create
        // that tag first, so the combination is refused for now.
        if let (true, Some(target)) = (config.git.tag, &push_target) {
            let tag = initial_version.to_string(true);
            anyhow::ensure!(
                !github.iter().any(|release| release.tag == tag),
                "build.git.tag cannot be combined with a GitHub Release tagged {tag} yet: \
                 the Release would create the tag before the build commit exists"
            );
            crate::git::require_new_tag_in(project_root, &environment, &target.remote, &tag)?;
        }
        // Prepare the one-off archive registration before any remote effect.
        let registration = crate::one_off_archive::prepare(
            project_root,
            &one_off
                .iter()
                .map(|(provider, _)| *provider)
                .collect::<Vec<_>>(),
        )?;
        // Missing Releases are created before hooks and may remain after a failed
        // build. Check post-only dependencies with the captured run context and
        // managed recovery. Native renv settings and filters may call project code.
        let mut prepare_releases = || {
            crate::github_publication::prepare_releases(
                &mut github,
                &initial_version.to_string(true),
                &mut created_releases,
            )
        };
        if r_actions.post_only() {
            let result = crate::r_housekeeping::run(project_root, r_actions, &environment, true)
                .and_then(|()| prepare_releases());
            if let Err(error) = result {
                let unlinked_paths = crate::r_housekeeping::checked_paths(project_root, r_actions);
                return Err(backup.restore_changed(error, &unlinked_paths));
            }
        } else {
            prepare_releases()?;
        }
        diagnostic_stage = "local_build";
        let mut attempt_inventory = None;
        let mut document_stage = None;
        let mut project_embedding = None;
        let run_hooks = |selected: &[camino::Utf8PathBuf]| -> anyhow::Result<()> {
            for hook in selected {
                check_captured_hook(project_root, hook)?;
                execute_script(
                    project_root,
                    hook,
                    profile.as_deref(),
                    resolved_python_cmd.as_deref(),
                    &environment,
                    execution,
                    None,
                )?;
            }
            Ok(())
        };
        let local_result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> anyhow::Result<()> {
                if !staged_outputs.is_empty() {
                    let previous = version_stage.join(format!(".previous-{}", attempt.id()));
                    set_aside_outputs(&staged_outputs, &previous)?;
                    includes.reset_staged_outputs();
                }
                // After every read-only check, Release preparation and the recovery
                // capture, register one-off archives in the base configuration
                // (projr `.build_pre_register_archives`); the frozen plan is not reread.
                crate::one_off_archive::register(registration.as_ref())?;
                // Original projr snapshots before start hooks; capture recovery first.
                if !r_actions.post_only() {
                    crate::r_housekeeping::run(project_root, r_actions, &environment, true)?;
                }
                // Fetched raw inputs stay installed if the build later fails (projr
                // `R/build.R:597`); raw directories are not managed build state.
                let sources = crate::source::install(project_root, source_plan)?;
                // Basic validation/recovery and any requested R snapshot are complete.
                run_hooks(&resolved_hooks.pre)?;
                for (file, expected_target, expected_assets, expected_intermediate) in
                    &native_layouts
                {
                    let current = document_output_paths(
                        file,
                        &crate::script_selection::document_directory(
                            project_root,
                            file,
                            &config.get_path(project_root, "docs")?,
                            &config,
                        )?,
                        project_root,
                    )?;
                    anyhow::ensure!(
                        &current.target == expected_target
                            && &current.assets == expected_assets
                            && &current.intermediate == expected_intermediate,
                        "Renderer output layout changed after preflight: {file}"
                    );
                }
                if let Some(expected) = &frozen_book_assets {
                    anyhow::ensure!(
                        &bookdown_asset_paths(
                            project_root,
                            &config.get_path(project_root, "docs")?
                        )?
                        .0 == expected,
                        "Bookdown output layout changed after preflight"
                    );
                }
                if !is_dev {
                    crate::ignore::update_ignores_for_generated(
                        project_root,
                        &config,
                        &native_artifacts,
                        &archive_ignores,
                    )?;
                }
                if has_document_analysis {
                    crate::path_safety::resolve_path(version_stage.as_std_path(), true)?;
                    fs::create_dir_all(&version_stage)?;
                    document_stage = Some(
                        tempfile::Builder::new()
                            .prefix(".proj-render-")
                            .tempdir_in(&version_stage)?,
                    );
                    let staging =
                        camino::Utf8Path::from_path(document_stage.as_ref().unwrap().path())
                            .context("Render staging path must be UTF-8")?;
                    if quarto_exists {
                        if let Some(plan) = &restricted {
                            plan.apply()?;
                        }
                        let excluded = config
                            .directories
                            .keys()
                            .filter(|label| {
                                label.to_ascii_lowercase().starts_with("cache")
                                    || crate::paths::is_managed_output(label)
                            })
                            .map(|label| config.get_path(project_root, label))
                            .collect::<anyhow::Result<Vec<_>>>()?;
                        rewrite_engine_output_dir(
                            project_root.as_std_path(),
                            "quarto",
                            staging.as_str(),
                            &excluded,
                        )?;
                    }
                    if bookdown_exists {
                        rewrite_engine_output_dir(
                            project_root.as_std_path(),
                            "bookdown",
                            staging.as_str(),
                            &[],
                        )?;
                    }
                }
                if bookdown_exists && build_scripts.is_some() && !chapters.is_empty() {
                    rewrite_bookdown_yml(project_root.as_std_path(), &chapters)?;
                }
                if quarto_exists && has_document_analysis {
                    let inspection =
                        crate::embedding::inspect(project_root, project_root, &environment)?;
                    if let Some(plan) = &restricted {
                        plan.verify(project_root, &inspection)?;
                    }
                    project_embedding = Some(crate::embedding::ProjectEmbedding::capture(
                        project_root,
                        &inspection,
                        &environment,
                        &recovery_caches,
                    )?);
                    project_embedding.as_ref().unwrap().apply()?;
                }
                // Freeze the prepared project metadata. A prior analysis script may not
                // silently redirect a later renderer or change its native asset layout.
                let prepared_engines = engine_originals
                    .iter()
                    .map(|(path, _)| Ok((path.clone(), crate::fs_utils::read_managed_text(path)?)))
                    .collect::<anyhow::Result<Vec<_>>>()?;
                let before_render = |document: Option<&camino::Utf8Path>| -> anyhow::Result<()> {
                    if let Some(file) = document {
                        if file.extension() == Some("qmd") {
                            validate_quarto_input(project_root, file)?;
                            anyhow::ensure!(
                                !crate::yml::configuration_entry_exists(
                                    &project_root.join("_quarto.yml")
                                )? && !crate::yml::configuration_entry_exists(
                                    &project_root.join("_quarto.yaml")
                                )?,
                                "Quarto project identity changed after individual-render preflight"
                            );
                        }
                        let (_, target, assets, intermediate) = native_layouts
                            .iter()
                            .find(|(input, _, _, _)| input == file)
                            .context("Missing frozen document layout")?;
                        let current = document_output_paths(
                            file,
                            &crate::script_selection::document_directory(
                                project_root,
                                file,
                                &config.get_path(project_root, "docs")?,
                                &config,
                            )?,
                            project_root,
                        )?;
                        anyhow::ensure!(
                            &current.target == target
                                && &current.assets == assets
                                && &current.intermediate == intermediate,
                            "Renderer output layout changed after preflight: {file}"
                        );
                        remove_native_artifact(target)?;
                        remove_native_artifact(assets)?;
                        if let Some(intermediate) = intermediate {
                            remove_native_artifact(intermediate)?;
                        }
                    } else {
                        if quarto_exists {
                            if build_scripts.is_none() {
                                validate_implicit_quarto_roots(project_root, &config)?;
                            }
                            for file in &chapters {
                                validate_quarto_input(project_root, file)?;
                            }
                        }
                        if let Some(embedding) = &project_embedding {
                            embedding.verify_sources(project_root)?;
                        }
                        for (path, expected) in &prepared_engines {
                            anyhow::ensure!(
                                crate::fs_utils::read_managed_text(path)? == *expected,
                                "Renderer project configuration changed after preparation: {path}"
                            );
                        }
                        if let Some(embedding) = &project_embedding {
                            let inspection = crate::embedding::inspect(
                                project_root,
                                project_root,
                                &environment,
                            )?;
                            embedding.verify_inputs(project_root, &inspection)?;
                            if let Some(plan) = &restricted {
                                plan.verify(project_root, &inspection)?;
                            }
                        }
                        if let Some(assets) = &frozen_book_assets {
                            remove_native_artifact(assets)?;
                        }
                        let stage = document_stage
                            .as_ref()
                            .context("Missing project render staging")?
                            .path();
                        crate::path_safety::resolve_path(stage, true)?;
                        for entry in fs::read_dir(stage)? {
                            let path = camino::Utf8PathBuf::try_from(entry?.path())?;
                            remove_native_artifact(&path)?;
                        }
                    }
                    Ok(())
                };
                let pre_manifest = if record_manifest {
                    let rows = crate::manifest::capture_build(
                        project_root,
                        &config,
                        &initial_version.to_string(true),
                        true,
                    )?;
                    crate::path_safety::resolve_path(version_stage.as_std_path(), true)?;
                    fs::create_dir_all(&version_stage)?;
                    crate::manifest::write(&version_stage.join("manifest.csv"), &rows)?;
                    rows
                } else {
                    Vec::new()
                };
                // No preparation, hooks or metadata work may intervene at these boundaries.
                if !is_dev
                    && run_analysis
                    && config.output_run.unwrap_or(true)
                    && clear_stage == crate::yml::OutputClearStage::Pre
                {
                    crate::clear::clear_post(project_root, false, &config, Some("post"), false)?;
                }
                execute_build_pipeline(
                    project_root,
                    &steps,
                    &engine_args,
                    project_engine,
                    document_stage.as_ref().map(|stage| stage.path()),
                    profile.clone(),
                    resolved_python_cmd.as_deref(),
                    &environment,
                    execution,
                    config.config.r.session,
                    &before_render,
                )?;
                if output_build && run_analysis && clear_stage == crate::yml::OutputClearStage::Post
                {
                    crate::clear::clear_post_checked(
                        project_root,
                        false,
                        &config,
                        Some("post"),
                        false,
                        || includes.check_script_outputs(false),
                    )?;
                } else {
                    includes.check_script_outputs(
                        output_build
                            && run_analysis
                            && clear_stage == crate::yml::OutputClearStage::Pre,
                    )?;
                }
                if let Some(embedding) = project_embedding.take() {
                    embedding.restore_result(Ok(()))?;
                }
                restore_engines()?;
                if has_document_analysis {
                    let staging =
                        camino::Utf8Path::from_path(document_stage.as_ref().unwrap().path())
                            .context("Render staging path must be UTF-8")?;
                    // Project output first, then standalone documents beside it
                    // (projr `R/build-post-copy-docs.R:1-19`).
                    if bookdown_exists {
                        let assets = frozen_book_assets
                            .as_ref()
                            .context("Missing frozen Bookdown assets")?;
                        let destination = staging
                            .join(assets.file_name().context("Missing Bookdown asset leaf")?);
                        if assets.exists() {
                            crate::fs_utils::copy_dir_recursive(assets, &destination)?;
                        }
                    }
                    for file in &standalone_documents {
                        let (_, target, assets, _) = native_layouts
                            .iter()
                            .find(|(input, _, _, _)| input == file)
                            .context("Missing frozen document collection layout")?;
                        let destination = crate::script_selection::document_directory(
                            project_root,
                            file,
                            staging,
                            &config,
                        )?;
                        fs::create_dir_all(&destination)?;
                        stage_frozen_document(target, assets, &destination)?;
                    }
                    validate_project_artifacts(staging)?;
                    let docs_label = config
                        .directories
                        .keys()
                        .find(|label| label.eq_ignore_ascii_case("docs"))
                        .context("Document rendering requires the exact docs role")?;
                    let cached_docs = version_stage.join(docs_label);
                    crate::fs_utils::copy_dir_recursive(staging, &cached_docs)?;
                }
                if let Some(native) = native_backup.take() {
                    native.restore_result(Ok(()))?;
                }
                if !is_dev && config.output_run.unwrap_or(true) {
                    for (staged, final_path) in &staged_outputs {
                        if staged.exists() {
                            crate::fs_utils::copy_dir_recursive(staged, final_path)?;
                        }
                    }
                    if has_document_analysis {
                        let staging =
                            camino::Utf8Path::from_path(document_stage.as_ref().unwrap().path())
                                .context("Render staging path must be UTF-8")?;
                        let docs = config.get_path(project_root, "docs")?;
                        crate::clear::clear_post(
                            project_root,
                            false,
                            &config,
                            Some("never"),
                            true,
                        )?;
                        crate::fs_utils::copy_dir_recursive(staging, &docs)?;
                    }
                }
                includes.install(project_root)?;
                // README may consume citation metadata. Keep the existing post batch
                // when no citation file is selected.
                let separate_readme = r_actions.readme && citations.paths().next().is_some();
                let mut housekeeping = r_actions;
                if separate_readme {
                    housekeeping.readme = false;
                }
                crate::r_housekeeping::run(project_root, housekeeping, &environment, false)?;
                citations.apply()?;
                if separate_readme {
                    crate::r_housekeeping::render_readme(project_root, r_actions, &environment)?;
                }
                if let Some(markdown) = &markdown {
                    let outputs = crate::manifest::capture_build(
                        project_root,
                        &config,
                        &initial_version.to_string(true),
                        false,
                    )?;
                    let inventory = crate::attempt_log::InventoryEvidence {
                        inputs: crate::attempt_log::InventoryFingerprint::capture(
                            &pre_manifest,
                            &initial_version.to_string(true),
                        )?,
                        release_outputs: crate::attempt_log::InventoryFingerprint::capture(
                            &outputs,
                            &initial_version.to_string(true),
                        )?,
                    };
                    let rows =
                        crate::manifest::deduplicate(pre_manifest.into_iter().chain(outputs));
                    crate::manifest_store::write_project(project_root, &rows)?;
                    markdown.write(
                        project_root,
                        mode,
                        &attempt,
                        &inventory,
                        resolved_destinations.as_ref(),
                        &pipeline_plan,
                        &sources,
                        &profile_text,
                    )?;
                    attempt_inventory = Some(inventory);
                }
                Ok(())
            }));
        let mut local_result = match local_result {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!("Build pipeline panicked unexpectedly")),
        };
        if let Some(embedding) = project_embedding.take() {
            local_result = embedding.restore_result(local_result);
        }
        if let Err(error) = restore_engines() {
            local_result = Err(match local_result {
                Err(primary) => primary.context(format!(
                    "Renderer configuration restoration also failed: {error:#}"
                )),
                Ok(()) => error,
            });
        }
        let mark_stage = |result: anyhow::Result<()>| match crate::ignore::mark_internal_stage(
            project_root,
            &version_stage,
        ) {
            Ok(()) => result,
            Err(error) => Err(match result {
                Err(primary) => {
                    primary.context(format!("Build staging ignore setup also failed: {error:#}"))
                }
                Ok(()) => error,
            }),
        };
        let local_result = mark_stage(local_result);
        if let Err(mut error) = local_result {
            if let Some(stage) = document_stage.take() {
                let retained = stage.keep();
                error = error.context(format!(
                    "Renderer scratch retained for inspection: {}",
                    retained.display()
                ));
            }
            return Err(backup.restore(error));
        }
        diagnostic_stage = "finalization";
        let run_end_hooks = || run_hooks(&resolved_hooks.post);
        let end_hooks = |transition: Option<&crate::git::DevTransition>| {
            let finish = || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_end_hooks))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("End hook panicked unexpectedly")));
                mark_stage(result)?;
                // End hooks are immediately before the next development-version bump.
                if !is_dev {
                    crate::path_safety::resolve_path(
                        project_root.join("VERSION").as_std_path(),
                        true,
                    )?;
                    if let Some(transition) = transition {
                        crate::git::record_dev_transition(project_root, &environment, transition)?;
                    }
                    version_set_at_with_sync(project_root, &next_version, sync_description)?;
                }
                Ok(())
            };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(finish)).unwrap_or_else(|_| {
                Err(anyhow::anyhow!("Build finalization panicked unexpectedly"))
            })
        };
        let prepare_log = || {
            crate::attempt_log::AttemptLog::prepare(
                project_root,
                &attempt,
                profiles.active,
                version_before.clone(),
                initial_version.to_string(true),
                match mode {
                    BuildMode::ProdMajor => "production_major",
                    BuildMode::ProdMinor => "production_minor",
                    _ => "production_patch",
                },
                config.git.commit,
                push_target.is_some(),
                if config.git.commit {
                    crate::git::head_in(project_root, &environment)
                } else {
                    None
                },
                attempt_inventory.clone(),
                startup_provenance.clone(),
            )
            .map(|log| {
                log.with_always_profiles(profiles.always)
                    .with_destinations(resolved_destinations.clone())
                    .with_pipelines(&pipeline_plan)
            })
        };
        let observe_outputs = || -> anyhow::Result<crate::attempt_log::FinalOutputs> {
            if record_manifest {
                let rows = crate::manifest::capture_build(
                    project_root,
                    &config,
                    &initial_version.to_string(true),
                    false,
                )?;
                crate::attempt_log::FinalOutputs::observed(rows, &initial_version.to_string(true))
            } else {
                Ok(crate::attempt_log::FinalOutputs::not_requested())
            }
        };
        let publish = !is_dev
            && (config.git.commit
                || !config.dest.is_empty()
                || !cas_trees.is_empty()
                || !xet.is_empty()
                || !github_xet.is_empty()
                || !github_cas.is_empty()
                || (config.output_run.unwrap_or(true)
                    && (!ordinary.is_empty() || !github.is_empty())));
        if !publish {
            let finish = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                end_hooks(None)?;
                if !is_dev {
                    let outputs = observe_outputs()?;
                    prepare_log()?.completed_local(
                        version_get_from(project_root).map(|version| version.to_string(true)),
                        outputs,
                    )?;
                    // Cleanup can still fail, but this attempt already has a history entry.
                    diagnostic_allowed = false;
                }
                Ok(())
            })) {
                Ok(result) => result,
                Err(_) => Err(anyhow::anyhow!("End hook panicked unexpectedly")),
            };
            return if is_dev {
                backup.restore_result(finish)
            } else {
                match finish {
                    Ok(()) => backup.discard(),
                    Err(error) => Err(backup.restore(error)),
                }
            };
        }
        // Keep recovery until provider/Git entry. Later errors preserve the local release;
        // a configured target or saved intent alone does not mean distribution began.
        if let Err(error) =
            version_set_at_with_sync(project_root, &initial_version, sync_description)
        {
            return Err(backup.restore(error));
        }
        let mut publication_backup = Some(backup);
        diagnostic_stage = "publication_preparation";
        let publication_result = (|| -> anyhow::Result<()> {
            let mut log = prepare_log()
                .and_then(|log| log.start())
                .context("Cannot retain attempt evidence before distribution")?;
            diagnostic_allowed = false;
            let mut git_outcome =
                crate::attempt_log::GitOutcome::requested(config.git.commit, push_target.is_some());
            let message = {
                let version = initial_version.to_string(false);
                match description {
                    Some(description) if !description.trim().is_empty() => {
                        format!("Build v{version}: {}", description.trim())
                    }
                    _ => format!("Build v{version}"),
                }
            };
            // projr 0.16.0 commits (and pushes) the build before sending archives
            // (`.build_post`). projcli does so for ordinary local and GitHub
            // destinations. CAS/Xet writers, and ordinary remotes that opt into
            // projcli manifests, write project references during their send, so
            // builds with them keep sending before the commit.
            let output_run = config.output_run.unwrap_or(true);
            let plan: Vec<(&str, usize)> = [
                (
                    "ordinary_local",
                    if output_run { ordinary.len() } else { 0 },
                ),
                ("github_release", if output_run { github.len() } else { 0 }),
            ]
            .into_iter()
            .filter(|(_, targets)| *targets > 0)
            .collect();
            let commit_first = config.git.commit && !plan.is_empty() && commit_before_send;
            // Shared by the publication history and a pending receipt.
            let finished_at = chrono::Utc::now().to_rfc3339();
            let source_branch = templates
                .raw_branch()
                .ok()
                .filter(|name| {
                    name.len() <= 128
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
                })
                .unwrap_or_default();
            // A pushed build sends from the frozen payload of its receipt.
            let mut frozen: Option<camino::Utf8PathBuf> = None;
            // Otherwise local sends of generated artifacts read this workspace.
            let mut frozen_local: Option<camino::Utf8PathBuf> = None;
            // projr 0.16.1: `build.git.tag` pushes `v<version>` with the commit.
            let version_tag =
                (config.git.tag && push_target.is_some()).then(|| initial_version.to_string(true));
            let publication = (|| -> anyhow::Result<()> {
                // Once disposal starts, the backup may be incomplete. Keep the local
                // release on failure and never proceed to staging or sending.
                let mut begin_distribution = || -> anyhow::Result<()> {
                    if let Some(backup) = publication_backup.take() {
                        distribution_started = true;
                        backup.discard()?;
                    }
                    Ok(())
                };
                let mut committed_transition = None;
                if commit_first {
                    if let Some(target) = &push_target {
                        crate::git::validate_push_target_in(project_root, &environment, target)?;
                    }
                    log.seal_git_with_plan(&plan)?;
                    begin_distribution()?;
                    publish_git_recorded_in(
                        project_root,
                        &environment,
                        config.config.git.engine,
                        &message,
                        None,
                        None,
                        Some(&mut git_outcome),
                    )?;
                }
                if let (true, Some(target)) = (commit_first, &push_target) {
                    // The receipt exists before the push, so neither a failed
                    // push nor a failed send leaves the publication invisible.
                    let version = initial_version.to_string(true);
                    let mut targets = crate::publish_retry::Targets {
                        ordinary: std::mem::take(&mut ordinary),
                        github: std::mem::take(&mut github),
                    };
                    let latest = targets
                        .ordinary
                        .iter()
                        .filter_map(|target| target.latest_history())
                        .collect::<anyhow::Result<Vec<_>>>();
                    let created = latest.and_then(|latest| {
                        let plan_digest = targets.plan(&version, &latest)?;
                        crate::pending_publication::Pending::create(
                            project_root,
                            crate::pending_publication::Receipt {
                                format: 1,
                                id: templates
                                    .uuid()
                                    .context("Missing publication UUID")?
                                    .to_owned(),
                                attempt_id: attempt.id().to_owned(),
                                version: initial_version.to_string(true),
                                git: crate::pending_publication::GitTarget {
                                    branch: target.branch().to_owned(),
                                    remote: target.remote.clone(),
                                    reference: target.reference.clone(),
                                    remote_id: target.remote_id(),
                                    commit: git_outcome
                                        .head
                                        .clone()
                                        .context("The build commit has no recorded head")?,
                                    version_tag: version_tag.clone(),
                                },
                                destinations: plan
                                    .iter()
                                    .map(|(provider, targets)| {
                                        crate::pending_publication::Destination {
                                            provider: (*provider).to_owned(),
                                            targets: *targets,
                                            state: crate::pending_publication::State::Pending,
                                        }
                                    })
                                    .collect(),
                                retry: Some(crate::pending_publication::Retry {
                                    profile: Some(profile_text.clone()),
                                    head: templates.head().map(str::to_owned),
                                    started_at: attempt.started_at().into(),
                                    finished_at: finished_at.clone(),
                                    source_branch: source_branch.clone(),
                                    archive: selection.archive.clone(),
                                    plan: plan_digest,
                                    latest,
                                    expected_latest: Default::default(),
                                    files: String::new(),
                                }),
                            },
                            |payload| {
                                targets.freeze(
                                    project_root,
                                    payload,
                                    &version,
                                    &environment,
                                    git_outcome.head.as_deref(),
                                )
                            },
                        )
                    });
                    let pending = created.and_then(|pending| {
                        targets.read_from(&pending.payload())?;
                        Ok(pending)
                    });
                    ordinary = targets.ordinary;
                    github = targets.github;
                    let pending = pending?;
                    frozen = Some(pending.payload());
                    log.attach_pending(pending);
                    let provider = create_git_provider_in(
                        config.config.git.engine,
                        project_root.to_owned(),
                        &environment,
                    )?;
                    push_recorded_in(
                        project_root,
                        &environment,
                        provider.as_ref(),
                        target,
                        version_tag.as_deref(),
                        Some(&mut git_outcome),
                    )?;
                }
                if commit_first {
                    committed_transition = crate::git::capture_dev_transition(
                        project_root,
                        &environment,
                        &initial_version,
                        &next_version,
                        sync_description,
                        false,
                    )?;
                }
                // Without a receipt, generated artifacts go to a private
                // workspace so the project's manifests never record them.
                let _workspace = if output_run && frozen.is_none() && !generated.is_empty() {
                    let workspace = tempfile::Builder::new()
                        .prefix("proj-artifacts-")
                        .tempdir_in(crate::release_artifacts::temporary_root()?)?;
                    let path = camino::Utf8Path::from_path(workspace.path())
                        .context("Artifact workspace path must be UTF-8")?
                        .to_owned();
                    crate::publish_retry::stage_artifacts(
                        project_root,
                        &path,
                        &environment,
                        if commit_first {
                            git_outcome.head.as_deref()
                        } else {
                            None
                        },
                        &initial_version.to_string(true),
                        &generated,
                    )?;
                    crate::publish_retry::read_generated_from(&mut ordinary, &path);
                    frozen_local = Some(path);
                    Some(workspace)
                } else {
                    None
                };
                if config.output_run.unwrap_or(true) {
                    let local_publication = crate::publication_history::Build {
                        build_version: initial_version.to_string(false),
                        run_id: templates
                            .uuid()
                            .context("Missing publication UUID")?
                            .to_owned(),
                        started_at: attempt.started_at().into(),
                        finished_at: finished_at.clone(),
                        published_at: String::new(),
                        // A committed build is the source of what it sends.
                        source_commit: if commit_first {
                            git_outcome.head.clone()
                        } else {
                            observed_head.clone()
                        }
                        .unwrap_or_default(),
                        source_branch: source_branch.clone(),
                        source_upstream: String::new(),
                        source_git_remotes: "{}".into(),
                    };
                    let eligible: Vec<_> = config.directories.keys().cloned().collect();
                    log.operation(
                        "ordinary_local",
                        ordinary.len(),
                        |pending| {
                            if !ordinary.is_empty() {
                                begin_distribution()?;
                            }
                            crate::publication::publish_local(
                                project_root,
                                &ordinary,
                                &initial_version.to_string(true),
                                Some((&local_publication, &eligible)),
                                frozen_local.as_deref().or(frozen.as_deref()),
                                pending,
                            )
                        },
                        |effects| Some(effects.len()),
                    )?;
                    log.operation(
                        "github_release",
                        github.len(),
                        |_| {
                            if !github.is_empty() {
                                begin_distribution()?;
                            }
                            crate::github_publication::publish(
                                project_root,
                                &github,
                                &initial_version.to_string(true),
                                frozen.as_deref(),
                            )
                        },
                        |_| None,
                    )?;
                }
                if let Some(remotes) = &config.remotes.local {
                    for target in &config.dest {
                        let remote = remotes
                            .get(target)
                            .context("Validated publication target disappeared")?;
                        for label in &remote.content {
                            let source = config.get_path(project_root, label)?;
                            if !source.is_dir() {
                                anyhow::bail!("Publication source is not a directory: {source}");
                            }
                            log.operation(
                                "cas",
                                1,
                                |_| {
                                    begin_distribution()?;
                                    crate::cas::ingest_scoped(
                                        crate::path_safety::SnapshotScope::Build,
                                        project_root,
                                        &remote.path,
                                        label,
                                        &source,
                                        &initial_version.to_string(false),
                                    )
                                },
                                |_| None,
                            )?;
                        }
                    }
                }
                for target in &cas_trees {
                    let preparation = crate::cas_remote::prepare(
                        project_root,
                        target,
                        &initial_version.to_string(true),
                    )?;
                    log.operation(
                        crate::cas_remote::provider(target),
                        1,
                        |_| {
                            begin_distribution()?;
                            crate::cas_remote::publish(
                                project_root,
                                target,
                                &initial_version.to_string(true),
                                preparation,
                            )
                        },
                        |_| None,
                    )?;
                }
                for target in &xet {
                    crate::xet_remote::prepare(project_root, target)?;
                    log.operation(
                        "xet_local",
                        1,
                        |_| {
                            begin_distribution()?;
                            crate::xet_remote::publish(
                                project_root,
                                target,
                                &initial_version.to_string(true),
                            )
                        },
                        |_| None,
                    )?;
                }
                for target in &github_xet {
                    crate::configured_xet_github::prepare(project_root, target)?;
                    log.operation(
                        "xet_github",
                        1,
                        |_| {
                            begin_distribution()?;
                            crate::configured_xet_github::publish(
                                project_root,
                                target,
                                &initial_version.to_string(true),
                            )
                        },
                        |_| None,
                    )?;
                }
                for target in &github_cas {
                    crate::configured_cas_github::prepare(project_root, target)?;
                    log.operation(
                        "cas_github",
                        1,
                        |_| {
                            begin_distribution()?;
                            crate::configured_cas_github::publish(
                                project_root,
                                target,
                                &initial_version.to_string(true),
                            )
                        },
                        |_| None,
                    )?;
                }
                let transition = if commit_first {
                    log.finish_pending()?;
                    committed_transition
                } else if config.git.commit {
                    log.seal_git()?;
                    begin_distribution()?;
                    publish_git_recorded_in(
                        project_root,
                        &environment,
                        config.config.git.engine,
                        &message,
                        push_target.as_ref(),
                        version_tag.as_deref(),
                        Some(&mut git_outcome),
                    )?;
                    crate::git::capture_dev_transition(
                        project_root,
                        &environment,
                        &initial_version,
                        &next_version,
                        sync_description,
                        false,
                    )?
                } else {
                    None
                };
                log.finalization()?;
                end_hooks(transition.as_ref())
            })();
            // After the commit, a failed push or send leaves the receipt.
            let publication = match (publication, log.pending_path()) {
                (Err(error), Some(path)) => Err(error.context(format!(
                    "Build {} is committed; publication is pending (receipt {path})",
                    initial_version.to_string(true)
                ))),
                (result, _) => result,
            };
            let (outputs, observation) = match observe_outputs() {
                Ok(outputs) => (outputs, Ok(())),
                Err(error) => (
                    crate::attempt_log::FinalOutputs::failed(),
                    Err(error).context(
                        "Cannot observe final outputs; earlier inventory evidence remains",
                    ),
                ),
            };
            let publication = crate::attempt_log::retain_result(publication, observation);
            if publication.is_err() && !distribution_started {
                let cleanup = log.discard_before_distribution();
                diagnostic_allowed = cleanup.is_ok();
                return crate::attempt_log::retain_result(publication, cleanup);
            }
            let evidence = log
                .finish(
                    publication.is_ok(),
                    git_outcome,
                    version_get_from(project_root).map(|version| version.to_string(true)),
                    outputs,
                    |id, snapshot, receipt| {
                        crate::git::record_pending_receipt_in(
                            project_root,
                            &environment,
                            id,
                            snapshot,
                            receipt,
                        )
                    },
                )
                .context("Final attempt evidence could not be written; earlier evidence remains");
            let result = crate::attempt_log::retain_result(publication, evidence);
            if result.is_err() && !distribution_started {
                let cleanup = log.discard_before_distribution();
                diagnostic_allowed = cleanup.is_ok();
                return crate::attempt_log::retain_result(result, cleanup);
            }
            result
        })();
        if let Some(backup) = publication_backup {
            return match publication_result {
                Ok(()) => backup.discard(),
                Err(error) => Err(backup.restore(error)),
            };
        }
        publication_result.context("Local build succeeded; publication or end-hook finalization failed (local release preserved)")
    })();
    // A created Release is a remote effect that recovery never undoes; say so.
    let result = result.map_err(|error| {
        if created_releases.is_empty() {
            error
        } else {
            error.context(format!(
                "GitHub Release(s) {} were created before the failure and remain, possibly empty",
                created_releases
                    .iter()
                    .map(|release| format!("{} ({})", release.tag, release.repository))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
    });
    if result.is_err() && mode != BuildMode::Dev && !distribution_started && diagnostic_allowed {
        let evidence = crate::attempt_log::retain_local_failure(
            project_root,
            &attempt,
            diagnostic_stage,
            diagnostic_before,
            crate::attempt_log::diagnostic_version(project_root),
            created_releases.clone(),
        );
        return match (result, evidence) {
            (Err(primary), Err(secondary)) => Err(primary.context(format!(
                "Local failure diagnostic could not be retained: {secondary:#}"
            ))),
            (result, _) => result,
        };
    }
    result
}

// Reusing a release version must not promote results from an earlier attempt.
// Move only declared output trees. Renderers already use private scratch.
fn set_aside_outputs(
    outputs: &[(camino::Utf8PathBuf, camino::Utf8PathBuf)],
    previous: &camino::Utf8Path,
) -> anyhow::Result<()> {
    let mut created = false;
    for (staged, _) in outputs {
        crate::path_safety::resolve_path(staged.as_std_path(), true)?;
        if !staged.try_exists()? {
            continue;
        }
        anyhow::ensure!(
            staged.is_dir(),
            "Staged output is not a directory: {staged}"
        );
        if !created {
            fs::create_dir(previous).with_context(|| format!("Cannot create {previous}"))?;
            crate::ignore::ignore_stage_contents(previous)?;
            created = true;
        }
        let label = staged.file_name().context("Missing staged output label")?;
        fs::rename(staged, previous.join(label))
            .with_context(|| format!("Cannot move prior output {staged} into {previous}"))?;
    }
    Ok(())
}

// One argument per independent build input; grouping them would only rename them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_build_pipeline(
    project_root: &camino::Utf8Path,
    steps: &[crate::engines::Step],
    engine_args: &crate::engines::EngineArgs,
    project_engine: Option<crate::engines::ProjectEngine>,
    render_stage: Option<&std::path::Path>,
    profile: Option<String>,
    resolved_python_cmd: Option<&str>,
    environment: &RunEnvironment,
    execution: ExecutionDirectory,
    r_session: crate::yml::RSession,
    before_render: &impl Fn(Option<&camino::Utf8Path>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut worker: Option<crate::r_session::Worker> = None;
    let mut analysis = |file: &camino::Utf8Path,
                        selected_profile: Option<&str>,
                        options: Option<&crate::engines::EngineOptions>|
     -> anyhow::Result<()> {
        if r_session == crate::yml::RSession::Shared && matches!(file.extension(), Some("R" | "r"))
        {
            if worker.is_none() {
                worker = Some(crate::r_session::Worker::start(
                    project_root,
                    selected_profile,
                    environment,
                )?);
            }
            worker.as_mut().expect("initialized R worker").execute(file)
        } else {
            execute_script(
                project_root,
                file,
                selected_profile,
                resolved_python_cmd,
                environment,
                execution,
                options,
            )
        }
    };
    // Steps follow projr's engine order: see `crate::engines::plan`.
    for step in steps {
        match step {
            crate::engines::Step::Project => {
                before_render(None)?;
                execute_project_render(
                    project_root,
                    project_engine == Some(crate::engines::ProjectEngine::Quarto),
                    render_stage,
                    profile.as_deref(),
                    environment,
                    execution,
                    engine_args.for_step(step, project_engine),
                )?;
            }
            crate::engines::Step::Run(file) => {
                if crate::engines::is_document(file) {
                    before_render(Some(file))?;
                }
                analysis(
                    file,
                    profile.as_deref(),
                    engine_args.for_step(step, project_engine),
                )?;
            }
        }
    }

    drop(analysis);
    if let Some(worker) = worker.as_mut() {
        worker.finish()?;
    }
    Ok(())
}

fn script_glob_pattern(root: &camino::Utf8Path, pattern: &str) -> anyhow::Result<String> {
    if camino::Utf8Path::new(pattern).is_absolute() {
        return crate::path_safety::tool_path_text(camino::Utf8Path::new(pattern));
    }
    let root = crate::path_safety::tool_path_text(root)?;
    let prefix_len = {
        #[cfg(windows)]
        {
            match std::path::Path::new(&root).components().next() {
                Some(std::path::Component::Prefix(prefix)) => prefix
                    .as_os_str()
                    .to_str()
                    .context("Non-UTF-8 glob prefix")?
                    .len(),
                _ => 0,
            }
        }
        #[cfg(not(windows))]
        {
            0
        }
    };
    let escaped = format!(
        "{}{}",
        &root[..prefix_len],
        glob::Pattern::escape(&root[prefix_len..])
    );
    Ok(camino::Utf8Path::new(&escaped).join(pattern).into_string())
}

/// Recheck a selected hook at launch without discovering new glob matches.
pub(crate) fn check_captured_hook(
    root: &camino::Utf8Path,
    hook: &camino::Utf8Path,
) -> anyhow::Result<()> {
    // Python can run a directory containing __main__.py if a selected file is replaced.
    let path = crate::path_safety::resolve_path(hook.as_std_path(), true)?;
    anyhow::ensure!(
        path.starts_with(root.as_std_path()) && path.is_file(),
        "Selected hook must be a regular file inside the project: {hook}"
    );
    Ok(())
}

/// Phase order for execution and the distinct inputs in startup record order.
pub(crate) struct StartupHooks {
    pub(crate) pre: Vec<camino::Utf8PathBuf>,
    pub(crate) post: Vec<camino::Utf8PathBuf>,
    pub(crate) protected: Vec<camino::Utf8PathBuf>,
}

/// Freeze hook matches for build and replay before fetching inputs or running hooks.
/// Resolve exclusions within each selector list before deduplicating phase paths.
pub(crate) fn startup_hooks(
    root: &camino::Utf8Path,
    plan: &crate::pipeline::Plan,
    config: &crate::yml::ValidatedConfig,
) -> anyhow::Result<StartupHooks> {
    let mut ordered_exclusions = HookExclusions::default();
    let mut resolve = |phase: &Option<Vec<String>>| -> anyhow::Result<_> {
        let (matches, exclusions) = resolve_hook_patterns(
            root,
            phase.as_deref().unwrap_or_default(),
            config,
            Some(plan),
        )?;
        // Check every surviving spelling before combining or deduplicating lists.
        for (identity, path) in &matches {
            check_captured_hook(root, path)?;
            anyhow::ensure!(
                !retained_output(&identity.target),
                "Cannot run a retained output as a hook: {path}"
            );
        }
        if plan.step_pipelines.is_some() {
            ordered_exclusions.files.extend(exclusions.files);
            ordered_exclusions.patterns.extend(exclusions.patterns);
        }
        Ok(matches)
    };
    let mut pre = Vec::new();
    let mut post = Vec::new();
    // Ordered steps and named pipelines historically recorded the combined phases.
    let combined = plan.step_pipelines.is_some() || plan.hooks_placement.is_some();
    let mut inputs = Vec::new();
    for hooks in &plan.hooks {
        let start = resolve(&hooks.pre)?;
        let end = resolve(&hooks.post)?;
        let both = resolve(&hooks.both)?;
        if !combined {
            inputs.extend(start.iter().chain(&end).chain(&both).cloned());
        }
        pre.extend(start);
        pre.extend(both.iter().cloned());
        post.extend(end);
        post.extend(both);
    }
    if combined {
        inputs.extend(pre.iter().chain(&post).cloned());
    }
    // Ordered steps reject exclusions that would hide another list's active hook.
    for selected in &inputs {
        anyhow::ensure!(
            !ordered_exclusions.matches(selected)?,
            "Hook exclusion hides an active hook from startup checks: {}",
            selected.1
        );
    }
    let unique = |paths: Vec<HookMatch>| -> anyhow::Result<Vec<camino::Utf8PathBuf>> {
        let mut seen = std::collections::HashSet::new();
        paths
            .into_iter()
            // A staging move can remove an intermediate directory before dispatch.
            .filter_map(|(identity, _)| {
                seen.insert(identity.target.clone())
                    .then_some(identity.target)
            })
            .map(|path| Ok(camino::Utf8PathBuf::try_from(path)?))
            .collect()
    };
    Ok(StartupHooks {
        pre: unique(pre)?,
        post: unique(post)?,
        protected: unique(inputs)?,
    })
}

/// Keep each route through links distinct from the direct hook and other routes.
#[derive(Clone, Eq, Hash, PartialEq)]
struct HookIdentity {
    target: std::path::PathBuf,
    #[cfg(unix)]
    links: Vec<(u64, u64)>,
    #[cfg(not(unix))]
    links: Vec<std::path::PathBuf>,
}

type HookMatch = (HookIdentity, camino::Utf8PathBuf);

// Literal lookup may use a different case on Windows. Prefer an exact
// directory entry so separate links on case-sensitive volumes stay distinct.
#[cfg(not(unix))]
fn hook_link_path(path: &Path) -> anyhow::Result<std::path::PathBuf> {
    let parent = path
        .parent()
        .context("Missing hook link parent")?
        .canonicalize()?;
    let name = path.file_name().context("Missing hook link name")?;
    let folded = name.to_str().context("Non-UTF-8 hook link")?.to_uppercase();
    let mut candidate = None;
    let mut ambiguous = false;
    for entry in fs::read_dir(&parent)? {
        let entry = entry?;
        let actual = entry.file_name();
        if actual == name {
            return Ok(parent.join(actual));
        }
        if actual.to_str().is_some_and(|s| s.to_uppercase() == folded)
            && entry.file_type()?.is_symlink()
        {
            ambiguous |= candidate.replace(actual).is_some();
        }
    }
    anyhow::ensure!(!ambiguous, "Ambiguous hook link {}", path.display());
    Ok(parent.join(candidate.context("Missing hook link entry")?))
}

fn hook_identity(path: &Path) -> anyhow::Result<HookIdentity> {
    let mut links = Vec::new();
    for part in path.ancestors() {
        let metadata = part.symlink_metadata()?;
        if metadata.is_symlink() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                links.push((metadata.dev(), metadata.ino()));
            }
            #[cfg(not(unix))]
            links.push(hook_link_path(part)?);
        }
    }
    Ok(HookIdentity {
        target: path.canonicalize()?,
        links,
    })
}

// Cancel only existing ordinary directories. Keep the route through links.
fn hook_route(file: &camino::Utf8Path) -> anyhow::Result<Option<camino::Utf8PathBuf>> {
    let mut route = camino::Utf8PathBuf::new();
    for part in file.components() {
        if part == camino::Utf8Component::ParentDir && route.file_name().is_some() {
            match route.symlink_metadata() {
                Ok(meta) if meta.is_dir() => {
                    route.pop();
                    continue;
                }
                Ok(meta) if meta.is_symlink() => {}
                Ok(_) => return Ok(None),
                Err(e) if matches!(e.kind(), NotFound | NotADirectory) => {
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            }
        }
        route.push(part.as_str());
    }
    Ok(Some(route))
}

/// Literal routes and globs tested against the selected hook paths only.
#[derive(Default)]
struct HookExclusions {
    files: std::collections::HashSet<HookIdentity>,
    patterns: Vec<(camino::Utf8PathBuf, HookIdentity, glob::Pattern)>,
}

impl HookExclusions {
    fn matches(&self, (identity, file): &HookMatch) -> anyhow::Result<bool> {
        if self.files.contains(identity) {
            return Ok(true);
        }
        if self.patterns.is_empty() {
            return Ok(false);
        }
        let route = hook_route(file)?.context("Missing hook path")?;
        let options = glob::MatchOptions {
            require_literal_separator: true,
            ..glob::MatchOptions::new()
        };
        Ok(self.patterns.iter().any(|(prefix, base, pattern)| {
            let matches = |path: &Path, parent: &Path| {
                path.strip_prefix(parent)
                    .is_ok_and(|suffix| pattern.matches_path_with(suffix, options))
            };
            // A wildcard can cover a link itself, so also check selected spellings.
            matches(file.as_std_path(), prefix.as_std_path())
                || matches(route.as_std_path(), prefix.as_std_path())
                || (identity.links == base.links && matches(&identity.target, &base.target))
        }))
    }
}

fn resolve_hook_patterns(
    project_root: &camino::Utf8Path,
    scripts: &[String],
    config: &crate::yml::ValidatedConfig,
    active: Option<&crate::pipeline::Plan>,
) -> anyhow::Result<(Vec<HookMatch>, HookExclusions)> {
    let root = camino::Utf8PathBuf::from(crate::path_safety::tool_path_text(project_root)?);
    let mut includes = Vec::new();
    let mut exclusions = HookExclusions::default();

    // Compile all exclusions before walking any include, even for exclusion-only lists.
    for script in scripts {
        let exclusion = script.strip_prefix('!');
        let raw = exclusion.unwrap_or(script);
        anyhow::ensure!(!raw.is_empty(), "Empty hook exclusion pattern");
        let reference =
            crate::script_selection::directory_reference(project_root, config, raw, false)?;
        let directory_only = matches!(
            raw.rsplit(|c| std::path::is_separator(c) || (reference.is_some() && c == '\\'))
                .next(),
            Some("" | "." | "..")
        );
        // Keep Windows namespace syntax and literal project / label roots out of globs.
        let (base, suffix) = if let Some((base, suffix)) = &reference {
            (
                camino::Utf8PathBuf::from(crate::path_safety::tool_path_text(base)?),
                suffix.clone(),
            )
        } else {
            let pattern = crate::path_safety::tool_path_text(camino::Utf8Path::new(raw))?;
            #[cfg(windows)]
            let pattern = pattern.replace('/', "\\");
            let path = camino::Utf8Path::new(&pattern);
            (
                root.clone(),
                path.strip_prefix(&root).unwrap_or(path).as_str().to_owned(),
            )
        };
        let target = base.join(&suffix);
        // Windows can erase a missing directory or wildcard followed by ".." during lookup.
        let literal = !directory_only
            && (!cfg!(windows) || !suffix.contains(['*', '?']))
            && hook_route(&target)?.is_some()
            && target.is_file();
        if exclusion.is_none() {
            // Only legacy, unlabelled hooks accept bracket classes on a missing path.
            if active.is_some_and(|plan| reference.is_some() || plan.step_pipelines.is_some())
                && !suffix.contains(['*', '?'])
            {
                anyhow::ensure!(
                    literal,
                    "Explicitly defined script or hook file '{raw}' does not exist"
                );
            }
            let pattern = if literal {
                glob::Pattern::escape(&crate::path_safety::tool_path_text(&target)?)
            } else {
                script_glob_pattern(&base, &suffix)?
            };
            includes.push((raw, pattern, directory_only));
            continue;
        }
        if literal {
            exclusions
                .files
                .insert(hook_identity(target.as_std_path())?);
            continue;
        }
        let exclude = &suffix;
        glob::Pattern::new(exclude)
            .with_context(|| format!("Invalid script/hook exclusion pattern '!{raw}'"))?;
        let mut prefix = base;
        let mut parts = camino::Utf8Path::new(exclude).components().peekable();
        while let Some(part) = parts.next_if(|p| !p.as_str().contains(['*', '?', '['])) {
            prefix.push(part.as_str());
        }
        let suffix: camino::Utf8PathBuf = parts.collect();
        anyhow::ensure!(
            !suffix
                .components()
                .any(|p| p == camino::Utf8Component::ParentDir),
            "Invalid hook exclusion '!{exclude}': '..' after a wildcard"
        );
        if directory_only {
            continue;
        }
        let Some(route) = hook_route(&prefix)? else {
            continue;
        };
        match route.metadata() {
            Ok(meta) if !suffix.as_str().is_empty() && meta.is_dir() => {
                let base = hook_identity(route.as_std_path())?;
                exclusions
                    .patterns
                    .push((route, base, glob::Pattern::new(suffix.as_str())?));
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => {}
            Err(e) => return Err(e.into()),
        }
    }

    // Convert patterns to absolute globbing targets
    let mut matched_files = Vec::new();
    for (pattern, target_pattern, directory_only) in includes {
        let paths = glob::glob(&target_pattern)
            .with_context(|| format!("Invalid glob pattern '{pattern}'"))?;
        let mut matched = false;
        for entry in paths {
            if matches!(entry, Err(ref error) if retained_output(error.path())) {
                continue;
            }
            let path = entry.with_context(|| format!("Failed to read script glob '{pattern}'"))?;
            if !directory_only && !retained_output(&path) && path.is_file() {
                matched = true;
                let identity = hook_identity(&path)?;
                matched_files.push((
                    identity,
                    camino::Utf8PathBuf::try_from(path).context("Non-UTF-8 path encountered")?,
                ));
            }
        }
        if active.is_some() && !matched {
            anyhow::bail!("Explicit script/hook pattern matched no files: {pattern}");
        }
    }

    for selected in &matched_files {
        if exclusions.matches(selected)? {
            exclusions.files.insert(selected.0.clone());
        }
    }
    matched_files.retain(|(identity, _)| !exclusions.files.contains(identity));
    Ok((matched_files, exclusions))
}

/// Dynamically rewrites the output directory for external engines (`_quarto.yml` or `_bookdown.yml`).
pub(crate) fn rewrite_engine_output_dir(
    project_root: &Path,
    engine: &str,
    out_dir: &str,
    excluded_resources: &[camino::Utf8PathBuf],
) -> anyhow::Result<()> {
    if engine == "quarto" {
        let quarto_path = project_root.join("_quarto.yml");
        if !quarto_path.exists() {
            return Ok(());
        }
        let content = crate::fs_utils::read_managed_text(&quarto_path)
            .context("Failed to read _quarto.yml")?;

        let mut yaml: serde_yaml::Value =
            serde_yaml::from_str(&content).context("Invalid renderer configuration")?;

        if !yaml.is_mapping() {
            anyhow::bail!("Renderer configuration must be a mapping");
        }

        if let serde_yaml::Value::Mapping(ref mut map) = yaml {
            let proj_key = serde_yaml::Value::String("project".to_string());
            if !map.contains_key(&proj_key) {
                map.insert(
                    proj_key.clone(),
                    serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
                );
            }

            if let Some(serde_yaml::Value::Mapping(proj_map)) = map.get_mut(&proj_key) {
                let out_dir_key = serde_yaml::Value::String("output-dir".to_string());
                let root = camino::Utf8Path::from_path(project_root)
                    .context("Quarto root must be UTF-8")?;
                let mut excluded = excluded_resources.to_vec();
                excluded.push(root.join(".projr"));
                let native = proj_map
                    .get(&out_dir_key)
                    .and_then(serde_yaml::Value::as_str)
                    .or_else(|| {
                        match proj_map
                            .get(serde_yaml::Value::String("type".to_owned()))
                            .and_then(serde_yaml::Value::as_str)
                        {
                            Some("website") => Some("_site"),
                            Some("book") => Some("_book"),
                            _ => None,
                        }
                    });
                if let Some(native) = native {
                    excluded.push(root.join(native));
                }
                let resources_key = serde_yaml::Value::String("resources".to_owned());
                let mut resources = match proj_map.remove(&resources_key) {
                    None | Some(serde_yaml::Value::Null) => Vec::new(),
                    Some(serde_yaml::Value::String(value)) => {
                        vec![serde_yaml::Value::String(value)]
                    }
                    Some(serde_yaml::Value::Sequence(values)) => values,
                    _ => anyhow::bail!("Quarto project.resources must be a path string or list"),
                };
                anyhow::ensure!(
                    resources.iter().all(|value| value.is_string()),
                    "Quarto project.resources entries must be strings"
                );
                for directory in excluded {
                    let directory = camino::Utf8PathBuf::from_path_buf(
                        crate::path_safety::resolve_path(directory.as_std_path(), true)?,
                    )
                    .map_err(|_| anyhow::anyhow!("Quarto resource path must be UTF-8"))?;
                    let Ok(relative) = directory.strip_prefix(root) else {
                        continue;
                    };
                    if relative.as_str().is_empty() {
                        continue;
                    }
                    // Quarto smart resource globs otherwise match prior copies at every depth.
                    // Deno stats a non-glob prefix literally, without decoding its escapes.
                    // An empty optional extglob consumes no characters but forces escape-aware matching.
                    let relative = if cfg!(windows) {
                        relative.as_str().replace('\\', "/")
                    } else {
                        relative.to_string()
                    };
                    let escape = if cfg!(windows) { char::from(96) } else { '\\' };
                    let path = relative
                        .split('/')
                        .map(|part| {
                            let quoted = part
                                .chars()
                                .flat_map(|c| {
                                    if c == escape
                                        || matches!(
                                            c,
                                            '[' | ']'
                                                | '*'
                                                | '?'
                                                | '{'
                                                | '}'
                                                | '('
                                                | ')'
                                                | '+'
                                                | '@'
                                                | '!'
                                                | '|'
                                        )
                                    {
                                        vec![escape, c]
                                    } else {
                                        vec![c]
                                    }
                                })
                                .collect::<String>();
                            if quoted == part {
                                quoted
                            } else {
                                format!("?(){quoted}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("/");
                    let rule = serde_yaml::Value::String(format!("!/{path}/**"));
                    if !resources.contains(&rule) {
                        resources.push(rule);
                    }
                }
                proj_map.insert(resources_key, serde_yaml::Value::Sequence(resources));
                proj_map.insert(out_dir_key, serde_yaml::Value::String(out_dir.to_string()));
            }
        }

        let out_content =
            serde_yaml::to_string(&yaml).context("Failed to serialize _quarto.yml")?;
        crate::fs_utils::replace_managed_file(
            camino::Utf8Path::from_path(&quarto_path).context("Quarto path must be UTF-8")?,
            out_content,
        )
        .context("Failed to write _quarto.yml")?;
    } else if engine == "bookdown" {
        let bookdown_path = project_root.join("_bookdown.yml");
        if !bookdown_path.exists() {
            return Ok(());
        }
        let content = crate::fs_utils::read_managed_text(&bookdown_path)
            .context("Failed to read _bookdown.yml")?;

        let mut yaml: serde_yaml::Value =
            serde_yaml::from_str(&content).context("Invalid renderer configuration")?;

        if !yaml.is_mapping() {
            anyhow::bail!("Renderer configuration must be a mapping");
        }

        if let serde_yaml::Value::Mapping(ref mut map) = yaml {
            let out_dir_key = serde_yaml::Value::String("output_dir".to_string());
            map.insert(out_dir_key, serde_yaml::Value::String(out_dir.to_string()));
        }

        let out_content =
            serde_yaml::to_string(&yaml).context("Failed to serialize _bookdown.yml")?;
        crate::fs_utils::replace_managed_file(
            camino::Utf8Path::from_path(&bookdown_path).context("Bookdown path must be UTF-8")?,
            out_content,
        )
        .context("Failed to write _bookdown.yml")?;
    }

    Ok(())
}

/// Dynamically modifies the `rmd_files` array in `_bookdown.yml`.
fn rewrite_bookdown_yml(
    project_root: &Path,
    rmd_files: &[camino::Utf8PathBuf],
) -> anyhow::Result<()> {
    let rmd_paths: Vec<String> = rmd_files
        .iter()
        .map(|p| {
            p.strip_prefix(project_root.to_string_lossy().to_string())
                .unwrap_or(p)
                .to_string()
        })
        .collect();

    let bookdown_path = project_root.join("_bookdown.yml");
    let content = crate::fs_utils::read_managed_text(&bookdown_path)
        .context("Failed to read _bookdown.yml")?;

    let mut yaml: serde_yaml::Value =
        serde_yaml::from_str(&content).context("Failed to parse _bookdown.yml")?;

    if let serde_yaml::Value::Mapping(ref mut map) = yaml {
        let key = serde_yaml::Value::String("rmd_files".to_string());
        let seq: Vec<serde_yaml::Value> = rmd_paths
            .into_iter()
            .map(serde_yaml::Value::String)
            .collect();
        map.insert(key, serde_yaml::Value::Sequence(seq));
    }

    let out_content = serde_yaml::to_string(&yaml).context("Failed to serialize _bookdown.yml")?;
    crate::fs_utils::replace_managed_file(
        camino::Utf8Path::from_path(&bookdown_path).context("Bookdown path must be UTF-8")?,
        out_content,
    )
    .context("Failed to write _bookdown.yml")?;
    Ok(())
}

/// Evaluates Path B: Fallback Automated Auto-Discovery.
///
/// Sweeps the project root for regular .qmd, .Rmd/.rmd, .R/.r and .py files
/// and sorts them together alphabetically, as projr 0.12 does. Like projr, it skips `README.Rmd`, `renv_repos.R`, R scripts whose
/// names start with `_`, and root files named as hooks in `hooks`. The sweep is
/// shallow and does not follow links. Directory/entry read errors and non-UTF-8
/// paths return errors rather than becoming an empty or incomplete selection.
pub(crate) fn resolve_fallback_scripts(
    project_root: &camino::Utf8Path,
    hooks: &[Vec<String>],
    config: &crate::yml::ValidatedConfig,
) -> anyhow::Result<Vec<camino::Utf8PathBuf>> {
    let entries = fs::read_dir(project_root)
        .with_context(|| format!("Cannot enumerate fallback scripts at {project_root}"))?;
    let mut hook_files = std::collections::HashSet::new();
    for group in hooks {
        for (identity, _) in resolve_hook_patterns(project_root, group, config, None)?.0 {
            // Even an inactive hook reached through a link is not analysis.
            hook_files.insert(identity.target);
        }
    }
    let mut files = Vec::new();

    for entry in entries {
        let entry = entry.with_context(|| {
            format!("Cannot read fallback script directory entry at {project_root}")
        })?;
        let file_type = entry.file_type().with_context(|| {
            format!(
                "Cannot inspect fallback script entry {}",
                entry.path().display()
            )
        })?;
        if !file_type.is_file() {
            continue;
        }
        let path =
            camino::Utf8PathBuf::try_from(entry.path()).context("Non-UTF-8 path encountered")?;
        let name = path.file_name().unwrap_or_default();
        let included = match path.extension() {
            Some("qmd") => true,
            Some(ext) if ext.eq_ignore_ascii_case("py") => !name.starts_with('_'),
            Some("Rmd" | "rmd") => name != "README.Rmd",
            Some("R" | "r") => !name.starts_with('_') && name != "renv_repos.R",
            _ => false,
        };
        if included
            && (hook_files.is_empty()
                || !hook_files.contains(
                    &fs::canonicalize(&path)
                        .with_context(|| format!("Cannot identify discovered script {path}"))?,
                ))
        {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

use anyhow::Context;

/// Promotes one rendered R Markdown document after validating all destinations.
/// Missing outputs, unsafe paths and filesystem failures return errors before rename.
pub fn copy_individual_rmd(
    file_path: &camino::Utf8Path,
    docs_path: &camino::Utf8Path,
    project_root: &camino::Utf8Path,
) -> anyhow::Result<()> {
    copy_individual_document(file_path, docs_path, project_root)
}

/// Promotes one rendered Quarto document with the same guarded destination rules.
pub fn copy_individual_quarto(
    file_path: &camino::Utf8Path,
    docs_path: &camino::Utf8Path,
    project_root: &camino::Utf8Path,
) -> anyhow::Result<()> {
    copy_individual_document(file_path, docs_path, project_root)
}

// Without an explicit render list, conservatively inspect source directories for
// unsupported nested project roots. Declared resource trees and VCS are not sources.
fn validate_implicit_quarto_roots(
    root: &camino::Utf8Path,
    config: &crate::yml::ValidatedConfig,
) -> anyhow::Result<()> {
    let mut excluded = vec![crate::path_safety::resolve_path(
        root.join(".projr").as_std_path(),
        true,
    )?];
    for label in config.directories.keys() {
        let directory = config.get_path(root, label)?;
        excluded.push(crate::path_safety::resolve_path(
            directory.as_std_path(),
            false,
        )?);
    }
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).context("Cannot inspect Quarto source directories")? {
            let entry = entry?;
            if matches!(entry.file_name().to_str(), Some(".git" | ".svn" | ".hg")) {
                continue;
            }
            let kind = entry.file_type()?;
            let path = camino::Utf8PathBuf::try_from(entry.path())
                .context("Non-UTF-8 Quarto source path")?;
            let identity = crate::path_safety::resolve_path(path.as_std_path(), false)?;
            if excluded
                .iter()
                .any(|resource| identity.starts_with(resource))
            {
                continue;
            }
            if kind.is_symlink() {
                anyhow::bail!(
                    "Implicit Quarto input discovery through linked entries is unsupported; select explicit source documents"
                );
            }
            if kind.is_dir() {
                pending.push(path);
            } else if directory != root
                && matches!(path.file_name(), Some("_quarto.yml" | "_quarto.yaml"))
            {
                anyhow::bail!(
                    "Nested Quarto project roots are unsupported; Quarto and proj roots must match"
                );
            }
        }
    }
    Ok(())
}

/// Check the effective project identity of an individual Quarto document.
pub(crate) fn validate_quarto_input(
    root: &camino::Utf8Path,
    input: &camino::Utf8Path,
) -> anyhow::Result<()> {
    // execute-dir controls evaluation cwd, not Quarto's ancestor project selection.
    let local_project = crate::yml::configuration_entry_exists(&root.join("_quarto.yml"))?
        || crate::yml::configuration_entry_exists(&root.join("_quarto.yaml"))?;
    if !local_project {
        for ancestor in root.ancestors().skip(1) {
            if crate::yml::configuration_entry_exists(&ancestor.join("_quarto.yml"))?
                || crate::yml::configuration_entry_exists(&ancestor.join("_quarto.yaml"))?
            {
                anyhow::bail!(
                    "Effective ancestor Quarto project root differs from the captured proj root"
                );
            }
        }
    }
    let root = crate::path_safety::resolve_path(root.as_std_path(), false)?;
    let input = crate::path_safety::resolve_path(input.as_std_path(), true)?;
    if !input.starts_with(&root) {
        anyhow::bail!("Quarto inputs must lie inside the captured project root");
    }
    let mut directory = input.parent().context("Quarto input has no parent")?;
    while directory != root.as_path() {
        for name in ["_quarto.yml", "_quarto.yaml"] {
            match fs::symlink_metadata(directory.join(name)) {
                Ok(_) => anyhow::bail!(
                    "Nested Quarto project roots are unsupported; Quarto and proj roots must match"
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("Cannot inspect Quarto root metadata"),
            }
        }
        directory = directory.parent().context("Quarto input root mismatch")?;
    }
    Ok(())
}

fn validate_individual_metadata(
    root: &camino::Utf8Path,
    input: &camino::Utf8Path,
) -> anyhow::Result<()> {
    let normalized_root = camino::Utf8PathBuf::try_from(crate::path_safety::resolve_path(
        root.as_std_path(),
        false,
    )?)?;
    let normalized_input = camino::Utf8PathBuf::try_from(crate::path_safety::resolve_path(
        input.as_std_path(),
        true,
    )?)?;
    let root = normalized_root.as_path();
    let input = normalized_input.as_path();
    if crate::yml::configuration_entry_exists(&root.join("_quarto.yaml"))? {
        anyhow::bail!(
            "Individual rendering under _quarto.yaml project metadata is unsupported; use the modeled _quarto.yml project layout"
        );
    }
    let is_rmd = matches!(input.extension(), Some("Rmd" | "rmd"));
    let mut directory = input.parent();
    while let Some(parent) = directory {
        let names = if is_rmd {
            ["_output.yml", "_output.yaml"]
        } else {
            ["_metadata.yml", "_metadata.yaml"]
        };
        for name in names {
            if crate::yml::configuration_entry_exists(&parent.join(name))? {
                anyhow::bail!(
                    "Inherited individual-renderer metadata is unsupported; declare one format in the input document"
                );
            }
        }
        if parent == root {
            break;
        }
        directory = parent.parent();
    }
    Ok(())
}

/// Preflight locations for one supported standalone document.
#[derive(PartialEq, Eq)]
pub(crate) struct DocumentOutputPaths {
    pub(crate) intermediate: Option<camino::Utf8PathBuf>,
    pub(crate) target: camino::Utf8PathBuf,
    pub(crate) destination: camino::Utf8PathBuf,
    pub(crate) assets: camino::Utf8PathBuf,
    pub(crate) destination_assets: camino::Utf8PathBuf,
}

/// Resolve and guard a document layout from its current metadata.
pub(crate) fn document_output_paths(
    file_path: &camino::Utf8Path,
    docs_path: &camino::Utf8Path,
    project_root: &camino::Utf8Path,
) -> anyhow::Result<DocumentOutputPaths> {
    crate::path_safety::validate_document_destination(project_root, file_path, docs_path)?;
    let content =
        crate::fs_utils::read_managed_text(file_path).context("Failed to read document input")?;
    validate_individual_metadata(project_root, file_path)?;
    let (format, output_file) = crate::build_pre::individual_output_options(
        &content,
        matches!(file_path.extension(), Some("Rmd" | "rmd")),
    )?;
    let ext = crate::build_pre::map_format_to_extension(Some(&format))?;
    let stem = file_path
        .file_stem()
        .context("Document input has no filename stem")?;
    let parent = file_path.parent().unwrap_or(project_root);
    let name = output_file.unwrap_or_else(|| format!("{stem}.{ext}"));
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
        || name == "."
        || name == ".."
    {
        anyhow::bail!("Individual output-file must be a leaf filename");
    }
    let lower_name = name.to_ascii_lowercase();
    if [
        "version",
        "description",
        ".git",
        ".svn",
        ".gitignore",
        ".rbuildignore",
        ".rprofile",
        ".renviron",
        "pyproject.toml",
        "project.toml",
        "juliaproject.toml",
        "renv.lock",
        "_bookdown.yml",
        "_output.yml",
    ]
    .contains(&lower_name.as_str())
        || ((lower_name.starts_with("_proj") || lower_name.starts_with("_quarto"))
            && (lower_name.ends_with(".yml") || lower_name.ends_with(".yaml")))
        || lower_name == "_environment"
        || lower_name.starts_with("_environment.")
        || lower_name.starts_with("_environment-")
    {
        anyhow::bail!("Individual output-file must not replace framework configuration/state");
    }
    if std::path::Path::new(&name).extension().is_none() {
        anyhow::bail!("Individual output filenames require an explicit extension");
    }
    let target = parent.join(&name);
    let target_identity = crate::path_safety::resolve_path(target.as_std_path(), true)?;
    if target.exists() && !target.is_file() {
        anyhow::bail!("Expected document output path is not a file");
    }
    let destination = docs_path.join(&name);
    if target_identity == crate::path_safety::resolve_path(file_path.as_std_path(), true)?
        || target_identity == crate::path_safety::resolve_path(destination.as_std_path(), true)?
    {
        anyhow::bail!("Document output aliases the input or promotion destination");
    }
    let assets = parent.join(format!("{stem}_files"));
    let destination_assets = docs_path.join(format!("{stem}_files"));
    crate::path_safety::resolve_path(assets.as_std_path(), true)?;
    crate::path_safety::resolve_path(destination_assets.as_std_path(), true)?;
    if assets.exists() {
        crate::path_safety::validate_directory_move(&assets, &destination_assets)?;
    }
    // html_notebook first writes ordinary HTML, then renames it in its native
    // postprocessor. That transient sibling is managed too, even on success.
    let intermediate = if format == "html_notebook" {
        let path = parent.join(format!("{stem}.html"));
        crate::path_safety::resolve_path(path.as_std_path(), true)?;
        anyhow::ensure!(
            !path.exists() || path.is_file(),
            "Notebook intermediate must be a regular file or absent"
        );
        Some(path)
    } else {
        None
    };
    Ok(DocumentOutputPaths {
        intermediate,
        target,
        destination,
        assets,
        destination_assets,
    })
}

fn copy_individual_document(
    file_path: &camino::Utf8Path,
    docs_path: &camino::Utf8Path,
    project_root: &camino::Utf8Path,
) -> anyhow::Result<()> {
    let paths = document_output_paths(file_path, docs_path, project_root)?;
    if !paths.target.is_file() || fs::metadata(&paths.target)?.len() == 0 {
        anyhow::bail!(
            "Expected rendered output is missing or empty: {}",
            paths.target
        );
    }
    fs::create_dir_all(docs_path).context("Failed to create document destination")?;
    fs::rename(&paths.target, &paths.destination)
        .with_context(|| format!("Failed to move rendered output {}", paths.target))?;
    if paths.assets.exists() {
        crate::fs_utils::dir_move_exact(&paths.assets, &paths.destination_assets)?;
    }
    Ok(())
}

// Project render success requires document bytes, not merely an empty staging tree.
fn validate_project_artifacts(directory: &camino::Utf8Path) -> anyhow::Result<()> {
    fn contains_document(directory: &std::path::Path) -> anyhow::Result<bool> {
        crate::path_safety::resolve_path(directory, true)?;
        let mut found = false;
        for entry in fs::read_dir(directory).context("Cannot inspect project render artifacts")? {
            let path = entry?.path();
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() {
                anyhow::bail!("Project render artifacts contain a symlink");
            }
            if metadata.is_dir() {
                found |= contains_document(&path)?;
            } else if metadata.is_file() && metadata.len() > 0 {
                found |= matches!(
                    path.extension().and_then(|value| value.to_str()),
                    Some("html" | "htm" | "pdf" | "docx" | "epub" | "pptx")
                );
            } else if !metadata.is_file() {
                anyhow::bail!("Unsupported project render artifact");
            }
        }
        Ok(found)
    }
    if !contains_document(directory.as_std_path())? {
        anyhow::bail!("Project renderer produced no supported nonempty document artifacts");
    }
    Ok(())
}

fn bookdown_asset_paths(
    root: &camino::Utf8Path,
    docs: &camino::Utf8Path,
) -> anyhow::Result<(camino::Utf8PathBuf, camino::Utf8PathBuf)> {
    let path = root.join("_bookdown.yml");
    let content =
        crate::fs_utils::read_managed_text(&path).context("Cannot read Bookdown configuration")?;
    let yaml: serde_yaml::Value =
        serde_yaml::from_str(&content).context("Invalid Bookdown configuration")?;
    let name = match yaml.get("book_filename") {
        Some(value) => value
            .as_str()
            .context("Bookdown book_filename must be a string")?,
        None => "_main",
    };
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
    {
        anyhow::bail!("Bookdown book_filename must be a nonempty portable filename stem");
    }
    let leaf = format!("{name}_files");
    let source = root.join(&leaf);
    let destination = docs.join(&leaf);
    crate::path_safety::resolve_path(source.as_std_path(), true)?;
    crate::path_safety::resolve_path(destination.as_std_path(), true)?;
    if source.exists() {
        crate::path_safety::validate_directory_move(&source, &destination)?;
    }
    Ok((source, destination))
}

pub fn copy_global_bookdown(
    cache_docs_dir: &camino::Utf8Path,
    final_docs_dir: &camino::Utf8Path,
    project_root: &camino::Utf8Path,
) -> anyhow::Result<()> {
    validate_project_artifacts(cache_docs_dir)?;
    let (files_dir, dest_files_dir) = bookdown_asset_paths(project_root, final_docs_dir)?;
    crate::fs_utils::dir_move_exact(cache_docs_dir, final_docs_dir)?;
    if files_dir.exists() {
        crate::fs_utils::dir_move_exact(&files_dir, &dest_files_dir)?;
    }

    Ok(())
}

pub fn copy_global_quarto_project(
    cache_docs_dir: &camino::Utf8Path,
    final_docs_dir: &camino::Utf8Path,
) -> anyhow::Result<()> {
    validate_project_artifacts(cache_docs_dir)?;
    crate::fs_utils::dir_move_exact(cache_docs_dir, final_docs_dir)?;
    Ok(())
}

/// Executes a single script in an isolated subprocess.
pub(crate) fn execute_script(
    project_root: &camino::Utf8Path,
    script_path: &camino::Utf8Path,
    profile: Option<&str>,
    resolved_python_cmd: Option<&str>,
    environment: &RunEnvironment,
    execution: ExecutionDirectory,
    options: Option<&crate::engines::EngineOptions>,
) -> anyhow::Result<()> {
    crate::path_safety::resolve_path(script_path.as_std_path(), true)?;
    anyhow::ensure!(
        fs::symlink_metadata(script_path)
            .with_context(|| format!("Cannot inspect selected script {script_path}"))?
            .is_file(),
        "Selected script must still be a regular file: {script_path}"
    );
    let ext = script_path.extension().unwrap_or("");
    let mut render_context = None;
    let params = engine_params_file(options)?;
    let mut cmd = match ext {
        "R" | "r" => {
            let mut c = environment.command("Rscript");
            c.arg(script_path.as_std_path());
            c
        }
        ext if ext.eq_ignore_ascii_case("py") => {
            let python_exe = resolved_python_cmd.unwrap_or("python");
            let mut c = environment.command(python_exe);
            c.arg(script_path.as_std_path());
            c
        }
        "qmd" => {
            render_context = Some(crate::run_context::ContextFile::for_render(
                environment
                    .value(crate::RUN_CONTEXT_ENV)
                    .context("Missing managed render context")?,
                crate::run_context::RenderEngine::Quarto,
                Some(script_path),
            )?);
            let mut c = environment.command("quarto");
            c.arg("render").arg(script_path.as_std_path());
            let content = crate::fs_utils::read_managed_text(script_path)?;
            if environment.self_contained_html
                && crate::embedding::individual_fallback(&content, false)?
            {
                c.arg("--embed-resources");
            }
            if execution == ExecutionDirectory::Project {
                c.arg("--execute-dir").arg(project_root.as_std_path());
            }
            quarto_engine_args(&mut c, options, params.as_ref());
            c
        }
        "Rmd" | "rmd" => {
            render_context = Some(crate::run_context::ContextFile::for_render(
                environment
                    .value(crate::RUN_CONTEXT_ENV)
                    .context("Missing managed render context")?,
                crate::run_context::RenderEngine::RMarkdown,
                Some(script_path),
            )?);
            let content = crate::fs_utils::read_managed_text(script_path)?;
            let (format, _) = crate::build_pre::individual_output_options(&content, true)?;
            let extension = crate::build_pre::map_format_to_extension(Some(&format))?;
            let output_name = format!(
                "{}.{}",
                script_path
                    .file_stem()
                    .context("Document input has no filename stem")?,
                if format == "html_notebook" {
                    "html"
                } else {
                    extension.as_str()
                }
            );
            let mut c = environment.command("Rscript");
            // rmarkdown sanitizes shell characters in input basenames by copying
            // into its intermediates directory. Pin that directory to the source
            // parent and the expected output leaf, retaining native document cwd
            // even when the driver was launched elsewhere. All filenames are data.
            c.arg("-e").arg("args <- commandArgs(trailingOnly = TRUE); rmarkdown::render(input = args[[1]], output_file = args[[4]], output_dir = dirname(args[[1]]), intermediates_dir = dirname(args[[1]]), knit_root_dir = if (args[[2]] == 'project') args[[3]] else NULL, output_options = if (args[[5]] == 'embed') list(self_contained = TRUE) else NULL, quiet = args[[6]] == 'quiet', params = if (args[[7]] != 'none') yaml::read_yaml(args[[7]]) else NULL)")
                .arg(script_path.as_std_path()).arg(if execution == ExecutionDirectory::Project { "project" } else { "native" }).arg(project_root.as_std_path()).arg(output_name).arg(if crate::embedding::individual_fallback(&content, true)? { "embed" } else { "native" });
            // --args-engine rmd options; parameters travel as a YAML data file.
            c.arg(if options.is_some_and(|options| options.quiet) {
                "quiet"
            } else {
                "default"
            })
            .arg(
                params
                    .as_ref()
                    .map_or(std::ffi::OsStr::new("none"), |file| file.path().as_os_str()),
            );
            c
        }
        _ => {
            anyhow::bail!(
                "Unsupported script extension for execution: {}",
                script_path
            );
        }
    };

    if environment.non_interactive() {
        cmd.stdin(std::process::Stdio::null());
    }
    cmd.env(crate::project::PROJECT_ROOT_ENV, project_root.as_str());
    if let Some(p) = profile {
        cmd.env("PROJR_PROFILE", p);
    }

    if let Some(context) = &render_context {
        cmd.env(crate::RUN_CONTEXT_ENV, context.path());
    }
    let status = cmd
        .status()
        .context(format!("Failed to execute script {}", script_path))?;
    if !status.success() {
        anyhow::bail!("Script {} failed with status: {}", script_path, status);
    }

    Ok(())
}

/// Executes a quarto or bookdown project render.
fn execute_project_render(
    project_root: &camino::Utf8Path,
    is_quarto: bool,
    render_stage: Option<&std::path::Path>,
    profile: Option<&str>,
    environment: &RunEnvironment,
    execution: ExecutionDirectory,
    options: Option<&crate::engines::EngineOptions>,
) -> anyhow::Result<()> {
    let params = engine_params_file(options)?;
    let render_context = crate::run_context::ContextFile::for_render(
        environment
            .value(crate::RUN_CONTEXT_ENV)
            .context("Missing managed render context")?,
        if is_quarto {
            crate::run_context::RenderEngine::Quarto
        } else {
            crate::run_context::RenderEngine::Bookdown
        },
        None,
    )?;
    let mut cmd = if is_quarto {
        let mut c = environment.command("quarto");
        c.arg("render");
        // A Quarto profile can set its own project.output-dir over the staging
        // directory written to _quarto.yml; projr passes --output-dir likewise
        // (SATVILab/projr@5f915ef `R/build-engine.R:83-93`).
        if environment.quarto_profile_active() {
            c.arg("--output-dir")
                .arg(render_stage.context("Missing project render staging")?);
        }
        if execution == ExecutionDirectory::Project {
            c.arg("--execute-dir").arg(project_root.as_std_path());
        }
        quarto_engine_args(&mut c, options, params.as_ref());
        c
    } else {
        let mut c = environment.command("Rscript");
        c.arg("-e")
            .arg(if options.is_some_and(|options| options.quiet) {
                "rmarkdown::render_site(quiet = TRUE)"
            } else {
                "rmarkdown::render_site()"
            });
        c
    };

    // TODO: migrate to camino
    cmd.current_dir(project_root.as_std_path());
    if environment.non_interactive() {
        cmd.stdin(std::process::Stdio::null());
    }
    cmd.env(crate::project::PROJECT_ROOT_ENV, project_root.as_str());
    if let Some(p) = profile {
        cmd.env("PROJR_PROFILE", p);
    }

    cmd.env(crate::RUN_CONTEXT_ENV, render_context.path());
    let status = cmd.status().context("Failed to execute project render")?;
    if !status.success() {
        anyhow::bail!("Project render failed with status: {}", status);
    }

    Ok(())
}

/// Writes `--args-engine` document parameters to a private YAML data file that
/// lives until the renderer exits; renderers read it as data, never as code.
fn engine_params_file(
    options: Option<&crate::engines::EngineOptions>,
) -> anyhow::Result<Option<tempfile::NamedTempFile>> {
    let Some(params) = options.and_then(|options| options.params.as_ref()) else {
        return Ok(None);
    };
    let mut file = tempfile::Builder::new()
        .prefix(".proj-params-")
        .suffix(".yml")
        .tempfile()
        .context("Cannot create the renderer parameter file")?;
    // JSON is YAML that keeps every string quoted: R's YAML 1.1 reader would
    // otherwise turn unquoted words such as `no` or `on` into booleans.
    std::io::Write::write_all(&mut file, serde_json::to_string(params)?.as_bytes())
        .context("Cannot write the renderer parameter file")?;
    Ok(Some(file))
}

/// Adds `--args-engine` Quarto options; profiles are applied through the run
/// environment so `quarto inspect` sees them too.
fn quarto_engine_args(
    command: &mut std::process::Command,
    options: Option<&crate::engines::EngineOptions>,
    params: Option<&tempfile::NamedTempFile>,
) {
    if options.is_some_and(|options| options.quiet) {
        command.arg("--quiet");
    }
    if let Some(file) = params {
        command.arg("--execute-params").arg(file.path());
    }
}

#[cfg(all(test, windows))]
mod glob_namespace_tests {
    use super::script_glob_pattern;
    use camino::Utf8Path;

    #[test]
    fn canonical_disk_and_unc_prefixes_are_filesystem_syntax_not_glob_tokens() {
        assert_eq!(
            crate::path_safety::tool_path_text(Utf8Path::new(r"\\?\C:\work [1]")).unwrap(),
            r"C:\work [1]"
        );
        assert_eq!(
            crate::path_safety::tool_path_text(Utf8Path::new(r"\\?\UNC\server\share\work [1]"))
                .unwrap(),
            r"\\server\share\work [1]"
        );
        let pattern = script_glob_pattern(Utf8Path::new(r"\\?\C:\work [1]"), "*.py").unwrap();
        assert!(pattern.starts_with(r"C:\"));
        assert!(pattern.contains(&glob::Pattern::escape("work [1]")));
        assert!(pattern.ends_with(r"\*.py"));
    }
}

#[cfg(all(test, unix))]
mod publication_sync_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn post_build_sync_refuses_a_commit_hooks_endpoint_change() {
        let project = tempfile::tempdir().unwrap();
        let root_path = project.path().canonicalize().unwrap();
        let root = camino::Utf8Path::from_path(&root_path).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        let fake = r#"#!/bin/sh
case "$1" in
--version) exit 0 ;;
symbolic-ref) echo feature ;;
check-ref-format) exit 0 ;;
ls-files) exit 0 ;;
rev-parse) if [ "$2" = --is-inside-work-tree ]; then echo true; fi ;;
config)
 for key do :; done
 case "$key" in
  *.remote) echo upstream ;;
  *.merge) echo refs/heads/release ;;
  *.mirror) echo false ;;
  *) exit 1 ;;
 esac ;;
remote)
 if [ -f endpoint-changed ]; then echo https://other.example/changed.git; else echo https://github.com/example/repo.git; fi ;;
add) printf 'add\n' >> events ;;
diff) exit 1 ;;
commit) printf 'commit\n' >> events; : > endpoint-changed ;;
push) printf 'push\n' >> events ;;
esac
"#;
        let git = root.join("bin/git");
        fs::write(&git, fake).unwrap();
        fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
        let mut environment = RunEnvironment::inherited();
        environment.set("PATH", root.join("bin").as_str());
        let result = post_build_sync_in(&GlobalConfig::default(), root, &environment);
        assert!(result.is_err());
        assert!(format!("{:#}", result.unwrap_err()).contains("changed"));
        assert_eq!(
            fs::read_to_string(root.join("events")).unwrap(),
            "add\ncommit\n"
        );
    }
}

/// Remove one preflighted artifact immediately before its renderer runs.
pub(crate) fn remove_native_artifact(path: &camino::Utf8Path) -> anyhow::Result<()> {
    crate::path_safety::resolve_path(path.as_std_path(), true)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => fs::remove_file(path)?,
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path)?,
        Ok(_) => anyhow::bail!("Unsupported native render artifact: {path}"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Collect only the frozen renderer output and its optional assets.
pub(crate) fn stage_frozen_document(
    target: &camino::Utf8Path,
    assets: &camino::Utf8Path,
    staging: &camino::Utf8Path,
) -> anyhow::Result<()> {
    crate::path_safety::resolve_path(target.as_std_path(), true)?;
    anyhow::ensure!(
        target.is_file() && fs::metadata(target)?.len() > 0,
        "Expected rendered output is missing or empty: {target}"
    );
    let destination = staging.join(target.file_name().context("Missing document output leaf")?);
    let destination_assets =
        staging.join(assets.file_name().context("Missing document asset leaf")?);
    // A project renders into the same staging tree; never overwrite its output.
    for path in [&destination, &destination_assets] {
        crate::path_safety::resolve_path(path.as_std_path(), true)?;
        let absent = match fs::symlink_metadata(path) {
            Ok(_) => false,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => return Err(error).with_context(|| format!("Cannot inspect {path}")),
        };
        anyhow::ensure!(
            absent,
            "Standalone document output collides with project output in docs: {path}; give the document a distinct output filename"
        );
    }
    fs::copy(target, destination)?;
    if assets.exists() {
        crate::fs_utils::copy_dir_recursive(assets, &destination_assets)?;
    }
    Ok(())
}
