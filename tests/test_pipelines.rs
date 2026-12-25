//! projr named pipelines run through the CLI: selection, placement relative to
//! inline entries, decision D4 for development builds and early failure.
use std::{fs, path::Path, process::Command};

fn build(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_proj"))
        .args(["--non-interactive", "--project"])
        .arg(root)
        .args(args)
        .current_dir(root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .env_remove("PROJR_CLEAR_OUTPUT")
        .output()
        .unwrap()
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

const PIPELINES: &str = "directories:\n  output: {path: released}\npipelines:\n  p:\n    steps: [own.py]\n    hooks: {pre: [p-hook.py]}\n  q:\n    steps: [other.py]\n    hooks: {post: [q-hook.py]}\n";

#[test]
fn development_builds_inherit_pipeline_scripts_but_only_explicit_selection_runs_its_hooks() {
    let config = format!(
        "{PIPELINES}build:\n  git: false\n  steps: [{{pipeline: p}}, inline.py]\n  hooks: {{pre: [b-hook.py]}}\ndev:\n  hooks: {{pre: [d-hook.py]}}\n"
    );

    let (_temporary, root) = project(&config);
    let output = build(&root, &["build-dev"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(order(&root), ["d-hook", "own", "inline"]);

    let (_temporary, root) = project(&config);
    let output = build(&root, &["build-dev", "--pipeline", "p,q"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(order(&root), ["d-hook", "p-hook", "own", "other", "q-hook"]);
}

#[test]
fn legacy_cli_selection_still_accepts_false_and_inline_script_overrides() {
    let config = "build: {scripts: [inline.py]}\ndev: {scripts: [own.py], hooks: {pre: d-hook.py}}\npipelines: {p: {hooks: {pre: p-hook.py}}}";

    let (_temporary, root) = project(config);
    let output = build(
        &root,
        &["build-dev", "--pipeline", "false", "--scripts", "arg.py"],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(order(&root), ["d-hook", "arg"]);

    // A hook-only pipeline can still accompany an inline script override.
    let (_temporary, root) = project(config);
    let output = build(
        &root,
        &["build-dev", "--pipeline", "p", "--scripts", "arg.py"],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(order(&root), ["d-hook", "p-hook", "arg"]);
}

#[test]
fn production_builds_record_inline_and_pipeline_entries_in_step_order() {
    let config = format!(
        "{PIPELINES}build:\n  git: false\n  steps: [inline.py, {{pipeline: [q, p]}}]\n  hooks: {{pre: [b-hook.py, p-hook.py]}}\n"
    );
    let (_temporary, root) = project(&config);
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
        assert_eq!(
            record["pipelines"],
            serde_json::json!({
                "names": ["q", "p"],
                "omitted_names": 0,
                "scripts_placement": "steps",
                "hooks_placement": "inline_first"
            })
        );
    }
}

#[test]
fn unmatched_pipeline_selection_fails_before_any_hook_or_script() {
    for (config, args) in [
        (
            format!("{PIPELINES}build:\n  git: false\n  steps: [{{pipeline: missing*}}]\n"),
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
fn obsolete_yaml_pipeline_keys_fail_before_hooks() {
    // Keep steps absent so the mixed-syntax check cannot mask an accepted legacy key.
    for (production, preview, body) in [
        ("pipeline: p", "", ""),
        ("", "pipeline: p", ""),
        ("pipeline: false", "", ""),
        ("", "pipeline: false", ""),
        ("", "", "scripts: [own.py]"),
        ("pipeline: null", "", ""),
        ("", "", "scripts: null"),
    ] {
        let config = format!(
            "pipelines: {{p: {{{body}}}}}
build:
  git: false
  hooks: {{pre: b-hook.py}}
  {production}
dev:
  hooks: {{pre: d-hook.py}}
  {preview}
"
        );
        assert_rejected_before_hooks(&config);
    }
}

#[test]
fn a_retired_profile_selector_is_inspectable_but_a_cli_override_cannot_bypass_it() {
    let (_temp, root) = project("build: {git: false, hooks: {pre: b-hook.py}}");
    fs::write(root.join("_projr-old.yml"), "dev: {pipeline: false}").unwrap();
    assert!(
        build(&root, &["yml", "get", "--profile", "old"])
            .status
            .success()
    );
    assert!(build(&root, &["yml", "get", "--check"]).status.success());
    let output = build(&root, &["build", "--profile", "old", "--steps", "[]"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("dev.pipeline is obsolete"));
    assert!(order(&root).is_empty());
}

#[test]
fn checked_steps_allow_pipeline_references_and_cli_selection() {
    let (_temp, root) = project(STEPS);
    for args in [
        ["yml", "get", "--check"],
        ["build-dev", "--pipeline", "model-b"],
    ] {
        let output = build(&root, &args);
        assert!(output.status.success(), "{output:?}");
    }
    assert_eq!(
        order(&root),
        ["d-hook", "p-hook", "q-hook", "own", "d-hook"]
    );
}

#[test]
fn titled_hooks_fail_before_the_first_hook() {
    for config in [
        "build: {git: false, hooks: {pre: b-hook.py, notify: {path: own.py}}}",
        "dev: {hooks: {pre: d-hook.py, post: [{title: notify, path: own.py}]}}",
        "build: {git: false, hooks: {pre: b-hook.py}}\npipelines: {p: {hooks: {post: {notify: own.py}}}}",
    ] {
        assert_rejected_before_hooks(config);
    }
}

fn assert_rejected_before_hooks(config: &str) {
    let (_temp, root) = project(config);
    for args in [&["build"][..], &["build-dev"], &["yml", "get", "--check"]] {
        let output = build(&root, args);
        assert!(
            !root.join("order.txt").exists(),
            "{config} {args:?} ran {:?}",
            order(&root)
        );
        assert!(!output.status.success(), "{config} {args:?} {output:?}");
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
            "build.pipeline is obsolete",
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

const STEPS: &str = r#"directories: {output: {path: released}}
pipelines:
  model-b: {steps: [own.py, other.py, '!other.py'], hooks: {pre: [p-hook.py, q-hook.py]}}
  model-a: {steps: [other.py, inline.py], hooks: {both: p-hook.py}}
build:
  git: false
  steps: ['in*.py', arg.py, {pipeline: ['model-*', model-b]}, '*line.py', arg.py, other.py, {exclude: other.py}]
  hooks: {both: b-hook.py}
dev:
  hooks: {pre: [d-hook.py], both: d-hook.py, post: [d-hook.py]}
"#;

#[test]
fn ordered_steps_keep_separate_matches_and_explicit_repeats() {
    for (args, expected) in [
        (
            "build",
            vec![
                "b-hook", "p-hook", "q-hook", "inline", "arg", "own", "other", "inline", "arg",
                "b-hook", "p-hook",
            ],
        ),
        (
            "build-dev",
            vec![
                "d-hook", "inline", "arg", "own", "other", "inline", "arg", "d-hook",
            ],
        ),
    ] {
        let (_temp, root) = project(STEPS);
        fs::write(
            root.join("unselected.py"),
            "raise Exception('unexpected discovery')",
        )
        .unwrap();
        let output = build(&root, &[args]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(order(&root), expected);
    }
}

#[test]
fn dev_steps_replace_the_whole_list_even_when_empty() {
    for (steps, expected) in [
        ("[]", vec!["d-hook", "d-hook"]),
        (
            "['!arg.py', {pipeline: model-b}, {pipeline: model-b}]",
            vec!["d-hook", "p-hook", "q-hook", "own", "d-hook"],
        ),
        (
            "['in*.py', inline.py, inline.py]",
            vec!["d-hook", "inline", "inline", "d-hook"],
        ),
        (
            "[inline.py, 'in*.py', inline.py]",
            vec!["d-hook", "inline", "inline", "d-hook"],
        ),
    ] {
        let (_temp, root) = project(&format!("{STEPS}  steps: {steps}\n"));
        let output = build(&root, &["build-dev"]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(order(&root), expected);
    }
}

#[test]
fn invalid_steps_fail_before_hooks() {
    for setting in [
        "scripts: []",
        "pipeline: model-a",
        "steps: [{pipeline: unknown}]",
        "steps: [{pipeline: false}]",
        "steps: [{parallel: [own.py]}]",
        "steps: [{pipeline: model-b}, '!bad[']",
        "steps: [{pipeline: model-a, exclude: inline.py}]",
    ] {
        let (_temp, root) = project(&format!("{STEPS}  {setting}\n"));
        let output = build(&root, &["build-dev"]);
        assert!(!output.status.success(), "{setting}: {output:?}");
        assert!(order(&root).is_empty(), "{setting}");
    }
    let (_temp, root) = project(&STEPS.replace("[other.py, inline.py]", "[{pipeline: model-b}]"));
    let output = build(&root, &["build-dev"]);
    assert!(!output.status.success());
    assert!(order(&root).is_empty());
}

#[test]
fn steps_reject_legacy_overrides_and_preserve_profile_empty_lists() {
    let (_temp, root) = project(STEPS);
    for args in [
        ["build", "--pipeline", "false"],
        ["build-dev", "--scripts", "arg.py"],
    ] {
        let output = build(&root, &args);
        assert!(!output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("Cannot combine YAML steps"));
        assert!(order(&root).is_empty());
    }
    fs::create_dir_all(root.join(".projr/config")).unwrap();
    fs::write(root.join(".projr/config/empty.yml"), "build: {steps: []}\n").unwrap();
    let output = build(&root, &["build-dev", "--profile", "empty"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(order(&root), ["d-hook", "d-hook"]);
}

#[test]
fn ordered_hook_exclusions_cannot_hide_an_active_hook_from_startup() {
    for (hooks, allowed) in [
        ("pre: [p-hook.py, q-hook.py, '!q-hook.py']", true),
        ("pre: [p-hook.py], post: ['!p-hook.py']", false),
    ] {
        let (_temp, root) = project(&format!(
            "directories: {{output: {{path: released}}}}\nbuild: {{git: false, steps: [own.py], hooks: {{{hooks}}}}}\n"
        ));
        let output = build(&root, &["build"]);
        assert_eq!(output.status.success(), allowed, "{output:?}");
        if allowed {
            assert_eq!(order(&root), ["p-hook", "own"]);
        } else {
            assert!(String::from_utf8_lossy(&output.stderr).contains("hides an active hook"));
            assert!(order(&root).is_empty());
        }
    }
}

#[test]
fn empty_hook_exclusion_fails_before_the_first_hook() {
    for post in ["'!'", "['!']"] {
        let (_temp, root) = project(&format!(
            "build: {{git: false, steps: [], hooks: {{pre: p-hook.py, post: {post}}}}}\n"
        ));
        let result = build(&root, &["build"]);
        assert!(!result.status.success(), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("Empty hook exclusion"),
            "{result:?}"
        );
        assert!(order(&root).is_empty());
    }
}

#[test]
fn one_off_steps_replace_the_sequence_and_select_only_their_hooks() {
    for (args, expected) in [
        (vec!["build", "--steps", "[]"], vec!["b-hook", "b-hook"]),
        (
            vec!["build-dev", "--pipeline", "model-*,model-b"],
            vec![
                "d-hook", "p-hook", "q-hook", "own", "other", "inline", "d-hook", "p-hook",
            ],
        ),
        (
            vec![
                "build",
                "--steps",
                r#"["arg.py", "other.py", {"pipeline": "model-b"}, "arg.py", {"pipeline": "model-b"}, "inline.py", "!other.py", {"exclude":"inline.py"}]"#,
            ],
            vec!["b-hook", "p-hook", "q-hook", "arg", "own", "arg", "b-hook"],
        ),
    ] {
        let (_temp, root) = project(&format!("{STEPS}  steps: [arg.py]\n"));
        let output = build(&root, &args);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(order(&root), expected);
    }
    let (_temp, root) = project(&format!(
        "{PIPELINES}build: {{git: false, steps: [inline.py, {{pipeline: q}}]}}\n"
    ));
    let output = build(&root, &["build-dev", "--steps", r#"[{"pipeline":"p"}]"#]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(order(&root), ["p-hook", "own"]);
}

#[test]
fn invalid_one_off_steps_never_start_hooks() {
    let (_temp, root) = project(STEPS);
    for args in [
        vec!["build", "--steps=[]", "--pipeline=model-a"],
        vec!["build-dev", "--scripts", "--steps=[]"],
        vec!["build", "--steps", r#""inline.py""#],
        vec!["build", "--steps", "[null]"],
        vec![
            "build",
            "--steps",
            r#"[{"pipeline":"absent","pipeline":"model-b"}]"#,
        ],
        vec!["build", "--steps", r#"[{"pipeline":"absent"}]"#],
        vec![
            "build",
            "--steps",
            r#"[{"pipeline":"model-a","exclude":"inline.py"}]"#,
        ],
        vec!["build-dev", "--steps", r#"["!bad["]"#],
        vec![
            "build-dev",
            "--steps",
            r#"["own.py",{"exclude":"@scripts-missing/own.py"}]"#,
        ],
    ] {
        let output = build(&root, &args);
        assert!(!output.status.success(), "{args:?}");
        assert!(order(&root).is_empty(), "{args:?}");
    }
}

#[test]
fn preview_only_steps_cannot_hide_a_production_hook_from_output_protection() {
    for phase in ["pre", "both"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("_projr.yml"), format!(
            "directories: {{output: {{path: released}}}}\ndev: {{steps: []}}\nbuild: {{git: false, clear-output: pre, hooks: {{{phase}: released/start.py, post: '!released/start.py'}}}}\n"
        )).unwrap();
        fs::write(root.join("analysis.py"), "pass\n").unwrap();
        fs::create_dir(root.join("released")).unwrap();
        let hook = root.join("released/start.py");
        let original = "with open('order.txt', 'a') as f: f.write('start')\n";
        fs::write(&hook, original).unwrap();
        let result = build(root, &["build"]);
        assert!(
            !result.status.success()
                && order(root).is_empty()
                && fs::read_to_string(&hook).as_deref().ok() == Some(original),
            "{phase}: {result:?}, calls {:?}, hook exists {}",
            order(root),
            hook.exists()
        );
    }
}

#[test]
fn ordered_production_rechecks_each_hook_before_launch() {
    let (_temp, root) = project(
        "directories: {output: {path: released}}\nbuild: {git: false, steps: [], hooks: {pre: [p-hook.py, q-hook.py]}}\n",
    );
    fs::write(
        root.join("p-hook.py"),
        "from pathlib import Path\nPath('q-hook.py').unlink()\n",
    )
    .unwrap();
    let result = build(&root, &["build"]);
    assert!(!result.status.success(), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("Selected hook must be a regular file"),
        "{result:?}"
    );
    assert!(order(&root).is_empty());
}

#[test]
fn legacy_production_still_resolves_post_hooks_after_analysis() {
    let (_temp, root) = project(
        "directories: {output: {path: released}}\nbuild: {git: false, scripts: [own.py], hooks: {post: ['p-*.py']}}\n",
    );
    fs::write(
        root.join("own.py"),
        "from pathlib import Path\nPath('p-late.py').write_bytes(Path('q-hook.py').read_bytes())\n",
    )
    .unwrap();
    let result = build(&root, &["build"]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(order(&root), ["p-hook", "q-hook"]);
}
