//! projr named pipelines run through the CLI: selection, placement relative to
//! inline entries, decision D4 for development builds and early failure.
use std::{fs, path::Path, process::Command};

fn build(root: &Path, args: &[&str]) -> std::process::Output {
    build_command(root, args).output().unwrap()
}

fn build_command(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proj"));
    command
        .args(["--non-interactive", "--project"])
        .arg(root)
        .args(args)
        .current_dir(root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .env_remove("PROJR_CLEAR_OUTPUT");
    command
}

/// A project whose scripts and hooks each append their name to `order.txt`.
fn project(config: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("project");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("_projr.yml"), config).unwrap();
    for name in [
        "inline", "own", "other", "arg", "b-hook", "d-hook", "p-hook", "q-hook",
    ] {
        fs::write(
            root.join(format!("{name}.py")),
            format!("with open('order.txt', 'a') as f:\n    f.write('{name}\\n')\n"),
        )
        .unwrap();
    }
    (temporary, root)
}

fn order(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("order.txt"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

const PIPELINES: &str = "directories:\n  output: {path: released}\npipelines:\n  p:\n    scripts: [own.py]\n    hooks: {pre: [p-hook.py]}\n  q:\n    scripts: [other.py]\n    hooks: {post: [q-hook.py]}\n";

#[test]
fn development_builds_inherit_pipeline_scripts_but_only_explicit_selection_runs_its_hooks() {
    let config = format!(
        "{PIPELINES}build:\n  git: false\n  pipeline: p\n  scripts: [inline.py]\n  hooks: {{pre: [b-hook.py]}}\ndev:\n  hooks: {{pre: [d-hook.py]}}\n"
    );

    // build.scripts follows pipeline, so the pipeline's scripts run first.
    let (_temporary, root) = project(&config);
    let output = build(&root, &["build-dev"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(order(&root), ["d-hook", "own", "inline"]);

    let (_temporary, root) = project(&config);
    let output = build(&root, &["build-dev", "--pipeline", "p,q"]);
    assert!(output.status.success(), "{output:?}");
    // dev sets no pipeline, so placement comes from the build block, where hooks
    // follow pipeline: pipeline hooks run before dev.hooks (projr).
    assert_eq!(
        order(&root),
        ["p-hook", "d-hook", "own", "other", "inline", "q-hook"]
    );

    let (_temporary, root) = project(&config);
    let output = build(
        &root,
        &["build-dev", "--pipeline", "false", "--scripts", "arg.py"],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(order(&root), ["d-hook", "arg"]);

    // --scripts takes the place of the inline scripts and keeps their position.
    let (_temporary, root) = project(&config);
    let output = build(&root, &["build-dev", "--scripts", "arg.py"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(order(&root), ["d-hook", "own", "arg"]);
}

#[test]
fn production_builds_combine_inline_and_pipeline_entries_in_key_order() {
    let config = format!(
        "{PIPELINES}build:\n  git: false\n  scripts: [inline.py]\n  hooks: {{pre: [b-hook.py, p-hook.py, hooks/../p-hook.py]}}\n  pipeline: [q, p]\n"
    );
    let (_temporary, root) = project(&config);
    fs::create_dir(root.join("hooks")).unwrap();
    let output = build(&root, &["build", "--patch"]);
    assert!(output.status.success(), "{output:?}");
    // Inline entries precede pipeline; a repeated hook runs once, first.
    assert_eq!(
        order(&root),
        ["b-hook", "p-hook", "inline", "other", "own", "q-hook"]
    );
    let records: Vec<serde_json::Value> = fs::read_dir(root.join(".projr/attempts"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| serde_json::from_slice(&fs::read(path).unwrap()).unwrap())
        .collect();
    assert!(!records.is_empty());
    for record in records {
        let selected = record["startup_provenance"]["selected_sources"]
            .as_array()
            .unwrap();
        assert_eq!(selected.len(), 6); // Three scripts and three distinct hooks.
        assert_eq!(
            record["pipelines"],
            serde_json::json!({
                "names": ["q", "p"],
                "omitted_names": 0,
                "scripts_placement": "inline_first",
                "hooks_placement": "inline_first"
            })
        );
    }
}

#[test]
fn hook_groups_exclude_locally_and_run_each_path_once_per_phase() {
    for pipeline in ["", "  pipeline: [p, q]\n"] {
        let config = format!(
            "pipelines:
  p:
    scripts: [own.py]
    hooks: {{pre: [p-hook.py], both: [q-hook.py]}}
  q:
    scripts: [other.py]
    hooks: {{pre: ['!p-hook.py'], post: ['!q-hook.py']}}
build:
  git: false
{pipeline}  scripts: [inline.py]
  hooks: {{pre: [b-hook.py, d-hook.py], post: [b-hook.py], both: [hooks/../b-hook.py, '[bd]-hook.py']}}
"
        );
        let (_temporary, root) = project(&config);
        fs::create_dir(root.join("hooks")).unwrap();
        let output = build(&root, &["build", "--patch"]);
        assert!(output.status.success(), "{output:?}");
        if pipeline.is_empty() {
            assert_eq!(
                order(&root),
                ["b-hook", "d-hook", "inline", "b-hook", "d-hook"]
            );
        } else {
            assert_eq!(
                order(&root),
                [
                    "p-hook", "q-hook", "b-hook", "d-hook", "own", "other", "inline", "q-hook",
                    "b-hook", "d-hook"
                ]
            );
        }
    }
}

#[test]
fn canonical_hook_paths_keep_the_project_root_literal() {
    for name in ["plain", "project [1]"] {
        let (_temporary, original) = project("");
        let root = original.with_file_name(name);
        fs::rename(original, &root).unwrap();
        let hook = root.join("own.py").canonicalize().unwrap();
        let glob = hook.with_file_name("o?n.py");
        let invalid = hook.with_file_name("[[");
        let parent = root.parent().unwrap().display();
        let sep = std::path::MAIN_SEPARATOR;
        let dotted = format!("{parent}{sep}.{sep}{name}{sep}own.py");
        let repeated = format!("{parent}{sep}{sep}{name}{sep}o?n.py");
        #[cfg(windows)]
        let slashes = hook
            .to_str()
            .unwrap()
            .replace(r"\\?\UNC\", r"\\")
            .trim_start_matches(r"\\?\")
            .replace('\\', "/");
        for (include, exclude, valid) in [
            (Path::new("own.py"), hook.as_path(), true),
            (Path::new("own.py"), glob.as_path(), true),
            (Path::new("own.py"), Path::new(&dotted), true),
            (Path::new("own.py"), Path::new(&repeated), true),
            (Path::new(&dotted), Path::new("own.py"), true),
            (Path::new(&repeated), Path::new("own.py"), true),
            (&hook, Path::new("own.py"), true),
            (&glob, Path::new("o?n.py"), true),
            #[cfg(windows)]
            (Path::new("own.py"), Path::new(&slashes), true),
            (Path::new("own.py"), &invalid, false),
        ] {
            let pre = format!("'{}', '!{}'", include.display(), exclude.display());
            fs::write(
                root.join("_projr.yml"),
                format!("build:\n  git: false\n  scripts: []\n  hooks: {{pre: [{pre}]}}\n"),
            )
            .unwrap();
            let output = build(&root, &["build", "--patch"]);
            assert_eq!(output.status.success(), valid, "{pre}: {output:?}");
            if !valid {
                assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .contains("Invalid script/hook exclusion")
                );
            }
            assert!(!root.join("order.txt").exists(), "{pre}");
        }
        let pre = format!("own.py, '!{dotted}{sep}.', '!{repeated}{sep}'");
        fs::write(
            root.join("_projr.yml"),
            format!("build:\n  git: false\n  scripts: []\n  hooks: {{pre: [{pre}]}}\n"),
        )
        .unwrap();
        let output = build(&root, &["build", "--patch"]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(order(&root), ["own"], "{pre}");
    }
}

#[test]
fn hook_exclusions_apply_to_every_spelling_of_the_same_file_in_one_list() {
    for (pre, expected) in [
        (
            "'[bd]-hook.py', hooks/../b-hook.py, '!b-hook.py'",
            &["d-hook"][..],
        ),
        ("'[bd]-hook.py', '!hooks/../b-hook.py'", &["d-hook"]),
        ("'[bd]-hook.py', '!hooks/../[b]-hook.py'", &["d-hook"]),
        ("'[bd]-hook.py', '!./b-hook.py'", &["d-hook"]),
        (
            "'[bd]-hook.py', '!missing/../[b]-hook.py', '!hooks/../[d]-hook.py/'",
            &["b-hook", "d-hook"],
        ),
        (
            "'[bd]-hook.py', hooks/../b-hook.py, '!hooks/*'",
            &["d-hook"],
        ),
        ("'hooks/../[bd]-hook.py', '![b]-hook.py'", &["d-hook"]),
        (
            "'[bd]-hook.py', '!missing/../b-hook.py', '!d-hook.py/'",
            &["b-hook", "d-hook"],
        ),
    ] {
        let (_temporary, root) = project(&format!(
            "build:\n  git: false\n  scripts: []\n  hooks: {{pre: [{pre}]}}\n"
        ));
        fs::create_dir(root.join("hooks")).unwrap();
        let output = build(&root, &["build", "--patch"]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(order(&root), expected, "{pre}");
    }
}

#[cfg(unix)]
#[test]
fn hook_exclusions_remove_links_without_hiding_their_targets() {
    for (pre, allowed) in [
        ("'hooks/*.py', '!hooks/old.py', '!hooks/outside.py'", true),
        (
            "hooks/run.py, hooks/alias/run.py, '!hooks/alias/../hooks/[r]un.py'",
            true,
        ),
        (
            "hooks/run.py, hooks/alias/../hooks/run.py, '!hooks/alias/[r]un.py'",
            true,
        ),
        (
            "hooks/run.py, hooks/alias/run.py, '!hooks/second/../hooks/[r]un.py'",
            false,
        ),
        (
            "hooks/run.py, hooks/alias/alias/run.py, '!hooks/alias/../hooks/alias/[r]un.py'",
            true,
        ),
        (
            "hooks/run.py, hooks/alias/alias/run.py, '!hooks/alias/../hooks/[r]un.py'",
            false,
        ),
        (
            "hooks/run.py, hooks/alias/run.py, '!hooks/alias/../missing/[r]un.py'",
            false,
        ),
        (
            "hooks/run.py, hooks/alias/run.py, '!hooks/alias/nested/../[r]un.py'",
            true,
        ),
        (
            "hooks/run.py, hooks/alias/run.py, '!hooks/second/nested/../[r]un.py'",
            false,
        ),
        (
            "hooks/run.py, hooks/alias/run.py, '!hooks/alias/run.py'",
            true,
        ),
        (
            "hooks/run.py, hooks/alias/nested/../run.py, '!hooks/alias/run.py'",
            true,
        ),
        (
            "hooks/run.py, hooks/alias/run.py, '!hooks/alias/nested/../run.py'",
            true,
        ),
        (
            "hooks/run.py, hooks/alias/nested/../run.py, '!hooks/alias/[r]un.py'",
            true,
        ),
        (
            "hooks/run.py, hooks/alias/nested/../second/nested/../run.py, '!hooks/alias/second/run.py'",
            true,
        ),
        (
            "hooks/run.py, hooks/alias/second/run.py, '!hooks/second/alias/run.py'",
            false,
        ),
        (
            "hooks/run.py, hooks/alias/nested/../run.py, '!hooks/second/run.py'",
            false,
        ),
        (
            "hooks/run.py, hooks/alias/run.py, '!hooks/alias/missing/../run.py', '!hooks/alias/run.py/'",
            false,
        ),
        (
            "hooks/run.py, hooks/alias/../hooks/run.py, '!hooks/[r]un.py'",
            false,
        ),
        ("hooks/run.py, hooks/alias/run.py, '!hooks/a*py'", true),
        ("hooks/run.py, hooks/alias/run.py", false),
        ("hooks/run.py, hooks/old.py", false),
        ("hooks/run.py, hooks/old.py, '!hooks/run.py'", false),
    ] {
        let (temporary, root) = project(&format!(
            "build:\n  git: false\n  scripts: []\n  hooks: {{pre: [{pre}]}}\n"
        ));
        let hooks = root.join("hooks");
        fs::create_dir(&hooks).unwrap();
        fs::copy(root.join("own.py"), hooks.join("run.py")).unwrap();
        let outside = temporary.path().join("outside.py");
        fs::copy(root.join("other.py"), &outside).unwrap();
        std::os::unix::fs::symlink(outside, hooks.join("outside.py")).unwrap();
        std::os::unix::fs::symlink("run.py", hooks.join("old.py")).unwrap();
        fs::create_dir(hooks.join("nested")).unwrap();
        std::os::unix::fs::symlink(".", hooks.join("alias")).unwrap();
        std::os::unix::fs::symlink(".", hooks.join("second")).unwrap();
        let output = build(&root, &["build", "--patch"]);
        assert_eq!(output.status.success(), allowed, "{pre}: {output:?}");
        if allowed {
            assert_eq!(order(&root), ["own"]);
        } else {
            assert!(String::from_utf8_lossy(&output.stderr).contains("symlink"));
            assert!(order(&root).is_empty());
        }
    }
}

#[cfg(unix)]
#[test]
fn recursive_hook_exclusions_do_not_follow_directory_cycles() {
    use std::time::{Duration, Instant};

    let (_temporary, root) = project(
        "build:\n  git: false\n  scripts: []\n  hooks: {pre: [hooks/run.py, hooks/skip.py, hooks/alias/run.py, '!hooks/alias/../hooks/**/run.py', '!hooks/nested/../**/skip.py']}\n",
    );
    let hooks = root.join("hooks");
    fs::create_dir_all(hooks.join("nested")).unwrap();
    fs::copy(root.join("own.py"), hooks.join("run.py")).unwrap();
    fs::copy(root.join("other.py"), hooks.join("skip.py")).unwrap();
    for link in ["alias", "second"] {
        std::os::unix::fs::symlink(".", hooks.join(link)).unwrap();
    }
    let mut child = build_command(&root, &["build", "--patch"]).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("hook exclusion stalled on linked directories");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(child.wait().unwrap().success());
    assert_eq!(order(&root), ["own"]);
}

#[test]
fn hook_exclusions_reject_parent_steps_after_wildcards_before_execution() {
    let (_temporary, root) =
        project("build:\n  git: false\n  scripts: []\n  hooks: {pre: [own.py, '!*/../own.py']}\n");
    let output = build(&root, &["build", "--patch"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("after a wildcard"));
    assert!(order(&root).is_empty());
}

#[cfg(unix)]
#[test]
fn inactive_hook_link_target_stays_out_of_automatic_analysis() {
    let (_temporary, root) =
        project("build:\n  git: false\ndev:\n  hooks: {pre: [hooks/link.py]}\n");
    fs::create_dir(root.join("hooks")).unwrap();
    std::os::unix::fs::symlink("../own.py", root.join("hooks/link.py")).unwrap();
    let output = build(&root, &["build", "--patch"]);
    assert!(output.status.success(), "{output:?}");
    let ran = order(&root);
    assert!(ran.iter().any(|name| name == "inline"));
    assert!(!ran.iter().any(|name| name == "own"));
}

#[test]
fn hook_literal_exclusions_follow_native_case_resolution() {
    let (_temporary, root) = project(
        "build:\n  git: false\n  scripts: []\n  hooks: {pre: [hooks/run.py, '!hooks/RUN.py']}\n",
    );
    let hooks = root.join("hooks");
    fs::create_dir(&hooks).unwrap();
    let lower = hooks.join("run.py");
    let upper = hooks.join("RUN.py");
    fs::copy(root.join("own.py"), &lower).unwrap();
    if !upper.exists() {
        fs::copy(root.join("other.py"), &upper).unwrap();
    }
    let same = lower.canonicalize().unwrap() == upper.canonicalize().unwrap();
    let output = build(&root, &["build", "--patch"]);
    assert!(output.status.success(), "{output:?}");
    if same {
        assert!(order(&root).is_empty());
        #[cfg(windows)]
        if let Err(error) = std::os::windows::fs::symlink_file("run.py", hooks.join("old.py")) {
            if error.raw_os_error() == Some(1314) {
                return; // Creating symbolic links requires a privilege on some Windows hosts.
            }
            panic!("{error}");
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("run.py", hooks.join("old.py")).unwrap();
        fs::write(root.join("_projr.yml"),
            "build:\n  git: false\n  scripts: []\n  hooks: {pre: ['hooks/*.py', '!hooks/OLD.py']}\n",
        ).unwrap();
        let output = build(&root, &["build", "--patch"]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(order(&root), ["own"]);
    } else {
        assert_eq!(order(&root), ["own"]);
    }
}

#[test]
fn unmatched_pipeline_selection_fails_before_any_hook_or_script() {
    for (config, args) in [
        (
            format!("{PIPELINES}build:\n  git: false\n  pipeline: missing*\n"),
            vec!["build-dev"],
        ),
        (
            format!("{PIPELINES}build:\n  git: false\n  hooks: {{pre: [b-hook.py]}}\n"),
            vec!["build", "--pipeline", "p,zzz"],
        ),
    ] {
        let (_temporary, root) = project(&config);
        let output = build(&root, &args);
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}: {diagnostic}");
        assert!(
            diagnostic.contains("matches no pipeline defined under pipelines"),
            "{diagnostic}"
        );
        assert!(order(&root).is_empty(), "{args:?}");
        assert!(!root.join("released").exists(), "{args:?}");
        assert!(!root.join("VERSION").exists(), "{args:?}");
    }
}

#[test]
fn invalid_pipeline_definitions_are_rejected() {
    for (pipelines, message) in [
        ("pipelines:\n  'a,b': {}\n", "cannot contain ':' or ','"),
        ("pipelines:\n  a: {render: true}\n", "unknown field"),
        ("pipelines: [a]\n", "pipelines must be a YAML mapping"),
        (
            "pipelines: {}\nbuild:\n  pipeline: true\n",
            "or false for none",
        ),
    ] {
        let (_temporary, root) = project(pipelines);
        let output = build(&root, &["build-dev"]);
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{pipelines}");
        assert!(diagnostic.contains(message), "{pipelines}: {diagnostic}");
        assert!(order(&root).is_empty());
    }
}
