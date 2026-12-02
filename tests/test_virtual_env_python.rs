//! `.py` scripts use the interpreter of an absolute `VIRTUAL_ENV` before PATH order.
//! The fake interpreter is a POSIX shell script; Windows (`Scripts/python.exe`) is
//! exercised by the Python frontend's native integration job.
#![cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn project(root: &Path) {
    fs::write(root.join("VERSION"), "v1.2.3\n").unwrap();
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  cache: {path: cache}\n  output: {path: released}\nbuild:\n  scripts: [analysis.py]\n  git: false\n",
    )
    .unwrap();
    fs::create_dir(root.join("released")).unwrap();
    fs::write(
        root.join("analysis.py"),
        "from pathlib import Path\nPath('path-python-ran').write_text('yes')\n",
    )
    .unwrap();
}

/// A fake interpreter that reports a distinctive version and records its argument.
fn fake_venv(venv: &Path) {
    let bin = venv.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let python = bin.join("python3");
    fs::write(
        &python,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'Python 3.99.1'; exit 0; fi\nbasename \"$1\" > venv-python-ran\n",
    )
    .unwrap();
    fs::set_permissions(&python, fs::Permissions::from_mode(0o755)).unwrap();
}

fn proj(root: &Path, mode: &str, venv: Option<&Path>) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proj"));
    command
        .current_dir(root)
        .args(["--non-interactive", "--project"])
        .arg(root)
        .arg(mode)
        .env_remove("PROJR_PYTHON")
        .env_remove("VIRTUAL_ENV")
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE");
    if let Some(venv) = venv {
        command.env("VIRTUAL_ENV", venv);
    }
    command.output().unwrap()
}

fn success(output: &std::process::Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn virtual_env_interpreter_runs_scripts_and_is_recorded_without_its_path() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("project");
    fs::create_dir(&root).unwrap();
    project(&root);
    let venv = temporary.path().canonicalize().unwrap().join("fake venv");
    fake_venv(&venv);

    success(&proj(&root, "build-dev", Some(&venv)));
    assert_eq!(
        fs::read_to_string(root.join("venv-python-ran")).unwrap(),
        "analysis.py\n"
    );
    assert!(!root.join("path-python-ran").exists());
    fs::remove_file(root.join("venv-python-ran")).unwrap();

    success(&proj(&root, "build", Some(&venv)));
    assert!(root.join("venv-python-ran").exists());
    let record = fs::read_dir(root.join(".projr/attempts"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| fs::read_to_string(path).unwrap())
        .find(|text| text.contains("startup_provenance"))
        .expect("attempt record with startup provenance");
    let value: serde_json::Value = serde_json::from_str(&record).unwrap();
    let runner = &value["startup_provenance"]["runners"][0];
    assert_eq!(runner["name"], "python3");
    assert_eq!(runner["reported_version"], "3.99.1");
    assert!(!record.contains("fake venv"), "runner evidence kept a path");
}

#[test]
fn unset_relative_or_empty_virtual_env_keeps_path_resolution() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    project(&root);
    success(&proj(&root, "build-dev", None));
    assert!(root.join("path-python-ran").exists());

    for venv in [Path::new("relative-venv"), &root.join("no-interpreter")] {
        fs::remove_file(root.join("path-python-ran")).unwrap();
        fake_venv(&root.join("relative-venv"));
        fs::create_dir_all(root.join("no-interpreter")).unwrap();
        success(&proj(&root, "build-dev", Some(venv)));
        assert!(root.join("path-python-ran").exists(), "{venv:?}");
        assert!(!root.join("venv-python-ran").exists());
    }
}

#[test]
fn configured_python_wins_and_an_invalid_selection_fails_before_hooks() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    project(&root);
    let venv = root.join("fake venv");
    fake_venv(&venv);
    let interpreter = root.join("explicit interpreter");
    fs::copy(venv.join("bin/python3"), &interpreter).unwrap();
    fs::write(
        root.join("_environment"),
        format!("PROJR_PYTHON={}\n", interpreter.display()),
    )
    .unwrap();
    fs::write(venv.join("bin/python3"), "#!/bin/sh\nexit 93\n").unwrap();
    success(&proj(&root, "build", Some(&venv)));
    assert!(root.join("venv-python-ran").is_file());
    fs::remove_file(root.join("venv-python-ran")).unwrap();
    fs::write(
        root.join("_projr-local.yml"),
        "dev: {hooks: {pre: [analysis.py]}}\n",
    )
    .unwrap();
    for script in [
        "#!/bin/sh\nexit 92\n",
        "#!/bin/sh\necho 'Another tool 1.2.3'\n",
    ] {
        fs::write(&interpreter, script).unwrap();
        let result = proj(&root, "build-dev", Some(&venv));
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("PROJR_PYTHON"));
        assert!(!root.join("path-python-ran").exists());
        assert!(!root.join("venv-python-ran").exists());
    }
    fs::remove_file(root.join("_environment")).unwrap();
    success(&proj(&root, "build-dev", Some(&venv)));
    assert!(root.join("path-python-ran").is_file());
}
