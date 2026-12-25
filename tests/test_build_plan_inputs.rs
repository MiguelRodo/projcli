use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn plan(root: &Path, args: &[&str]) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_proj"))
        .current_dir(root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .env_remove("PROJR_CLEAR_OUTPUT")
        .env("PATH", root.join("no-tools"))
        .args(["--machine", "--project"])
        .arg(root)
        .arg("build-plan")
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&result.stdout).contains("private-sentinel"));
    let response: Value = serde_json::from_slice(&result.stdout).unwrap();
    response["result"]["plan"].clone()
}

#[test]
fn raw_mappings_and_fetch_precedence_are_visible_without_opening_the_source() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let config = r#"
directories:
  output: {path: results}
  raw-extra: {path: ../private-sentinel}
  raw-data: {path: data}
  raw-hidden: {path: 'input@private-sentinel'}
build:
  scripts: []
  source:
    cue: if-change
    inspect: file
    archive: {cue: always, version: "1.2"}
remotes:
  local:
    archive:
      path: private-sentinel
      get: {content: {raw-data: output-tables}, cue: never, conflict: local}
"#;
    fs::write(root.join("_projr.yml"), config).unwrap();
    let production = plan(root, &[]);
    assert_eq!(
        production["inputs"],
        json!([
            {"label":"raw-data", "final":"data"},
            {"label":"raw-extra", "final":null},
            {"label":"raw-hidden", "final":null}
        ])
    );
    assert_eq!(
        production["sources"],
        json!([{
            "provider":"local", "title":"archive", "skip":null, "explicit":true,
            "content":[{"label":"raw-data", "from":"output-tables"}],
            "settings":{"cue":"always", "version":"1.2", "inspect":"file",
                        "conflict":"local", "strategy":"sync-diff"}
        }])
    );
    let preview = plan(root, &["--dev"]);
    assert_eq!(preview["inputs"], production["inputs"]);
    assert_eq!(preview["sources"][0]["skip"], "dev");
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    assert_eq!(fs::read_to_string(root.join("_projr.yml")).unwrap(), config);
}

#[test]
fn preview_opt_in_keeps_defaults_redacts_definitions_and_honors_never() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("_projr.yml"),
        r#"
directories:
  raw-z: {path: input}
  raw-a: {path: tables}
dev: {source: true}
build:
  scripts: []
  source: [download, {second: {cue: never}}]
remotes:
  url:
    download: {url: "https://example.invalid/data.csv?signature=private-sentinel"}
  github:
    second: {token: private-sentinel}
"#,
    )
    .unwrap();
    let preview = plan(root, &["--dev"]);
    assert_eq!(preview["blocked"], json!([]));
    assert_eq!(
        preview["sources"][0],
        json!({
            "provider":"url", "title":"download", "skip":null, "explicit":false,
            "content":[{"label":"raw-a","from":null},{"label":"raw-z","from":null}],
            "settings":{"cue":"if-empty","version":"latest","inspect":"manifest",
                        "strategy":"sync-diff","conflict":"error"}
        })
    );
    assert_eq!(preview["sources"][1]["skip"], "never");
    assert_eq!(preview["sources"][1]["content"][0]["from"], "raw-a");
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
}

#[test]
fn only_active_sources_can_conflict_and_local_selection_replaces_the_base() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("_projr.yml"),
        r#"
directories: {raw: {path: input}}
build: {scripts: [], source: [first, second]}
remotes:
  local:
    first: {path: one}
    second: {path: two}
"#,
    )
    .unwrap();
    assert_eq!(plan(root, &[])["blocked"], json!(["source_labels"]));
    assert_eq!(plan(root, &["--dev"])["blocked"], json!([]));
    fs::write(root.join("_projr-local.yml"), "build: {source: second}\n").unwrap();
    let report = plan(root, &[]);
    assert_eq!(report["blocked"], json!([]));
    assert_eq!(report["sources"].as_array().unwrap().len(), 1);
    assert_eq!(report["sources"][0]["title"], "second");
}

#[test]
fn a_producer_without_raw_labels_is_skipped_and_unsafe_names_are_withheld() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let config = r#"
build: {scripts: [], source: 'sample@private-sentinel'}
remotes:
  project:
    'sample@private-sentinel': {path: ../private-sentinel, stage: dev}
"#;
    fs::write(root.join("_projr.yml"), config).unwrap();
    let report = plan(root, &[]);
    assert_eq!(report["inputs"], json!([]));
    assert_eq!(report["sources"][0]["skip"], "empty_project");
    assert!(report["sources"][0]["title"].is_null());
    fs::write(
        root.join("_projr-local.yml"),
        "directories: {'raw@private-sentinel': {path: data}}\n",
    )
    .unwrap();
    let report = plan(root, &[]);
    assert_eq!(report["inputs"], json!([{"label":null, "final":"data"}]));
    assert_eq!(
        report["sources"][0]["content"],
        json!([{"label":null,"from":null}])
    );
}
