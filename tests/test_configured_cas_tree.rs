//! Owned temporary CAS build fixtures; no live provider or credential changes.
use camino::Utf8Path;
use proj::cas_tree;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proj"));
    command.current_dir(root);
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if ["GIT_", "GH_", "GITHUB_", "PROJR_", "PROJCLI_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || matches!(name.as_str(), "QUARTO_PROFILE" | "SSH_AUTH_SOCK")
        {
            command.env_remove(key);
        }
    }
    command
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("home/gitconfig"))
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["--machine", "--non-interactive", "--project"])
        .arg(root);
    command
}
fn success(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn collect(root: &Path, path: &Path, rows: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                collect(root, &path, rows);
            } else {
                assert!(kind.is_file());
                rows.insert(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace(std::path::MAIN_SEPARATOR, "/"),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut rows = BTreeMap::new();
    if root.exists() {
        collect(root, root, &mut rows);
    }
    rows
}

fn setup(placement: &str) -> (tempfile::TempDir, PathBuf, Value) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("project");
    for name in ["input/empty", "results/empty", "cache", "home"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    for name in ["input", "results"] {
        fs::write(root.join(name).join("value.txt"), b"shared content\n").unwrap();
        fs::write(root.join(name).join("zero"), b"").unwrap();
    }
    fs::write(root.join("cache/private"), b"never uploaded").unwrap();
    fs::write(root.join("VERSION"), b"v1.2.3\n").unwrap();
    let config = json!({"directories":{"raw":{"path":"input"},"output":{"path":"results"},
        "cache":{"path":"cache","safe":true,"hash":true}},
        "remotes":{"local":{"snapshots":{"path":"../store","structure":"cas","manifest":placement}}},
        "build":{"scripts":[],"git":false,"dest":{"snapshots":{}}}});
    save(&root, &config);
    (temp, root, config)
}
fn save(root: &Path, config: &Value) {
    fs::write(
        root.join("_projr.yml"),
        serde_json::to_vec_pretty(config).unwrap(),
    )
    .unwrap();
}
fn metadata(root: &Path) -> PathBuf {
    let mut hash = blake3::Hasher::new_derive_key("projcli.remote-name.v1");
    hash.update(b"SNAPSHOTS");
    let id = hash.finalize().to_hex().to_string();
    root.join(".projr/remotes").join(&id[..2]).join(&id[2..])
}
fn ids(base: &Path, namespace: &str) -> Vec<String> {
    files(&base.join(namespace))
        .keys()
        .map(|path| {
            let parts: Vec<_> = path.split('/').collect();
            assert_eq!(parts.len(), 2);
            assert_eq!(parts[0].len(), 2);
            let rest = parts[1].strip_suffix(".json").unwrap();
            assert_eq!(rest.len(), 62);
            format!("{}{}", parts[0], rest)
        })
        .collect()
}
fn upath(path: &Path) -> &Utf8Path {
    Utf8Path::from_path(path).unwrap()
}
#[test]
fn occupied_tree_cas_destination_preserves_the_other_writers_claim_and_store() {
    let (_temp, root, _) = setup("remote");
    let store = root.parent().unwrap().join("store");
    let claim = store.join(".projr/build.lock");
    fs::create_dir_all(claim.parent().unwrap()).unwrap();
    fs::write(&claim, b"other writer").unwrap();
    fs::write(store.join("retained"), b"unrelated bytes").unwrap();
    let before = files(&store);
    let version = fs::read(root.join("VERSION")).unwrap();

    for mode in ["build", "build-dev"] {
        let output = command(&root).arg(mode).output().unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("Cannot claim the local CAS destination"),
            "{error}"
        );
        assert_eq!(files(&store), before);
        assert_eq!(fs::read(root.join("VERSION")).unwrap(), version);
        assert!(!metadata(&root).exists());
    }

    let mut flat =
        serde_json::from_slice::<Value>(&fs::read(root.join("_projr.yml")).unwrap()).unwrap();
    flat["remotes"]["local"]["snapshots"]["manifest-style"] = json!("flat");
    save(&root, &flat);
    let output = command(&root).arg("build-dev").output().unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Cannot claim the local CAS destination")
    );
    assert_eq!(files(&store), before);
    flat["remotes"]["local"]["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("manifest-style");
    save(&root, &flat);

    fs::remove_file(&claim).unwrap();
    success(command(&root).arg("build").output().unwrap());
    assert!(!claim.exists());
    assert_eq!(ids(&store, "tree-snapshots/v1").len(), 1);
}

#[test]
fn two_checkouts_cannot_publish_different_trees_for_the_same_version() {
    for placement in ["remote", "project"] {
        let (_temp, first, config) = setup(placement);
        let store = first.parent().unwrap().join("store");
        let second = first.parent().unwrap().join("second checkout");
        fs::create_dir_all(&second).unwrap();
        proj::fs_utils::copy_dir_recursive(upath(&first), upath(&second)).unwrap();
        fs::write(second.join("input/value.txt"), b"different data").unwrap();
        save(&second, &config);

        success(command(&first).arg("build").output().unwrap());
        let record = store.join(".projr/cas-tree-versions/v1.2.4");
        let published_id = fs::read_to_string(&record).unwrap();
        // Remote full snapshots made by older versions, before version records,
        // still prevent a conflicting publish.
        if placement == "remote" {
            fs::remove_file(&record).unwrap();
        }
        let before = files(&store);
        let output = command(&second).arg("build").output().unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("Different CAS snapshot already recorded for version v1.2.4"),
            "{error}"
        );
        assert_eq!(files(&store), before);
        assert!(!metadata(&second).exists());
        assert!(!store.join(".projr/build.lock").exists());

        fs::copy(
            first.join("input/value.txt"),
            second.join("input/value.txt"),
        )
        .unwrap();
        success(command(&second).arg("build").output().unwrap());
        assert_eq!(fs::read_to_string(record).unwrap(), published_id);
        assert_eq!(
            ids(&metadata(&second), "references/v1"),
            [published_id.trim().to_owned()]
        );
    }
}

#[test]
fn concurrent_tree_publishers_choose_one_snapshot_and_keep_version_reservations_in_exports() {
    let (_temp, first, config) = setup("remote");
    let store = first.parent().unwrap().join("store");
    let second = first.parent().unwrap().join("second checkout");
    fs::create_dir_all(&second).unwrap();
    proj::fs_utils::copy_dir_recursive(upath(&first), upath(&second)).unwrap();
    fs::write(second.join("input/value.txt"), b"different data").unwrap();
    save(&second, &config);

    let launch = |root: &Path| {
        command(root)
            .arg("build")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let one = launch(&first);
    let two = launch(&second);
    let results = [
        one.wait_with_output().unwrap(),
        two.wait_with_output().unwrap(),
    ];
    assert_eq!(
        results
            .iter()
            .filter(|result| result.status.success())
            .count(),
        1
    );
    let failure = results
        .iter()
        .find(|result| !result.status.success())
        .unwrap();
    let error = String::from_utf8_lossy(&failure.stderr);
    assert!(
        error.contains("Cannot claim the local CAS destination")
            || error.contains("Different CAS snapshot already recorded"),
        "{error}"
    );
    let id = ids(&store, "tree-snapshots/v1");
    assert_eq!(id.len(), 1);
    assert!(!store.join(".projr/build.lock").exists());
    let reservation = ".projr/cas-tree-versions/v1.2.4";
    assert_eq!(
        fs::read_to_string(store.join(reservation)).unwrap().trim(),
        id[0]
    );

    let exported = proj::cas_archive::export(upath(&first), upath(&store)).unwrap();
    let imported = proj::cas_archive::import(
        exported.path(),
        &exported.hash,
        exported.length,
        4 * 1024 * 1024,
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(imported.path().join(reservation))
            .unwrap()
            .trim(),
        id[0]
    );

    // A well-formed but inconsistent reservation cannot supersede an older full snapshot.
    let other_version = store.join(".projr/cas-tree-versions/v1.2.5");
    fs::write(&other_version, format!("{}\n", id[0])).unwrap();
    let mismatch = proj::cas_archive::export(upath(&first), upath(&store))
        .err()
        .unwrap();
    assert!(
        mismatch
            .to_string()
            .contains("names a snapshot with a different version")
    );
    fs::remove_file(other_version).unwrap();

    fs::write(store.join(reservation), format!("{}\n", "a".repeat(64))).unwrap();
    let error = proj::cas_archive::export(upath(&first), upath(&store))
        .err()
        .unwrap();
    assert!(
        error
            .to_string()
            .contains("conflicting snapshot and reservation")
    );
    let loser = if results[0].status.success() {
        &second
    } else {
        &first
    };
    let before = files(&store);
    let failure = command(loser).arg("build").output().unwrap();
    assert!(!failure.status.success());
    assert!(
        String::from_utf8_lossy(&failure.stderr).contains("Conflicting CAS snapshots for version")
    );
    assert_eq!(files(&store), before);
}

#[test]
fn old_numeric_version_aliases_conflict_but_arbitrary_snapshot_names_do_not() {
    let (_temp, root, _) = setup("remote");
    let store = root.parent().unwrap().join("store");
    let tree = cas_tree::ingest_directory(
        upath(&root),
        upath(&store),
        upath(&store),
        upath(&root.join("input")),
    )
    .unwrap();
    let roots = vec![proj::snapshot_format::DirectoryRoot {
        label: "raw".into(),
        tree,
    }];
    let publish = |version: &str| {
        let snapshot =
            proj::snapshot_format::TreeSnapshot::new(version.into(), None, roots.clone()).unwrap();
        cas_tree::publish_snapshot(upath(&root), upath(&store), upath(&store), &snapshot).unwrap()
    };
    publish("experiment-1.2.4-beta");
    let alias = publish("v01.2.4.0");
    let before = files(&store);
    let failure = command(&root).arg("build").output().unwrap();
    assert!(!failure.status.success());
    assert!(
        String::from_utf8_lossy(&failure.stderr)
            .contains("Different CAS snapshot already recorded for version v1.2.4")
    );
    assert_eq!(files(&store), before);
    fs::remove_file(
        store
            .join("tree-snapshots/v1")
            .join(&alias[..2])
            .join(format!("{}.json", &alias[2..])),
    )
    .unwrap();

    success(command(&root).arg("build").output().unwrap());
    assert_eq!(ids(&store, "tree-snapshots/v1").len(), 2);
}

#[test]
fn preview_claim_removes_only_directories_it_created_when_store_was_absent() {
    let (_temp, root, mut config) = setup("remote");
    let store = root.parent().unwrap().join("new-parent/store");
    config["remotes"]["local"]["snapshots"]["path"] = json!("../new-parent/store");
    save(&root, &config);
    success(command(&root).arg("build-dev").output().unwrap());
    assert!(!store.parent().unwrap().exists());
    config["dev"]["hooks"] = json!({"pre": ["sibling.py"]});
    save(&root, &config);
    fs::write(root.join("sibling.py"),
        "from pathlib import Path\nparent = Path('../new-parent')\nassert (parent / 'store/.projr/build.lock').is_file()\nsibling = parent / 'sibling'\n(sibling / '.projr').mkdir(parents=True)\n(sibling / '.projr/build.lock').write_bytes(b'other writer')\n(sibling / 'payload').write_bytes(b'other data')\n").unwrap();
    success(command(&root).arg("build-dev").output().unwrap());
    assert!(!store.exists());
    let sibling = store.parent().unwrap().join("sibling");
    assert_eq!(
        fs::read(sibling.join(".projr/build.lock")).unwrap(),
        b"other writer"
    );
    assert_eq!(fs::read(sibling.join("payload")).unwrap(), b"other data");
}

#[test]
fn actual_build_places_full_metadata_as_selected_and_keeps_a_small_project_reference() {
    for placement in ["auto", "project", "remote", "both"] {
        let (_temp, root, _config) = setup(placement);
        let store = root.parent().unwrap().join("store");
        let project = metadata(&root);
        success(command(&root).arg("build").output().unwrap());
        let refs = ids(&project, "references/v1");
        assert_eq!(refs.len(), 1);
        let full_remote = placement != "project";
        let full_project = matches!(placement, "project" | "both");
        assert_eq!(
            ids(&store, "tree-snapshots/v1"),
            if full_remote { refs.clone() } else { vec![] }
        );
        assert_eq!(
            ids(&project, "tree-snapshots/v1"),
            if full_project { refs.clone() } else { vec![] }
        );
        assert_eq!(files(&store.join("objects")).len(), 2);
        assert_eq!(
            ids(if full_remote { &store } else { &project }, "trees/v1").len(),
            2
        );
        let full = if full_remote { &store } else { &project };
        let snapshot = cas_tree::read_snapshot(upath(&store), upath(full), &refs[0]).unwrap();
        assert_eq!(snapshot.version, "v1.2.4");
        assert_eq!(snapshot.directories.len(), 2);
        assert_eq!(snapshot.directories[0].tree, snapshot.directories[1].tree);
        assert_eq!(
            snapshot
                .directories
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            ["output", "raw"]
        );
        cas_tree::verify_snapshot(upath(&store), upath(full), &refs[0]).unwrap();
        let before = files(&store);
        let version = fs::read(root.join("VERSION")).unwrap();
        let destination = root.join("recovered");
        cas_tree::restore_label(
            upath(&root),
            upath(&store),
            upath(full),
            &refs[0],
            "raw",
            upath(&destination),
            true,
        )
        .unwrap();
        assert_eq!(
            files(&destination),
            BTreeMap::from([
                ("value.txt".into(), b"shared content\n".to_vec()),
                ("zero".into(), vec![])
            ])
        );
        assert!(destination.join("empty").is_dir());
        assert_eq!(files(&store), before);
        assert_eq!(fs::read(root.join("VERSION")).unwrap(), version);
        assert!(!root.join(".projr/manifests.csv").exists());
        let objects = files(&store.join("objects"));
        let trees = files(&full.join("trees/v1"));
        success(command(&root).arg("build").output().unwrap());
        assert_eq!(files(&store.join("objects")), objects);
        assert_eq!(files(&full.join("trees/v1")), trees);
        assert_eq!(ids(&project, "references/v1").len(), 2);
        assert_eq!(
            fs::read_to_string(root.join("VERSION")).unwrap().trim(),
            "v1.2.5-1"
        );
    }
}
#[test]
fn selected_subset_and_disabled_content_do_not_publish_other_labels() {
    let (_temp, root, mut config) = setup("remote");
    config["build"]["dest"]["snapshots"]["content"] = json!(["raw"]);
    save(&root, &config);
    success(command(&root).arg("build").output().unwrap());
    let store = root.parent().unwrap().join("store");
    let id = ids(&store, "tree-snapshots/v1").pop().unwrap();
    let snapshot = cas_tree::read_snapshot(upath(&store), upath(&store), &id).unwrap();
    assert_eq!(snapshot.directories.len(), 1);
    assert_eq!(snapshot.directories[0].label, "raw");
    for disabled in [Value::Null, json!([]), json!(false)] {
        let (_temp, root, mut config) = setup("both");
        config["remotes"]["local"]["snapshots"]["content"] = disabled;
        save(&root, &config);
        success(command(&root).arg("build").output().unwrap());
        assert!(!root.parent().unwrap().join("store").exists());
        assert!(!root.join(".projr/remotes").exists());
    }
}
#[test]
fn corrupt_existing_blob_is_preserved_and_failure_retains_the_release_without_a_success_reference()
{
    let (_temp, root, _config) = setup("both");
    let store = root.parent().unwrap().join("store");
    let hash = blake3::hash(b"shared content\n").to_hex().to_string();
    let blob = store.join("objects").join(&hash[..2]).join(&hash[2..]);
    fs::create_dir_all(blob.parent().unwrap()).unwrap();
    fs::write(&blob, b"corrupt previous object").unwrap();
    let output = command(&root).arg("build").output().unwrap();
    assert!(!output.status.success());
    assert_eq!(fs::read(&blob).unwrap(), b"corrupt previous object");
    assert!(ids(&store, "tree-snapshots/v1").is_empty());
    assert!(ids(&metadata(&root), "references/v1").is_empty());
    assert_eq!(
        fs::read_to_string(root.join("VERSION")).unwrap().trim(),
        "v1.2.4"
    );
    let logs = files(&root.join(".projr/attempts"));
    assert!(logs.values().any(|bytes| {
        serde_json::from_slice::<Value>(bytes)
            .ok()
            .is_some_and(|value| value["distribution_may_have_started"] == true)
    }));
}
#[test]
fn preview_restores_selected_store_and_project_metadata_bytes_without_publication() {
    let (_temp, root, mut config) = setup("both");
    let store = root.parent().unwrap().join("store");
    success(command(&root).arg("build").output().unwrap());
    fs::write(store.join("Payload"), b"original bytes").unwrap();
    let rename = "from pathlib import Path\nPath('../store/Payload').rename('../store/rename-tmp')\nPath('../store/rename-tmp').rename('../store/payload')\n";
    #[cfg(unix)]
    let rename = rename.to_owned() + "Path('../store/transient-link').symlink_to('../VERSION')\n";
    fs::write(root.join("rename.py"), rename).unwrap();
    config["dev"]["hooks"] = json!({"pre":["pre.py", "rename.py"]});
    fs::write(root.join("pre.py"),b"from pathlib import Path\nassert Path(\x27../store/.projr/build.lock\x27).is_file()\nPath(\x27../store/preview-only\x27).write_text(\x27temporary\x27)\nPath(\x27.projr/remotes/preview-only\x27).write_text(\x27temporary\x27)\n").unwrap();
    save(&root, &config);
    let before_store = files(&store);
    let before_meta = files(&root.join(".projr/remotes"));
    let version = fs::read(root.join("VERSION")).unwrap();
    success(command(&root).arg("build-dev").output().unwrap());
    assert_eq!(files(&store), before_store);
    assert_eq!(files(&root.join(".projr/remotes")), before_meta);
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), version);
}

#[test]
fn corrupt_existing_snapshot_fails_before_local_tree_cas_publication() {
    let (_temp, root, _config) = setup("both");
    let store = root.parent().unwrap().join("store");
    let project = metadata(&root);
    // Derive the explicit expected snapshot using the public codec/store in a separate owned namespace.
    let calculation = root.parent().unwrap().join("calculation");
    let tree = cas_tree::ingest_directory(
        upath(&root),
        upath(&calculation),
        upath(&calculation),
        upath(&root.join("input")),
    )
    .unwrap();
    let snapshot = proj::snapshot_format::TreeSnapshot::new(
        "v1.2.4".into(),
        None,
        ["raw", "output"]
            .into_iter()
            .map(|label| proj::snapshot_format::DirectoryRoot {
                label: label.into(),
                tree: tree.clone(),
            })
            .collect(),
    )
    .unwrap();
    let id = snapshot.identity().unwrap();
    let conflict = project
        .join("tree-snapshots/v1")
        .join(&id[..2])
        .join(format!("{}.json", &id[2..]));
    fs::create_dir_all(conflict.parent().unwrap()).unwrap();
    let outside = root.parent().unwrap().join("external-original");
    fs::write(&outside, b"retained conflicting metadata").unwrap();
    fs::hard_link(&outside, &conflict).unwrap();
    let output = command(&root).arg("build").output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("snapshot"));
    assert!(ids(&store, "tree-snapshots/v1").is_empty());
    assert!(files(&store).is_empty());
    assert_eq!(
        fs::read(&outside).unwrap(),
        b"retained conflicting metadata"
    );
    assert_eq!(
        fs::read(&conflict).unwrap(),
        b"retained conflicting metadata"
    );
    assert!(ids(&project, "references/v1").is_empty());
    assert_eq!(
        fs::read_to_string(root.join("VERSION")).unwrap().trim(),
        "v1.2.3"
    );
}
#[test]
fn legacy_name_list_and_mapping_subset_preserve_existing_flat_ids_and_label_spelling() {
    let (_temp, root, mut config) = setup("auto");
    let store = root.parent().unwrap().join("store");
    config["remotes"]["local"]["snapshots"] =
        json!({"path":"../store","structure":"cas","content":["RAW","output"],"inspect":"file"});
    config["build"]["dest"] = json!(["snapshots"]);
    save(&root, &config);
    success(command(&root).arg("build").output().unwrap());
    let previous = files(&store.join("manifests"));
    assert_eq!(previous.len(), 2);
    let ledger = fs::read_to_string(root.join(".projr/manifests.csv")).unwrap();
    config["build"]["dest"] = json!({"snapshots":{"content":["raw"]}});
    save(&root, &config);
    success(command(&root).arg("build").output().unwrap());
    let after = files(&store.join("manifests"));
    assert_eq!(after.len(), 3);
    for (name, bytes) in &previous {
        assert_eq!(after.get(name), Some(bytes));
    }
    let current = fs::read_to_string(root.join(".projr/manifests.csv")).unwrap();
    for row in ledger.lines().skip(1) {
        assert!(current.lines().any(|candidate| candidate == row));
    }
    let added: Vec<_> = after
        .iter()
        .filter(|(name, _)| !previous.contains_key(*name))
        .collect();
    let value: Value = serde_json::from_slice(added[0].1).unwrap();
    assert_eq!(value["label"], "RAW");
    assert!(!store.join("trees").exists());
    assert!(!root.join(".projr/remotes").exists());
}

#[test]
fn legacy_cas_store_inside_staged_output_is_rejected_before_hooks() {
    let (_temp, root, mut config) = setup("auto");
    let path = "cache/projr/v1.2.4/output/store";
    let store = root.join(path);
    proj::cas::ingest_directory(
        upath(&root),
        upath(&store),
        "raw",
        upath(&root.join("input")),
        "v1.2.3",
    )
    .unwrap();
    let before = files(&store);
    config["remotes"]["local"]["snapshots"] =
        json!({"path":path,"structure":"cas","content":["raw"],"inspect":"file"});
    config["build"]["scripts"] = json!(["analysis.py"]);
    config["build"]["hooks"] = json!({"pre":["start.py"]});
    fs::write(root.join("analysis.py"), "pass").unwrap();
    fs::write(root.join("start.py"), "open('started', 'w').close()").unwrap();
    save(&root, &config);

    let output = command(&root).arg("build").output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{error}");
    assert!(error.contains("Staged output"), "{error}");
    assert!(!root.join("started").exists());
    assert_eq!(files(&store), before);
}

#[test]
fn legacy_cas_rejects_retained_sources_before_hooks_and_output_clearing() {
    assert_retained_source_rejected(
        json!({"path":"../store","structure":"cas","content":["raw"],"inspect":"file"}),
    );
}

#[test]
fn tree_cas_rejects_retained_sources_before_hooks_and_output_clearing() {
    assert_retained_source_rejected(
        json!({"path":"../store","structure":"cas","content":["raw"],"manifest":"remote"}),
    );
}

fn assert_retained_source_rejected(remote: Value) {
    let (_temp, root, mut config) = setup("auto");
    let retained = "old/projr/v1.2.4/.previous-attempt-0123456789abcdefghijklmn/output";
    fs::create_dir_all(root.join(retained)).unwrap();
    fs::write(root.join(retained).join("failed.csv"), b"discarded").unwrap();
    config["directories"]["raw"] = json!({"path":retained,"hash":false});
    config["remotes"]["local"]["snapshots"] = remote;
    config["build"]["scripts"] = json!(["analysis.py"]);
    config["build"]["hooks"] = json!({"pre":["start.py"]});
    config["build"]["clear-output"] = json!("pre");
    fs::write(root.join("analysis.py"), "pass").unwrap();
    fs::write(root.join("start.py"), "open('started', 'w').close()").unwrap();
    save(&root, &config);

    let previous = files(&root.join("results"));
    let output = command(&root).arg("build").output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{error}");
    assert!(
        error.contains("Cannot publish a retained attempt"),
        "{error}"
    );
    assert_eq!(files(&root.join("results")), previous);
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.3\n");
    assert!(!root.join("started").exists());
    assert!(files(&root.join("../store")).is_empty());
}

#[test]
fn unsupported_or_overlapping_targets_fail_before_hooks_and_preserve_exact_version() {
    for (key, value) in [
        ("path", json!("input/store")),
        ("manifest-style", json!("unsupported")),
        ("manifest-format", json!("csv")),
        ("inspect", json!("file")),
    ] {
        let (_temp, root, mut config) = setup("remote");
        config["remotes"]["local"]["snapshots"][key] = value;
        config["build"]["hooks"] = json!({"pre":["pre.py"]});
        fs::write(
            root.join("pre.py"),
            b"from pathlib import Path\nPath('unexpected-hook').write_text('ran')\n",
        )
        .unwrap();
        save(&root, &config);
        let before = fs::read(root.join("VERSION")).unwrap();
        assert!(
            !command(&root)
                .arg("build")
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(fs::read(root.join("VERSION")).unwrap(), before);
        assert!(!root.join("unexpected-hook").exists());
        assert!(!root.parent().unwrap().join("store").exists());
        assert!(!root.join(".projr/remotes").exists());
    }
}

#[test]
fn corrupt_second_tree_copy_fails_before_publishing_any_full_snapshot_reference() {
    let (_temp, root, _config) = setup("both");
    let store = root.parent().unwrap().join("store");
    let project = metadata(&root);
    let calculation = root.parent().unwrap().join("calculation");
    let tree = cas_tree::ingest_directory(
        upath(&root),
        upath(&calculation),
        upath(&calculation),
        upath(&root.join("input")),
    )
    .unwrap();
    let conflict = project
        .join("trees/v1")
        .join(&tree[..2])
        .join(format!("{}.json", &tree[2..]));
    fs::create_dir_all(conflict.parent().unwrap()).unwrap();
    fs::write(&conflict, b"bad previous tree").unwrap();
    let output = command(&root).arg("build").output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("partially published"));
    assert_eq!(fs::read(&conflict).unwrap(), b"bad previous tree");
    assert!(ids(&store, "tree-snapshots/v1").is_empty());
    assert!(ids(&project, "tree-snapshots/v1").is_empty());
    assert!(ids(&project, "references/v1").is_empty());
    assert_eq!(
        fs::read_to_string(root.join("VERSION")).unwrap().trim(),
        "v1.2.4"
    );
}
#[cfg(unix)]
#[test]
fn late_special_source_fails_before_cas_entry_and_restores_exact_development_version() {
    let (_temp, root, mut config) = setup("remote");
    fs::write(root.join("VERSION"), b"Version: v1.2.3.7\n").unwrap();
    let previous_version = fs::read(root.join("VERSION")).unwrap();
    let previous_outputs = files(&root.join("results"));
    config["build"]["scripts"] = json!(["analysis.py"]);
    fs::write(
        root.join("analysis.py"),
        b"import os\nos.mkfifo('input/late-fifo')\n",
    )
    .unwrap();
    save(&root, &config);
    let output = command(&root).arg("build").output().unwrap();
    assert!(!output.status.success());
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), previous_version);
    assert_eq!(files(&root.join("results")), previous_outputs);
    assert!(!root.parent().unwrap().join("store").exists());
    assert!(!root.join(".projr/remotes").exists());
    let diagnostics = files(&root.join(".projr/logs/local-failures"));
    let rows: Vec<Value> = diagnostics
        .values()
        .filter_map(|bytes| serde_json::from_slice(bytes).ok())
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["stage"], "publication_preparation");
    assert_eq!(rows[0]["distribution_may_have_started"], false);
    assert_eq!(rows[0]["version_before"], "v1.2.3.7");
    assert_eq!(rows[0]["version_after"], "v1.2.3.7");
    // The arbitrary analysis script owns this input mutation; no script sandbox is promised.
    fs::remove_file(root.join("input/late-fifo")).unwrap();
}

#[test]
fn cache_snapshots_exclude_failed_results_but_keep_clean_and_unrelated_files() {
    for style in ["tree", "flat", "legacy"] {
        let (_temp, root, mut config) = setup("remote");
        config["directories"]["cache"] = json!({"path":"scratch","projr":true,"hash":true});
        config["build"]["scripts"] = json!(["analysis.py"]);
        config["build"]["dest"]["snapshots"]["content"] = json!(["cache"]);
        let remote = &mut config["remotes"]["local"]["snapshots"];
        if style == "legacy" {
            *remote =
                json!({"path":"../store","structure":"cas","content":["cache"],"inspect":"file"});
        } else {
            remote["manifest-style"] = json!(style);
        }
        save(&root, &config);
        let script = root.join("analysis.py");
        let write = |value: &str, status| {
            fs::write(&script, format!("from pathlib import Path\np = Path('scratch/projr/v1.2.4/output/result.csv')\np.parent.mkdir(parents=True, exist_ok=True)\np.write_bytes(b'{value}')\nraise SystemExit({status})\n")).unwrap();
        };
        write("discarded", 1);
        assert!(
            !command(&root)
                .arg("build")
                .output()
                .unwrap()
                .status
                .success()
        );
        let cache = root.join("scratch");
        assert_eq!(
            fs::read(cache.join("projr/v1.2.4/output/result.csv")).unwrap(),
            b"discarded"
        );
        fs::write(cache.join("keep"), "unrelated").unwrap();
        write("clean", 0);
        success(command(&root).arg("build").output().unwrap());
        assert!(
            files(&cache)
                .iter()
                .any(|(path, bytes)| path.contains("/.previous-attempt-") && bytes == b"discarded")
        );
        let store = root.parent().unwrap().join("store");
        let objects = files(&store.join("objects"));
        for expected in ["clean", "unrelated"] {
            assert!(objects.values().any(|bytes| bytes == expected.as_bytes()));
        }
        assert!(
            !objects.values().any(|bytes| bytes == b"discarded"),
            "{style} persisted failed bytes"
        );
        let explicit = root.parent().unwrap().join("explicit");
        match style {
            "tree" => {
                cas_tree::ingest_directory(
                    upath(&root),
                    upath(&explicit),
                    upath(&explicit),
                    upath(&cache),
                )
                .unwrap();
            }
            "flat" => {
                cas_tree::ingest_flat_directory(
                    upath(&root),
                    upath(&explicit),
                    upath(&cache),
                    "cache",
                )
                .unwrap();
            }
            _ => proj::cas::ingest_directory(
                upath(&root),
                upath(&explicit),
                "cache",
                upath(&cache),
                "v1.2.4",
            )
            .unwrap(),
        }
        assert!(
            files(&explicit.join("objects"))
                .values()
                .any(|bytes| bytes == b"discarded")
        );
    }
}
