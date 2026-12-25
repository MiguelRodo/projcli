//! `zenodo` remotes under `build.source` and `proj source` (projr 0.15/0.16
//! `R/remote-download.R`): loopback HTTP fixtures stand in for the Zenodo API
//! and for a separate file host.
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

type Routes = BTreeMap<String, (u16, Vec<u8>)>;
type Requests = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// A loopback server that records each request's path and Authorization header.
struct Server {
    base: String,
    seen: Requests,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Server {
    fn start(routes: Arc<Mutex<Routes>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (halt, log) = (stop.clone(), seen.clone());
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
                stream.set_nonblocking(false).unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    head.push(byte[0]);
                }
                let text = String::from_utf8(head).unwrap();
                let mut first = text.lines().next().unwrap().split_whitespace();
                assert_eq!(first.next().unwrap(), "GET", "sources are read-only");
                let path = first.next().unwrap().to_owned();
                let authorization = text.lines().find_map(|line| {
                    line.split_once(':')
                        .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                        .map(|(_, value)| value.trim().to_owned())
                });
                log.lock().unwrap().push((path.clone(), authorization));
                let (status, body) = routes
                    .lock()
                    .unwrap()
                    .get(&path)
                    .cloned()
                    .unwrap_or((404, b"{}".to_vec()));
                // A redirect's body is its Location.
                let (location, body) = if (300..400).contains(&status) {
                    (
                        format!("Location: {}\r\n", String::from_utf8(body).unwrap()),
                        Vec::new(),
                    )
                } else {
                    (String::new(), body)
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} Fixture\r\n{location}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        Self {
            base,
            seen,
            stop,
            thread: Some(worker),
        }
    }
    fn requests(&self) -> Vec<(String, Option<String>)> {
        self.seen.lock().unwrap().clone()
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

fn proj(root: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proj"));
    for (key, _) in std::env::vars_os() {
        let text = key.to_string_lossy().to_ascii_uppercase();
        if ["GIT_", "GH_", "GITHUB_", "PROJR_", "PROJCLI_", "ZENODO_"]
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
        .envs(env.iter().copied())
        .args(["--non-interactive", "--project"])
        .arg(root)
        .args(args)
        .output()
        .unwrap()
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
fn md5(bytes: &[u8]) -> String {
    format!("{:x}", md5::compute(bytes))
}

/// A consumer whose pre hook records whether it ran.
fn consumer(root: &Path, remote: &str, source: &str) {
    fs::create_dir_all(root).unwrap();
    fs::write(root.join("hook.py"), "open('seen.txt', 'w').write('ran')\n").unwrap();
    fs::write(
        root.join("_projr.yml"),
        format!(
            "directories:\n  raw-data: {{path: input}}\n  output: {{path: results}}\nbuild:\n  scripts: []\n  git: false\n  hooks: {{pre: [hook.py]}}\n  source: {source}\nremotes:\n  zenodo:\n    study: {remote}\n"
        ),
    )
    .unwrap();
}
fn record(root: &Path) -> serde_json::Value {
    serde_json::from_slice(&fs::read(root.join(".projr/source/raw-data.json")).unwrap()).unwrap()
}

#[test]
fn records_select_files_verify_md5_and_send_the_token_only_to_the_api() {
    let routes = Arc::new(Mutex::new(Routes::new()));
    let api = Server::start(routes.clone());
    let cdn_routes = Arc::new(Mutex::new(Routes::new()));
    let cdn = Server::start(cdn_routes.clone());
    let data = b"a,b\n1,2\n".to_vec();
    let other = b"other".to_vec();
    let metadata = serde_json::json!({
        "id": 11,
        "files": [
            {"key": "data.csv", "checksum": format!("md5:{}", md5(&data)),
             "links": {"self": format!("{}/api/records/11/files/data.csv/content", api.base)}},
            {"key": "other.csv", "checksum": format!("md5:{}", md5(&other)),
             "links": {"self": format!("{}/files/other.csv", cdn.base)}}
        ]
    });
    {
        let mut routes = routes.lock().unwrap();
        routes.insert(
            "/api/records/11".into(),
            (200, metadata.to_string().into_bytes()),
        );
        // Zenodo redirects a concept's latest version to its record.
        routes.insert(
            "/api/records/40/versions/latest".into(),
            (301, b"/api/records/11".to_vec()),
        );
        routes.insert(
            "/api/records/11/files/data.csv/content".into(),
            (200, data.clone()),
        );
    }
    cdn_routes
        .lock()
        .unwrap()
        .insert("/files/other.csv".into(), (200, other.clone()));
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    let api_url = format!("{}/api", api.base);
    let env = [
        ("PROJR_ZENODO_API", api_url.as_str()),
        ("ZENODO_TOKEN", "zen-secret"),
    ];

    // A selected file from a record.
    consumer(
        &root,
        "{record: 11, files: [data.csv]}",
        "{study: {cue: if-change}}",
    );
    success(proj(&root, &["build"], &env));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), data);
    assert!(!root.join("input/other.csv").exists());
    assert_eq!(record(&root)["remote"], "zenodo:study");
    assert_eq!(record(&root)["version"], "11");
    for (path, authorization) in api.requests() {
        assert_eq!(
            authorization.as_deref(),
            Some("Bearer zen-secret"),
            "{path}"
        );
    }
    let log = fs::read_to_string(root.join(".projr/BUILDLOG.md")).unwrap();
    assert!(!log.contains(&api.base) && !log.contains("zen-secret"));

    // A tagged record also needs only the metadata check.
    let mut saved = record(&root);
    saved["files"]["data.csv"] = format!("md5:{}", md5(&data)).into();
    fs::write(root.join(".projr/source/raw-data.json"), saved.to_string()).unwrap();
    let before = api.requests().len();
    success(proj(&root, &["build"], &env));
    let after = api.requests();
    assert_eq!(after.len(), before + 1, "metadata only");
    assert_eq!(after.last().unwrap().0, "/api/records/11");

    // A previous ZIP member can match its own record but not the selected file.
    fs::write(root.join("input/data.csv"), b"member").unwrap();
    saved["files"]["data.csv"] =
        format!("sha256:{}", proj::manifest_store::sha256_hex(b"member")).into();
    fs::write(root.join(".projr/source/raw-data.json"), saved.to_string()).unwrap();
    success(proj(&root, &["build"], &env));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), data);

    // Without a published checksum a tagged record cannot prove the selection.
    let mut unchecked = metadata.clone();
    unchecked["files"][0]
        .as_object_mut()
        .unwrap()
        .remove("checksum");
    let set_metadata = |value: &serde_json::Value| {
        routes.lock().unwrap().insert(
            "/api/records/11".into(),
            (200, value.to_string().into_bytes()),
        );
    };
    set_metadata(&unchecked);
    saved["files"]["data.csv"] = format!("md5:{}", md5(&data)).into();
    fs::write(root.join(".projr/source/raw-data.json"), saved.to_string()).unwrap();
    let before = api.requests().len();
    success(proj(&root, &["build"], &env));
    assert_eq!(api.requests().len(), before + 2);
    set_metadata(&metadata);

    // A changed file selection on the same record is downloaded.
    consumer(
        &root,
        "{record: 11, files: [data.csv, other.csv]}",
        "{study: {cue: if-change}}",
    );
    success(proj(&root, &["build"], &env));
    assert_eq!(fs::read(root.join("input/other.csv")).unwrap(), other);

    let mut saved = record(&root);
    saved["files"]["data.csv"] = format!("md5:{}", md5(&data)).into();
    fs::write(root.join(".projr/source/raw-data.json"), saved.to_string()).unwrap();
    // Repeating one name cannot stand in for the other file in a two-file pin.
    consumer(
        &root,
        "{record: 11, files: [data.csv, data.csv]}",
        "{study: {cue: if-change}}",
    );
    fs::remove_file(root.join("seen.txt")).unwrap();
    let before = api.requests().len();
    let error = failure(proj(&root, &["build"], &env));
    assert!(error.contains("data.csv"), "{error}");
    assert_eq!(api.requests().len(), before);
    assert!(!root.join("seen.txt").exists());
    assert_eq!(record(&root), saved);
    assert_eq!(fs::read(root.join("input/other.csv")).unwrap(), other);

    // Extraction changes no filenames when the narrower selection has no ZIP.
    consumer(
        &root,
        "{record: 11, files: [data.csv], extract: true}",
        "{study: {cue: if-change}}",
    );
    success(proj(&root, &["build"], &env));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), data);
    assert!(!root.join("input/other.csv").exists());

    // projr treats an empty list as all files, even after a one-file selection.
    let mut saved = record(&root);
    saved["files"]["data.csv"] = format!("md5:{}", md5(&data)).into();
    fs::write(root.join(".projr/source/raw-data.json"), saved.to_string()).unwrap();
    consumer(&root, "{record: 11, files: []}", "study");
    success(proj(&root, &["source", "--remote", "zenodo:study"], &env));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), data);
    assert_eq!(fs::read(root.join("input/other.csv")).unwrap(), other);
    assert_eq!(record(&root)["files"].as_object().unwrap().len(), 2);

    // A concept follows the latest version; a file on another host gets no token.
    fs::remove_dir_all(root.join("input")).unwrap();
    consumer(&root, "{concept: 40}", "study");
    success(proj(&root, &["build"], &env));
    assert_eq!(fs::read(root.join("input/other.csv")).unwrap(), other);
    assert_eq!(record(&root)["version"], "11");
    assert!(
        cdn.requests()
            .iter()
            .all(|(_, authorization)| authorization.is_none())
    );

    // A checksum mismatch fails before hooks and changes nothing.
    fs::remove_dir_all(root.join("input")).unwrap();
    fs::remove_file(root.join("seen.txt")).unwrap();
    cdn_routes
        .lock()
        .unwrap()
        .insert("/files/other.csv".into(), (200, b"tampered".to_vec()));
    let error = failure(proj(&root, &["build"], &env));
    assert!(error.contains("checksum mismatch for other.csv"), "{error}");
    assert!(!error.contains(&cdn.base), "{error}");
    assert!(!root.join("seen.txt").exists() && !root.join("input/other.csv").exists());

    // Metadata redirected off the API origin is refused before contacting it.
    let away = Server::start(Arc::new(Mutex::new(Routes::new())));
    routes.lock().unwrap().insert(
        "/api/records/12".into(),
        (302, format!("{}/api/records/12", away.base).into_bytes()),
    );
    consumer(&root, "{record: 12}", "study");
    let error = failure(proj(&root, &["build"], &env));
    assert!(error.contains("outside its API"), "{error}");
    assert!(away.requests().is_empty());

    // A missing requested file is named.
    consumer(&root, "{record: 11, files: [absent.csv]}", "study");
    let error = failure(proj(&root, &["build"], &env));
    assert!(error.contains("has no absent.csv"), "{error}");
}

#[test]
fn drafts_need_a_token_and_api_hosted_files() {
    let routes = Arc::new(Mutex::new(Routes::new()));
    let api = Server::start(routes.clone());
    let data = b"draft data".to_vec();
    let draft = |link: String| {
        serde_json::json!({
            "id": 9, "submitted": false,
            "files": [{"filename": "x.csv", "checksum": md5(&data), "links": {"download": link}}]
        })
        .to_string()
        .into_bytes()
    };
    {
        let mut routes = routes.lock().unwrap();
        routes.insert(
            "/api/deposit/depositions/9".into(),
            (200, draft(format!("{}/api/files/bucket/x.csv", api.base))),
        );
        routes.insert("/api/files/bucket/x.csv".into(), (200, data.clone()));
    }
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    let api_url = format!("{}/api", api.base);
    consumer(&root, "{draft: 9, token: lab}", "study");

    let error = failure(proj(
        &root,
        &["build"],
        &[("PROJR_ZENODO_API", api_url.as_str())],
    ));
    assert!(error.contains("ZENODO_TOKEN_LAB"), "{error}");
    assert!(api.requests().is_empty());

    let env = [
        ("PROJR_ZENODO_API", api_url.as_str()),
        ("ZENODO_TOKEN_LAB", "lab-secret"),
    ];
    success(proj(&root, &["build"], &env));
    assert_eq!(fs::read(root.join("input/x.csv")).unwrap(), data);
    assert_eq!(record(&root)["version"], "draft:9");
    assert!(
        api.requests()
            .iter()
            .all(|(_, authorization)| authorization.as_deref() == Some("Bearer lab-secret"))
    );

    // A draft is never reused without downloading (it can change).
    let before = api.requests().len();
    success(proj(&root, &["source", "--cue", "if-change"], &env));
    assert_eq!(api.requests().len(), before + 2);

    // A draft download URL outside the API is refused before any token leaves.
    let away = Server::start(Arc::new(Mutex::new(Routes::new())));
    routes.lock().unwrap().insert(
        "/api/deposit/depositions/9".into(),
        (200, draft(format!("{}/api/files/bucket/x.csv", away.base))),
    );
    let error = failure(proj(&root, &["source", "--cue", "always"], &env));
    assert!(error.contains("invalid file download URL"), "{error}");
    assert!(away.requests().is_empty());
}

#[test]
fn zenodo_configuration_is_validated() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    for (remote, source, message) in [
        ("{}", "study", "exactly one of record, concept or draft"),
        ("{record: 1, concept: 2}", "study", "exactly one"),
        ("{record: abc}", "study", "digits"),
        ("{record: 1, files: [../x]}", "study", "files"),
        ("{record: 1, token: ghp_abc}", "study", "credential name"),
        ("{record: 1, url: x}", "study", "unknown field"),
        (
            "{record: 1}",
            "{study: {version: \"1.0.0\"}}",
            "version must be latest",
        ),
        (
            "{record: 1}",
            "{study: {content: {raw-data: x}}}",
            "no labels to map",
        ),
    ] {
        consumer(&root, remote, source);
        let error = failure(proj(&root, &["build"], &[]));
        assert!(error.contains(message), "{remote} {source}: {error}");
        assert!(!root.join("seen.txt").exists());
    }
    consumer(&root, "{record: 1}", "[]\n  dest: [zenodo:study]");
    let error = failure(proj(&root, &["build"], &[]));
    assert!(error.contains("read-only zenodo remote"), "{error}");
}

#[test]
fn restore_fetches_the_recorded_record_when_no_archive_exists() {
    let routes = Arc::new(Mutex::new(Routes::new()));
    let api = Server::start(routes.clone());
    let data = b"a,b\n1,2\n".to_vec();
    let listing = |id: u32, bytes: &[u8]| {
        serde_json::json!({
            "id": id,
            "files": [{"key": "data.csv", "checksum": format!("md5:{}", md5(bytes)),
                       "links": {"self": format!("{}/api/records/{id}/files/data.csv/content", api.base)}}]
        })
        .to_string()
        .into_bytes()
    };
    {
        let mut routes = routes.lock().unwrap();
        routes.insert("/api/records/11".into(), (200, listing(11, &data)));
        routes.insert(
            "/api/records/40/versions/latest".into(),
            (301, b"/api/records/11".to_vec()),
        );
        routes.insert(
            "/api/records/11/files/data.csv/content".into(),
            (200, data.clone()),
        );
    }
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    let api_url = format!("{}/api", api.base);
    let env = [("PROJR_ZENODO_API", api_url.as_str())];
    consumer(&root, "{concept: 40}", "study");
    success(proj(&root, &["build"], &env));
    let log = fs::read_to_string(root.join(".projr/BUILDLOG.md")).unwrap();
    assert!(log.contains("zenodo:study"), "{log}");

    // A newer version of the concept appears; restore still wants record 11.
    routes.lock().unwrap().insert(
        "/api/records/40/versions/latest".into(),
        (301, b"/api/records/12".to_vec()),
    );
    fs::remove_dir_all(root.join("input")).unwrap();
    let before = api.requests().len();
    success(proj(&root, &["restore"], &env));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), data);
    let paths: Vec<String> = api.requests()[before..]
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    assert_eq!(
        paths,
        ["/api/records/11", "/api/records/11/files/data.csv/content"]
    );

    // Matching files need no network access at all.
    let before = api.requests().len();
    success(proj(&root, &["restore"], &env));
    assert_eq!(api.requests().len(), before);

    // Bytes that pass Zenodo's own checksum but not the build manifest are refused,
    // leaving the destination untouched.
    let changed = b"a,b\n3,4\n".to_vec();
    {
        let mut routes = routes.lock().unwrap();
        routes.insert("/api/records/11".into(), (200, listing(11, &changed)));
        routes.insert(
            "/api/records/11/files/data.csv/content".into(),
            (200, changed.clone()),
        );
    }
    fs::write(root.join("input/data.csv"), b"local edit").unwrap();
    let error = failure(proj(&root, &["restore", "--clear"], &env));
    assert!(
        error.contains("Zenodo 11 files for raw-data do not match the build manifest"),
        "{error}"
    );
    assert!(!error.contains(&api.base), "{error}");
    assert_eq!(
        fs::read(root.join("input/data.csv")).unwrap(),
        b"local edit"
    );

    // An explicit destination never falls back to Zenodo.
    let error = failure(proj(
        &root,
        &["restore", "--clear", "--destination", "local:missing"],
        &env,
    ));
    assert!(error.contains("Unknown local remote"), "{error}");
}

#[test]
fn restore_of_a_recorded_draft_needs_the_same_draft_and_a_token() {
    let routes = Arc::new(Mutex::new(Routes::new()));
    let api = Server::start(routes.clone());
    let data = b"draft data".to_vec();
    {
        let mut routes = routes.lock().unwrap();
        routes.insert(
            "/api/deposit/depositions/9".into(),
            (
                200,
                serde_json::json!({
                    "id": 9, "submitted": false,
                    "files": [{"filename": "x.csv", "checksum": md5(&data),
                               "links": {"download": format!("{}/api/files/bucket/x.csv", api.base)}}]
                })
                .to_string()
                .into_bytes(),
            ),
        );
        routes.insert("/api/files/bucket/x.csv".into(), (200, data.clone()));
    }
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    let api_url = format!("{}/api", api.base);
    let env = [
        ("PROJR_ZENODO_API", api_url.as_str()),
        ("ZENODO_TOKEN", "zen-secret"),
    ];
    consumer(&root, "{draft: 9}", "study");
    success(proj(&root, &["build"], &env));
    fs::remove_dir_all(root.join("input")).unwrap();

    // Without the token the draft cannot be read.
    let error = failure(proj(
        &root,
        &["restore"],
        &[("PROJR_ZENODO_API", api_url.as_str())],
    ));
    assert!(error.contains("ZENODO_TOKEN"), "{error}");
    assert!(!root.join("input/x.csv").exists());

    success(proj(&root, &["restore"], &env));
    assert_eq!(fs::read(root.join("input/x.csv")).unwrap(), data);

    // A configuration that now names another draft is not the recorded origin.
    fs::remove_dir_all(root.join("input")).unwrap();
    consumer(&root, "{draft: 10}", "study");
    let before = api.requests().len();
    let error = failure(proj(&root, &["restore"], &env));
    assert!(error.contains("Cannot resolve Git origin"), "{error}");
    assert!(!error.contains(&api.base), "{error}");
    assert_eq!(api.requests().len(), before);
}

#[test]
fn source_current_uses_recorded_origins_only_when_every_label_has_one() {
    let routes = Arc::new(Mutex::new(Routes::new()));
    let api = Server::start(routes.clone());
    let data = b"x\n".to_vec();
    {
        let mut routes = routes.lock().unwrap();
        routes.insert(
            "/api/records/11".into(),
            (
                200,
                serde_json::json!({
                    "id": 11,
                    "files": [{"key": "data.csv", "checksum": format!("md5:{}", md5(&data)),
                               "links": {"self": format!("{}/api/records/11/files/data.csv/content", api.base)}}]
                })
                .to_string()
                .into_bytes(),
            ),
        );
        routes.insert(
            "/api/records/11/files/data.csv/content".into(),
            (200, data.clone()),
        );
    }
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join("consumer");
    let api_url = format!("{}/api", api.base);
    let env = [("PROJR_ZENODO_API", api_url.as_str())];
    consumer(&root, "{record: 11}", "study");
    // A second raw label that the build did not fetch from Zenodo.
    let config = fs::read_to_string(root.join("_projr.yml")).unwrap();
    fs::write(
        root.join("_projr.yml"),
        config.replace(
            "  raw-data: {path: input}\n",
            "  raw-data: {path: input}\n  raw-extra: {path: extra}\n",
        ),
    )
    .unwrap();
    fs::create_dir_all(root.join("extra")).unwrap();
    fs::write(root.join("extra/notes.txt"), b"local").unwrap();
    success(proj(&root, &["build"], &env));
    fs::remove_dir_all(root.join("input")).unwrap();
    fs::remove_dir_all(root.join("extra")).unwrap();

    // raw-extra has no recorded origin, so the archive's own error is reported.
    let before = api.requests().len();
    let error = failure(proj(&root, &["source", "--version", "current"], &env));
    assert!(error.contains("Cannot resolve Git origin"), "{error}");
    assert_eq!(api.requests().len(), before);
    assert!(!root.join("input").exists());

    // Selecting only the Zenodo label restores it through proj source.
    success(proj(
        &root,
        &["source", "--version", "current", "--label", "raw-data"],
        &env,
    ));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), data);
}

#[test]
fn restore_uses_native_json_origin_with_only_the_active_named_credential() {
    restore_native_origin(false);
}

#[test]
fn restore_refuses_recorded_cas_before_zenodo_fallback() {
    restore_native_origin(true);
}

fn restore_native_origin(recorded_cas: bool) {
    let routes = Arc::new(Mutex::new(Routes::new()));
    let api = Server::start(routes.clone());
    let data = b"recorded input".to_vec();
    let metadata = serde_json::json!({
        "id": 11,
        "files": [{"key": "data.csv", "checksum": format!("md5:{}", md5(&data)),
                   "links": {"self": format!("{}/api/data.csv", api.base)}}]
    });
    routes.lock().unwrap().insert(
        "/api/records/11".into(),
        (200, metadata.to_string().into_bytes()),
    );
    routes
        .lock()
        .unwrap()
        .insert("/api/data.csv".into(), (200, data.clone()));
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    consumer(
        &root,
        "{record: 12, files: other.csv, token: active}",
        "study",
    );
    fs::write(
        root.join("manifest.csv"),
        format!(
            "label,fn,version,hash\nraw-data,data.csv,v1.2.3,{}\n",
            md5(&data)
        ),
    )
    .unwrap();
    fs::create_dir_all(root.join(".projr/builds")).unwrap();
    let mut record = serde_json::json!({
        "version":"v1.2.3", "destinations":[],
        "raw_sources":{"raw-data":{"remote":"zenodo:study","version":"11"}},
        "yml":{"remotes":{"zenodo":{"study":{"record":11,"files":"data.csv","token":"historic","prefix":"demo"}}}}
    });
    if recorded_cas {
        record["yml"]["remotes"]["github"] =
            serde_json::json!({"archive":{"structure":"cas","manifest-style":"tree"}});
    }
    fs::write(root.join(".projr/builds/v1.2.3.json"), record.to_string()).unwrap();
    let api_url = format!("{}/api", api.base);
    let env = [
        ("PROJR_ZENODO_API", api_url.as_str()),
        ("ZENODO_TOKEN_ACTIVE", "fixture-active"),
        ("GITHUB_API_URL", api.base.as_str()),
    ];
    if recorded_cas {
        fs::create_dir(root.join("input")).unwrap();
        let file = root.join("input/data.csv");
        fs::write(&file, "edited").unwrap();
        let result = proj(&root, &["restore", "--clear"], &env);
        assert_eq!(fs::read(file).unwrap(), b"edited");
        assert!(api.requests().is_empty());
        let error = failure(result);
        assert!(error.contains("snapshot"), "{error}");
        return;
    }
    success(proj(&root, &["restore"], &env));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), data);
    assert_eq!(
        api.requests()[0],
        (
            "/api/records/11".to_owned(),
            Some("Bearer fixture-active".to_owned())
        )
    );
}
