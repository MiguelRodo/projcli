use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn plan(root: &Path, args: &[&str]) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_proj"))
        .current_dir(root)
        .args(["--non-interactive", "--project"])
        .arg(root)
        .arg("build-plan")
        .args(args)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .env("PATH", root.join("no-tools"))
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&result.stdout).contains("private-sentinel"));
    serde_json::from_slice(&result.stdout).unwrap()
}

#[test]
fn offline_publication_intent_uses_selected_names_only_and_skips_preview() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join(".git"), "invalid Git marker").unwrap();
    fs::write(
        root.join("_projr.yml"),
        r#"
directories: {output: {path: results}}
remotes:
  local:
    reports: {path: ../private-sentinel, structure: latest}
    unused: {path: unused}
    github_pat_private-sentinel: {path: other}
    'https://private-sentinel.invalid': {path: elsewhere}
  github:
    reports: {repo: org/private-sentinel, token: private-sentinel, tag: private-sentinel}
build:
  git: {commit: true, push: true, tag: true}
  dest: ['github:reports', 'local:reports', 'https://private-sentinel.invalid', github_pat_private-sentinel]
"#,
    )
    .unwrap();
    let prod = plan(root, &[]);
    assert_eq!(
        prod["git"],
        json!({"commit": true, "push": true, "tag": true})
    );
    assert_eq!(
        prod["destinations"],
        json!([
            {"provider":"github","title":"reports","structure":"archive"},
            {"provider":"local","title":"reports","structure":"latest"},
            {"provider":"local","title":null,"structure":"archive"},
            {"provider":"local","title":null,"structure":"archive"}
        ])
    );
    for check in ["git", "publication"] {
        assert!(prod["deferred"].as_array().unwrap().contains(&json!(check)));
    }
    let dev = plan(root, &["--dev"]);
    assert_eq!(
        dev["git"],
        json!({"commit": false, "push": false, "tag": false})
    );
    assert_eq!(dev["destinations"], json!([]));
    assert_eq!(fs::read_dir(root).unwrap().count(), 2);
}

#[test]
fn profile_replaces_destination_selection_and_tag_needs_push() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(
        root.join("_projr.yml"),
        r#"
directories: {output: {path: results}}
remotes:
  local:
    reports: {path: out}
    store: {path: store, structure: cas, content: [output], inspect: file}
build:
  git: {commit: true, push: false, tag: true}
  dest: {reports: {content: []}}
"#,
    )
    .unwrap();
    let base = plan(root, &[]);
    assert_eq!(
        base["git"],
        json!({"commit": true, "push": false, "tag": false})
    );
    assert_eq!(
        base["destinations"],
        json!([{"provider":"local","title":"reports","structure":"archive"}])
    );
    fs::write(root.join("_projr-fast.yml"), "build: {dest: store}").unwrap();
    let fast = plan(root, &["--profile", "fast"]);
    assert_eq!(
        fast["destinations"],
        json!([{"provider":"local","title":"store","structure":"cas"}])
    );
    fs::write(
        root.join("_projr-local.yml"),
        "build: {output_run: false, dest: [reports, store]}",
    )
    .unwrap();
    let disabled = plan(root, &[]);
    assert_eq!(disabled["destinations"], fast["destinations"]);
    assert_eq!(disabled["git"], base["git"]);
}
