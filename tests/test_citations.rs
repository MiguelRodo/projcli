//! Production citation updates and their guarded failure boundaries.
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn build(root: &Path, preview: bool) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_proj"));
    cmd.current_dir(root)
        .args(["--non-interactive", "--project"])
        .arg(root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE");
    if preview {
        cmd.arg("build-dev");
    } else {
        cmd.args(["build", "--patch"]);
    }
    cmd.output().unwrap()
}
fn success(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
fn config(root: &Path, cite: &str, extra: &str) {
    fs::write(
        root.join("_projr.yml"),
        format!("directories: {{}}\nbuild:\n  git: false\n  scripts: []\n  cite: {cite}\n{extra}"),
    )
    .unwrap();
}
fn fixture() -> tempfile::TempDir {
    let tmp = tempfile::tempdir_in(fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
    fs::write(tmp.path().join("VERSION"), "1.2.3\n").unwrap();
    config(tmp.path(), "true", "");
    tmp
}

#[test]
fn only_selected_project_versions_and_package_notes_change() {
    let tmp = fixture();
    let root = tmp.path();
    let cff = "# handwritten 1.2.3\r\ncff-version: 1.2.0\r\ntitle: 'Research'\r\nversion: '1.2.3' # release\r\npreferred-citation: {type: manual, title: Research, version: 1.2.3, notes: 'R package version 1.2.3'}\r\nreferences: [{type: software, title: Other, version: 1.2.3}]";
    let code = r#"{"softwareRequirements":[{"version":"1.2.3"}],"name":"Research","version":"1.2.3","citation":[{"@type":"SoftwareSourceCode","name":"Research","description":"R package version 1.2.3","doi":"1.2.3"},{"@type":"ScholarlyArticle","name":"Research","description":"R package version 1.2.3"}]}"#;
    fs::write(root.join("CITATION.cff"), cff).unwrap();
    fs::write(root.join("codemeta.json"), code).unwrap();
    success(build(root, true));
    assert_eq!(fs::read_to_string(root.join("CITATION.cff")).unwrap(), cff);
    config(root, "true", "  output_run: false\n");
    success(build(root, false));
    assert_eq!(
        fs::read_to_string(root.join("codemeta.json")).unwrap(),
        code
    );
    fs::write(root.join("VERSION"), "1.2.3\n").unwrap();
    config(root, "{cff: true, codemeta: false}", "");
    success(build(root, false));
    let expected = cff
        .replace("'1.2.3' # release", "'1.2.4' # release")
        .replace(
            "version: 1.2.3, notes: 'R package version 1.2.3'",
            "version: 1.2.4, notes: 'R package version 1.2.4'",
        );
    assert_eq!(
        fs::read_to_string(root.join("CITATION.cff")).unwrap(),
        expected
    );
    assert_eq!(
        fs::read_to_string(root.join("codemeta.json")).unwrap(),
        code
    );
    config(root, "true", "");
    success(build(root, false));
    assert_eq!(
        fs::read_to_string(root.join("codemeta.json")).unwrap(),
        code.replace(
            "\"Research\",\"version\":\"1.2.3\"",
            "\"Research\",\"version\":\"1.2.5\""
        )
        .replacen("package version 1.2.3", "package version 1.2.5", 1)
    );
    assert!(!root.join("inst/CITATION").exists());
}

#[test]
fn unversioned_existing_files_get_the_release_and_authored_paper_versions_survive() {
    let tmp = fixture();
    let root = tmp.path();
    let paper =
        "title: Research\npreferred-citation: {title: Research, type: article, version: '1.0'}\n";
    let preamble = "# Authored software citation\n--- # CFF\n";
    fs::write(root.join("CITATION.cff"), format!("{preamble}{paper}")).unwrap();
    fs::write(root.join("codemeta.json"), "{\n  \"name\": \"Research\"\n}").unwrap();
    success(build(root, false));
    assert_eq!(
        fs::read_to_string(root.join("CITATION.cff")).unwrap(),
        format!("{preamble}version: 1.2.4\n{paper}")
    );
    let meta: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("codemeta.json")).unwrap()).unwrap();
    assert_eq!(
        meta,
        serde_json::json!({"name":"Research", "version":"1.2.4"})
    );
}

#[test]
fn citation_preflight_and_end_hook_failure_leave_original_bytes() {
    let tmp = fixture();
    let root = tmp.path();
    let cff = b"version: 1.2.3\r\n";
    fs::write(root.join("CITATION.cff"), cff).unwrap();
    fs::write(root.join("codemeta.json"), "[").unwrap();
    fs::write(
        root.join("start.py"),
        "from pathlib import Path\nPath('started').touch()",
    )
    .unwrap();
    config(root, "true", "  hooks: {pre: [start.py]}\n");
    let out = build(root, false);
    assert!(!out.status.success());
    assert!(!root.join("started").exists());
    assert_eq!(fs::read(root.join("CITATION.cff")).unwrap(), cff);
    config(root, "{cff: true}", "  hooks: {post: [fail.py]}\n");
    fs::write(root.join("fail.py"),"from pathlib import Path\nassert '1.2.4' in Path('CITATION.cff').read_text()\nPath('observed').touch()\nraise SystemExit(1)\n").unwrap();
    assert!(!build(root, false).status.success());
    assert!(root.join("observed").exists());
    assert_eq!(fs::read(root.join("CITATION.cff")).unwrap(), cff);
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"1.2.3\n");
}

#[test]
fn selecting_an_existing_r_citation_parses_without_executing_its_code() {
    if !Command::new("Rscript")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return; // The pinned Linux acceptance image has Rscript.
    }
    let tmp = fixture();
    let root = tmp.path();
    fs::create_dir(root.join("inst")).unwrap();
    let path = root.join("inst/CITATION");
    let manual = "# 1.2.3\r\ncitHeader('Authored title')\r\nutils::bibentry(title='P', 'Manual', version = '1.2.3', note = 'R package version 1.2.3', doi='1.2.3')";
    fs::write(&path, manual).unwrap();
    success(build(root, false));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        manual
            .replace("version = '1.2.3'", "version = '1.2.4'")
            .replace("package version 1.2.3", "package version 1.2.4")
    );
    for custom in [
        "stop('citation code must never run')\nbibentry('Manual', note=paste('R package version', meta$Version))\n",
        "bibentry(title='Paper', 'Article', version='1.2.3')\n",
        "bibentry(title='Paper', version='1.2.3')\n",
        "utils::citEntry(entry='Article', title='Published article', version='1.2.3')\n",
        "bibentry('Manual', title='First', version='1.2.3')\nbibentry('Manual', title='Second', version='1.2.3')\n",
    ] {
        fs::write(&path, custom).unwrap();
        success(build(root, false));
        assert_eq!(fs::read_to_string(&path).unwrap(), custom);
    }
}

#[cfg(unix)]
#[test]
fn links_and_citation_output_overlap_fail_before_any_hook() {
    let tmp = fixture();
    let root = tmp.path();
    let outside = tempfile::tempdir().unwrap();
    let original = outside.path().join("source");
    fs::write(&original, "version: 1.2.3\n").unwrap();
    let cff = root.join("CITATION.cff");
    fs::hard_link(&original, &cff).unwrap();
    success(build(root, false));
    assert_eq!(fs::read_to_string(&original).unwrap(), "version: 1.2.3\n");
    fs::remove_file(&cff).unwrap();
    std::os::unix::fs::symlink(&original, &cff).unwrap();
    config(root, "true", "  hooks: {pre: [start.py]}\n");
    fs::write(
        root.join("start.py"),
        "from pathlib import Path\nPath('started').touch()",
    )
    .unwrap();
    assert!(!build(root, false).status.success());
    assert!(!root.join("started").exists());
    fs::remove_file(cff).unwrap();
    fs::create_dir(root.join("inst")).unwrap();
    fs::write(
        root.join("inst/CITATION"),
        "bibentry('Manual', version = '1.2.3')\n",
    )
    .unwrap();
    fs::write(root.join("_projr.yml"),"directories: {output: {path: inst}}\nbuild: {git: false, cite: true, scripts: [], hooks: {pre: [start.py]}}\n").unwrap();
    let output = build(root, false);
    assert!(!output.status.success());
    assert!(!root.join("started").exists());
    assert_eq!(
        fs::read_to_string(root.join("inst/CITATION")).unwrap(),
        "bibentry('Manual', version = '1.2.3')\n"
    );
}

#[test]
fn native_readme_observes_citations_and_its_outputs_enter_the_release_manifest() {
    if !Command::new("Rscript")
        .args(["--vanilla", "-e", "quit(status = as.integer(!(requireNamespace('rmarkdown', quietly=TRUE) && rmarkdown::pandoc_available())))"])
        .output().is_ok_and(|o| o.status.success()) {
        return;
    }
    let tmp = fixture();
    let root = tmp.path();
    fs::write(root.join("_projr.yml"), "directories: {output: {path: results}}\nbuild: {git: false, scripts: [], cite: {cff: true}}\n").unwrap();
    fs::create_dir(root.join("results")).unwrap();
    if Command::new("Rscript")
        .args([
            "--vanilla",
            "-e",
            "quit(status = as.integer(!requireNamespace('renv', quietly=TRUE)))",
        ])
        .status()
        .is_ok_and(|s| s.success())
    {
        fs::create_dir(root.join("renv")).unwrap();
        fs::write(root.join("renv/activate.R"), "").unwrap();
        fs::write(
            root.join(".Rprofile"),
            "stopifnot(identical(Sys.getenv('RENV_CONFIG_AUTOLOADER_ENABLED'), 'FALSE'))\n",
        )
        .unwrap();
    }
    fs::write(root.join("CITATION.cff"), "version: 1.2.3\n").unwrap();
    let fence = "`".repeat(3);
    fs::write(root.join("README.Rmd"), format!("---\ntitle: Metadata\n---\n\n{fence}{{r, echo=FALSE}}\ncitation <- readLines('CITATION.cff')\nwriteLines(citation, 'results/report.txt')\ncat(citation)\n{fence}\n")).unwrap();
    success(build(root, false));
    assert!(
        fs::read_to_string(root.join("README.md"))
            .unwrap()
            .contains("1.2.4")
    );
    let rows =
        proj::manifest_store::read_project(camino::Utf8Path::from_path(root).unwrap()).unwrap();
    let report = rows
        .iter()
        .find(|row| row.label == "output" && row.r#fn == "report.txt")
        .unwrap();
    let bytes = fs::read(root.join("results/report.txt")).unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("1.2.4"));
    assert_eq!(report.hash, format!("{:x}", md5::compute(bytes)));
}
