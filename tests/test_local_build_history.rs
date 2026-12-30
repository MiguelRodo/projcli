//! Disposable producer archives using projr c9c7fc6d R/buildlog.R's JSON layout.
use serde_json::json;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn project() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join(".projr/builds")).unwrap();
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  raw-data: {path: input}\nremotes:\n  local:\n    arch: {path: moved}\n",
    )
    .unwrap();
    let mut history = String::from("label,fn,version,hash\n");
    for version in ["v1.8.0", "v1.9.0", "v1.10.0"] {
        let archive = root.join(format!("archives/{version}"));
        let data = archive.join("raw-data").join(version);
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("file.txt"), version).unwrap();
        let row = format!("raw-data,file.txt,{version},{:x}\n", md5::compute(version));
        history.push_str(&row);
        fs::write(
            archive.join("manifest.csv"),
            format!("label,fn,version,hash\n{row}"),
        )
        .unwrap();
    }
    fs::write(root.join("manifest.csv"), history).unwrap();
    temp
}

fn record(root: &Path, version: &str) {
    let json = json!({
        "version": version, "profile": ["research", "print"],
        "yml": {"remotes":{"local":{"arch":{"path":"archives/@uuid"}}}},
        "pipeline": {"name": [], "steps": []}, "raw_sources": [],
        "destinations":{"local":{"arch":{
            "title":"arch", "destination":format!("archives/{version}"),
            "repo":null, "prefix":null, "transport":null
        }}}
    });
    fs::write(
        root.join(format!(".projr/builds/{version}.json")),
        json.to_string(),
    )
    .unwrap();
}

fn markdown(version: &str, destination: &str) -> String {
    format!(
        "#### {version}: release\n**Resolved archive destinations**\n```yaml\nlocal:\n  arch:\n    destination: {destination}\n```\n"
    )
}

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_proj"))
        .env_clear()
        .current_dir(root)
        .arg("--project")
        .arg(root)
        .args(args)
        .output()
        .unwrap()
}

#[track_caller]
fn installed(output: Output, file: &Path, version: &str) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_to_string(file).unwrap(), version);
}

fn restore(root: &Path, extra: &[&str]) -> Output {
    run(
        root,
        &[
            &["restore", "--destination", "local:arch", "--clear"][..],
            extra,
        ]
        .concat(),
    )
}

#[test]
fn local_get_selects_numeric_latest_and_exact_json_ahead_of_markdown() {
    let temp = project();
    let consumer = tempfile::tempdir().unwrap();
    let root = temp.path();
    record(root, "v1.10.0");
    record(root, "v1.9.0");
    fs::write(root.join(".projr/builds/notes.json"), "ignored").unwrap();
    fs::write(
        root.join(".projr/BUILDLOG.md"),
        markdown("v2.0.0", "wrong") + &markdown("v1.9.0", "wrong"),
    )
    .unwrap();
    fs::write(root.join("VERSION"), "v1.8.0\n").unwrap();

    installed(
        run(
            consumer.path(),
            &[
                "get",
                "local",
                "--path",
                root.to_str().unwrap(),
                "--out",
                "latest",
                "--label",
                "raw-data",
            ],
        ),
        &consumer.path().join("latest/raw-data/file.txt"),
        "v1.10.0",
    );
    // Exact reads must not parse unrelated damage.
    fs::write(root.join(".projr/builds/v1.10.0.json"), "{").unwrap();
    installed(
        run(
            root,
            &[
                "get",
                "local",
                "--remote",
                "arch",
                "--version",
                "1.9.0",
                "--out",
                "exact",
                "--label",
                "raw-data",
            ],
        ),
        &root.join("exact/raw-data/file.txt"),
        "v1.9.0",
    );
}

#[test]
fn restore_preserves_checkout_version_and_explicit_selection_before_latest_json() {
    let temp = project();
    let root = temp.path();
    record(root, "v1.9.0");
    record(root, "v1.10.0");
    let file = root.join("input/file.txt");
    fs::write(root.join("VERSION"), "v1.9.0\n").unwrap();
    installed(restore(root, &[]), &file, "v1.9.0");
    installed(restore(root, &["--version", "1.10.0"]), &file, "v1.10.0");
    assert_eq!(
        fs::read_to_string(root.join("VERSION")).unwrap(),
        "v1.9.0\n"
    );
    fs::remove_file(root.join("VERSION")).unwrap();
    fs::remove_file(&file).unwrap();
    installed(restore(root, &[]), &file, "v1.10.0");
}

#[test]
fn restore_searches_each_legacy_log_for_the_requested_missing_json() {
    let temp = project();
    let root = temp.path();
    record(root, "v1.10.0");
    fs::create_dir(root.join(".projr/legacy")).unwrap();
    fs::write(
        root.join(".projr/legacy/BUILDLOG.md"),
        markdown("v1.9.0", "archives/v1.9.0"),
    )
    .unwrap();
    fs::write(root.join(".projr/BUILDLOG.md"), markdown("v1.9.0", "wrong")).unwrap();
    fs::write(
        root.join("BUILDLOG.md"),
        markdown("v1.8.0", "archives/v1.8.0"),
    )
    .unwrap();
    for version in ["v1.9.0", "v1.8.0"] {
        installed(
            restore(root, &["--version", version]),
            &root.join("input/file.txt"),
            version,
        );
    }
}

#[test]
fn damaged_selected_json_never_switches_to_markdown_or_overwrites_edits() {
    let temp = project();
    let root = temp.path();
    fs::write(
        root.join(".projr/BUILDLOG.md"),
        markdown("v1.10.0", "archives/v1.10.0"),
    )
    .unwrap();
    fs::create_dir(root.join("input")).unwrap();
    let file = root.join("input/file.txt");
    fs::write(&file, "edited").unwrap();
    for damaged in [
        r#"{"message":"private-marker","#,
        r#"{"message":"private-marker","version":"v1.9.0"}"#,
        r#"{"version":"v1.10.0","destinations":{"local":{"arch":{"destination":["private-marker"]}}}}"#,
    ] {
        fs::write(root.join(".projr/builds/v1.10.0.json"), damaged).unwrap();
        for extra in [&[][..], &["--version", "1.10.0"]] {
            let output = restore(root, extra);
            assert!(!output.status.success());
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                error.contains("v1.10.0") && !error.contains("private-marker"),
                "{error}"
            );
            assert_eq!(fs::read_to_string(&file).unwrap(), "edited");
            assert!(!root.join("VERSION").exists());
        }
    }
}

#[test]
fn completed_attempt_keeps_priority_for_version_and_destination() {
    let temp = project();
    let root = temp.path();
    record(root, "v1.10.0");
    fs::write(root.join(".projr/builds/v1.9.0.json"), "{").unwrap();
    let id = "attempt-000000000000000000000001";
    let attempt = json!({
        "schema_version":1,"attempt_id":id,"started_at":"2026-01-01T00:00:00Z",
        "recorded_at":"2026-01-01T00:00:01Z","profiles":[],"build_mode":"production",
        "release_version":"v1.9.0","version_before":"v1.8.0","local_build":"completed",
        "stage":"end_hooks_and_next_dev","status":"completed","distribution_may_have_started":true,
        "operations":[],"git":{"commit":"not_requested","push":"not_requested"},
        "destinations":{"uuid":"test","targets":[{"provider":"local","title":"arch","path":"archives/v1.9.0"}]}
    });
    fs::create_dir(root.join(".projr/attempts")).unwrap();
    fs::write(
        root.join(format!(".projr/attempts/{id}.json")),
        attempt.to_string(),
    )
    .unwrap();
    installed(restore(root, &[]), &root.join("input/file.txt"), "v1.9.0");
}

#[test]
fn oversized_record_blocks_local_get_before_overwrite() {
    let temp = project();
    let root = temp.path();
    record(root, "v1.10.0");
    let path = root.join(".projr/builds/v1.10.0.json");
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    let file = root.join("out/raw-data/file.txt");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "edited").unwrap();
    let output = run(
        root,
        &[
            "get",
            "local",
            "--remote",
            "arch",
            "--version",
            "1.10.0",
            "--out",
            "out",
            "--label",
            "raw-data",
            "--overwrite",
        ],
    );
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Cannot read build record for v1.10.0")
    );
    assert_eq!(fs::read_to_string(file).unwrap(), "edited");
}

#[cfg(unix)]
#[test]
fn linked_record_cannot_supply_an_archive_or_fall_through_to_markdown() {
    let temp = project();
    let root = temp.path();
    record(root, "v1.10.0");
    let path = root.join(".projr/builds/v1.10.0.json");
    let other = root.join("other.json");
    fs::rename(&path, &other).unwrap();
    std::os::unix::fs::symlink(other, path).unwrap();
    fs::write(
        root.join("BUILDLOG.md"),
        markdown("v1.10.0", "archives/v1.10.0"),
    )
    .unwrap();
    assert!(!restore(root, &[]).status.success());
    assert!(!root.join("input").exists());
    assert!(!root.join("VERSION").exists());
}

#[test]
fn unversioned_local_remote_uses_active_path_unless_the_build_recorded_a_destination() {
    let temp = project();
    let root = temp.path();
    for version in ["v1.9.0", "v1.10.0"] {
        fs::write(root.join(format!("archives/{version}/VERSION")), version).unwrap();
    }
    fs::rename(root.join("archives/v1.10.0"), root.join("moved")).unwrap();
    let path = root.join(".projr/builds/v1.9.0.json");
    let previous = json!({
        "version":"v1.9.0", "destinations":[],
        "yml":{"remotes":{"local":{"arch":{"path":"archives/v1.9.0"}}}}
    });
    fs::write(path, previous.to_string()).unwrap();
    let get = || {
        run(
            root,
            &[
                "get",
                "local",
                "--remote",
                "arch",
                "--out",
                "out",
                "--label",
                "raw-data",
                "--overwrite",
            ],
        )
    };
    let file = root.join("out/raw-data/file.txt");
    installed(get(), &file, "v1.10.0");
    record(root, "v1.9.0");
    installed(get(), &file, "v1.9.0");
}

#[test]
fn local_get_reads_recorded_inputs_and_protects_both_directory_mappings() {
    let producer = project();
    let root = producer.path();
    let consumer = tempfile::tempdir().unwrap();
    let base = consumer.path().canonicalize().unwrap();
    // Outside the producer root so both mappings need their own overlap guard.
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/research\n").unwrap();
    let recorded = base.join("research/v1.10.0/inputs");
    let active = base.join("v1.10.0/reconfigured-inputs");
    for (dir, bytes) in [(&recorded, "v1.10.0"), (&active, "edited")] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("file.txt"), bytes).unwrap();
    }
    fs::write(
        root.join("_projr.yml"),
        json!({
            "directories":{"raw-data":{"path":base.join("@version/reconfigured-inputs")}}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        root.join(".projr/builds/v1.10.0.json"),
        json!({
            "version":"v1.10.0","yml":{"directories":{"raw-data":{"path":base.join("@branch/@version/inputs")}}}
        })
        .to_string(),
    )
    .unwrap();
    let get = |out: &str| {
        run(
            &base,
            &[
                "get",
                "local",
                "--path",
                root.to_str().unwrap(),
                "--label",
                "raw-data",
                "--out",
                out,
                "--overwrite",
            ],
        )
    };
    installed(get("out"), &base.join("out/raw-data/file.txt"), "v1.10.0");
    for out in ["research/v1.10.0/inputs", "v1.10.0/reconfigured-inputs"] {
        let result = get(out);
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("overlaps the source"), "{error}");
        assert!(!base.join(out).join("raw-data").exists());
    }
}

#[test]
fn exact_restore_uses_recorded_local_layout_and_label_setting() {
    for (layout, append, payload) in [("latest", true, "raw-data"), ("archive", false, "v1.10.0")] {
        let temp = project();
        let root = temp.path();
        let store = root.join("store");
        let data = store.join(payload);
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("file.txt"), "v1.10.0").unwrap();
        fs::copy(
            root.join("archives/v1.10.0/manifest.csv"),
            store.join("manifest.csv"),
        )
        .unwrap();
        let build = json!({
            "version":"v1.10.0",
            "yml":{"remotes":{"local":{"arch":{
                "path":"store","structure":layout,"path-append-label":append,"title":"arch"
            }}}},
            "destinations":{"local":{"arch":{"destination":"store"}}}
        });
        fs::write(root.join(".projr/builds/v1.10.0.json"), build.to_string()).unwrap();
        installed(
            restore(root, &["--version", "1.10.0"]),
            &root.join("input/file.txt"),
            "v1.10.0",
        );
    }
}

#[track_caller]
fn check_exact_reads_without_active_registration(root: &Path) {
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  raw-data: {path: input}\n",
    )
    .unwrap();
    let consumer = tempfile::tempdir().unwrap();
    installed(
        run(
            consumer.path(),
            &[
                "get",
                "local",
                "--path",
                root.to_str().unwrap(),
                "--version",
                "1.10.0",
                "--label",
                "raw-data",
                "--out",
                "out",
            ],
        ),
        &consumer.path().join("out/raw-data/file.txt"),
        "v1.10.0",
    );
    installed(
        run(
            root,
            &[
                "get",
                "local",
                "--remote",
                "arch",
                "--version",
                "1.10.0",
                "--label",
                "raw-data",
                "--out",
                "out",
            ],
        ),
        &root.join("out/raw-data/file.txt"),
        "v1.10.0",
    );
    installed(
        restore(root, &["--version", "1.10.0"]),
        &root.join("input/file.txt"),
        "v1.10.0",
    );
}

#[test]
fn exact_reads_fall_back_per_title_to_legacy_inline_local_layout() {
    let temp = project();
    let root = temp.path();
    fs::create_dir(root.join("store")).unwrap();
    fs::rename(
        root.join("archives/v1.10.0/raw-data/v1.10.0"),
        root.join("store/raw-data"),
    )
    .unwrap();
    fs::copy(
        root.join("archives/v1.10.0/manifest.csv"),
        root.join("store/manifest.csv"),
    )
    .unwrap();
    fs::create_dir(root.join(".projr/legacy")).unwrap();
    fs::write(
        root.join(".projr/legacy/BUILDLOG.md"),
        markdown("v1.10.0", "store")
            + "**`projr` config**\n```yaml\n\
               remotes: {local: {other: {path: elsewhere}}}\n\
               build: {local: {arch: {path: store, structure: latest}}}\n```\n",
    )
    .unwrap();
    check_exact_reads_without_active_registration(root);
}

#[test]
fn exact_reads_use_null_registration_defaults_ahead_of_legacy_inline_layout() {
    let temp = project();
    let root = temp.path();
    let build = json!({
        "version":"v1.10.0",
        "yml":{
            "remotes":{"local":{"arch":null}},
            "build":{"local":{"arch":{"path":"elsewhere","structure":"latest"}}}
        },
        "destinations":{"local":{"arch":{"destination":"archives/v1.10.0"}}}
    });
    fs::write(root.join(".projr/builds/v1.10.0.json"), build.to_string()).unwrap();
    check_exact_reads_without_active_registration(root);
}

#[test]
fn restore_accepts_a_recorded_local_title_removed_from_current_configuration() {
    let temp = project();
    let root = temp.path();
    record(root, "v1.10.0");
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  raw-data: {path: input}\n",
    )
    .unwrap();
    let unknown = run(
        root,
        &["restore", "--destination", "local:unknown", "--clear"],
    );
    assert!(!unknown.status.success());
    let error = String::from_utf8_lossy(&unknown.stderr);
    assert!(error.contains("Unknown local remote: unknown"), "{error}");
    assert!(!root.join("input").exists());
    assert!(!root.join("VERSION").exists());

    installed(restore(root, &[]), &root.join("input/file.txt"), "v1.10.0");
}

#[test]
fn named_get_protects_current_archive_after_move() {
    protect_named_archive(false);
}

#[test]
fn local_restore_protects_current_archive_after_move() {
    protect_named_archive(true);
}

fn protect_named_archive(restoring: bool) {
    for archive in ["moved", "archives/v1.11.0"] {
        let temp = project();
        let root = temp.path();
        record(root, "v1.10.0");
        record(root, "v1.11.0");
        let file = root.join(archive).join("raw-data/v1.11.0/new.csv");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "new input").unwrap();
        let result = if restoring {
            let yml = json!({
                "directories":{"raw-data":{"path":archive}},
                "remotes":{"local":{"arch":{"path":"moved"}}}
            });
            fs::write(root.join("_projr.yml"), yml.to_string()).unwrap();
            restore(root, &["--version", "1.10.0"])
        } else {
            named_overwrite(root, archive)
        };
        assert_eq!(fs::read(&file).unwrap(), b"new input", "{archive}");
        assert!(!root.join(archive).join("raw-data/file.txt").exists());
        assert!(!root.join(archive).join("file.txt").exists());
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("overlaps the source"), "{archive}: {error}");
    }
}

#[test]
fn empty_snapshot_overwrite_protects_current_versioned_producer_inputs() {
    protect_producer_inputs("@version", &["v1.11.0"], "overlaps the source");
}

#[test]
fn empty_snapshot_overwrite_protects_versioned_producer_inputs() {
    protect_producer_inputs("@version", &["@version", "v1.10.0"], "overlaps the source");
}

#[test]
fn empty_snapshot_overwrite_protects_git_tag_producer_inputs() {
    protect_producer_inputs("@git-tag", &["v1.10.0"], "@git-tag");
}

fn protect_producer_inputs(token: &str, outputs: &[&str], reason: &str) {
    let producer = project();
    let root = producer.path();
    let consumer = tempfile::tempdir().unwrap();
    let base = consumer.path().canonicalize().unwrap();
    fs::write(
        root.join("manifest.csv"),
        "label,fn,version,hash\nraw-data,,v1.10.0,\n",
    )
    .unwrap();
    let build = json!({
        "version":"v1.10.0",
        "yml":{"directories":{"raw-data":{"path":base.join(token).join("raw-data")}}}
    });
    fs::write(root.join(".projr/builds/v1.10.0.json"), build.to_string()).unwrap();
    fs::write(
        root.join("_projr.yml"),
        serde_json::to_string(&build["yml"]).unwrap(),
    )
    .unwrap();
    let current = json!({"version":"v1.11.0", "yml":build["yml"]});
    fs::write(root.join(".projr/builds/v1.11.0.json"), current.to_string()).unwrap();
    // Keep the expanded path absent during the literal case so the empty list matches.
    for &directory in outputs {
        let file = base.join(directory).join("raw-data/new.txt");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "new input").unwrap();
        let result = run(
            &base,
            &[
                "get",
                "local",
                "--path",
                root.to_str().unwrap(),
                "--version",
                "1.10.0",
                "--label",
                "raw-data",
                "--out",
                directory,
                "--overwrite",
            ],
        );
        assert_eq!(fs::read(&file).unwrap(), b"new input");
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn markdown_registration_cannot_use_json_empty_array_defaults() {
    let temp = project();
    let root = temp.path();
    let log = markdown("v1.10.0", "archives/v1.10.0")
        + "**`projr` config**\n```yaml\nremotes: {local: {arch: []}}\n```\n";
    fs::write(root.join("BUILDLOG.md"), log).unwrap();
    fs::create_dir(root.join("input")).unwrap();
    let file = root.join("input/file.txt");
    fs::write(&file, "edited").unwrap();
    let result = restore(root, &["--version", "1.10.0"]);
    assert_eq!(fs::read(file).unwrap(), b"edited");
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("Invalid recorded local layout"), "{error}");
}

#[test]
fn invalid_recorded_provider_map_cannot_select_the_active_archive() {
    let temp = project();
    let root = temp.path();
    fs::rename(root.join("archives/v1.10.0"), root.join("moved")).unwrap();
    let build = json!({
        "version":"v1.10.0","destinations":[],
        "yml":{"remotes":{"local":[{"arch":{"path":"old"}}]}}
    });
    fs::write(root.join(".projr/builds/v1.10.0.json"), build.to_string()).unwrap();
    assert_named_overwrite_refused(root);
}

#[test]
fn invalid_recorded_local_path_cannot_select_the_default_archive() {
    let temp = project();
    let root = temp.path();
    fs::rename(root.join("archives/v1.10.0"), root.join("_archive")).unwrap();
    for remote in [
        json!([{}]),
        json!({"path":["broken"]}),
        json!({"structure":"broken"}),
        json!({"path-append-label":1}),
    ] {
        let build = json!({
            "version":"v1.10.0","destinations":[],
            "yml":{"remotes":{"local":{"arch":remote}}}
        });
        fs::write(root.join(".projr/builds/v1.10.0.json"), build.to_string()).unwrap();
        assert_named_overwrite_refused(root);
    }
}

fn active_archive(remote: serde_json::Value) -> tempfile::TempDir {
    let temp = project();
    let root = temp.path();
    fs::rename(root.join("archives/v1.10.0"), root.join("_archive")).unwrap();
    let config = json!({
        "directories":{"raw-data":{"path":"input"}},
        "remotes":{"local":{"arch":remote}}
    });
    fs::write(root.join("_projr.yml"), config.to_string()).unwrap();
    temp
}

#[test]
fn invalid_active_local_path_cannot_select_the_default_archive() {
    let temp = active_archive(json!({"path":["broken"]}));
    assert_named_overwrite_refused(temp.path());
}

#[test]
fn invalid_active_local_structure_cannot_select_the_default_archive() {
    let temp = active_archive(json!({"structure":46}));
    assert_named_overwrite_refused(temp.path());
}

#[test]
fn invalid_active_local_append_cannot_select_the_default_archive() {
    let temp = active_archive(json!({"path-append-label":"nope"}));
    assert_named_overwrite_refused(temp.path());
}

#[test]
fn active_local_defaults_accept_null_and_empty_registrations() {
    for remote in [json!(null), json!({})] {
        let temp = active_archive(remote);
        let root = temp.path();
        installed(
            named_overwrite(root, "out"),
            &root.join("out/raw-data/file.txt"),
            "v1.10.0",
        );
    }
}

#[test]
fn recorded_local_layout_takes_precedence_over_invalid_active_local_path() {
    let temp = project();
    let root = temp.path();
    let config = json!({
        "directories":{"raw-data":{"path":"input"}},
        "remotes":{"local":{"arch":{"path":["broken"]},"unselected":{"structure":46}}}
    });
    fs::write(root.join("_projr.yml"), config.to_string()).unwrap();
    record(root, "v1.10.0");
    installed(
        named_overwrite(root, "out"),
        &root.join("out/raw-data/file.txt"),
        "v1.10.0",
    );
}

fn assert_named_overwrite_refused(root: &Path) {
    let file = root.join("out/raw-data/file.txt");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "edited").unwrap();
    let result = named_overwrite(root, "out");
    assert_eq!(fs::read(&file).unwrap(), b"edited");
    assert!(!result.status.success());
}

fn named_overwrite(root: &Path, out: &str) -> Output {
    run(
        root,
        &[
            "get",
            "local",
            "--remote",
            "arch",
            "--version",
            "1.10.0",
            "--out",
            out,
            "--label",
            "raw-data",
            "--overwrite",
        ],
    )
}

#[test]
fn empty_restore_protects_home_relative_recorded_archive() {
    let temp = project();
    let root = temp.path();
    let home = tempfile::tempdir().unwrap();
    let archive = home.path().canonicalize().unwrap().join("store");
    fs::create_dir(&archive).unwrap();
    let backup = archive.join("backup.csv");
    fs::write(&backup, "only copy").unwrap();
    fs::write(
        root.join("_projr.yml"),
        json!({"directories":{"raw-data":{"path":archive}}}).to_string(),
    )
    .unwrap();
    fs::write(
        root.join("manifest.csv"),
        "label,fn,version,hash\nraw-data,,v1.10.0,\n",
    )
    .unwrap();
    let build = json!({
        "version":"v1.10.0","destinations":[],
        "yml":{"remotes":{"local":{"arch":{"path":"~/store"}}}}
    });
    fs::write(root.join(".projr/builds/v1.10.0.json"), build.to_string()).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_proj"))
        .env_clear()
        .env("HOME", home.path())
        .current_dir(root)
        .args(["restore", "--destination", "local:arch", "--clear"])
        .output()
        .unwrap();
    assert_eq!(fs::read(&backup).unwrap(), b"only copy");
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("overlaps the source"), "{error}");
}

#[test]
fn ordinary_get_excludes_recorded_cas_and_xet_archives() {
    let producer = project();
    let root = producer.path();
    let consumer = tempfile::tempdir().unwrap();
    let out = consumer.path().canonicalize().unwrap();
    let file = out.join("raw-data/file.txt");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "edited").unwrap();
    for structure in ["cas", "xet"] {
        let build = json!({
            "version":"v1.10.0","destinations":[],
            "yml":{"remotes":{"local":{"arch":{"structure":structure,"path":"archives/v1.10.0"}}}}
        });
        fs::write(root.join(".projr/builds/v1.10.0.json"), build.to_string()).unwrap();
        for selection in [["--remote", "arch"], ["--path", root.to_str().unwrap()]] {
            let result = run(
                root,
                &[
                    "get",
                    "local",
                    selection[0],
                    selection[1],
                    "--version",
                    "1.10.0",
                    "--out",
                    out.to_str().unwrap(),
                    "--label",
                    "raw-data",
                    "--overwrite",
                ],
            );
            assert_eq!(
                fs::read(&file).unwrap(),
                b"edited",
                "{structure} {selection:?}"
            );
            assert!(!result.status.success());
        }
    }
}

#[test]
fn get_local_reads_manifest_verified_literal_producer_input() {
    read_literal_input("@version");
}

#[test]
fn get_local_reads_literal_branch_input_outside_git() {
    read_literal_input("@branch");
}

#[test]
fn get_local_reads_literal_uuid_input_without_attempt() {
    read_literal_input("@uuid");
}

fn read_literal_input(token: &str) {
    let producer = project();
    let root = producer.path();
    let consumer = tempfile::tempdir().unwrap();
    let path = format!("{token}/raw-data");
    let yml = json!({"directories":{"raw-data":{"path":path}}});
    fs::write(root.join("_projr.yml"), yml.to_string()).unwrap();
    let literal = root.join(path);
    fs::create_dir_all(&literal).unwrap();
    fs::write(literal.join("file.txt"), "v1.10.0").unwrap();
    let get = |out: &str| {
        run(
            consumer.path(),
            &[
                "get",
                "local",
                "--path",
                root.to_str().unwrap(),
                "--version",
                "1.10.0",
                "--out",
                out,
                "--label",
                "raw-data",
            ],
        )
    };
    installed(
        get("out"),
        &consumer.path().join("out/raw-data/file.txt"),
        "v1.10.0",
    );

    // An explicit recorded path disables the literal fallback even with the same spelling.
    fs::write(
        root.join(".projr/builds/v1.10.0.json"),
        json!({"version":"v1.10.0","yml":yml}).to_string(),
    )
    .unwrap();
    assert!(!get("recorded").status.success());
    assert!(!consumer.path().join("recorded/raw-data/file.txt").exists());
}

#[test]
fn empty_snapshot_overwrite_protects_current_archive_after_move() {
    protect_current_archive("current", "current", false);
    protect_current_archive("v1.11.0", "v1.11.0", true);
}

#[test]
fn empty_snapshot_overwrite_protects_current_version_archive_after_move() {
    protect_current_archive("@version", "v1.11.0", true);
}

#[test]
fn empty_snapshot_overwrite_protects_current_uuid_archive_after_move() {
    protect_current_archive("@uuid", "178dadd1-4036-4814-94ab-5f3a59888d88", true);
}

fn protect_current_archive(path: &str, destination: &str, recorded: bool) {
    let producer = project();
    let root = producer.path();
    let consumer = tempfile::tempdir().unwrap();
    let base = consumer.path().canonicalize().unwrap();
    let current = base.join(destination);
    let file = current.join("raw-data/v1.11.0/new.csv");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "new input").unwrap();
    let history = format!(
        "label,fn,version,hash\nraw-data,new.csv,v1.11.0,{:x}\n",
        md5::compute("new input")
    );
    fs::write(current.join("manifest.csv"), &history).unwrap();
    let yml = json!({
        "directories":{"raw-data":{"path":"input"}},
        "remotes":{"local":{"arch":{"path":base.join(path)}}}
    });
    fs::write(root.join("_projr.yml"), yml.to_string()).unwrap();
    if recorded {
        fs::write(root.join("VERSION"), "v1.11.0\n").unwrap();
        let latest = json!({
            "version":"v1.11.0", "yml":yml,
            "destinations":{"local":{"arch":{"title":"arch","destination":current}}}
        });
        fs::write(root.join(".projr/builds/v1.11.0.json"), latest.to_string()).unwrap();
    }
    let empty = "label,fn,version,hash\nraw-data,,v1.10.0,\n";
    fs::write(root.join("manifest.csv"), empty).unwrap();
    fs::create_dir(root.join("old")).unwrap();
    fs::write(root.join("old/manifest.csv"), empty).unwrap();
    let build = json!({"version":"v1.10.0","yml":{"remotes":{"local":{"arch":{"path":"old"}}}}});
    fs::write(root.join(".projr/builds/v1.10.0.json"), build.to_string()).unwrap();
    let result = run(
        &base,
        &[
            "get",
            "local",
            "--path",
            root.to_str().unwrap(),
            "--version",
            "1.10.0",
            "--label",
            "raw-data",
            "--out",
            current.to_str().unwrap(),
            "--overwrite",
        ],
    );
    assert_eq!(fs::read(&file).unwrap(), b"new input");
    assert_eq!(
        fs::read_to_string(current.join("manifest.csv")).unwrap(),
        history
    );
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("overlaps the source"), "{error}");
}
