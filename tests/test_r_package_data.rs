use std::{fs, path::Path, process::Command};

fn command(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_proj"));
    cmd.current_dir(root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .env_remove("PROJR_CLEAR_OUTPUT");
    cmd
}

fn query(root: &Path, target: &str) -> std::process::Output {
    command(root)
        .args([
            "--machine",
            "path",
            "get",
            "--label",
            "output-r-data",
            "--target",
            target,
            "--format",
            "absolute",
            "--project",
        ])
        .arg(root)
        .output()
        .unwrap()
}

fn result_path(output: std::process::Output) -> std::path::PathBuf {
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["result"]["path"]
        .as_str()
        .unwrap()
        .into()
}

#[test]
fn builtin_lookup_never_activates_or_creates_data() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    assert_eq!(result_path(query(&root, "final")), root.join("data"));
    assert_eq!(
        result_path(query(&root, "safe")),
        root.join(".projr/dev/output-r-data")
    );
    fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  cache:\n    path: cache\n",
    )
    .unwrap();
    assert_eq!(
        result_path(query(&root, "safe")),
        root.join(".projr/v1.2.3-4/output-r-data")
    );
    let combined =
        proj::get_combined_yml(Some(""), camino::Utf8Path::from_path(&root).unwrap()).unwrap();
    assert!(combined["directories"].get("output-r-data").is_none());
    assert!(!root.join("cache").exists());
    assert!(!root.join("data").exists());
    assert!(!root.join(".gitignore").exists());
    assert!(!root.join(".Rbuildignore").exists());
}

#[test]
fn normalize_each_legacy_layer_before_merge_and_reject_conflicts_or_redirection() {
    let project = tempfile::tempdir().unwrap();
    let physical = project.path().canonicalize().unwrap();
    let root = camino::Utf8Path::from_path(&physical).unwrap();
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  output-r-data:\n    ignore: git\n",
    )
    .unwrap();
    fs::write(
        root.join("_projr-alpha.yml"),
        "directories:\n  data:\n    path: ./data\n    ignore: rbuild\n",
    )
    .unwrap();
    fs::write(
        root.join("_projr-local.yml"),
        "directories:\n  DATA:\n    ignore: []\n",
    )
    .unwrap();
    let merged = proj::get_combined_yml(Some("alpha"), root).unwrap();
    assert_eq!(merged["directories"].as_object().unwrap().len(), 1);
    assert_eq!(merged["directories"]["output-r-data"]["path"], "data");
    assert_eq!(
        merged["directories"]["output-r-data"]["ignore"],
        serde_json::json!([])
    );
    fs::remove_file(root.join("_projr-local.yml")).unwrap();
    for invalid in [
        "directories:\n  data: {}\n  output-r-data: {}\n",
        "directories:\n  data:\n    path: elsewhere\n",
        "directories:\n  data:\n    path: null\n",
        "directories:\n  output-r-data:\n    path: ../data\n",
    ] {
        fs::write(root.join("_projr-alpha.yml"), invalid).unwrap();
        assert!(
            proj::get_combined_yml(Some("alpha"), root).is_err(),
            "{invalid}"
        );
    }
    fs::remove_file(root.join("_projr-alpha.yml")).unwrap();
    // `_projr.yml` is the only base name, so projr's data label is always the alias.
    fs::write(root.join("_projr.yml"), "directories:\n  data: {}\n").unwrap();
    assert_eq!(
        proj::get_combined_yml(Some(""), root).unwrap()["directories"]["output-r-data"]["path"],
        "data"
    );
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  data-derived:\n    path: data\n",
    )
    .unwrap();
    assert!(!query(project.path(), "final").status.success());
    assert!(!root.join("data").exists());
}

#[test]
fn legacy_remote_content_uses_the_canonical_role() {
    let project = tempfile::tempdir().unwrap();
    let physical = project.path().canonicalize().unwrap();
    let root = camino::Utf8Path::from_path(&physical).unwrap();
    fs::write(root.join("_projr.yml"),"directories:\n  data: {}\nremotes:\n  local:\n    archive:\n      path: archive\n      structure: cas\n      content: [data]\n      inspect: file\n").unwrap();
    let merged = proj::get_combined_yml(Some(""), root).unwrap();
    assert_eq!(
        merged["remotes"]["local"]["archive"]["content"],
        serde_json::json!(["output-r-data"])
    );
    let config: proj::ProjConfig = serde_json::from_value(merged).unwrap();
    assert!(config.validate_and_resolve(root, false).is_ok());
}

#[test]
fn declared_r_data_overlays_staged_files_and_always_preserves_curated_datasets() {
    for declaration in ["undeclared", "canonical", "legacy"] {
        for (mode, stage, fail) in [
            ("build", "none", false),
            ("build", "pre", false),
            ("build", "post", false),
            ("build", "pre", true),
            ("build", "post", true),
            ("build-dev", "pre", false),
            ("build-dev", "post", true),
        ] {
            let project = tempfile::tempdir().unwrap();
            let root = project.path().canonicalize().unwrap();
            fs::create_dir(root.join("cache")).unwrap();
            fs::create_dir(root.join("data")).unwrap();
            fs::write(root.join("data/previous.rda"), b"previous\0package data").unwrap();
            if declaration != "undeclared" && mode == "build" && !fail {
                fs::write(root.join("curated-alias"), b"retained original").unwrap();
                fs::hard_link(root.join("curated-alias"), root.join("data/generated.rda")).unwrap();
            }
            fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
            let role = match declaration {
                "canonical" => "  output-r-data: {}\n",
                "legacy" => "  data:\n    path: data\n",
                _ => "",
            };
            let config = format!(
                "directories:\n  cache:\n    path: cache\n{role}settings:\n  output-clear-stage: {stage}\nbuild:\n  scripts: [analysis.py]\n  git: false\n  restrictions:\n    not_behind: false\n"
            );
            fs::write(root.join("_projr.yml"), config).unwrap();
            let script = format!(
                r#"import json,subprocess
from pathlib import Path
result=json.loads(subprocess.check_output([{binary},'--machine','path','get','--label','output-r-data','--format','absolute'],text=True))
target=Path(result['result']['path'])
target.mkdir(parents=True,exist_ok=True)
(target/'generated.rda').write_bytes(b'generated package data')
raise SystemExit({exit})
"#,
                binary = serde_json::to_string(env!("CARGO_BIN_EXE_proj")).unwrap(),
                exit = if fail { 17 } else { 0 }
            );
            fs::write(root.join("analysis.py"), script).unwrap();
            let output = command(&root)
                .args([mode, "--non-interactive", "--project"])
                .arg(&root)
                .output()
                .unwrap();
            let log = format!(
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                output.status.success(),
                !fail,
                "{declaration} {mode} {stage}: {log}"
            );
            if fail {
                assert!(log.contains("17"), "failure must reach analysis: {log}");
            }
            let promoted = declaration != "undeclared" && mode == "build" && !fail;
            assert_eq!(
                root.join("data/generated.rda").exists(),
                promoted,
                "{declaration} {mode} {stage}: {log}"
            );
            assert_eq!(
                fs::read(root.join("data/previous.rda")).unwrap(),
                b"previous\0package data"
            );
            if promoted {
                assert_eq!(
                    fs::read(root.join("data/generated.rda")).unwrap(),
                    b"generated package data"
                );
                assert_eq!(
                    fs::read(root.join("curated-alias")).unwrap(),
                    b"retained original"
                );
            }
            let version = if mode == "build" {
                "v1.2.4"
            } else {
                "v1.2.3-4"
            };
            assert_eq!(
                fs::read(
                    root.join(".projr")
                        .join(version)
                        .join("output-r-data/generated.rda")
                )
                .unwrap(),
                b"generated package data"
            );
            if fail || mode == "build-dev" {
                assert_eq!(
                    fs::read_to_string(root.join("VERSION")).unwrap(),
                    "v1.2.3-4\n"
                );
            }
        }
    }
}

#[test]
fn package_data_is_visible_by_default_and_explicit_ignore_is_respected() {
    let project = tempfile::tempdir().unwrap();
    let physical = project.path().canonicalize().unwrap();
    let root = camino::Utf8Path::from_path(&physical).unwrap();
    fs::write(
        root.join("DESCRIPTION"),
        "Package: example\nVersion: 1.0.0\n",
    )
    .unwrap();
    for (setting, git, rbuild) in [
        ("{}", false, false),
        ("{ignore: git}", true, false),
        ("{ignore: rbuild}", false, true),
        ("{ignore: all}", true, true),
        ("{ignore: []}", false, false),
    ] {
        fs::write(
            root.join("_projr.yml"),
            format!("directories:\n  data: {setting}\n  output: {{path: results}}\n"),
        )
        .unwrap();
        let combined = proj::get_combined_yml(Some(""), root).unwrap();
        let config: proj::yml::ProjConfig = serde_json::from_value(combined).unwrap();
        let config = config.validate_and_resolve(root, false).unwrap();
        proj::ignore::update_ignores_for(root, &config).unwrap();
        let gitignore = fs::read_to_string(root.join(".gitignore")).unwrap();
        let rignore = fs::read_to_string(root.join(".Rbuildignore")).unwrap();
        assert_eq!(gitignore.lines().any(|line| line == "data/**"), git);
        assert_eq!(rignore.lines().any(|line| line == "^data$"), rbuild);
        assert!(gitignore.lines().any(|line| line == "results/**"));
    }
}

#[cfg(windows)]
#[test]
fn replacing_a_dataset_preserves_the_staged_windows_readonly_attribute() {
    let temp = tempfile::tempdir().unwrap();
    let root = camino::Utf8Path::from_path(temp.path()).unwrap();
    let source = root.join("staged");
    let destination = root.join("released");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&destination).unwrap();
    let staged = source.join("record.rda");
    let installed = destination.join("record.rda");
    fs::write(&staged, b"new").unwrap();
    fs::write(&installed, b"old").unwrap();
    let writable = fs::metadata(&staged).unwrap().permissions();
    let mut readonly = writable.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&staged, readonly).unwrap();
    proj::copy_dir_recursive(&source, &destination).unwrap();
    assert!(fs::metadata(&installed).unwrap().permissions().readonly());
    assert_eq!(fs::read(&installed).unwrap(), b"new");
    fs::set_permissions(&staged, writable.clone()).unwrap();
    fs::set_permissions(&installed, writable).unwrap();
}
