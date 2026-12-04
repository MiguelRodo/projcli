use camino::{Utf8Path, Utf8PathBuf};
use proj::{
    DirectoryManifest, FileEntry, InspectStrategy, LocalRemoteConfig, RemotesConfig,
    StorageStructure, ValidatedConfig,
};
use std::{collections::HashMap, fs};

fn root(temp: &tempfile::TempDir) -> Utf8PathBuf {
    Utf8PathBuf::try_from(temp.path().canonicalize().unwrap()).unwrap()
}
fn configuration(remote: &Utf8Path, inspect: InspectStrategy) -> ValidatedConfig {
    ValidatedConfig {
        remotes: RemotesConfig {
            local: Some(HashMap::from([(
                "archive".into(),
                LocalRemoteConfig {
                    path: remote.to_owned(),
                    structure: StorageStructure::Cas,
                    content: vec!["output".into()],
                    inspect,
                },
            )])),
            ..Default::default()
        },
        dest: vec![],
        config: Default::default(),
        settings: Default::default(),
        directories: HashMap::new(),
        git: proj::ResolvedGitConfig {
            commit: false,
            push: false,
            tag: false,
        },
        restrictions: Default::default(),
        clear_output: None,
        output_run: None,
        old_dev_remove: None,
        parameters: serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
    }
}
fn write_manifest(remote: &Utf8Path, manifest: &DirectoryManifest) -> Utf8PathBuf {
    fs::create_dir_all(remote.join("manifests")).unwrap();
    let bytes = serde_json::to_vec(manifest).unwrap();
    let path = remote
        .join("manifests")
        .join(format!("{}.json", blake3::hash(&bytes).to_hex()));
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn missing_file_and_overlapping_sources_fail_without_publication_or_source_changes() {
    let directory = tempfile::tempdir().unwrap();
    let project = root(&directory);
    fs::write(project.join("source-file"), "source bytes").unwrap();
    for source in [project.join("missing"), project.join("source-file")] {
        let remote = project.join("archive");
        assert!(proj::ingest_directory(&project, &remote, "output", &source, "1.0.0").is_err());
        assert!(!remote.exists());
        assert!(!project.join(".projr").exists());
    }
    let source = project.join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("keep"), "original").unwrap();
    assert!(
        proj::ingest_directory(
            &project,
            &source.join("archive"),
            "output",
            &source,
            "1.0.0"
        )
        .is_err()
    );
    assert_eq!(fs::read(source.join("keep")).unwrap(), b"original");
    assert!(!source.join("archive").exists());
}

#[test]
fn malformed_digests_paths_duplicates_and_manifest_bytes_are_rejected_by_both_modes() {
    for digest in [
        "".to_owned(),
        "a".into(),
        "é".repeat(32),
        "../outside".into(),
        "G".repeat(64),
        "a".repeat(63),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let remote = root(&directory);
        let manifest = DirectoryManifest {
            label: "output".into(),
            version: "1.0.0".into(),
            files: vec![FileEntry {
                path: "file.txt".into(),
                hash: digest,
            }],
        };
        write_manifest(&remote, &manifest);
        for inspect in [InspectStrategy::Manifest, InspectStrategy::File] {
            assert!(
                proj::verify_remote_integrity("archive", &configuration(&remote, inspect)).is_err()
            );
        }
    }
    for path in [
        "../outside",
        "/absolute",
        "a\\b",
        "a//b",
        "C:drive",
        "./file",
        "",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let remote = root(&directory);
        let manifest = DirectoryManifest {
            label: "output".into(),
            version: "1.0.0".into(),
            files: vec![FileEntry {
                path: path.into(),
                hash: "a".repeat(64),
            }],
        };
        write_manifest(&remote, &manifest);
        assert!(
            proj::verify_remote_integrity(
                "archive",
                &configuration(&remote, InspectStrategy::Manifest)
            )
            .is_err()
        );
    }
    let directory = tempfile::tempdir().unwrap();
    let remote = root(&directory);
    let entry = FileEntry {
        path: "same".into(),
        hash: "a".repeat(64),
    };
    let path = write_manifest(
        &remote,
        &DirectoryManifest {
            label: "output".into(),
            version: "1.0.0".into(),
            files: vec![entry.clone(), entry],
        },
    );
    assert!(
        proj::verify_remote_integrity(
            "archive",
            &configuration(&remote, InspectStrategy::Manifest)
        )
        .is_err()
    );
    fs::write(path, b"{}").unwrap();
    assert!(
        proj::verify_remote_integrity(
            "archive",
            &configuration(&remote, InspectStrategy::Manifest)
        )
        .is_err()
    );
}

#[test]
fn existing_corrupt_object_is_neither_trusted_nor_overwritten_and_file_inspection_hashes_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let project = root(&directory);
    let source = project.join("source");
    let remote = project.join("archive");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("result"), b"verified-source").unwrap();
    proj::ingest_directory(&project, &remote, "output", &source, "1.0.0").unwrap();
    let digest = blake3::hash(b"verified-source").to_hex().to_string();
    let object = remote.join("objects").join(&digest[..2]).join(&digest[2..]);
    fs::write(&object, "corrupt existing object").unwrap();
    let index = fs::read(project.join(".projr/manifests.csv")).unwrap();
    let manifest_count = fs::read_dir(remote.join("manifests")).unwrap().count();
    assert!(proj::ingest_directory(&project, &remote, "output", &source, "2.0.0").is_err());
    assert_eq!(fs::read(&object).unwrap(), b"corrupt existing object");
    assert_eq!(fs::read(source.join("result")).unwrap(), b"verified-source");
    assert_eq!(
        fs::read(project.join(".projr/manifests.csv")).unwrap(),
        index
    );
    assert_eq!(
        fs::read_dir(remote.join("manifests")).unwrap().count(),
        manifest_count
    );
    assert!(
        proj::verify_remote_integrity("archive", &configuration(&remote, InspectStrategy::File))
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn literal_backslash_cannot_alias_a_nested_path_and_linked_sources_or_objects_are_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let project = root(&directory);
    let source = project.join("source");
    let remote = project.join("archive");
    fs::create_dir_all(source.join("a")).unwrap();
    fs::write(source.join("a/b"), b"nested").unwrap();
    fs::write(source.join("a\\b"), b"literal").unwrap();
    assert!(proj::ingest_directory(&project, &remote, "output", &source, "1.0.0").is_err());
    assert!(!remote.exists());
    assert_eq!(fs::read(source.join("a\\b")).unwrap(), b"literal");
    fs::remove_file(source.join("a\\b")).unwrap();
    let external = tempfile::tempdir().unwrap();
    fs::write(external.path().join("keep"), "external").unwrap();
    std::os::unix::fs::symlink(external.path().join("keep"), source.join("linked")).unwrap();
    assert!(proj::ingest_directory(&project, &remote, "output", &source, "1.0.0").is_err());
    assert!(!remote.exists());
    assert_eq!(fs::read(external.path().join("keep")).unwrap(), b"external");
}

#[test]
fn conflicting_manifest_and_unwritable_index_targets_preserve_old_state() {
    let directory = tempfile::tempdir().unwrap();
    let project = root(&directory);
    let source = project.join("source");
    let remote = project.join("archive");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("result"), b"actual").unwrap();
    fs::create_dir(project.join(".projr")).unwrap();
    fs::write(
        project.join(".projr/manifests.csv"),
        "older,raw,opaque,prior\n",
    )
    .unwrap();
    let manifest = DirectoryManifest {
        label: "output".into(),
        version: "1.0.0".into(),
        files: vec![FileEntry {
            path: "result".into(),
            hash: blake3::hash(b"actual").to_hex().to_string(),
        }],
    };
    let target = write_manifest(&remote, &manifest);
    fs::write(&target, "old-conflicting-bytes").unwrap();
    let error = proj::ingest_directory(&project, &remote, "output", &source, "1.0.0").unwrap_err();
    assert!(
        format!("{error:#}")
            .to_ascii_lowercase()
            .contains("conflict")
    );
    assert_eq!(fs::read(&target).unwrap(), b"old-conflicting-bytes");
    assert_eq!(
        fs::read(project.join(".projr/manifests.csv")).unwrap(),
        b"older,raw,opaque,prior\n"
    );
    fs::remove_file(project.join(".projr/manifests.csv")).unwrap();
    fs::create_dir(project.join(".projr/manifests.csv")).unwrap();
    fs::write(
        project.join(".projr/manifests.csv/keep"),
        "old-index-directory",
    )
    .unwrap();
    assert!(proj::ingest_directory(&project, &remote, "output", &source, "2.0.0").is_err());
    assert_eq!(
        fs::read(project.join(".projr/manifests.csv/keep")).unwrap(),
        b"old-index-directory"
    );
    assert_eq!(fs::read(source.join("result")).unwrap(), b"actual");
}

#[test]
fn index_rows_escape_metadata_and_every_published_object_matches_its_hash() {
    let directory = tempfile::tempdir().unwrap();
    let project = root(&directory);
    let source = project.join("source");
    let remote = project.join("archive");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("result"), b"actual-content").unwrap();
    proj::ingest_directory(&project, &remote, "raw\"quoted", &source, "1,2").unwrap();
    let index = fs::read_to_string(project.join(".projr/manifests.csv")).unwrap();
    assert!(index.starts_with("\"1,2\",\"raw\"\"quoted\","));
    proj::verify_remote_integrity("archive", &configuration(&remote, InspectStrategy::File))
        .unwrap();
    assert_eq!(fs::read(source.join("result")).unwrap(), b"actual-content");
}

#[cfg(unix)]
#[test]
fn index_write_failure_keeps_old_index_and_only_complete_remote_metadata() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let project = root(&directory);
    let source = project.join("source");
    let remote = project.join("archive");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("result"), "unchanged source").unwrap();
    proj::ingest_directory(&project, &remote, "output", &source, "1.0.0").unwrap();
    let index = project.join(".projr/manifests.csv");
    let before = fs::read(&index).unwrap();
    let directory = project.join(".projr");
    let permissions = fs::metadata(&directory).unwrap().permissions();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o555)).unwrap();
    let result = proj::ingest_directory(&project, &remote, "output", &source, "2.0.0");
    fs::set_permissions(&directory, permissions).unwrap();
    assert!(result.is_err());
    assert_eq!(fs::read(&index).unwrap(), before);
    assert_eq!(
        fs::read(source.join("result")).unwrap(),
        b"unchanged source"
    );
    // A failed index may leave a complete unindexed manifest, never truncated JSON.
    proj::verify_remote_integrity("archive", &configuration(&remote, InspectStrategy::File))
        .unwrap();
}

#[test]
fn impossible_file_directory_layouts_fail_in_both_inspection_modes_regardless_of_order() {
    for paths in [vec!["a", "a/b"], vec!["a/b", "a"], vec!["a", "a-b", "a/b"]] {
        let directory = tempfile::tempdir().unwrap();
        let remote = root(&directory);
        let digest = blake3::hash(b"actual object").to_hex().to_string();
        let object = remote.join("objects").join(&digest[..2]).join(&digest[2..]);
        fs::create_dir_all(object.parent().unwrap()).unwrap();
        fs::write(object, b"actual object").unwrap();
        let manifest = DirectoryManifest {
            label: "output".into(),
            version: "1.0.0".into(),
            files: paths
                .into_iter()
                .map(|path| FileEntry {
                    path: path.to_owned(),
                    hash: digest.clone(),
                })
                .collect(),
        };
        write_manifest(&remote, &manifest);
        for inspect in [InspectStrategy::Manifest, InspectStrategy::File] {
            let error = proj::verify_remote_integrity("archive", &configuration(&remote, inspect))
                .unwrap_err();
            assert!(format!("{error:#}").contains("file/directory path collision"));
        }
    }
}

#[cfg(unix)]
#[test]
fn special_manifest_and_index_files_are_rejected_without_blocking_reads() {
    for index in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let project = root(&directory);
        let remote = project.join("archive");
        let source = project.join("source");
        fs::create_dir_all(remote.join("manifests")).unwrap();
        fs::create_dir(&source).unwrap();
        let target = if index {
            fs::create_dir(project.join(".projr")).unwrap();
            project.join(".projr/manifests.csv")
        } else {
            remote
                .join("manifests")
                .join(format!("{}.json", "a".repeat(64)))
        };
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&target)
                .status()
                .unwrap()
                .success()
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = if index {
                proj::ingest_directory(&project, &remote, "output", &source, "1.0.0")
            } else {
                proj::verify_remote_integrity(
                    "archive",
                    &configuration(&remote, InspectStrategy::Manifest),
                )
            };
            let _ = sender.send(result.map_err(|error| format!("{error:#}")));
        });
        let result = receiver
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("CAS read blocked on special metadata");
        assert!(result.unwrap_err().contains("regular file"));
    }
}

#[test]
fn successive_inventories_match_changed_added_renamed_and_deleted_file_bytes() {
    use std::collections::BTreeMap;
    let directory = tempfile::tempdir().unwrap();
    let project = root(&directory);
    let source = project.join("source tree");
    let remote = project.join("archive");
    fs::create_dir(&source).unwrap();
    let mut expected = BTreeMap::new();
    expected.insert("edit.csv", &b"value\n10\n"[..]);
    expected.insert("keep.bin", &b"\0unchanged\xff\n"[..]);
    expected.insert("old-name.txt", &b"rename keeps these bytes\n"[..]);
    expected.insert("delete.txt", &b"earlier deleted bytes\n"[..]);
    // Creation order must not determine the serialized logical path order.
    for (logical, bytes) in expected.iter().rev() {
        fs::write(source.join(logical), bytes).unwrap();
    }

    let capture = |version: &str, expected: &BTreeMap<&str, &[u8]>| {
        proj::ingest_directory(&project, &remote, "output", &source, version).unwrap();
        let mut matching = Vec::new();
        for entry in fs::read_dir(remote.join("manifests")).unwrap() {
            let path = Utf8PathBuf::try_from(entry.unwrap().path()).unwrap();
            let bytes = fs::read(&path).unwrap();
            let manifest: DirectoryManifest = serde_json::from_slice(&bytes).unwrap();
            if manifest.version == version {
                matching.push((path, bytes, manifest));
            }
        }
        assert_eq!(matching.len(), 1);
        let (path, bytes, manifest) = matching.pop().unwrap();
        assert_eq!(manifest.label, "output");
        let wanted = expected
            .iter()
            .map(|(path, bytes)| FileEntry {
                path: (*path).to_owned(),
                hash: blake3::hash(bytes).to_hex().to_string(),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            manifest.files, wanted,
            "wrong current inventory at {version}"
        );
        for entry in &manifest.files {
            let object = remote
                .join("objects")
                .join(&entry.hash[..2])
                .join(&entry.hash[2..]);
            let wanted = expected[entry.path.as_str()];
            assert_eq!(
                fs::read(object).unwrap(),
                wanted,
                "wrong stored bytes at {version}"
            );
            assert_eq!(
                fs::read(source.join(&entry.path)).unwrap(),
                wanted,
                "ingestion changed source"
            );
        }
        proj::verify_remote_integrity("archive", &configuration(&remote, InspectStrategy::File))
            .unwrap();
        (path, bytes, manifest)
    };

    // Separate version contexts exercise the existing API, not a new identity rule.
    let initial = capture("1.0.0", &expected);
    let modified = fs::metadata(source.join("edit.csv"))
        .unwrap()
        .modified()
        .unwrap();
    let length = fs::metadata(source.join("edit.csv")).unwrap().len();
    fs::write(source.join("edit.csv"), b"value\n20\n").unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(source.join("edit.csv"))
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    assert_eq!(fs::metadata(source.join("edit.csv")).unwrap().len(), length);
    assert_eq!(
        fs::metadata(source.join("edit.csv"))
            .unwrap()
            .modified()
            .unwrap(),
        modified
    );
    expected.insert("edit.csv", &b"value\n20\n"[..]);
    let edited = capture("1.0.1", &expected);
    let entry = |manifest: &DirectoryManifest, path: &str| {
        manifest
            .files
            .iter()
            .find(|entry| entry.path == path)
            .unwrap()
            .hash
            .clone()
    };
    assert_ne!(entry(&initial.2, "edit.csv"), entry(&edited.2, "edit.csv"));

    fs::create_dir(source.join("nested")).unwrap();
    fs::write(source.join("nested/added data.bin"), b"\0added\xfe\n").unwrap();
    expected.insert("nested/added data.bin", &b"\0added\xfe\n"[..]);
    let added = capture("1.0.2", &expected);

    fs::rename(
        source.join("old-name.txt"),
        source.join("nested/renamed.txt"),
    )
    .unwrap();
    let renamed_bytes = expected.remove("old-name.txt").unwrap();
    expected.insert("nested/renamed.txt", renamed_bytes);
    let renamed = capture("1.0.3", &expected);
    assert_eq!(
        entry(&initial.2, "old-name.txt"),
        entry(&renamed.2, "nested/renamed.txt")
    );

    fs::remove_file(source.join("delete.txt")).unwrap();
    expected.remove("delete.txt");
    let deleted = capture("1.0.4", &expected);
    for (path, bytes, _) in [initial, edited, added, renamed, deleted] {
        assert_eq!(
            fs::read(path).unwrap(),
            bytes,
            "later ingestion changed an earlier manifest"
        );
    }
    // File inspection above covers all historical manifests, including old paths
    // whose source files have since been removed or renamed.
}

#[test]
fn absent_or_empty_legacy_manifest_directory_is_not_success_but_explicit_empty_snapshot_is_valid() {
    let directory = tempfile::tempdir().unwrap();
    let base = root(&directory);
    let project = base.join("project");
    let remote = base.join("store");
    fs::create_dir_all(project.join("empty")).unwrap();
    fs::create_dir(&remote).unwrap();
    for inspect in [InspectStrategy::Manifest, InspectStrategy::File] {
        let error =
            proj::verify_remote_integrity("archive", &configuration(&remote, inspect)).unwrap_err();
        assert!(format!("{error:#}").contains("Missing legacy flat CAS manifest directory"));
    }
    fs::create_dir(remote.join("manifests")).unwrap();
    assert!(
        proj::verify_remote_integrity("archive", &configuration(&remote, InspectStrategy::File))
            .is_err()
    );
    proj::ingest_directory(
        &project,
        &remote,
        "output",
        &project.join("empty"),
        "v1.0.0",
    )
    .unwrap();
    assert!(
        proj::verify_remote_integrity("archive", &configuration(&remote, InspectStrategy::File))
            .is_ok()
    );
}
