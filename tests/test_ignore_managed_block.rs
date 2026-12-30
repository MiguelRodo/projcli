//! projr-compatible managed ignore blocks and starter defaults (projr 0.8.0).
use std::{fs, path::Path, process::Command};

const START: &str =
    "# Start of projr section: do not edit by hand (update with projr_ignore_auto())";
const END: &str = "# End of projr section";
/// Managed Git file rules, sorted as written to disk.
const FILE_RULES: &str = ".Renviron\n.env\n.env.local\n.httr-oauth\n/.projr/dev/\n/.projr/logs/**\n/.projr/manifests/.versions.lock\n/.projr/pending-publications/\n/.projr/source/**\n";
const GIT_STARTER: &str = ".vdoc.*\n.DS_Store\nThumbs.db\n.Rproj.user\n.Rhistory\n.RData\n\
.Ruserdata\n_projr-local.yml\n_environment.local\n";

fn run(root: &Path, args: &[&str]) -> std::process::Output {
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

fn init(root: &Path) -> std::process::Output {
    run(root, &["init", "directories"])
}

fn project(gitignore: Option<&str>) -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let config = "directories:\n  cache: {path: _tmp}\nbuild:\n  git: false\n";
    fs::write(temp.path().join("_projr.yml"), config).unwrap();
    if let Some(text) = gitignore {
        fs::write(temp.path().join(".gitignore"), text).unwrap();
    }
    temp
}

fn refresh(root: &Path) -> String {
    let output = init(root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    fs::read_to_string(root.join(".gitignore")).unwrap()
}

#[test]
fn fresh_gitignore_gets_starter_defaults_then_projr_block_and_is_stable() {
    let temp = project(None);
    let git = refresh(temp.path());
    assert_eq!(
        git,
        format!("{GIT_STARTER}{START}\n_tmp/**\n\n{FILE_RULES}{END}\n")
    );
    assert_eq!(refresh(temp.path()), git);
}

#[test]
fn existing_rules_stay_after_the_block_and_defaults_are_added_once() {
    let temp = project(Some("# my rules\n.DS_Store\n!.vdoc.keep\n"));
    let git = refresh(temp.path());
    let lines: Vec<_> = git.lines().collect();
    assert_eq!(lines.iter().filter(|line| **line == ".DS_Store").count(), 1);
    assert!(git.ends_with(&format!("{END}\n# my rules\n.DS_Store\n!.vdoc.keep\n")));
    assert!(git.starts_with(".vdoc.*\nThumbs.db\n"));
    // Seeding happens once: a removed default is not restored, and manual
    // rules on both sides of the block survive later refreshes.
    let edited = git.replace(".Rhistory\n", "my-scratch/\n") + "late-rule\n";
    fs::write(temp.path().join(".gitignore"), &edited).unwrap();
    assert_eq!(refresh(temp.path()), edited);
}

#[test]
fn projr_written_gitignore_is_refreshed_in_place_as_a_single_block() {
    let before = format!("{GIT_STARTER}# Start of projr section: kept note\n");
    let after = format!("{END}\n# my own\n!keep.txt\n");
    let projr = format!("{before}/_raw_data/**\n\n/.projr/logs/**\n{after}");
    let temp = project(Some(&projr));
    let git = refresh(temp.path());
    assert_eq!(git, format!("{before}_tmp/**\n\n{FILE_RULES}{after}"));
    let starts = git
        .lines()
        .filter(|line| line.starts_with("# Start of projr section"));
    assert_eq!(starts.count(), 1);
    assert_eq!(refresh(temp.path()), git);
}

#[test]
fn refresh_preserves_manual_bytes_and_skips_unchanged_files() {
    let prefix = "\u{feff}# local rules  \r\n.vdoc.*\n# Start of projr section: keep this\r\n";
    let suffix = "# End of projr section\t\n!.vdoc.keep\r\n.vdoc.*";
    let original = format!("{prefix}obsolete\n{suffix}");
    let temp = project(Some(&original));
    let root = temp.path();
    fs::write(root.join("DESCRIPTION"), "Package: study\nVersion: 0.1.0\n").unwrap();
    fs::write(root.join(".Rbuildignore"), &original).unwrap();

    refresh(root);
    for (name, rules) in [
        (".gitignore", "_tmp/**\r\n"),
        (".Rbuildignore", "^_tmp$\r\n^_tmp/$\r\n"),
    ] {
        let path = root.join(name);
        let updated = fs::read_to_string(&path).unwrap();
        assert!(
            updated.starts_with(&format!("{prefix}{rules}")),
            "{updated:?}"
        );
        assert!(updated.ends_with(suffix), "{updated:?}");
        assert!(!updated.contains("obsolete"));
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000))
            .unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        refresh(root);
        assert_eq!(fs::read_to_string(&path).unwrap(), updated);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    }
}

#[test]
fn refresh_recognizes_a_start_marker_immediately_after_the_bom() {
    let temp = project(Some(&format!("\u{feff}{START}\r\nold\r\n{END}")));
    let rules = FILE_RULES.replace('\n', "\r\n");
    assert_eq!(
        refresh(temp.path()),
        format!("\u{feff}{START}\r\n_tmp/**\r\n\r\n{rules}{END}")
    );
}

#[test]
fn refresh_keeps_matching_rule_endings_when_only_the_middle_changes() {
    let before = format!("{START}\r\n_tmp/**\n");
    let after = format!("\n{FILE_RULES}{END}\r\n");
    let temp = project(Some(&format!("{before}obsolete\r\n{after}")));
    let expected = format!("{before}{after}");
    assert_eq!(refresh(temp.path()), expected);
    assert_eq!(refresh(temp.path()), expected);
}

#[cfg(unix)]
#[test]
fn refresh_refuses_line_breaks_in_generated_directory_rules() {
    let original = "# local rules  \r\nscratch/";
    for (path, ignore) in [
        (r"tmp\rdata", "all"),
        (r"tmp\ndata", "all"),
        (r"tmp\ndata", "rbuild"),
    ] {
        let temp = project(Some(original));
        let root = temp.path();
        fs::write(root.join(".Rbuildignore"), original).unwrap();
        let config = format!(
            "directories:\n  cache: {{path: \"{path}\", ignore: {ignore}}}\nbuild:\n  git: false\n"
        );
        fs::write(root.join("_projr.yml"), config).unwrap();
        let output = init(root);
        assert!(!output.status.success(), "{path}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("line break"));
        for file in [".gitignore", ".Rbuildignore"] {
            assert_eq!(fs::read(root.join(file)).unwrap(), original.as_bytes());
        }
    }
}

#[test]
fn refresh_keeps_rbuildignore_separator_after_cr_terminated_rules() {
    let temp = project(None);
    let root = temp.path();
    let path = root.join(".Rbuildignore");
    for (before, expected) in [
        ("\rold\r\n\n", "\r^_tmp$\r^_tmp/$\r\n\n"),
        ("\n^_tmp$\n^_tmp/$\rold\n", "\n^_tmp$\n^_tmp/$\r\r\n"),
        ("\n^_tmp$\n^_tmp/$\rold\n\n", "\n^_tmp$\n^_tmp/$\r\n\n"),
    ] {
        fs::write(&path, format!("{START}{before}{END}")).unwrap();
        for _ in 0..2 {
            refresh(root);
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                format!("{START}{expected}{END}")
            );
        }
    }
}

#[test]
fn refresh_refuses_bare_cr_gitignore_without_rewriting() {
    for original in ["# local rules\rscratch/\r", "# local rules\nscratch/\r"] {
        let temp = project(Some(original));
        let output = init(temp.path());
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("LF or CRLF"));
        assert_eq!(
            fs::read(temp.path().join(".gitignore")).unwrap(),
            original.as_bytes()
        );
    }
}

#[test]
fn refresh_keeps_bare_cr_in_rbuildignore() {
    let temp = project(None);
    let root = temp.path();
    fs::write(root.join("DESCRIPTION"), "Package: study\nVersion: 0.1.0\n").unwrap();
    let path = root.join(".Rbuildignore");
    fs::write(&path, format!("{START}\rold\r{END}\r")).unwrap();
    refresh(root);
    let updated = fs::read_to_string(path).unwrap();
    assert!(updated.starts_with(&format!("{START}\r^_tmp$\r")));
    assert!(!updated.contains('\n'));
}

#[test]
fn manual_remove_keeps_one_bare_cr_rbuildignore_block_across_refreshes() {
    let temp = project(None);
    let root = temp.path();
    fs::write(root.join("DESCRIPTION"), "Package: study\nVersion: 0.1.0\n").unwrap();
    let path = root.join(".Rbuildignore");
    fs::write(&path, "^custom$\r").unwrap();
    refresh(root);
    let seeded = fs::read_to_string(&path).unwrap();
    assert!(seeded.contains(&format!("{START}\r")));
    assert!(seeded.ends_with(&format!("{END}\r^custom$\r")));

    let output = run(root, &["ignore", "remove", "--type", "rbuild", "notes.txt"]);
    assert!(output.status.success(), "{output:?}");
    refresh(root);
    let rules = fs::read_to_string(path).unwrap();
    assert_eq!(rules.matches(START).count(), 1);
    assert_eq!(rules.matches(END).count(), 1);
    let (_, manual) = rules.split_once(END).unwrap();
    assert!(manual.contains("^custom$"));
    assert!(manual.contains(r"^!notes\.txt$"));
}

#[test]
fn manual_add_finds_the_first_marker_after_a_bom_with_bare_cr() {
    let temp = project(None);
    let root = temp.path();
    fs::write(root.join("DESCRIPTION"), "Package: study\n").unwrap();
    let path = root.join(".Rbuildignore");
    fs::write(&path, format!("\u{feff}{START}\r{END}\r")).unwrap();
    let output = run(root, &["ignore", "add", "--type", "rbuild", "notes.txt"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        format!("\u{feff}^notes\\.txt$\n\n{START}\n{END}\n")
    );
}

#[test]
fn manual_commands_reject_invalid_paths_before_changing_either_file() {
    use proj::ignore::{IgnoreType, add_manual_ignores, remove_manual_ignores};

    let temp = project(Some("scratch/\n"));
    let canonical = temp.path().canonicalize().unwrap();
    let root = camino::Utf8Path::from_path(&canonical).unwrap();
    fs::write(root.join("DESCRIPTION"), "Package: study\n").unwrap();
    fs::write(root.join(".Rbuildignore"), "^custom$\n").unwrap();
    for invalid in ["a\0b", "a\rb", "a\n"] {
        let paths = ["notes.txt".to_owned(), invalid.to_owned()];
        assert!(add_manual_ignores(root, &paths, true, IgnoreType::All).is_err());
        assert!(remove_manual_ignores(root, &paths, IgnoreType::All).is_err());
        assert_eq!(fs::read(root.join(".gitignore")).unwrap(), b"scratch/\n");
        assert_eq!(fs::read(root.join(".Rbuildignore")).unwrap(), b"^custom$\n");
    }
}

#[test]
fn refresh_refuses_nul_in_generated_rules_before_changing_either_file() {
    use proj::yml::{IgnoreConfig, ProjConfig, ResolvedDir};

    let temp = project(Some("scratch/\r\n"));
    let canonical = temp.path().canonicalize().unwrap();
    let root = camino::Utf8Path::from_path(&canonical).unwrap();
    fs::write(root.join(".Rbuildignore"), "^custom$\n").unwrap();
    let mut config = ProjConfig::default()
        .validate_and_resolve(root, false)
        .unwrap();
    config.directories.insert(
        "raw".into(),
        ResolvedDir {
            path: root.join("tmp\0data"),
            ignore: IgnoreConfig::Single("all".into()),
            safe: None,
            hash: None,
        },
    );

    let error = proj::ignore::update_ignores_for(root, &config).unwrap_err();
    assert!(error.to_string().contains("NUL"), "{error}");
    assert_eq!(fs::read(root.join(".gitignore")).unwrap(), b"scratch/\r\n");
    assert_eq!(fs::read(root.join(".Rbuildignore")).unwrap(), b"^custom$\n");
}

#[test]
fn refresh_refuses_nul_bytes_before_rewriting() {
    let original = "private\0\n";
    let temp = project(Some(original));
    let output = init(temp.path());
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("NUL byte"));
    assert_eq!(
        fs::read_to_string(temp.path().join(".gitignore")).unwrap(),
        original
    );
}

#[test]
fn malformed_markers_fail_without_rewriting_and_lookalike_comments_are_rules() {
    for text in [
        format!("{START}\n{START}\n{END}\n"),
        format!("{END}\nrule\n{START}\n"),
        format!("rule\n{END}\n"),
        format!("{START}  \nrule\n"),
    ] {
        let temp = project(Some(&text));
        assert!(!init(temp.path()).status.success(), "{text}");
        assert_eq!(
            fs::read_to_string(temp.path().join(".gitignore")).unwrap(),
            text
        );
    }
    let comments = "# Start of projr section example\n# End of projr section example\n";
    let temp = project(Some(comments));
    let git = refresh(temp.path());
    assert!(git.ends_with(&format!("{END}\n{comments}")));
    assert_eq!(git.matches(START).count(), 1);
}

#[test]
fn package_rbuildignore_gets_projr_starter_regexes_once() {
    let temp = project(None);
    fs::write(
        temp.path().join("DESCRIPTION"),
        "Package: study\nVersion: 0.1.0\n",
    )
    .unwrap();
    fs::write(temp.path().join(".Rbuildignore"), "^custom$\n").unwrap();
    assert!(init(temp.path()).status.success());
    let rbuild = fs::read_to_string(temp.path().join(".Rbuildignore")).unwrap();
    let starter = "(^|/)\\.vdoc\\.\n(^|/)(\\.DS_Store|Thumbs\\.db)$\n^.*\\.Rproj$\n\
^\\.Rproj\\.user$\n^_projr-local\\.yml$\n";
    assert!(rbuild.starts_with(&format!("{starter}{START}\n^_tmp$\n^_tmp/$\n\n")));
    for pattern in [
        r"^\.Renviron$",
        r"^\.env$",
        r"^\.env\.local$",
        r"^\.httr-oauth$",
    ] {
        assert!(rbuild.lines().any(|line| line == pattern), "{pattern}");
    }
    assert!(rbuild.ends_with(&format!("{END}\n^custom$\n")));
    assert!(init(temp.path()).status.success());
    assert_eq!(
        fs::read_to_string(temp.path().join(".Rbuildignore")).unwrap(),
        rbuild
    );
}

fn git(root: &Path, args: &[&str]) -> std::io::Result<std::process::ExitStatus> {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    command
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("empty-git-config"))
        .env("XDG_CONFIG_HOME", root)
        .env("GIT_ALLOW_PROTOCOL", "file")
        .status()
}

#[test]
fn git_ignores_projr_local_configuration() {
    let temp = project(None);
    refresh(temp.path());
    assert_git_ignores(
        temp.path(),
        &["_projr-local.yml", "nested/.vdoc.session", "_tmp/x"],
    );
}

#[test]
fn targeted_ignore_normalizes_current_directory_components_for_git_and_rbuild() {
    let temp = project(None);
    let root = temp.path();
    fs::write(root.join(".Rbuildignore"), "").unwrap();
    fs::write(
        root.join("_projr.yml"),
        "directories:
  raw-data: {path: ./inputs, ignore-git: true, ignore-rbuild: true}
  raw-extra: {path: nested/./files, ignore-git: ignore, ignore-rbuild: ignore}
  raw-literal: {path: './.inputs[1]', ignore-git: true, ignore-rbuild: true}
",
    )
    .unwrap();
    let git = refresh(root);
    assert_git_ignores(root, &["inputs/sample.csv", "nested/files/sample.csv"]);
    let rbuild = fs::read_to_string(root.join(".Rbuildignore")).unwrap();
    assert!(git.lines().any(|line| line == r".inputs\[1\]/**"), "{git}");
    assert!(
        rbuild.lines().any(|line| line == r"^\.inputs\[1\]$"),
        "{rbuild}"
    );
    for path in ["inputs", "nested/files"] {
        assert!(
            git.lines().any(|rule| rule == format!("{path}/**")),
            "{git}"
        );
        for rule in [format!("^{path}$"), format!("^{path}/$")] {
            assert!(rbuild.lines().any(|line| line == rule), "{rbuild}");
        }
    }
}

#[test]
fn targeted_ignore_resolves_parent_components_for_git_and_rbuild() {
    let temp = project(None);
    let root = temp.path();
    fs::create_dir(root.join("work")).unwrap();
    fs::write(root.join(".Rbuildignore"), "").unwrap();
    fs::write(
        root.join("_projr.yml"),
        "directories:
  raw-data: {path: work/../inputs, ignore-git: true, ignore-rbuild: true}
",
    )
    .unwrap();
    let git = refresh(root);
    assert_git_ignores(root, &["inputs/sample.csv"]);
    assert!(git.lines().any(|line| line == "inputs/**"), "{git}");
    let rbuild = fs::read_to_string(root.join(".Rbuildignore")).unwrap();
    for rule in ["^inputs$", "^inputs/$"] {
        assert!(rbuild.lines().any(|line| line == rule), "{rbuild}");
    }
}

#[cfg(unix)]
#[test]
fn targeted_ignore_resolves_checkout_alias_but_skips_external_directories() {
    let temp = tempfile::tempdir().unwrap();
    let real = temp.path().join("real");
    let root = real.join("study");
    fs::create_dir_all(&root).unwrap();
    let alias = temp.path().join("linked");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    fs::create_dir_all(real.join("external/inputs")).unwrap();
    fs::write(real.join("external/inputs/sample.csv"), "sample").unwrap();
    std::os::unix::fs::symlink("../external", root.join("outside")).unwrap();
    std::os::unix::fs::symlink("../external", root.join("sibling")).unwrap();
    fs::create_dir(root.join("real")).unwrap();
    std::os::unix::fs::symlink("real", root.join("linked")).unwrap();
    fs::write(root.join(".Rbuildignore"), "").unwrap();
    fs::write(
        root.join("_projr.yml"),
        format!(
            "directories:
  raw-data: {{path: {}, ignore-git: true, ignore-rbuild: true}}
  raw-extra: {{path: {}, ignore-git: true, ignore-rbuild: true}}
  raw-linked: {{path: linked/inputs, ignore-git: true, ignore-rbuild: true}}
  raw-outside: {{path: sibling/inputs, ignore-git: true, ignore-rbuild: true}}
  raw-absolute: {{path: {}, ignore-git: true, ignore-rbuild: true}}
",
            serde_json::to_string(&alias.join("study/inputs")).unwrap(),
            serde_json::to_string(&alias.join("external")).unwrap(),
            serde_json::to_string(&alias.join("study/outside/inputs")).unwrap(),
        ),
    )
    .unwrap();
    let git = refresh(&root);
    let rbuild = fs::read_to_string(root.join(".Rbuildignore")).unwrap();
    assert!(!git.contains("external") && !rbuild.contains("external"));
    assert!(
        !git.contains("outside") && !git.contains("sibling"),
        "{git}"
    );
    assert!(git.lines().any(|rule| rule == "inputs/**"), "{git}");
    fs::write(root.join("real/inputs/sample.csv"), "sample").unwrap();
    assert_git_ignores(&root, &["inputs/sample.csv", "real/inputs/sample.csv"]);
    assert!(git.lines().any(|rule| rule == "real/inputs/**"), "{git}");
    for rule in [
        "^inputs$",
        "^inputs/$",
        "^real/inputs$",
        "^real/inputs/$",
        "^linked/inputs$",
        "^linked/inputs/$",
        "^sibling/inputs$",
        "^sibling/inputs/$",
        "^outside/inputs$",
        "^outside/inputs/$",
    ] {
        assert!(rbuild.lines().any(|line| line == rule), "{rbuild}");
    }
}

#[cfg(unix)]
#[test]
fn targeted_ignore_rejects_trailing_line_breaks_before_either_write() {
    for (path, git, rbuild) in [(r"inputs\n", true, false), (r"inputs\r", false, true)] {
        let temp = project(Some("scratch/\n"));
        let root = temp.path();
        fs::write(root.join(".Rbuildignore"), "^scratch$\r\n").unwrap();
        fs::write(
            root.join("_projr.yml"),
            format!(
                "directories:\n  raw-data: {{path: \"{path}\", ignore-git: {git}, ignore-rbuild: {rbuild}}}\n"
            ),
        )
        .unwrap();
        let output = init(root);
        assert!(!output.status.success(), "{path}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("line break"));
        assert_eq!(fs::read(root.join(".gitignore")).unwrap(), b"scratch/\n");
        assert_eq!(
            fs::read(root.join(".Rbuildignore")).unwrap(),
            b"^scratch$\r\n"
        );
    }
}

fn assert_git_ignores(root: &Path, paths: &[&str]) {
    let Ok(status) = git(root, &["init", "--quiet"]) else {
        return; // Git is optional for this check.
    };
    assert!(status.success());
    for ignored in paths {
        let status = git(root, &["check-ignore", "--quiet", ignored]).unwrap();
        assert!(status.success(), "{ignored}");
    }
}

#[test]
fn directory_ignore_scalars_control_both_files_and_keep_legacy_defaults() {
    let temp = project(None);
    let root = temp.path();
    fs::write(root.join("DESCRIPTION"), "Package: study\nVersion: 0.1.0\n").unwrap();
    fs::write(
        root.join("_projr.yml"),
        "directories:
  scripts-a: {path: first, ignore: true}
  raw-b: {path: second, ignore: false}
  scripts-c: {path: third, ignore: ignore}
  raw-d: {path: fourth, ignore: no-ignore}
  raw-e: {path: fifth, ignore: manual}
  raw-f: {path: sixth, ignore: []}
  raw-g: {path: seventh, ignore: [Git]}
  raw-h: {path: eighth, ignore: RBUILD}
  output: {path: results}
  scripts: {path: analysis}
  data: {path: data}
",
    )
    .unwrap();
    let git = refresh(root);
    let rbuild = fs::read_to_string(root.join(".Rbuildignore")).unwrap();
    for (path, git_rule, rbuild_rule) in [
        ("first", true, true),
        ("second", false, false),
        ("third", true, true),
        ("fourth", false, false),
        ("fifth", false, false),
        ("sixth", false, false),
        ("seventh", true, false),
        ("eighth", false, true),
        ("results", true, true),
        ("analysis", false, true),
        ("data", false, false),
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
fn remove_help_distinguishes_r_exclusions_from_git_exceptions() {
    let output = Command::new(env!("CARGO_BIN_EXE_proj"))
        .args(["ignore", "remove", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("--type git"), "{help}");
    assert!(help.contains("! is literal"), "{help}");
}

#[test]
fn remove_reports_literal_r_exclusions_and_preserves_git_response() {
    let git_message = "Successfully removed paths from ignores";
    for target in ["git", "rbuild", "all"] {
        let temp = project(None);
        let root = temp.path();
        fs::write(root.join("DESCRIPTION"), "Package: example\n").unwrap();
        let ignore = root.join(".Rbuildignore");
        fs::write(&ignore, "^notes\\.txt$\n").unwrap();
        let mut args = vec!["ignore", "remove", "notes.txt"];
        if target != "all" {
            args.extend(["--type", target]);
        }
        let output = run(root, &args);
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let rules = fs::read_to_string(ignore).unwrap();
        if target == "git" {
            assert_eq!(stdout.trim(), git_message);
            assert_eq!(rules, "^notes\\.txt$\n");
        } else {
            assert!(rules.lines().any(|line| line == r"^notes\.txt$"));
            assert!(rules.lines().any(|line| line == r"^!notes\.txt$"));
            assert!(stdout.contains(".Rbuildignore"), "{target}: {stdout}");
            assert!(stdout.contains("! is literal"), "{target}: {stdout}");
            assert!(!stdout.contains(git_message), "{target}: {stdout}");
        }
    }
}

#[test]
fn manual_add_preserves_hard_linked_gitignore_backup() {
    let temp = project(None);
    let root = temp.path();
    let original = refresh(root);
    let path = root.join(".gitignore");
    let backup = root.join(".gitignore.bak");
    fs::hard_link(&path, &backup).unwrap();

    let output = run(root, &["ignore", "add", "--type", "git", ".env"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(backup).unwrap(), original.as_bytes());
    let edited = fs::read_to_string(path).unwrap();
    let (manual, _) = edited.split_once(START).unwrap();
    assert!(manual.lines().any(|line| line == ".env"), "{edited}");
}

#[test]
fn manual_remove_keeps_git_exceptions_below_a_new_block() {
    let original = "\u{feff}!_tmp/keep.txt\n";
    let temp = project(Some(original));
    let root = temp.path();
    assert!(git(root, &["init", "--quiet"]).unwrap().success());
    let args = [
        "ignore",
        "remove",
        "--type",
        "git",
        "_tmp/keep.txt",
        "other.txt",
    ];
    let output = run(root, &args);
    assert!(output.status.success(), "{output:?}");
    let refreshed = refresh(root);
    for (path, expected) in [("_tmp/keep.txt", 1), ("other.txt", 1), ("_tmp/drop.txt", 0)] {
        let status = git(root, &["check-ignore", "--quiet", path]).unwrap();
        assert_eq!(status.code(), Some(expected), "{path}");
    }
    assert!(refreshed.starts_with(original), "{refreshed}");
    assert!(
        refreshed.ends_with(&format!("{END}\n!_tmp/keep.txt\n!other.txt\n")),
        "{refreshed}"
    );
    let output = run(root, &args);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read(root.join(".gitignore")).unwrap(),
        refreshed.as_bytes()
    );
}

#[test]
fn manual_add_survives_refresh_when_the_same_rule_was_managed() {
    let temp = project(None);
    let root = temp.path();
    fs::write(root.join("DESCRIPTION"), "Package: study\nVersion: 0.1.0\n").unwrap();
    let path = root.join(".Rbuildignore");
    let rule = r"^notes\.txt$";
    fs::write(&path, format!(" \r{START}\r{rule}\r{END}\r")).unwrap();
    for _ in 0..2 {
        let output = run(root, &["ignore", "add", "--type", "rbuild", "notes.txt"]);
        assert!(output.status.success(), "{output:?}");
        assert!(fs::read(&path).unwrap().starts_with(b" \n"));
    }
    refresh(root);
    let updated = fs::read_to_string(path).unwrap();
    let (manual, managed) = updated.split_once(START).unwrap();
    assert!(manual.starts_with(" \n"), "{updated:?}");
    assert_eq!(manual.matches(rule).count(), 1, "{updated}");
    assert!(!managed.contains(rule), "{updated}");
}

#[test]
fn manual_remove_preserves_one_space_r_exclusion_when_creating_block() {
    let temp = project(None);
    let root = temp.path();
    fs::write(root.join("DESCRIPTION"), "Package: study\nVersion: 0.1.0\n").unwrap();
    let path = root.join(".Rbuildignore");
    fs::write(&path, " \r").unwrap();
    let output = run(root, &["ignore", "remove", "--type", "rbuild", "notes.txt"]);
    assert!(output.status.success(), "{output:?}");
    let edited = fs::read_to_string(&path).unwrap();
    assert!(edited.starts_with(&format!(" \n\n{START}\n")), "{edited:?}");
    refresh(root);
    assert!(fs::read(path).unwrap().starts_with(b" \n"));
}

#[test]
fn manual_edits_refuse_incomplete_and_duplicate_rbuild_markers() {
    let temp = project(None);
    let root = temp.path();
    fs::write(root.join("DESCRIPTION"), "Package: study\nVersion: 0.1.0\n").unwrap();
    let path = root.join(".Rbuildignore");
    for original in [
        format!("{START}\r^custom$\r"),
        format!("{END}\n"),
        format!("{START}\n{END}\n{START}\n{END}\n"),
    ] {
        for action in ["remove", "add"] {
            fs::write(&path, &original).unwrap();
            let output = run(root, &["ignore", action, "--type", "rbuild", "notes.txt"]);
            assert!(!output.status.success(), "{action} accepted {original:?}");
            assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
        }
    }
}

#[test]
fn manual_add_cannot_duplicate_a_git_marker() {
    let original = format!("{START}\n{END}\n");
    let temp = project(Some(&original));
    for marker in [START, END] {
        let output = run(temp.path(), &["ignore", "add", "--type", "git", marker]);
        assert!(!output.status.success(), "{marker}");
        assert_eq!(
            fs::read(temp.path().join(".gitignore")).unwrap(),
            original.as_bytes()
        );
    }
}
