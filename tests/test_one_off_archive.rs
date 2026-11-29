//! projr 0.9 one-off build archives (`archive_local`, `archive_github`,
//! `always_archive`; SATVILab/projr@5f915ef `R/dest-send.R`, `R/build-pre.R:558-595`).
//! Local fixtures and a loopback GitHub mock only.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

/// Path text without the Windows verbatim prefix, which Git cannot read.
fn plain(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

fn command(root: &Path, program: &str) -> Command {
    let mut command = Command::new(program);
    command.current_dir(root);
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if ["GIT_", "GH_", "GITHUB_", "PROJR_", "PROJCLI_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || matches!(name.as_str(), "QUARTO_PROFILE" | "SSH_AUTH_SOCK")
        {
            command.env_remove(key);
        }
    }
    command
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env("HOME", plain(&root.join("home")))
        .env("USERPROFILE", plain(&root.join("home")))
        .env("XDG_CONFIG_HOME", plain(&root.join("home")))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", plain(&root.join("home/gitconfig")))
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}

fn run(root: &Path, mode: &str, args: &[&str], api: Option<&str>) -> Output {
    let mut command = command(root, env!("CARGO_BIN_EXE_proj"));
    if let Some(api) = api {
        command
            .env("GITHUB_API_URL", api)
            .env("GITHUB_PAT", "fixture-token");
    }
    command
        .args(["--non-interactive", "--project"])
        .arg(root)
        .arg(mode)
        .args(args)
        .output()
        .unwrap()
}

fn build(root: &Path, args: &[&str]) -> Output {
    run(root, "build", args, None)
}

fn ok(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn failed(output: Output) -> String {
    assert!(!output.status.success());
    String::from_utf8_lossy(&output.stderr).into_owned()
}

const BASE: &str = "# Project configuration\ndirectories:\n  raw-data:\n    path: input\n  output:\n    path: results # final results\n  docs:\n    path: docs\n  cache:\n    path: _tmp\nbuild:\n  scripts: []\n  git: false\n  hooks:\n    pre: [pre.py]\n";

/// A project with raw, output and docs files, a pre-hook marker and `extra` YAML
/// appended to the base configuration.
fn project(extra: &str) -> (tempfile::TempDir, PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("project");
    for name in ["input", "results", "docs", "home"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    fs::write(root.join("input/data.csv"), "raw\n").unwrap();
    fs::write(root.join("results/out.csv"), "result\n").unwrap();
    fs::write(root.join("docs/index.html"), "<p>doc</p>\n").unwrap();
    fs::write(root.join("VERSION"), "v1.2.3\n").unwrap();
    fs::write(
        root.join("pre.py"),
        "from pathlib import Path\nPath('hook-ran').write_text('yes')\n",
    )
    .unwrap();
    fs::write(root.join("_projr.yml"), format!("{BASE}{extra}")).unwrap();
    (temporary, root)
}

fn config(root: &Path) -> String {
    fs::read_to_string(root.join("_projr.yml")).unwrap()
}

fn parsed(root: &Path) -> Value {
    serde_yaml::from_str(&config(root)).unwrap()
}

/// Label directories holding a version folder.
fn archived(base: &Path, version: &str) -> Vec<String> {
    let mut labels: Vec<String> = fs::read_dir(base)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.join(version).is_dir())
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    labels.sort();
    labels
}

fn attempt_record(root: &Path) -> Value {
    let mut records: Vec<_> = fs::read_dir(root.join(".projr/attempts"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "json")
                && !path.to_string_lossy().ends_with(".git.json")
        })
        .collect();
    records.sort();
    serde_json::from_slice(&fs::read(records.last().unwrap()).unwrap()).unwrap()
}

#[test]
fn local_one_off_archives_every_class_label_registers_and_ignores_it() {
    let (_temporary, root) = project("");
    let report = ok(build(&root, &["--archive-local"]));
    assert!(
        report.contains("Registered one-off archive under remotes: local:archive"),
        "{report}"
    );
    assert!(root.join("hook-ran").exists());
    let archive = root.join("_archive");
    // projr: output, raw and docs class labels; never cache.
    assert_eq!(archived(&archive, "v1.2.4"), ["docs", "output", "raw-data"]);
    assert_eq!(
        fs::read(archive.join("output/v1.2.4/out.csv")).unwrap(),
        b"result\n"
    );
    // Registered in the base file with its existing bytes and comments, not selected.
    assert_eq!(
        config(&root),
        format!("{BASE}remotes:\n  local:\n    archive:\n      path: _archive\n")
    );
    assert!(parsed(&root)["build"].get("dest").is_none());
    let ignore = fs::read_to_string(root.join(".gitignore")).unwrap();
    assert!(ignore.lines().any(|line| line == "_archive/**"), "{ignore}");
    let record = attempt_record(&root);
    assert_eq!(
        record["destinations"]["targets"],
        json!([{"provider":"local","title":"archive","name":"archive","path":"_archive"}])
    );

    // The registration is not a selection: a plain build sends nothing there.
    ok(build(&root, &[]));
    assert!(archived(&archive, "v1.2.5").is_empty());
    // Selected labels, comma-separated or repeated; the registration is reused.
    let report = ok(build(&root, &["--archive-local", "output,raw-data"]));
    assert!(!report.contains("Registered one-off"), "{report}");
    assert_eq!(archived(&archive, "v1.2.6"), ["output", "raw-data"]);
    ok(build(
        &root,
        &["--archive-local", "docs", "--archive-local", "output"],
    ));
    assert_eq!(archived(&archive, "v1.2.7"), ["docs", "output"]);
    assert_eq!(
        config(&root),
        format!("{BASE}remotes:\n  local:\n    archive:\n      path: _archive\n")
    );
}

#[test]
fn build_dest_selecting_the_archive_wins_and_ignores_always_archive() {
    let extra = "  dest: [local:archive]\nremotes:\n  local:\n    archive:\n      path: ../dest\n      content: [output]\n";
    let (_temporary, root) = project(extra);
    let before = config(&root);
    let report = ok(build(
        &root,
        &["--archive-local", "raw-data", "--always-archive", "false"],
    ));
    assert!(report.contains("are ignored for it"), "{report}");
    let dest = root.parent().unwrap().join("dest");
    assert_eq!(archived(&dest, "v1.2.4"), ["output"]);
    // The configured if-change default applies, not always_archive: unchanged
    // output is not sent again by the explicit configured selection either way.
    ok(build(
        &root,
        &["--archive-local", "--always-archive", "true"],
    ));
    assert!(archived(&dest, "v1.2.5").is_empty());
    assert!(!root.join("_archive").exists());
    assert_eq!(config(&root), before);
}

#[test]
fn registered_unselected_archive_uses_its_definition_with_requested_content() {
    let extra = "remotes:\n  local:\n    archive:\n      path: ../kept\n      content: [docs]\n      send:\n        cue: if-change\n";
    let (_temporary, root) = project(extra);
    let before = config(&root);
    ok(build(&root, &["--archive-local", "raw-data"]));
    let kept = root.parent().unwrap().join("kept");
    assert_eq!(archived(&kept, "v1.2.4"), ["raw-data"]);
    // The registered send.cue (if-change) wins over the default always_archive.
    ok(build(&root, &["--archive-local", "raw-data"]));
    assert!(archived(&kept, "v1.2.5").is_empty());
    assert_eq!(config(&root), before);
    assert!(!root.join("_archive").exists());
}

#[test]
fn always_archive_false_sends_only_changed_content() {
    let (_temporary, root) = project("");
    let archive = root.join("_archive");
    let args = ["--archive-local", "output", "--always-archive", "false"];
    ok(build(&root, &args));
    assert_eq!(archived(&archive, "v1.2.4"), ["output"]);
    ok(build(&root, &args));
    assert!(archived(&archive, "v1.2.5").is_empty());
    // The default (always) sends unchanged content again.
    ok(build(&root, &["--archive-local", "output"]));
    assert_eq!(archived(&archive, "v1.2.6"), ["output"]);
    fs::write(root.join("results/out.csv"), "changed\n").unwrap();
    ok(build(&root, &args));
    assert_eq!(archived(&archive, "v1.2.7"), ["output"]);
}

#[test]
fn unknown_labels_fail_before_hooks_without_changes() {
    let (_temporary, root) = project("");
    let before = config(&root);
    let error = failed(build(&root, &["--archive-local", "output,missing"]));
    assert!(
        error.contains("--archive-local names missing, which is not a declared directory label"),
        "{error}"
    );
    // GitHub drops `code` unless declared; other undeclared labels fail the same way.
    let error = failed(build(&root, &["--archive-github", "nope"]));
    assert!(error.contains("--archive-github names nope"), "{error}");
    assert!(!root.join("hook-ran").exists());
    assert!(!root.join("_archive").exists());
    assert_eq!(config(&root), before);
    assert_eq!(
        fs::read_to_string(root.join("VERSION")).unwrap(),
        "v1.2.3\n"
    );
}

#[test]
fn recoverable_failure_restores_the_exact_configuration_bytes() {
    let (_temporary, root) = project("");
    // CRLF and a missing final newline must survive recovery byte for byte.
    let original = format!("{}  # trailing", BASE.replace('\n', "\r\n"));
    fs::write(root.join("_projr.yml"), &original).unwrap();
    fs::write(
        root.join("pre.py"),
        "from pathlib import Path\nassert 'archive' in Path('_projr.yml').read_text()\nraise SystemExit(3)\n",
    )
    .unwrap();
    failed(build(&root, &["--archive-local"]));
    assert_eq!(config(&root), original);
    assert!(!root.join("_archive").exists());
    assert_eq!(
        fs::read_to_string(root.join("VERSION")).unwrap(),
        "v1.2.3\n"
    );
}

#[test]
fn development_builds_reject_the_flags_and_help_documents_them() {
    let (_temporary, root) = project("");
    let error = failed(run(&root, "build-dev", &["--archive-local"], None));
    assert!(error.contains("--archive-local"), "{error}");
    assert!(!root.join("hook-ran").exists());
    let help = run(&root, "build", &["--help"], None);
    let help = String::from_utf8_lossy(&help.stdout);
    for flag in ["--archive-github", "--archive-local", "--always-archive"] {
        assert!(help.contains(flag), "{help}");
    }
}

#[test]
fn library_development_builds_reject_one_off_archives() {
    let (_temporary, root) = project("");
    let utf8 = camino::Utf8PathBuf::from_path_buf(root.clone()).unwrap();
    let error = proj::build_project_with_policies(
        &utf8,
        proj::BuildMode::Dev,
        None,
        None,
        None,
        None,
        &proj::BuildSelection {
            archive: proj::one_off_archive::OneOffArchives {
                local: Some(proj::one_off_archive::ArchiveContent::All),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("apply to production builds only"),
        "{error:#}"
    );
    assert!(!root.join("hook-ran").exists());
}

#[derive(Default)]
struct State {
    release: bool,
    created: Vec<Value>,
    assets: BTreeMap<String, (u64, Vec<u8>)>,
    paths: Vec<String>,
}

/// Serves team/results with one Release tagged `archive`, created on request.
struct Server {
    base: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (captured, halt, origin) = (state.clone(), stop.clone(), base.clone());
        let worker = thread::spawn(move || {
            let release = json!({"id":7,"tag_name":"archive","body":"",
                "upload_url":format!("{origin}/upload{{?name,label}}")})
            .to_string()
            .into_bytes();
            while !halt.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(value) => value,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                stream.set_nonblocking(false).unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    head.push(byte[0]);
                }
                let text = String::from_utf8(head).unwrap();
                let mut first = text.lines().next().unwrap().split_whitespace();
                let (method, path) = (first.next().unwrap(), first.next().unwrap().to_owned());
                let length = text
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                    .map(|(_, value)| value.trim().parse::<usize>().unwrap())
                    .unwrap_or(0);
                let mut body = vec![0; length];
                stream.read_exact(&mut body).unwrap();
                let mut data = captured.lock().unwrap();
                data.paths.push(format!("{method} {path}"));
                let mut status = 200;
                let response = if path == "/repos/team/results/releases/tags/archive" {
                    if data.release {
                        release.clone()
                    } else {
                        status = 404;
                        b"{}".to_vec()
                    }
                } else if method == "POST" && path == "/repos/team/results/releases" {
                    data.created.push(serde_json::from_slice(&body).unwrap());
                    data.release = true;
                    status = 201;
                    release.clone()
                } else if method == "PATCH" && path == "/repos/team/results/releases/7" {
                    release.clone()
                } else if path.starts_with("/repos/team/results/releases/7/assets?") {
                    serde_json::to_vec(
                        &data
                            .assets
                            .iter()
                            .map(|(name, (id, bytes))| json!({"id":id,"name":name,"size":bytes.len()}))
                            .collect::<Vec<_>>(),
                    )
                    .unwrap()
                } else if method == "POST" && path.starts_with("/upload?name=") {
                    let name = path.strip_prefix("/upload?name=").unwrap().to_owned();
                    let id = 100 + data.assets.len() as u64;
                    let size = body.len();
                    data.assets.insert(name.clone(), (id, body));
                    status = 201;
                    json!({"id":id,"name":name,"size":size})
                        .to_string()
                        .into_bytes()
                } else if let Some(id) = path.strip_prefix("/repos/team/results/releases/assets/") {
                    let id: u64 = id.parse().unwrap();
                    let name = data
                        .assets
                        .iter()
                        .find(|(_, value)| value.0 == id)
                        .map(|(name, _)| name.clone())
                        .unwrap();
                    if method == "DELETE" {
                        data.assets.remove(&name);
                        status = 204;
                        Vec::new()
                    } else {
                        data.assets[&name].1.clone()
                    }
                } else {
                    status = 500;
                    format!("unexpected {method} {path}").into_bytes()
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    response.len()
                )
                .unwrap();
                stream.write_all(&response).unwrap();
            }
        });
        Self {
            base,
            state,
            stop,
            thread: Some(worker),
        }
    }

    fn finish(mut self) -> State {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
        std::mem::take(&mut *self.state.lock().unwrap())
    }
}

#[test]
fn github_one_off_creates_the_archive_release_and_registers_an_empty_definition() {
    let server = Server::start();
    let (_temporary, root) = project("");
    for args in [
        vec!["init", "-q"],
        vec![
            "remote",
            "add",
            "origin",
            "https://127.0.0.1/team/results.git",
        ],
    ] {
        assert!(
            command(&root, "git")
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    let report = ok(run(
        &root,
        "build",
        &["--archive-github", "output,code"],
        Some(&server.base),
    ));
    assert!(
        report.contains("Registered one-off archive under remotes: github:archive"),
        "{report}"
    );
    let state = server.finish();
    assert_eq!(state.created.len(), 1);
    assert_eq!(state.created[0]["tag_name"], "archive");
    // `code` is dropped because it is not a declared directory.
    assert!(
        state.assets.contains_key("output-v1.2.4.zip"),
        "{:?}",
        state.assets.keys()
    );
    assert!(
        !state
            .assets
            .keys()
            .any(|name| name.starts_with("raw-data") || name.starts_with("code"))
    );
    let created = state
        .paths
        .iter()
        .position(|path| path == "POST /repos/team/results/releases")
        .unwrap();
    assert!(
        state.paths[..created]
            .iter()
            .all(|path| path.starts_with("GET "))
    );
    assert_eq!(
        config(&root),
        format!("{BASE}remotes:\n  github:\n    archive: {{}}\n")
    );
    assert!(parsed(&root)["build"].get("dest").is_none());
    assert!(!root.join("_archive").exists());
    let record = attempt_record(&root);
    assert_eq!(
        record["destinations"]["targets"],
        json!([{"provider":"github","title":"archive","repository":"team/results","tag":"archive"}])
    );
}

#[test]
fn registration_targets_the_active_base_file_and_is_committed_with_the_build() {
    let (_temporary, root) = project("");
    let text = config(&root).replace(
        "  git: false\n",
        "  git:\n    commit: true\n    push: false\n",
    );
    fs::remove_file(root.join("_projr.yml")).unwrap();
    fs::create_dir_all(root.join(".projr/config")).unwrap();
    let base = root.join(".projr/config/default.yml");
    fs::write(&base, &text).unwrap();
    fs::write(
        root.join("home/gitconfig"),
        "[user]\n\tname = Fixture\n\temail = fixture@example.invalid\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        let output = command(&root, "git").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "initial"]);
    ok(build(&root, &["--archive-local", "output"]));
    assert!(!root.join("_projr.yml").exists());
    assert_eq!(
        fs::read_to_string(&base).unwrap(),
        format!("{text}remotes:\n  local:\n    archive:\n      path: _archive\n")
    );
    assert_eq!(archived(&root.join("_archive"), "v1.2.4"), ["output"]);
    // The registration is committed with the build; the archive itself is ignored.
    // (The post-build development VERSION and receipt await the next commit.)
    let status = git(&["status", "--porcelain"]);
    assert!(
        !status.contains("default.yml") && !status.contains("_archive"),
        "{status}"
    );
    assert!(git(&["show", "HEAD:.projr/config/default.yml"]).contains("path: _archive"));
    assert!(git(&["ls-files", "_archive"]).is_empty());
}

#[test]
fn one_off_archives_join_the_archive_version_check_before_registration() {
    let (_temporary, root) = project("");
    let before = config(&root);
    fs::create_dir_all(root.join("_archive")).unwrap();
    fs::write(root.join("_archive/VERSION"), "Project: v1.2.4\n").unwrap();
    let error = failed(build(&root, &["--archive-local"]));
    assert!(
        error.contains("local.archive: v1.2.4, proposed version must be newer"),
        "{error}"
    );
    // A named check resolves the unregistered one-off title too.
    let named = format!("{before}  restrictions:\n    not_behind_remote: [local:archive]\n");
    fs::write(root.join("_projr.yml"), &named).unwrap();
    let error = failed(build(&root, &["--archive-local"]));
    assert!(error.contains("local.archive: v1.2.4"), "{error}");
    assert!(!root.join("hook-ran").exists());
    assert_eq!(config(&root), named);
}

#[test]
fn registrations_that_later_builds_would_reject_fail_before_hooks() {
    // `Archive` and `archive` share a portable spelling.
    let extra = "remotes:\n  local:\n    Archive:\n      path: ../other\n";
    let (_temporary, root) = project(extra);
    let before = config(&root);
    let error = failed(build(&root, &["--archive-local", "output"]));
    assert!(error.contains("conflicting remote name"), "{error}");
    assert!(!root.join("hook-ran").exists());
    assert!(!root.join("_archive").exists());
    assert_eq!(config(&root), before);
    // A later plain build still accepts the configuration.
    ok(build(&root, &[]));
}

#[test]
fn a_legacy_cas_archive_is_rejected_rather_than_shadowed() {
    let extra = "remotes:\n  local:\n    archive:\n      path: ../store\n      structure: cas\n      content: [output]\n      inspect: file\n";
    let (_temporary, root) = project(extra);
    let before = config(&root);
    let error = failed(build(&root, &["--archive-local", "output"]));
    assert!(error.contains("not a CAS/Xet store"), "{error}");
    assert!(!root.join("hook-ran").exists());
    assert!(!root.join("_archive").exists());
    assert_eq!(config(&root), before);
}
