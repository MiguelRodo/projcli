use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proj"));
    command
        .current_dir(root)
        .args(["--non-interactive", "--project"])
        .arg(root);
    for key in [
        proj::PROJECT_ROOT_ENV,
        proj::RUN_CONTEXT_ENV,
        "PROJR_PROFILE",
        "QUARTO_PROFILE",
        "PROJR_CLEAR_OUTPUT",
    ] {
        command.env_remove(key);
    }
    command
}

fn plan(root: &Path, args: &[&str]) -> Value {
    let result = command(root)
        .arg("build-plan")
        .args(args)
        .env("PATH", root.join("no-tools"))
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&result.stdout).contains("private-sentinel"));
    serde_json::from_slice(&result.stdout).unwrap()
}

fn plan_without_docs(name: &str, contents: &str, selection: &str) -> Value {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let config =
        format!("directories: {{cache: {{path: scratch}}}}\nbuild:\n  git: false\n{selection}");
    fs::write(root.join("_projr.yml"), &config).unwrap();
    fs::write(root.join(name), contents).unwrap();

    let report = plan(root, &[]);
    assert_eq!(fs::read_dir(root).unwrap().count(), 2);
    assert_eq!(fs::read_to_string(root.join("_projr.yml")).unwrap(), config);
    assert_eq!(fs::read_to_string(root.join(name)).unwrap(), contents);
    report
}

#[test]
fn automatic_quarto_plan_reports_missing_docs() {
    let report = plan_without_docs("_quarto.yml", "project: {type: default}\n", "");
    assert_eq!(report["steps"], json!([]));
    assert_eq!(report["blocked"], json!(["missing_docs"]));
}

#[test]
fn standalone_rmd_plan_reports_missing_docs() {
    let report = plan_without_docs("paper.Rmd", "# Paper\n", "  steps: [paper.Rmd]\n");
    assert_eq!(report["steps"], json!(["paper.Rmd"]));
    assert_eq!(report["blocked"], json!(["missing_docs"]));
}

#[test]
fn empty_steps_skip_quarto_without_requiring_docs() {
    let report = plan_without_docs("_quarto.yml", "project: {type: default}\n", "  steps: []\n");
    assert_eq!(report["steps"], json!([]));
    assert_eq!(report["blocked"], json!([]));
}

#[test]
fn absent_authority_uses_the_build_seed_and_preview_dev_directory_without_writes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for (args, proposed, staging) in [
        (&[][..], "v0.0.2", ".projr/v0.0.2"),
        (&["--dev"][..], "v0.0.1.1", ".projr/dev"),
    ] {
        let value = plan(root, args);
        assert_eq!(value["blocked"], json!([]));
        assert!(value["current"].is_null());
        assert_eq!(value["proposed"], proposed);
        assert_eq!(value["staging"], staging);
        assert_eq!(value["directories"][0]["final"], "docs");
        assert_eq!(value["directories"][1]["final"], "_output");
        assert_eq!(value["clear_output"], "none");
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }
    fs::write(root.join("DESCRIPTION"), "Version: 1.2.3\n").unwrap();
    assert_eq!(plan(root, &["--dev"])["staging"], ".projr/v1.2.3-1");
    fs::write(root.join("VERSION"), "v3.4.5-6").unwrap();
    for (flag, expected) in [
        ("--major", "v4.0.0"),
        ("--minor", "v3.5.0"),
        ("--patch", "v3.4.6"),
    ] {
        let report = plan(root, &[flag]);
        assert_eq!(report["current"], "v3.4.5.6");
        assert_eq!(report["proposed"], expected);
        assert!(
            !command(root)
                .args(["build-plan", "--dev", flag])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    assert!(
        !command(root)
            .args(["build-plan", "--major", "--minor"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn invalid_or_unreadable_authority_keeps_selection_without_fallback_or_staging() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("DESCRIPTION"), "Version: 1.2.3\n").unwrap();
    fs::write(root.join("analysis.py"), "raise SystemExit(1)").unwrap();
    fs::write(root.join("VERSION"), "private-sentinel").unwrap();
    for args in [&[][..], &["--dev"][..]] {
        let value = plan(root, args);
        assert_eq!(value["blocked"], json!(["version_metadata"]));
        assert_eq!(value["steps"], json!(["analysis.py"]));
        for field in ["current", "proposed", "staging"] {
            assert!(value[field].is_null());
        }
        assert!(value["directories"][1]["staging"].is_null());
        assert!(!root.join(".projr").exists());
        if args.is_empty() {
            fs::remove_file(root.join("VERSION")).unwrap();
            fs::create_dir(root.join("VERSION")).unwrap();
        }
    }
}

#[test]
fn machine_plan_reports_blockers_without_echoing_values() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("VERSION"), "1.2.4294967295").unwrap();
    let output = command(root)
        .args(["--machine", "build-plan"])
        .env("PROJR_CLEAR_OUTPUT", "private-sentinel")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-sentinel"));
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    let report = &response["result"]["plan"];
    assert_eq!(
        report["blocked"],
        json!(["version_overflow", "clear_policy"])
    );
    assert_eq!(report["current"], "v1.2.4294967295");
    assert!(report["staging"].is_null());
    assert!(report["clear_output"].is_null());
}

#[test]
fn effective_clear_excludes_empty_analysis_disabled_output_and_curated_data() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("_projr.yml"), "directories:\n  output: {path: published}\n  output-r-data: {}\n  output-extra: {path: 'private@private-sentinel'}\nbuild: {clear-output: pre}\n").unwrap();
    fs::write(root.join("_environment"), "PROJR_CLEAR_OUTPUT=post\n").unwrap();
    assert_eq!(plan(root, &[])["clear_output"], "none");
    fs::write(root.join("_quarto.yml"), "project: {type: website}").unwrap();
    let report = plan(root, &[]);
    assert_eq!(report["clear_output"], "post");
    assert!(report["directories"][1]["final"].is_null());
    assert_eq!(report["directories"][2]["final"], "data");
    assert_eq!(report["directories"][2]["clear_output"], "none");
    assert_eq!(plan(root, &["--steps", "[]"])["clear_output"], "none");
    assert!(plan(root, &["--steps", r#"["!excluded.qmd"]"#])["clear_output"].is_null());
    fs::write(
        root.join("_projr-local.yml"),
        "build: {output_run: false}\n",
    )
    .unwrap();
    assert_eq!(plan(root, &[])["clear_output"], "none");
}

#[test]
fn proposed_version_and_redirected_paths_match_separate_python_builds() {
    for (args, mode, stage, clear) in [
        (&["--minor"][..], "build", "v1.3.0", "pre"),
        (&["--dev"][..], "build-dev", "v1.2.3-4", "none"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("VERSION"), "v1.2.3-4").unwrap();
        fs::write(root.join("_projr.yml"), "directories:\n  cache-fast: {path: scratch, projr: true}\n  output: {path: published}\nsettings: {output-clear-stage: pre}\nbuild: {git: false, steps: [analysis.py]}\n").unwrap();
        fs::write(root.join("_environment"), "PROJR_CLEAR_OUTPUT=post\n").unwrap();
        fs::create_dir(root.join("published")).unwrap();
        fs::write(root.join("published/old"), "previous").unwrap();
        let exe = serde_json::to_string(env!("CARGO_BIN_EXE_proj")).unwrap();
        fs::write(root.join("analysis.py"), format!(r#"import json, os, pathlib, subprocess
p = json.loads(subprocess.check_output([{exe}, '--machine', 'path', 'get', '--label', 'output', '--format', 'absolute']))['result']['path']
target = pathlib.Path(p)
target.mkdir(parents=True, exist_ok=True)
(target / 'seen').write_text(os.environ['PROJR_BUILD_VERSION'])
"#)).unwrap();
        let report = plan(root, args);
        assert_eq!(report["staging"], format!("scratch/projr/{stage}"));
        assert_eq!(report["clear_output"], clear);
        assert_eq!(report["directories"][0]["final"], "published");
        assert!(!root.join("scratch").exists());
        assert!(root.join("published/old").exists());
        let mut build = command(root);
        build.arg(mode);
        if mode == "build" {
            build.args(args);
        }
        let output = build.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let staged = root.join(report["directories"][0]["staging"].as_str().unwrap());
        assert_eq!(
            report["proposed"],
            fs::read_to_string(staged.join("seen")).unwrap()
        );
        assert_eq!(root.join("published/old").exists(), mode == "build-dev");
        assert_eq!(root.join("published/seen").exists(), mode == "build");
    }
}
