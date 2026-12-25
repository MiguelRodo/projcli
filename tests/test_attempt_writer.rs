//! Real CLI cooperative ownership: fixtures never alter global environment.
use std::{
    fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

fn project_command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proj"));
    command
        .current_dir(root)
        .args(["--non-interactive", "--project"])
        .arg(root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .env_remove("PROJR_CLEAR_OUTPUT");
    command
}

fn command(root: &Path) -> Command {
    let mut command = project_command(root);
    command.args(["build", "--patch"]);
    command
}

fn fixture(root: &Path, scripts: &str) {
    fs::write(root.join("_projr.yml"), format!("directories:\n  cache: {{path: cache}}\nbuild:\n  scripts: {scripts}\n  git: false\n  restrictions:\n    not_behind: false\n")).unwrap();
    fs::write(root.join("VERSION"), b"v1.2.3-7\n").unwrap();
}

#[cfg(unix)]
#[test]
fn version_writers_reject_named_pipes_and_release_the_claim() {
    use std::os::unix::fs::FileTypeExt;
    for (name, args) in [
        ("VERSION", &["version", "set", "1.2.3"][..]),
        ("DESCRIPTION", &["init", "version"]),
        ("VERSION", &["init", "version"]),
        ("_projr-local.yml", &["init", "version"]),
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        if name == "_projr-local.yml" {
            fs::write(root.join("VERSION"), "v1.2.3\n").unwrap();
        }
        let pipe = root.join(name);
        assert!(
            Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        let mut child = project_command(&root)
            .args(args)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("{args:?} blocked on {name}");
            }
            thread::sleep(Duration::from_millis(20));
        }
        let output = child.wait_with_output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("regular file"),
            "{error}"
        );
        assert!(pipe.symlink_metadata().unwrap().file_type().is_fifo());
        assert!(!root.join(".projr/build.lock").exists());
        if name == "DESCRIPTION" {
            assert!(!root.join("VERSION").exists());
        }
    }
}

#[test]
fn concurrent_attempt_is_rejected_then_a_fresh_identity_can_succeed() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fixture(&root, "[analysis.py]");
    let description = b"Package: example\nVersion: 1.2.3.7\n";
    fs::write(root.join("DESCRIPTION"), description).unwrap();
    fs::write(
        root.join("analysis.py"),
        r#"from pathlib import Path
import time
Path('started').write_text('ready')
deadline=time.monotonic()+20
while not Path('continue').exists():
    if time.monotonic()>deadline:
        raise RuntimeError('fixture release timeout')
    time.sleep(0.02)
"#,
    )
    .unwrap();
    let mut first = command(&root).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !root.join("started").exists() {
        assert!(
            Instant::now() < deadline,
            "first build did not reach analysis"
        );
        assert!(
            first.try_wait().unwrap().is_none(),
            "first build exited before analysis"
        );
        thread::sleep(Duration::from_millis(20));
    }
    let claim = fs::read(root.join(".projr/build.lock")).unwrap();
    let identity: serde_json::Value = serde_json::from_slice(&claim).unwrap();
    let id = identity["attempt_id"].as_str().unwrap();
    assert!(id.starts_with("attempt-") && id.len() >= 24);
    let during = fs::read(root.join("VERSION")).unwrap();
    let second = command(&root).output().unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("project build writer"));
    let mut setter = project_command(&root);
    setter.args(["--machine", "version", "set", "9.9.9"]);
    let blocked = setter.output().unwrap();
    let query = project_command(&root)
        .args(["version", "get"])
        .output()
        .unwrap();
    let description_during = fs::read(root.join("DESCRIPTION")).unwrap();
    let version_during = fs::read(root.join("VERSION")).unwrap();
    assert_eq!(fs::read(root.join(".projr/build.lock")).unwrap(), claim);
    assert!(root.join(".projr/v1.2.4/manifest.csv").is_file());
    assert_eq!(fs::read_dir(root.join(".projr")).unwrap().count(), 2);
    fs::write(root.join("continue"), b"release").unwrap();
    assert!(first.wait().unwrap().success());
    assert!(!blocked.status.success());
    let envelope: serde_json::Value = serde_json::from_slice(&blocked.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "command_failed");
    assert!(query.status.success());
    assert_eq!(String::from_utf8(query.stdout).unwrap().trim(), "v1.2.3.7");
    assert_eq!(description_during, description);
    assert_eq!(version_during, during);
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.4-1\n");
    assert!(!root.join(".projr/build.lock").exists());
    assert_eq!(
        fs::read_dir(root.join(".projr/attempts")).unwrap().count(),
        2
    );

    // A second successful run gets a fresh identity, including with .projr retained.
    fs::create_dir_all(root.join(".projr")).unwrap();
    fs::write(root.join(".projr/keep"), b"unrelated existing state").unwrap();
    fs::write(root.join("analysis.py"), "from pathlib import Path\nPath('identity.json').write_bytes(Path('.projr/build.lock').read_bytes())\n").unwrap();
    let third = command(&root).output().unwrap();
    assert!(
        third.status.success(),
        "{}",
        String::from_utf8_lossy(&third.stderr)
    );
    let next: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("identity.json")).unwrap()).unwrap();
    assert_ne!(identity["attempt_id"], next["attempt_id"]);
    assert!(!root.join(".projr/build.lock").exists());
    assert_eq!(
        fs::read(root.join(".projr/keep")).unwrap(),
        b"unrelated existing state"
    );
    assert!(setter.output().unwrap().status.success());
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v9.9.9\n");
    assert_eq!(
        fs::read(root.join("DESCRIPTION")).unwrap(),
        b"Package: example\nVersion: 9.9.9\n"
    );
    assert!(!root.join(".projr/build.lock").exists());
}

#[test]
fn preview_script_can_catch_a_nested_build_refusal_and_keep_its_claim() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    // Only the outer preview selects preview.py, even if the nested build gets through.
    fixture(&root, "[inner.py]");
    fs::write(root.join("VERSION"), b"v1.2.3\n").unwrap();
    fs::write(
        root.join("inner.py"),
        "from pathlib import Path\nPath('inner-ran').touch()\n",
    )
    .unwrap();
    fs::write(
        root.join("preview.py"),
        r#"import os, subprocess
from pathlib import Path
proj = os.environ['FIXTURE_BIN']
lock = Path('.projr/build.lock')
owner = lock.read_bytes()
inner = subprocess.run([proj, '--non-interactive', 'build', '--patch'],
                       capture_output=True, timeout=10)
if inner.returncode == 0 or b'project build writer' not in inner.stderr:
    raise RuntimeError(inner)
if lock.read_bytes() != owner:
    raise RuntimeError('nested build changed the preview claim')
version = subprocess.check_output([proj, 'version', 'get'], timeout=10)
Path('after-refusal').write_bytes(version.strip())
"#,
    )
    .unwrap();
    let output = project_command(&root)
        .args(["build-dev", "--scripts", "preview.py"])
        .env("FIXTURE_BIN", env!("CARGO_BIN_EXE_proj"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(root.join("after-refusal")).unwrap(), b"v1.2.3.1");
    assert!(!root.join("inner-ran").exists());
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.3\n");
    assert!(!root.join(".projr/build.lock").exists());
}

#[test]
fn build_release_preserves_a_replacement_claim() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fixture(&root, "[analysis.py]");
    let replacement = br#"{"attempt_id":"attempt-other"}"#;
    fs::write(root.join("replacement"), replacement).unwrap();
    fs::write(
        root.join("analysis.py"),
        "from pathlib import Path\nPath('.projr/build.lock').write_bytes(Path('replacement').read_bytes())\n",
    )
    .unwrap();
    let output = command(&root).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read(root.join(".projr/build.lock")).unwrap(),
        replacement
    );
}

#[test]
fn stale_claim_and_invalid_configuration_preserve_exact_prior_state() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fixture(&root, "[]");
    fs::create_dir(root.join(".projr")).unwrap();
    fs::write(root.join(".projr/build.lock"), b"opaque prior owner").unwrap();
    let before = fs::read(root.join("VERSION")).unwrap();
    let project = camino::Utf8Path::from_path(&root).unwrap();
    assert!(proj::version_set_at(project, "9.9.9").is_err());
    let result = command(&root).output().unwrap();
    assert!(!result.status.success());
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), before);
    assert_eq!(
        fs::read(root.join(".projr/build.lock")).unwrap(),
        b"opaque prior owner"
    );
    fs::remove_file(root.join(".projr/build.lock")).unwrap();
    fs::remove_dir(root.join(".projr")).unwrap();
    fs::write(root.join("_projr.yml"), b"broken: [").unwrap();
    assert!(proj::version_set_at(project, "9.9.9").is_err());
    assert!(!root.join(".projr/build.lock").exists());
    assert!(!command(&root).output().unwrap().status.success());
    assert!(!root.join(".projr/build.lock").exists());
    assert_eq!(
        fs::read_dir(root.join(".projr/logs/local-failures"))
            .unwrap()
            .count(),
        2
    );
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), before);
}

#[test]
fn managed_outputs_cannot_replace_coordination_state() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fixture(&root, "[]");
    let config = fs::read_to_string(root.join("_projr.yml"))
        .unwrap()
        .replace("  cache:", "  output: {path: .projr}\n  cache:");
    fs::write(root.join("_projr.yml"), config).unwrap();
    let result = command(&root).output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("protected project metadata"));
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.3-7\n");
    assert!(!root.join(".projr/build.lock").exists());
    assert_eq!(
        fs::read_dir(root.join(".projr/logs/local-failures"))
            .unwrap()
            .count(),
        2
    );
}

#[cfg(unix)]
#[test]
fn linked_coordination_directory_is_rejected_without_touching_external_state() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("project");
    let external = temporary.path().join("external");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&external).unwrap();
    fixture(&root, "[]");
    fs::write(external.join("sentinel"), b"preserve").unwrap();
    std::os::unix::fs::symlink(&external, root.join(".projr")).unwrap();
    assert!(!command(&root).output().unwrap().status.success());
    assert_eq!(fs::read(external.join("sentinel")).unwrap(), b"preserve");
    assert_eq!(fs::read_dir(&external).unwrap().count(), 1);
}

#[test]
fn preview_cas_recovery_cannot_replace_coordination_state() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fixture(&root, "[]");
    let config = fs::read_to_string(root.join("_projr.yml"))
        .unwrap()
        .replace("  cache:", "  output: {path: output}\n  cache:");
    fs::write(root.join("_projr.yml"), config + "\nremotes:\n  local:\n    archive:\n      path: .projr\n      structure: cas\n      inspect: manifest\n      content: [output]\n").unwrap();
    fs::create_dir(root.join(".projr")).unwrap();
    fs::write(root.join(".projr/keep"), b"preserve coordination").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_proj"))
        .current_dir(&root)
        .args(["build-dev", "--non-interactive", "--project"])
        .arg(&root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("coordination"),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read(root.join(".projr/keep")).unwrap(),
        b"preserve coordination"
    );
    assert!(!root.join(".projr/build.lock").exists());
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.3-7\n");
}

#[test]
fn casefolded_coordination_names_fail_without_modifying_the_alias() {
    for (directory, claim) in [(".PROJR", "keep"), (".projr", "BUILD.LOCK")] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        fixture(&root, "[]");
        fs::create_dir(root.join(directory)).unwrap();
        fs::write(root.join(directory).join(claim), b"preserve alias").unwrap();
        if !root.join(".projr").exists()
            || (claim == "BUILD.LOCK" && !root.join(".projr/build.lock").exists())
        {
            continue; // Native case-sensitive filesystem: these are distinct names.
        }
        let before = fs::read(root.join(directory).join(claim)).unwrap();
        let result = command(&root).output().unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("native filesystem alias"));
        assert_eq!(fs::read(root.join(directory).join(claim)).unwrap(), before);
        assert_eq!(fs::read_dir(root.join(directory)).unwrap().count(), 1);
        assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.3-7\n");
    }
}
