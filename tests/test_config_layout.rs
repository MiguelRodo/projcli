//! projr 0.9 configuration layout: the `profile` key, accepted keys and
//! local-config ignore rules (SATVILab/projr@5f915ef).
use std::{fs, path::Path, process::Command};

fn put(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn proj_command(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proj"));
    command
        .args(["--non-interactive", "--project"])
        .arg(root)
        .args(args)
        .current_dir(root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("RENV_PROFILE")
        .env_remove("RENV_PATHS_RENV")
        .env_remove("RENV_PATHS_LOCKFILE")
        .env_remove("QUARTO_PROFILE")
        .env_remove("TEST_NAMED_ENGINE");
    command
}

fn proj(root: &Path, args: &[&str], projr_profile: Option<&str>) -> std::process::Output {
    let mut command = proj_command(root, args);
    if let Some(profile) = projr_profile {
        command.env("PROJR_PROFILE", profile);
    }
    command.output().unwrap()
}

/// The merged `build.scripts` value selected by `proj yml get`.
fn selected(root: &Path, args: &[&str], projr_profile: Option<&str>) -> serde_json::Value {
    let mut full = vec!["yml", "get"];
    full.extend(args);
    let output = proj(root, &full, projr_profile);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    value["build"]["scripts"].clone()
}

#[cfg(unix)]
#[test]
fn local_configuration_can_link_to_a_regular_file() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(root, "settings.yml", "build:\n  scripts: [local.R]\n");
    std::os::unix::fs::symlink("settings.yml", root.join("_projr-local.yml")).unwrap();
    assert_eq!(selected(root, &[], None), serde_json::json!(["local.R"]));
}

#[test]
fn profile_key_follows_projr_precedence() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr.yml",
        "profile: from-default\nbuild:\n  scripts: [base.R]\n",
    );
    put(
        root,
        "_projr-from-default.yml",
        "build:\n  scripts: [default.R]\n",
    );
    put(
        root,
        "_projr-from-local.yml",
        "build:\n  scripts: [local.R]\n",
    );
    put(root, "_projr-from-env.yml", "build:\n  scripts: [env.R]\n");
    put(root, "_projr-from-cli.yml", "build:\n  scripts: [cli.R]\n");
    assert_eq!(selected(root, &[], None), serde_json::json!(["default.R"]));
    // A local mapping naming only Quarto profiles leaves the default's projr profile.
    put(
        root,
        ".projr/config/local.yml",
        "profile:\n  quarto: print\n",
    );
    assert_eq!(selected(root, &[], None), serde_json::json!(["default.R"]));
    put(
        root,
        ".projr/config/local.yml",
        "profile:\n  projr: [from-local]\n  quarto: [print]\n",
    );
    assert_eq!(selected(root, &[], None), serde_json::json!(["local.R"]));
    assert_eq!(
        selected(root, &[], Some("from-env")),
        serde_json::json!(["env.R"])
    );
    assert_eq!(
        selected(root, &["--profile", "from-cli"], Some("from-env")),
        serde_json::json!(["cli.R"])
    );
}

#[test]
fn named_profiles_can_only_set_quarto_and_renv_in_the_profile_key() {
    for (file, content, message) in [
        (
            "_projr-local.yml",
            r#"profile: {always: ""}"#,
            "profile.projr.always cannot contain empty strings",
        ),
        (
            "_projr.yml",
            r#"profile: {default: [fast, ""]}"#,
            "profile.projr.default cannot contain empty strings",
        ),
        (
            "_projr.yml",
            "profile: {projr: fast, always: batch}",
            "either directly or under profile.projr",
        ),
        (
            "_projr.yml",
            "profile: {projr: {other: fast}}",
            "Unknown profile.projr key",
        ),
        (
            "_projr.yml",
            "profile: {always: [false]}",
            "profile.projr.always must be a string",
        ),
        (
            "_projr.yml",
            "profile: {projr: {default: 1}}",
            "profile.projr.default must be a string",
        ),
        (
            "_projr.yml",
            "profile:\n  renv: [x]\n",
            "profile.renv must be a string",
        ),
        (
            "_projr.yml",
            "profile:\n  other: x\n",
            "Unknown profile key",
        ),
        (
            "_projr.yml",
            "profile: 3\n",
            "profile must be a string or a list of strings",
        ),
        (
            "_projr-local.yml",
            "profile:\n  quarto: [1]\n",
            "profile.quarto must be a string",
        ),
        (
            "_projr-named.yml",
            "profile: other\n",
            "Only the default and local files can select projr profiles. Use profile.quarto or profile.renv in _projr-named.yml.",
        ),
        (
            ".projr/config/named.yml",
            "profile: other\n",
            "Use profile.quarto or profile.renv in named.yml.",
        ),
        (
            "_projr-named.yml",
            "profile: {projr: other, quarto: print}",
            "Only the default and local",
        ),
        (
            "_projr-named.yml",
            "profile: {always: other}",
            "Only the default and local",
        ),
        (
            "_projr-named.yml",
            "profile: {renv: ../test}",
            "Invalid profile.renv",
        ),
        (
            "_projr-named.yml",
            "profile: {quarto: [1]}",
            "profile.quarto must be a string",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        if file != "_projr.yml" {
            put(root, "_projr.yml", "build:\n  scripts: []\n");
        }
        put(root, file, content);
        let utf8 = camino::Utf8Path::from_path(root).unwrap();
        let error = format!(
            "{:#}",
            proj::yml::get_combined_yml(Some("named"), utf8).unwrap_err()
        );
        assert!(error.contains(message), "{file}: {error}");
        assert!(
            !proj(root, &["yml", "get", "--profile", "named"], None)
                .status
                .success()
        );
    }
}

#[test]
fn named_quarto_settings_choose_environment_and_frozen_context_in_layer_order() {
    for (selection, local, expected, marker) in [
        (None, None, "draft,display", "draft"),
        (Some("site,analysis"), None, "print", "print"),
        (Some("default"), None, "shared", "shared"),
        (None, Some("machine"), "machine", "machine"),
        (None, Some("[]"), "", "analysis"),
        (None, Some("null"), "draft,display", "draft"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        put(
            root,
            "_projr.yml",
            "profile: {projr: {default: [analysis, site], always: common}, quarto: base}\nbuild: {git: false, scripts: [record.py]}\n",
        );
        put(
            root,
            "_projr-analysis.yml",
            "profile: {quarto: [draft, display]}\n",
        );
        put(root, ".projr/config/site.yml", "profile: {quarto: print}\n");
        put(
            root,
            ".projr/config/common.yml",
            "profile: {quarto: shared}\n",
        );
        if let Some(local) = local {
            put(
                root,
                "_projr-local.yml",
                &format!("profile: {{quarto: {local}}}\n"),
            );
        }
        for name in [
            "analysis", "draft", "display", "print", "shared", "machine", "base",
        ] {
            put(
                root,
                &format!("_environment-{name}"),
                &format!("TEST_NAMED_ENGINE={name}\n"),
            );
        }
        put(
            root,
            "record.py",
            r#"import os,json
from pathlib import Path
ctx = json.loads(Path(os.environ['PROJ_RUN_CONTEXT']).read_text(encoding='utf-8'))
assert 'QUARTO_PROFILE' not in os.environ
Path('seen').write_text(','.join(ctx['quarto_profiles']) + '/' + os.environ['TEST_NAMED_ENGINE'])
"#,
        );
        let output = proj(root, &["build-dev"], selection);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            fs::read_to_string(root.join("seen")).unwrap(),
            format!("{expected}/{marker}")
        );
    }
}

#[test]
fn targeted_ignore_conflict_stops_first_preview_before_starter_writes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr-local.yml",
        "directories: {output: {path: results, ignore: false, ignore-git: true}}\n",
    );
    let result = proj(root, &["build-dev"], None);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success(), "{stderr}");
    assert!(
        stderr.contains("ignore-git conflicts with ignore"),
        "{stderr}"
    );
    for name in ["_projr.yml", ".gitignore"] {
        assert!(!root.join(name).exists(), "created {name}");
    }
}

#[test]
fn starter_supplies_output_when_the_local_directory_is_null() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr-local.yml",
        "directories: {output: null}\nbuild: {scripts: []}\n",
    );
    let result = proj(root, &["build-dev"], None);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let config = proj(root, &["yml", "get"], None);
    assert!(
        config.status.success(),
        "{}",
        String::from_utf8_lossy(&config.stderr)
    );
    let merged: serde_json::Value = serde_json::from_slice(&config.stdout).unwrap();
    assert_eq!(merged["directories"]["output"]["path"], "_output");
}

fn preview_without_renv(profile: &str, unrelated_file: Option<&str>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr.yml",
        "build: {git: false, scripts: [record.py]}\n",
    );
    put(root, "record.py", "open('seen','w').close()\n");
    if let Some(path) = unrelated_file {
        put(root, path, "unrelated");
    }
    let result = proj_command(root, &["build-dev"])
        .env("RENV_PROFILE", profile)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{unrelated_file:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(root.join("seen").exists());
}

#[test]
fn inherited_renv_name_is_ignored_without_project_markers() {
    preview_without_renv("_work", None);
}

#[test]
fn regular_files_are_not_renv_profile_directories() {
    for path in ["renv", "renv/profiles"] {
        preview_without_renv("paper", Some(path));
    }
}

fn paper_project(root: &Path, extra: &str) {
    put(
        root,
        "_projr.yml",
        &format!("profile: {{renv: paper}}\nbuild: {{git: false, scripts: [record.py]}}\n{extra}"),
    );
    put(root, "renv/profiles/paper/renv.lock", "{}");
    put(
        root,
        "record.py",
        "import os, pathlib\npathlib.Path('seen').write_text(os.environ['RENV_PROFILE'])\n",
    );
}

fn assert_preview_refused(root: &Path, expected: &str) {
    let result = proj(root, &["build-dev"], None);
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success() && error.contains(expected),
        "{error}"
    );
    assert!(!root.join("seen").exists());
}

#[test]
fn preview_rejects_unselected_local_cas_inside_the_renv_profile() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    paper_project(
        root,
        "remotes:\n  local:\n    store: {path: renv/profiles/paper, structure: cas, inspect: file, content: []}\n",
    );
    assert_preview_refused(root, "overlaps selected renv state");
    let directory = root.join("renv/profiles/paper");
    assert!(!directory.join(".projr").exists());
    assert_eq!(
        fs::read_to_string(directory.join("renv.lock")).unwrap(),
        "{}"
    );
}

#[test]
fn production_without_output_rejects_selected_cas_inside_the_renv_profile() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr.yml",
        r#"profile: {renv: paper}
directories: {raw: {path: input}}
remotes:
  local:
    store: {path: renv/profiles/paper, structure: cas, inspect: file, content: [raw]}
build:
  git: false
  output_run: false
  dest: [store]
  scripts: []
  hooks: {pre: [before.py]}
"#,
    );
    put(root, "before.py", "open('hook-ran','w').close()\n");
    put(root, "VERSION", "v1.2.3\n");
    put(root, "input/data.txt", "sample");
    put(root, "renv/profiles/paper/renv.lock", "{}");
    let result = proj(root, &["build", "--patch"], None);
    assert!(!root.join("hook-ran").exists());
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.3\n");
    let profile = root.join("renv/profiles/paper");
    assert_eq!(fs::read_dir(&profile).unwrap().count(), 1);
    assert_eq!(fs::read(profile.join("renv.lock")).unwrap(), b"{}");
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success() && error.contains("overlaps selected renv state"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn standalone_assets_overlapping_renv_fail_before_the_quarto_probe() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr.yml",
        r#"profile: {renv: report_files}
directories: {docs: {path: docs}}
build: {git: false, scripts: [renv/profiles/report.qmd]}
dev: {hooks: {pre: [before.py]}}
"#,
    );
    put(root, "before.py", "open('hook-ran','w').close()\n");
    put(
        root,
        "renv/profiles/report.qmd",
        "---\nformat: html\n---\nReport\n",
    );
    let lock = "renv/profiles/report_files/renv.lock";
    put(root, lock, "{}");
    put(
        root,
        "bin/quarto",
        "#!/bin/sh\n: > \"$PROBE_MARKER\"\nexit 1\n",
    );
    fs::set_permissions(root.join("bin/quarto"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut paths = vec![root.join("bin")];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let result = proj_command(root, &["build-dev"])
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("PROBE_MARKER", root.join("probed"))
        .output()
        .unwrap();
    assert!(!root.join("probed").exists());
    assert!(!root.join("hook-ran").exists());
    assert_eq!(fs::read(root.join(lock)).unwrap(), b"{}");
    assert!(!root.join("renv/profiles/report.html").exists());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success() && error.contains("overlaps selected renv state"),
        "{error}"
    );
}

#[test]
fn selected_renv_profile_rejects_both_path_overrides_before_analysis() {
    for key in ["RENV_PATHS_RENV", "RENV_PATHS_LOCKFILE"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        paper_project(root, "dev: {hooks: {pre: [before.py]}}\n");
        put(root, "before.py", "open('hook-ran','w').close()\n");
        put(root, "_environment", &format!("{key}=redirected\n"));
        assert_preview_refused(root, &format!("profile.renv does not support {key}"));
        assert!(!root.join("hook-ran").exists());
        assert!(!root.join("redirected").exists());
        assert_eq!(
            fs::read(root.join("renv/profiles/paper/renv.lock")).unwrap(),
            b"{}"
        );
    }
}

#[cfg(unix)]
#[test]
fn renv_lock_does_not_hide_linked_activation() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().join("project");
    paper_project(root, "");
    put(temp.path(), "outside.R", "");
    std::os::unix::fs::symlink(temp.path().join("outside.R"), root.join("renv/activate.R"))
        .unwrap();
    assert_preview_refused(root, "symlink");
}

#[test]
fn required_renv_profile_must_come_from_the_environment_before_yaml_selection() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    paper_project(root, "");
    put(root, "_environment.required", "RENV_PROFILE\n");
    assert_preview_refused(root, "Required environment variable is missing");
    put(root, "_environment", "RENV_PROFILE=paper\n");
    let result = proj(root, &["build-dev"], None);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read_to_string(root.join("seen")).unwrap(), "paper");
}

#[test]
fn empty_renv_overrides_allow_a_nonempty_environment_file_profile() {
    for inherited in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        paper_project(root, "");
        put(
            root,
            "_projr.yml",
            "build: {git: false, scripts: [record.py]}\n",
        );
        put(root, "_environment", "RENV_PROFILE=paper\n");
        let mut command = proj_command(root, &["build-dev"]);
        if inherited {
            command.env("RENV_PROFILE", "");
        } else {
            put(root, "_environment.local", "RENV_PROFILE=\n");
        }
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read_to_string(root.join("seen")).unwrap(), "paper");
    }
}

#[test]
fn renv_selection_uses_active_layers_and_the_completed_child_environment() {
    for (profiles, local, overlay, expected) in [
        (None, "null", "", "paper"),
        (Some("common,study"), "null", "", "shared"),
        (Some("analysis"), "null", "", "shared"),
        (None, "' local.v2-3 '", "", "local.v2-3"),
        (None, "local", "RENV_PROFILE=machine", "machine"),
        (None, "default", "RENV_PROFILE=", "default"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        put(
            root,
            "_projr.yml",
            "profile: {projr: {default: [analysis, study], always: common}, renv: base}\nbuild: {git: false, scripts: [record.py]}\n",
        );
        put(root, "_projr-analysis.yml", "profile: {quarto: draft}\n");
        put(
            root,
            ".projr/config/study.yml",
            "profile: {quarto: site, renv: paper}\n",
        );
        put(root, "_projr-common.yml", "profile: {renv: shared}\n");
        put(
            root,
            "_projr-local.yml",
            &format!("profile: {{renv: {local}}}\n"),
        );
        put(root, "_environment", overlay);
        let lock = if expected == "default" {
            "renv.lock".to_owned()
        } else {
            format!("renv/profiles/{expected}/renv.lock")
        };
        put(root, &lock, "{}");
        put(
            root,
            "record.py",
            "import os, pathlib\npathlib.Path('seen').write_text(os.environ['RENV_PROFILE'])\n",
        );
        let result = proj(root, &["build-dev"], profiles);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read_to_string(root.join("seen")).unwrap(), expected);
        assert_eq!(fs::read_to_string(root.join(lock)).unwrap(), "{}");
    }
}

#[test]
fn renv_preflight_preserves_starters_and_refuses_unmanaged_snapshots() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr-study.yml",
        "profile: {renv: paper}\nbuild: {git: false, scripts: [record.py]}\n",
    );
    put(root, "record.py", "open('seen','w').close()\n");
    put(root, "renv/activate.R", "");
    put(root, "renv.lock", "original");
    let failed = |cmd: &str, message: &str| {
        let result = proj(root, &[cmd], Some("study"));
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            !result.status.success() && error.contains(message),
            "{error}"
        );
        for name in ["_projr.yml", ".gitignore", "seen", "VERSION"] {
            assert!(!root.join(name).exists(), "{name}");
        }
        assert_eq!(
            fs::read_to_string(root.join("renv.lock")).unwrap(),
            "original"
        );
    };
    failed("build-dev", "no lockfile");
    fs::create_dir_all(root.join("renv/profiles/paper")).unwrap();
    failed("build", "Named renv snapshots");
    put(root, "VERSION", "v1.2.3\n");
    put(
        root,
        "_projr-local.yml",
        "build: {r: {renv-snapshot: false}}\n",
    );
    let result = proj(root, &["build"], Some("study"));
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(root.join("seen").exists());
    assert!(!root.join("renv/profiles/paper/renv.lock").exists());
}

#[test]
fn named_lock_alone_blocks_default_snapshots_and_overlapping_output() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lock = "renv/profiles/study/renv.lock";
    put(root, lock, "{}");
    put(root, "record.py", "open('seen','w').close()\n");
    put(root, "_environment.local", "RENV_PROFILE=study\n");
    for (mode, error) in [
        ("auto", "Named renv snapshots"),
        ("never", "overlaps selected renv state"),
    ] {
        put(
            root,
            "_projr.yml",
            &format!(
                "directories: {{output: {{path: renv}}}}\nbuild: {{git: false, scripts: [record.py], renv: {mode}}}\n"
            ),
        );
        let result = proj(root, &["build"], None);
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            !result.status.success() && stderr.contains(error),
            "{stderr}"
        );
        assert_eq!(fs::read_to_string(root.join(lock)).unwrap(), "{}");
        assert!(!root.join("seen").exists());
    }
}

#[test]
fn empty_quarto_file_assignment_leaves_an_unset_override_absent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr.yml",
        "profile: named\nbuild: {git: false, scripts: [record.py]}\n",
    );
    put(root, "_projr-named.yml", "profile: {quarto: draft}\n");
    put(
        root,
        "_environment-draft",
        "QUARTO_PROFILE=\nTEST_NAMED_ENGINE=draft\n",
    );
    put(
        root,
        "record.py",
        r#"import json, os
from pathlib import Path
context = json.loads(Path(os.environ['PROJ_RUN_CONTEXT']).read_text())
Path('seen').write_text('/'.join([','.join(context['quarto_profiles']),
    os.getenv('QUARTO_PROFILE', '-'), os.environ['TEST_NAMED_ENGINE']]))
"#,
    );
    let output = proj(root, &["build-dev"], None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join("seen")).unwrap(),
        "draft/-/draft"
    );
}

#[test]
fn build_freezes_the_configured_quarto_profile_in_the_run_context() {
    let script = r#"import json, os
from pathlib import Path
context = json.loads(Path(os.environ['PROJ_RUN_CONTEXT']).read_text())
Path('seen').write_text('/'.join([','.join(context['quarto_profiles']),
    os.getenv('QUARTO_PROFILE', '-'), os.environ['TEST_QUARTO_MARKER']]))
"#;
    // Configured names, inherited override, file defining publication, context/variable/marker.
    for (yaml, inherited, file, expected) in [
        ("[print, web]", None, None, "print,web/-/print"),
        ("[print, web]", Some("native"), None, "/native/native"),
        ("draft", Some(""), None, "draft//draft"),
        ("draft", Some(" "), None, "/ /named"),
        (
            "draft",
            None,
            Some("_environment.local"),
            "/publication/publication",
        ),
        (
            "draft",
            Some(""),
            Some("_environment.local"),
            "/publication/publication",
        ),
        ("draft", Some(" "), Some("_environment.local"), "/ /named"),
        ("draft", None, Some("_environment"), "/publication/draft"),
        (
            "draft",
            Some(""),
            Some("_environment"),
            "/publication/draft",
        ),
        ("local", None, None, "local/-/local"),
        ("local", Some("local"), None, "/local/local"),
        (
            "draft",
            Some("default"),
            Some("_environment.local"),
            "/default/default",
        ),
        (
            "draft",
            Some("required, local"),
            None,
            "/required, local/local",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        put(
            root,
            "_projr.yml",
            "profile: named\ndirectories:\n  cache:\n    path: _tmp\nbuild:\n  scripts: [record.py]\n  git: false\n",
        );
        put(
            root,
            "_projr-named.yml",
            &format!("profile: {{quarto: {yaml}}}\n"),
        );
        if let Some(file) = file {
            put(root, file, "QUARTO_PROFILE=publication\n");
        }
        for name in [
            "print",
            "native",
            "named",
            "draft",
            "publication",
            "local",
            "default",
            "required",
        ] {
            put(
                root,
                &format!("_environment-{name}"),
                &format!("TEST_QUARTO_MARKER={name}\n"),
            );
        }
        put(root, "record.py", script);
        let mut command = Command::new(env!("CARGO_BIN_EXE_proj"));
        command
            .args(["--non-interactive", "--project"])
            .arg(root)
            .arg("build-dev")
            .current_dir(root)
            .env_remove(proj::PROJECT_ROOT_ENV)
            .env_remove(proj::RUN_CONTEXT_ENV)
            .env_remove("PROJR_PROFILE")
            .env_remove("TEST_QUARTO_MARKER")
            .env_remove("QUARTO_PROFILE");
        if let Some(value) = inherited {
            command.env("QUARTO_PROFILE", value);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(root.join("seen")).unwrap(), expected);
    }
}

#[test]
fn accepted_projr_keys_do_not_block_builds() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr.yml",
        "settings:\n  hash-engine: legacy\ndirectories:\n  cache:\n    path: _tmp\nbuild:\n  scripts: []\n  cite: {cff: false}\n  package: true\n  git:\n    commit: false\n    add-untracked: false\n",
    );
    let output = proj(root, &["build-dev"], None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = proj(root, &["yml", "get", "--check"], None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    // projr's original spelling is normalised into settings.hashing.approach.
    assert_eq!(
        value["settings"],
        serde_json::json!({"hashing": {"approach": "legacy"}})
    );
    put(
        root,
        "_projr.yml",
        "settings:\n  hashing:\n    approach: rust\n",
    );
    assert!(
        !proj(root, &["yml", "get", "--check"], None)
            .status
            .success()
    );
}

#[test]
fn managed_block_ignores_projr_state_and_local_configs_by_profile() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        ".projr/config/default.yml",
        "directories:\n  cache:\n    path: _tmp\nbuild:\n  git: false\n",
    );
    put(root, ".projr/config/local.yml", "build:\n  scripts: []\n");
    put(
        root,
        "_projr/config/_projr-local.yml",
        "dev:\n  scripts: []\n",
    );
    put(
        root,
        ".projr/config/analysis.yml",
        "build:\n  scripts: []\n",
    );
    fs::create_dir(root.join(".quarto")).unwrap();
    let output = proj(root, &["init", "directories"], None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let gitignore = fs::read_to_string(root.join(".gitignore")).unwrap();
    for rule in [
        "/.projr/manifests/.versions.lock",
        "/.projr/logs/**",
        "/.projr/source/**",
        ".projr/config/local.yml",
        "_projr/config/_projr-local.yml",
        ".quarto/**",
    ] {
        assert!(
            gitignore.lines().any(|line| line == rule),
            "missing {rule}:\n{gitignore}"
        );
    }
    assert!(!gitignore.contains("analysis.yml"), "{gitignore}");
    assert!(
        !gitignore.contains(".projr/config/default.yml"),
        "{gitignore}"
    );
    // Real Git agrees, when available.
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
    };
    if git(&["init", "-q"]).is_ok_and(|output| output.status.success()) {
        let ignored = git(&["check-ignore", "-q", ".projr/config/local.yml"]).unwrap();
        assert!(ignored.status.success());
        let tracked = git(&["check-ignore", "-q", ".projr/config/default.yml"]).unwrap();
        assert!(!tracked.status.success());
    }
}

fn isolated_vcs(root: &Path, args: &[&str]) -> Option<std::process::Output> {
    Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .ok()
        .filter(|output| output.status.success())
}

#[test]
fn starter_disables_push_without_an_upstream_and_keeps_defaults_with_one() {
    const STARTER: &str = "directories:\n  raw-data:\n    path: _raw_data\n  cache:\n    path: _tmp\n  output:\n    path: _output\n  docs:\n    path: docs\n";
    for upstream in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        if isolated_vcs(root, &["init", "-q", "-b", "main"]).is_none() {
            return; // No Git available: the no-repository branch is covered elsewhere.
        }
        if upstream {
            isolated_vcs(root, &["config", "branch.main.remote", "origin"]).unwrap();
            isolated_vcs(root, &["config", "branch.main.merge", "refs/heads/main"]).unwrap();
        }
        put(root, "_projr-local.yml", "build:\n  scripts: []\n");
        let output = Command::new(env!("CARGO_BIN_EXE_proj"))
            .args(["--non-interactive", "--project"])
            .arg(root)
            .arg("build-dev")
            .current_dir(root)
            .env_remove(proj::PROJECT_ROOT_ENV)
            .env_remove(proj::RUN_CONTEXT_ENV)
            .env_remove("PROJR_PROFILE")
            .env_remove("QUARTO_PROFILE")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let expected = if upstream {
            STARTER.to_owned()
        } else {
            format!("{STARTER}build:\n  git:\n    push: false\n")
        };
        assert_eq!(
            fs::read_to_string(root.join("_projr.yml")).unwrap(),
            expected
        );
    }
}

#[test]
fn legacy_config_directory_is_protected_from_managed_outputs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr.yml",
        "directories:\n  cache:\n    path: _tmp\n  output:\n    path: _projr\nbuild:\n  scripts: []\n  git: false\n",
    );
    put(root, "_projr/config/local.yml", "dev:\n  scripts: []\n");
    let output = proj(root, &["build", "--patch"], None);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("protected project metadata"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join("_projr/config/local.yml")).unwrap(),
        "dev:\n  scripts: []\n"
    );
}

#[test]
fn hash_engine_fills_a_null_hashing_block() {
    let temp = tempfile::tempdir().unwrap();
    let root = camino::Utf8Path::from_path(temp.path()).unwrap();
    put(
        root.as_std_path(),
        "_projr.yml",
        "settings:\n  hash-engine: legacy\n  hashing: ~\n",
    );
    let merged = proj::yml::get_combined_yml(Some(""), root).unwrap();
    assert_eq!(
        merged["settings"],
        serde_json::json!({"hashing": {"approach": "legacy"}})
    );
}

fn first_preview(root: &Path) -> std::process::Output {
    put(root, "_projr-local.yml", "build:\n  scripts: []\n");
    proj(root, &["build-dev"], None)
}

#[test]
fn starter_seeding_keeps_user_lines_and_existing_blocks() {
    // Existing .gitignore without a block: missing defaults, then the empty block,
    // then the user's lines (so a later exception still wins).
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        ".gitignore",
        "\u{feff}.DS_Store\r\n# note  \n!keep.txt",
    );
    let output = first_preview(root);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let gitignore = fs::read_to_string(root.join(".gitignore")).unwrap();
    assert_eq!(
        gitignore
            .lines()
            .filter(|line| *line == ".DS_Store")
            .count(),
        1
    );
    assert!(
        gitignore.starts_with("\u{feff}.vdoc.*\r\n")
            && gitignore.ends_with("# End of projr section\r\n.DS_Store\r\n# note  \n!keep.txt"),
        "{gitignore}"
    );
    assert!(!root.join(".Rbuildignore").exists());

    // An existing managed block is left byte-identical; a package gets .Rbuildignore.
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let existing = "# Start of projr section: kept\n/custom/**\n# End of projr section\n";
    put(root, ".gitignore", existing);
    put(root, "DESCRIPTION", "Package: demo\nVersion: 0.0.1\n");
    let output = first_preview(root);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join(".gitignore")).unwrap(),
        existing
    );
    let rbuild = fs::read_to_string(root.join(".Rbuildignore")).unwrap();
    assert!(
        rbuild.lines().any(|line| line == r"^_projr-local\.yml$"),
        "{rbuild}"
    );
}

#[test]
fn malformed_ignore_markers_fail_before_the_starter_is_written() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let broken = "# End of projr section\n# Start of projr section\n";
    put(root, ".gitignore", broken);
    let output = first_preview(root);
    assert!(!output.status.success());
    assert!(!root.join("_projr.yml").exists());
    assert_eq!(fs::read_to_string(root.join(".gitignore")).unwrap(), broken);
}

#[test]
fn init_directories_from_a_subfolder_targets_the_configured_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        ".projr/config/default.yml",
        "directories:\n  output:\n    path: _results\n",
    );
    let nested = root.join("analysis");
    fs::create_dir(&nested).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_proj"))
        .args(["--non-interactive", "init", "directories"])
        .current_dir(&nested)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join("_results").is_dir());
    assert!(!nested.join("_projr.yml").exists() && !root.join("_projr.yml").exists());
}

#[test]
fn general_init_writes_the_starter_once_and_never_overwrites_a_base() {
    const STARTER: &str = "directories:\n  raw-data:\n    path: _raw_data\n  cache:\n    path: _tmp\n  output:\n    path: _output\n  docs:\n    path: docs\n";
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let output = proj(root, &["init"], None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join("_projr.yml")).unwrap(),
        STARTER
    );
    let gitignore = fs::read_to_string(root.join(".gitignore")).unwrap();
    assert!(
        gitignore.lines().any(|line| line == "_projr-local.yml"),
        "{gitignore}"
    );

    // An existing base, here in .projr/config/, is kept and no root file appears.
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let base = "directories:\n  output:\n    path: _results\n";
    put(root, ".projr/config/default.yml", base);
    let output = proj(root, &["init"], None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!root.join("_projr.yml").exists());
    assert_eq!(
        fs::read_to_string(root.join(".projr/config/default.yml")).unwrap(),
        base
    );
}

#[test]
fn always_profiles_follow_the_selection_and_local_fields_override_independently() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr.yml",
        "profile: {projr: {default: fast, always: [remote, shared]}}\nbuild: {scripts: [base.R]}\n",
    );
    for name in ["fast", "remote", "shared", "batch"] {
        put(
            root,
            &format!(".projr/config/{name}.yml"),
            &format!("build: {{scripts: [{name}.R]}}\n"),
        );
    }
    for (local, env, expected) in [
        ("{}", None, "fast"),
        ("{}", Some(""), "fast"),
        ("{}", Some(" "), "remote"),
        ("{}", Some("default"), "remote"),
        ("{}", Some("shared,batch"), "shared"),
        ("{default: []}", None, "remote"),
        ("{default: batch}", None, "batch"),
        ("{always: []}", None, "fast"),
        ("{always: []}", Some("default"), "base"),
        ("{always: batch, default: null}", None, "fast"),
        ("{always: batch}", Some("default"), "batch"),
        ("{projr: []}", None, "remote"),
        ("{projr: {default: []}}", None, "remote"),
        ("{projr: {always: []}}", Some("default"), "base"),
    ] {
        put(root, "_projr-local.yml", &format!("profile: {local}\n"));
        assert_eq!(
            selected(root, &["--check"], env),
            serde_json::json!([format!("{expected}.R")]),
            "{local} {env:?}"
        );
    }
    put(root, "_projr-local.yml", "profile: batch\n");
    put(
        root,
        ".projr/config/remote.yml",
        "profile: {always: remote}\n",
    );
    assert!(!proj(root, &["yml", "get"], None).status.success());
}

#[test]
fn build_and_child_queries_keep_the_ordered_selection_after_a_config_change() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr.yml",
        "profile: {default: fast, always: [remote, shared]}\ndirectories: {cache: {path: cache}}\nbuild: {git: false, scripts: [record.py]}\n",
    );
    put(root, "_projr-remote.yml", "parameters: {seen: remote}\n");
    put(root, "_projr-late.yml", "parameters: {late: true}\n");
    put(
        root,
        "record.py",
        &format!(
            r#"import json, os, subprocess
from pathlib import Path
assert os.environ['PROJR_PROFILE'] == 'shared,batch,remote'
Path('_projr.yml').write_text('profile: {{always: late}}\n')
for args in [[], ['--profile', 'default']]:
    config = json.loads(subprocess.check_output([{}, 'yml', 'get', *args]))
    assert config['parameters'] == {{'seen': 'remote'}}, config
"#,
            serde_json::to_string(env!("CARGO_BIN_EXE_proj")).unwrap()
        ),
    );
    let output = proj(
        root,
        &["build-dev", "--profile", "shared,batch"],
        Some("other"),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn required_is_a_yaml_profile_but_never_an_environment_overlay() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "_projr.yml",
        "profile: {always: required}\nbuild: {git: false, scripts: [wrong.py]}\n",
    );
    put(
        root,
        "_projr-required.yml",
        "build: {scripts: [check.py]}\n",
    );
    put(
        root,
        "_environment-required",
        "PROJCLI_UNEXPECTED_LAYER=yes\n",
    );
    put(
        root,
        "check.py",
        "import os\nassert 'PROJCLI_UNEXPECTED_LAYER' not in os.environ\n",
    );
    let output = proj(root, &["build-dev"], None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn empty_profile_argument_stops_both_build_modes_before_analysis() {
    for mode in ["build-dev", "build"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        put(
            root,
            "_projr.yml",
            "profile: {default: fast, always: shared}\nbuild: {git: false, scripts: [record.py]}\n",
        );
        put(root, "record.py", "open('ran', 'w').close()\n");
        let output = proj(root, &[mode, "--profile", ""], None);
        assert!(!root.join("ran").exists(), "{mode}");
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("profile must not be empty"),
            "{mode}: {error}"
        );
    }
}
