use std::{fs, path::Path, process::Command};

const CONFIG: &str = r#"directories:
  output-bundle: {path: bundle, include: [docs, output-tables, output-tables]}
  output-tables: {path: tables, include: [raw, raw-missing]}
  docs: {path: published}
  raw: {path: input}
  raw-missing: {path: never-created}
  cache-graphs: {path: scratch, projr: true}
build:
  scripts: []
  git: false
  restrictions: {not_behind_remote: false}
  dest: [archive]
remotes:
  local:
    archive:
      path: remote
      structure: archive
      content: [output-bundle]
      send: {inspect: file}
"#;

fn invoke(root: &Path, config: &str, args: &[&str], success: bool) -> String {
    fs::write(root.join("_projr.yml"), config).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_proj"))
        .args(args)
        .current_dir(root)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .env_remove("PROJR_CLEAR_OUTPUT")
        .output()
        .unwrap();
    let result = format!(
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.success(), success, "{result}");
    result
}

const BUILD: &[&str] = &[
    "build",
    "--patch",
    "--description",
    "include fixture",
    "--non-interactive",
];
const PREVIEW: &[&str] = &["build-dev", "--non-interactive"];

#[test]
fn nested_includes_refresh_in_preview_production_inventory_and_archive() {
    let tmp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("input/nested/empty")).unwrap();
    fs::write(root.join("input/.sample"), "raw content").unwrap();
    fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
    let mixed = CONFIG.replace(
        "docs, output-tables, output-tables",
        "DOCS, output-TABLES, OUTPUT-tables",
    );
    let preview = root.join("scratch/projr/v1.2.3-4");
    fs::create_dir_all(preview.join("docs")).unwrap();
    fs::write(preview.join("docs/report.html"), "preview report").unwrap();
    fs::create_dir_all(root.join("published")).unwrap();
    fs::write(root.join("published/report.html"), "published report").unwrap();

    invoke(root, &mixed, PREVIEW, true);
    let staged = preview.join("output-bundle");
    assert_eq!(
        fs::read(staged.join("output-tables/raw/.sample")).unwrap(),
        b"raw content"
    );
    assert_eq!(
        fs::read(staged.join("docs/report.html")).unwrap(),
        b"preview report"
    );
    assert!(staged.join("output-tables/raw/nested/empty").is_dir());
    assert!(staged.join("output-tables/raw-missing").is_dir());
    assert!(!root.join("bundle").exists());
    assert!(!root.join("never-created").exists());
    fs::write(root.join("input/.sample"), "new bytes").unwrap();
    invoke(root, CONFIG, PREVIEW, true);
    assert_eq!(
        fs::read(staged.join("output-tables/raw/.sample")).unwrap(),
        b"new bytes"
    );

    invoke(root, CONFIG, BUILD, true);
    let relative = "output-tables/raw/.sample";
    for installed in [
        root.join("bundle"),
        root.join("remote/output-bundle/v1.2.4"),
    ] {
        assert_eq!(fs::read(installed.join(relative)).unwrap(), b"new bytes");
        assert_eq!(
            fs::read(installed.join("docs/report.html")).unwrap(),
            b"published report"
        );
    }
    let rows =
        proj::manifest_store::read_project(camino::Utf8Path::from_path(root).unwrap()).unwrap();
    assert!(
        rows.iter()
            .any(|row| row.label == "output-bundle" && row.r#fn == relative)
    );
    fs::remove_file(root.join("input/.sample")).unwrap();
    fs::write(root.join("bundle/keep"), "independent result").unwrap();
    invoke(root, CONFIG, BUILD, true);
    assert!(!root.join("bundle").join(relative).exists());
    assert_eq!(
        fs::read(root.join("bundle/keep")).unwrap(),
        b"independent result"
    );
    assert_eq!(
        fs::read(root.join("remote/output-bundle/v1.2.4").join(relative)).unwrap(),
        b"new bytes"
    );
}

#[test]
fn cache_free_output_build_and_nonpromoting_build_use_the_selected_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
    fs::create_dir(root.join("input")).unwrap();
    fs::write(root.join("input/sample"), "bytes").unwrap();
    let config = "directories:\n  raw: {path: input}\n  output: {path: final, include: raw}\nbuild:\n  git: false\n  scripts: []\n";
    let disabled = config.replace(
        "build:\n",
        "  cache: {path: scratch}\nbuild:\n  output_run: false\n",
    );
    invoke(root, &disabled, BUILD, true);
    assert!(!root.join("final").exists());
    assert_eq!(
        fs::read(root.join(".projr/v1.2.4/output/raw/sample")).unwrap(),
        b"bytes"
    );
    // Reuse this exact version so its previous staged include is still present.
    fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
    fs::write(root.join("analysis.py"), "pass").unwrap();
    invoke(
        root,
        &config.replace("scripts: []", "scripts: [analysis.py]"),
        BUILD,
        true,
    );
    assert!(!root.join(".projr/v1.2.4/output/raw").exists());
    assert_eq!(fs::read(root.join("final/raw/sample")).unwrap(), b"bytes");
    fs::write(root.join("input/sample"), "updated").unwrap();
    invoke(root, config, BUILD, true);
    assert_eq!(fs::read(root.join("final/raw/sample")).unwrap(), b"updated");
}

#[test]
fn invalid_includes_fail_validation_or_preflight_before_hooks_and_cleanup() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("final")).unwrap();
    fs::write(root.join("final/keep"), "release").unwrap();
    fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
    fs::write(
        root.join("hook.py"),
        "raise RuntimeError('unexpected hook')",
    )
    .unwrap();
    let config = "directories:\n  raw: {path: input}\n  cache: {path: scratch}\n  output: {path: final, include: raw}\nbuild:\n  git: false\n  scripts: []\n  hooks: {pre: [hook.py]}\n";
    for (bad, expected) in [
        (
            config.replace("include: raw", "include: cache"),
            "declared raw",
        ),
        (
            config.replace("include: raw", "include: raw-unknown"),
            "declared raw",
        ),
        (config.replace("include: raw", "include: output"), "Cycle"),
        (
            config.replace("path: input", "path: input, include: []"),
            "Only output",
        ),
        (
            config.replace("include: raw", "include: true"),
            "declared raw",
        ),
        (
            config.replace("include: raw", "include: null"),
            "declared raw",
        ),
    ] {
        invoke(root, &bad, &["yml", "get", "--check"], false);
        let error = invoke(root, &bad, BUILD, false);
        assert!(error.contains(expected), "{error}");
    }
    fs::write(
        root.join("_projr-local.yml"),
        "directories:\n  output: {include: []}\n",
    )
    .unwrap();
    assert!(
        invoke(
            root,
            &config.replace("include: raw", "include: null"),
            BUILD,
            false
        )
        .contains("declared raw")
    );
    fs::remove_file(root.join("_projr-local.yml")).unwrap();
    assert!(
        invoke(
            root,
            &config.replace("path: input", "path: final/input"),
            BUILD,
            false
        )
        .contains("overlap")
    );
    fs::write(root.join("final/raw"), "occupied").unwrap();
    let error = invoke(root, config, BUILD, false);
    assert!(
        error.contains("conflicts with directory include"),
        "{error}"
    );
    assert_eq!(fs::read(root.join("final/raw")).unwrap(), b"occupied");
    assert_eq!(fs::read(root.join("final/keep")).unwrap(), b"release");
}

#[test]
fn script_collisions_fail_before_promotion_and_retain_scratch() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let config = CONFIG.replace("scripts: []", "scripts: [analysis.py]");
    fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
    let reserved = "scratch/projr/v1.2.4/output-tables/raw";
    fs::write(root.join("analysis.py"),format!("from pathlib import Path\np = Path('{reserved}')\np.mkdir(parents=True)\n(p/'own').write_text('script-owned')\n")).unwrap();
    fs::create_dir(root.join("tables")).unwrap();
    fs::write(root.join("tables/keep"), "release").unwrap();
    let result = invoke(root, &config, BUILD, false);
    assert!(result.contains("Rendered output conflicts"), "{result}");
    fs::write(
        root.join("analysis.py"),
        "# The script no longer writes the reserved directory.",
    )
    .unwrap();
    let retry = invoke(root, &config, BUILD, false);
    assert!(retry.contains("Unowned or modified"), "{retry}");
    assert_eq!(
        fs::read(root.join(reserved).join("own")).unwrap(),
        b"script-owned"
    );
    assert_eq!(fs::read(root.join("tables/keep")).unwrap(), b"release");
    assert!(!root.join("bundle").exists());
    assert!(!root.join("remote").exists());
}

#[cfg(unix)]
#[test]
fn linked_source_or_reserved_subdirectory_cannot_redirect_a_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let other = tempfile::tempdir().unwrap();
    fs::write(other.path().join("keep"), "external").unwrap();
    fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
    fs::create_dir(root.join("tables")).unwrap();
    for leaf in ["input", "tables/raw"] {
        std::os::unix::fs::symlink(other.path(), root.join(leaf)).unwrap();
        let error = invoke(root, CONFIG, BUILD, false);
        assert!(error.contains("symlink"), "{error}");
        assert_eq!(fs::read(other.path().join("keep")).unwrap(), b"external");
        fs::remove_file(root.join(leaf)).unwrap();
    }
}

#[test]
fn an_existing_tree_requires_a_matching_include_record_even_when_clearing_outputs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let config = "directories:\n  raw: {path: input}\n  output: {path: result, include: RAW}\nbuild:\n  scripts: [analysis.py]\n  clear-output: post\n  git: false\n";
    fs::create_dir_all(root.join("result/raw")).unwrap();
    fs::create_dir(root.join("input")).unwrap();
    fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
    fs::write(root.join("input/payload"), "from source").unwrap();
    fs::write(root.join("result/raw/own"), "original").unwrap();
    fs::write(root.join("analysis.py"), "# noop").unwrap();
    let unowned = invoke(root, config, BUILD, false);
    assert!(unowned.contains("Unowned or modified"), "{unowned}");
    assert_eq!(fs::read(root.join("result/raw/own")).unwrap(), b"original");
    fs::remove_dir_all(root.join("result/raw")).unwrap();
    invoke(root, config, BUILD, true);
    fs::write(root.join("result/raw/payload"), "manual change").unwrap();
    let edited = invoke(root, config, BUILD, false);
    assert!(edited.contains("Unowned or modified"), "{edited}");
    assert_eq!(
        fs::read(root.join("result/raw/payload")).unwrap(),
        b"manual change"
    );

    fs::write(root.join("result/raw/payload"), "from source").unwrap();
    fs::write(root.join("result/unrelated"), "keep").unwrap();
    fs::write(
        root.join("analysis.py"),
        "from pathlib import Path\nPath('result/raw/intruder').mkdir()\n",
    )
    .unwrap();
    let collision = invoke(root, config, BUILD, false);
    assert!(
        collision.contains("Rendered output conflicts"),
        "{collision}"
    );
    assert_eq!(fs::read(root.join("result/unrelated")).unwrap(), b"keep");
    assert_eq!(
        fs::read(root.join("result/raw/payload")).unwrap(),
        b"from source"
    );
    assert!(!root.join("result/raw/intruder").exists());
    fs::write(root.join("analysis.py"), "# noop").unwrap();
    fs::write(root.join("input/payload"), "new source").unwrap();
    fs::write(root.join("end.py"), "raise RuntimeError('after includes')").unwrap();
    let late_failure = config.replace("git: false", "git: false\n  hooks: {post: [end.py]}");
    invoke(root, &late_failure, BUILD, false);
    assert_eq!(
        fs::read(root.join("result/raw/payload")).unwrap(),
        b"from source"
    );
    invoke(root, config, BUILD, true);
    assert_eq!(
        fs::read(root.join("result/raw/payload")).unwrap(),
        b"new source"
    );
}

#[test]
fn retained_build_include_filters_at_the_original_location_before_copying() {
    let tmp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let root = tmp.path();
    let old = root.join("old/projr/v1.2.4");
    let retained = ".previous-attempt-0123456789abcdefghijklmn";
    fs::create_dir_all(old.join(retained).join("output")).unwrap();
    fs::write(old.join(retained).join("output/failed.csv"), b"failed").unwrap();
    fs::write(old.join("good.csv"), b"clean").unwrap();
    fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
    let config = CONFIG
        .replace("docs, output-tables, output-tables", "raw")
        .replace("path: input", "path: old/projr/./v1.2.4");
    invoke(root, &config, PREVIEW, true);
    invoke(root, &config, BUILD, true);
    for installed in [
        "scratch/projr/v1.2.3-4/output-bundle/raw",
        "bundle/raw",
        "remote/output-bundle/v1.2.4/raw",
    ] {
        let path = root.join(installed);
        assert_eq!(fs::read(path.join("good.csv")).unwrap(), b"clean");
        assert!(!path.join(retained).exists(), "{installed}");
    }
    let rows =
        proj::manifest_store::read_project(camino::Utf8Path::from_path(root).unwrap()).unwrap();
    assert!(
        rows.iter()
            .any(|row| row.label == "output-bundle" && row.r#fn == "raw/good.csv")
    );
    assert!(!rows.iter().any(|row| row.r#fn.contains("failed.csv")));
    assert_eq!(
        fs::read(old.join(retained).join("output/failed.csv")).unwrap(),
        b"failed"
    );

    let explicit = root.join("explicit");
    proj::fs_utils::copy_dir_recursive(
        camino::Utf8Path::from_path(&old).unwrap(),
        camino::Utf8Path::from_path(&explicit).unwrap(),
    )
    .unwrap();
    assert_eq!(
        fs::read(explicit.join(retained).join("output/failed.csv")).unwrap(),
        b"failed"
    );
}

#[test]
fn retained_build_include_cannot_select_a_retained_root_with_hashing_off() {
    let tmp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let root = tmp.path();
    let old = root.join("old/projr/v1.2.4/.previous-attempt-0123456789abcdefghijklmn/output");
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("failed.csv"), b"failed").unwrap();
    fs::write(root.join("VERSION"), "v1.2.3-4\n").unwrap();
    let config = CONFIG.replace(
        "path: input",
        "path: old/projr/./v1.2.4/.previous-attempt-0123456789abcdefghijklmn/output, hash: false",
    );
    assert!(invoke(root, &config, PREVIEW, false).contains("retained attempt"));
    assert!(
        !root
            .join("scratch/projr/v1.2.3-4/output-tables/raw/failed.csv")
            .exists()
    );
    assert_eq!(fs::read(old.join("failed.csv")).unwrap(), b"failed");
}
