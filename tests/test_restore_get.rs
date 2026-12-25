//! `proj restore` and `proj get` (projr 0.9 `projr_restore`, `projr_get_local`,
//! `projr_get_github`): real local builds, and a loopback GitHub fixture.
use camino::{Utf8Path, Utf8PathBuf};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proj"));
    command.current_dir(root);
    for (key, _) in std::env::vars_os() {
        let text = key.to_string_lossy().to_ascii_uppercase();
        if text.starts_with("GIT_")
            || text.starts_with("GH_")
            || text.starts_with("GITHUB_")
            || text.starts_with("PROJR_")
            || text.starts_with("PROJCLI_")
            || text == "QUARTO_PROFILE"
        {
            command.env_remove(key);
        }
    }
    command
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join(".no-global-gitconfig"))
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}
fn proj(root: &Path, args: &[&str]) -> Output {
    command(root)
        .args(["--project"])
        .arg(root)
        .args(args)
        .output()
        .unwrap()
}
#[track_caller]
fn success(output: Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or(serde_json::Value::Null)
}
#[track_caller]
fn failure(output: Output) -> String {
    assert!(!output.status.success(), "unexpected success");
    String::from_utf8_lossy(&output.stderr).into_owned()
}
fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut result = BTreeMap::new();
    if !root.exists() {
        return result;
    }
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if path.is_dir() {
            for (child, bytes) in files(&path) {
                result.insert(format!("{name}/{child}"), bytes);
            }
        } else {
            result.insert(name, fs::read(path).unwrap());
        }
    }
    result
}
fn project(dest_path: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("analysis");
    fs::create_dir_all(root.join("input/sub")).unwrap();
    fs::create_dir(root.join("results")).unwrap();
    fs::write(root.join("VERSION"), "v1.2.3\n").unwrap();
    fs::write(root.join("input/data.csv"), "abc").unwrap();
    fs::write(root.join("input/sub/notes.txt"), "nested").unwrap();
    fs::write(root.join("results/result.txt"), "first").unwrap();
    fs::write(
        root.join("_projr.yml"),
        format!(
            "directories:\n  raw-data: {{path: input}}\n  output: {{path: results}}\nbuild:\n  scripts: []\n  git: false\n  restrictions: {{not_behind_remote: false}}\n  dest: [arch]\nremotes:\n  local:\n    arch:\n      path: {dest_path}\n      content: [raw-data, output]\n      send: {{inspect: file}}\n"
        ),
    )
    .unwrap();
    (temporary, root)
}
fn build(root: &Path) {
    success(proj(root, &["build", "--non-interactive"]));
}

#[test]
fn newer_diagnostics_do_not_hide_the_archive_base_or_recorded_destination() {
    let (_temporary, root) = project("store/@uuid");
    build(&root);
    let failures = root.join(".projr/logs/local-failures");
    fs::create_dir_all(&failures).unwrap();
    for n in 0..100 {
        let id = format!("attempt-{n:024}");
        let record = serde_json::json!({
            "schema_version": 1, "attempt_id": id, "started_at": "2100-01-01T00:00:00Z",
            "recorded_at": "2100-01-01T00:00:00Z", "stage": "preflight", "status": "failed",
            "distribution_may_have_started": false
        });
        fs::write(failures.join(format!("{id}.json")), record.to_string()).unwrap();
    }
    let page = success(proj(&root, &["--machine", "history", "--limit", "100"]));
    let entries = page["result"]["history"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 100);
    assert!(entries.iter().all(|entry| entry["local_only"] == true));
    fs::remove_dir_all(root.join("input")).unwrap();
    success(proj(
        &root,
        &[
            "restore",
            "--version",
            "1.2.4",
            "--destination",
            "local:arch",
        ],
    ));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");

    // Check the populated archive from the development successor checkout.
    let archive = fs::read_dir(root.join("store"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    let config_path = root.join("_projr.yml");
    let config = fs::read_to_string(&config_path)
        .unwrap()
        .replace("@uuid", archive.to_str().unwrap())
        .replace("not_behind_remote: false", "not_behind_remote: true");
    fs::write(config_path, config).unwrap();
    build(&root);
}

#[test]
fn restore_reads_recorded_uuid_destination_verifies_md5_and_stages_before_replacing() {
    let (_temporary, root) = project("store/@uuid");
    build(&root);
    let store: Vec<_> = fs::read_dir(root.join("store")).unwrap().collect();
    assert_eq!(store.len(), 1, "one @uuid destination");
    let uuid_dir = store[0].as_ref().unwrap().path();
    let expected = files(&root.join("input"));

    // Default labels are every raw directory; the recorded @uuid path is used.
    fs::remove_dir_all(root.join("input")).unwrap();
    let value = success(proj(
        &root,
        &["--machine", "restore", "--destination", "local:arch"],
    ));
    let result = &value["result"]["restore"];
    assert_eq!(result["version"], "v1.2.4");
    assert_eq!(result["source"], "local:arch");
    assert_eq!(result["labels"][0]["label"], "raw-data");
    assert_eq!(result["labels"][0]["status"], "installed");
    assert_eq!(result["labels"].as_array().unwrap().len(), 1);
    assert_eq!(files(&root.join("input")), expected);

    // Local changes and extra files are errors without --clear.
    fs::write(root.join("input/data.csv"), "edited").unwrap();
    let error = failure(proj(&root, &["restore", "--destination", "local:arch"]));
    assert!(error.contains("differ from v1.2.4"), "{error}");
    assert!(error.contains("--clear"), "{error}");
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"edited");
    fs::write(root.join("input/data.csv"), "abc").unwrap();
    fs::write(root.join("input/extra.txt"), "extra").unwrap();
    failure(proj(&root, &["restore", "--destination", "local:arch"]));
    assert!(root.join("input/extra.txt").exists());
    success(proj(
        &root,
        &["restore", "--destination", "local:arch", "--clear"],
    ));
    assert_eq!(files(&root.join("input")), expected);

    // A corrupt archive file never replaces the local directory.
    fs::write(root.join("input/data.csv"), "edited").unwrap();
    let archived = uuid_dir.join("raw-data/v1.2.4/data.csv");
    fs::write(&archived, "corrupt").unwrap();
    let error = failure(proj(
        &root,
        &["restore", "--destination", "local:arch", "--clear"],
    ));
    assert!(error.contains("No matching files for raw-data"), "{error}");
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"edited");
    assert!(
        root.parent()
            .unwrap()
            .read_dir()
            .unwrap()
            .chain(root.read_dir().unwrap())
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".projr-get-")),
        "staging is removed after a failure"
    );
    fs::write(&archived, "abc").unwrap();
    fs::write(root.join("input/data.csv"), "abc").unwrap();

    // A matching directory needs no remote at all.
    fs::remove_dir_all(root.join("store")).unwrap();
    let value = success(proj(
        &root,
        &["--machine", "restore", "--destination", "local:arch"],
    ));
    assert_eq!(
        value["result"]["restore"]["labels"][0]["status"],
        "verified"
    );
    assert!(value["result"]["restore"]["source"].is_null());

    // The destination is only consulted when a label needs files.
    fs::remove_file(root.join("input/data.csv")).unwrap();
    let error = failure(proj(&root, &["restore", "--destination", "local:none"]));
    assert!(error.contains("Unknown local remote: none"), "{error}");
    let error = failure(proj(&root, &["restore", "--label", "missing"]));
    assert!(error.contains("not declared"), "{error}");
}

#[test]
fn restore_takes_the_build_writer_claim() {
    let (_temporary, root) = project("store");
    build(&root);
    fs::remove_dir_all(root.join("input")).unwrap();
    let claim = root.join(".projr/build.lock");
    fs::write(&claim, "held by a running build").unwrap();
    let error = failure(proj(&root, &["restore", "--destination", "local:arch"]));
    assert!(error.contains("another build or restore"), "{error}");
    assert!(!root.join("input").exists(), "nothing restored");
    assert_eq!(fs::read(&claim).unwrap(), b"held by a running build");

    fs::remove_file(&claim).unwrap();
    success(proj(&root, &["restore", "--destination", "local:arch"]));
    assert!(root.join("input/data.csv").exists());
    assert!(!claim.exists(), "the claim is released");
}

#[test]
fn restore_undoes_clear_when_recovered_manifest_cannot_be_recorded() {
    let (_temporary, root) = project("store");
    build(&root);
    fs::remove_file(root.join(".projr/manifests/FORMAT")).unwrap();
    fs::write(root.join("input/data.csv"), "edited").unwrap();
    fs::write(root.join("input/extra"), "user").unwrap();
    let before = files(&root);
    let error = failure(proj(
        &root,
        &[
            "restore",
            "--destination",
            "local:arch",
            "--version",
            "1.2.4",
            "--clear",
        ],
    ));
    assert!(error.contains("existing index"), "{error}");
    assert_eq!(files(&root), before);
    assert!(no_staging_left(&root));
}

#[test]
fn restore_refuses_a_native_alias_of_an_empty_directory_at_a_file_target() {
    let (_temporary, root) = project("store");
    build(&root);
    fs::remove_file(root.join(".projr/manifests/FORMAT")).unwrap();
    let input = root.join("input");
    fs::remove_file(input.join("data.csv")).unwrap();
    fs::create_dir(input.join("Data.csv")).unwrap();
    fs::write(input.join("extra"), "user").unwrap();
    let alias = input.join("data.csv").exists();
    let before = files(&root);
    let error = failure(proj(
        &root,
        &[
            "restore",
            "--destination",
            "local:arch",
            "--version",
            "1.2.4",
            "--clear",
        ],
    ));

    // Path lookup alone cannot distinguish Data.csv from data.csv on a case-insensitive volume.
    let mut names: Vec<_> = fs::read_dir(&input)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["Data.csv", "extra", "sub"]);
    assert!(input.join("Data.csv").is_dir());
    assert_eq!(files(&root), before);
    assert!(no_staging_left(&root));
    if alias {
        assert!(
            error.contains("Ambiguous native filesystem alias"),
            "{error}"
        );
    } else {
        assert!(error.contains("existing index"), "{error}");
    }
}

#[cfg(unix)]
#[test]
fn restore_undoes_clear_and_manifest_recovery_when_version_sync_fails() {
    use std::os::unix::fs::PermissionsExt;
    for store in [
        "intact",
        "description",
        "missing-list",
        "mixed",
        "partial",
        "absent",
        "nested",
        "importing",
        "unready",
    ] {
        let (_temporary, root) = project("store");
        // Staging beside the destination must still work with a read-only root.
        fs::create_dir(root.join("tree")).unwrap();
        fs::rename(root.join("input"), root.join("tree/input")).unwrap();
        let config = root.join("_projr.yml");
        fs::write(
            &config,
            fs::read_to_string(&config)
                .unwrap()
                .replace("path: input", "path: tree/input"),
        )
        .unwrap();
        let other = root.join("tree/other/data.csv");
        if store == "mixed" {
            fs::create_dir_all(other.parent().unwrap()).unwrap();
            fs::write(&other, "second").unwrap();
            fs::write(
                &config,
                fs::read_to_string(&config)
                    .unwrap()
                    .replace("  output:", "  raw-other: {path: tree/other}\n  output:")
                    .replace("[raw-data, output]", "[raw-data, raw-other, output]"),
            )
            .unwrap();
        }
        build(&root);
        let manifests = root.join(".projr/manifests");
        let mut missing_list = None;
        match store {
            "missing-list" | "mixed" => {
                if store == "mixed" {
                    fs::remove_dir_all(manifests.join("raw-other")).unwrap();
                    fs::write(&other, "edited second").unwrap();
                }
                let store = Utf8Path::from_path(&manifests).unwrap();
                let index = proj::manifest_store::read_index(store, Some("raw-data")).unwrap();
                let path = store.join(proj::manifest_store::snapshot_path(&index[0]));
                missing_list = Some((path.clone(), fs::read(&path).unwrap()));
                fs::remove_file(path).unwrap();
            }
            "absent" | "unready" => fs::remove_dir_all(&manifests).unwrap(),
            "partial" | "nested" | "importing" => {
                fs::remove_dir_all(manifests.join("raw-data")).unwrap()
            }
            _ => {}
        }
        // Rollback must remove the archive's actual list even when its spelling differs.
        if store == "partial" {
            let remote = Utf8Path::from_path(&root).unwrap().join("store/manifests");
            let bytes = format!(
                "fn,hash\r\ndata.csv,md5:{:x}\r\nsub/notes.txt,md5:{:x}\r\n",
                md5::compute(b"abc"),
                md5::compute(b"nested")
            );
            replace_list(&remote, "raw-data", &bytes);
        }
        if store == "importing" {
            fs::write(manifests.join("FORMAT"), "importing\n").unwrap();
            fs::write(manifests.join(".gitattributes"), "user rule\n").unwrap();
            fs::write(
                root.join("manifest.csv"),
                "label,fn,version,hash\nlegacy,,v1.0,\n",
            )
            .unwrap();
        }
        let protected = match store {
            "partial" | "mixed" => Some(manifests.join("output")),
            "nested" | "importing" => Some(manifests.join("raw-data/notes")),
            "unready" => Some(manifests.join("unrelated")),
            _ => None,
        };
        let evidence = protected.as_ref().map(|dir| {
            fs::create_dir_all(dir).unwrap();
            let path = dir.join("keep");
            fs::write(&path, "other evidence").unwrap();
            (
                path.clone(),
                identity(&path),
                fs::metadata(dir).unwrap().permissions(),
            )
        });
        let input = root.join("tree/input");
        let data = input.join("data.csv");
        fs::write(&data, "edited").unwrap();
        fs::write(input.join("extra"), "user").unwrap();
        fs::remove_file(root.join("VERSION")).unwrap();
        // A stale DESCRIPTION requires a write before VERSION creation.
        let previous = if store == "description" {
            "1.2.3"
        } else {
            "1.2.4"
        };
        fs::write(
            root.join("DESCRIPTION"),
            format!("Package: example\r\nVersion: {previous}\r\n"),
        )
        .unwrap();
        let before = files(&root);
        let original = identity(&data);
        let args = [
            "restore",
            "--destination",
            "local:arch",
            "--version",
            "1.2.4",
            "--clear",
        ];
        let mode = fs::metadata(&root).unwrap().permissions();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o555)).unwrap();
        let probe = root.join("probe");
        if fs::write(&probe, "").is_ok() {
            fs::set_permissions(&root, mode).unwrap();
            return;
        }
        if let Some(dir) = &protected {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
        }
        let result = proj(&root, &args);
        fs::set_permissions(&root, mode).unwrap();
        if let (Some(dir), Some((path, before, mode))) = (protected, evidence) {
            let permissions = fs::metadata(&dir).unwrap().permissions();
            fs::set_permissions(dir, mode).unwrap();
            assert_eq!(permissions.mode() & 0o777, 0o555);
            assert_eq!(identity(&path), before);
        }
        let error = failure(result);
        assert!(error.contains("Permission denied"), "{error}");
        assert!(error.contains("destination change"), "{error}");
        assert!(!error.contains("restoration also failed"), "{error}");
        assert_eq!(files(&root), before, "{store}");
        assert_eq!(manifests.exists(), store != "absent");
        assert!(!manifests.join("legacy").exists());
        if matches!(store, "partial" | "unready") {
            assert!(!manifests.join("raw-data").exists());
        }
        if store == "mixed" {
            assert!(!manifests.join("raw-other").exists());
        }
        assert_eq!(identity(&data), original);
        assert!(no_staging_left(&input));
        success(proj(&root, &args));
        assert_eq!(fs::read(&data).unwrap(), b"abc");
        assert!(!input.join("extra").exists());
        assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.4\n");
        assert_eq!(
            fs::read(root.join("DESCRIPTION")).unwrap(),
            b"Package: example\r\nVersion: 1.2.4\r\n"
        );
        assert!(manifests.join("raw-data/versions.csv").is_file());
        if store == "mixed" {
            assert_eq!(fs::read(other).unwrap(), b"second");
            assert!(manifests.join("raw-other/versions.csv").is_file());
        }
        if let Some((path, bytes)) = missing_list {
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
    }
}

#[test]
fn restore_seeds_version_under_its_claim_with_the_selected_description_policy() {
    let (_temporary, root) = project("store");
    build(&root);
    let version = root.join("VERSION");
    let description = root.join("DESCRIPTION");
    fs::write(&description, "Package: example\nVersion: 9.9.9\n").unwrap();
    fs::write(
        root.join("_projr-keep.yml"),
        "settings: {sync-description-version: false}\n",
    )
    .unwrap();
    fs::remove_file(&version).unwrap();
    success(proj(
        &root,
        &["restore", "--version", "1.2.4", "--profile", "keep"],
    ));
    assert_eq!(fs::read(&version).unwrap(), b"v1.2.4\n");
    assert_eq!(
        fs::read(&description).unwrap(),
        b"Package: example\nVersion: 9.9.9\n"
    );

    fs::remove_file(&version).unwrap();
    success(proj(&root, &["restore", "--version", "1.2.4"]));
    assert_eq!(fs::read(&version).unwrap(), b"v1.2.4\n");
    assert_eq!(
        fs::read(&description).unwrap(),
        b"Package: example\nVersion: 1.2.4\n"
    );
    assert!(!root.join(".projr/build.lock").exists());
}

#[test]
fn restore_rejects_metadata_destinations_before_clearing_another_label() {
    let (_temporary, root) = project("store");
    fs::remove_file(root.join("VERSION")).unwrap();
    fs::write(
        root.join("manifest.csv"),
        "label,fn,version,hash\nraw-a,,v1.2.4,\nraw-b,,v1.2.4,\n",
    )
    .unwrap();
    for path in [
        "VERSION",
        "DESCRIPTION",
        "VERSION/sub",
        "DESCRIPTION/sub",
        "version/sub",
        "Description/sub",
        #[cfg(unix)]
        "VERSION/../new",
        #[cfg(unix)]
        "DESCRIPTION/../new",
        #[cfg(unix)]
        "version/sub/../../new",
    ] {
        fs::write(
            root.join("_projr.yml"),
            format!("directories:\n  raw-a: {{path: input}}\n  raw-b: {{path: {path}}}\n"),
        )
        .unwrap();
        let before = files(&root);
        let message = failure(proj(&root, &["restore", "--version", "1.2.4", "--clear"]));
        assert!(message.contains("protected restore directory"), "{message}");
        assert_eq!(files(&root), before);
        assert!(!root.join(path.split('/').next().unwrap()).exists());
        assert!(!root.join(".projr/build.lock").exists());
    }
}

#[test]
fn restore_checks_missing_version_before_clearing_inputs() {
    let (_temporary, root) = project("store");
    fs::remove_file(root.join("VERSION")).unwrap();
    for (version, description, error) in [
        ("1.2", "Version: 9.9.9\n", "Could not parse version"),
        ("1.2.3.4.5", "Version: 9.9.9\n", "Could not parse version"),
        ("1.2.3", "invalid DCF\n", "Invalid DESCRIPTION field"),
    ] {
        fs::write(
            root.join("manifest.csv"),
            format!("label,fn,version,hash\nraw-data,,v{version},\n"),
        )
        .unwrap();
        fs::write(root.join("DESCRIPTION"), description).unwrap();
        let before = files(&root);
        let message = failure(proj(&root, &["restore", "--version", version, "--clear"]));
        assert!(message.contains(error), "{message}");
        assert_eq!(files(&root), before);
    }
    #[cfg(unix)]
    {
        let path = root.join("VERSION");
        std::os::unix::fs::symlink("absent", &path).unwrap();
        let before = files(&root.join("input"));
        let message = failure(proj(&root, &["restore", "--version", "1.2.3", "--clear"]));
        assert!(message.contains("symlink"), "{message}");
        assert_eq!(files(&root.join("input")), before);
        assert_eq!(fs::read_link(path).unwrap(), Path::new("absent"));
    }
}

#[cfg(unix)]
#[test]
fn restore_protects_live_version_metadata_links_before_clearing_inputs() {
    for (name, bytes) in [
        ("VERSION", "v1.2.4\n"),
        ("DESCRIPTION", "Package: example\nVersion: 1.2.4\n"),
    ] {
        let (_temporary, root) = project("store");
        fs::write(
            root.join("manifest.csv"),
            "label,fn,version,hash\nraw-data,,v1.2.4,\n",
        )
        .unwrap();
        fs::write(root.join("VERSION"), "v1.2.4\n").unwrap();
        let link = root.join(name);
        if link.exists() {
            fs::remove_file(&link).unwrap();
        }
        fs::write(root.join("input/current"), bytes).unwrap();
        fs::write(root.join("outside"), bytes).unwrap();
        std::os::unix::fs::symlink("input/sub/../../outside", root.join("chain")).unwrap();
        std::os::unix::fs::symlink("input/sub", root.join("redirect")).unwrap();
        let args = ["restore", "--version", "1.2.4", "--clear"];
        let before = files(&root.join("input"));
        for target in [
            "input/current",
            "input/sub/../../outside",
            "chain",
            "redirect/../../outside",
        ] {
            std::os::unix::fs::symlink(target, &link).unwrap();
            assert_eq!(fs::read_to_string(&link).unwrap(), bytes);
            let message = failure(proj(&root, &args));
            assert!(
                message.contains("protected restore directory"),
                "{target}: {message}"
            );
            assert_eq!(files(&root.join("input")), before);
            assert_eq!(fs::read_link(&link).unwrap(), Path::new(target));
            assert_eq!(fs::read_to_string(&link).unwrap(), bytes);
            assert!(!root.join(".projr/build.lock").exists());
            fs::remove_file(&link).unwrap();
        }

        for (target, selection) in [
            ("outside", &["restore", "--clear"][..]),
            ("results/../outside", &args),
        ] {
            fs::write(root.join("input/current"), "edit").unwrap();
            std::os::unix::fs::symlink(target, &link).unwrap();
            success(proj(&root, selection));
            assert!(files(&root.join("input")).is_empty());
            assert_eq!(fs::read_to_string(&link).unwrap(), bytes);
            fs::remove_file(&link).unwrap();
        }
    }
}

#[cfg(unix)]
#[test]
fn version_links_do_not_hide_invalid_authority_or_allow_writes() {
    let (_temporary, root) = project("store");
    build(&root);
    let version = root.join("VERSION");
    let target = root.join("outside");
    let input = root.join("input/data.csv");
    fs::write(&input, "edited").unwrap();
    fs::remove_file(&version).unwrap();
    std::os::unix::fs::symlink("outside", &version).unwrap();
    for value in [None, Some("broken")] {
        if let Some(value) = value {
            fs::write(&target, value).unwrap();
        }
        failure(proj(
            &root,
            &["restore", "--destination", "local:arch", "--clear"],
        ));
        assert_eq!(fs::read(&input).unwrap(), b"edited");
    }
    fs::write(&target, "v1.2.4").unwrap();
    failure(proj(&root, &["build"]));
    failure(proj(&root, &["version", "set", "2.0.0"]));
    assert_eq!(fs::read_link(&version).unwrap(), Path::new("outside"));
    assert_eq!(fs::read(&target).unwrap(), b"v1.2.4");
}

#[test]
fn restore_falls_back_to_an_identical_snapshot_and_restores_several_labels() {
    let (_temporary, root) = project("store");
    build(&root);
    fs::write(root.join("results/result.txt"), "second").unwrap();
    build(&root);
    // Raw data did not change; remove its newer archive, if one was written, so
    // only the identical v1.2.4 snapshot remains.
    let newer = root.join("store/raw-data/v1.2.5");
    if newer.exists() {
        fs::remove_dir_all(&newer).unwrap();
    }
    let raw = files(&root.join("input"));
    let output = files(&root.join("results"));
    fs::remove_dir_all(root.join("input")).unwrap();
    fs::remove_dir_all(root.join("results")).unwrap();
    let value = success(proj(
        &root,
        &[
            "--machine",
            "restore",
            "--destination",
            "local:arch",
            "--label",
            "raw-data,output",
        ],
    ));
    assert_eq!(value["result"]["restore"]["version"], "v1.2.5");
    assert_eq!(files(&root.join("input")), raw);
    assert_eq!(files(&root.join("results")), output);
    // An explicit older version restores that build's files.
    let value = success(proj(
        &root,
        &[
            "--machine",
            "restore",
            "--destination",
            "local:arch",
            "--label",
            "output",
            "--version",
            "1.2.4",
            "--clear",
        ],
    ));
    assert_eq!(value["result"]["restore"]["version"], "v1.2.4");
    assert_eq!(fs::read(root.join("results/result.txt")).unwrap(), b"first");
}

#[test]
fn restore_rejects_a_checksum_valid_snapshot_with_an_invalid_file_row() {
    let (_temporary, root) = project("store");
    build(&root);
    let store = Utf8Path::from_path(&root).unwrap().join("store/manifests");
    let mut entries = proj::manifest_store::read_index(&store, Some("raw-data")).unwrap();
    assert_eq!(entries.len(), 1);
    let invalid =
        proj::manifest_store::encode_files(&[("directory/", "900150983cd24fb0d6963f7d28e17f72")]);
    entries[0].snapshot = proj::manifest_store::sha256_hex(&invalid);
    fs::write(
        store.join(proj::manifest_store::snapshot_path(&entries[0])),
        invalid,
    )
    .unwrap();
    fs::write(
        store.join("raw-data/versions.csv"),
        proj::manifest_store::encode_index(&entries),
    )
    .unwrap();

    let input = root.join("input/data.csv");
    fs::write(&input, b"local change").unwrap();
    let error = failure(proj(
        &root,
        &["restore", "--destination", "local:arch", "--clear"],
    ));
    assert!(error.contains("Unsafe manifest filename"), "{error}");
    assert_eq!(fs::read(&input).unwrap(), b"local change");
}

#[test]
fn get_local_uses_the_producer_version_without_build_history() {
    let (temporary, root) = project("store");
    fs::write(
        root.join("manifest.csv"),
        "label,fn,version,hash\noutput,result.txt,v1.2.3,8b04d5e3775d298e78455efc5ca404d5\n",
    )
    .unwrap();
    let consumer = temporary.path().join("consumer");
    fs::create_dir(&consumer).unwrap();
    let out = consumer.join("downloads");
    let get = |extra: &[&str]| {
        command(&consumer)
            .args(["--machine", "--project"])
            .arg(&consumer)
            .args(["get", "local", "--path"])
            .arg(&root)
            .arg("--out")
            .arg(&out)
            .args(extra)
            .output()
            .unwrap()
    };
    assert_eq!(success(get(&[]))["result"]["get"]["version"], "v1.2.3");
    let result = out.join("output/result.txt");
    assert_eq!(fs::read(&result).unwrap(), b"first");

    fs::write(&result, "local edit").unwrap();
    fs::write(root.join("VERSION"), "v1.2.3-rc.2").unwrap();
    let error = failure(get(&["--overwrite"]));
    assert!(error.contains("VERSION"), "{error}");
    assert_eq!(fs::read(&result).unwrap(), b"local edit");
}

#[test]
fn get_local_copies_verified_directories_from_another_analysis() {
    let (temporary, root) = project("store");
    build(&root);
    let consumer = temporary.path().canonicalize().unwrap().join("consumer");
    fs::create_dir(&consumer).unwrap();
    let out = consumer.join("downloads");
    let value = success(
        command(&consumer)
            .args(["--machine", "--project"])
            .arg(&consumer)
            .args(["get", "local", "--path"])
            .arg(&root)
            .arg("--out")
            .arg(&out)
            .output()
            .unwrap(),
    );
    let result = &value["result"]["get"];
    assert_eq!(result["version"], "v1.2.4");
    assert_eq!(files(&out.join("raw-data")), files(&root.join("input")));
    assert_eq!(files(&out.join("output")), files(&root.join("results")));

    // Changed output requires --overwrite; matching files are reused either way.
    fs::write(out.join("output/result.txt"), "local edit").unwrap();
    let get = |extra: &[&str]| {
        command(&consumer)
            .args(["--project"])
            .arg(&consumer)
            .args(["get", "local", "--label", "output", "--path"])
            .arg(&root)
            .arg("--out")
            .arg(&out)
            .args(extra)
            .output()
            .unwrap()
    };
    let error = failure(get(&[]));
    assert!(error.contains("--overwrite"), "{error}");
    assert_eq!(
        fs::read(out.join("output/result.txt")).unwrap(),
        b"local edit"
    );
    success(get(&["--overwrite"]));
    assert_eq!(fs::read(out.join("output/result.txt")).unwrap(), b"first");

    // The producer's own directories cannot be a destination.
    let error = failure(
        command(&consumer)
            .args(["--project"])
            .arg(&consumer)
            .args(["get", "local", "--path"])
            .arg(&root)
            .arg("--out")
            .arg(root.join("input"))
            .output()
            .unwrap(),
    );
    assert!(error.contains("overlaps the source"), "{error}");
    // A non-root path is not a producing analysis.
    let error = failure(
        command(&consumer)
            .args(["--project"])
            .arg(&consumer)
            .args(["get", "local", "--path"])
            .arg(root.join("input"))
            .output()
            .unwrap(),
    );
    assert!(error.contains("root of the producing"), "{error}");

    // A registered remote of the current project, with an explicit version.
    let remote_out = temporary.path().canonicalize().unwrap().join("remote-out");
    let value = success(
        command(&root)
            .args(["--machine", "--project"])
            .arg(&root)
            .args([
                "get",
                "local",
                "--remote",
                "arch",
                "--label",
                "raw-data",
                "--version",
                "v1.2.4",
                "--out",
            ])
            .arg(&remote_out)
            .output()
            .unwrap(),
    );
    assert_eq!(value["result"]["get"]["version"], "v1.2.4");
    assert_eq!(
        files(&remote_out.join("raw-data")),
        files(&root.join("input"))
    );

    // Only the producer has the payload and only its archive has the tagged list.
    let producer = Utf8Path::from_path(&root).unwrap();
    let bytes = format!(
        "fn,hash\r\nresult.txt,sha256:{}\r\n",
        proj::manifest_store::sha256_hex(b"first")
    );
    let list = replace_list(&producer.join(".projr/manifests"), "output", &bytes);
    fs::remove_file(&list).unwrap();
    replace_list(&producer.join("store/manifests"), "output", &bytes);
    fs::remove_dir_all(root.join("store/output/v1.2.4")).unwrap();
    fs::remove_dir_all(out.join("output")).unwrap();
    success(get(&[]));
    assert_eq!(files(&out.join("output")), files(&root.join("results")));
    assert!(!list.exists());
}

#[test]
fn directory_source_and_position_are_removed() {
    let (_temporary, root) = project("store");
    let config = fs::read_to_string(root.join("_projr.yml")).unwrap();
    fs::write(
        root.join("_projr.yml"),
        config.replace(
            "raw-data: {path: input}",
            "raw-data: {path: input, source: {local: arch}}",
        ),
    )
    .unwrap();
    let error = failure(proj(&root, &["restore"]));
    assert!(
        error.contains("directories.raw-data.source is no longer supported")
            && error.contains("build.source"),
        "{error}"
    );
    let help = proj(&root, &["remote", "restore", "--help"]);
    assert!(!String::from_utf8_lossy(&help.stdout).contains("--position"));
}

struct Server {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Server {
    /// Serves exact `path?query` routes; asset downloads by numeric ID.
    fn start(routes: BTreeMap<String, (u16, Vec<u8>)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, halt) = (requests.clone(), stop.clone());
        let worker = thread::spawn(move || {
            while !halt.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(value) => value,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                stream.set_nonblocking(false).unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    head.push(byte[0]);
                }
                let text = String::from_utf8(head).unwrap();
                let mut first = text.lines().next().unwrap().split_whitespace();
                let method = first.next().unwrap().to_owned();
                let path = first.next().unwrap().to_owned();
                assert_eq!(method, "GET", "restore and get are read-only");
                seen.lock().unwrap().push(path.clone());
                let authorization = text
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(key, _)| key.eq_ignore_ascii_case("authorization"))
                    .map(|(_, value)| value.trim());
                let (status, body) = if authorization == Some("Bearer fixture-token") {
                    routes.get(&path).cloned().unwrap_or((404, b"{}".to_vec()))
                } else {
                    (401, b"{}".to_vec())
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        Self {
            base,
            requests,
            stop,
            thread: Some(worker),
        }
    }
    fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
        self.requests.lock().unwrap().clone()
    }
}

/// A Release fixture: assets keyed by name, with IDs from 1.
fn release(tag: &str, assets: &[(&str, Vec<u8>)]) -> BTreeMap<String, (u16, Vec<u8>)> {
    let mut routes = BTreeMap::new();
    routes.insert(
        format!("/repos/owner/repo/releases/tags/{tag}"),
        (
            200,
            serde_json::json!({"id": 7, "tag_name": tag})
                .to_string()
                .into_bytes(),
        ),
    );
    let listing: Vec<_> = assets
        .iter()
        .enumerate()
        .map(|(i, (name, bytes))| serde_json::json!({"id": i + 1, "name": name, "size": bytes.len()}))
        .collect();
    routes.insert(
        "/repos/owner/repo/releases/7/assets?per_page=100&page=1".into(),
        (200, serde_json::to_vec(&listing).unwrap()),
    );
    for (i, (_, bytes)) in assets.iter().enumerate() {
        routes.insert(
            format!("/repos/owner/repo/releases/assets/{}", i + 1),
            (200, bytes.clone()),
        );
    }
    routes
}
fn zip_of(directory: &Path) -> Vec<u8> {
    let (zip, _) =
        proj::github_zip::directory_zip(Utf8Path::from_path(directory).unwrap()).unwrap();
    fs::read(zip.path()).unwrap()
}
fn fixture_git(root: &Utf8Path, args: &[&str]) {
    let mut git = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            git.env_remove(key);
        }
    }
    let status = git
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join(".no-global-gitconfig"))
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args)
        .status()
        .unwrap();
    assert!(status.success());
}
/// A checkout at v1.2.4 whose manifest store records `raw-data` as `files`.
fn github_project(files: &[(&str, &str)]) -> (tempfile::TempDir, Utf8PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let root =
        Utf8PathBuf::from_path_buf(temporary.path().canonicalize().unwrap().join("checkout"))
            .unwrap();
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("VERSION"), "v1.2.4\n").unwrap();
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  raw-data: {path: input}\n  output: {path: results}\nbuild:\n  scripts: []\n  git: false\n",
    )
    .unwrap();
    record(&root.join(".projr/manifests"), files);
    fixture_git(&root, &["init", "--quiet"]);
    fixture_git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://127.0.0.1/owner/repo.git",
        ],
    );
    (temporary, root)
}
fn record(store: &Utf8Path, files: &[(&str, &str)]) {
    let rows: Vec<_> = files
        .iter()
        .map(|(name, bytes)| proj::manifest::ManifestRow {
            label: "raw-data".into(),
            r#fn: (*name).into(),
            version: "v1.2.4".into(),
            hash: format!("{:x}", md5::compute(bytes)),
        })
        .collect();
    proj::manifest_store::write(store, &rows, None, false).unwrap();
}
fn manifest_zip(files: &[(&str, &str)]) -> Vec<u8> {
    let temporary = tempfile::tempdir().unwrap();
    let base = Utf8PathBuf::from_path_buf(temporary.path().canonicalize().unwrap()).unwrap();
    record(&base.join("manifests"), files);
    let zip =
        proj::github_zip::metadata_zip(&base, proj::github_zip::MetadataKind::Manifest).unwrap();
    fs::read(zip.path()).unwrap()
}
fn github(server: &Server, root: &Path, args: &[&str]) -> Output {
    command(root)
        .env("GITHUB_API_URL", &server.base)
        .env("GITHUB_PAT", "fixture-token")
        .env("GITHUB_PAT_FOREIGN", "foreign-fixture")
        .args(["--project"])
        .arg(root)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn restore_from_github_archive_checks_manifests_and_disagreement() {
    let wanted = [("data.csv", "abc"), ("sub/notes.txt", "nested")];
    let payload = tempfile::tempdir().unwrap();
    fs::create_dir_all(payload.path().join("sub")).unwrap();
    fs::write(payload.path().join("data.csv"), "abc").unwrap();
    fs::write(payload.path().join("sub/notes.txt"), "nested").unwrap();
    let payload_zip = zip_of(&payload.path().canonicalize().unwrap());

    let (_temporary, root) = github_project(&wanted);
    let server = Server::start(release(
        "archive",
        &[
            ("manifest.zip", manifest_zip(&wanted)),
            ("raw-data-v1.2.4.zip", payload_zip.clone()),
        ],
    ));
    let value = success(github(
        &server,
        root.as_std_path(),
        &["--machine", "restore"],
    ));
    assert_eq!(
        value["result"]["restore"]["source"],
        "github:owner/repo@archive"
    );
    assert_eq!(
        fs::read(root.join("input/sub/notes.txt")).unwrap(),
        b"nested"
    );
    let requests = server.finish();
    assert!(
        requests
            .iter()
            .all(|path| path.starts_with("/repos/owner/repo/releases/"))
    );

    // The checkout and the Release record different files for the same build.
    let (_temporary, root) = github_project(&[("data.csv", "other")]);
    let server = Server::start(release(
        "archive",
        &[
            ("manifest.zip", manifest_zip(&wanted)),
            ("raw-data-v1.2.4.zip", payload_zip.clone()),
        ],
    ));
    let error = failure(github(&server, root.as_std_path(), &["restore"]));
    assert!(
        error.contains("Sources disagree about raw-data at v1.2.4"),
        "{error}"
    );
    assert!(!root.join("input").exists());
    server.finish();

    // A Release without a manifest relies on the checkout's snapshot; a payload
    // that does not match it is rejected before installation.
    let (_temporary, root) = github_project(&[("data.csv", "different")]);
    let server = Server::start(release("v9", &[("raw-data-v1.2.4.zip", payload_zip)]));
    let error = failure(github(
        &server,
        root.as_std_path(),
        &["restore", "--destination", "v9"],
    ));
    assert!(
        error.contains("does not match the selected build snapshot"),
        "{error}"
    );
    assert!(!root.join("input").exists());
    server.finish();
}

fn flat_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let directory = tempfile::tempdir().unwrap();
    for (name, bytes) in files {
        fs::write(directory.path().join(name), bytes).unwrap();
    }
    zip_of(&directory.path().canonicalize().unwrap())
}

fn study_release() -> BTreeMap<String, (u16, Vec<u8>)> {
    study_release_with_payload("study-raw-data-v1.2.4.zip")
}

fn project_bundle(name: &str) -> Vec<u8> {
    let manifest = manifest_zip(&[("data.csv", name)]);
    let version = flat_zip(&[("VERSION", b"Project: v1.2.4\nraw-data: v1.2.4\n")]);
    flat_zip(&[("manifest.zip", &manifest), ("VERSION.zip", &version)])
}

fn study_release_with_payload(asset: &str) -> BTreeMap<String, (u16, Vec<u8>)> {
    release(
        "archive",
        &[
            ("study-projr.zip", project_bundle("study")),
            (asset, flat_zip(&[("data.csv", b"study")])),
            ("pilot-projr.zip", project_bundle("pilot")),
            (
                "pilot-raw-data-v1.2.4.zip",
                flat_zip(&[("data.csv", b"pilot")]),
            ),
        ],
    )
}

fn changed_registration() -> (tempfile::TempDir, Utf8PathBuf) {
    let (temporary, root) = github_project(&[("data.csv", "study")]);
    fs::remove_dir_all(root.join(".projr/manifests")).unwrap();
    fs::write(
        root.join("_projr.yml"),
        "directories: {raw-data: {path: input}}
remotes:
  github:
    reports: {repo: owner/repo, tag: archive, prefix: pilot}
",
    )
    .unwrap();
    fs::write(
        root.join(".projr/BUILDLOG.md"),
        "#### v1.2.4: release

**`projr` config**

```yaml
remotes:
  github:
    reports: {repo: owner/repo, tag: archive, prefix: study, token: foreign}
```

**Resolved archive destinations**

```yaml
github:
  reports: {repo: owner/repo, destination: archive}
```
",
    )
    .unwrap();
    (temporary, root)
}

/// Relevant fields from projr 0.27 R/buildlog.R .buildlog_add and .buildlog_get_destinations.
fn study_record() -> Vec<u8> {
    serde_json::to_vec_pretty(&serde_json::json!({
        "version": "v1.2.4",
        "yml": {
            "directories": {"raw-data": {"path":"input"}},
            "remotes": {"github": {"reports": {
                "repo":"owner/repo", "tag":"archive", "prefix":"study", "token":"foreign"
            }}}
        },
        "destinations": {"github":{"reports":{
            "title":"archive", "destination":"archive", "repo":"owner/repo",
            "prefix":"study", "transport":null
        }}}
    }))
    .unwrap()
}

fn assert_json_record_refused(root: &Utf8Path, server: Server, args: &[&str]) {
    let error = failure(github(&server, root.as_std_path(), args));
    assert!(
        error.contains("v1.2.4.json") && error.contains("unsupported"),
        "{error}"
    );
    assert!(
        !server
            .finish()
            .iter()
            .any(|path| path.contains("/releases/"))
    );
    assert!(!root.join("input/data.csv").exists());
    assert!(!root.join("copy/raw-data/data.csv").exists());
    assert!(!root.join(".projr/manifests").exists());
}

fn native_record_checkout() -> (tempfile::TempDir, Utf8PathBuf) {
    let (temp, root) = changed_registration();
    fs::remove_file(root.join(".projr/BUILDLOG.md")).unwrap();
    fs::create_dir(root.join(".projr/builds")).unwrap();
    fs::write(root.join(".projr/builds/v1.2.4.json"), study_record()).unwrap();
    (temp, root)
}

fn migrated_empty_checkout() -> (tempfile::TempDir, Utf8PathBuf) {
    let (temp, root) = native_record_checkout();
    fs::write(root.join("VERSION"), "v1.2.4-1\n").unwrap();
    fs::create_dir(root.join(".projr/legacy")).unwrap();
    fs::write(
        root.join(".projr/legacy/BUILDLOG.md"),
        "#### v1.2.3: previous\n",
    )
    .unwrap();
    proj::manifest_store::write(
        &root.join(".projr/manifests"),
        &[proj::manifest::ManifestRow {
            label: "raw-data".into(),
            r#fn: String::new(),
            version: "v1.2.3".into(),
            hash: String::new(),
        }],
        None,
        false,
    )
    .unwrap();
    (temp, root)
}

#[test]
fn local_get_never_overwrites_from_an_older_markdown_release() {
    let (temp, root) = migrated_empty_checkout();
    fs::write(
        root.join("_projr.yml"),
        "directories: {raw-data: {path: input}}\n",
    )
    .unwrap();
    let consumer = temp.path().join("consumer");
    fs::create_dir_all(consumer.join("raw-data")).unwrap();
    let edit = consumer.join("raw-data/local.csv");
    fs::write(&edit, "edited").unwrap();
    let result = command(&consumer)
        .arg("--project")
        .arg(&consumer)
        .args(["get", "local", "--path"])
        .arg(&root)
        .args(["--label", "raw-data", "--overwrite", "--out"])
        .arg(&consumer)
        .output()
        .unwrap();
    assert_eq!(fs::read(edit).unwrap(), b"edited");
    let error = failure(result);
    assert!(error.contains("v1.2.4"), "{error}");
}

#[test]
fn github_bundle_named_get_never_inherits_an_older_markdown_tag() {
    let (_temp, root) = migrated_empty_checkout();
    fs::write(
        root.join(".projr/legacy/BUILDLOG.md"),
        "#### v1.2.3: previous

**Resolved archive destinations**

```yaml
github: {reports: {destination: obsolete}}
```
",
    )
    .unwrap();
    let server = Server::start(study_release());
    let result = github(
        &server,
        root.as_std_path(),
        &["get", "github", "--remote", "reports", "--out", "copy"],
    );
    success(result);
    assert!(!server.finish().iter().any(|path| path.contains("obsolete")));
    assert_eq!(
        fs::read(root.join("copy/raw-data/data.csv")).unwrap(),
        b"pilot"
    );
}

#[test]
fn github_bundle_implicit_restore_never_clears_from_an_older_markdown_release() {
    let (_temp, root) = migrated_empty_checkout();
    fs::create_dir(root.join("input")).unwrap();
    fs::write(root.join("input/local.csv"), "edited").unwrap();
    let server = Server::start(BTreeMap::new());
    let result = github(
        &server,
        root.as_std_path(),
        &["restore", "--clear", "--destination", "github:reports"],
    );
    assert!(
        server
            .finish()
            .iter()
            .any(|path| path.ends_with("/tags/archive"))
    );
    assert_eq!(fs::read(root.join("input/local.csv")).unwrap(), b"edited");
    let error = failure(result);
    assert!(error.contains("v1.2.4"), "{error}");
}

#[test]
fn github_bundle_versioned_tag_override_keeps_the_recorded_repository() {
    let (_temp, root) = changed_registration();
    let log = root.join(".projr/BUILDLOG.md");
    let history = fs::read_to_string(&log).unwrap();
    fs::write(log, history.replace("repo: owner/repo, tag:", "tag:")).unwrap();
    fixture_git(
        &root,
        &[
            "remote",
            "set-url",
            "origin",
            "https://127.0.0.1/owner/fork.git",
        ],
    );
    for (out, tag) in [
        ("default", &[][..]),
        ("override", &["--tag", "archive"][..]),
    ] {
        let mut routes = study_release();
        routes.extend(
            study_release()
                .into_iter()
                .map(|(path, route)| (path.replace("owner/repo", "owner/fork"), route)),
        );
        let server = Server::start(routes);
        let mut args = vec![
            "get",
            "github",
            "--remote",
            "reports",
            "--version",
            "1.2.4",
            "--out",
            out,
        ];
        args.extend_from_slice(tag);
        let result = github(&server, root.as_std_path(), &args);
        let requests = server.finish();
        success(result);
        assert!(
            requests
                .iter()
                .all(|path| path.starts_with("/repos/owner/repo/")),
            "{requests:?}"
        );
        assert_eq!(
            fs::read(root.join(out).join("raw-data/data.csv")).unwrap(),
            b"study"
        );
    }
}

#[test]
fn github_bundle_unversioned_get_uses_the_current_repository() {
    let (_temp, root) = changed_registration();
    let file = root.join("_projr.yml");
    fs::write(
        &file,
        fs::read_to_string(&file)
            .unwrap()
            .replace("owner/repo", "owner/new"),
    )
    .unwrap();
    let mut routes = study_release();
    routes.extend(
        study_release()
            .into_iter()
            .map(|(path, route)| (path.replace("owner/repo", "owner/new"), route)),
    );
    let server = Server::start(routes);
    let result = github(
        &server,
        root.as_std_path(),
        &["get", "github", "--remote", "reports", "--out", "copy"],
    );
    let requests = server.finish();
    success(result);
    assert!(
        requests
            .iter()
            .all(|path| path.starts_with("/repos/owner/new/")),
        "{requests:?}"
    );
    assert_eq!(
        fs::read(root.join("copy/raw-data/data.csv")).unwrap(),
        b"pilot"
    );
}

#[test]
fn github_bundle_historical_inline_archive_does_not_inherit_the_active_prefix() {
    let (_temp, root) = changed_registration();
    fs::create_dir(root.join(".projr/legacy")).unwrap();
    let log = root.join(".projr/BUILDLOG.md");
    let recorded = fs::read_to_string(&log)
        .unwrap()
        .replace("remotes:", "build:");
    fs::write(root.join(".projr/legacy/BUILDLOG.md"), recorded).unwrap();
    fs::remove_file(log).unwrap();
    assert_study_restore(&root);
}

#[test]
fn github_bundle_json_record_blocks_registered_get_fallback() {
    let (_temp, root) = native_record_checkout();
    let server = Server::start(study_release());
    success(github(
        &server,
        root.as_std_path(),
        &[
            "get",
            "github",
            "--remote",
            "reports",
            "--version",
            "1.2.4",
            "--out",
            "copy",
        ],
    ));
    assert_eq!(
        fs::read(root.join("copy/raw-data/data.csv")).unwrap(),
        b"study"
    );
    assert!(!server.finish().iter().any(|p| p.ends_with("/assets/3")));
}

#[test]
fn github_bundle_json_record_blocks_restore_fallback() {
    let (_temp, root) = native_record_checkout();
    let server = Server::start(study_release());
    let error = failure(github(&server, root.as_std_path(), &["restore"]));
    assert!(error.contains("several projects"), "{error}");
    assert!(!server.finish().iter().any(|path| path.contains("/assets/")));
    assert!(!root.join("input/data.csv").exists());
    assert!(!root.join(".projr/manifests").exists());
    assert_study_restore(&root);
}

#[test]
fn github_bundle_json_restore_verifies_tagged_payload_before_clear_and_offline() {
    let (_temp, root) = native_record_checkout();
    let base = root.join("fixture");
    fs::create_dir_all(&base).unwrap();
    let row = proj::manifest::ManifestRow {
        label: "raw-data".into(),
        r#fn: "data.csv".into(),
        version: "v1.2.4".into(),
        hash: format!("sha256:{}", proj::manifest_store::sha256_hex(b"study")),
    };
    proj::manifest_store::write(&base.join("manifests"), &[row], None, false).unwrap();
    let zip =
        proj::github_zip::metadata_zip(&base, proj::github_zip::MetadataKind::Manifest).unwrap();
    let bundle = flat_zip(&[("manifest.zip", &fs::read(zip.path()).unwrap())]);
    fs::create_dir(root.join("input")).unwrap();
    let path = root.join("input/data.csv");
    fs::write(&path, "edited").unwrap();
    let args = ["restore", "--destination", "github:reports", "--clear"];
    for payload in ["wrong", "study"] {
        let server = Server::start(release(
            "archive",
            &[
                ("study-projr.zip", bundle.clone()),
                (
                    "study-raw-data-v1.2.4.zip",
                    flat_zip(&[("data.csv", payload.as_bytes())]),
                ),
                ("pilot-projr.zip", project_bundle("pilot")),
            ],
        ));
        let result = github(&server, root.as_std_path(), &args);
        assert!(!server.finish().iter().any(|p| p.ends_with("/assets/3")));
        if payload == "wrong" {
            let error = failure(result);
            assert!(error.contains("hash"), "{error}");
            assert_eq!(fs::read(&path).unwrap(), b"edited");
            assert!(!root.join(".projr/manifests").exists());
        } else {
            success(result);
            assert_eq!(fs::read(&path).unwrap(), b"study");
        }
    }
    let offline = Server::start(BTreeMap::new());
    success(github(&offline, root.as_std_path(), &args));
    assert!(offline.finish().is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"study");
}

const STUDY_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn study_branch(root: &Utf8Path) -> BTreeMap<String, (u16, Vec<u8>)> {
    let mut routes = study_release();
    let sha = STUDY_COMMIT;
    routes.insert(
        "/repos/owner/repo/git/ref/heads/main".into(),
        (
            200,
            format!(r#"{{"object":{{"type":"commit","sha":"{sha}"}}}}"#).into_bytes(),
        ),
    );
    routes.insert(
        format!("/repos/owner/repo/contents/_projr.yml?ref={sha}"),
        (200, fs::read(root.join("_projr.yml")).unwrap()),
    );
    routes
}

#[test]
fn github_bundle_json_record_blocks_producer_branch_fallback() {
    let (_temp, root) = changed_registration();
    let mut routes = study_branch(&root);
    routes.insert(
        format!("/repos/owner/repo/contents/.projr/builds/v1.2.4.json?ref={STUDY_COMMIT}"),
        (200, study_record()),
    );
    assert_json_record_refused(
        &root,
        Server::start(routes),
        &[
            "get",
            "github",
            "--repo",
            "owner/repo@main",
            "--version",
            "1.2.4",
            "--out",
            "copy",
        ],
    );
}

fn assert_branch_history_refused(version: Option<&str>) {
    let (_temp, root) = changed_registration();
    let mut routes = study_branch(&root);
    let contents = |path: &str| format!("/repos/owner/repo/contents/{path}?ref={STUDY_COMMIT}");
    if let Some(version) = version {
        routes.insert(contents("VERSION"), (200, version.as_bytes().to_vec()));
    }
    routes.insert(
        contents(".projr/builds"),
        (200, br#"[{"type":"file","name":"v1.2.4.json"}]"#.to_vec()),
    );
    routes.insert(contents(".projr/builds/v1.2.4.json"), (200, study_record()));
    assert_json_record_refused(
        &root,
        Server::start(routes),
        &[
            "get",
            "github",
            "--repo",
            "owner/repo@main",
            "--out",
            "copy",
        ],
    );
}

#[test]
fn github_bundle_branch_missing_version_checks_json_history() {
    assert_branch_history_refused(None);
}

#[test]
fn github_bundle_branch_development_version_checks_json_history() {
    assert_branch_history_refused(Some("v1.2.4-1\n"));
}

#[test]
fn github_bundle_branch_uses_active_project_only_after_complete_history_lookup() {
    for (version, count) in [(None, 0), (Some("v1.2.4-1"), 999), (None, 1000)] {
        let (_temp, root) = changed_registration();
        let mut routes = study_branch(&root);
        if let Some(version) = version {
            routes.insert(
                format!("/repos/owner/repo/contents/VERSION?ref={STUDY_COMMIT}"),
                (200, version.as_bytes().to_vec()),
            );
        }
        let listing = format!("/repos/owner/repo/contents/.projr/builds?ref={STUDY_COMMIT}");
        if count > 0 {
            let entries: Vec<_> = (0..count)
                .map(|i| serde_json::json!({"type":"file", "name":format!("note-{i}")}))
                .collect();
            routes.insert(
                listing.clone(),
                (200, serde_json::to_vec(&entries).unwrap()),
            );
        }
        let server = Server::start(routes);
        let result = github(
            &server,
            root.as_std_path(),
            &[
                "get",
                "github",
                "--repo",
                "owner/repo@main",
                "--out",
                "copy",
            ],
        );
        let requests = server.finish();
        assert_eq!(requests.iter().filter(|path| *path == &listing).count(), 1);
        if count == 1000 {
            assert!(failure(result).contains("--version"));
            assert!(!requests.iter().any(|path| path.contains("/releases/")));
        } else {
            success(result);
            assert_eq!(
                fs::read(root.join("copy/raw-data/data.csv")).unwrap(),
                b"pilot"
            );
        }
    }
}

fn assert_migrated_get(branch: bool, inline: bool) {
    let (_temp, root) = changed_registration();
    let log = root.join(".projr/BUILDLOG.md");
    if inline {
        let history = fs::read_to_string(&log).unwrap();
        fs::write(
            &log,
            history.replace("remotes:", "remotes: {github: {}}\nbuild:"),
        )
        .unwrap();
        // Branch discovery must find the recorded title even after it was removed.
        if branch {
            fs::write(
                root.join("_projr.yml"),
                "directories: {raw-data: {path: input}}\n",
            )
            .unwrap();
        }
    }
    let mut routes = if branch {
        study_branch(&root)
    } else {
        study_release()
    };
    let migrated = ".projr/legacy/BUILDLOG.md";
    let selection = if branch {
        routes.insert(
            format!("/repos/owner/repo/contents/{migrated}?ref={STUDY_COMMIT}"),
            (200, fs::read(&log).unwrap()),
        );
        fs::remove_file(log).unwrap();
        ["--repo", "owner/repo@main"]
    } else {
        fs::create_dir(root.join(".projr/legacy")).unwrap();
        fs::rename(log, root.join(migrated)).unwrap();
        ["--remote", "reports"]
    };
    let server = Server::start(routes);
    success(github(
        &server,
        root.as_std_path(),
        &[
            "get",
            "github",
            selection[0],
            selection[1],
            "--version",
            "1.2.4",
            "--out",
            "copy",
        ],
    ));
    assert_eq!(
        fs::read(root.join("copy/raw-data/data.csv")).unwrap(),
        b"study"
    );
    assert!(
        !server
            .finish()
            .iter()
            .any(|path| path.ends_with("/assets/3"))
    );
}

#[test]
fn github_bundle_branch_get_reads_migrated_buildlog() {
    assert_migrated_get(true, false);
    assert_migrated_get(true, true);
}

#[test]
fn github_bundle_registered_get_reads_migrated_buildlog() {
    assert_migrated_get(false, false);
    assert_migrated_get(false, true);
}

fn assert_study_restore(root: &Utf8Path) {
    let server = Server::start(study_release());
    success(github(
        &server,
        root.as_std_path(),
        &["restore", "--destination", "github:reports"],
    ));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"study");
    let requests = server.finish();
    assert!(!requests.iter().any(|path| path.ends_with("/assets/3")));
    assert_eq!(
        requests
            .iter()
            .filter(|path| path.contains("/releases/tags/"))
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["/repos/owner/repo/releases/tags/archive"]
    );
}

#[test]
fn github_bundle_restore_reads_migrated_buildlog() {
    let (_temp, root) = changed_registration();
    fs::create_dir(root.join(".projr/legacy")).unwrap();
    fs::rename(
        root.join(".projr/BUILDLOG.md"),
        root.join(".projr/legacy/BUILDLOG.md"),
    )
    .unwrap();
    assert_study_restore(&root);
}

fn assert_restore_from_logged_definition(active: &str) {
    let (_temp, root) = changed_registration();
    let log = root.join(".projr/BUILDLOG.md");
    let history = fs::read_to_string(&log).unwrap();
    let (definition, _) = history
        .split_once("**Resolved archive destinations**")
        .unwrap();
    fs::write(log, definition).unwrap();
    fs::write(
        root.join("_projr.yml"),
        format!("directories: {{raw-data: {{path: input}}}}\n{active}"),
    )
    .unwrap();
    assert_study_restore(&root);
}

#[test]
fn github_bundle_restore_logged_definition_beats_changed_repository_and_tag() {
    assert_restore_from_logged_definition(
        "remotes: {github: {reports: {repo: other/project, tag: other, prefix: pilot}}}\n",
    );
}

#[test]
fn github_bundle_restore_logged_definition_survives_registration_removal() {
    assert_restore_from_logged_definition("");
}

#[test]
fn github_bundle_registered_get_selects_prefix_by_requested_version() {
    let (_temp, root) = changed_registration();
    let server = Server::start(study_release());
    for (out, version) in [("study", &["--version", "1.2.4"][..]), ("pilot", &[][..])] {
        let mut args = vec!["get", "github", "--remote", "reports", "--out", out];
        args.extend_from_slice(version);
        success(github(&server, root.as_std_path(), &args));
        assert_eq!(
            fs::read_to_string(root.join(out).join("raw-data/data.csv")).unwrap(),
            out
        );
    }
    server.finish();
}

#[test]
fn github_bundle_restore_rejects_zenodo_in_either_recorded_location() {
    for field in ["prefix: study", "destination: archive"] {
        let (_temp, root) = changed_registration();
        let log = root.join(".projr/BUILDLOG.md");
        let history = fs::read_to_string(&log).unwrap();
        fs::write(
            log,
            history.replace(field, &format!("{field}, transport: zenodo")),
        )
        .unwrap();
        let server = Server::start(study_release());
        let result = github(
            &server,
            root.as_std_path(),
            &["restore", "--destination", "github:reports"],
        );
        assert!(server.finish().is_empty());
        let error = failure(result);
        assert!(error.contains("zenodo"), "{error}");
    }
}

#[test]
fn github_bundle_named_get_rejects_malformed_active_registration_before_inference() {
    let (_temp, root) = github_project(&[("data.csv", "study")]);
    fs::write(
        root.join("_projr.yml"),
        "directories: {raw-data: {path: input}}
remotes:
  github:
    archive: [{prefix: study}]
",
    )
    .unwrap();
    let copy = root.join("copy/raw-data");
    fs::create_dir_all(&copy).unwrap();
    fs::write(copy.join("data.csv"), "study").unwrap();
    let server = Server::start(release(
        "archive",
        &[
            ("pilot-projr.zip", project_bundle("pilot")),
            (
                "pilot-raw-data-v1.2.4.zip",
                flat_zip(&[("data.csv", b"pilot")]),
            ),
        ],
    ));
    let result = github(
        &server,
        root.as_std_path(),
        &[
            "get",
            "github",
            "--remote",
            "archive",
            "--out",
            "copy",
            "--overwrite",
        ],
    );
    let requests = server.finish();
    assert_eq!(
        fs::read(copy.join("data.csv")).unwrap(),
        b"study",
        "{requests:?}"
    );
    assert!(requests.is_empty(), "{requests:?}");
    failure(result);
}

#[test]
fn github_bundle_restore_rejects_malformed_registration_before_inferring_another_project() {
    let (_temp, root) = changed_registration();
    let log = root.join(".projr/BUILDLOG.md");
    let history = fs::read_to_string(&log).unwrap().replace(
        "{repo: owner/repo, tag: archive, prefix: study, token: foreign}",
        "[{prefix: study}]",
    );
    fs::write(log, history).unwrap();
    let manifest = manifest_zip(&[("data.csv", "pilot")]);
    let server = Server::start(release(
        "archive",
        &[
            ("pilot-projr.zip", flat_zip(&[("manifest.zip", &manifest)])),
            (
                "pilot-raw-data-v1.2.4.zip",
                flat_zip(&[("data.csv", b"pilot")]),
            ),
        ],
    ));
    let result = github(
        &server,
        root.as_std_path(),
        &["restore", "--destination", "github:reports"],
    );
    let requests = server.finish();
    assert!(!root.join("input/data.csv").exists(), "{requests:?}");
    assert!(!root.join(".projr/manifests").exists());
    assert!(requests.is_empty(), "{requests:?}");
    let error = failure(result);
    assert!(error.contains("recorded"), "{error}");
}

#[test]
fn github_bundle_restore_uses_recorded_prefix_even_after_registration_removal() {
    for removed in [false, true] {
        let (_temp, root) = changed_registration();
        if removed {
            fs::write(
                root.join("_projr.yml"),
                "directories: {raw-data: {path: input}}\n",
            )
            .unwrap();
        }
        let server = Server::start(study_release());
        success(github(
            &server,
            root.as_std_path(),
            &["restore", "--destination", "github:reports"],
        ));
        assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"study");
        assert!(!server.finish().iter().any(|p| p.ends_with("/assets/3")));
    }
}

#[test]
fn github_bundle_restore_uses_recorded_latest_payload_after_registration_changes() {
    for (removed, layout, payload) in [
        (true, "structure: latest", "study-raw-data.zip"),
        (
            false,
            "structure: latest, path: observations, path-append-label: false",
            "study-observations.zip",
        ),
    ] {
        let (_temp, root) = changed_registration();
        if removed {
            fs::write(
                root.join("_projr.yml"),
                "directories: {raw-data: {path: input}}\n",
            )
            .unwrap();
        }
        let log = root.join(".projr/BUILDLOG.md");
        let history = fs::read_to_string(&log)
            .unwrap()
            .replace("prefix: study", &format!("prefix: study, {layout}"));
        fs::write(log, history).unwrap();
        let server = Server::start(study_release_with_payload(payload));
        success(github(
            &server,
            root.as_std_path(),
            &["restore", "--destination", "github:reports"],
        ));
        assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"study");
        assert!(
            !server
                .finish()
                .iter()
                .any(|path| path.ends_with("/assets/3"))
        );
    }
}

#[test]
fn github_bundle_shared_claim_stops_reads_before_any_download() {
    for prefix in ["study-", ""] {
        let (_temp, root) = github_project(&[("data.csv", "study")]);
        let server = Server::start(release(
            "archive",
            &[
                ("projr-manifest.lock", b"pending".to_vec()),
                (
                    &format!("{prefix}manifest.zip"),
                    manifest_zip(&[("data.csv", "study")]),
                ),
                (
                    &format!("{prefix}VERSION.zip"),
                    flat_zip(&[("VERSION", b"Project: v1.2.4\n")]),
                ),
                (
                    &format!("{prefix}raw-data-v1.2.4.zip"),
                    flat_zip(&[("data.csv", b"study")]),
                ),
            ],
        ));
        let error = failure(github(
            &server,
            root.as_std_path(),
            &[
                "get",
                "github",
                "--repo",
                "owner/repo",
                "--tag",
                "archive",
                "--out",
                "copy",
            ],
        ));
        assert!(error.contains("projr-manifest.lock"), "{error}");
        assert!(!server.finish().iter().any(|p| p.contains("/assets/")));
    }
}

#[test]
fn github_bundle_branch_does_not_reopen_a_registered_archive() {
    let mut routes = study_release();
    let sha = "0123456789abcdef0123456789abcdef01234567";
    routes.insert(
        "/repos/owner/repo/git/ref/heads/main".into(),
        (
            200,
            format!(r#"{{"object":{{"type":"commit","sha":"{sha}"}}}}"#).into_bytes(),
        ),
    );
    routes.insert(
        format!("/repos/owner/repo/contents/_projr.yml?ref={sha}"),
        (
            200,
            b"directories: {raw-data: {path: input}}
remotes:
  github:
    reports: {tag: archive, prefix: study}
    snapshots: {structure: cas, tag: snapshots}
"
            .to_vec(),
        ),
    );
    routes.insert(
        format!("/repos/owner/repo/contents/VERSION?ref={sha}"),
        (200, b"v1.2.4\n".to_vec()),
    );
    let server = Server::start(routes);
    let temp = tempfile::tempdir().unwrap();
    success(github(
        &server,
        &temp.path().canonicalize().unwrap(),
        &[
            "get",
            "github",
            "--repo",
            "owner/repo@main",
            "--out",
            "copy",
        ],
    ));
    assert_eq!(
        fs::read(temp.path().join("copy/raw-data/data.csv")).unwrap(),
        b"study"
    );
    let requests = server.finish();
    assert_eq!(
        requests.iter().filter(|p| p.contains("/assets?")).count(),
        1
    );
    assert!(!requests.iter().any(|p| p.ends_with("/tags/snapshots")));
}

#[test]
fn github_bundle_named_zenodo_get_never_requests_a_release() {
    let (_temp, root) = github_project(&[("data.csv", "study")]);
    fs::write(
        root.join("_projr.yml"),
        "directories: {raw-data: {path: input}}
remotes:
  github:
    reports: {transport: zenodo, repo: zenodo/archive, tag: draft-9, prefix: study}
",
    )
    .unwrap();
    let server = Server::start(BTreeMap::new());
    let error = failure(github(
        &server,
        root.as_std_path(),
        &["get", "github", "--remote", "reports", "--out", "copy"],
    ));
    let requests = server.finish();
    assert!(requests.is_empty(), "{requests:?}");
    assert!(error.contains("zenodo"), "{error}");
}

#[test]
fn github_bundle_named_snapshot_stores_do_not_request_a_release() {
    for structure in ["cas", "xet"] {
        let (_temp, root) = github_project(&[("data.csv", "study")]);
        fs::write(
            root.join("_projr.yml"),
            format!(
                "directories: {{raw-data: {{path: input}}}}
remotes:
  github:
    reports: {{repo: owner/repo, tag: archive, prefix: study, structure: {structure}}}
"
            ),
        )
        .unwrap();
        let server = Server::start(study_release());
        failure(github(
            &server,
            root.as_std_path(),
            &["get", "github", "--remote", "reports", "--out", "copy"],
        ));
        assert!(server.finish().is_empty());
    }
}

#[test]
fn github_bundle_duplicate_nested_version_stops_before_payload() {
    // Rewrite both the local and central names without changing any offsets.
    let mut version = flat_zip(&[
        ("EARLIER", b"Project: v1.2.3\n"),
        ("VERSION", b"Project: v1.2.4\n"),
    ]);
    let offsets: Vec<_> = version
        .windows(7)
        .enumerate()
        .filter_map(|(i, w)| (w == b"EARLIER").then_some(i))
        .collect();
    assert_eq!(offsets.len(), 2);
    for i in offsets {
        version[i..i + 7].copy_from_slice(b"VERSION");
    }
    let manifest = manifest_zip(&[("data.csv", "study")]);
    let server = Server::start(release(
        "archive",
        &[
            (
                "projr.zip",
                flat_zip(&[("VERSION.zip", &version), ("manifest.zip", &manifest)]),
            ),
            ("raw-data-v1.2.4.zip", flat_zip(&[("data.csv", b"study")])),
        ],
    ));
    let temp = tempfile::tempdir().unwrap();
    failure(github(
        &server,
        &temp.path().canonicalize().unwrap(),
        &[
            "get",
            "github",
            "--repo",
            "owner/repo",
            "--tag",
            "archive",
            "--out",
            "copy",
        ],
    ));
    assert!(!server.finish().iter().any(|p| p.ends_with("/assets/2")));
}

#[test]
fn github_bundle_legacy_latest_payload_reports_reserved_name() {
    let (_temp, root) = github_project(&[("data.csv", "study")]);
    fs::write(root.join("_projr.yml"), "directories: {raw-data: {path: input}}
remotes:
  github:
    reports: {repo: owner/repo, tag: archive, structure: latest, path: projr, path-append-label: false}
").unwrap();
    let server = Server::start(release(
        "archive",
        &[
            ("projr.zip", flat_zip(&[("data.csv", b"study")])),
            ("manifest.zip", manifest_zip(&[("data.csv", "study")])),
            (
                "VERSION.zip",
                flat_zip(&[("VERSION", b"Project: v1.2.4\n")]),
            ),
        ],
    ));
    let error = failure(github(
        &server,
        root.as_std_path(),
        &["get", "github", "--remote", "reports", "--out", "copy"],
    ));
    assert!(
        error.contains("projr.zip") && error.contains("reserved"),
        "{error}"
    );
    assert!(!server.finish().iter().any(|p| p.contains("/assets/")));
}

#[test]
fn github_metadata_uses_one_listing_and_the_selected_projects_assets() {
    let manifest = manifest_zip(&[("data.csv", "abc")]);
    let version = flat_zip(&[("VERSION", b"Project: v1.2.4\nraw-data: v1.2.4\n")]);
    let bundle = flat_zip(&[
        ("manifest.zip", &manifest),
        ("VERSION.zip", &version),
        ("CHANGELOG.zip", &flat_zip(&[("CHANGELOG.md", b"Draft")])),
        ("VERSION-history.csv", b"new"),
        ("BUILD-history.csv", b"new"),
    ]);
    let data = flat_zip(&[("data.csv", b"abc")]);
    let args = [
        "--machine",
        "get",
        "github",
        "--repo",
        "owner/repo",
        "--tag",
        "archive",
        "--out",
        "copy",
    ];
    for prefix in ["", "trial-A-"] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let server = Server::start(release(
            "archive",
            &[
                (&format!("{prefix}projr.zip"), bundle.clone()),
                (&format!("{prefix}raw-data-v1.2.4.zip"), data.clone()),
                (
                    &format!("{prefix}manifest.zip"),
                    manifest_zip(&[("data.csv", "old")]),
                ),
                (&format!("{prefix}VERSION.zip"), vec![]),
            ],
        ));
        let value = success(github(&server, &root, &args));
        assert_eq!(value["result"]["get"]["version"], "v1.2.4");
        assert_eq!(
            fs::read(root.join("copy/raw-data/data.csv")).unwrap(),
            b"abc"
        );
        let requests = server.finish();
        assert_eq!(
            requests.iter().filter(|p| p.contains("/assets?")).count(),
            1
        );
        assert_eq!(
            requests
                .iter()
                .filter_map(|p| p.split_once("/assets/").map(|(_, id)| id))
                .collect::<Vec<_>>(),
            ["1", "2"]
        );
    }

    let (_temporary, root) = github_project(&[("data.csv", "abc")]);
    let server = Server::start(release(
        "archive",
        &[
            ("trial-A-projr.zip", bundle),
            ("trial-A-raw-data-v1.2.4.zip", data),
            ("other-manifest.zip", vec![]),
        ],
    ));
    let error = failure(github(&server, root.as_std_path(), &args[1..]));
    assert!(error.contains("several projects"), "{error}");
    for transport in ["", ", transport: github", ", transport: null"] {
        let (_temporary, root) = github_project(&[("data.csv", "abc")]);
        fs::write(
            root.join("_projr.yml"),
            format!(
                "directories: {{raw-data: {{path: input}}}}
remotes:
  github:
    archive: {{repo: owner/repo, prefix: trial-A{transport}}}
"
            ),
        )
        .unwrap();
        success(github(
            &server,
            root.as_std_path(),
            &[
                "--machine",
                "get",
                "github",
                "--remote",
                "archive",
                "--out",
                "registered",
            ],
        ));
        assert_eq!(
            fs::read(root.join("registered/raw-data/data.csv")).unwrap(),
            b"abc"
        );
        success(github(
            &server,
            root.as_std_path(),
            &["--machine", "restore", "--destination", "github:archive"],
        ));
        assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
    }
    assert!(!server.finish().iter().any(|p| p.ends_with("/assets/3")));
}

#[test]
fn github_incomplete_or_invalid_bundles_never_use_superseded_metadata() {
    let manifest = manifest_zip(&[("data.csv", "abc")]);
    let version = flat_zip(&[("VERSION", b"Project: v1.2.4\n")]);
    for bundle in [
        vec![],
        flat_zip(&[("manifest.zip", &manifest)]),
        flat_zip(&[("VERSION.zip", &version)]),
        flat_zip(&[
            ("VERSION.zip", &version),
            ("manifest.zip", &manifest),
            ("extra", b"?"),
        ]),
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let server = Server::start(release(
            "archive",
            &[
                ("projr.zip", bundle),
                ("manifest.zip", manifest.clone()),
                ("VERSION.zip", version.clone()),
                ("raw-data-v1.2.4.zip", flat_zip(&[("data.csv", b"abc")])),
            ],
        ));
        failure(github(
            &server,
            &root,
            &[
                "get",
                "github",
                "--repo",
                "owner/repo",
                "--tag",
                "archive",
                "--out",
                "copy",
            ],
        ));
        assert!(!root.join("copy/raw-data").exists());
        assert!(
            server
                .finish()
                .iter()
                .filter(|p| p.contains("/assets/"))
                .all(|p| p.ends_with("/1"))
        );
    }
}

#[test]
fn get_github_reads_a_tag_and_a_branch_without_a_local_project() {
    let wanted = [("data.csv", "abc"), ("sub/notes.txt", "nested")];
    let payload = tempfile::tempdir().unwrap();
    fs::create_dir_all(payload.path().join("sub")).unwrap();
    fs::write(payload.path().join("data.csv"), "abc").unwrap();
    fs::write(payload.path().join("sub/notes.txt"), "nested").unwrap();
    let payload_zip = zip_of(&payload.path().canonicalize().unwrap());
    let mut routes = release(
        "archive",
        &[
            ("manifest.zip", manifest_zip(&wanted)),
            ("raw-data-v1.2.4.zip", payload_zip),
            ("VERSION.zip", {
                let directory = tempfile::tempdir().unwrap();
                let base =
                    Utf8PathBuf::from_path_buf(directory.path().canonicalize().unwrap()).unwrap();
                fs::write(base.join("VERSION"), "Project: v1.2.4\nraw-data: v1.2.4\n").unwrap();
                let zip =
                    proj::github_zip::metadata_zip(&base, proj::github_zip::MetadataKind::Version)
                        .unwrap();
                fs::read(zip.path()).unwrap()
            }),
        ],
    );
    let sha = "0123456789abcdef0123456789abcdef01234567";
    routes.insert(
        "/repos/owner/repo".into(),
        (200, br#"{"default_branch":"main"}"#.to_vec()),
    );
    routes.insert(
        "/repos/owner/repo/git/ref/heads/main".into(),
        (
            200,
            format!(r#"{{"object":{{"type":"commit","sha":"{sha}"}}}}"#).into_bytes(),
        ),
    );
    routes.insert(
        format!("/repos/owner/repo/contents/_projr.yml?ref={sha}"),
        (200, b"directories:\n  raw-data: {path: input}\nremotes:\n  github:\n    archive: {token: foreign}\n".to_vec()),
    );
    routes.insert(
        format!("/repos/owner/repo/contents/VERSION?ref={sha}"),
        (200, b"v1.2.4\n".to_vec()),
    );
    let server = Server::start(routes);
    let temporary = tempfile::tempdir().unwrap();
    let consumer = temporary.path().canonicalize().unwrap();

    // A concrete tag: version from the Release's VERSION.zip, labels from its manifest.
    let value = success(github(
        &server,
        &consumer,
        &[
            "--machine",
            "get",
            "github",
            "--repo",
            "owner/repo",
            "--tag",
            "archive",
            "--out",
            "by-tag",
        ],
    ));
    assert_eq!(value["result"]["get"]["version"], "v1.2.4");
    assert_eq!(
        fs::read(consumer.join("by-tag/raw-data/data.csv")).unwrap(),
        b"abc"
    );
    // The default branch's configuration and VERSION select the archive Release.
    let value = success(github(
        &server,
        &consumer,
        &[
            "--machine",
            "get",
            "github",
            "--repo",
            "owner/repo",
            "--out",
            "by-branch",
        ],
    ));
    assert_eq!(value["result"]["get"]["labels"][0]["label"], "raw-data");
    assert_eq!(
        fs::read(consumer.join("by-branch/raw-data/sub/notes.txt")).unwrap(),
        b"nested"
    );
    let error = failure(github(
        &server,
        &consumer,
        &["get", "github", "--repo", "owner/repo", "--remote", "x"],
    ));
    assert!(error.contains("cannot be used with"), "{error}");
    let error = failure(github(
        &server,
        &consumer,
        &["get", "github", "--repo", "../x"],
    ));
    assert!(error.contains("owner/repo"), "{error}");
    // --tag also applies to a registered remote, overriding its own tag.
    fs::write(
        consumer.join("_projr.yml"),
        "directories:\n  raw-data: {path: input}\nremotes:\n  github:\n    reports: {repo: owner/repo, tag: elsewhere}\n",
    )
    .unwrap();
    let value = success(github(
        &server,
        &consumer,
        &[
            "--machine",
            "get",
            "github",
            "--remote",
            "reports",
            "--tag",
            "archive",
            "--version",
            "1.2.4",
            "--out",
            "by-remote",
        ],
    ));
    assert_eq!(value["result"]["get"]["version"], "v1.2.4");
    assert!(consumer.join("by-remote/raw-data/data.csv").is_file());
    server.finish();
}

#[test]
fn labels_must_be_distinct_directory_names() {
    let (temporary, root) = project("store");
    build(&root);
    let consumer = temporary.path().canonicalize().unwrap().join("consumer");
    fs::create_dir(&consumer).unwrap();
    for labels in [".git", "raw-data,RAW-DATA", "a:b"] {
        let error = failure(
            command(&consumer)
                .args(["--project"])
                .arg(&consumer)
                .args(["get", "local", "--label", labels, "--path"])
                .arg(&root)
                .output()
                .unwrap(),
        );
        assert!(
            error.contains("distinct directory name"),
            "{labels}: {error}"
        );
    }
    // A producer's manifest index naming `.git` never becomes a destination.
    let store = Utf8PathBuf::from_path_buf(root.join("store/manifests")).unwrap();
    let rows = vec![proj::manifest::ManifestRow {
        label: ".git".into(),
        r#fn: "config".into(),
        version: "v1.2.4".into(),
        hash: format!("{:x}", md5::compute(b"[core]")),
    }];
    proj::manifest_store::write(&store, &rows, None, false).unwrap();
    {
        fs::create_dir_all(root.join("store/.git/v1.2.4")).unwrap();
        fs::write(root.join("store/.git/v1.2.4/config"), "[core]").unwrap();
        let out = consumer.join("out");
        let error = failure(
            command(&root)
                .args(["--project"])
                .arg(&root)
                .args([
                    "get",
                    "local",
                    "--remote",
                    "arch",
                    "--version",
                    "1.2.4",
                    "--out",
                ])
                .arg(&out)
                .output()
                .unwrap(),
        );
        assert!(error.contains("distinct directory name"), "{error}");
        assert!(!out.join(".git").exists());
    }
}

/// Gives `path` an old modification time, so a rewrite would be visible.
fn age(path: &Path) {
    let old = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(old)
        .unwrap();
}
/// A file's modification time and, on Unix, its inode.
fn identity(path: &Path) -> (std::time::SystemTime, u64) {
    let metadata = fs::metadata(path).unwrap();
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
    #[cfg(not(unix))]
    let inode = 0;
    (metadata.modified().unwrap(), inode)
}
/// Whether `a` and `b` are still one file: appending through one shows in the
/// other (a portable hard-link check).
#[track_caller]
fn assert_linked(a: &Path, b: &Path) {
    let before = fs::read(b).unwrap();
    fs::File::options()
        .append(true)
        .open(a)
        .unwrap()
        .write_all(b"+")
        .unwrap();
    assert_eq!(fs::read(b).unwrap(), [before, b"+".to_vec()].concat());
}
fn no_staging_left(root: &Path) -> bool {
    root.parent()
        .unwrap()
        .read_dir()
        .unwrap()
        .chain(root.read_dir().unwrap())
        .all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".projr-get-")
        })
}

#[test]
fn restore_updates_only_changed_files_and_keeps_hard_links() {
    let (temporary, root) = project("store");
    fs::write(root.join("input/keep.txt"), "unchanged").unwrap();
    build(&root);
    let outside = temporary.path().canonicalize().unwrap();
    let keep = root.join("input/keep.txt");
    age(&keep);
    fs::hard_link(&keep, outside.join("keep-link")).unwrap();
    let kept = identity(&keep);

    // Without --clear only the missing file is written.
    fs::remove_file(root.join("input/sub/notes.txt")).unwrap();
    success(proj(&root, &["restore", "--destination", "local:arch"]));
    assert_eq!(
        fs::read(root.join("input/sub/notes.txt")).unwrap(),
        b"nested"
    );
    assert_eq!(identity(&keep), kept, "an unchanged file is not rewritten");

    // With --clear a changed file is replaced (not written through its hard
    // link), a missing one restored and an extra one deleted.
    fs::write(root.join("input/data.csv"), "edited").unwrap();
    fs::hard_link(root.join("input/data.csv"), outside.join("data-link")).unwrap();
    fs::remove_dir_all(root.join("input/sub")).unwrap();
    fs::create_dir_all(root.join("input/extra/deeper")).unwrap();
    fs::write(root.join("input/extra/deeper/file.txt"), "extra").unwrap();
    success(proj(
        &root,
        &["restore", "--destination", "local:arch", "--clear"],
    ));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
    assert_eq!(fs::read(outside.join("data-link")).unwrap(), b"edited");
    assert_eq!(
        fs::read(root.join("input/sub/notes.txt")).unwrap(),
        b"nested"
    );
    assert!(
        !root.join("input/extra").exists(),
        "deleted files leave no empty directories"
    );
    assert_eq!(identity(&keep), kept);
    assert_linked(&outside.join("keep-link"), &keep);
    assert!(no_staging_left(&root));
}

#[cfg(unix)]
#[test]
fn clear_refuses_a_native_alias_of_a_private_parent() {
    use std::os::unix::fs::PermissionsExt;
    let (_temporary, root) = project("store");
    build(&root);
    let input = root.join("input");
    let private = input.join("Sub");
    fs::rename(input.join("sub"), input.join("old")).unwrap();
    fs::rename(input.join("old"), &private).unwrap();
    fs::rename(private.join("notes.txt"), private.join("old.txt")).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    let alias = input.join("sub").exists();
    let output = proj(
        &root,
        &[
            "restore",
            "--destination",
            "local:arch",
            "--label",
            "raw-data",
            "--clear",
        ],
    );
    if alias {
        let error = failure(output);
        assert!(
            error.contains("Ambiguous native filesystem alias"),
            "{error}"
        );
        assert_eq!(fs::read(private.join("old.txt")).unwrap(), b"nested");
        assert!(!private.join("notes.txt").exists());
        assert_eq!(
            fs::metadata(&private).unwrap().permissions().mode() & 0o777,
            0o700
        );
    } else {
        success(output);
        assert!(!private.exists());
        assert_eq!(fs::read(input.join("sub/notes.txt")).unwrap(), b"nested");
    }
    assert!(no_staging_left(&root));
}

#[cfg(unix)]
#[test]
fn a_failure_part_way_undoes_earlier_files_and_labels() {
    use std::os::unix::fs::PermissionsExt;
    let (_temporary, root) = project("store");
    build(&root);
    let data = root.join("input/data.csv");
    fs::write(&data, "edited").unwrap();
    age(&data);
    let before = identity(&data);
    fs::write(root.join("results/result.txt"), "changed").unwrap();
    let shared_parent = root.join("input/sub");
    fs::set_permissions(&shared_parent, fs::Permissions::from_mode(0o700)).unwrap();
    fs::rename(
        shared_parent.join("notes.txt"),
        shared_parent.join("extra.txt"),
    )
    .unwrap();
    let private = root.join("input/private");
    fs::create_dir_all(private.join("nested")).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(private.join("nested/local.csv"), "private").unwrap();
    let original_dir = fs::metadata(&private).unwrap();
    // The output directory cannot be written, so its update fails after
    // raw-data has already been updated.
    let results = root.join("results");
    fs::set_permissions(&results, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(results.join("probe"), "").is_ok() {
        // Privileged runs ignore directory modes; nothing to check.
        fs::remove_file(results.join("probe")).unwrap();
        fs::set_permissions(&results, fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let output = proj(
        &root,
        &[
            "restore",
            "--destination",
            "local:arch",
            "--label",
            "raw-data,output",
            "--clear",
        ],
    );
    fs::set_permissions(&results, fs::Permissions::from_mode(0o755)).unwrap();
    let error = failure(output);
    assert!(error.contains("Every local change was undone"), "{error}");
    assert_eq!(fs::read(&data).unwrap(), b"edited");
    assert_eq!(identity(&data), before, "the original file is moved back");
    assert_eq!(
        fs::read(root.join("results/result.txt")).unwrap(),
        b"changed"
    );
    assert_eq!(
        fs::read(private.join("nested/local.csv")).unwrap(),
        b"private"
    );
    assert_eq!(
        fs::metadata(&private).unwrap().permissions().mode(),
        original_dir.permissions().mode()
    );
    assert!(no_staging_left(&root));
    success(proj(
        &root,
        &[
            "restore",
            "--destination",
            "local:arch",
            "--label",
            "raw-data,output",
            "--clear",
        ],
    ));
    assert_eq!(
        fs::read(shared_parent.join("notes.txt")).unwrap(),
        b"nested"
    );
    assert_eq!(
        fs::metadata(&shared_parent).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read(&data).unwrap(), b"abc");
    assert_eq!(fs::read(root.join("results/result.txt")).unwrap(), b"first");
}

#[test]
fn github_restore_updates_only_changed_files() {
    let wanted = [("data.csv", "abc"), ("sub/notes.txt", "nested")];
    let payload = tempfile::tempdir().unwrap();
    fs::create_dir_all(payload.path().join("sub")).unwrap();
    fs::write(payload.path().join("data.csv"), "abc").unwrap();
    fs::write(payload.path().join("sub/notes.txt"), "nested").unwrap();
    let payload_zip = zip_of(&payload.path().canonicalize().unwrap());
    let (_temporary, root) = github_project(&wanted);
    fs::create_dir_all(root.join("input/sub")).unwrap();
    let data = root.join("input/data.csv");
    fs::write(&data, "abc").unwrap();
    age(data.as_std_path());
    let kept = identity(data.as_std_path());
    fs::write(root.join("input/sub/notes.txt"), "old").unwrap();
    fs::write(root.join("input/extra.txt"), "extra").unwrap();
    let server = Server::start(release(
        "archive",
        &[
            ("manifest.zip", manifest_zip(&wanted)),
            ("raw-data-v1.2.4.zip", payload_zip),
        ],
    ));
    // Local changes without --clear stop before anything changes.
    let error = failure(github(&server, root.as_std_path(), &["restore"]));
    assert!(error.contains("--clear"), "{error}");
    assert_eq!(fs::read(root.join("input/sub/notes.txt")).unwrap(), b"old");
    success(github(&server, root.as_std_path(), &["restore", "--clear"]));
    server.finish();
    assert_eq!(
        fs::read(root.join("input/sub/notes.txt")).unwrap(),
        b"nested"
    );
    assert!(!root.join("input/extra.txt").exists());
    assert_eq!(identity(data.as_std_path()), kept);
    assert!(no_staging_left(root.as_std_path()));
}

#[test]
fn restore_replaces_a_local_directory_where_the_build_has_a_file() {
    let (_temporary, root) = project("store");
    build(&root);
    let notes = root.join("input/sub/notes.txt");
    fs::remove_file(&notes).unwrap();
    fs::create_dir_all(notes.join("empty")).unwrap();
    fs::write(notes.join("inner"), "local").unwrap();
    success(proj(
        &root,
        &["restore", "--destination", "local:arch", "--clear"],
    ));
    assert_eq!(fs::read(&notes).unwrap(), b"nested");
    assert!(no_staging_left(&root));
}

fn commit_replay_release(root: &Utf8Path) {
    fixture_git(root, &["add", "-A"]);
    fixture_git(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "Build v1.2.4",
        ],
    );
}

#[test]
fn reproduce_fetches_verified_raw_release_assets_without_changing_the_producer() {
    let wanted = [("data.csv", "recorded")];
    let (_temp, root) = github_project(&wanted);
    fs::write(root.join("analysis.py"),"from pathlib import Path\nPath('results/data.csv').write_bytes(Path('input/data.csv').read_bytes())\n").unwrap();
    let cfg = root.join("_projr.yml");
    fs::write(
        &cfg,
        fs::read_to_string(&cfg)
            .unwrap()
            .replace("scripts: []", "scripts: [analysis.py]")
            + "remotes:\n  github:\n    archive: {token: foreign}\n",
    )
    .unwrap();
    // The checkout cannot choose the API endpoint or use a named caller credential.
    let historical_environment = "GITHUB_API_URL=http://127.0.0.1:1\n";
    fs::write(root.join("_environment.local"), historical_environment).unwrap();
    fixture_git(&root, &["add", "-f", "_environment.local"]);
    fs::write(
        root.join(".projr/BUILDLOG.md"),
        "#### v1.2.4: original release\n",
    )
    .unwrap();
    proj::manifest_store::write(
        &root.join(".projr/manifests"),
        &[proj::manifest::ManifestRow {
            label: "output".into(),
            r#fn: "data.csv".into(),
            version: "v1.2.4".into(),
            hash: format!("{:x}", md5::compute("recorded")),
        }],
        None,
        false,
    )
    .unwrap();
    // The Git record retains the snapshot identity; the Release supplies the
    // missing file list as well as the payload to verify against that identity.
    let manifests = root.join(".projr/manifests");
    let index = proj::manifest_store::read_index(&manifests, Some("raw-data")).unwrap();
    fs::remove_file(manifests.join(proj::manifest_store::snapshot_path(&index[0]))).unwrap();
    commit_replay_release(&root);
    fixture_git(&root, &["show", "HEAD:_environment.local"]);
    let payload = tempfile::tempdir().unwrap();
    let raw = payload.path().join("data.csv");
    fs::write(&raw, "recorded").unwrap();
    let run = |tag: &str, name: &str, args: &[&str]| {
        let server = Server::start(release(
            tag,
            &[
                ("manifest.zip", manifest_zip(&wanted)),
                (
                    "raw-data-v1.2.4.zip",
                    zip_of(&payload.path().canonicalize().unwrap()),
                ),
            ],
        ));
        let checkout = root.parent().unwrap().join(name);
        let mut cli = vec!["--machine", "reproduce", "--path", checkout.as_str()];
        cli.extend(args);
        let out = github(&server, root.as_std_path(), &cli);
        let paths = server.finish();
        assert!(
            paths.iter().any(|p| p.ends_with("releases/assets/2")),
            "{paths:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };
    // All output lists are already present in Git. An archive consulted for raw
    // data still has to agree on every output identity before fetching a payload.
    let bad = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let dir = Utf8Path::from_path(bad.path()).unwrap();
    let store = dir.join("manifests");
    record(&store, &wanted);
    proj::manifest_store::write(
        &store,
        &[proj::manifest::ManifestRow {
            label: "output".into(),
            r#fn: "other.csv".into(),
            version: "v1.2.4".into(),
            hash: format!("{:x}", md5::compute("unrelated")),
        }],
        None,
        false,
    )
    .unwrap();
    let zip =
        proj::github_zip::metadata_zip(dir, proj::github_zip::MetadataKind::Manifest).unwrap();
    let server = Server::start(release(
        "archive",
        &[("manifest.zip", fs::read(zip.path()).unwrap())],
    ));
    let dest = root.parent().unwrap().join("contradictory-output");
    let error = failure(github(
        &server,
        root.as_std_path(),
        &["--machine", "reproduce", "--path", dest.as_str()],
    ));
    assert!(
        error.contains("Project and archive disagree about output"),
        "{error}"
    );
    assert!(!dest.join("results/data.csv").exists());
    assert!(server.finish().iter().any(|p| p.ends_with("/assets/1")));
    let result = success(run("archive", "automatic", &[]));
    assert_eq!(
        result["result"]["replay"]["comparison"]["exact"], true,
        "{result}"
    );
    assert_eq!(
        fs::read(root.parent().unwrap().join("automatic/input/data.csv")).unwrap(),
        b"recorded"
    );
    assert_eq!(
        fs::read_to_string(root.parent().unwrap().join("automatic/_environment.local")).unwrap(),
        historical_environment
    );
    fs::write(&raw, "damaged").unwrap();
    let error = failure(run("chosen", "corrupt", &["--destination", "chosen"]));
    assert!(error.contains("hash does not match"), "{error}");
    assert!(!root.join("input").exists());
    assert!(
        !root
            .parent()
            .unwrap()
            .join("corrupt/input/data.csv")
            .exists()
    );
}

#[test]
fn reproduce_verifies_id_only_tracked_and_empty_raw_directories_offline() {
    let (_tmp, root) = github_project(&[("data.csv", "tracked")]);
    let config = root.join("_projr.yml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("  output:", "  raw-empty: {path: empty}\n  output:"),
    )
    .unwrap();
    fs::create_dir(root.join("input")).unwrap();
    fs::write(root.join("input/data.csv"), "tracked").unwrap();
    let store = root.join(".projr/manifests");
    proj::manifest_store::write(
        &store,
        &[proj::manifest::ManifestRow {
            label: "raw-empty".into(),
            r#fn: String::new(),
            version: "v1.2.4".into(),
            hash: String::new(),
        }],
        None,
        false,
    )
    .unwrap();
    for row in proj::manifest_store::read_index(&store, None).unwrap() {
        fs::remove_file(store.join(proj::manifest_store::snapshot_path(&row))).unwrap();
    }
    fs::write(
        root.join(".projr/BUILDLOG.md"),
        "#### v1.2.4: original release\n",
    )
    .unwrap();
    commit_replay_release(&root);
    let server = Server::start(BTreeMap::new());
    let dest = root.parent().unwrap().join("offline");
    success(github(
        &server,
        root.as_std_path(),
        &["--machine", "reproduce", "--path", dest.as_str()],
    ));
    assert!(server.finish().is_empty());
    assert_eq!(fs::read(dest.join("input/data.csv")).unwrap(), b"tracked");
    assert!(dest.join("empty").is_dir());
}

#[test]
fn reproduce_checks_the_remote_manifest_for_raw_already_available_locally() {
    let (_tmp, root) = github_project(&[("data.csv", "local")]);
    let config = root.join("_projr.yml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("  output:", "  raw-other: {path: second}\n  output:"),
    )
    .unwrap();
    let store = root.join(".projr/manifests");
    proj::manifest_store::write(
        &store,
        &[proj::manifest::ManifestRow {
            label: "raw-other".into(),
            r#fn: "second.csv".into(),
            version: "v1.2.4".into(),
            hash: format!("{:x}", md5::compute("second")),
        }],
        None,
        false,
    )
    .unwrap();
    fs::write(
        root.join(".projr/BUILDLOG.md"),
        "#### v1.2.4: original release\n",
    )
    .unwrap();
    commit_replay_release(&root);
    let archive = root.join("_archive/raw-data/v1.2.4");
    fs::create_dir_all(&archive).unwrap();
    fs::write(archive.join("data.csv"), "local").unwrap();
    let server = Server::start(release(
        "archive",
        &[(
            "manifest.zip",
            manifest_zip(&[("data.csv", "conflicting bytes")]),
        )],
    ));
    let dest = root.parent().unwrap().join("mixed");
    let error = failure(github(
        &server,
        root.as_std_path(),
        &["--machine", "reproduce", "--path", dest.as_str()],
    ));
    assert!(error.contains("Sources disagree about raw-data"), "{error}");
    assert!(server.finish().iter().any(|p| p.ends_with("/assets/1")));
    assert!(!dest.join("input").exists());
    assert!(!dest.join("second").exists());
}

#[test]
fn replay_recovers_only_git_identified_output_file_lists_before_analysis() {
    let (_tmp, root) = github_project(&[("tracked", "input")]);
    fs::create_dir(root.join("input")).unwrap();
    fs::write(root.join("input/tracked"), "input").unwrap();
    fs::write(root.join(".projr/BUILDLOG.md"), "#### v1.2.4: release\n").unwrap();
    let config = root.join("_projr.yml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("  output:", "  docs: {path: site}\n  output:")
            .replace("scripts: []", "scripts: [analysis.py]"),
    )
    .unwrap();
    fs::write(root.join("analysis.py"), "from pathlib import Path\nPath('ran').touch()\nPath('results/out.txt').write_bytes(b'original')\n").unwrap();
    let row = |label: &str, v: &str, data: &str| proj::manifest::ManifestRow {
        label: label.into(),
        r#fn: "out.txt".into(),
        version: v.into(),
        hash: format!("{:x}", md5::compute(data)),
    };
    let store = root.join(".projr/manifests");
    proj::manifest_store::write(&store, &[row("output", "v1.2.4", "original")], None, false)
        .unwrap();
    let index = proj::manifest_store::read_index(&store, Some("output")).unwrap();
    let missing = store.join(proj::manifest_store::snapshot_path(&index[0]));
    fs::remove_file(&missing).unwrap();
    commit_replay_release(&root);
    let run = |name: &str, sources, options: &[&str]| {
        let dest = root.parent().unwrap().join(name);
        let server = Server::start(sources);
        let mut args = vec!["--machine", "reproduce", "--path", dest.as_str()];
        args.extend(options);
        let result = github(&server, root.as_std_path(), &args);
        (result, server.finish(), dest)
    };
    let archive = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let archive = Utf8Path::from_path(archive.path()).unwrap();
    let archive_store = archive.join("manifests");
    // A later version recorded exactly the missing output snapshot. The archive
    // also advertises docs; Git never recorded an identity for that directory.
    proj::manifest_store::write(
        &archive_store,
        &[
            row("output", "v2.0.0", "original"),
            row("docs", "v1.2.4", "unanchored"),
        ],
        None,
        false,
    )
    .unwrap();
    let asset = || {
        fs::read(
            proj::github_zip::metadata_zip(archive, proj::github_zip::MetadataKind::Manifest)
                .unwrap()
                .path(),
        )
        .unwrap()
    };
    fixture_git(
        &root,
        &[
            "remote",
            "set-url",
            "origin",
            "ssh://git@127.0.0.1/owner/repo.git",
        ],
    );
    let (output, paths, _) = run(
        "remote",
        release("archive", &[("manifest.zip", asset())]),
        &[],
    );
    let result = success(output);
    assert!(paths.iter().any(|p| p.ends_with("/assets/1")), "{paths:?}");
    let dirs = result["result"]["replay"]["comparison"]["directories"]
        .as_array()
        .unwrap();
    assert_eq!(dirs[0]["status"], "unrecorded");
    assert_eq!(dirs[1]["identical"], 1);
    assert!(!missing.exists());
    proj::manifest_store::write(
        &archive_store,
        &[row("output", "v1.2.4", "wrong")],
        None,
        false,
    )
    .unwrap();
    let (output, _, dest) = run(
        "contradiction",
        release("chosen", &[("manifest.zip", asset())]),
        &["--destination", "chosen"],
    );
    assert!(failure(output).contains("Project and archive disagree about output"));
    assert!(!dest.join("ran").exists());
    let (output, _, dest) = run(
        "contradictory-raw",
        release(
            "chosen",
            &[(
                "manifest.zip",
                manifest_zip(&[("tracked", "different bytes")]),
            )],
        ),
        &["--destination", "chosen"],
    );
    assert!(failure(output).contains("Sources disagree about raw-data"));
    assert!(!dest.join("ran").exists());
    let local = root.join("_archive/manifests");
    proj::manifest_store::write(&local, &[row("output", "v1.2.4", "original")], None, false)
        .unwrap();
    let (output, paths, _) = run("local", BTreeMap::new(), &[]);
    assert_eq!(
        success(output)["result"]["replay"]["comparison"]["directories"][1]["identical"],
        1
    );
    assert!(paths.is_empty());
    let entry = &proj::manifest_store::read_index(&local, Some("output")).unwrap()[0];
    fs::write(
        local.join(proj::manifest_store::snapshot_path(entry)),
        b"modified",
    )
    .unwrap();
    let (output, _, dest) = run("corrupt", BTreeMap::new(), &[]);
    assert!(failure(output).contains("snapshot checksum mismatch"));
    assert!(!dest.join("ran").exists());
    fixture_git(&root, &["remote", "remove", "origin"]);
    fs::remove_dir_all(local).unwrap();
    let csv = root.join("_archive/manifest.csv");
    proj::manifest::write(&csv, &[row("output", "v2.0.0", "original")]).unwrap();
    let (output, paths, _) = run("historical-legacy", BTreeMap::new(), &[]);
    assert_eq!(
        success(output)["result"]["replay"]["comparison"]["directories"][1]["identical"],
        1
    );
    assert!(paths.is_empty());
    fs::remove_file(csv).unwrap();
    let (output, paths, _) = run("unavailable", BTreeMap::new(), &[]);
    assert_eq!(
        success(output)["result"]["replay"]["comparison"]["directories"][1]["status"],
        "unrecorded"
    );
    assert!(paths.is_empty());
}

#[cfg(unix)]
#[test]
fn downloaded_zip_extraction_root_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let (_temporary, root) = project("store");
    let (zip, _) =
        proj::github_zip::directory_zip(Utf8Path::from_path(&root.join("input")).unwrap()).unwrap();
    let tree =
        proj::github_zip::extract_zip(Utf8Path::from_path(zip.path()).unwrap(), 1024).unwrap();
    assert_eq!(
        fs::metadata(tree.path()).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[cfg(target_os = "linux")]
#[path = "common/rename_fault.rs"]
mod rename_fault;

#[cfg(target_os = "linux")]
#[test]
fn failed_parent_rollback_keeps_children_in_the_reported_private_stage() {
    use std::os::unix::fs::PermissionsExt;
    let (temporary, root) = project("store");
    build(&root);
    let private = root.join("input/private");
    fs::create_dir(&private).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(private.join("old.csv"), "private").unwrap();
    fs::write(root.join("input/data.csv"), "edited").unwrap();
    let error = failure(
        command(&root)
            .args(["restore", "--destination", "local:arch", "--clear"])
            .env("LD_PRELOAD", rename_fault::rename_fault(temporary.path()))
            .env("PROJ_TEST_RENAME_ROOT", &root)
            .env("PROJ_TEST_FAIL_PARENT", "1")
            .output()
            .unwrap(),
    );
    assert!(error.contains("Original files retained in"), "{error}");
    assert!(!private.exists(), "{error}");
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"edited");
    let stage = fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".projr-get-")
        })
        .unwrap();
    assert!(error.contains(stage.to_str().unwrap()), "{error}");
    assert_eq!(
        fs::metadata(&stage).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::read(stage.join("aside/private/old.csv")).unwrap(),
        b"private"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn known_parents_do_not_each_rescan_all_siblings() {
    let (temporary, root) = project("store");
    let input = root.join("input");
    for i in 0..32 {
        let folder = input.join(format!("sample-{i}"));
        fs::create_dir_all(folder.join("new")).unwrap();
        fs::write(folder.join("new/data"), "wanted").unwrap();
    }
    build(&root);
    let shim = rename_fault::rename_fault(temporary.path());
    for empty in [false, true] {
        for i in 0..32 {
            let folder = input.join(format!("sample-{i}"));
            if empty {
                fs::remove_dir_all(folder.join("new")).unwrap();
                assert!(fs::read_dir(&folder).unwrap().next().is_none());
            } else {
                fs::rename(folder.join("new"), folder.join("old")).unwrap();
            }
        }
        fs::write(input.join("obsolete"), "remove").unwrap();
        let result = command(&root)
            .args(["restore", "--destination", "local:arch", "--clear"])
            .env("LD_PRELOAD", &shim)
            .env("PROJ_TEST_COUNT_DIR", &input)
            .output()
            .unwrap();
        let scans = String::from_utf8_lossy(&result.stderr)
            .matches("opened watched directory")
            .count();
        success(result);
        assert!(
            (1..32).contains(&scans),
            "{scans} root scans, empty={empty}"
        );
        assert!(!input.join("obsolete").exists());
        assert_eq!(
            fs::read(input.join("sample-31/new/data")).unwrap(),
            b"wanted"
        );
    }
}

#[test]
fn invalid_version_authority_stops_implicit_restore_before_replacing_files() {
    let (_temporary, root) = project("store");
    build(&root);
    let version = root.join("VERSION");
    let input = root.join("input/data.csv");
    fs::write(&input, b"edited").unwrap();
    let args = ["restore", "--destination", "local:arch", "--clear"];
    for invalid in ["broken", "1.2.4-rc.2", "1.2.4.5.6"] {
        fs::write(&version, invalid).unwrap();
        let result = proj(&root, &args);
        assert_eq!(fs::read(&input).unwrap(), b"edited", "{invalid}");
        assert!(failure(result).contains("VERSION"));
    }
    fs::remove_file(&version).unwrap();
    fs::create_dir(&version).unwrap();
    failure(proj(&root, &args));
    assert_eq!(fs::read(&input).unwrap(), b"edited");
    fs::remove_dir(&version).unwrap();
    fs::write(&version, b"broken").unwrap();
    let mut explicit = args.to_vec();
    explicit.extend(["--version", "1.2.4"]);
    success(proj(&root, &explicit));
    assert_eq!(fs::read(&input).unwrap(), b"abc");
    assert_eq!(fs::read(&version).unwrap(), b"broken");
}

#[test]
fn restore_protects_the_local_archive_before_installing_any_label() {
    for (destination, empty) in [
        ("store/archive", false),
        ("store", false),
        ("store/archive/raw-data", false),
        ("store/archive", true),
    ] {
        let (_temporary, root) = project("store/archive");
        if empty {
            fs::remove_dir_all(root.join("input")).unwrap();
            fs::create_dir(root.join("input")).unwrap();
        }
        build(&root);
        let config = root.join("_projr.yml");
        // Even after reconfiguration the recorded location is the source.
        let settings = fs::read_to_string(&config)
            .unwrap()
            .replace("path: store/archive", "path: moved")
            .replace("path: input", &format!("path: {destination}"));
        fs::write(&config, settings).unwrap();
        fs::write(root.join("results/result.txt"), "changed").unwrap();
        let before = files(&root);
        let labels = if empty { "raw-data" } else { "output,raw-data" };
        let result = proj(
            &root,
            &[
                "restore",
                "--destination",
                "local:arch",
                "--label",
                labels,
                "--clear",
            ],
        );
        assert_eq!(
            files(&root),
            before,
            "files changed for {destination}, empty={empty}"
        );
        let message = failure(result);
        assert!(message.contains("overlaps the source"), "{message}");
    }
}

#[test]
fn matching_and_recorded_empty_inputs_need_no_local_archive_payload() {
    let (_temporary, root) = project("store");
    fs::remove_dir_all(root.join("input")).unwrap();
    fs::create_dir(root.join("input")).unwrap();
    build(&root);
    fs::rename(root.join("store"), root.join("offline")).unwrap();
    for changed in [false, true] {
        if changed {
            fs::write(root.join("input/local.csv"), "old").unwrap();
        }
        if changed {
            let error = failure(proj(
                &root,
                &["restore", "--destination", "local:unknown", "--clear"],
            ));
            assert!(error.contains("Unknown local remote"), "{error}");
            assert_eq!(fs::read(root.join("input/local.csv")).unwrap(), b"old");
        }
        let value = success(proj(
            &root,
            &[
                "--machine",
                "restore",
                "--destination",
                "local:arch",
                "--clear",
            ],
        ));
        assert!(value["result"]["restore"]["source"].is_null());
        assert!(files(&root.join("input")).is_empty());
        assert!(!root.join("store").exists());
    }
}

#[test]
fn tagged_snapshots_verify_each_file_before_install_and_on_offline_reuse() {
    let (_temp, root) = project("store");
    let archive = root.join("store");
    let raw = archive.join("raw-data/v1.2.3");
    let output = archive.join("output/v1.2.3");
    fs::create_dir_all(&raw).unwrap();
    fs::create_dir_all(&output).unwrap();
    fs::write(
        archive.join("VERSION"),
        "Project: v1.2.3\nraw-data: v1.2.3\noutput: v1.2.3\n",
    )
    .unwrap();
    let row = |label: &str, name: &str, hash: String| proj::manifest::ManifestRow {
        label: label.into(),
        r#fn: name.into(),
        version: "v1.2.3".into(),
        hash,
    };
    // BLAKE3 value from projr c9c7fc6d's v1.2.4 n.csv snapshot.
    let digest = "blake3:0b76b5f3b7fde3f31082c26f3c7a432dc392a717fc49400afd3738c4c27d5152";
    let rows = [
        row("raw-data", "n.csv", digest.into()),
        row("raw-data", "note", format!("md5:{:x}", md5::compute("abc"))),
        row(
            "output",
            "result.txt",
            format!("sha256:{}", proj::manifest_store::sha256_hex(b"42\n")),
        ),
    ];
    let store = archive.join("manifests");
    proj::manifest_store::write(Utf8Path::from_path(&store).unwrap(), &rows, None, false).unwrap();
    let manifests = files(&store);
    fs::write(raw.join("n.csv"), "21\n").unwrap();
    fs::write(raw.join("note"), "abc").unwrap();
    fs::write(output.join("result.txt"), "99\n").unwrap();
    let get = [
        "get",
        "local",
        "--remote",
        "arch",
        "--label",
        "raw-data,output",
        "--out",
        "download",
        "--overwrite",
    ];
    let dest = root.join("download");
    for label in ["raw-data", "output"] {
        fs::create_dir_all(dest.join(label)).unwrap();
        fs::write(dest.join(label).join("old"), "original").unwrap();
    }
    let old = files(&dest);
    let error = failure(proj(&root, &get));
    assert!(error.contains("payload contradicts"), "{error}");
    assert_eq!(files(&dest), old);
    fs::write(output.join("result.txt"), "42\n").unwrap();
    success(proj(&root, &get));
    assert_eq!(files(&dest.join("raw-data")), files(&raw));
    assert_eq!(files(&dest.join("output")), files(&output));
    let restore = [
        "restore",
        "--destination",
        "local:arch",
        "--label",
        "raw-data,output",
        "--clear",
    ];
    success(proj(&root, &restore));
    // Both lists need repair. A bad second payload must leave both missing.
    fs::write(root.join("input/n.csv"), "edited").unwrap();
    fs::write(root.join("results/result.txt"), "edited").unwrap();
    let project = root.join(".projr/manifests");
    let project = Utf8Path::from_path(&project).unwrap();
    for entry in proj::manifest_store::read_index(project, None).unwrap() {
        fs::remove_file(project.join(proj::manifest_store::snapshot_path(&entry))).unwrap();
    }
    fs::write(output.join("result.txt"), "99\n").unwrap();
    let before = files(&root);
    let error = failure(proj(&root, &restore));
    assert!(error.contains("payload contradicts"), "{error}");
    assert_eq!(files(&root), before);
    fs::write(output.join("result.txt"), "42\n").unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let denied = project.join("output");
        let mode = fs::metadata(&denied).unwrap().permissions();
        let before = files(&root);
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o555)).unwrap();
        let probe = denied.join("probe");
        if fs::write(&probe, "").is_err() {
            let result = proj(&root, &restore);
            fs::set_permissions(&denied, mode).unwrap();
            let error = failure(result);
            assert!(error.contains("Cannot stage manifest file"), "{error}");
            assert_eq!(files(&root), before);
        } else {
            fs::set_permissions(&denied, mode).unwrap();
            fs::remove_file(probe).unwrap();
        }
    }
    success(proj(&root, &restore));
    assert_eq!(files(project.as_std_path()), manifests);
    fs::remove_dir_all(root.join("input")).unwrap();
    let source = [
        "source",
        "--remote",
        "arch",
        "--label",
        "raw-data",
        "--version",
        "1.2.3",
        "--cue",
        "if-change",
    ];
    success(proj(&root, &source));
    assert_eq!(files(&root.join("input")), files(&raw));
    assert_eq!(files(&store), manifests);
    fs::rename(&archive, root.join("offline")).unwrap();
    success(proj(&root, &restore));
    success(proj(&root, &source));
    fs::write(root.join("input/n.csv"), "edited").unwrap();
    failure(proj(&root, &source));
    failure(proj(&root, &restore));
    assert_eq!(fs::read(root.join("input/n.csv")).unwrap(), b"edited");
}

// A valid alternate CSV spelling has its own ID. Re-encoding it would change history.
fn replace_list(store: &Utf8Path, label: &str, bytes: &str) -> Utf8PathBuf {
    let mut index = proj::manifest_store::read_index(store, Some(label)).unwrap();
    assert_eq!(index.len(), 1);
    fs::remove_file(store.join(proj::manifest_store::snapshot_path(&index[0]))).unwrap();
    index[0].snapshot = proj::manifest_store::sha256_hex(bytes.as_bytes());
    fs::write(
        store.join(label).join("versions.csv"),
        proj::manifest_store::encode_index(&index),
    )
    .unwrap();
    let list = store.join(proj::manifest_store::snapshot_path(&index[0]));
    fs::write(&list, bytes).unwrap();
    list
}

fn tagged_row(version: &str) -> proj::manifest::ManifestRow {
    proj::manifest::ManifestRow {
        label: "raw-data".into(),
        r#fn: "data.csv".into(),
        version: version.into(),
        hash: format!("sha256:{}", proj::manifest_store::sha256_hex(b"restored")),
    }
}

#[test]
fn restore_refuses_a_native_alias_of_an_empty_parent_without_deletions() {
    let (_temp, root) = project("store");
    let archive = Utf8Path::from_path(&root).unwrap().join("store");
    let payload = archive.join("raw-data/v1.2.3");
    fs::create_dir_all(payload.join("sub")).unwrap();
    fs::write(payload.join("sub/notes.txt"), b"restored").unwrap();
    let mut row = tagged_row("v1.2.3");
    row.r#fn = "sub/notes.txt".into();
    proj::manifest_store::write(&archive.join("manifests"), &[row], None, false).unwrap();
    let input = root.join("input");
    fs::remove_dir_all(&input).unwrap();
    fs::create_dir_all(input.join("Sub")).unwrap();
    let alias = input.join("sub").exists();
    let restore = ["restore", "--destination", "local:arch"];
    let output = proj(&root, &restore);
    if alias {
        let error = failure(output);
        assert!(
            error.contains("Ambiguous native filesystem alias"),
            "{error}"
        );
        assert!(files(&input).is_empty());
        assert!(files(&root.join(".projr/manifests")).is_empty());
    } else {
        success(output);
        assert_eq!(files(&input), files(payload.as_std_path()));
        success(proj(&root, &restore));
    }
    assert!(input.join("Sub").is_dir());
    assert!(no_staging_left(&root));
}

#[test]
fn first_restore_preserves_exact_archive_list_for_a_second_restore() {
    let (_temp, root) = project("store");
    let archive = Utf8Path::from_path(&root).unwrap().join("store");
    let remote = archive.join("manifests");
    let payload = archive.join("raw-data/v1.2.3");
    fs::create_dir_all(&payload).unwrap();
    fs::write(payload.join("data.csv"), b"restored").unwrap();
    let row = tagged_row("v1.2.3");
    let bytes = format!("fn,hash\r\ndata.csv,{}\r\n", row.hash);
    proj::manifest_store::write(&remote, &[row], None, false).unwrap();
    let list = replace_list(&remote, "raw-data", &bytes);
    let restore = ["restore", "--destination", "local:arch", "--clear"];
    success(proj(&root, &restore));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"restored");
    fs::remove_dir_all(root.join("input")).unwrap();
    success(proj(&root, &restore));
    assert_eq!(files(&root.join("input")), files(payload.as_std_path()));
    let local = root
        .join(".projr/manifests/raw-data")
        .join(list.file_name().unwrap());
    assert_eq!(fs::read(local).unwrap(), bytes.as_bytes());
    fs::rename(archive, root.join("offline")).unwrap();
    success(proj(&root, &restore));
}

#[test]
fn first_restore_adds_the_earliest_matching_version_only_if_absent() {
    for keep_earlier in [false, true] {
        let (_temp, root) = project("store");
        let store = Utf8Path::from_path(&root).unwrap().join(".projr/manifests");
        let archive = Utf8Path::from_path(&root).unwrap().join("store");
        let older = archive.join("raw-data/v1.2.2");
        fs::create_dir_all(&older).unwrap();
        fs::write(older.join("data.csv"), b"restored").unwrap();
        let rows = [tagged_row("v1.2.2"), tagged_row("v1.2.3")];
        proj::manifest_store::write(&archive.join("manifests"), &rows, None, false).unwrap();
        if keep_earlier {
            let mut previous = tagged_row("v1.2.2");
            previous.hash = format!("md5:{:x}", md5::compute("other"));
            proj::manifest_store::write(&store, &[previous], None, false).unwrap();
        }
        success(proj(
            &root,
            &["restore", "--destination", "local:arch", "--clear"],
        ));
        let index = proj::manifest_store::read_index(&store, Some("raw-data")).unwrap();
        assert_eq!(index.len(), 2);
        assert_eq!(index[0].version, "v1.2.2");
        assert_eq!(index[1].version, "v1.2.3");
        assert_eq!(index[0].snapshot != index[1].snapshot, keep_earlier);
        assert_eq!(files(&root.join("input")), files(older.as_std_path()));
    }
}

#[test]
fn restore_uses_earlier_project_version_even_when_its_shared_list_is_missing() {
    for remove_list in [false, true] {
        let (_temp, root) = project("store");
        let store = Utf8Path::from_path(&root).unwrap().join(".projr/manifests");
        let archive = Utf8Path::from_path(&root).unwrap().join("store");
        let older = archive.join("raw-data/v1.2.2");
        fs::create_dir_all(&older).unwrap();
        fs::write(older.join("data.csv"), b"restored").unwrap();
        let rows = [tagged_row("v1.2.2"), tagged_row("v1.2.3")];
        proj::manifest_store::write(&store, &rows, None, false).unwrap();
        proj::manifest_store::write(&archive.join("manifests"), &rows[1..], None, false).unwrap();
        let original = files(store.as_std_path());
        if remove_list {
            let index = proj::manifest_store::read_index(&store, Some("raw-data")).unwrap();
            assert_eq!(index[0].snapshot, index[1].snapshot);
            fs::remove_file(store.join(proj::manifest_store::snapshot_path(&index[0]))).unwrap();
        }
        let restore = ["restore", "--destination", "local:arch", "--clear"];
        success(proj(&root, &restore));
        assert_eq!(files(&root.join("input")), files(older.as_std_path()));
        assert_eq!(files(store.as_std_path()), original);
        fs::rename(archive, root.join("offline")).unwrap();
        success(proj(&root, &restore));
    }
}

#[test]
fn earlier_legacy_archive_supplies_tagged_list_and_payload() {
    let (_temp, root) = project("store");
    let store = Utf8Path::from_path(&root).unwrap().join(".projr/manifests");
    let archive = Utf8Path::from_path(&root).unwrap().join("store");
    let older = archive.join("raw-data/v1.9.0");
    fs::create_dir_all(&older).unwrap();
    fs::write(older.join("data.csv"), b"restored").unwrap();
    fs::write(root.join("VERSION"), "v2.0.0\n").unwrap();
    proj::manifest::write(&archive.join("manifest.csv"), &[tagged_row("v1.9.0")]).unwrap();
    proj::manifest_store::write(&store, &[tagged_row("v2.0.0")], None, false).unwrap();
    let original = files(store.as_std_path());
    let index = proj::manifest_store::read_index(&store, Some("raw-data")).unwrap();
    fs::remove_file(store.join(proj::manifest_store::snapshot_path(&index[0]))).unwrap();
    let restore = ["restore", "--destination", "local:arch", "--clear"];
    success(proj(&root, &restore));
    assert_eq!(files(&root.join("input")), files(older.as_std_path()));
    assert_eq!(files(store.as_std_path()), original);
    fs::rename(archive, root.join("offline")).unwrap();
    success(proj(&root, &restore));
}

#[test]
fn tagged_list_from_earlier_archive_repairs_only_the_missing_project_snapshot() {
    let (_temp, root) = project("store");
    let root = Utf8Path::from_path(&root).unwrap();
    let project = root.join(".projr/manifests");
    let archive = root.join("store");
    let older = archive.join("raw-data/v1.9.0");
    fs::create_dir_all(&older).unwrap();
    fs::write(root.join("VERSION"), "v2.0.0\n").unwrap();
    fs::write(older.join("data.csv"), "restored").unwrap();
    proj::manifest_store::write(&project, &[tagged_row("v2.0.0")], None, false).unwrap();
    proj::manifest_store::write(
        &archive.join("manifests"),
        &[tagged_row("v1.9.0")],
        None,
        false,
    )
    .unwrap();
    let bytes = format!("fn,hash\r\ndata.csv,{}\r\n", tagged_row("v2.0.0").hash);
    let remote = archive.join("manifests");
    let missing = replace_list(&project, "raw-data", &bytes);
    replace_list(&remote, "raw-data", &bytes);
    let original = files(project.as_std_path());
    let restore = ["restore", "--destination", "local:arch", "--clear"];
    fs::remove_file(&missing).unwrap();
    let index = remote.join("raw-data/versions.csv");
    let before = fs::read(&index).unwrap();
    proj::manifest_store::write(&remote, &[tagged_row("v2.0.0")], None, false).unwrap();
    let inputs = files(&root.as_std_path().join("input"));
    assert!(failure(proj(root.as_std_path(), &restore)).contains("Sources disagree"));
    assert_eq!(files(&root.as_std_path().join("input")), inputs);
    assert!(!missing.exists());
    fs::write(index, before).unwrap();

    // First repair includes a payload change. The second needs only metadata.
    for _ in 0..2 {
        success(proj(root.as_std_path(), &restore));
        assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"restored");
        assert_eq!(files(project.as_std_path()), original);
        fs::rename(&archive, root.join("offline")).unwrap();
        success(proj(root.as_std_path(), &restore));
        fs::rename(root.join("offline"), &archive).unwrap();
        fs::remove_file(&missing).unwrap();
    }
}

#[test]
fn restore_rejects_corrupt_unindexed_file_list() {
    let (_temporary, root) = project("store");
    build(&root);
    let label = root.join(".projr/manifests/raw-data");
    fs::remove_file(label.join("versions.csv")).unwrap();
    let list = fs::read_dir(&label)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let valid = fs::read(&list).unwrap();
    fs::write(&list, "").unwrap();
    fs::write(root.join("input/data.csv"), "edited").unwrap();
    let args = ["restore", "--destination", "local:arch", "--clear"];
    let before = files(&root);
    let error = failure(proj(&root, &args));
    assert!(error.contains("checksum mismatch"), "{error}");
    assert_eq!(files(&root), before);
    fs::write(&list, valid).unwrap();
    let original = identity(&list);
    success(proj(&root, &args));
    assert_eq!(identity(&list), original);
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
}

#[cfg(unix)]
#[test]
fn restore_rejects_unreadable_provisional_index() {
    use std::os::unix::fs::PermissionsExt;
    let (_temporary, root) = project("store");
    build(&root);
    let store = root.join(".projr/manifests");
    fs::write(store.join("FORMAT"), "importing\n").unwrap();
    fs::write(root.join("input/data.csv"), "edited").unwrap();
    let before = files(&root);
    let folder = store.join("output");
    let mode = fs::metadata(&folder).unwrap().permissions();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
    let index = folder.join("versions.csv");
    if fs::symlink_metadata(&index).is_ok() {
        fs::set_permissions(folder, mode).unwrap();
        return;
    }
    let result = proj(
        &root,
        &["restore", "--destination", "local:arch", "--clear"],
    );
    fs::set_permissions(folder, mode).unwrap();
    let error = failure(result);
    assert!(
        error.contains("output/versions.csv") && error.contains("Permission denied"),
        "{error}"
    );
    assert_eq!(files(&root), before);
}

#[cfg(target_os = "linux")]
#[test]
fn restore_recovers_synced_description_and_keeps_failed_backup_private() {
    use std::os::unix::fs::PermissionsExt;
    let (temporary, root) = project("store");
    build(&root);
    let shim = rename_fault::rename_fault(temporary.path());
    fs::remove_dir_all(root.join(".projr/manifests")).unwrap();
    fs::remove_file(root.join("VERSION")).unwrap();
    fs::write(root.join("input/data.csv"), "edited").unwrap();
    let description = b"Package: example\r\nVersion: 1.2.3\r\n";
    fs::write(root.join("DESCRIPTION"), description).unwrap();
    let mut before = files(&root);
    for retain in [false, true] {
        let mut run = command(&root);
        run.args([
            "restore",
            "--destination",
            "local:arch",
            "--version",
            "1.2.4",
            "--clear",
        ])
        .env("TMPDIR", temporary.path())
        .env("LD_PRELOAD", &shim)
        .env("PROJ_TEST_RENAME_ROOT", &root)
        .env("PROJ_TEST_FAIL_VERSION", "1")
        .env_remove("PROJ_TEST_FAIL_ROLLBACK");
        if retain {
            run.env("PROJ_TEST_FAIL_ROLLBACK", "1");
        }
        let error = failure(run.output().unwrap());
        assert!(
            error.contains("denied VERSION after DESCRIPTION sync"),
            "{error}"
        );
        if retain {
            let backup = fs::read_dir(temporary.path())
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| {
                    p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("proj-build-recovery-")
                })
                .unwrap();
            assert!(error.contains(backup.to_str().unwrap()), "{error}");
            assert!(files(&backup).values().any(|bytes| bytes == description));
            assert_eq!(
                fs::metadata(backup).unwrap().permissions().mode() & 0o777,
                0o700
            );
            before.remove("DESCRIPTION");
        }
        assert_eq!(files(&root), before);
        assert!(!root.join(".projr/manifests").exists());
    }
}

#[test]
fn restore_refuses_recorded_zenodo_transport_without_contacting_github_or_blocking_local() {
    let (_temp, root) = github_project(&[("file.txt", "abc")]);
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  raw-data: {path: input}\nremotes:\n  local:\n    arch: {path: moved}\n",
    )
    .unwrap();
    fs::create_dir_all(root.join(".projr/builds")).unwrap();
    let build = serde_json::json!({
        "version":"v1.2.4",
        "destinations":{
            "github":{"archive":{"transport":"zenodo","repo":"zenodo/archive","destination":"draft-9"}},
            "local":{"arch":{"destination":"store"}}
        }
    });
    fs::write(root.join(".projr/builds/v1.2.4.json"), build.to_string()).unwrap();
    let data = root.join("store/raw-data/v1.2.4");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("file.txt"), "abc").unwrap();
    let server = Server::start(BTreeMap::new());
    for args in [
        &["restore"][..],
        &["restore", "--destination", "github:archive"],
        &["restore", "--destination", "zenodo:archive"],
    ] {
        let error = failure(github(&server, root.as_std_path(), args)).to_lowercase();
        assert!(
            error.contains("zenodo") && error.contains("transport"),
            "{error}"
        );
        assert!(!root.join("input").exists());
    }
    success(github(
        &server,
        root.as_std_path(),
        &["restore", "--destination", "local:arch"],
    ));
    assert_eq!(fs::read(root.join("input/file.txt")).unwrap(), b"abc");
    let requests = server.finish();
    assert!(requests.is_empty(), "{requests:?}");
}

#[test]
fn restore_uses_recorded_latest_github_layout_after_registration_removal() {
    restore_recorded_latest("");
}

#[test]
fn restore_uses_recorded_latest_github_layout_after_switch_to_cas() {
    restore_recorded_latest(
        "remotes:\n  github:\n    archive: {structure: cas, manifest-style: tree}\n",
    );
}

fn restore_recorded_latest(registration: &str) {
    let wanted = [("file.txt", "abc")];
    let (_temp, root) = github_project(&wanted);
    let config = root.join("_projr.yml");
    let current = fs::read_to_string(&config).unwrap();
    fs::write(config, current + registration).unwrap();
    fs::create_dir_all(root.join(".projr/builds")).unwrap();
    let build = serde_json::json!({
        "version":"v1.2.4",
        "yml":{"remotes":{"github":{"archive":{"structure":"latest","token":"foreign"}}}},
        "destinations":{"github":{"archive":{"repo":"owner/repo","destination":"archive"}}}
    });
    fs::write(root.join(".projr/builds/v1.2.4.json"), build.to_string()).unwrap();
    let payload = tempfile::tempdir().unwrap();
    fs::write(payload.path().join("file.txt"), "abc").unwrap();
    let server = Server::start(release(
        "archive",
        &[
            ("manifest.zip", manifest_zip(&wanted)),
            (
                "raw-data.zip",
                zip_of(&payload.path().canonicalize().unwrap()),
            ),
        ],
    ));
    success(github(&server, root.as_std_path(), &["restore"]));
    assert_eq!(fs::read(root.join("input/file.txt")).unwrap(), b"abc");
    assert!(
        server
            .finish()
            .iter()
            .any(|path| path == "/repos/owner/repo/releases/assets/2")
    );
}

#[test]
fn restore_refuses_zenodo_in_a_definition_with_no_resolved_upload() {
    let (_temp, root) = github_project(&[("file.txt", "abc")]);
    fs::create_dir_all(root.join(".projr/builds")).unwrap();
    let build = serde_json::json!({
        "version":"v1.2.4",
        "yml":{"remotes":{"github":{"archive":{"transport":"zenodo","repo":"zenodo/archive","tag":"draft-9"}}}},
        "destinations":[]
    });
    fs::write(root.join(".projr/builds/v1.2.4.json"), build.to_string()).unwrap();
    let server = Server::start(BTreeMap::new());
    let error = failure(github(
        &server,
        root.as_std_path(),
        &["restore", "--destination", "github:archive"],
    ));
    let requests = server.finish();
    assert!(requests.is_empty(), "{requests:?}");
    assert!(error.to_lowercase().contains("zenodo"), "{error}");
    assert!(!root.join("input").exists());
}

#[test]
fn restore_does_not_substitute_bare_release_assets_for_a_recorded_project() {
    let bytes = |content| {
        let payload = tempfile::tempdir().unwrap();
        fs::write(payload.path().join("file.txt"), content).unwrap();
        zip_of(&payload.path().canonicalize().unwrap())
    };
    let server = Server::start(release(
        "archive",
        &[
            ("manifest.zip", manifest_zip(&[("file.txt", "wrong")])),
            ("raw-data-v1.2.4.zip", bytes("wrong")),
            ("team-a-manifest.zip", manifest_zip(&[("file.txt", "team")])),
            ("team-a-raw-data-v1.2.4.zip", bytes("team")),
        ],
    ));
    let prefix = Some("team-a");
    for (definition, destination, valid) in [
        (prefix, prefix, true),
        (prefix, None, true),
        (None, prefix, true),
        (Some("missing"), None, false),
        (Some("other"), prefix, false),
    ] {
        let (_temp, root) = github_project(&[("file.txt", "team")]);
        fs::remove_dir_all(root.join(".projr/manifests")).unwrap();
        fs::create_dir_all(root.join(".projr/builds")).unwrap();
        let build = serde_json::json!({
            "version":"v1.2.4",
            "yml":{"remotes":{"github":{"archive":{"prefix":definition}}}},
            "destinations":{"github":{"archive":{"repo":"owner/repo","destination":"archive","prefix":destination}}}
        });
        fs::write(root.join(".projr/builds/v1.2.4.json"), build.to_string()).unwrap();
        let result = github(&server, root.as_std_path(), &["restore", "--clear"]);
        if valid {
            success(result);
            assert_eq!(fs::read(root.join("input/file.txt")).unwrap(), b"team");
        } else {
            let error = failure(result);
            assert!(error.to_lowercase().contains("prefix"), "{error}");
            assert!(!root.join("input").exists());
            assert!(!root.join(".projr/manifests").exists());
        }
    }
    let requests = server.finish();
    assert!(
        !requests
            .iter()
            .any(|p| p.ends_with("/assets/1") || p.ends_with("/assets/2")),
        "{requests:?}"
    );
}

#[test]
fn restore_accepts_default_github_registrations_in_json_history() {
    for definition in [serde_json::Value::Null, serde_json::json!([])] {
        let wanted = [("file.txt", "abc")];
        let (_temp, root) = github_project(&wanted);
        fs::create_dir_all(root.join(".projr/builds")).unwrap();
        let build = serde_json::json!({
            "version":"v1.2.4",
            "yml":{"remotes":{"github":{"archive":definition}}},
            "destinations":{"github":{"archive":{"repo":"owner/repo","destination":"archive","transport":"github","prefix":null}}}
        });
        fs::write(root.join(".projr/builds/v1.2.4.json"), build.to_string()).unwrap();
        let payload = tempfile::tempdir().unwrap();
        fs::write(payload.path().join("file.txt"), "abc").unwrap();
        let server = Server::start(release(
            "archive",
            &[
                ("manifest.zip", manifest_zip(&wanted)),
                (
                    "raw-data-v1.2.4.zip",
                    zip_of(&payload.path().canonicalize().unwrap()),
                ),
            ],
        ));
        let result = github(&server, root.as_std_path(), &["restore"]);
        server.finish();
        success(result);
        assert_eq!(fs::read(root.join("input/file.txt")).unwrap(), b"abc");
    }
}

#[test]
fn empty_restore_refuses_explicit_zenodo_without_requests_or_clearing() {
    refuse_empty_zenodo("zenodo:archive");
}

#[test]
fn empty_restore_refuses_recorded_zenodo_without_requests_or_clearing() {
    refuse_empty_zenodo("github:archive");
}

fn refuse_empty_zenodo(destination: &str) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  raw-data: {path: input}\n",
    )
    .unwrap();
    fs::write(root.join("VERSION"), "v1.2.4\n").unwrap();
    fs::write(
        root.join("manifest.csv"),
        "label,fn,version,hash\nraw-data,,v1.2.4,\n",
    )
    .unwrap();
    fs::create_dir(root.join("input")).unwrap();
    let file = root.join("input/local.csv");
    fs::write(&file, "edited").unwrap();
    if destination == "github:archive" {
        fs::create_dir_all(root.join(".projr/builds")).unwrap();
        let build = serde_json::json!({
            "version":"v1.2.4",
            "destinations":{"github":{"archive":{"transport":"zenodo","destination":"draft-9"}}}
        });
        fs::write(root.join(".projr/builds/v1.2.4.json"), build.to_string()).unwrap();
    }
    let server = Server::start(BTreeMap::new());
    let result = github(
        &server,
        root,
        &["restore", "--destination", destination, "--clear"],
    );
    assert!(server.finish().is_empty());
    assert_eq!(fs::read(file).unwrap(), b"edited");
    let error = failure(result).to_lowercase();
    assert!(
        error.contains("zenodo") && error.contains("transport"),
        "{error}"
    );
}

#[test]
fn restore_refuses_malformed_recorded_release_selectors_before_fallback() {
    let (_temp, root) = github_project(&[("file.txt", "team")]);
    fs::remove_dir_all(root.join(".projr/manifests")).unwrap();
    fs::create_dir_all(root.join(".projr/builds")).unwrap();
    fs::create_dir(root.join("input")).unwrap();
    let file = root.join("input/file.txt");
    fs::write(&file, "edited").unwrap();
    let payload = tempfile::tempdir().unwrap();
    fs::write(payload.path().join("file.txt"), "wrong").unwrap();
    let server = Server::start(release(
        "archive",
        &[
            ("manifest.zip", manifest_zip(&[("file.txt", "wrong")])),
            (
                "raw-data-v1.2.4.zip",
                zip_of(&payload.path().canonicalize().unwrap()),
            ),
        ],
    ));
    for definition in [
        serde_json::json!({"repo":"owner/repo","tag":["team-a"]}),
        serde_json::json!({"repo":"owner/repo","title":false}),
        serde_json::json!({"repo":["owner/repo"]}),
        serde_json::json!({"repo":"owner/repo","tag":" "}),
        serde_json::json!({"repo":"owner/repo","title":"team\na"}),
        serde_json::json!({"repo":"owner/repo/extra"}),
    ] {
        let build = serde_json::json!({
            "version":"v1.2.4",
            "yml":{"remotes":{"github":{"archive":definition}}},
            "destinations":[]
        });
        fs::write(root.join(".projr/builds/v1.2.4.json"), build.to_string()).unwrap();
        let result = github(&server, root.as_std_path(), &["restore", "--clear"]);
        assert_eq!(fs::read(&file).unwrap(), b"edited", "{definition}");
        assert!(!root.join(".projr/manifests").exists());
        let error = failure(result);
        assert!(error.to_lowercase().contains("recorded"), "{error}");
    }
    let requests = server.finish();
    assert!(requests.is_empty(), "{requests:?}");
}
