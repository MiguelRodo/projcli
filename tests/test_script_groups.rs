use std::{fs, process::Command};
fn run(root: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_proj"))
        .args(["--non-interactive", "--project"])
        .arg(root)
        .args(args)
        .current_dir(root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .output()
        .unwrap()
}
fn fixture(selection: &str) -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("source with spaces/nested")).unwrap();
    fs::write(temp.path().join("_projr.yml"),format!(
        "directories:\n  scripts-l1: {{path: 'source with spaces'}}\n  cache: {{path: cache}}\nbuild:\n  git: false\n  scripts: {selection}\n")).unwrap();
    for name in ["a", "skip", "nested/b"] {
        fs::write(temp.path().join(format!("source with spaces/{name}.py")),format!(
            "from pathlib import Path\nPath('cache').mkdir(exist_ok=True)\nwith Path('cache/order').open('a') as f: f.write('{name}\\n')\n")).unwrap();
    }
    fs::write(
        temp.path().join("source with spaces/manual.html"),
        "hand-authored",
    )
    .unwrap();
    fs::write(temp.path().join("source with spaces/data.csv"), "data").unwrap();
    temp
}

fn preview_order(root: &std::path::Path, selection: &str, expected: &[&str]) {
    fs::write(root.join("_projr.yml"), format!(
        "directories: {{scripts: {{path: 'source with spaces'}}, cache: {{path: cache}}}}\nbuild:\n  git: false\n{selection}\n"
    )).unwrap();
    let output = run(root, &["build-dev"]);
    assert!(output.status.success(), "{selection} {output:?}");
    assert_eq!(
        fs::read_to_string(root.join("cache/order"))
            .unwrap_or_else(|error| panic!(
                "{selection}: missing cache/order ({error}), CLI {output:?}"
            ))
            .lines()
            .collect::<Vec<_>>(),
        expected,
        "{selection}"
    );
}

#[test]
fn each_include_sorts_full_slash_separated_names() {
    let temp = fixture("[]");
    for name in ["model", "model0", "model.Z", "model-prep"] {
        let dir = temp.path().join("source with spaces").join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("run.py"),
            format!("with open('cache/order', 'a') as f: f.write('{name}\\n')\n"),
        )
        .unwrap();
    }
    preview_order(
        temp.path(),
        "  steps: ['@scripts/skip.py', '@scripts/*/run.py']",
        &["skip", "model-prep", "model.Z", "model", "model0"],
    );
}

#[test]
fn directory_references_and_globs_keep_order_filter_assets_and_use_zero_depth_double_star() {
    for (selection, expected) in [
        ("[scripts-l1]", vec!["a", "nested/b", "skip"]),
        ("['@scripts-l1']", vec!["a", "nested/b", "skip"]),
        (
            "['source with spaces/*.py', '!@scripts-l1/skip.py']",
            vec!["a"],
        ),
        ("['@scripts-l1', '!@scripts-l1/nested']", vec!["a", "skip"]),
        ("['source with spaces/*.py']", vec!["a", "skip"]),
        (
            "['source with spaces/**/*.py','!source with spaces/skip*']",
            vec!["a", "nested/b"],
        ),
        (
            "['./source with spaces/**/*.py','!./source with spaces/skip*']",
            vec!["a", "nested/b"],
        ),
        (
            "['source with spaces/nested/b.py','source with spaces/**/*','!**/skip*']",
            vec!["nested/b", "a"],
        ),
        (
            "['source with spaces/**/*.py','!source with spaces/*.py']",
            vec!["nested/b"],
        ),
    ] {
        let temp = fixture(selection);
        let output = run(temp.path(), &["build-dev"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            fs::read_to_string(temp.path().join("cache/order"))
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            expected
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("Selected analysis scripts"));
        assert_eq!(
            fs::read_to_string(temp.path().join("source with spaces/manual.html")).unwrap(),
            "hand-authored"
        );
    }
}
#[test]
fn unmatched_or_unsafe_patterns_fail_before_creating_cache() {
    for selection in [
        "['source with spaces/**/*.R']",
        "['source with spaces/../*.py']",
        "[scripts-l1,'![[']",
        "['source with spaces/manual.html']",
    ] {
        let temp = fixture(selection);
        let output = run(temp.path(), &["build-dev"]);
        assert!(
            !output.status.success(),
            "selection unexpectedly passed: {selection}"
        );
        assert!(!temp.path().join("cache").exists());
    }
}
#[test]
fn script_defaults_preserve_sources_and_user_rules_and_only_rbuild_excludes_the_group() {
    let temp = fixture("[]");
    fs::write(
        temp.path().join("DESCRIPTION"),
        "Title: Generic project\nVersion: 1.2.3\n",
    )
    .unwrap();
    fs::write(temp.path().join(".gitignore"), "my-manual-rule\n").unwrap();
    let output = run(temp.path(), &["init", "directories"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let git = fs::read_to_string(temp.path().join(".gitignore")).unwrap();
    assert!(git.contains("my-manual-rule"));
    assert!(!git.contains("source with spaces"));
    let rbuild = fs::read_to_string(temp.path().join(".Rbuildignore")).unwrap();
    assert!(rbuild.contains("^source with spaces$"));
    assert!(!rbuild.contains("^R$"));
    let before = fs::read(temp.path().join(".Rbuildignore")).unwrap();
    assert!(run(temp.path(), &["init", "directories"]).status.success());
    assert_eq!(fs::read(temp.path().join(".Rbuildignore")).unwrap(), before);
}
#[cfg(unix)]
#[test]
fn discovered_symlink_is_rejected_without_following_it() {
    let temp = fixture("[scripts-l1]");
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(
        outside.path(),
        temp.path().join("source with spaces/linked"),
    )
    .unwrap();
    let output = run(temp.path(), &["build-dev"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("symbolic links"));
    assert!(!temp.path().join("cache").exists());
}

#[test]
fn literal_absolute_includes_and_excludes_are_symmetric_and_canonical() {
    let temp = fixture("[]");
    let file = temp
        .path()
        .join("source with spaces/a.py")
        .canonicalize()
        .unwrap();
    let selections = vec![
        file.to_str().unwrap().to_owned(),
        format!("!{}", file.display()),
    ];
    fs::write(temp.path().join("_projr.yml"),format!(
        "directories:\n  scripts-l1: {{path: 'source with spaces'}}\n  cache: {{path: cache}}\nbuild:\n  git: false\n  scripts: {}\n",serde_json::to_string(&selections).unwrap())).unwrap();
    let output = run(temp.path(), &["build-dev"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!temp.path().join("cache/order").exists());
}
#[test]
fn grouped_file_and_asset_ancestor_collisions_fail_before_start_hooks() {
    for group in ["x.html", "report_files"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("first")).unwrap();
        fs::create_dir_all(root.join("second")).unwrap();
        fs::write(
            root.join("first/report.qmd"),
            "---\nformat: html\noutput-file: x.html\n---\nFirst\n",
        )
        .unwrap();
        fs::write(
            root.join("second/other.qmd"),
            "---\nformat: html\n---\nSecond\n",
        )
        .unwrap();
        fs::write(
            root.join("hook.py"),
            "from pathlib import Path\nPath('hook-ran').write_text('unexpected')\n",
        )
        .unwrap();
        fs::write(root.join("_projr.yml"),format!(
            "directories:\n  cache: {{path: cache}}\n  docs: {{path: docs}}\n  scripts: {{path: first}}\n  scripts-{group}: {{path: second}}\nbuild:\n  git: false\n  scripts: [scripts, scripts-{group}]\ndev:\n  hooks:\n    pre: [hook.py]\n")).unwrap();
        let output = run(root, &["build-dev"]);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("collide"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!root.join("hook-ran").exists());
        assert!(!root.join("cache").exists());
    }
}

#[test]
fn default_script_ignores_keep_package_sources_but_explicit_policy_wins() {
    for directory in ["R", "man", "inst"] {
        for explicit in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            fs::write(
                temp.path().join("DESCRIPTION"),
                "Title: Package metadata\nVersion: 1.2.3\n",
            )
            .unwrap();
            #[cfg(unix)]
            if directory == "R" {
                fs::create_dir(temp.path().join("helpers")).unwrap();
                std::os::unix::fs::symlink("helpers", temp.path().join("R")).unwrap();
            }
            let policy = match (directory, explicit) {
                ("R", true) => ", ignore-rbuild: true",
                (_, true) => ", ignore: rbuild",
                (_, false) => "",
            };
            fs::write(temp.path().join("_projr.yml"),format!(
                "directories:\n  scripts: {{path: {directory}{policy}}}\nbuild:\n  git: false\n  scripts: []\n")).unwrap();
            let output = run(temp.path(), &["init", "directories"]);
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let ignore = fs::read_to_string(temp.path().join(".Rbuildignore")).unwrap();
            assert_eq!(ignore.contains(&format!("^{directory}$")), explicit);
            #[cfg(unix)]
            if directory == "R" {
                assert_eq!(ignore.contains("^helpers$"), explicit);
            }
        }
    }
}

#[test]
fn automatic_local_environment_ignore_does_not_create_an_rbuild_file_without_metadata() {
    for (description, existing) in [(false, false), (false, true), (true, false)] {
        let temp = fixture("[]");
        fs::write(
            temp.path().join("_environment.local"),
            "INIT_IGNORE_FIXTURE=1\n",
        )
        .unwrap();
        if description {
            fs::write(
                temp.path().join("DESCRIPTION"),
                "Title: Generic metadata\nVersion: 1.2.3\n",
            )
            .unwrap();
        }
        if existing {
            fs::write(temp.path().join(".Rbuildignore"), "manual-rule\n").unwrap();
        }
        let output = run(temp.path(), &["build"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            fs::read_to_string(temp.path().join(".gitignore"))
                .unwrap()
                .contains("/_environment.local")
        );
        assert_eq!(
            temp.path().join(".Rbuildignore").exists(),
            description || existing
        );
        if description || existing {
            let contents = fs::read_to_string(temp.path().join(".Rbuildignore")).unwrap();
            assert!(contents.contains(r"^_environment\.local$"));
            if existing {
                assert!(contents.contains("manual-rule"));
            }
        }
    }
}

#[test]
fn recursive_groups_never_execute_nested_project_metadata() {
    let temp = fixture("[scripts-l1]");
    for directory in [".git", "nested/.projr"] {
        let metadata = temp.path().join("source with spaces").join(directory);
        fs::create_dir_all(&metadata).unwrap();
        fs::write(
            metadata.join("must-not-run.py"),
            "raise RuntimeError('metadata must not execute')\n",
        )
        .unwrap();
    }
    #[cfg(windows)]
    for directory in ["upper/.GIT", "upper/.PrOjR"] {
        let metadata = temp.path().join("source with spaces").join(directory);
        fs::create_dir_all(&metadata).unwrap();
        fs::write(
            metadata.join("must-not-run.py"),
            "raise RuntimeError('metadata must not execute')\n",
        )
        .unwrap();
    }
    let output = run(temp.path(), &["build-dev"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("cache/order"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["a", "nested/b", "skip"]
    );
}

#[test]
fn direct_directory_and_glob_bases_cannot_enter_project_metadata() {
    for selection in [
        "['source with spaces/.git']",
        "['source with spaces/nested/.projr/*.py']",
        "['source with spaces/nested/.projr/**/*.py']",
    ] {
        let temp = fixture(selection);
        for directory in [".git", "nested/.projr"] {
            let metadata = temp.path().join("source with spaces").join(directory);
            fs::create_dir_all(&metadata).unwrap();
            fs::write(
                metadata.join("must-not-run.py"),
                "raise RuntimeError('metadata must not execute')\n",
            )
            .unwrap();
        }
        let output = run(temp.path(), &["build-dev"]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("project metadata"));
        assert!(!temp.path().join("cache").exists());
    }
}

#[cfg(windows)]
#[test]
fn metadata_directory_names_follow_windows_case_rules() {
    for selection in [
        "['source with spaces/.GIT']",
        "['source with spaces/.PrOjR/*.py']",
    ] {
        let temp = fixture(selection);
        for directory in [".git", ".projr"] {
            let metadata = temp.path().join("source with spaces").join(directory);
            fs::create_dir_all(&metadata).unwrap();
            fs::write(
                metadata.join("must-not-run.py"),
                "raise RuntimeError('metadata must not execute')\n",
            )
            .unwrap();
        }
        let output = run(temp.path(), &["build-dev"]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("project metadata"));
        assert!(!temp.path().join("cache").exists());
    }
}

#[test]
fn label_globs_keep_the_directory_literal_across_steps_and_hooks() {
    let temp = fixture("[]");
    let root = temp.path();
    fs::rename(root.join("source with spaces"), root.join("source [1]")).unwrap();
    fs::create_dir(root.join("source 1")).unwrap();
    fs::write(root.join("source 1/wrong.py"), "raise AssertionError").unwrap();
    fs::write(
        root.join("_projr.yml"),
        r#"
directories:
  scripts: {path: 'source [1]'}
  scripts-side: {path: 'source [1]/nested'}
  cache: {path: cache}
build:
  git: false
  steps: [{pipeline: normal}]
pipelines:
  normal:
    steps: ['@scripts/*.py', {exclude: '@scripts/sk*.py'}]
dev:
  hooks:
    pre: ['@scripts-side/*.py', '@scripts/skip.py', '!@scripts/sk*.py']
"#,
    )
    .unwrap();
    let output = run(root, &["build-dev"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(root.join("cache/order"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["nested/b", "a"]
    );
}

#[test]
fn bad_label_references_fail_before_even_the_first_hook() {
    for selection in [
        "scripts: ['!@scripts-missing/*.py']",
        "steps: ['source with spaces/*.py', {exclude: '@scripts/skip.py'}]",
        "steps: ['source with spaces/*.py', {exclude: '@scripts_l1/skip.py'}]",
        "steps: ['@scripts-l1/../outside.py']",
        "steps: ['@scripts-l1//outside.py']",
        "hooks: {pre: outside.py, post: ['@scripts-l1/[a].py']}",
        "hooks: {pre: outside.py, post: ['!@scripts-missing/*.py']}",
    ] {
        let temp = fixture("[]");
        let root = temp.path();
        fs::write(root.join("outside.py"), "open('ran', 'w').close()").unwrap();
        let hook = if selection.starts_with("hooks:") {
            ""
        } else {
            "hooks: {pre: outside.py}"
        };
        fs::write(root.join("_projr.yml"), format!(
            "directories:\n  scripts-l1: {{path: 'source with spaces'}}\n  cache: {{path: cache}}\nbuild:\n  git: false\ndev:\n  {hook}\n  {selection}\n"
        )).unwrap();
        let output = run(root, &["build-dev"]);
        assert!(!output.status.success(), "{selection} {output:?}");
        assert!(!root.join("ran").exists());
        assert!(!root.join("cache/order").exists());
    }
}

#[test]
fn excluding_a_directory_skips_hidden_scripts_but_keeps_siblings() {
    let temp = fixture("[]");
    let root = temp.path();
    fs::write(
        root.join("source with spaces/nested/.scratch.py"),
        "raise AssertionError('excluded scratch script')\n",
    )
    .unwrap();
    preview_order(
        root,
        "  steps: ['@scripts', '!@scripts/nested']",
        &["a", "skip"],
    );
}

#[test]
fn hook_patterns_keep_existing_brackets_literal_and_single_stars_shallow() {
    for (hooks, expected) in [
        ("['@scripts/check[1].py']", "a"),
        ("['@scripts/check*.py', '!@scripts/check[1].py']", "skip"),
        ("['@scripts/**/*.py', '!@scripts/*.py']", "nested/b"),
        ("['@scripts/*.py', '!./source with spaces/check1.py']", "a"),
        ("['source with spaces//./*.py', '!@scripts/check1.py']", "a"),
        ("['@scripts/*.py', '!./source with spaces//check1*']", "a"),
        ("['@scripts/check1.py', '!@scripts/check1.py/']", "skip"),
        #[cfg(windows)]
        (
            r"['@scripts/check1.py', '!.\source with spaces\check1.py\']",
            "skip",
        ),
        (
            "['@scripts/check1.py', '!./source with spaces/check1.py/']",
            "skip",
        ),
    ] {
        let temp = fixture("[]");
        let root = temp.path();
        let group = root.join("source with spaces");
        fs::rename(group.join("a.py"), group.join("check[1].py")).unwrap();
        fs::rename(group.join("skip.py"), group.join("check1.py")).unwrap();
        preview_order(
            root,
            &format!("  steps: []\ndev:\n  hooks: {{pre: {hooks}}}"),
            &[expected],
        );
    }
}

#[test]
fn discovery_skips_the_literal_hook_and_runs_its_neighbour_as_analysis() {
    let temp = fixture("[]");
    let root = temp.path();
    fs::rename(
        root.join("source with spaces/a.py"),
        root.join("check[1].py"),
    )
    .unwrap();
    fs::rename(
        root.join("source with spaces/skip.py"),
        root.join("check1.py"),
    )
    .unwrap();
    preview_order(root, "dev:\n  hooks: {pre: 'check[1].py'}", &["a", "skip"]);
}

#[test]
fn directory_only_hook_includes_cannot_run_regular_files() {
    for path in [
        "source with spaces/a.py/",
        "@scripts/a.py/",
        "@scripts/a.py/.",
    ] {
        let temp = fixture("[]");
        let root = temp.path();
        fs::write(root.join("_projr.yml"), format!(
            "directories: {{scripts: {{path: 'source with spaces'}}, cache: {{path: cache}}}}\nbuild: {{git: false, steps: [], hooks: {{pre: ['@scripts/skip.py', '{path}']}}}}\n"
        )).unwrap();
        let result = run(root, &["build"]);
        assert!(!result.status.success(), "{path}: {result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(path),
            "{result:?}"
        );
        assert!(!root.join("cache/order").exists());
    }
}

#[test]
fn hook_directory_exclusions_need_a_recursive_file_pattern() {
    for (exclude, expected) in [
        ("!@scripts/draft", vec!["a", "skip", "nested/b"]),
        ("!@scripts/draft/**/*.py", vec!["a"]),
    ] {
        let temp = fixture("[]");
        let group = temp.path().join("source with spaces");
        fs::create_dir(group.join("draft")).unwrap();
        fs::rename(group.join("skip.py"), group.join("draft/scratch.py")).unwrap();
        fs::rename(group.join("nested"), group.join("draft/nested")).unwrap();
        preview_order(
            temp.path(),
            &format!(
                "  steps: []\ndev:\n  hooks: {{pre: ['@scripts/a.py', '@scripts/draft/scratch.py', '@scripts/draft/nested/b.py', '{exclude}']}}"
            ),
            &expected,
        );
    }
}

#[test]
fn targeted_ignore_settings_preserve_each_unspecified_directory_default() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join(".Rbuildignore"), "^manual$\n").unwrap();
    fs::write(
        root.join("_projr.yml"),
        "directories:
  raw-a: {path: first, ignore-git: false, ignore-rbuild: ignore}
  raw-b: {path: second, ignore-git: ignore, ignore-rbuild: false}
  raw-c: {path: third, ignore-git: manual}
  raw-d: {path: fourth, ignore-rbuild: no-ignore}
  scripts: {path: analysis, ignore-git: true}
  scripts-alt: {path: other, ignore-rbuild: true}
  scripts-pkg: {path: R, ignore-git: true}
  data: {path: data, ignore-rbuild: true}
  output: {path: results, ignore: [Git], ignore-rbuild: manual}
",
    )
    .unwrap();
    let output = run(root, &["init", "directories"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let git = fs::read_to_string(root.join(".gitignore")).unwrap();
    let rbuild = fs::read_to_string(root.join(".Rbuildignore")).unwrap();
    for (path, git_rule, rbuild_rule) in [
        ("first", false, true),
        ("second", true, false),
        ("third", false, true),
        ("fourth", true, false),
        ("analysis", true, true),
        ("other", false, true),
        ("R", true, false),
        ("data", false, true),
        ("results", true, false),
    ] {
        assert_eq!(
            git.lines().any(|line| line == format!("{path}/**")),
            git_rule,
            "{path}"
        );
        assert_eq!(
            rbuild.lines().any(|line| line == format!("^{path}$")),
            rbuild_rule,
            "{path}"
        );
    }
}

#[test]
fn targeted_ignore_conflicts_and_invalid_values_stop_before_hooks_and_writes() {
    for (general, specific, valid) in [
        ("ignore", "ignore-git: false", false),
        ("false", "ignore-rbuild: ignore", false),
        ("true", "ignore-git: 'true'", false),
        ("false", "ignore-rbuild: Manual", false),
        ("true", "ignore-git: [git]", false),
        ("true", "ignore-rbuild: all", false),
        (
            "false",
            "ignore-git: manual, ignore-rbuild: no-ignore",
            true,
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("VERSION"), "v1.2.3\n").unwrap();
        fs::write(root.join("hook.py"), "open('hook-ran', 'w').close()\n").unwrap();
        fs::write(root.join("_projr.yml"), format!(
            "directories:\n  output: {{path: results, ignore: {general}}}\nbuild: {{git: false, scripts: [], hooks: {{pre: [hook.py]}}}}\n"
        )).unwrap();
        fs::write(
            root.join("_projr-local.yml"),
            format!("directories:\n  output: {{{specific}}}\n"),
        )
        .unwrap();
        let output = run(root, &["build", "--patch"]);
        assert_eq!(
            output.status.success(),
            valid,
            "{specific}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(root.join("hook-ran").exists(), valid, "{specific}");
        if !valid {
            assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2.3\n");
            for name in [".gitignore", ".Rbuildignore", "results"] {
                assert!(!root.join(name).exists(), "{specific}: created {name}");
            }
        }
    }
}
