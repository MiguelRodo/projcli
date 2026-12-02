//! Compare the recorded manifest of a real production build to another checkout.
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_proj"))
        .current_dir(root)
        .env_remove("PROJR_PROFILE")
        .env_remove(proj::RUN_CONTEXT_ENV)
        .args(["--project", ".", "--non-interactive"])
        .args(args)
        .output()
        .unwrap()
}

fn success(out: Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn compare(root: &Path, baseline: &Path) -> Output {
    run(
        root,
        &[
            "--machine",
            "reproduce",
            "compare",
            "--baseline",
            baseline.to_str().unwrap(),
            "--version",
            "1.2.4",
        ],
    )
}

const CONFIG: &str = "directories:\n  raw: {path: input}\n  output: {path: results}\n  docs: {path: site}\nbuild:\n  scripts: []\n  git: false\n";

#[test]
fn two_checkouts_compare_release_file_bytes_and_label_presence() {
    let baseline = tempfile::tempdir().unwrap();
    let current = tempfile::tempdir().unwrap();
    for root in [baseline.path(), current.path()] {
        fs::write(root.join("_projr.yml"), CONFIG).unwrap();
        fs::write(root.join("VERSION"), "1.2.3\n").unwrap();
        fs::create_dir(root.join("input")).unwrap();
        fs::create_dir(root.join("site")).unwrap();
        fs::create_dir_all(root.join("results/sub")).unwrap();
        for file in ["a", "b", "sub/c"] {
            fs::write(root.join("results").join(file), file).unwrap();
        }
    }
    success(run(baseline.path(), &["--machine", "build", "--patch"]));
    // Only the recorded manifest supplies the baseline, even after those files disappear.
    fs::remove_dir_all(baseline.path().join("results")).unwrap();
    fs::write(current.path().join("input/post-build"), "ignored").unwrap();
    let out = success(compare(current.path(), baseline.path()));
    let report = &out["result"]["comparison"];
    assert_eq!(report["exact"], true);
    assert_eq!(report["version"], "v1.2.4");
    assert_eq!(report["directories"][0]["label"], "docs");
    assert_eq!(report["directories"][0]["identical"], 0);
    assert_eq!(report["directories"][1]["identical"], 3);

    fs::write(current.path().join("results/b"), "new").unwrap();
    fs::remove_file(current.path().join("results/sub/c")).unwrap();
    fs::write(current.path().join("results/sub/d"), "new").unwrap();
    fs::write(
        current.path().join("_projr.yml"),
        CONFIG.replace("  docs: {path: site}", "  docs-extra: {path: site}"),
    )
    .unwrap();
    let out = success(compare(current.path(), baseline.path()));
    let report = &out["result"]["comparison"];
    assert_eq!(report["exact"], false);
    assert_eq!(report["directories"][0]["status"], "missing_directory");
    assert_eq!(report["directories"][1]["status"], "extra_directory");
    assert_eq!(
        report["directories"][2],
        json!({"label":"output","status":"compared","exact":false,"identical":1,"changed":1,"missing":1,"extra":1})
    );
    assert_eq!(
        report["files"],
        json!([
            {"label":"output","path":"a","status":"identical"},
            {"label":"output","path":"b","status":"changed"},
            {"label":"output","path":"sub/c","status":"missing"},
            {"label":"output","path":"sub/d","status":"extra"}
        ])
    );
    assert!(!current.path().join(".projr").exists());
    assert_eq!(
        fs::read(current.path().join("VERSION")).unwrap(),
        b"1.2.3\n"
    );

    let snapshot = fs::read_dir(baseline.path().join(".projr/manifests/output"))
        .unwrap()
        .flatten()
        .find(|entry| entry.file_name().to_string_lossy().starts_with("files-"))
        .unwrap()
        .path();
    fs::write(&snapshot, "corrupt").unwrap();
    assert!(!compare(current.path(), baseline.path()).status.success());
    fs::remove_file(&snapshot).unwrap();
    let out = success(compare(current.path(), baseline.path()));
    assert_eq!(
        out["result"]["comparison"]["directories"][2],
        json!({"label":"output","status":"unrecorded","exact":false})
    );
}

#[test]
fn legacy_file_rows_and_recorded_directories_take_precedence_over_edited_baseline_config() {
    let baseline = tempfile::tempdir().unwrap();
    let current = tempfile::tempdir().unwrap();
    fs::create_dir(baseline.path().join(".projr")).unwrap();
    fs::write(baseline.path().join(".projr/BUILDLOG.md"),"## v1.2.4: release\n\n**`projr` config**\n\n```yaml\ndirectories:\n  docs: {path: site}\n  output-disabled: {path: data, hash: false}\n```\n").unwrap();
    fs::write(
        baseline.path().join("_projr.yml"),
        "directories: {output-incorrect: {path: old}}\n",
    )
    .unwrap();
    fs::write(
        baseline.path().join("manifest.csv"),
        "label,fn,version,hash\ndocs,,v1.2.4,\n",
    )
    .unwrap();
    fs::write(
        current.path().join("_projr.yml"),
        "directories: {docs: {path: site}}\n",
    )
    .unwrap();
    fs::create_dir(current.path().join("site")).unwrap();
    let report = &success(compare(current.path(), baseline.path()))["result"]["comparison"];
    assert_eq!(report["directories"].as_array().unwrap().len(), 2);
    assert_eq!(report["directories"][0]["exact"], true);
    assert_eq!(report["directories"][1]["status"], "unrecorded");
    assert_eq!(report["exact"], false);
    fs::write(
        current.path().join("_projr.yml"),
        "directories: {docs: {path: ../outside}}\n",
    )
    .unwrap();
    let out = compare(current.path(), baseline.path());
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("inside the checkout"));
}

#[test]
fn empty_label_set_is_inexact() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("_projr.yml"), "directories: {}\n").unwrap();
    let report = &success(compare(temp.path(), temp.path()))["result"]["comparison"];
    assert_eq!(report["exact"], false);
    assert_eq!(report["directories"], json!([]));
}
