//! Engine order with fake renderers (projr 0.9 `R/engines.R`): a project renders
//! at its last selected document, other documents render standalone, and an
//! automatic project build runs top-level scripts after the project.
#![cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{fs, path::Path, process::Command};

// One fake for quarto and Rscript. Each run appends one line to order.log.
const FAKE: &str = r#"#!/usr/bin/env python3
import os, sys, re, json
from pathlib import Path
root = Path(os.environ['PROJ_PROJECT_ROOT'])
args = sys.argv[1:]
name = Path(sys.argv[0]).name
if '--version' in args:
    print('fixture 1.0')
    raise SystemExit(0)
def log(line):
    with open(root / 'order.log', 'a') as out:
        out.write(line + '\n')
def setting(file, key):
    for line in (root / file).read_text().splitlines():
        if line.strip().startswith(key + ':'):
            return line.split(':', 1)[1].strip().strip('"').strip("'")
def listed(file, key):
    text = (root / file).read_text()
    found = re.search(r'^ *' + key + r': *\n((?: *- [^\n]+\n)+)', text, re.M)
    return ','.join(re.findall(r'^ *- (.+)$', found[1], re.M)) if found else ''
def detail(line):
    with open(root / 'args.log', 'a') as out:
        out.write(line + '\n')
if name == 'quarto' and args[:1] == ['render']:
    params = Path(args[args.index('--execute-params') + 1]).read_text().strip() if '--execute-params' in args else ''
    detail('quarto quiet=' + str('--quiet' in args) + ' params=' + params.replace('\n', ';'))
if name == 'quarto':
    if args[:1] == ['inspect']:
        if Path(args[1]).is_dir():
            listed_inputs = listed('_quarto.yml', 'render').split(',')
            inputs = [root / p for p in listed_inputs] if listed_inputs != [''] else sorted(root.glob('*.qmd'))
            print(json.dumps({'config': {'project': {'type': 'default'}}, 'files': {'input': list(map(str, inputs)), 'config': [str(root / '_quarto.yml')]}}))
        else:
            print('{"formats":{"html":{"pandoc":{"embed-resources":false}}}}')
        raise SystemExit(0)
    assert args[:1] == ['render'], args
    if len(args) > 1 and not args[1].startswith('--'):
        source = Path(args[1])
        log('qmd:' + source.name)
        source.with_suffix('.html').write_text('standalone ' + source.name)
        raise SystemExit(0)
    out = args[args.index('--output-dir') + 1] if '--output-dir' in args else None
    staging = Path(setting('_quarto.yml', 'output-dir'))
    log('project:' + listed('_quarto.yml', 'render') + ' profile=' + os.environ.get('QUARTO_PROFILE', '')
        + ' outdir=' + ('staging' if out == str(staging) else str(out)))
    staging.mkdir(parents=True, exist_ok=True)
    (staging / 'index.html').write_text('project')
    raise SystemExit(0)
if args[:1] == ['-e']:
    if 'render_site' in args[1]:
        detail('bookdown ' + args[1])
        staging = Path(setting('_bookdown.yml', 'output_dir'))
        log('bookdown:' + listed('_bookdown.yml', 'rmd_files'))
        staging.mkdir(parents=True, exist_ok=True)
        (staging / 'index.html').write_text('book')
    elif 'rmarkdown::render(' in args[1]:
        source = Path(args[2])
        detail('rmd ' + args[7] + ' params=' + (Path(args[8]).read_text().strip().replace('\n', ';') if args[8] != 'none' else ''))
        log('rmd:' + source.name)
        (source.parent / args[5]).write_text('standalone ' + source.name)
    raise SystemExit(0)
log('r:' + Path(args[0]).name)
"#;

fn project(config: &str, files: &[&str]) -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(root.join("VERSION"), "v1.2.3\n").unwrap();
    fs::write(
        root.join("_projr.yml"),
        format!(
            "directories:\n  cache:\n    path: _tmp\n  docs:\n    path: docs\nconfig:\n  git:\n    use_proj_cred_helper: false\nbuild:\n  git: false\n  restrictions:\n    not_behind: false\n{config}"
        ),
    )
    .unwrap();
    for file in files {
        let path = root.join(file);
        let content = match path.extension().and_then(|ext| ext.to_str()) {
            Some("qmd") => "---\nformat: pdf\n---\nText\n",
            Some("Rmd") => "---\noutput: html_document\n---\nText\n",
            _ => "",
        };
        fs::write(path, content).unwrap();
    }
    fs::create_dir(root.join("bin")).unwrap();
    for name in ["quarto", "Rscript"] {
        let path = root.join("bin").join(name);
        fs::write(&path, FAKE).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    (temp, root)
}

fn build(root: &Path, quarto_profile: Option<&str>) -> std::process::Output {
    build_with(root, quarto_profile, &[])
}

fn build_with(root: &Path, quarto_profile: Option<&str>, extra: &[&str]) -> std::process::Output {
    let mut paths = vec![root.join("bin")];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let mut command = Command::new(env!("CARGO_BIN_EXE_proj"));
    command
        .args(["build", "--patch", "--non-interactive"])
        .args(extra)
        .arg("--project")
        .arg(root)
        .current_dir(root)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove("PROJR_PROFILE")
        .env_remove("QUARTO_PROFILE")
        .env_remove("PROJR_CLEAR_OUTPUT");
    if let Some(profile) = quarto_profile {
        command.env("QUARTO_PROFILE", profile);
    }
    command.output().unwrap()
}

fn succeeded(output: &std::process::Output) {
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn order(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("order.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn targeted_ignore_matches_generated_reports_after_resolving_parent_components() {
    let (_temp, root) = project("", &[]);
    fs::create_dir(root.join("work")).unwrap();
    for group in ["l1", "l2"] {
        let unit = root.join("source").join(group).join("unit");
        fs::create_dir_all(&unit).unwrap();
        fs::write(unit.join("report.qmd"), "---\nformat: html\n---\nText\n").unwrap();
    }
    fs::write(
        root.join("_projr.yml"),
        "directories:
  scripts-l1: {path: work/../source/l1, ignore-rbuild: false}
  scripts-l2: {path: source/l2, ignore-git: false}
  cache: {path: _tmp}
  docs: {path: docs}
build: {git: false, scripts: [scripts-l1, scripts-l2]}
",
    )
    .unwrap();
    succeeded(&build(&root, None));
    let git = fs::read_to_string(root.join(".gitignore")).unwrap();
    assert!(
        git.lines()
            .any(|rule| rule == "/source/l1/unit/report.html"),
        "{git}"
    );
    assert!(!git.contains("source/l2"), "{git}");
}

#[test]
fn quarto_project_renders_at_its_last_document_beside_standalone_rmarkdown() {
    let (_temp, root) = project(
        "  scripts: [a.R, index.qmd, b.R, about.qmd, appendix.Rmd, c.R]\n",
        &[
            "a.R",
            "b.R",
            "c.R",
            "index.qmd",
            "about.qmd",
            "appendix.Rmd",
        ],
    );
    let quarto = "project:\n  type: default\n";
    fs::write(root.join("_quarto.yml"), quarto).unwrap();
    let output = build(&root, None);
    succeeded(&output);
    assert_eq!(
        order(&root),
        [
            "r:a.R",
            "r:b.R",
            "project:index.qmd,about.qmd profile= outdir=None",
            "rmd:appendix.Rmd",
            "r:c.R",
        ]
    );
    assert_eq!(
        fs::read_to_string(root.join("docs/index.html")).unwrap(),
        "project"
    );
    assert_eq!(
        fs::read_to_string(root.join("docs/appendix.html")).unwrap(),
        "standalone appendix.Rmd"
    );
    assert_eq!(
        fs::read_to_string(root.join("_quarto.yml")).unwrap(),
        quarto
    );
}

#[test]
fn quarto_project_with_only_standalone_documents_does_not_render_the_project() {
    let (_temp, root) = project(
        "  scripts: [appendix.Rmd, a.R]\n",
        &["a.R", "index.qmd", "appendix.Rmd"],
    );
    // Never parsed: the project does not render.
    fs::write(root.join("_quarto.yml"), "invalid fixture: [\n").unwrap();
    succeeded(&build(&root, None));
    assert_eq!(order(&root), ["rmd:appendix.Rmd", "r:a.R"]);
    assert!(root.join("docs/appendix.html").is_file());
    assert!(!root.join("docs/index.html").exists());
}

#[test]
fn bookdown_renders_at_its_last_chapter_beside_standalone_quarto() {
    let (_temp, root) = project(
        "  scripts: [b.R, index.Rmd, a.R, chapter.Rmd, notes.qmd]\n",
        &["a.R", "b.R", "index.Rmd", "chapter.Rmd", "notes.qmd"],
    );
    let book = "# keep\n{}\n";
    fs::write(root.join("_bookdown.yml"), book).unwrap();
    // Standalone Quarto writes HTML here; the fixture document asks for PDF.
    fs::write(root.join("notes.qmd"), "---\nformat: html\n---\nText\n").unwrap();
    succeeded(&build(&root, None));
    assert_eq!(
        order(&root),
        [
            "r:b.R",
            "r:a.R",
            "bookdown:index.Rmd,chapter.Rmd",
            "qmd:notes.qmd"
        ]
    );
    assert_eq!(
        fs::read_to_string(root.join("docs/index.html")).unwrap(),
        "book"
    );
    assert_eq!(
        fs::read_to_string(root.join("docs/notes.html")).unwrap(),
        "standalone notes.qmd"
    );
    assert_eq!(
        fs::read_to_string(root.join("_bookdown.yml")).unwrap(),
        book
    );
}

#[test]
fn automatic_project_build_runs_top_level_scripts_after_the_project() {
    let (_temp, root) = project(
        "  hooks:\n    post: [hook.R]\n",
        &[
            "b.R",
            "a.R",
            "_helper.R",
            "hook.R",
            "stray.Rmd",
            "index.qmd",
        ],
    );
    fs::write(root.join("_quarto.yml"), "project:\n  type: default\n").unwrap();
    succeeded(&build(&root, None));
    assert_eq!(
        order(&root),
        [
            "project: profile= outdir=None",
            "r:a.R",
            "r:b.R",
            "r:hook.R"
        ]
    );
    assert!(!root.join("docs/stray.html").exists());
}

#[test]
fn quarto_profiles_reach_quarto_with_the_staging_output_directory() {
    for (configured, environment, expected) in [
        ("profile:\n  quarto: [print, a4]\n", None, "print,a4"),
        ("profile:\n  quarto: [print]\n", Some("env"), "env"),
        ("profile: report\n", None, "web,compact"),
        ("profile: report\n", Some(""), "web,compact"),
        ("profile: report\n", Some(" "), " "),
    ] {
        let (_temp, root) = project("  scripts: [index.qmd, a.R]\n", &["a.R", "index.qmd"]);
        let config = fs::read_to_string(root.join("_projr.yml")).unwrap();
        fs::write(root.join("_projr.yml"), format!("{configured}{config}")).unwrap();
        fs::write(
            root.join("_projr-report.yml"),
            "profile: {quarto: [web, compact]}\n",
        )
        .unwrap();
        fs::write(root.join("_quarto.yml"), "project:\n  type: default\n").unwrap();
        succeeded(&build(&root, environment));
        assert_eq!(
            order(&root),
            [
                format!("project:index.qmd profile={expected} outdir=staging"),
                "r:a.R".to_owned()
            ]
        );
    }
}

#[test]
fn standalone_output_colliding_with_project_output_fails_and_restores() {
    let (_temp, root) = project(
        "  scripts: [index.qmd, index.Rmd]\n",
        &["index.qmd", "index.Rmd"],
    );
    let quarto = "project:\n  type: default\n";
    fs::write(root.join("_quarto.yml"), quarto).unwrap();
    let output = build(&root, None);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("collides with project output"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join("_quarto.yml")).unwrap(),
        quarto
    );
    assert_eq!(
        fs::read_to_string(root.join("VERSION")).unwrap(),
        "v1.2.3\n"
    );
    assert!(!root.join("docs/index.html").exists());
}

fn details(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("args.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn args_engine_options_reach_each_engine_as_argument_vectors() {
    let (_temp, root) = project(
        "  scripts: [index.qmd, appendix.Rmd]\n",
        &["index.qmd", "appendix.Rmd"],
    );
    fs::write(root.join("_quarto.yml"), "project:\n  type: default\n").unwrap();
    let args = r#"{"quarto_project": {"profile": "print", "quiet": true, "execute_params": {"n": 3}}, "rmd": {"quiet": true, "params": {"label": "a; b", "answer": "no"}}}"#;
    succeeded(&build_with(&root, Some("env"), &["--args-engine", args]));
    // The args_engine profile wins over QUARTO_PROFILE, as in projr.
    assert_eq!(
        order(&root),
        [
            "project:index.qmd profile=print outdir=staging",
            "rmd:appendix.Rmd"
        ]
    );
    assert_eq!(
        details(&root),
        [
            r#"quarto quiet=True params={"n":3}"#,
            r#"rmd quiet params={"label":"a; b","answer":"no"}"#
        ]
    );

    let (_temp, book) = project("  scripts: [index.Rmd]\n", &["index.Rmd"]);
    fs::write(book.join("_bookdown.yml"), "{}\n").unwrap();
    succeeded(&build_with(
        &book,
        None,
        &["--args-engine", r#"{"quiet": true}"#],
    ));
    assert_eq!(
        details(&book),
        ["bookdown rmarkdown::render_site(quiet = TRUE)"]
    );
}

#[test]
fn unsupported_args_engine_options_fail_before_hooks() {
    for args in [
        r#"{"quiet": true}"#,
        r#"{"rmd": {"output_file": "x.html"}}"#,
        r#"{"quarto_project": {"quarto_args": ["--to", "pdf"]}}"#,
        r#"{"python": {"quiet": true}}"#,
    ] {
        let (_temp, root) = project(
            "  scripts: [index.qmd, appendix.Rmd]\n  hooks:\n    pre: [hook.R]\n",
            &["index.qmd", "appendix.Rmd", "hook.R"],
        );
        fs::write(root.join("_quarto.yml"), "project:\n  type: default\n").unwrap();
        let output = build_with(&root, None, &["--args-engine", args]);
        assert!(!output.status.success(), "{args}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("--args-engine"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(order(&root).is_empty(), "{args}");
        assert_eq!(
            fs::read_to_string(root.join("VERSION")).unwrap(),
            "v1.2.3\n"
        );
    }
}

#[test]
fn steps_render_once_at_the_last_chapter_across_a_pipeline() {
    let (_temp, root) = project(
        "  steps: [first.qmd, {pipeline: middle}, second.qmd]\npipelines:\n  middle: {steps: fit.R}\n",
        &["first.qmd", "fit.R", "second.qmd"],
    );
    fs::write(root.join("_quarto.yml"), "project: {type: default}\n").unwrap();
    succeeded(&build(&root, None));
    assert_eq!(
        order(&root),
        [
            "r:fit.R",
            "project:first.qmd,second.qmd profile= outdir=None"
        ]
    );
}

#[test]
fn steps_reject_repeated_project_chapters_before_hooks() {
    for (config, chapter) in [("_quarto.yml", "first.qmd"), ("_bookdown.yml", "first.Rmd")] {
        let (_temp, root) = project(
            &format!(
                "  steps: [{chapter}, {{pipeline: middle}}]\n  hooks: {{pre: start.R}}\npipelines:\n  middle: {{steps: [fit.R, {chapter}]}}\n"
            ),
            &[chapter, "fit.R", "start.R"],
        );
        fs::write(root.join(config), "{}\n").unwrap();
        let output = build(&root, None);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("repeated") && error.contains(chapter),
            "{chapter}: {output:?}"
        );
        assert!(order(&root).is_empty());
    }
}
