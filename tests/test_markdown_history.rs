//! Production release history, generation boundaries and exact-byte recovery.
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn invoke(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_proj"))
        .current_dir(root)
        .arg("--non-interactive")
        .args(args)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .output()
        .unwrap()
}

fn success(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

const CONFIG: &str = "directories:\n  output: {path: released}\npipelines:\n  results:\n    steps: [private-script.py]\nbuild:\n  git: false\n  steps: [{pipeline: results}]\nparameters: {credential: private-value}\n";

#[test]
fn production_writes_readable_history_once_per_release_and_preserves_curated_content() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::write(root.join("_projr.yml"), CONFIG).unwrap();
    fs::write(root.join("private-script.py"), "").unwrap();
    fs::write(root.join("VERSION"), "1.2.3").unwrap();
    let old_changes = b"# Project changes\r\n\r\nhandwritten\r\n";
    let old_build = b"# BUILDLOG\n\n#### v1.2.3: earlier\n\nprior entry\n";
    fs::write(root.join("CHANGELOG.md"), old_changes).unwrap();
    fs::write(root.join("BUILDLOG.md"), old_build).unwrap();
    success(invoke(root, &["build-dev"]));
    assert!(!root.join(".projr/BUILDLOG.md").exists());
    assert_eq!(fs::read(root.join("CHANGELOG.md")).unwrap(), old_changes);
    success(invoke(
        root,
        &["build", "--minor", "--description=private-description"],
    ));
    let build = fs::read_to_string(root.join(".projr/BUILDLOG.md")).unwrap();
    let changes = fs::read_to_string(root.join("CHANGELOG.md")).unwrap();
    assert!(build.starts_with("# BUILDLOG\n\n### v1.3.0:"));
    assert!(build.ends_with("#### v1.2.3: earlier\n\nprior entry\n"));
    assert!(build.contains("**Pipeline**") && build.contains("\"results\""));
    assert!(changes.starts_with("# Project changes\r\n\r\n- *Minor* (v1.3.0):"));
    assert!(changes.ends_with("\r\n\r\nhandwritten\r\n"));
    for doc in [&changes, &build] {
        assert!(!doc.contains("private-"), "{doc}");
    }
    success(invoke(root, &["build", "--patch"]));
    let next = fs::read_to_string(root.join(".projr/BUILDLOG.md")).unwrap();
    assert!(next.starts_with("# BUILDLOG\n\n#### v1.3.1:"));
    assert!(next.ends_with(build.strip_prefix("# BUILDLOG\n\n").unwrap()));
    assert_eq!(fs::read(root.join("BUILDLOG.md")).unwrap(), old_build);
}

#[test]
fn disabled_outputs_skip_both_histories_and_end_hook_failure_restores_bytes_and_absence() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::write(root.join("VERSION"), "1.2.3").unwrap();
    let config = "directories: {}\nbuild:\n  git: false\n  scripts: []\n";
    fs::write(
        root.join("_projr.yml"),
        format!("{config}  output_run: false\n"),
    )
    .unwrap();
    success(invoke(root, &["build", "--patch"]));
    assert!(!root.join("CHANGELOG.md").exists());
    assert!(!root.join(".projr/BUILDLOG.md").exists());
    let previous = b"curated changelog, no title\r\n";
    fs::write(root.join("CHANGELOG.md"), previous).unwrap();
    fs::write(root.join("fail.py"), "from pathlib import Path\nassert Path('.projr/BUILDLOG.md').exists()\nPath('hook-observed').touch()\nraise SystemExit(17)\n").unwrap();
    fs::write(
        root.join("_projr.yml"),
        format!("{config}  hooks: {{post: [fail.py]}}\n"),
    )
    .unwrap();
    let res = invoke(root, &["build", "--patch"]);
    assert!(!res.status.success());
    assert!(
        root.join("hook-observed").exists(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    assert_eq!(fs::read(root.join("CHANGELOG.md")).unwrap(), previous);
    assert!(!root.join(".projr/BUILDLOG.md").exists());
}

#[test]
fn buildlog_supplies_concrete_destination_to_restore_without_attempt_records() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::write(root.join("VERSION"), "1.2.3\n").unwrap();
    fs::write(root.join("_projr.yml"), "directories:\n  raw: {path: input}\nbuild:\n  git: false\n  scripts: []\n  dest: archive\nremotes:\n  local:\n    archive:\n      path: archive-@uuid\n      content: [raw]\n").unwrap();
    fs::create_dir(root.join("input")).unwrap();
    fs::write(root.join("input/observations"), b"original observations").unwrap();
    success(invoke(root, &["build", "--patch"]));
    let log = fs::read_to_string(root.join(".projr/BUILDLOG.md")).unwrap();
    assert!(log.contains("**Resolved archive destinations**"));
    assert!(!log.contains("@uuid"));
    fs::rename(root.join(".projr/attempts"), root.join("saved-attempts")).unwrap();
    fs::remove_file(root.join("input/observations")).unwrap();
    success(invoke(
        root,
        &["restore", "--version=v1.2.4", "--destination=local:archive"],
    ));
    assert_eq!(
        fs::read(root.join("input/observations")).unwrap(),
        b"original observations"
    );
}

#[cfg(unix)]
#[test]
fn new_history_preserves_linked_alias_bytes_and_rejects_symlink_inputs_before_hooks() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::write(
        root.join("_projr.yml"),
        "directories: {}\nbuild: {git: false, scripts: [], hooks: {pre: [hook.py]}}\n",
    )
    .unwrap();
    fs::write(
        root.join("hook.py"),
        "from pathlib import Path\nPath('ran').touch()\n",
    )
    .unwrap();
    let alias = root.join("alias");
    fs::write(&alias, b"old changes").unwrap();
    std::os::unix::fs::symlink(&alias, root.join("CHANGELOG.md")).unwrap();
    assert!(!invoke(root, &["build", "--patch"]).status.success());
    assert!(!root.join("ran").exists());
    fs::remove_file(root.join("CHANGELOG.md")).unwrap();
    fs::hard_link(&alias, root.join("CHANGELOG.md")).unwrap();
    success(invoke(root, &["build", "--patch"]));
    assert!(root.join("ran").exists());
    assert_eq!(fs::read(alias).unwrap(), b"old changes");
}

#[test]
fn configured_destination_inside_changelog_fails_before_hooks() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::write(root.join("_projr.yml"), "directories:\n  output: {path: CHANGELOG.md/results}\nbuild: {git: false, scripts: [], hooks: {pre: [hook.py]}}\n").unwrap();
    fs::write(
        root.join("hook.py"),
        "from pathlib import Path\nPath('ran').touch()\n",
    )
    .unwrap();
    let output = invoke(root, &["build", "--patch"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("overlaps project CHANGELOG.md"));
    assert!(!root.join("ran").exists());
    assert!(!root.join("CHANGELOG.md").exists());
}
