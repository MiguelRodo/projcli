//! `url` remotes under `build.source` and `proj source` (projr 0.15/0.16
//! `R/remote-download.R`): a loopback HTTP fixture stands in for an HTTPS host.
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

type Routes = BTreeMap<String, (u16, Vec<(String, String)>, Vec<u8>)>;

struct Server {
    base: String,
    hits: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Server {
    fn start(routes: Routes) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicUsize::new(0));
        let (halt, count) = (stop.clone(), hits.clone());
        let worker = thread::spawn(move || {
            while !halt.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(value) => value,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                count.fetch_add(1, Ordering::SeqCst);
                stream.set_nonblocking(false).unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    head.push(byte[0]);
                }
                let text = String::from_utf8(head).unwrap();
                assert!(
                    !text.to_ascii_lowercase().contains("\nauthorization:"),
                    "url sources never send credentials"
                );
                let mut first = text.lines().next().unwrap().split_whitespace();
                assert_eq!(first.next().unwrap(), "GET");
                let path = first.next().unwrap().to_owned();
                let (status, headers, body) =
                    routes
                        .get(&path)
                        .cloned()
                        .unwrap_or((404, Vec::new(), Vec::new()));
                write!(stream, "HTTP/1.1 {status} Fixture\r\n").unwrap();
                for (name, value) in headers {
                    write!(stream, "{name}: {value}\r\n").unwrap();
                }
                write!(
                    stream,
                    "Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        Self {
            base,
            hits,
            stop,
            thread: Some(worker),
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

fn proj(root: &Path, args: &[&str]) -> Output {
    command(root).args(args).output().unwrap()
}

fn isolated(root: &Path, program: &str) -> Command {
    let mut command = Command::new(program);
    for (key, _) in std::env::vars_os() {
        let text = key.to_string_lossy().to_ascii_uppercase();
        if ["GIT_", "GH_", "GITHUB_", "PROJR_", "PROJCLI_"]
            .iter()
            .any(|prefix| text.starts_with(prefix))
        {
            command.env_remove(key);
        }
    }
    command
        .current_dir(root)
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            root.parent().unwrap().join("empty-git-config"),
        )
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}

fn command(root: &Path) -> Command {
    let mut command = isolated(root, env!("CARGO_BIN_EXE_proj"));
    command
        // A credential in the environment must never reach a url source.
        .env("GITHUB_PAT", "fixture-secret")
        .args(["--non-interactive", "--project"])
        .arg(root);
    command
}
#[track_caller]
fn success(output: Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{stderr}");
    stderr
}
#[track_caller]
fn failure(output: Output) -> String {
    assert!(!output.status.success(), "unexpected success");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn sha256(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A consumer whose pre hook records whether the input was present.
fn consumer(root: &Path, remote: &str, source: &str) {
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join("hook.py"),
        "import os\nwith open('seen.txt', 'w') as f:\n    f.write(str(os.path.exists('input')))\n",
    )
    .unwrap();
    fs::write(
        root.join("_projr.yml"),
        format!(
            "directories:\n  raw-data: {{path: input}}\n  output: {{path: results}}\nbuild:\n  scripts: []\n  git: false\n  hooks: {{pre: [hook.py]}}\n  source: {source}\nremotes:\n  url:\n    data: {remote}\n"
        ),
    )
    .unwrap();
}

#[test]
fn private_downloads_cannot_count_as_unhashed_local_inputs() {
    let body = b"a,b\n1,2\n".to_vec();
    let mut routes = Routes::new();
    routes.insert("/data.csv".into(), (200, Vec::new(), body.clone()));
    let server = Server::start(routes);
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    consumer(
        &root,
        &format!(
            "{{url: \"{}/data.csv\", path: data.csv, sha256: {}}}",
            server.base,
            sha256(&body)
        ),
        "data",
    );
    let config = root.join("_projr.yml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("path: input", "path: input, hash: false"),
    )
    .unwrap();
    let input = root.join("input");
    fs::create_dir(&input).unwrap();
    let run = |mode: &str, temp: &Path| {
        command(&root)
            .env("TMPDIR", temp)
            .env("TEMP", temp)
            .env("TMP", temp)
            .arg(mode)
            .output()
            .unwrap()
    };
    for mode in ["source", "build"] {
        let error = failure(run(mode, &input));
        assert!(error.contains("temporary directory overlaps"), "{error}");
        assert_eq!(server.hits.load(Ordering::SeqCst), 0);
        assert!(!root.join("seen.txt").exists());
        assert!(fs::read_dir(&input).unwrap().next().is_none());
    }
    let sibling = root.join("scratch");
    fs::create_dir(&sibling).unwrap();
    success(run("build", &sibling));
    assert_eq!(fs::read(input.join("data.csv")).unwrap(), body);
    assert!(root.join("seen.txt").exists());
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = isolated(root, "git").args(args).output().unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn git_consumer(root: &Path, body: &[u8]) -> Server {
    let mut routes = Routes::new();
    routes.insert("/data.csv".into(), (200, Vec::new(), body.to_vec()));
    let server = Server::start(routes);
    consumer(
        root,
        &format!(
            "{{url: \"{}/data.csv\", path: data.csv, sha256: {}}}",
            server.base,
            sha256(body)
        ),
        "data",
    );
    let config = root.join("_projr.yml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("git: false", "git: {commit: true, push: false}"),
    )
    .unwrap();
    let scratch = root.join("scratch");
    fs::create_dir(&scratch).unwrap();
    fs::write(scratch.join("notes"), "before").unwrap();
    fs::write(root.join(".gitignore"), "/input/\n").unwrap();
    fs::write(
        root.join("hook.py"),
        "from pathlib import Path\nPath('scratch/notes').write_bytes(b'after')\n",
    )
    .unwrap();
    git(root, &["init"]);
    git(root, &["config", "user.name", "Fixture"]);
    git(root, &["config", "user.email", "fixture@example.invalid"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-m", "initial fixture"]);
    server
}

#[test]
fn git_commits_sibling_edit_without_private_source_downloads() {
    let body: &[u8] = b"a,b\n1,2\n";
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    let _server = git_consumer(&root, body);
    let scratch = root.join("scratch");
    success(
        command(&root)
            .env("TMPDIR", &scratch)
            .env("TEMP", &scratch)
            .env("TMP", &scratch)
            .arg("build")
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), body);
    assert_eq!(git(&root, &["show", "HEAD:scratch/notes"]), "after");
    assert_eq!(
        git(
            &root,
            &[
                "ls-tree",
                "-r",
                "--name-only",
                "HEAD",
                "--",
                "scratch",
                "input"
            ]
        ),
        "scratch/notes\n"
    );
}

#[cfg(unix)]
#[test]
fn failed_download_cleanup_keeps_inputs_but_stops_hooks_and_git() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    let body = b"a,b\n1,2\n";
    let _server = git_consumer(&root, body);
    let head = git(&root, &["rev-parse", "HEAD"]);
    let index = git(&root, &["ls-files", "--stage"]);
    let scratch = root.join("scratch");
    let python = temporary.path().join("python");
    // The version probe runs after planning. Any later invocation is the start hook.
    fs::write(
        &python,
        r#"#!/bin/sh
set -eu
if [ "$1" = --version ]; then
    set -- scratch/.projr-get-*
    test "$#" = 1
    test -f "$1/files/raw-data/data.csv"
    chmod 0500 "$1"
    echo 'Python 3.99.1'
else
    echo invoked > scratch/notes
fi
"#,
    )
    .unwrap();
    let original = fs::metadata(&python).unwrap().permissions();
    fs::set_permissions(&python, fs::Permissions::from_mode(0o700)).unwrap();
    let output = command(&root)
        .env("PROJR_PYTHON", &python)
        .env("TMPDIR", &scratch)
        .env("TEMP", &scratch)
        .env("TMP", &scratch)
        .arg("build")
        .output();
    fs::set_permissions(&python, original).unwrap();
    let workspace = fs::read_dir(&scratch)
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".projr-get-")
        })
        .map(|entry| entry.path());
    if let Some(path) = &workspace {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    let error = failure(output.unwrap());
    let workspace = workspace.expect("unprivileged cleanup should leave the workspace");
    assert!(
        error.contains(&format!(
            "could not remove private downloads at {}",
            workspace.display()
        )),
        "{error}"
    );
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), body);
    assert!(root.join(".projr/source/raw-data.json").is_file());
    assert_eq!(fs::read(scratch.join("notes")).unwrap(), b"before");
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&root, &["ls-files", "--stage"]), index);
}

#[test]
fn pinned_downloads_install_verify_and_reuse_offline() {
    let body = b"a,b\n1,2\n".to_vec();
    let hash = sha256(&body);
    let mut routes = Routes::new();
    routes.insert(
        "/files/data.csv?dl=1".into(),
        (200, Vec::new(), body.clone()),
    );
    // A relative redirect on the same loopback origin is followed.
    routes.insert(
        "/moved".into(),
        (
            302,
            vec![("Location".into(), "/files/data.csv?dl=1".into())],
            Vec::new(),
        ),
    );
    let server = Server::start(routes);
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    consumer(
        &root,
        &format!(
            "{{url: \"{}/moved\", path: data.csv, sha256: {hash}}}",
            server.base
        ),
        "{data: {cue: if-change}}",
    );
    success(proj(&root, &["build"]));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), body);
    assert_eq!(fs::read_to_string(root.join("seen.txt")).unwrap(), "True");
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join(".projr/source/raw-data.json")).unwrap())
            .unwrap();
    assert_eq!(record["remote"], "url:data");
    assert_eq!(record["version"], hash.as_str());
    let log = fs::read_to_string(root.join(".projr/BUILDLOG.md")).unwrap();
    assert!(!log.contains(&server.base), "the URL is not logged");
    assert_eq!(server.hits.load(Ordering::SeqCst), 2);

    // Rotating a signed query leaves the pinned resource usable offline.
    drop(server);
    let yaml = root.join("_projr.yml");
    let config = fs::read_to_string(&yaml).unwrap();
    fs::write(yaml, config.replace("/moved", "/moved?signature=rotated")).unwrap();
    success(proj(&root, &["build"]));
    let path = root.join(".projr/source/raw-data.json");
    record["files"]["data.csv"] = format!("sha256:{hash}").into();
    fs::write(&path, record.to_string()).unwrap();
    success(proj(&root, &["build"]));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), body);
    fs::write(root.join("input/data.csv"), "edited").unwrap();
    failure(proj(&root, &["build"]));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"edited");
    record["files"]["data.csv"] = "sha256:abc".into();
    fs::write(&path, record.to_string()).unwrap();
    assert!(failure(proj(&root, &["build"])).contains("Invalid fetch record"));
}

#[test]
fn checksum_mismatch_fails_before_hooks_and_changes_nothing() {
    let mut routes = Routes::new();
    routes.insert("/data.csv".into(), (200, Vec::new(), b"tampered".to_vec()));
    let server = Server::start(routes);
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    consumer(
        &root,
        &format!(
            "{{url: \"{}/data.csv\", sha256: {}}}",
            server.base,
            sha256(b"expected")
        ),
        "data",
    );
    let error = failure(proj(&root, &["build"]));
    assert!(error.contains("checksum mismatch for data.csv"), "{error}");
    assert!(!error.contains(&server.base), "{error}");
    assert!(!root.join("seen.txt").exists() && !root.join("input/data.csv").exists());
}

#[test]
fn if_empty_fetches_a_pinned_zip_again_after_an_empty_extraction() {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.add_directory("empty/", zip::write::SimpleFileOptions::default())
        .unwrap();
    let body = zip.finish().unwrap().into_inner();
    let hash = sha256(&body);
    let server = Server::start(Routes::from([(
        "/empty.zip".into(),
        (200, Vec::new(), body),
    )]));
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    consumer(
        &root,
        &format!(
            "{{url: \"{}/empty.zip\", extract: true, sha256: {hash}}}",
            server.base
        ),
        "data",
    );
    for (cue, hits) in [("if-change", 1), ("if-change", 1), ("if-empty", 2)] {
        success(proj(&root, &["source", "--cue", cue]));
        assert_eq!(server.hits.load(Ordering::SeqCst), hits, "{cue}");
    }
}

#[test]
fn unpinned_downloads_warn_and_zip_archives_extract() {
    let mut archive = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut archive);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("a/b.txt", options).unwrap();
        zip.write_all(b"nested").unwrap();
        // A read-only directory in the archive must still be placed and cleaned up.
        zip.add_directory("locked/", options.unix_permissions(0o555))
            .unwrap();
        zip.start_file("locked/d.txt", options).unwrap();
        zip.write_all(b"locked").unwrap();
        zip.start_file("c.txt", options).unwrap();
        zip.write_all(b"top").unwrap();
        zip.finish().unwrap();
    }
    let hash = sha256(archive.get_ref());
    let mut routes = Routes::new();
    routes.insert(
        "/bundle.zip".into(),
        (200, Vec::new(), archive.into_inner()),
    );
    routes.insert(
        "/away".into(),
        (
            302,
            vec![("Location".into(), "http://example.invalid/x".into())],
            Vec::new(),
        ),
    );
    let server = Server::start(routes);
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    consumer(
        &root,
        &format!("{{url: \"{}/bundle.zip\", extract: true}}", server.base),
        "data",
    );
    let stderr = success(proj(&root, &["build"]));
    assert!(stderr.contains("without a checksum"), "{stderr}");
    assert_eq!(fs::read(root.join("input/a/b.txt")).unwrap(), b"nested");
    assert_eq!(fs::read(root.join("input/c.txt")).unwrap(), b"top");
    assert_eq!(
        fs::read(root.join("input/locked/d.txt")).unwrap(),
        b"locked"
    );
    assert!(!root.join("input/bundle.zip").exists());

    // A url has no build versions to select.
    let error = failure(proj(
        &root,
        &["source", "--remote", "url:data", "--version", "1.2"],
    ));
    assert!(error.contains("version must be latest"), "{error}");

    // proj source fetches again; a redirect off loopback HTTP is refused.
    let config = fs::read_to_string(root.join("_projr.yml")).unwrap();
    fs::write(
        root.join("_projr.yml"),
        config.replace("/bundle.zip\", extract: true", "/away\", path: x"),
    )
    .unwrap();
    let error = failure(proj(&root, &["source", "--remote", "url:data"]));
    assert!(error.contains("cannot leave HTTPS"), "{error}");

    // A legacy pin reuses extracted members. A tagged list cannot prove ZIP selection.
    consumer(
        &root,
        &format!(
            "{{url: \"{}/bundle.zip\", extract: true, sha256: {hash}}}",
            server.base
        ),
        "{data: {cue: if-change}}",
    );
    let path = root.join(".projr/source/raw-data.json");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["version"] = hash.into();
    fs::write(&path, record.to_string()).unwrap();
    let hits = server.hits.load(Ordering::SeqCst);
    success(proj(&root, &["build"]));
    assert_eq!(server.hits.load(Ordering::SeqCst), hits);
    record["files"]["c.txt"] = format!("sha256:{}", sha256(b"top")).into();
    fs::write(&path, record.to_string()).unwrap();
    success(proj(&root, &["build"]));
    assert_eq!(server.hits.load(Ordering::SeqCst), hits + 1);
}

#[test]
fn url_configuration_is_validated() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    for (remote, source, message) in [
        ("{url: \"http://example.org/f.csv\"}", "data", "https://"),
        (
            "{url: \"https://u:p@example.org/f.csv\"}",
            "data",
            "credentials",
        ),
        (
            "{url: \"https://example.org/f\", path: ../f}",
            "data",
            "path",
        ),
        (
            "{url: \"https://example.org/f\", sha256: abc}",
            "data",
            "sha256",
        ),
        (
            "{url: \"https://example.org/f\", token: x}",
            "data",
            "unknown field",
        ),
        (
            "{url: \"https://example.org/f\"}",
            "{data: {version: \"1.2.3\"}}",
            "version must be latest",
        ),
        (
            "{url: \"https://example.org/f\"}",
            "{data: {content: {raw-data: other}}}",
            "no labels to map",
        ),
    ] {
        consumer(&root, remote, source);
        let error = failure(proj(&root, &["build"]));
        assert!(error.contains(message), "{remote} {source}: {error}");
        assert!(!root.join("seen.txt").exists());
    }
    consumer(
        &root,
        "{url: \"https://example.org/f\"}",
        "[]\n  dest: [url:data]",
    );
    let error = failure(proj(&root, &["build"]));
    assert!(error.contains("read-only url remote"), "{error}");
}

#[test]
fn tagged_member_cannot_stand_in_for_a_same_named_pinned_download() {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("data.csv", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"member").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let mut routes = Routes::new();
    routes.insert("/bundle.zip".into(), (200, Vec::new(), bytes.clone()));
    let server = Server::start(routes);
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    let select = |options: &str| {
        consumer(
            &root,
            &format!(
                "{{url: \"{}/bundle.zip\", sha256: {}, {options}}}",
                server.base,
                sha256(&bytes)
            ),
            "{data: {cue: if-change}}",
        )
    };
    select("extract: true");
    success(proj(&root, &["build"]));
    let path = root.join(".projr/source/raw-data.json");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["files"]["data.csv"] = format!("md5:{:x}", md5::compute(b"member")).into();
    fs::write(&path, record.to_string()).unwrap();
    select("path: data.csv, extract: false");
    success(proj(&root, &["build"]));
    assert_eq!(server.hits.load(Ordering::SeqCst), 2);
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), bytes);
}
