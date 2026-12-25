//! Local selection shared by offline inspection and builds.
use crate::{
    BuildMode, ProjVersion, build,
    engines::{Engine, ProjectEngine, Step},
    pipeline::Plan,
    yml::{OutputClearStage, ValidatedConfig},
};
use anyhow::Result;
use camino::{Utf8Path, Utf8PathBuf};

/// Inspect a default patch build or development preview at a resolved project root.
///
/// Uses the build profile and selector rules, with a starter base in memory
/// when absent. Returns JSON with project-relative names (null when redacted).
/// Invalid configuration, conflicting selectors or unmatched files fail.
/// Native project inputs and the rest of build preflight remain deferred.
///
/// ```
/// let temp = tempfile::tempdir().unwrap();
/// let dir = temp.path().canonicalize().unwrap();
/// let root = camino::Utf8Path::from_path(&dir).unwrap();
/// let plan = proj::build_plan::inspect(root, false, None, None, None).unwrap();
/// assert_eq!(plan["starter"], true);
/// assert!(!root.join("_projr.yml").exists());
/// ```
pub fn inspect(
    root: &Utf8Path,
    dev: bool,
    profile: Option<&str>,
    steps: Option<&crate::pipeline::Steps>,
    pipeline: Option<&crate::pipeline::Selection>,
) -> Result<serde_json::Value> {
    inspect_mode(
        root,
        if dev {
            BuildMode::Dev
        } else {
            BuildMode::ProdPatch
        },
        profile,
        steps,
        pipeline,
    )
}

/// Inspect selection, tools, versions, raw input sources and output paths for a build mode.
/// Tool names describe requirements without checking availability or running probes.
///
/// Accepts the same resolved root and optional selectors as [`inspect`].
/// Invalid selectors fail. Unreadable version metadata leaves selection available
/// with a blocker and no proposed version or staging paths. Checkout claim
/// and unfinished receipt IDs are snapshots, null on inspection failure.
pub fn inspect_mode(
    root: &Utf8Path,
    mode: BuildMode,
    profile: Option<&str>,
    steps: Option<&crate::pipeline::Steps>,
    pipeline: Option<&crate::pipeline::Selection>,
) -> Result<serde_json::Value> {
    let dev = mode == BuildMode::Dev;
    anyhow::ensure!(profile != Some(""), "Build profile must not be empty");
    let profiles = crate::run_context::select_profiles(profile, root)?;
    let profile_text = profiles.join(",");
    let base = crate::yml::base_layer(root)?;
    let starter = base.is_none();
    let base = match base {
        Some(value) => value,
        None => serde_yaml::from_str(crate::profile::STARTER)?,
    };
    let (merged, layers) = crate::yml::checked_layers(Some(&profile_text), root, Some(base))?;
    let project: crate::yml::ProjConfig = serde_json::from_value(merged)?;
    let config = project.selection_config(root, dev)?;
    let plan = crate::pipeline::plan_with_steps(&project, &layers, dev, pipeline, None, steps)?;
    let quarto = root.join("_quarto.yml").exists();
    let bookdown = root.join("_bookdown.yml").exists();
    let (files, quarto_exclusions) = local_files(
        root,
        &plan,
        &crate::pipeline::hook_groups(&project),
        &config,
        quarto,
        bookdown,
    )?;
    let hooks = build::startup_hooks(root, &plan, &config)?;
    let docs = documents(quarto, bookdown, plan.scripts.is_none(), &files, None)?;
    let analysis = crate::engines::plan(
        &files,
        plan.scripts.is_some() && !quarto_exclusions,
        docs.project_engine,
    );
    let run_analysis = !analysis.is_empty();
    validate_files(&files, &hooks)?;
    let (pre, post) = phase_hooks(root, &plan, &config)?;
    let mut tools = std::collections::BTreeSet::new();
    let hook_steps = pre.iter().chain(&post).cloned().map(Step::Run);
    for step in analysis.into_iter().chain(hook_steps) {
        tools.insert(match Engine::of(&step, docs.project_engine) {
            Some(Engine::R | Engine::Rmd | Engine::Bookdown) => "Rscript",
            Some(Engine::QuartoProject | Engine::QuartoDocument) => "quarto",
            None => "python", // The only supported script without engine options.
        });
    }
    if quarto_exclusions {
        // Build needs native inspection even when no chapter survives.
        tools.insert("quarto");
    }
    if config.git.commit {
        tools.insert("git");
    }
    if !dev {
        let actions = crate::r_housekeeping::production_actions(
            root,
            &project.build,
            config.output_run.unwrap_or(true),
        )?;
        if crate::r_housekeeping::enabled(actions) {
            tools.insert("Rscript");
        }
    }
    let names = |paths: &[Utf8PathBuf]| {
        paths
            .iter()
            .map(|path| crate::provenance::source_name(root, path).0)
            .collect::<Vec<_>>()
    };
    let mut blocked = Vec::new();
    let (current, proposed) = match crate::version::checkout_version(root) {
        Err(_) => {
            blocked.push("version_metadata");
            (None, None)
        }
        Ok(current) => match crate::run_context::version_plan(version_base(current.as_ref()), mode)
        {
            Ok((active, _)) => (current, Some(active)),
            Err(_) => {
                blocked.push("version_overflow");
                (current, None)
            }
        },
    };
    let stage = proposed
        .as_ref()
        .map(|active| staging(root, &config, mode, current.as_ref(), active).map(|(_, path)| path))
        .transpose()?;
    let clear = crate::run_environment::RunEnvironment::resolve(Some(&profile_text), root)
        .map_err(|_| "environment")
        .and_then(|env| {
            config
                .settings
                .clear_stage(
                    None,
                    config.clear_output.as_deref(),
                    env.text("PROJR_CLEAR_OUTPUT"),
                )
                .map_err(|_| "clear_policy")
        });
    let clear_output = match clear {
        Err(reason) => {
            blocked.push(reason);
            None
        }
        Ok(_)
            if dev
                || proposed.is_none()
                || config.output_run == Some(false)
                || !config
                    .directories
                    .keys()
                    .any(|name| crate::clear::clearable(name)) =>
        {
            Some(OutputClearStage::None)
        }
        Ok(policy) if run_analysis || policy == OutputClearStage::None => Some(policy),
        // Only native inspection can tell whether any chapters survive exclusions.
        Ok(_) if quarto_exclusions => None,
        Ok(_) => Some(OutputClearStage::None),
    };
    let mut raw = crate::source::raw_labels(&project);
    raw.sort();
    let mut inputs = Vec::new();
    for label in raw {
        inputs.push(serde_json::json!({
            "label": crate::provenance::reportable_name(&label).then_some(&label),
            "final": directory_name(root, &config.get_path(root, &label)?),
        }));
    }
    let enabled = crate::source::build_enabled(&project, dev);
    let targets = crate::source::configured(&project)?;
    if enabled && crate::source::selected_labels(&crate::source::active(&targets)).is_err() {
        blocked.push("source_labels");
    }
    let sources = targets
        .iter()
        .map(|target| target.selection(enabled))
        .collect::<Vec<_>>();
    let directories = output_directories(root, &config, stage.as_deref(), clear_output)?;
    let build_lock = crate::attempt::claim_exists(root).ok();
    match build_lock {
        Some(true) => blocked.push("build_lock"),
        None => blocked.push("build_lock_metadata"),
        Some(false) => {}
    }
    let pending = pending_publications(root).ok();
    if !dev {
        match &pending {
            Some(ids) if !ids.is_empty() => blocked.push("pending_publications"),
            None => blocked.push("publication_metadata"),
            Some(_) => {}
        }
    }
    Ok(serde_json::json!({
        "root": root,
        "starter": starter,
        "mode": if dev { "dev" } else { "build" },
        "profiles": profiles,
        "current": current.map(|v| v.to_string(true)),
        "proposed": proposed.map(|v| v.to_string(true)),
        "build_lock": build_lock,
        "pending_publications": pending,
        "blocked": blocked,
        "staging": stage.as_deref().and_then(|path| directory_name(root, path)),
        "directories": directories,
        "inputs": inputs,
        "sources": sources,
        "clear_output": clear_output,
        "steps": names(&files),
        "hooks": { "pre": names(&pre), "post": names(&post) },
        "git": { "commit": config.git.commit, "push": config.git.push, "tag": config.git.tag },
        "destinations": if dev { Vec::new() } else { destinations(&project)? },
        "tools": tools,
        "deferred": ["native_projects", "write_checks", "tool_availability", "packages",
            "inputs", "git", "recovery", "publication"]
    }))
}

fn pending_publications(root: &Utf8Path) -> Result<Vec<String>> {
    Ok(crate::pending_publication::list(root)?
        .into_iter()
        .filter(|(_, receipt)| receipt.unfinished().next().is_some())
        .map(|(_, receipt)| receipt.id)
        .collect())
}

// Only project the selected registry names. Resolving physical targets can
// inspect stores, call Git or require credentials.
fn destinations(project: &crate::yml::ProjConfig) -> Result<Vec<serde_json::Value>> {
    let mut targets = Vec::new();
    for choice in crate::remote_registry::choices(project)? {
        let provider = choice.provider;
        let title = choice.title;
        let structure = match crate::remote_registry::definition_of(project, provider, &title) {
            // Legacy local CAS is typed separately from the registry.
            None => "cas",
            Some(value) => value
                .get("structure")
                .and_then(|s| s.as_str())
                .unwrap_or("archive"),
        };
        // Local store writers are independent of ordinary output sends.
        let local_store = provider == "local" && matches!(structure, "cas" | "xet");
        if project.build.output_run == Some(false) && !local_store {
            continue;
        }
        let visible = crate::provenance::reportable_name(&title)
            && crate::git::validate_token_name(&title).is_ok()
            && !title.contains(['/', '\\']);
        targets.push(serde_json::json!({
            "provider": provider,
            "title": visible.then_some(title),
            "structure": structure,
        }));
    }
    Ok(targets)
}

/// Use the build seed only after establishing that version metadata is absent.
pub(crate) fn version_base(current: Option<&ProjVersion>) -> ProjVersion {
    current.cloned().unwrap_or(ProjVersion {
        major: 0,
        minor: 0,
        patch: 1,
        dev: 0,
    })
}

/// An unversioned preview uses the dev directory despite its seeded run version.
pub(crate) fn staging(
    root: &Utf8Path,
    config: &ValidatedConfig,
    mode: BuildMode,
    current: Option<&ProjVersion>,
    active: &ProjVersion,
) -> Result<(Option<ProjVersion>, Utf8PathBuf)> {
    let version = (mode != BuildMode::Dev || current.is_some()).then(|| active.clone());
    let path = crate::paths::version_stage(&config.build_root(root)?, version.as_ref());
    Ok((version, path))
}

fn directory_name(root: &Utf8Path, path: &Utf8Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    if relative
        .components()
        .any(|part| part == camino::Utf8Component::ParentDir)
    {
        return None;
    }
    crate::provenance::source_name(root, path).0
}

fn output_directories(
    root: &Utf8Path,
    config: &ValidatedConfig,
    stage: Option<&Utf8Path>,
    clear: Option<OutputClearStage>,
) -> Result<Vec<serde_json::Value>> {
    let mut labels: Vec<_> = config
        .directories
        .keys()
        .filter(|label| crate::paths::is_managed_output(label))
        .collect();
    labels.sort();
    let mut directories = Vec::new();
    for label in labels {
        directories.push(serde_json::json!({
            "label": crate::provenance::reportable_name(label).then_some(label),
            "staging": stage.and_then(|base| directory_name(root, &base.join(label))),
            "final": directory_name(root, &config.get_path(root, label)?),
            "clear_output": if crate::clear::clearable(label) { clear } else { Some(OutputClearStage::None) },
        }));
    }
    Ok(directories)
}

/// Resolve the local list and signal whether execution needs native Quarto inputs.
pub(crate) fn local_files(
    project_root: &Utf8Path,
    pipeline_plan: &Plan,
    all_hooks: &[Vec<String>],
    config: &ValidatedConfig,
    quarto_exists: bool,
    bookdown_exists: bool,
) -> Result<(Vec<Utf8PathBuf>, bool)> {
    let build_scripts = &pipeline_plan.scripts;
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
        crate::script_selection::resolve(project_root, pipeline_plan, config, || {
            let mut files = build::resolve_fallback_scripts(project_root, all_hooks, config)?;
            if quarto_exists || bookdown_exists {
                files.retain(|file| !crate::engines::is_document(file));
            }
            Ok(files)
        })?;
    // The root README.Rmd is never analysis, even when selected (projr).
    resolved_files.retain(|file| {
        !file
            .strip_prefix(project_root)
            .is_ok_and(|relative| relative.as_str() == "README.Rmd")
    });

    Ok((resolved_files, quarto_exclusions))
}

/// Group selected documents, using native inputs only when provided by execution.
pub(crate) struct Documents {
    pub(crate) project_engine: Option<ProjectEngine>,
    pub(crate) chapters: Vec<Utf8PathBuf>,
    pub(crate) standalone_documents: Vec<Utf8PathBuf>,
}

/// Validate project selection and separate grouped chapters from standalone documents.
pub(crate) fn documents(
    quarto_exists: bool,
    bookdown_exists: bool,
    automatic: bool,
    resolved_files: &[Utf8PathBuf],
    native_chapters: Option<Vec<Utf8PathBuf>>,
) -> Result<Documents> {
    if quarto_exists
        && bookdown_exists
        && (automatic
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
        (true, false) => Some(ProjectEngine::Quarto),
        (false, true) => Some(ProjectEngine::Bookdown),
        _ => None,
    };
    let project_engine = present_project.filter(|project| {
        automatic
            || native_chapters
                .as_ref()
                .is_some_and(|chapters| !chapters.is_empty())
            || resolved_files.iter().any(|file| project.owns(file))
    });
    let chapters: Vec<Utf8PathBuf> = native_chapters.unwrap_or_else(|| {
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
    let standalone_documents: Vec<Utf8PathBuf> = resolved_files
        .iter()
        .filter(|file| crate::engines::is_document(file) && !seen_chapters.contains(file))
        .cloned()
        .collect();
    Ok(Documents {
        project_engine,
        chapters,
        standalone_documents,
    })
}

/// Reject unsupported analysis formats and document hooks before execution.
pub(crate) fn validate_files(files: &[Utf8PathBuf], resolved_hooks: &[Utf8PathBuf]) -> Result<()> {
    for file in files.iter().chain(resolved_hooks) {
        if !crate::script_selection::supported(file) {
            anyhow::bail!(
                "Unsupported selected script extension; select R, Python, QMD or R Markdown inputs"
            );
        }
    }
    if resolved_hooks
        .iter()
        .any(|file| crate::engines::is_document(file))
    {
        anyhow::bail!(
            "Document-rendering hooks have no supported output plan; use R/Python hooks and select documents as analysis"
        );
    }

    Ok(())
}

/// Match each phase separately. Legacy both hooks run after the phase's own list.
pub(crate) fn phase_hooks(
    root: &Utf8Path,
    plan: &Plan,
    cfg: &ValidatedConfig,
) -> Result<(Vec<Utf8PathBuf>, Vec<Utf8PathBuf>)> {
    let stage_hooks = |entries: &Option<Vec<String>>| -> Result<Vec<Utf8PathBuf>> {
        let mut files = Vec::new();
        for stage in [entries, &plan.hooks.both].into_iter().flatten() {
            files.extend(build::resolve_explicit_scripts(root, stage, cfg)?);
        }
        Ok(files)
    };
    Ok((
        stage_hooks(&plan.hooks.pre)?,
        stage_hooks(&plan.hooks.post)?,
    ))
}
