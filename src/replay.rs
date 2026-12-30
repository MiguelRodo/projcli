//! Local production replay in a detached checkout.
mod documents;
use crate::reproduce_checkout::PipelineRecord;
use crate::{build, get, paths::is_managed_output, yml::ValidatedConfig};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;
use std::{collections::BTreeMap, fs};

/// Prepared source and commit selection, dependency policy and final byte comparison.
#[derive(Serialize)]
pub struct Replay {
    /// Local clone with the executed code and its outputs.
    pub checkout: crate::reproduce_checkout::Checkout,
    /// Dependencies used by this run.
    pub dependencies: &'static str,
    /// Per-file and per-directory comparison with the selected release.
    pub comparison: crate::reproduce::Comparison,
}

fn checked_path(root: &Utf8Path, path: &Utf8Path) -> Result<Utf8PathBuf> {
    let physical =
        Utf8PathBuf::try_from(crate::path_safety::resolve_path(path.as_std_path(), true)?)?;
    ensure!(
        physical != root && physical.starts_with(root),
        "Replay paths must stay inside the checkout"
    );
    Ok(physical)
}

fn directories(
    root: &Utf8Path,
    config: &ValidatedConfig,
    inputs: &[Utf8PathBuf],
) -> Result<BTreeMap<String, Utf8PathBuf>> {
    let mut protected: Vec<_> = [
        "R",
        "man",
        "tests",
        "renv",
        "DESCRIPTION",
        "VERSION",
        "_projr.yml",
        "_projr-local.yml",
    ]
    .iter()
    .map(|f| root.join(f))
    .chain(inputs.iter().cloned())
    .collect();
    let mut dirs = BTreeMap::new();
    for label in config.directories.keys() {
        if crate::script_selection::is_scripts(label) {
            protected.push(config.get_path(root, label)?);
        }
        if is_managed_output(label)
            || get::is_raw(label)
            || label.to_ascii_lowercase().starts_with("cache")
        {
            dirs.insert(
                label.clone(),
                checked_path(root, &config.get_path(root, label)?)?,
            );
        }
    }
    get::check_destinations(
        Some(root),
        &dirs.values().cloned().collect::<Vec<_>>(),
        &protected,
    )?;
    Ok(dirs)
}

fn empty(root: &Utf8Path, path: &Utf8Path) -> Result<()> {
    checked_path(root, path)?;
    if path.try_exists()? {
        ensure!(path.is_dir(), "Replay directory is a file");
        fs::remove_dir_all(path)?;
    }
    fs::create_dir_all(path)?;
    Ok(())
}

/// Verify every raw label before replacing any raw directory in the clone.
fn prepare_inputs(
    baseline: &Utf8Path,
    repository: &Utf8Path,
    checkout: &crate::reproduce_checkout::Checkout,
    dirs: &BTreeMap<String, Utf8PathBuf>,
    profile: &str,
    destination: Option<&str>,
    outputs: &mut crate::reproduce::Baseline,
) -> Result<BTreeMap<String, get::Files>> {
    let current = &checkout.path;
    let version = &checkout.version;
    let raw = crate::yml::get_combined_yml(Some(profile), baseline)?;
    let declarations = raw
        .get("directories")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let cfg = crate::yml::ProjConfig {
        directories: serde_json::from_value(declarations)?,
        ..Default::default()
    }
    .validate_and_resolve(baseline, false)?;
    let mut base_dirs = directories(baseline, &cfg, &[])?;
    base_dirs.retain(|label, _| get::is_raw(label));
    ensure!(
        base_dirs
            .keys()
            .eq(dirs.keys().filter(|label| get::is_raw(label))),
        "The selected code and build have different raw labels"
    );
    let source = get::metadata_source(baseline);
    let labels = get::labels_at(&source, version)?;
    ensure!(
        labels
            .iter()
            .filter(|label| get::is_raw(label))
            .all(|label| base_dirs.contains_key(label)),
        "The release inventory contains a raw label missing from replay configuration"
    );
    let mut inputs = BTreeMap::new();
    let mut missing_lists = BTreeMap::new();
    let mut recover = false;
    for (label, path) in &base_dirs {
        let snapshot = get::snapshot(&source.store, &source.csv, label, version)?
            .with_context(|| format!("Missing recorded raw input inventory for {label}"))?;
        let actual =
            get::hash_dir_like(path, label, snapshot.files.as_deref().unwrap_or_default())?;
        if let Some(expected) = snapshot.files {
            recover |= actual != expected;
            inputs.insert(label.clone(), expected);
        } else {
            let id = snapshot.id.context("Missing raw snapshot identity")?;
            if get::snapshot_id(&actual) == id {
                inputs.insert(label.clone(), actual);
            } else {
                missing_lists.insert(label.clone(), id);
                recover = true;
            }
        }
    }
    if recover || outputs.needs_archive() {
        let labels: Vec<_> = base_dirs.keys().cloned().collect();
        let paths: Vec<_> = base_dirs.values().cloned().collect();
        let (_workspace, path) = get::workspace()?;
        let transfer = get::Transfer { workspace: &path };
        let mut sources = vec![source];
        let install = |sources: &[get::Source]| {
            get::install(
                get::Install {
                    sources,
                    labels: &labels,
                    paths: &paths,
                    version,
                    overwrite: true,
                    option: "--clear",
                },
                &transfer,
            )
        };
        let read_remote = if destination.is_some() {
            true
        } else {
            sources.extend(get::replay_local_archives(
                baseline,
                repository,
                version,
                &checkout.branch,
                profile,
            )?);
            for local in &sources[1..] {
                outputs.recover(local)?;
            }
            recover = match install(&sources) {
                Ok(_) => false,
                Err(error) if error.is::<get::NoMatchingFiles>() => true,
                Err(error) => return Err(error),
            };
            recover || outputs.needs_archive()
        };
        if read_remote {
            let record = get::project_record(baseline, Some(version))?;
            let templates = crate::template::Templates::for_record(
                Some(version.clone()),
                Some(format!("ref: refs/heads/{}", checkout.branch)),
                record.uuid.clone(),
            );
            let mut env = crate::run_environment::RunEnvironment::inherited();
            env.replay_at(repository);
            let remote = match crate::restore::archive_source(
                repository,
                record.yml.as_ref().unwrap_or(&raw),
                &record,
                &templates,
                destination.unwrap_or("archive"),
                get::ReadCredentials::Default(&env),
                &transfer,
            ) {
                Err(error)
                    if !recover
                        && destination.is_none()
                        && error.is::<crate::restore::NoGithubOrigin>() =>
                {
                    None
                }
                result => result?,
            };
            if let Some(remote) = remote {
                outputs.recover(&remote)?;
                sources.push(remote);
                install(&sources)?;
            } else {
                ensure!(!recover, "The selected input archive is unavailable");
            }
        }
        // Retain the archive's digest formats for the post-hook input check.
        for (label, id) in missing_lists {
            let expected = get::matching_archive_files(&sources, &label, &id)?
                .with_context(|| format!("Missing archived input inventory for {label}"))?;
            inputs.insert(label, expected);
        }
        for (label, path) in labels.iter().zip(paths) {
            let expected = &inputs[label];
            ensure!(
                get::hash_dir_like(&path, label, expected)? == *expected,
                "Restored input differs from recorded manifest for {label}"
            );
        }
    }
    for (label, path) in base_dirs {
        let dest = &dirs[&label];
        empty(current, dest)?;
        if path.try_exists()? {
            crate::copy_dir_recursive(&path, dest)?;
        }
    }
    Ok(inputs)
}

fn analysis(
    checkout: &crate::reproduce_checkout::Checkout,
    baseline: &Utf8Path,
    repository: &Utf8Path,
    archive: Option<&str>,
) -> Result<crate::reproduce::Comparison> {
    let root = &checkout.path;
    let _claim = crate::attempt::Attempt::acquire(root)?;
    let profile = checkout.profiles.active.join(",");
    let (raw, layers) = crate::yml::get_combined_layers(Some(&profile), root)?;
    let project: crate::yml::ProjConfig = serde_json::from_value(raw.clone())?;
    let mut cfg = project.validate_and_resolve(root, false)?;
    // Earlier projcli releases selected the first eligible cache, preferring "cache".
    // Reconstruct that routing only when the same code's startup record requires it.
    if checkout.code_commit == checkout.build_commit
        && checkout
            .startup
            .as_ref()
            .is_some_and(|s| s.selected_cache())
        && !cfg.directories.values().any(|dir| dir.safe == Some(true))
    {
        let order = crate::run_context::directory_order(&raw);
        let label = order
            .iter()
            .filter(|label| {
                label.to_ascii_lowercase().starts_with("cache")
                    && cfg.directories[*label].safe != Some(false)
            })
            .min_by_key(|label| !label.eq_ignore_ascii_case("cache"))
            .context("The recorded staging cache is missing")?;
        cfg.directories.get_mut(label).unwrap().safe = Some(true);
    }
    ensure!(
        crate::directory_include::ordered(&project.directories)?.is_empty(),
        "Replay of directory includes is not implemented"
    );
    ensure!(
        !crate::yml::configuration_entry_exists(&root.join("_quarto.yml"))?
            && !crate::yml::configuration_entry_exists(&root.join("_quarto.yaml"))?
            && !crate::yml::configuration_entry_exists(&root.join("_bookdown.yml"))?,
        "Replay of document projects is not implemented"
    );
    ensure!(
        !root.join("renv.lock").try_exists()? && !root.join("DESCRIPTION").try_exists()?,
        "Dependency reconstruction for renv or DESCRIPTION is not implemented"
    );
    let actions = crate::r_housekeeping::production_actions(
        root,
        &project.build,
        cfg.output_run.unwrap_or(true),
    )?;
    ensure!(
        !crate::r_housekeeping::enabled(actions),
        "Replay of R package housekeeping is not implemented"
    );
    if cfg.output_run.unwrap_or(true) {
        ensure!(
            crate::citations::Citations::selected_paths(root, project.build.cite.as_ref())?
                .is_empty(),
            "Replay of citation updates is not implemented"
        );
    }
    let ordered = crate::pipeline::uses_steps(&project);
    let selection = match &checkout.pipeline {
        PipelineRecord::Projcli(Some(p)) => {
            ensure!(
                p.omitted_names == 0,
                "Pipeline names are incomplete in the recorded build"
            );
            Some(crate::pipeline::Selection::Entries(p.names.clone()))
        }
        PipelineRecord::Projcli(None) => Some(crate::pipeline::Selection::None),
        PipelineRecord::Projr(recorded) if !ordered => recorded.clone(),
        PipelineRecord::Projr(_) | PipelineRecord::ProjrSteps => anyhow::bail!(
            "Replay of ordered steps from a projr BUILDLOG requires the recorded step list"
        ),
    };
    // Only the selected pipeline names are needed to reconstruct hooks. The
    // override's resolved scripts are literal sources, never globs to expand again.
    let one_off = match &checkout.pipeline {
        PipelineRecord::Projcli(Some(p))
            if p.scripts_placement == crate::pipeline::Placement::StepsOverride.as_str() =>
        {
            ensure!(
                checkout.code_commit == checkout.build_commit,
                "One-off steps require replay at the recorded build commit"
            );
            Some(crate::pipeline::Steps::pipelines(p.names.clone()))
        }
        _ => None,
    };
    let argument = selection.as_ref().filter(|_| !ordered && one_off.is_none());
    let mut plan = crate::pipeline::plan_with_steps(
        &project,
        &layers,
        false,
        argument,
        None,
        one_off.as_ref(),
    )?;
    if ordered && matches!(selection, Some(crate::pipeline::Selection::None)) {
        ensure!(
            plan.names.is_empty(),
            "Unexpected pipeline in recorded build"
        );
    }
    if let PipelineRecord::Projr(Some(crate::pipeline::Selection::Entries(names))) =
        &checkout.pipeline
    {
        ensure!(
            &plan.names == names,
            "Resolved pipeline names differ from the BUILDLOG"
        );
    }
    if let PipelineRecord::Projcli(Some(recorded)) = &checkout.pipeline {
        let evidence = crate::attempt_log::PipelineEvidence::from_plan(&plan)
            .context("Recorded pipeline could not be resolved")?;
        ensure!(
            recorded.names == evidence.names
                && recorded.scripts_placement == evidence.scripts_placement
                && recorded.hooks_placement == evidence.hooks_placement,
            "Pipeline selection or placement differs from the recorded build"
        );
    }
    let all_hooks = crate::pipeline::hook_groups(&project);
    let mut scripts = if one_off.is_some() {
        checkout
            .startup
            .as_ref()
            .context("One-off steps require startup evidence")?
            .replay_steps(root)?
    } else {
        crate::script_selection::resolve(root, &plan, &cfg, || {
            build::resolve_fallback_scripts(root, &all_hooks, &cfg)
        })?
    };
    scripts.retain(|file| file != &root.join("README.Rmd"));
    let steps = crate::engines::plan(&scripts, plan.scripts.is_some(), None);
    let run_analysis = !steps.is_empty();
    let legacy_replay = checkout
        .startup
        .as_ref()
        .is_some_and(crate::provenance::Snapshot::lacks_hook_sequences);
    if legacy_replay && plan.step_pipelines.is_none() && plan.hooks_placement.is_some() {
        // Earlier named pipelines applied exclusions across all blocks in each phase.
        let mut merged = crate::yml::HooksConfig::default();
        for hooks in plan.hooks.drain(..) {
            for (phase, entries) in [(&mut merged.pre, hooks.pre), (&mut merged.post, hooks.post)] {
                phase.get_or_insert_default().extend(
                    entries
                        .into_iter()
                        .flatten()
                        .chain(hooks.both.iter().flatten().cloned()),
                );
            }
        }
        plan.hooks.push(merged);
    }
    let resolved_hooks = build::startup_hooks(root, &plan, &cfg, legacy_replay)?;
    ensure!(
        resolved_hooks
            .pre
            .iter()
            .chain(&resolved_hooks.post)
            .all(|path| !crate::engines::is_document(path)),
        "Document-rendering hooks have no supported output plan"
    );
    let mut sources = scripts.clone();
    sources.extend(resolved_hooks.protected.iter().cloned());
    for path in &sources {
        let path = checked_path(root, path)?;
        ensure!(
            path.is_file() && crate::script_selection::supported(&path),
            "Unsupported replay source type"
        );
    }
    let dirs = directories(root, &cfg, &sources)?;
    let mut env = crate::run_environment::RunEnvironment::resolve(Some(&profile), root)?;
    ensure!(
        !checkout.recorded_renv_profile
            && crate::r_housekeeping::selected_profile(root, &layers, &env)?.is_none(),
        "Replay of a selected renv profile is not implemented"
    );
    env.replay_at(root);
    env.self_contained_html = cfg.settings.self_contained_html.unwrap_or(true);
    env.set_rscript(project.config.r.executable(root)?);
    let version =
        crate::ProjVersion::parse(&checkout.version).context("Invalid recorded build version")?;
    let staged = checked_path(
        root,
        &crate::paths::version_stage(&cfg.build_root(root)?, Some(&version)),
    )?;
    let documents = documents::Documents::plan(root, &scripts, &sources, &cfg, &dirs, &staged)?;
    let execution = cfg
        .settings
        .execution_directory
        .unwrap_or(build::ExecutionDirectory::Native);
    let ctx = crate::run_context::ContextFile::capture(
        root,
        &cfg,
        &checkout.profiles,
        env.quarto_profiles.clone(),
        Some(version.clone()),
        version.clone(),
        false,
    )?;
    env.set(crate::RUN_CONTEXT_ENV, ctx.path().as_os_str());
    env.set("PROJR_BUILD_VERSION", &checkout.version);
    let (_, python, _) = crate::build_pre::run_pre_flight_checks_in(
        root, &cfg, false, &sources, false, false, &env,
    )?;
    if checkout.code_commit == checkout.build_commit
        && let Some(recorded) = &checkout.startup
    {
        let clear = cfg.settings.clear_stage(
            None,
            cfg.clear_output.as_deref(),
            env.text("PROJR_CLEAR_OUTPUT"),
        )?;
        let policy = crate::provenance::ConfigurationEvidence::capture(
            &cfg,
            execution,
            clear,
            cfg.directories.values().any(|dir| dir.safe == Some(true)),
            (root.as_path(), &scripts, &resolved_hooks),
            Some(crate::config_evidence::Fingerprint::capture(&raw)),
            None,
        );
        recorded.verify_replay_plan(root, &sources, &policy, &raw)?;
    }
    let recorded = crate::reproduce::Profiles::Recorded(&checkout.profiles.active);
    let mut outputs = crate::reproduce::Baseline::read(baseline, &checkout.version, recorded)?;
    let inputs = prepare_inputs(
        baseline,
        repository,
        checkout,
        &dirs,
        &profile,
        archive,
        &mut outputs,
    )?;
    let saved =
        crate::build_state::BuildState::capture(&[], &[root.join("VERSION").into_std_path_buf()])?;
    let hooks = |list: &[Utf8PathBuf]| -> Result<()> {
        for path in list {
            build::check_captured_hook(root, path)?;
            build::execute_script(
                root,
                path,
                Some(&profile),
                python.as_deref(),
                &env,
                build::ExecutionDirectory::Project,
                None,
            )?;
        }
        Ok(())
    };
    let mut native = documents
        .as_ref()
        .map(documents::Documents::preserve)
        .transpose()?;
    let run = (|| -> Result<()> {
        if crate::version_get_from(root).as_ref() != Some(&version) {
            crate::version::version_set_at_with_sync(root, &version, false)?;
        }
        if run_analysis && staged.try_exists()? {
            fs::remove_dir_all(checked_path(root, &staged)?)?;
        }
        hooks(&resolved_hooks.pre)?;
        fs::create_dir_all(checked_path(root, &staged)?)?;
        let dirs = directories(root, &cfg, &sources)?;
        for (label, expected) in &inputs {
            ensure!(
                dirs[label].is_dir()
                    && get::hash_dir_like(&dirs[label], label, expected)? == *expected,
                "Raw input {label} differs from the recorded release after start hooks"
            );
        }
        for (label, path) in &dirs {
            if label.eq_ignore_ascii_case("output-r-data") {
                // The production build retains curated package files under all clear policies.
                fs::create_dir_all(path)?;
            } else if run_analysis && is_managed_output(label) {
                empty(root, path)?;
            }
        }
        for path in &sources {
            checked_path(root, path)?;
        }
        build::execute_build_pipeline(
            root,
            &steps,
            &Default::default(),
            None,
            None,
            Some(profile.clone()),
            python.as_deref(),
            &env,
            execution,
            cfg.config.r.session,
            &|file| {
                let file = file.context("Unsupported project renderer")?;
                documents
                    .as_ref()
                    .context("Unplanned replay document")?
                    .before_render(root, file)
            },
        )?;
        if let Some(documents) = &documents {
            documents.collect(root, &cfg)?;
        }
        if let Some(saved_native) = native.take() {
            saved_native.restore_result(Ok(()))?;
        }
        for (label, dest) in dirs
            .iter()
            .filter(|(label, _)| run_analysis && crate::paths::is_generated_output(label))
        {
            let source = checked_path(root, &staged.join(label))?;
            if source.try_exists()? {
                checked_path(root, dest)?;
                crate::copy_dir_recursive(&source, dest)?;
            }
        }
        hooks(&resolved_hooks.post)?;
        ensure!(
            raw == crate::yml::get_combined_yml(Some(&profile), root)?,
            "Replay configuration changed during execution"
        );
        Ok(())
    })();
    let run = match native {
        Some(native) => native.restore_result(run),
        None => run,
    };
    saved.restore_result(run)?;
    crate::reproduce::compare_baseline(root, outputs, recorded)
}

/// Replay a Git-recorded local build with its selected production scripts and hooks.
/// Creates a new `destination` checkout, verifies and installs its baseline's
/// recorded raw inputs, clears managed outputs only for a nonempty analysis,
/// then compares release paths and digests. Omitting the destination leaves
/// a successful clone in a temporary directory. An explicit destination is
/// also retained on execution failure for inspection. `branch`, `commit` and `version`
/// follow [local checkout selection](crate::reproduce_checkout::checkout).
///
/// `archive` selects a registered local remote (`local:<title>`), a registered
/// GitHub title, or a Release tag for recovering raw inputs and output file lists. With no
/// override, use eligible local archives, then the original repository's
/// `archive` Release. Read-only transfers verify the Git-recorded snapshot.
/// Supports plain R/Python scripts and standalone documents using available dependencies.
/// Missing inputs or unsupported render/dependency plans fail before any hook.
pub fn run(
    source: &Utf8Path,
    destination: Option<&Utf8Path>,
    branch: Option<&str>,
    commit: Option<&str>,
    version: Option<&str>,
    archive: Option<&str>,
) -> Result<Replay> {
    let temporary = if destination.is_none() {
        Some(tempfile::Builder::new().prefix("proj-replay-").tempdir()?)
    } else {
        None
    };
    let path = match destination {
        Some(path) => path.to_owned(),
        None => Utf8PathBuf::try_from(
            temporary
                .as_ref()
                .expect("created for an omitted path")
                .path()
                .canonicalize()?,
        )?
        .join("checkout"),
    };
    let source = crate::resolve_project_root(Some(source))?;
    let checkout = crate::reproduce_checkout::checkout(&source, &path, branch, commit, version)?;
    let comparison = crate::reproduce_checkout::with_baseline(&checkout, |baseline| {
        analysis(&checkout, baseline, &source, archive)
    })?;
    if let Some(temporary) = temporary {
        let _ = temporary.keep();
    }
    Ok(Replay {
        checkout,
        dependencies: "available_unpinned",
        comparison,
    })
}
