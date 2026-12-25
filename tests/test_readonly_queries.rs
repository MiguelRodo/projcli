use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn visit(root: &Path, directory: &Path, entries: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_owned();
            if path.is_dir() {
                entries.insert(relative, None);
                visit(root, &path, entries);
            } else {
                entries.insert(relative, Some(fs::read(path).unwrap()));
            }
        }
    }
    let mut entries = BTreeMap::new();
    visit(root, root, &mut entries);
    entries
}

#[test]
fn cli_queries_preserve_files_and_directories_with_or_without_configuration() {
    for configuration in [
        None,
        Some("directories: {}\n"),
        Some("directories: [malformed\n"),
        Some("directories:\n  output:\n    path: _output\n"),
    ] {
        for existing_ignores in [false, true] {
            let project = tempfile::tempdir().unwrap();
            let root = project.path();
            fs::write(root.join("VERSION"), "v1.2.3\n").unwrap();
            if let Some(content) = configuration {
                fs::write(root.join("_projr.yml"), content).unwrap();
            }
            if existing_ignores {
                fs::write(root.join(".gitignore"), "# preserve git rules\n").unwrap();
                fs::write(root.join(".Rbuildignore"), "# preserve R rules\n").unwrap();
            }
            fs::create_dir(root.join("existing directory")).unwrap();
            let before = snapshot(root);
            for args in [
                vec!["yml", "read"],
                vec![
                    "path", "get", "--label", "output", "--target", "final", "--format", "absolute",
                ],
                vec!["version", "get"],
            ] {
                let output = Command::new(env!("CARGO_BIN_EXE_proj"))
                    .args(&args)
                    .arg("--project")
                    .arg(root)
                    .env_remove(proj::PROJECT_ROOT_ENV)
                    .env_remove("PROJR_PROFILE")
                    .env_remove("QUARTO_PROFILE")
                    .output()
                    .unwrap();
                if (configuration == Some("directories: [malformed\n") && args[0] != "version")
                    || (args[0] == "path"
                        && configuration != Some("directories:\n  output:\n    path: _output\n"))
                {
                    assert!(!output.stderr.is_empty());
                } else {
                    assert!(
                        output.status.success(),
                        "{}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    assert!(!output.stdout.is_empty());
                }
                assert_eq!(
                    snapshot(root),
                    before,
                    "query {args:?} modified the project"
                );
            }
        }
    }
}

#[test]
fn library_config_reads_are_nonmutating() {
    let project = tempfile::tempdir().unwrap();
    let root = camino::Utf8Path::from_path(project.path()).unwrap();
    let before = snapshot(project.path());
    for is_dev in [false, true] {
        let config = proj::yml_read_from(root, is_dev).unwrap();
        assert!(config.directories.is_empty());
        assert!(config.get_path(root, "output").is_err());
        assert_eq!(snapshot(project.path()), before);
    }
}

#[test]
fn production_build_still_requests_ignore_synchronization() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::write(
        root.join("DESCRIPTION"),
        "Package: fixture\nVersion: 1.2.3\n",
    )
    .unwrap();
    fs::write(root.join("VERSION"), "v1.2.3\n").unwrap();
    fs::write(root.join("_projr.yml"), "directories:\n  cache:\n    path: _tmp\nconfig:\n  git:\n    use_proj_cred_helper: false\nbuild:\n  scripts: [analysis.py]\n  git: false\n  restrictions:\n    not_behind: false\n").unwrap();
    fs::write(root.join("analysis.py"), "from pathlib import Path\nPath('_tmp').mkdir(exist_ok=True)\nPath('_tmp/production.txt').write_text('done')\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_proj"))
        .args(["build", "--patch", "--description", "fixture", "--project"])
        .arg(root)
        .current_dir(root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join(".gitignore").exists());
    assert!(root.join(".Rbuildignore").exists());
    assert_eq!(
        fs::read_to_string(root.join("_tmp/production.txt")).unwrap(),
        "done"
    );
}

fn project_with_custom_ignores() -> tempfile::TempDir {
    let project = tempfile::tempdir().unwrap();
    let canonical_root = project.path().canonicalize().unwrap();
    let root = camino::Utf8Path::from_path(&canonical_root).unwrap();
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  raw-private:\n    path: private-data\n    ignore: all\n",
    )
    .unwrap();
    fs::write(root.join(".gitignore"), "manual-rule\n").unwrap();
    fs::write(root.join(".Rbuildignore"), "^manual-rule$\n").unwrap();
    let config = proj::yml_read_from(root, false).unwrap();
    proj::update_ignores(root, &config).unwrap();
    project
}

fn init_directories(root: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_proj"))
        .args(["init", "directories", "--project"])
        .arg(root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .output()
        .unwrap()
}

#[test]
fn init_preserves_custom_ignore_rules_on_malformed_or_unreadable_config() {
    for unreadable in [false, true] {
        let project = project_with_custom_ignores();
        let root = project.path();
        let config = root.join("_projr.yml");
        if unreadable {
            fs::remove_file(&config).unwrap();
            fs::create_dir(&config).unwrap(); // A directory cannot be read as a YAML file.
        } else {
            fs::write(&config, "directories: [malformed\n").unwrap();
        }
        let before = snapshot(root);
        let output = init_directories(root);
        assert!(!output.status.success());
        assert!(!output.stderr.is_empty());
        assert_eq!(
            snapshot(root),
            before,
            "failed init replaced custom ignores or created directories"
        );
    }
}

#[cfg(unix)]
#[test]
fn init_preserves_custom_ignores_when_config_permission_is_denied() {
    use std::os::unix::fs::PermissionsExt;
    let project = project_with_custom_ignores();
    let root = project.path();
    let before = snapshot(root);
    let config = root.join("_projr.yml");
    let original = fs::metadata(&config).unwrap().permissions();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o000)).unwrap();
    let output = init_directories(root);
    fs::set_permissions(&config, original).unwrap();
    assert!(!output.status.success());
    assert_eq!(snapshot(root), before);
}

fn inspect_build(root: &Path, args: &[&str], success: bool) -> serde_json::Value {
    let before = snapshot(root);
    let output = Command::new(env!("CARGO_BIN_EXE_proj"))
        .current_dir(root)
        .arg("--project")
        .arg(root)
        .arg("build-plan")
        .args(args)
        .env("PATH", root.join("no-tools"))
        .env("PROJR_PROFILE", "ignored")
        .env("GITHUB_TOKEN", "plan-sentinel")
        .env_remove(proj::RUN_CONTEXT_ENV)
        .output()
        .unwrap();
    assert_eq!(snapshot(root), before);
    assert_eq!(output.status.success(), success, "{args:?}: {output:?}");
    for stream in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains("plan-sentinel"));
    }
    if !success {
        assert!(output.stdout.is_empty());
        return serde_json::Value::Null;
    }
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn build_plan_uses_an_in_memory_starter_without_running_tools_or_creating_state() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::write(root.join(".Rprofile"), "stop('unexpected startup')").unwrap();
    fs::write(root.join(".git"), "invalid Git marker").unwrap();
    fs::write(root.join("fit.py"), "raise SystemExit(1)").unwrap();
    fs::write(root.join("README.Rmd"), "not analysis").unwrap();
    for (args, mode) in [(&[][..], "build"), (&["--dev"][..], "dev")] {
        let plan = inspect_build(root, args, true);
        assert_eq!(
            plan["root"],
            serde_json::json!(root.canonicalize().unwrap())
        );
        assert_eq!(plan["starter"], true);
        assert_eq!(plan["mode"], mode);
        let tools = if mode == "dev" {
            serde_json::json!(["python"])
        } else {
            serde_json::json!(["Rscript", "python"])
        };
        assert_eq!(plan["tools"], tools);
        assert_eq!(plan["steps"], serde_json::json!(["fit.py"]));
        assert_eq!(plan["profiles"], serde_json::json!(["ignored"]));
    }
    fs::remove_file(root.join("README.Rmd")).unwrap();
    fs::write(root.join("renv.lock"), "{}").unwrap();
    fs::write(root.join("_quarto.yml"), "project: {type: website}").unwrap();
    fs::write(root.join("index.qmd"), "native input").unwrap();
    let plan = inspect_build(root, &[], true);
    assert_eq!(plan["steps"], serde_json::json!(["fit.py"]));
    assert_eq!(
        plan["tools"],
        serde_json::json!(["Rscript", "python", "quarto"])
    );
    assert!(
        plan["deferred"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "native_projects")
    );
    inspect_build(root, &["--steps", r#"["index.qmd","index.qmd"]"#], false);
}

#[test]
fn build_plan_lists_required_tools_without_resolving_executables() {
    use serde_json::json;
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::write(
        root.join("_projr.yml"),
        r#"
config: {r: {rscript: plan-sentinel}}
build: {git: true, steps: [fit.R, fit.R], hooks: {post: finish.py}}
dev: {steps: [], hooks: {pre: fit.R}}
"#,
    )
    .unwrap();
    fs::write(root.join("fit.R"), "stop('unexpected run')").unwrap();
    fs::write(root.join("finish.py"), "raise SystemExit(1)").unwrap();
    let report = inspect_build(root, &[], true);
    assert_eq!(report["tools"], json!(["Rscript", "git", "python"]));
    assert!(
        report["deferred"]
            .as_array()
            .unwrap()
            .contains(&json!("tool_availability"))
    );
    assert_eq!(
        inspect_build(root, &["--steps", "[]"], true)["tools"],
        json!(["git", "python"])
    );
    assert_eq!(
        inspect_build(root, &["--dev"], true)["tools"],
        json!(["Rscript"])
    );
}

#[test]
fn build_plan_distinguishes_native_inspection_from_an_empty_selection() {
    use serde_json::json;
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::write(root.join("paper.qmd"), "document").unwrap();
    fs::write(root.join("notes.Rmd"), "document").unwrap();
    assert_eq!(
        inspect_build(root, &["--steps", r#"["notes.Rmd","paper.qmd"]"#], true)["tools"],
        json!(["Rscript", "quarto"])
    );
    fs::write(root.join("_quarto.yml"), "project: {type: website}").unwrap();
    assert_eq!(
        inspect_build(root, &["--steps", "[]"], true)["tools"],
        json!([])
    );
    assert_eq!(
        inspect_build(root, &["--steps", r#"["!paper.qmd"]"#], true)["tools"],
        json!(["quarto"])
    );
    fs::remove_file(root.join("_quarto.yml")).unwrap();
    fs::write(root.join("_bookdown.yml"), "book_filename: book").unwrap();
    assert_eq!(inspect_build(root, &[], true)["tools"], json!(["Rscript"]));
}

#[test]
fn build_plan_preserves_layer_order_repeats_and_mode_specific_hooks() {
    use serde_json::json;
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::create_dir(root.join(".projr")).unwrap();
    fs::write(root.join(".projr/build.lock"), "busy").unwrap();
    fs::write(root.join("VERSION"), "invalid authority").unwrap();
    fs::write(
        root.join("_projr.yml"),
        r#"
profile: {always: common}
config: {r: {rscript: absent}}
parameters: {token: 'https://plan-sentinel@example.invalid/'}
pipelines:
  models: {steps: [fit.py, fit.py], hooks: {both: model.py}}
build: {steps: [], hooks: {pre: pre.py, post: post.py}}
dev: {hooks: {pre: preview.py}}
"#,
    )
    .unwrap();
    fs::write(
        root.join("_projr-fast.yml"),
        "build: {steps: [first.py, {pipeline: models}]}",
    )
    .unwrap();
    fs::write(root.join("_projr-common.yml"), "build: {steps: []}").unwrap();
    fs::write(root.join("_projr-local.yml"), "dev: {steps: []}").unwrap();
    for name in [
        "first",
        "fit",
        "model",
        "pre",
        "post",
        "preview",
        "private@plan-sentinel",
    ] {
        fs::write(root.join(format!("{name}.py")), "raise SystemExit(1)").unwrap();
    }
    let plan = inspect_build(root, &["--profile", "fast"], true);
    assert_eq!(plan["starter"], false);
    assert_eq!(plan["profiles"], json!(["fast", "common"]));
    assert_eq!(plan["steps"], json!(["first.py", "fit.py", "fit.py"]));
    assert_eq!(
        plan["hooks"],
        json!({"pre":["pre.py","model.py"], "post":["post.py","model.py"]})
    );
    let preview = inspect_build(root, &["--dev", "--profile", "fast"], true);
    assert_eq!(preview["steps"], json!([]));
    assert_eq!(preview["hooks"], json!({"pre":["preview.py"],"post":[]}));
    let explicit = inspect_build(root, &["--dev", "--pipeline", "model*"], true);
    assert_eq!(explicit["steps"], json!(["fit.py", "fit.py"]));
    assert_eq!(explicit["hooks"]["pre"], json!(["preview.py", "model.py"]));
    let empty = inspect_build(root, &["--profile", "fast", "--steps", "[]"], true);
    assert_eq!(empty["steps"], json!([]));
    assert_eq!(empty["hooks"]["pre"], json!(["pre.py"]));
    let redacted = inspect_build(root, &["--steps", r#"["private*.py"]"#], true);
    assert_eq!(redacted["steps"], json!([null]));
    inspect_build(root, &["--steps", r#"["missing-plan-sentinel.py"]"#], false);
    inspect_build(root, &["--pipeline", "missing"], false);
    inspect_build(root, &["--profile", ""], false);
    inspect_build(root, &["--steps", "[]", "--pipeline", "models"], false);
    fs::remove_file(root.join("pre.py")).unwrap();
    inspect_build(root, &[], false);
}

#[test]
fn build_plan_rejects_a_legacy_exclusion_that_hides_an_active_hook() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::write(root.join("start.py"), "pass\n").unwrap();
    fs::write(
        root.join("_projr.yml"),
        "build: {scripts: [], hooks: {pre: start.py, post: '!start.py'}}\n",
    )
    .unwrap();
    inspect_build(root, &[], false);
}

#[test]
fn build_plan_matches_an_executed_preview() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::write(root.join("_projr.yml"), "profile: {quarto: draft}\nbuild: {git: false, steps: [analysis.py, analysis.py]}\ndev: {hooks: {pre: start.py, post: end.py}}\n").unwrap();
    fs::write(root.join("_projr-ignored.yml"), "profile: {quarto: null}").unwrap();
    fs::write(root.join("_environment-draft"), "TEST_PLAN_RENDER=draft\n").unwrap();
    for name in ["start.py", "analysis.py", "end.py"] {
        fs::write(
            root.join(name),
            format!("import os\nassert os.environ['TEST_PLAN_RENDER'] == 'draft'\nwith open('events', 'a') as f: f.write('{name}\\n')\n"),
        )
        .unwrap();
    }
    let plan = inspect_build(root, &["--dev"], true);
    assert_eq!(plan["profiles"], serde_json::json!(["ignored"]));
    let output = Command::new(env!("CARGO_BIN_EXE_proj"))
        .current_dir(root)
        .args(["--non-interactive", "build-dev"])
        .env_remove("QUARTO_PROFILE")
        .env_remove("TEST_PLAN_RENDER")
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env("PROJR_PROFILE", "ignored")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let expected: Vec<_> = [
        &plan["hooks"]["pre"],
        &plan["steps"],
        &plan["hooks"]["post"],
    ]
    .into_iter()
    .flat_map(|paths| paths.as_array().unwrap())
    .map(|path| path.as_str().unwrap())
    .collect();
    let events = fs::read_to_string(root.join("events")).unwrap();
    assert_eq!(events.lines().collect::<Vec<_>>(), expected);
}
