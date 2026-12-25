use serde_json::{Value, json};
use std::{fs, path::Path};

const FIRST: &str = "00000000-0000-4000-8000-000000000001";
const SECOND: &str = "00000000-0000-4000-8000-000000000002";

fn plan(root: &Path, dev: bool) -> Value {
    let root = root.canonicalize().unwrap();
    let root = camino::Utf8Path::from_path(&root).unwrap();
    let plan = proj::build_plan::inspect(root, dev, None, None, None).unwrap();
    assert!(!plan.to_string().contains("private-sentinel"));
    plan
}

fn receipt(root: &Path, id: &str, state: &str) {
    let dir = root.join(".projr/pending-publications").join(id);
    fs::create_dir_all(&dir).unwrap();
    let value = json!({
        "format": 1, "id": id, "attempt_id": "private-sentinel", "version": "v1.2.3",
        "git": {"branch":"main", "remote":"private-sentinel", "reference":"main",
                "remote_id":"unused", "commit":"unused"},
        "destinations": [
            {"provider":"local", "targets":1, "state":"done"},
            {"provider":"private-sentinel", "targets":1, "state":state}
        ]
    });
    fs::write(dir.join("publication.json"), value.to_string()).unwrap();
}

#[test]
fn both_plans_reject_obsolete_pipeline_keys_in_the_selected_profile_without_writes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let root = camino::Utf8Path::from_path(&root).unwrap();
    let profile = root.join("_projr-old.yml");
    for (yaml, key) in [
        ("build: {pipeline: false}", "build.pipeline"),
        ("dev: {pipeline: null}", "dev.pipeline"),
        ("pipelines: {p: {scripts: []}}", "pipelines.p.scripts"),
    ] {
        fs::write(&profile, yaml).unwrap();
        for dev in [false, true] {
            let error = proj::build_plan::inspect(root, dev, Some("old"), None, None).unwrap_err();
            assert!(
                error.to_string().contains(&format!("{key} is obsolete")),
                "{error:#}"
            );
            assert_eq!(fs::read_dir(root).unwrap().count(), 1);
            assert_eq!(fs::read_to_string(&profile).unwrap(), yaml);
        }
    }
}

#[test]
fn claim_blocks_both_modes_without_reading_or_removing_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let empty = plan(root, false);
    assert_eq!(empty["build_lock"], false);
    assert_eq!(empty["pending_publications"], json!([]));
    assert!(!root.join(".projr").exists());
    fs::create_dir(root.join(".projr")).unwrap();
    let lock = root.join(".projr/build.lock");
    fs::write(&lock, "private-sentinel").unwrap();
    for dev in [false, true] {
        let result = plan(root, dev);
        assert_eq!(result["build_lock"], true);
        assert_eq!(result["blocked"], json!(["build_lock"]));
        assert_eq!(fs::read_to_string(&lock).unwrap(), "private-sentinel");
    }
}

#[test]
fn only_unfinished_receipts_block_production_and_preview_lists_them() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    receipt(root, SECOND, "done");
    let done = plan(root, false);
    assert_eq!(done["pending_publications"], json!([]));
    assert_eq!(done["blocked"], json!([]));
    receipt(root, SECOND, "started");
    receipt(root, FIRST, "pending");
    let production = plan(root, false);
    assert_eq!(production["pending_publications"], json!([FIRST, SECOND]));
    assert_eq!(production["blocked"], json!(["pending_publications"]));
    let preview = plan(root, true);
    assert_eq!(preview["pending_publications"], json!([FIRST, SECOND]));
    assert_eq!(preview["blocked"], json!([]));
    assert!(!root.join(".projr/build.lock").exists());
}

#[test]
fn broken_receipt_leaves_inventory_unknown_in_both_modes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    receipt(root, FIRST, "pending");
    receipt(root, SECOND, "private-sentinel");
    let production = plan(root, false);
    assert_eq!(production.get("pending_publications"), Some(&Value::Null));
    assert_eq!(production["blocked"], json!(["publication_metadata"]));
    let preview = plan(root, true);
    assert_eq!(preview.get("pending_publications"), Some(&Value::Null));
    assert_eq!(preview["blocked"], json!([]));
}

#[cfg(unix)]
#[test]
fn dangling_claim_is_unknown_and_still_blocks() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join(".projr")).unwrap();
    let lock = root.join(".projr/build.lock");
    std::os::unix::fs::symlink("private-sentinel", &lock).unwrap();
    let result = plan(root, false);
    assert_eq!(result.get("build_lock"), Some(&Value::Null));
    assert_eq!(result["blocked"], json!(["build_lock_metadata"]));
    assert!(lock.is_symlink());
}

#[cfg(unix)]
#[test]
fn linked_receipt_directory_is_unknown_even_when_empty() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let external = tempfile::tempdir().unwrap();
    fs::create_dir(root.join(".projr")).unwrap();
    std::os::unix::fs::symlink(external.path(), root.join(".projr/pending-publications")).unwrap();
    let result = plan(root, false);
    assert_eq!(result.get("pending_publications"), Some(&Value::Null));
    assert_eq!(result["blocked"], json!(["publication_metadata"]));
}
