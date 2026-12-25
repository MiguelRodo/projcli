//! Local selection shared by offline inspection and builds.
use crate::{build, engines::ProjectEngine, pipeline::Plan, yml::ValidatedConfig};
use anyhow::Result;
use camino::{Utf8Path, Utf8PathBuf};

/// Inspect the ordered local file selection at a resolved project root.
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
    anyhow::ensure!(profile != Some(""), "Build profile must not be empty");
    let profiles = crate::run_context::select_profiles(profile, root)?;
    let base = crate::yml::base_layer(root)?;
    let starter = base.is_none();
    let base = match base {
        Some(value) => value,
        None => serde_yaml::from_str(crate::profile::STARTER)?,
    };
    let (merged, layers) = crate::yml::checked_layers(Some(&profiles.join(",")), root, Some(base))?;
    let project: crate::yml::ProjConfig = serde_json::from_value(merged)?;
    let config = project.selection_config(root, dev)?;
    let plan = crate::pipeline::plan_with_steps(&project, &layers, dev, pipeline, None, steps)?;
    let quarto = root.join("_quarto.yml").exists();
    let bookdown = root.join("_bookdown.yml").exists();
    let (files, _) = local_files(
        root,
        &plan,
        &crate::pipeline::hook_groups(&project),
        &config,
        quarto,
        bookdown,
    )?;
    let hooks = build::startup_hooks(root, &plan, &config)?;
    documents(quarto, bookdown, plan.scripts.is_none(), &files, None)?;
    validate_files(&files, &hooks)?;
    let (pre, post) = phase_hooks(root, &plan, &config)?;
    let names = |paths: &[Utf8PathBuf]| {
        paths
            .iter()
            .map(|path| crate::provenance::source_name(root, path).0)
            .collect::<Vec<_>>()
    };
    Ok(serde_json::json!({
        "root": root,
        "starter": starter,
        "mode": if dev { "dev" } else { "build" },
        "profiles": profiles,
        "steps": names(&files),
        "hooks": { "pre": names(&pre), "post": names(&post) },
        "deferred": ["native_projects", "paths", "versions", "clearing", "tools",
            "inputs", "git", "recovery", "publication"]
    }))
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
