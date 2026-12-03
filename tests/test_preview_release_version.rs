//! Development checkout repair is conditional on an existing version and completed BUILDLOG.
use std::{fs, process::Command};

#[test]
fn preview_repairs_only_a_recorded_release_and_keeps_it_after_failure() {
    for (supplied, recorded, sync, fail, expected) in [
        (
            Some("v4.0.1"),
            Some("v4.0.1"),
            true,
            false,
            Some("v4.0.1-1"),
        ),
        (
            Some("v4.0.1"),
            Some("v4.0.1"),
            false,
            true,
            Some("v4.0.1-1"),
        ),
        (Some("v4.0.1"), Some("v4.0.2"), true, false, Some("v4.0.1")),
        (Some("v4.0.1"), None, true, false, Some("v4.0.1")),
        (
            Some("v4.0.1.7"),
            Some("v4.0.1"),
            true,
            false,
            Some("v4.0.1.7"),
        ),
        (None, Some("v4.0.1"), true, false, None),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        if let Some(s) = supplied {
            fs::write(root.join("VERSION"), format!("{s}\n")).unwrap();
        }
        if let Some(v) = recorded {
            fs::create_dir(root.join(".projr")).unwrap();
            fs::write(
                root.join(".projr/BUILDLOG.md"),
                format!("## {v}: published\n"),
            )
            .unwrap();
        }
        fs::write(
            root.join("DESCRIPTION"),
            "Package: fixture\nVersion: 4.0.1\n",
        )
        .unwrap();
        fs::write(root.join("_projr.yml"),format!("settings: {{sync-description-version: {sync}}}\nbuild: {{git: false, scripts: []}}\ndev: {{hooks: {{pre: [observe.py]}}}}\n")).unwrap();
        fs::write(root.join("observe.py"),format!("from pathlib import Path\np=Path('VERSION')\nPath('observed').write_bytes(p.read_bytes() if p.exists() else b'absent')\nraise SystemExit({})\n",i32::from(fail))).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_proj"))
            .current_dir(&root)
            .args(["--non-interactive", "build-dev"])
            .env_remove(proj::PROJECT_ROOT_ENV)
            .env_remove(proj::RUN_CONTEXT_ENV)
            .env_remove("PROJR_PROFILE")
            .output()
            .unwrap();
        assert_eq!(
            out.status.success(),
            !fail,
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = expected.map(|v| format!("{v}\n"));
        assert_eq!(fs::read_to_string(root.join("VERSION")).ok(), text);
        assert_eq!(
            fs::read_to_string(root.join("observed")).unwrap(),
            text.as_deref().unwrap_or("absent")
        );
        let desc = fs::read_to_string(root.join("DESCRIPTION")).unwrap();
        assert_eq!(
            desc,
            if sync && expected == Some("v4.0.1-1") {
                "Package: fixture\nVersion: 4.0.1.1\n"
            } else {
                "Package: fixture\nVersion: 4.0.1\n"
            }
        );
    }
}
