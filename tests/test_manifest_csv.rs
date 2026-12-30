use camino::Utf8Path;
use proj::manifest::{self, ManifestRow};
use std::{fs, path::Path, process::Command};

fn path(path: &Path) -> &Utf8Path {
    Utf8Path::from_path(path).unwrap()
}
fn invoke(root: &Path, mode: &str) -> std::process::Output {
    command(root, mode).output().unwrap()
}
fn command(root: &Path, mode: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proj"));
    command
        .args([mode, "--non-interactive", "--project"])
        .arg(root)
        .current_dir(root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .env_remove("PROJR_CLEAR_OUTPUT");
    command
}
fn fixture(root: &Path, extra: &str) {
    fs::write(root.join("VERSION"), b"v1.2.3-4\n").unwrap();
    fs::write(root.join("_projr.yml"), format!("directories:\n  raw: {{path: input}}\n  cache: {{path: cache, projr: true}}\n  output: {{path: released}}\n  docs: {{path: docs}}\nbuild:\n  scripts: []\n  git: false\n{extra}")).unwrap();
    fs::create_dir(root.join("input")).unwrap();
    fs::write(root.join("input/a.csv"), b"abc").unwrap();
    fs::create_dir(root.join("released")).unwrap();
    fs::write(root.join("released/result.csv"), b"hello").unwrap();
}
fn success(output: std::process::Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn record(root: &Path, version: &str) -> serde_json::Value {
    let records: Vec<serde_json::Value> = fs::read_dir(root.join(".projr/attempts"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|value| value == "json"))
        .map(|path| serde_json::from_slice(&fs::read(path).unwrap()).unwrap())
        .filter(|record: &serde_json::Value| record["release_version"] == version)
        .collect();
    assert_eq!(records.len(), 1);
    records.into_iter().next().unwrap()
}
fn assert_fingerprint(fingerprint: &serde_json::Value, rows: &[ManifestRow], version: &str) {
    assert_eq!(fingerprint["csv_version"], version);
    assert_eq!(fingerprint["rows"], rows.len());
    assert_eq!(
        fingerprint["files"],
        rows.iter().filter(|row| !row.r#fn.is_empty()).count()
    );
    let digest = blake3::hash(&proj::manifest_csv::encode(rows).unwrap())
        .to_hex()
        .to_string();
    assert_eq!(fingerprint["canonical_csv_blake3"], digest);
}

#[test]
fn production_records_md5_pre_inputs_final_outputs_and_exact_history_without_git_or_remotes() {
    let temporary = tempfile::tempdir().unwrap();
    let physical_root = temporary.path().canonicalize().unwrap();
    let root = physical_root.as_path();
    fixture(root, "");
    fs::write(root.join("analysis.py"), "import os\nfrom pathlib import Path\nroot = Path(os.environ['PROJ_PROJECT_ROOT'])\n(root / 'input/a.csv').write_bytes(b'changed')\ntarget = root / 'cache/projr/v1.2.4/output/result.csv'\ntarget.parent.mkdir(parents=True, exist_ok=True)\ntarget.write_bytes(b'hello')\n").unwrap();
    let config = fs::read_to_string(root.join("_projr.yml")).unwrap();
    fs::write(
        root.join("_projr.yml"),
        config.replace("scripts: []", "scripts: [analysis.py]"),
    )
    .unwrap();
    fs::write(root.join("released/result.csv"), b"prior").unwrap();
    success(invoke(root, "build"));
    let rows = proj::manifest_store::read_project(path(root)).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().any(|r| r.label == "raw"
        && r.r#fn == "a.csv"
        && r.version == "v1.2.4"
        && r.hash == "900150983cd24fb0d6963f7d28e17f72"));
    assert!(rows.iter().any(|r| r.label == "output"
        && r.r#fn == "result.csv"
        && r.hash == "5d41402abc4b2a76b9719d911017c592"));
    assert!(
        rows.iter()
            .any(|r| r.label == "docs" && r.r#fn.is_empty() && r.hash.is_empty())
    );
    assert!(!rows.iter().any(|r| r.label == "cache"));
    let first_record = record(root, "v1.2.4");
    assert_eq!(first_record["status"], "completed");
    assert_eq!(first_record["git"]["commit"], "not_requested");
    assert_eq!(first_record["distribution_may_have_started"], false);
    assert_eq!(first_record["version_before"], "v1.2.3.4");
    assert_eq!(first_record["version_after"], "v1.2.4.1");
    assert_fingerprint(
        &first_record["inventory"]["inputs"],
        &rows
            .iter()
            .filter(|row| row.label == "raw")
            .cloned()
            .collect::<Vec<_>>(),
        "v1.2.4",
    );
    assert_fingerprint(
        &first_record["inventory"]["release_outputs"],
        &rows
            .iter()
            .filter(|row| row.label != "raw")
            .cloned()
            .collect::<Vec<_>>(),
        "v1.2.4",
    );
    assert_eq!(first_record["final_outputs"]["status"], "completed");
    assert_eq!(
        first_record["final_outputs"]["inventory"],
        first_record["inventory"]["release_outputs"]
    );
    let pre = manifest::read(path(&root.join("cache/projr/v1.2.4/manifest.csv"))).unwrap();
    assert_eq!(
        pre,
        rows.iter()
            .filter(|r| r.label == "raw")
            .cloned()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        fs::read(root.join("released/result.csv")).unwrap(),
        b"hello"
    );
    fs::write(root.join("_projr.yml"), config).unwrap();
    success(invoke(root, "build"));
    let history = proj::manifest_store::read_project(path(root)).unwrap();
    assert_eq!(history.len(), 6);
    assert!(rows.iter().all(|r| history.contains(r)));
    assert!(history.iter().any(|r| r.label == "raw"
        && r.version == "v1.2.5"
        && r.hash != "900150983cd24fb0d6963f7d28e17f72"));
    assert_eq!(
        record(root, "v1.2.4"),
        first_record,
        "previous attempt evidence changed"
    );
    assert_fingerprint(
        &record(root, "v1.2.5")["inventory"]["inputs"],
        &history
            .iter()
            .filter(|row| row.label == "raw" && row.version == "v1.2.5")
            .cloned()
            .collect::<Vec<_>>(),
        "v1.2.5",
    );
    assert_eq!(
        fs::read_dir(root.join(".projr/attempts")).unwrap().count(),
        4
    );
}

#[test]
fn configured_hash_flags_and_cache_framework_exclusion_match_projr() {
    let temporary = tempfile::tempdir().unwrap();
    let physical_root = temporary.path().canonicalize().unwrap();
    let root = physical_root.as_path();
    fixture(root, "");
    let config = fs::read_to_string(root.join("_projr.yml"))
        .unwrap()
        .replace("raw: {path: input}", "raw: {path: input, hash: false}")
        .replace(
            "cache: {path: cache, projr: true}",
            "cache: {path: cache, projr: true, hash: true}",
        );
    fs::write(root.join("_projr.yml"), config).unwrap();
    fs::create_dir_all(root.join("cache/projr/v0.1.0")).unwrap();
    fs::write(root.join("cache/projr/v0.1.0/private"), b"framework").unwrap();
    fs::write(root.join("cache/retained.csv"), b"abc").unwrap();
    success(invoke(root, "build"));
    let rows = proj::manifest_store::read_project(path(root)).unwrap();
    assert!(!rows.iter().any(|r| r.label == "raw"));
    let cache: Vec<_> = rows.iter().filter(|r| r.label == "cache").collect();
    assert_eq!(cache.len(), 1);
    assert_eq!(cache[0].r#fn, "retained.csv");
    let log = record(root, "v1.2.4");
    assert_eq!(
        log["inventory"]["inputs"]["labels"],
        serde_json::json!(["cache"])
    );
    assert_fingerprint(
        &log["inventory"]["inputs"],
        &cache.into_iter().cloned().collect::<Vec<_>>(),
        "v1.2.4",
    );
}

#[test]
fn private_build_files_cannot_enter_an_inventory() {
    for (location, label, include) in [
        ("input", "raw", false),
        ("input/scratch", "raw", false),
        ("released/scratch", "output", false),
        ("input", "raw", true),
        ("input/scratch", "raw", true),
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let physical_root = temporary.path().canonicalize().unwrap();
        let root = physical_root.as_path();
        fixture(root, "  hooks: {pre: [start.py]}\n");
        if include {
            fs::write(
                root.join("_projr.yml"),
                r#"directories:
  raw: {path: input, hash: false}
  output: {path: released, hash: false, include: raw}
  output-next: {path: downstream, include: output}
build: {scripts: [], git: false, hooks: {pre: [start.py]}}
"#,
            )
            .unwrap();
        }
        fs::write(
            root.join("start.py"),
            "from pathlib import Path\nPath('ran').touch()\n",
        )
        .unwrap();
        let scratch = root.join(location);
        fs::create_dir_all(&scratch).unwrap();
        let mut build = command(root, "build");
        build
            .env("TMPDIR", &scratch)
            .env("TEMP", &scratch)
            .env("TMP", &scratch);
        let output = build.output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(error.contains("temporary directory overlaps"), "{error}");
        if include {
            assert!(error.contains("directory include source"), "{error}");
        } else {
            assert!(
                error.contains(&format!("inventoried directory '{label}'")),
                "{error}"
            );
        }
        assert!(!root.join("ran").exists());
        assert!(!root.join(".projr/manifests").exists());
        assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.3-4\n");
        assert_eq!(fs::read(root.join("input/a.csv")).unwrap(), b"abc");
        assert_eq!(
            fs::read(root.join("released/result.csv")).unwrap(),
            b"hello"
        );
    }
}

#[test]
fn staged_includes_check_sources_and_reserved_destinations_before_private_writes() {
    for (mode, version) in [("build", "v1.2.4"), ("build-dev", "v1.2.3-4")] {
        for label in ["raw", "output-data", "docs"] {
            let temporary = tempfile::tempdir().unwrap();
            let root = temporary.path().canonicalize().unwrap();
            fs::write(root.join("VERSION"), b"v1.2.3-4\n").unwrap();
            fs::write(root.join("_projr.yml"), format!(
                "directories:\n  {label}: {{path: input}}\n  output: {{path: final, include: {label}}}\nbuild: {{scripts: [], git: false, output_run: false}}\ndev: {{scripts: [], hooks: {{pre: [hook.py]}}}}\n"
            )).unwrap();
            fs::write(
                root.join("hook.py"),
                "from pathlib import Path\nPath('ran').touch()\n",
            )
            .unwrap();
            let stage = root.join(".projr").join(version);
            let source = if label == "raw" {
                root.join("input")
            } else {
                stage.join(label)
            };
            let scratch = source.join("work");
            fs::create_dir_all(&scratch).unwrap();
            fs::write(source.join("sample"), b"ordinary").unwrap();
            let run = |temp: &Path| {
                command(&root, mode)
                    .env("TMPDIR", temp)
                    .env("TMP", temp)
                    .env("TEMP", temp)
                    .output()
                    .unwrap()
            };
            let rejected = run(&scratch);
            let error = String::from_utf8_lossy(&rejected.stderr);
            assert!(!rejected.status.success());
            assert!(error.contains("directory include source"), "{error}");
            let dest = stage.join("output").join(label);
            assert!(!dest.exists());
            assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.3-4\n");
            let sibling = root.join("scratch");
            fs::create_dir(&sibling).unwrap();
            success(run(&sibling));
            assert_eq!(fs::read(dest.join("sample")).unwrap(), b"ordinary");
            if mode == "build-dev" && label == "raw" {
                fs::remove_file(root.join("ran")).unwrap();
                let repeat = run(&dest);
                let error = String::from_utf8_lossy(&repeat.stderr);
                assert!(!repeat.status.success());
                assert!(error.contains("temporary directory overlaps"), "{error}");
                assert!(!root.join("ran").exists());
                assert_eq!(fs::read(dest.join("sample")).unwrap(), b"ordinary");
            }
            assert!(!root.join("final").exists());
        }
    }
}

#[cfg(unix)]
#[test]
fn package_from_live_project_requires_external_temporary_storage() {
    use std::os::unix::fs::PermissionsExt;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let root = base.join("project");
    let inside = root.join("inst/scratch");
    let outside = base.join("scratch");
    fs::create_dir_all(&inside).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::create_dir(base.join("delivery")).unwrap();
    fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
    fs::write(
        root.join("DESCRIPTION"),
        "Package: artpkg\nVersion: 1.2.3-4\n",
    )
    .unwrap();
    fs::write(
        root.join("hook.py"),
        "from pathlib import Path\nPath('../ran').touch()\n",
    )
    .unwrap();
    fs::write(
        root.join("_projr.yml"),
        r#"directories: {output: {path: results}}
build: {scripts: [], git: false, hooks: {pre: [hook.py]}, dest: [delivery]}
remotes:
  local:
    delivery: {path: ../delivery, content: [package]}
"#,
    )
    .unwrap();
    for (name, body) in [
        ("Rscript", r#"echo "$(dirname "$0")/R""#),
        (
            "R",
            r#"test "$1 $2" = "CMD build"
test -f "$6/DESCRIPTION"
echo fixture > artpkg_1.2.4.tar.gz"#,
        ),
    ] {
        let file = base.join(name);
        fs::write(&file, format!("#!/bin/sh -e\n{body}\n")).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let run = |temp: &Path| {
        command(&root, "build")
            .env(
                "PATH",
                format!("{}:{}", base.display(), std::env::var("PATH").unwrap()),
            )
            .env("TMPDIR", temp)
            .output()
            .unwrap()
    };
    let rejected = run(&inside);
    let error = String::from_utf8_lossy(&rejected.stderr);
    assert!(!rejected.status.success());
    assert!(error.contains("temporary directory overlaps"), "{error}");
    assert!(!base.join("ran").exists());
    success(run(&outside));
    assert!(base.join("ran").exists());
    assert!(
        base.join("delivery/package/v1.2.4/artpkg_1.2.4.tar.gz")
            .is_file()
    );
}

#[test]
fn private_storage_cannot_enter_promoted_staging_or_selected_cas_sources() {
    for (location, content, blocked) in [
        (".projr/v1.2.4/output", None, true),
        (".projr/v1.2.4/output/nested", None, true),
        ("input", Some("true"), true),
        ("input/nested", Some("[raw]"), true),
        ("input", Some("[raw-other]"), false),
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap().join("project");
        let scratch = root.join(location);
        fs::create_dir_all(&scratch).unwrap();
        fs::create_dir_all(root.join("input")).unwrap();
        fs::create_dir(root.join("other")).unwrap();
        fs::write(root.join("input/value.txt"), b"ordinary").unwrap();
        fs::write(root.join("VERSION"), b"v1.2.3\n").unwrap();
        fs::write(
            root.join("analysis.py"),
            "from pathlib import Path\nPath('ran').touch()\n",
        )
        .unwrap();
        let mut config = String::from(
            "directories:\n  raw: {path: input, hash: false}\n  raw-other: {path: other}\n  output: {path: results}\nbuild:\n  git: false\n  scripts: [analysis.py]\n",
        );
        if let Some(content) = content {
            config.push_str(&format!("  dest: {{snapshots: {{}}}}\nremotes:\n  local:\n    snapshots: {{path: ../store, structure: cas, manifest: remote, content: {content}}}\n"));
        }
        fs::write(root.join("_projr.yml"), config).unwrap();
        let output = command(&root, "build")
            .env("TMPDIR", &scratch)
            .env("TEMP", &scratch)
            .env("TMP", &scratch)
            .output()
            .unwrap();
        if blocked {
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success());
            assert!(error.contains("temporary directory overlaps"), "{error}");
            assert!(!root.join("ran").exists());
            assert!(!root.join("results").exists());
            assert!(!root.join("../store").exists());
            assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.3\n");
        } else {
            success(output);
            assert!(root.join("ran").exists());
        }
    }
}

#[test]
fn temporary_directory_check_allows_unselected_inputs_and_siblings() {
    for mode in ["build-dev", "disabled", "unhashed", "sibling"] {
        let temporary = tempfile::tempdir().unwrap();
        let physical_root = temporary.path().canonicalize().unwrap();
        let root = physical_root.as_path();
        fixture(
            root,
            if mode == "disabled" {
                "  output_run: false\n"
            } else {
                ""
            },
        );
        let scratch = root.join(if mode == "sibling" {
            "input-other"
        } else {
            "input"
        });
        fs::create_dir_all(&scratch).unwrap();
        if mode == "unhashed" {
            let file = root.join("_projr.yml");
            let config = fs::read_to_string(&file)
                .unwrap()
                .replace("path: input", "path: input, hash: false");
            fs::write(file, config).unwrap();
        }
        let action = if mode == "build-dev" { mode } else { "build" };
        success(
            command(root, action)
                .env("TMPDIR", &scratch)
                .env("TEMP", &scratch)
                .env("TMP", &scratch)
                .output()
                .unwrap(),
        );
        if mode == "sibling" {
            let rows = proj::manifest_store::read_project(path(root)).unwrap();
            let raw: Vec<_> = rows
                .iter()
                .filter(|row| row.label == "raw")
                .map(|row| row.r#fn.as_str())
                .collect();
            assert_eq!(raw, ["a.csv"]);
        }
    }
}

#[test]
fn preview_disabled_output_and_failed_end_hook_preserve_prior_csv_and_version() {
    for mode in ["build-dev", "disabled", "failed"] {
        let temporary = tempfile::tempdir().unwrap();
        let physical_root = temporary.path().canonicalize().unwrap();
        let root = physical_root.as_path();
        fixture(root, "");
        let prior = b"\"label\",\"fn\",\"version\",\"hash\"\n\"raw\",\"\",\"v0.1.0\",\"\"\n";
        fs::write(root.join("manifest.csv"), prior).unwrap();
        let config = fs::read_to_string(root.join("_projr.yml")).unwrap();
        if mode == "disabled" {
            fs::write(
                root.join("_projr.yml"),
                config.replace("build:\n", "build:\n  output_run: false\n"),
            )
            .unwrap();
        } else if mode == "failed" {
            fs::write(root.join("end.py"), "import csv, os\nfrom pathlib import Path\nroot = Path(os.environ['PROJ_PROJECT_ROOT'])\nwith (root / '.projr/manifests/raw/versions.csv').open(encoding='utf-8', newline='') as stream:\n    rows = list(csv.DictReader(stream))\nassert any(row['version'] == 'v1.2.4' and row['label'] == 'raw' for row in rows)\n(root / 'cache/end-ran').write_bytes(b'current release CSV observed')\nraise SystemExit(17)\n").unwrap();
            fs::write(
                root.join("_projr.yml"),
                config.replace("build:\n", "build:\n  hooks:\n    post: [end.py]\n"),
            )
            .unwrap();
        }
        let output = invoke(
            root,
            if mode == "build-dev" {
                "build-dev"
            } else {
                "build"
            },
        );
        if mode == "failed" {
            assert!(!output.status.success());
            assert_eq!(
                fs::read(root.join("cache/end-ran")).unwrap(),
                b"current release CSV observed"
            );
        } else {
            success(output);
        }
        assert_eq!(fs::read(root.join("manifest.csv")).unwrap(), prior);
        assert!(
            !root.join(".projr/manifests").exists(),
            "store must be absent or rolled back"
        );
        if mode == "disabled" {
            let log = record(root, "v1.2.4");
            assert!(log.get("inventory").is_none());
            assert_eq!(log["final_outputs"]["status"], "not_requested");
            assert!(log["final_outputs"]["inventory"].is_null());
        } else if mode == "failed" {
            let paths: Vec<_> = fs::read_dir(root.join(".projr/logs/local-failures"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|e| e == "json"))
                .collect();
            assert_eq!(paths.len(), 1);
            let diagnostic: serde_json::Value =
                serde_json::from_slice(&fs::read(&paths[0]).unwrap()).unwrap();
            assert_eq!(diagnostic["stage"], "finalization");
            assert_eq!(diagnostic["distribution_may_have_started"], false);
        } else {
            assert!(
                !root.join(".projr/attempts").exists(),
                "preview retention changed"
            );
        }
        if mode != "disabled" {
            assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.3-4\n");
        }
    }
}

#[test]
fn bad_history_and_invalid_layer_hash_fail_before_start_hooks_and_missing_manifest_rolls_back() {
    for kind in ["history", "hash", "absent"] {
        let temporary = tempfile::tempdir().unwrap();
        let physical_root = temporary.path().canonicalize().unwrap();
        let root = physical_root.as_path();
        fixture(root, "");
        fs::write(
            root.join("start.py"),
            "from pathlib import Path\nPath('start-ran').write_text('yes')\n",
        )
        .unwrap();
        fs::write(root.join("end.py"), "import csv, os\nfrom pathlib import Path\nroot = Path(os.environ['PROJ_PROJECT_ROOT'])\nwith (root / '.projr/manifests/raw/versions.csv').open(encoding='utf-8', newline='') as stream:\n    rows = list(csv.DictReader(stream))\nassert any(row['version'] == 'v1.2.4' and row['label'] == 'raw' for row in rows)\n(root / 'cache/end-ran').write_bytes(b'current release CSV observed')\nraise SystemExit(17)\n").unwrap();
        let config = fs::read_to_string(root.join("_projr.yml"))
            .unwrap()
            .replace(
                "build:\n",
                if kind == "absent" {
                    "build:\n  hooks:\n    post: [end.py]\n"
                } else {
                    "build:\n  hooks:\n    pre: [start.py]\n"
                },
            );
        fs::write(root.join("_projr.yml"), config).unwrap();
        if kind == "history" {
            fs::write(root.join("manifest.csv"), b"not,a,manifest\n").unwrap();
        }
        if kind == "hash" {
            fs::write(
                root.join("_projr-local.yml"),
                "directories:\n  raw: {hash: null}\n",
            )
            .unwrap();
        }
        let output = invoke(root, "build");
        assert!(!output.status.success());
        if kind == "absent" {
            assert_eq!(
                fs::read(root.join("cache/end-ran")).unwrap(),
                b"current release CSV observed"
            );
        }
        assert!(!root.join("start-ran").exists());
        if kind == "history" {
            assert_eq!(
                fs::read(root.join("manifest.csv")).unwrap(),
                b"not,a,manifest\n"
            );
        } else {
            assert!(!root.join("manifest.csv").exists());
        }
        assert!(!root.join(".projr/manifests").exists());
        assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.3-4\n");
    }
}

#[test]
fn standalone_csv_preserves_quoted_names_exact_rows_and_hardlink_aliases() {
    let temporary = tempfile::tempdir().unwrap();
    let physical_root = temporary.path().canonicalize().unwrap();
    let root = physical_root.as_path();
    let source = root.join("input");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("donn\u{00e9}es,\u{6570}\u{636e}.csv"), b"abc").unwrap();
    fs::create_dir(source.join("empty")).unwrap();
    let rows = manifest::capture_directory("raw", path(&source), "v1.0.0", false).unwrap();
    let csv = root.join("manifest.csv");
    manifest::write(path(&csv), &rows).unwrap();
    assert_eq!(manifest::read(path(&csv)).unwrap(), rows);
    let alias = root.join("alias.csv");
    fs::hard_link(&csv, &alias).unwrap();
    let prior = fs::read(&alias).unwrap();
    manifest::write(path(&csv), &[]).unwrap();
    assert_eq!(fs::read(&alias).unwrap(), prior);
    assert!(manifest::read(path(&csv)).unwrap().is_empty());
    // These different tuples have identical concatenated strings (legacy key bug).
    let row = |label: &str, name: &str| ManifestRow {
        label: label.into(),
        r#fn: name.into(),
        version: "v1.0.0".into(),
        hash: "900150983cd24fb0d6963f7d28e17f72".into(),
    };
    assert_eq!(
        manifest::deduplicate([row("raw", "ab"), row("rawa", "b"), row("raw", "ab")]).len(),
        2
    );
}

#[cfg(unix)]
#[test]
fn links_and_special_files_fail_without_modifying_history() {
    use std::os::unix::fs::symlink;
    let temporary = tempfile::tempdir().unwrap();
    let physical_root = temporary.path().canonicalize().unwrap();
    let root = physical_root.as_path();
    let source = root.join("input");
    fs::create_dir(&source).unwrap();
    fs::write(root.join("outside"), b"unchanged").unwrap();
    symlink(root.join("outside"), source.join("link")).unwrap();
    assert!(manifest::capture_directory("raw", path(&source), "v1.0.0", false).is_err());
    let csv = root.join("manifest.csv");
    symlink(root.join("outside"), &csv).unwrap();
    assert!(manifest::read(path(&csv)).is_err());
    assert!(manifest::write(path(&csv), &[]).is_err());
    assert_eq!(fs::read(root.join("outside")).unwrap(), b"unchanged");
    fs::remove_file(source.join("link")).unwrap();
    let status = Command::new("mkfifo")
        .arg(source.join("pipe"))
        .status()
        .unwrap();
    assert!(status.success());
    assert!(manifest::capture_directory("raw", path(&source), "v1.0.0", false).is_err());
}

#[test]
fn cache_free_empty_selection_still_records_explicit_inputs() {
    let temporary = tempfile::tempdir().unwrap();
    let physical_root = temporary.path().canonicalize().unwrap();
    let root = physical_root.as_path();
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  raw: {path: input}\nbuild:\n  scripts: []\n  git: false\n",
    )
    .unwrap();
    fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
    fs::create_dir(root.join("input")).unwrap();
    success(invoke(root, "build"));
    let rows = proj::manifest_store::read_project(path(root)).unwrap();
    assert_eq!(
        rows,
        vec![ManifestRow {
            label: "raw".into(),
            r#fn: "".into(),
            version: "v1.2.4".into(),
            hash: "".into()
        }]
    );
    assert!(!root.join("cache").exists());
}

#[test]
fn end_hook_output_changes_are_observed_without_enforcement_or_rewriting_publication_inventory() {
    for publish in [false, true] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        fixture(&root, "");
        fs::write(root.join("released/obsolete.csv"), b"delete").unwrap();
        let config = fs::read_to_string(root.join("_projr.yml")).unwrap();
        let destination = if publish {
            "  dest: [fixture]\nremotes:\n  local:\n    fixture:\n      path: remote\n      structure: latest\n      content: [output]\n      send: {inspect: file}\n"
        } else {
            ""
        };
        fs::write(
            root.join("_projr.yml"),
            format!("{config}  hooks:\n    post: [end.py]\n{destination}"),
        )
        .unwrap();
        fs::write(root.join("end.py"),"from pathlib import Path\nPath('released/result.csv').rename('released/renamed.csv')\nPath('released/obsolete.csv').unlink()\nPath('released/données.csv').write_bytes(b'abc')\nPath('docs').mkdir(exist_ok=True)\nPath('docs/report.html').write_bytes(b'<html>final</html>')\n").unwrap();
        success(invoke(&root, "build"));
        let log = record(&root, "v1.2.4");
        assert_eq!(log["status"], "completed");
        assert_eq!(log["distribution_may_have_started"], publish);
        let rows = proj::manifest_store::read_project(path(&root)).unwrap();
        let release: Vec<_> = rows
            .iter()
            .filter(|row| row.label != "raw")
            .cloned()
            .collect();
        assert_fingerprint(&log["inventory"]["release_outputs"], &release, "v1.2.4");
        assert!(
            release
                .iter()
                .any(|row| row.r#fn == "result.csv"
                    && row.hash == "5d41402abc4b2a76b9719d911017c592")
        );
        assert!(release.iter().any(|row| row.r#fn == "obsolete.csv"));
        assert!(
            !release
                .iter()
                .any(|row| row.r#fn == "renamed.csv" || row.r#fn == "données.csv")
        );
        let mut final_rows =
            manifest::capture_directory("docs", path(&root.join("docs")), "v1.2.4", false).unwrap();
        final_rows.extend(
            manifest::capture_directory("output", path(&root.join("released")), "v1.2.4", false)
                .unwrap(),
        );
        assert_eq!(
            final_rows.iter().filter(|row| !row.r#fn.is_empty()).count(),
            3
        );
        assert!(
            final_rows
                .iter()
                .any(|row| row.r#fn == "renamed.csv"
                    && row.hash == "5d41402abc4b2a76b9719d911017c592")
        );
        assert!(
            final_rows
                .iter()
                .any(|row| row.r#fn == "données.csv"
                    && row.hash == "900150983cd24fb0d6963f7d28e17f72")
        );
        assert_fingerprint(&log["final_outputs"]["inventory"], &final_rows, "v1.2.4");
        assert_ne!(
            log["final_outputs"]["inventory"],
            log["inventory"]["release_outputs"]
        );
        let reference = &log["final_outputs"]["rows"];
        let bytes = fs::read(
            root.join(".projr/attempts")
                .join(reference["file"].as_str().unwrap()),
        )
        .unwrap();
        assert_eq!(reference["bytes"], bytes.len());
        assert_eq!(reference["blake3"], blake3::hash(&bytes).to_hex().as_str());
        assert_eq!(proj::manifest_csv::decode(&bytes).unwrap(), final_rows);
        let id = log["attempt_id"].as_str().unwrap();
        let history = proj::history::read(path(&root), Some(id), 20).unwrap();
        let detail = serde_json::to_value(&history).unwrap();
        assert_eq!(
            detail["entries"][0]["final_files"]["rows"],
            serde_json::to_value(&final_rows).unwrap()
        );
        let human = history.markdown();
        assert!(human.contains("renamed&#46;csv") && human.contains("données&#46;csv"));
        assert!(!human.contains("obsolete&#46;csv") && !human.contains("result&#46;csv"));
        assert_eq!(
            fs::read(root.join("released/renamed.csv")).unwrap(),
            b"hello"
        );
        assert!(!root.join("released/result.csv").exists());
        if publish {
            assert_eq!(
                fs::read(root.join("remote/output/result.csv")).unwrap(),
                b"hello"
            );
            assert!(!root.join("remote/output/renamed.csv").exists());
        }
    }
}

#[test]
fn plain_record_destination_failure_restores_exact_state_without_fabricating_success() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fixture(&root, "");
    fs::write(root.join("VERSION"), b"v1.2.3-19\r\n").unwrap();
    fs::create_dir(root.join(".projr")).unwrap();
    fs::write(root.join(".projr/attempts"), b"preserved non-directory").unwrap();
    let version = fs::read(root.join("VERSION")).unwrap();
    let output = invoke(&root, "build");
    assert!(!output.status.success());
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), version);
    assert_eq!(
        fs::read(root.join("released/result.csv")).unwrap(),
        b"hello"
    );
    assert!(!root.join("manifest.csv").exists() && !root.join(".projr/manifests").exists());
    assert_eq!(
        fs::read(root.join(".projr/attempts")).unwrap(),
        b"preserved non-directory"
    );
    assert!(!root.join(".projr/build.lock").exists());
}

#[test]
fn plain_record_install_failure_removes_only_its_new_csv_and_restores_exact_version() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fixture(&root, "");
    let config = fs::read_to_string(root.join("_projr.yml")).unwrap();
    fs::write(
        root.join("_projr.yml"),
        format!("{config}  hooks:\n    post: [block.py]\n"),
    )
    .unwrap();
    fs::write(root.join("block.py"),"import json\nfrom pathlib import Path\nidentity=json.loads(Path('.projr/build.lock').read_bytes())['attempt_id']\nlogs=Path('.projr/attempts')\nlogs.mkdir(parents=True,exist_ok=True)\n(logs / (identity+'.json')).mkdir()\n(logs / 'unrelated.txt').write_bytes(b'preserved')\n").unwrap();
    let before = fs::read(root.join("VERSION")).unwrap();
    let result = invoke(&root, "build");
    assert!(!result.status.success());
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), before);
    assert_eq!(
        fs::read(root.join("released/result.csv")).unwrap(),
        b"hello"
    );
    assert!(!root.join("manifest.csv").exists() && !root.join(".projr/manifests").exists());
    let paths: Vec<_> = fs::read_dir(root.join(".projr/attempts"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(paths.len(), 2);
    assert!(
        paths
            .iter()
            .all(|path| path.is_dir() || path.file_name().unwrap() == "unrelated.txt")
    );
    let diagnostic: Vec<_> = fs::read_dir(root.join(".projr/logs/local-failures"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .collect();
    assert_eq!(diagnostic.len(), 1);
    let diagnostic: serde_json::Value =
        serde_json::from_slice(&fs::read(&diagnostic[0]).unwrap()).unwrap();
    assert_eq!(diagnostic["stage"], "finalization");
    assert_eq!(diagnostic["distribution_may_have_started"], false);
    assert_eq!(
        fs::read(root.join(".projr/attempts/unrelated.txt")).unwrap(),
        b"preserved"
    );
    assert!(!root.join(".projr/build.lock").exists());
}

fn script_archive(root: &Path, content: &str) {
    fs::write(root.join("VERSION"), b"v1.2.3-4\n").unwrap();
    fs::create_dir(root.join("input")).unwrap();
    fs::write(root.join("input/a.csv"), b"abc").unwrap();
    fs::create_dir(root.join("analysis")).unwrap();
    fs::create_dir(root.join("helpers")).unwrap();
    fs::write(root.join("helpers/private.txt"), "source asset").unwrap();
    fs::write(
        root.join("analysis/run.py"),
        "from pathlib import Path\nPath('ran').touch()\nout = Path('cache/projr/v1.2.4/output/result.csv')\nout.parent.mkdir(parents=True, exist_ok=True)\nout.write_bytes(b'result')\n",
    )
    .unwrap();
    fs::write(
        root.join("_projr.yml"),
        format!(
            "directories:
  scripts: {{path: analysis}}
  scripts-extra: {{path: helpers}}
  raw: {{path: input}}
  output: {{path: released}}
  cache: {{path: cache, projr: true}}
build:
  git: false
  scripts: [scripts]
  dest: [arch]
remotes:
  local:
    arch:
      path: store
      {content}
"
        ),
    )
    .unwrap();
}

#[test]
fn script_groups_run_without_entering_build_inventory_or_archive() {
    for content in ["", "content: true"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        script_archive(&root, &format!("send: {{inspect: file}}\n      {content}"));
        success(invoke(&root, "build"));
        assert!(root.join("ran").exists());
        let attempt = record(&root, "v1.2.4");
        let startup = &attempt["startup_provenance"];
        assert_eq!(startup["configuration"]["policy"]["hashed_directories"], 2);
        assert_eq!(startup["selected_sources"].as_array().unwrap().len(), 1);
        assert_eq!(
            fs::read(root.join("store/raw/v1.2.4/a.csv")).unwrap(),
            b"abc"
        );
        assert_eq!(
            fs::read(root.join("store/output/v1.2.4/result.csv")).unwrap(),
            b"result"
        );
        let rows = proj::manifest_store::read_project(path(&root)).unwrap();
        let history = csv::Reader::from_path(root.join("store/VERSION-history.csv"))
            .unwrap()
            .deserialize::<std::collections::BTreeMap<String, String>>()
            .map(|row| row.unwrap()["directory"].clone())
            .collect::<Vec<_>>();
        for label in ["raw", "output"] {
            assert!(history.iter().any(|name| name == label), "{history:?}");
        }
        for label in ["scripts", "scripts-extra"] {
            assert!(!history.iter().any(|name| name == label), "{history:?}");
            assert!(
                !root.join("store").join(label).exists(),
                "published {label} with {content:?}"
            );
            assert!(
                !rows.iter().any(|row| row.label == label),
                "inventoried {label}"
            );
        }
    }
}

#[test]
fn script_groups_in_explicit_archive_content_fail_before_execution() {
    for label in ["scripts", "scripts-extra"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        script_archive(
            root,
            &format!("send: {{inspect: file}}\n      content: [raw, {label}]"),
        );
        let output = invoke(root, "build");
        assert!(
            !root.join("ran").exists(),
            "analysis ran with {label} selected"
        );
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains(label));
        assert!(!root.join("store").exists());
    }
}

#[test]
fn script_groups_cannot_set_hash_even_when_false() {
    for label in ["scripts", "scripts-extra"] {
        for hash in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            fs::write(
                root.join("_projr.yml"),
                format!("directories:\n  {label}: {{path: analysis, hash: {hash}}}\n"),
            )
            .unwrap();
            let error = proj::yml::merged_configuration_from(path(&root), Some(""), true)
                .unwrap_err()
                .to_string();
            assert!(error.contains(label) && error.contains("hash"), "{error}");

            let output = command(&root, "yml")
                .args(["get", "--check"])
                .output()
                .unwrap();
            assert!(!output.status.success(), "accepted {label}.hash = {hash}");
            let message = String::from_utf8_lossy(&output.stderr);
            assert!(
                message.contains("private details were withheld"),
                "{message}"
            );
            assert!(
                !message.contains(label) && !message.contains("hash"),
                "{message}"
            );
            assert!(output.stdout.is_empty());
        }
    }
}

#[test]
fn script_groups_are_rejected_by_store_and_one_off_publication() {
    for (content, args) in [
        ("structure: cas\n      content: [scripts-extra]", &[][..]),
        (
            "structure: cas\n      content: [scripts-extra]\n      inspect: file",
            &[][..],
        ),
        ("structure: xet\n      content: [scripts-extra]", &[][..]),
        ("content: false", &["--archive-local", "scripts-extra"][..]),
        ("content: false", &["--archive-github", "scripts-extra"][..]),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        script_archive(root, content);
        let output = command(root, "build").args(args).output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("scripts-extra"),
            "{error}"
        );
        assert!(!root.join("ran").exists());
        assert!(!root.join("store").exists());
    }
}

#[test]
fn script_groups_fail_checked_snapshot_content_only_when_selected() {
    for (provider, options) in [
        ("local", "structure: xet, path: store"),
        ("github", "structure: cas, manifest-style: tree"),
        ("github", "structure: xet"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let config = format!(
            "directories:
  scripts-extra: {{path: analysis}}
  raw: {{path: input}}
remotes:
  {provider}:
    arch: {{{options}, content: [raw, scripts-extra]}}
build:
  git: false
  dest: [arch]
"
        );
        let file = root.join("_projr.yml");
        fs::write(&file, config.replace("[arch]", "{arch: {content: [raw]}}")).unwrap();
        success(
            command(&root, "yml")
                .args(["get", "--check"])
                .output()
                .unwrap(),
        );

        fs::write(&file, config).unwrap();
        let output = command(&root, "yml")
            .args(["get", "--check"])
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "accepted scripts-extra for {provider} {options}"
        );
        let error = proj::yml::merged_configuration_from(path(&root), Some(""), true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("scripts-extra"), "{error}");
        assert!(!root.join("store").exists());
    }
}
