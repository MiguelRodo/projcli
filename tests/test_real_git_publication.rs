//! Real local Git repositories: no hosting account, remote service or credentials.
use proj::git::{GitProvider, SystemGit};
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const TARGET: &str = "refs/heads/reviewed-fixture";

struct Fixture {
    _temporary: tempfile::TempDir,
    root: PathBuf,
    upstream: PathBuf,
    global: PathBuf,
}

impl Fixture {
    fn new(push: bool) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("project with spaces");
        let upstream = temporary.path().join("bare upstream.git");
        let global = temporary.path().join("empty-git-config");
        fs::create_dir(&root).unwrap();
        fs::write(&global, "").unwrap();
        let fixture = Self {
            _temporary: temporary,
            root,
            upstream,
            global,
        };
        fixture.git_at(&fixture.root, &["init", "-b", "analysis-fixture"]);
        fixture.git_at(
            &fixture.root,
            &["init", "--bare", fixture.upstream.to_str().unwrap()],
        );
        for (key, value) in [
            ("user.name", "Fixture"),
            ("user.email", "fixture@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
        ] {
            fixture.git(&["config", key, value]);
        }
        fs::write(
            fixture.root.join("_projr.yml"),
            format!(
                r#"directories:
  cache: {{path: cache}}
  output: {{path: released, ignore: []}}
build:
  scripts: [analysis.py]
  git: {{commit: true, push: {push}}}
  restrictions:
    not_behind: false
"#
            ),
        )
        .unwrap();
        fs::write(fixture.root.join("VERSION"), b"v1.2.3-4\n").unwrap();
        fs::write(fixture.root.join(".gitignore"), b"cache/\n").unwrap();
        fs::create_dir(fixture.root.join("released")).unwrap();
        fs::write(
            fixture.root.join("released/previous.csv"),
            b"previous\n21\n",
        )
        .unwrap();
        fs::write(
            fixture.root.join("analysis.py"),
            r#"import json, os, subprocess
from pathlib import Path
result=json.loads(subprocess.check_output([os.environ['PROJCLI_TEST_BINARY'],
    '--machine','path','get','--label','output','results.csv'],text=True))
target=Path(result['result']['path'])
target.parent.mkdir(parents=True,exist_ok=True)
target.write_bytes(b'result\n84\n')
if os.environ['PROJCLI_TEST_FAIL_ANALYSIS']=='1':
    raise RuntimeError('DELIBERATE-ANALYSIS-FAILURE')
"#,
        )
        .unwrap();
        fixture.git(&["add", "-A"]);
        fixture.git(&["commit", "-m", "initial fixture"]);
        fixture.git(&[
            "remote",
            "add",
            "fixture-upstream",
            fixture.upstream.to_str().unwrap(),
        ]);
        // Seed main as a sentinel, then track a differently named non-main ref.
        fixture.git(&["push", "fixture-upstream", "HEAD:refs/heads/main"]);
        fixture.git(&[
            "push",
            "--set-upstream",
            "fixture-upstream",
            &format!("HEAD:{TARGET}"),
        ]);
        fixture
    }

    fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        // Remove inherited repository, index, object, config and credential routing.
        // Enumerate keys only for removal; never mutate the parallel test process.
        for (key, _) in std::env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
            {
                command.env_remove(key);
            }
        }
        for key in [
            "GITHUB_PAT",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "SSH_ASKPASS",
            "SSH_AUTH_SOCK",
            "PROJCLI_GIT_TOKEN",
            "PROJCLI_GIT_TOKEN_OVERRIDE",
            "PROJCLI_TEST_PROVIDER_ROOT",
            "PROJCLI_TEST_PROVIDER_MESSAGE",
            proj::PROJECT_ROOT_ENV,
            proj::RUN_CONTEXT_ENV,
            "PROJR_PROFILE",
            "STUDY_MODE",
            "QUARTO_PROFILE",
            "RENV_PROFILE",
            "RENV_PATHS_RENV",
            "RENV_PATHS_LOCKFILE",
            "PROJR_CLEAR_OUTPUT",
        ] {
            command.env_remove(key);
        }
        command
            .current_dir(&self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_SYSTEM", &self.global)
            .env("GIT_CONFIG_GLOBAL", &self.global)
            .env("GIT_CONFIG_COUNT", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "file");
        command
    }

    fn provider_commit(&self, message: &str) {
        let output = self
            .command(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "provider_commit_in_isolated_child",
                "--nocapture",
            ])
            .env("PROJCLI_TEST_PROVIDER_ROOT", &self.root)
            .env("PROJCLI_TEST_PROVIDER_MESSAGE", message)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_at(&self, directory: &Path, args: &[&str]) -> Vec<u8> {
        let output = self
            .command("git")
            .current_dir(directory)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn git(&self, args: &[&str]) -> Vec<u8> {
        self.git_at(&self.root, args)
    }

    fn text(&self, args: &[&str]) -> String {
        String::from_utf8(self.git(args)).unwrap().trim().to_owned()
    }

    fn assert_upstream_refs(&self, main: &str, target: &str) {
        let output = self.git_at(
            &self.upstream,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
            ],
        );
        let refs = String::from_utf8(output).unwrap();
        let mut actual = refs.lines().map(str::to_owned).collect::<Vec<_>>();
        let mut expected = vec![
            format!("{TARGET} {target}"),
            format!("refs/heads/main {main}"),
        ];
        actual.sort();
        expected.sort();
        assert_eq!(actual, expected);
    }

    fn replay(&self, name: &str, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_proj"))
            .args(["--machine", "--project"])
            .arg(&self.root)
            .args(["reproduce", "--path"])
            .arg(
                self.root
                    .parent()
                    .unwrap()
                    .canonicalize()
                    .unwrap()
                    .join(name),
            )
            .args(args)
            .env("PROJCLI_TEST_BINARY", env!("CARGO_BIN_EXE_proj"))
            .env("PROJCLI_TEST_FAIL_ANALYSIS", "0")
            .output()
            .unwrap()
    }

    fn build(&self, fail_analysis: bool) -> Output {
        self.build_with_args(fail_analysis, &[])
    }

    fn build_with_args(&self, fail_analysis: bool, args: &[&str]) -> Output {
        let output = self
            .command(env!("CARGO_BIN_EXE_proj"))
            .args(["--machine", "--non-interactive", "--project"])
            .arg(&self.root)
            .args(["build", "--description", "real local Git witness"])
            .args(args)
            .env("PROJCLI_TEST_BINARY", env!("CARGO_BIN_EXE_proj"))
            .env(
                "PROJCLI_TEST_FAIL_ANALYSIS",
                if fail_analysis { "1" } else { "0" },
            )
            .output()
            .unwrap();
        let envelope: serde_json::Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stdout)));
        assert_eq!(envelope["protocol_version"], 1);
        assert_eq!(envelope["ok"], output.status.success());
        if !output.status.success() {
            assert_eq!(envelope["error"]["code"], "command_failed");
        }
        output
    }

    fn pending_receipt(&self) -> (String, serde_json::Value) {
        let pending: Vec<_> = fs::read_dir(self.root.join(".projr/attempts"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .ends_with(".git.json")
            })
            .filter(|path| {
                !self
                    .command("git")
                    .args(["ls-files", "--error-unmatch", "--"])
                    .arg(path.strip_prefix(&self.root).unwrap())
                    .output()
                    .unwrap()
                    .status
                    .success()
            })
            .collect();
        assert_eq!(pending.len(), 1);
        let name = pending[0].file_name().unwrap().to_str().unwrap().to_owned();
        let bytes = fs::read(&pending[0]).unwrap();
        let receipt: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let id = receipt["attempt_id"].as_str().unwrap();
        let snapshot = format!(".projr/attempts/{id}.json");
        let committed = self.git(&["show", &format!("HEAD:./{snapshot}")]);
        assert_eq!(fs::read(self.root.join(&snapshot)).unwrap(), committed);
        assert_eq!(
            receipt["snapshot_hash"],
            blake3::hash(&committed).to_hex().as_str()
        );
        (name, receipt)
    }

    fn assert_pending_git_state(&self, version_dirty: bool) {
        let (name, receipt) = self.pending_receipt();
        let reference = &receipt["final_outputs"]["rows"];
        let csv = reference["file"].as_str().unwrap();
        let bytes = fs::read(self.root.join(".projr/attempts").join(csv)).unwrap();
        assert_eq!(reference["bytes"], bytes.len());
        assert_eq!(reference["blake3"], blake3::hash(&bytes).to_hex().as_str());
        assert!(!proj::manifest_csv::decode(&bytes).unwrap().is_empty());
        let mut expected = vec![
            format!("?? .projr/attempts/{name}"),
            format!("?? .projr/attempts/{csv}"),
        ];
        if version_dirty {
            expected.push(" M VERSION".into());
        }
        expected.sort();
        // Preserve initial whitespace in exact porcelain records.
        let mut actual: Vec<String> =
            String::from_utf8(self.git(&["status", "--porcelain", "--untracked-files=all"]))
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect();
        actual.sort();
        assert_eq!(actual, expected);
    }

    fn assert_release_files(&self) {
        let expected = b"result\n84\n";
        assert_eq!(
            fs::read(self.root.join("released/results.csv")).unwrap(),
            expected
        );
        assert_eq!(
            fs::read(self.root.join(".projr/v1.2.4/output/results.csv")).unwrap(),
            expected
        );
        let root = self.root.canonicalize().unwrap();
        let rows = proj::manifest_store::read_project(camino::Utf8Path::from_path(&root).unwrap())
            .unwrap();
        assert!(rows.iter().any(|row| row.label == "output"
            && row.r#fn == "results.csv"
            && row.version == "v1.2.4"
            && row.hash == "a70ebd90b8339a208d1573da9c1a700f"));
        assert_eq!(
            fs::read(self.root.join("released/previous.csv")).unwrap(),
            b"previous\n21\n"
        );
    }

    /// Add an ordinary local archive outside the project and commit it.
    fn with_local_destination(&self) -> PathBuf {
        self.with_local_content("[output]")
    }

    /// Like `with_local_destination`, with the given destination content.
    fn with_local_content(&self, content: &str) -> PathBuf {
        // A canonical path: macOS temporary directories sit behind the /var link.
        let delivery = self
            .root
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join("delivery");
        fs::create_dir(&delivery).unwrap();
        let config = fs::read_to_string(self.root.join("_projr.yml")).unwrap();
        fs::write(
            self.root.join("_projr.yml"),
            config.replace("  restrictions:\n", "  dest: [delivery]\n  restrictions:\n")
                + &format!(
                    "remotes:\n  local:\n    delivery:\n      path: {}\n      content: {content}\n",
                    serde_json::to_string(delivery.to_str().unwrap()).unwrap()
                ),
        )
        .unwrap();
        self.git(&["add", "-A"]);
        self.git(&["commit", "-m", "add a local destination"]);
        self.git(&["push", "fixture-upstream", &format!("HEAD:{TARGET}")]);
        delivery
    }

    /// Leave an empty archive writable for preflight, then deny the post-push send.
    #[cfg(unix)]
    fn build_with_read_only_delivery(&self, content: &str) -> (PathBuf, Output) {
        let script = self.root.join("analysis.py");
        let analysis = fs::read_to_string(&script).unwrap();
        fs::write(
            &script,
            analysis + "\n(Path(__file__).resolve().parents[1] / 'delivery').chmod(0o555)\n",
        )
        .unwrap();
        let delivery = self.with_local_content(content);
        let result = self.build_restoring_permissions(&delivery);
        (delivery, result)
    }

    #[cfg(unix)]
    fn build_restoring_permissions(&self, delivery: &Path) -> Output {
        let permissions = fs::metadata(delivery).unwrap().permissions();
        let result = self.build(false);
        fs::set_permissions(delivery, permissions).unwrap();
        result
    }

    /// Runs `proj publish retry`.
    fn retry(&self) -> Output {
        self.command(env!("CARGO_BIN_EXE_proj"))
            .args(["--non-interactive", "--project"])
            .arg(&self.root)
            .args(["publish", "retry"])
            .output()
            .unwrap()
    }

    /// The single pending-publication receipt.
    fn pending_file(&self) -> PathBuf {
        let entries: Vec<_> = fs::read_dir(self.root.join(".projr/pending-publications"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(entries.len(), 1, "{entries:?}");
        entries[0].join("publication.json")
    }

    fn pending_publication(&self) -> serde_json::Value {
        serde_json::from_slice(&fs::read(self.pending_file()).unwrap()).unwrap()
    }

    fn assert_local_release(&self) {
        self.assert_release_files();
        assert_eq!(
            self.git(&["show", "HEAD:released/results.csv"]),
            b"result\n84\n"
        );
        assert_eq!(self.git(&["show", "HEAD:VERSION"]), b"v1.2.4\n");
        assert_eq!(
            self.git(&["show", "HEAD:.projr/manifests/output/versions.csv"]),
            fs::read(self.root.join(".projr/manifests/output/versions.csv")).unwrap()
        );
    }
}

#[test]
fn actual_push_uses_only_the_configured_non_main_upstream_and_remains_optional() {
    for push in [false, true] {
        let fixture = Fixture::new(push);
        let initial = fixture.text(&["rev-parse", "HEAD"]);
        let result = fixture.build(false);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let released = fixture.text(&["rev-parse", "HEAD"]);
        assert_ne!(released, initial);
        assert_eq!(
            fixture.text(&["rev-list", "--count", &format!("{initial}..HEAD")]),
            "1"
        );
        assert_eq!(
            fixture.text(&["symbolic-ref", "--short", "HEAD"]),
            "analysis-fixture"
        );
        fixture.assert_upstream_refs(&initial, if push { &released } else { &initial });
        if push {
            assert_eq!(
                fixture.git_at(
                    &fixture.upstream,
                    &["show", &format!("{TARGET}:released/results.csv")]
                ),
                b"result\n84\n"
            );
        }
        fixture.assert_local_release();
        assert_eq!(
            fs::read(fixture.root.join("VERSION")).unwrap(),
            b"v1.2.4-1\n"
        );
        fixture.assert_pending_git_state(true);
    }
}

#[test]
fn production_git_commit_ignores_untracked_credential_files() {
    let fixture = Fixture::new(false);
    fs::create_dir(fixture.root.join("nested")).unwrap();
    let script = fixture.root.join("analysis.py");
    fs::write(
        &script,
        fs::read_to_string(&script).unwrap()
            + "\nfor name in ['.Renviron', '.env', '.env.local', '.httr-oauth', 'nested/.env', '.env.example']:\n    Path(name).write_bytes(b'fixture')\n",
    )
    .unwrap();
    fs::write(fixture.root.join(".env.local"), "already tracked").unwrap();
    fixture.git(&["add", "analysis.py", ".env.local"]);
    fixture.git(&["commit", "-m", "configure fixture outputs"]);
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let tracked = fixture.text(&["ls-tree", "-r", "--name-only", "HEAD"]);
    for name in [".Renviron", ".env", ".httr-oauth", "nested/.env"] {
        assert!(fixture.root.join(name).is_file(), "{name}");
        assert!(!tracked.lines().any(|line| line == name), "{name}");
    }
    for name in [".env.local", ".env.example"] {
        assert_eq!(fixture.git(&["show", &format!("HEAD:{name}")]), b"fixture");
    }
}

#[test]
fn rotating_local_archives_keep_both_releases_ignored_without_hiding_siblings() {
    for template in ["@version", "@uuid", "@branch", "[team]-@branching-@version"] {
        assert_rotating_archive(template, None, false);
    }
}

#[test]
fn inherited_projr_version_rule_keeps_the_previous_archive_out_of_git() {
    assert_rotating_archive("@version", Some("/store/v[0-9]*/**"), false);
}

#[test]
fn inherited_projr_uuid_rule_keeps_the_previous_archive_out_of_git() {
    let hex = "[0-9a-f]";
    let rule = format!(
        "/store/{}-{}-4{}-[89ab]{}-{}/**",
        hex.repeat(8),
        hex.repeat(4),
        hex.repeat(3),
        hex.repeat(3),
        hex.repeat(12)
    );
    assert_rotating_archive("@uuid", Some(&rule), false);
}

#[test]
fn rotating_archive_keeps_prior_payload_out_of_git_with_bom_before_managed_block() {
    assert_rotating_archive("@version", None, true);
}

fn assert_rotating_archive(template: &str, inherited: Option<&str>, bom: bool) {
    let f = Fixture::new(false);
    let store = f.root.join("store");
    fs::create_dir(&store).unwrap();
    fs::write(store.join("README"), "tracked").unwrap();
    fs::create_dir(f.root.join("input")).unwrap();
    fs::write(f.root.join("input/prior.csv"), "prior release").unwrap();
    fs::write(
        f.root.join(".gitignore"),
        if bom {
            "\u{feff}# Start of projr section\nother/v1.2.3/**\n# End of projr section\ninput/\nmanual/\n"
        } else {
            "input/\n# Start of projr section\nother/v1.2.3/**\n# End of projr section\nmanual/\n"
        },
    )
    .unwrap();
    fs::write(f.root.join(".Rbuildignore"), "").unwrap();
    fs::write(f.root.join("start.py"),
            "from pathlib import Path\np = Path('store/v1notes')\np.mkdir(exist_ok=True)\n(p / 'new.txt').write_text('new sibling')\n").unwrap();
    fs::write(
        f.root.join("_projr.yml"),
        format!(
            "directories: {{raw-data: {{path: input}}}}
build:
  scripts: []
  hooks: {{pre: [start.py]}}
  git: {{commit: true, push: false}}
  restrictions: {{not_behind: false, not_behind_remote: false}}
  dest: [arch]
remotes:
  local:
    arch: {{path: 'store/{template}', structure: archive, content: [raw-data]}}
"
        ),
    )
    .unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "select rotating archive"]);
    let mut archives = Vec::new();
    for version in ["v1.2.4", "v1.2.5"] {
        if version == "v1.2.5" && template == "@branch" {
            f.git(&["checkout", "-b", "second/branch"]);
        }
        if version == "v1.2.5"
            && let Some(rule) = inherited
        {
            let concrete = format!("store/{}/**", archives[0]);
            let path = f.root.join(".gitignore");
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.lines().any(|line| line == concrete));
            fs::write(
                path,
                text.replace(&concrete, &format!("{rule}\n/store/nomatch*/**")),
            )
            .unwrap();
            let prior = format!("store/{}/raw-data/v1.2.4/prior.csv", archives[0]);
            f.git(&["check-ignore", "-q", &prior]);
            f.git(&["add", "-A"]);
            f.git(&["commit", "-m", "Use projr 0.27.0 managed archive rules"]);
            f.git(&["check-ignore", "-q", &prior]);
        }
        let result = f.build(false);
        assert!(
            result.status.success(),
            "{template}: {}",
            String::from_utf8_lossy(&result.stdout)
        );
        let folder = fs::read_dir(&store)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .find(|name| {
                store
                    .join(name)
                    .join(format!("raw-data/{version}/prior.csv"))
                    .is_file()
            })
            .unwrap();
        assert!(!archives.contains(&folder));
        archives.push(folder);
        assert_eq!(
            f.text(&["ls-tree", "-r", "--name-only", "HEAD", "store"]),
            "store/README\nstore/v1notes/new.txt",
            "{template}"
        );
        let git = fs::read_to_string(f.root.join(".gitignore")).unwrap();
        if bom {
            assert!(git.starts_with("\u{feff}# Start of projr section\n"));
            assert!(git.ends_with("# End of projr section\ninput/\nmanual/\n"));
        }
        assert!(git.lines().any(|line| line == "manual/"));
        assert!(!git.contains("other/v1.2.3/**"));
        assert!(!git.contains("/store/nomatch*/**"));
        let sibling = f
            .command("git")
            .args(["check-ignore", "--no-index", "-q", "store/v1notes/new.txt"])
            .status()
            .unwrap();
        assert_eq!(sibling.code(), Some(1), "{git}");
        let rbuild = fs::read_to_string(f.root.join(".Rbuildignore")).unwrap();
        for (directory, release) in archives.iter().zip(["v1.2.4", "v1.2.5"]) {
            let path = format!("store/{directory}/raw-data/{release}/prior.csv");
            assert_eq!(fs::read(f.root.join(&path)).unwrap(), b"prior release");
            f.git(&["check-ignore", "-q", &path]);
            let rule = format!("^{}$", regex::escape(&format!("store/{directory}")));
            assert_eq!(
                rbuild.lines().filter(|line| *line == rule).count(),
                1,
                "{rbuild}"
            );
        }
    }
}

#[test]
fn empty_local_destinations_cannot_hide_git_attempt_evidence() {
    for structure in ["archive", "cas", "xet"] {
        assert_rejected_empty_store(&format!(
            "path: .projr/attempts\n      structure: {structure}"
        ));
    }
}

#[test]
fn empty_local_destinations_cannot_insert_extra_ignore_lines() {
    for path in ["path: |\n        store", r#"path: "store\rmore""#] {
        assert_rejected_empty_store(path);
    }
}

fn assert_rejected_empty_store(definition: &str) {
    let f = Fixture::new(false);
    let analysis = f.root.join("analysis");
    fs::create_dir(&analysis).unwrap();
    fs::write(
        analysis.join("start.py"),
        "from pathlib import Path\nPath('analysis/ran').touch()\n",
    )
    .unwrap();
    fs::write(
        f.root.join("_projr.yml"),
        format!(
            "directories:
  scripts: {{path: analysis}}
build:
  scripts: []
  hooks: {{pre: [analysis/start.py]}}
  git: {{commit: true, push: false}}
  dest: [arch]
remotes:
  local:
    arch:
      {definition}
"
        ),
    )
    .unwrap();
    fs::write(f.root.join(".Rbuildignore"), "^local$\n").unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "Configure invalid empty destination"]);
    let before = f.text(&["rev-parse", "HEAD"]);
    let result = f.build(false);
    assert!(
        !result.status.success(),
        "{definition}: {}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert_eq!(f.text(&["rev-parse", "HEAD"]), before);
    assert!(!analysis.join("ran").exists(), "{definition}");
    for file in [".gitignore", ".Rbuildignore"] {
        assert_eq!(
            fs::read(f.root.join(file)).unwrap(),
            f.git(&["show", &format!("HEAD:{file}")])
        );
    }
}

#[test]
fn output_disabled_build_keeps_prior_archives_without_ignoring_the_validation_branch() {
    let f = Fixture::new(false);
    fs::write(
        f.root.join("_projr.yml"),
        "directories: {scripts: {path: analysis}}
build:
  scripts: []
  output_run: false
  hooks: {pre: [analysis/start.py]}
  git: {commit: true, push: false}
  dest: [arch, fixed]
remotes:
  local:
    arch: {path: 'store/@branch', content: []}
    fixed: {path: fixed, content: []}
",
    )
    .unwrap();
    fs::create_dir(f.root.join("analysis")).unwrap();
    fs::write(
        f.root.join("analysis/start.py"),
        "from pathlib import Path
p = Path('store/branch')
p.mkdir()
(p / 'new.txt').write_bytes(b'user data')
",
    )
    .unwrap();
    fs::write(
        f.root.join(".gitignore"),
        "# Start of projr section\nstore/previous/**\n# End of projr section\n",
    )
    .unwrap();
    fs::write(f.root.join(".Rbuildignore"), "").unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "Disable sends and retain the prior archive"]);
    fs::create_dir_all(f.root.join("store/previous")).unwrap();
    let prior = "store/previous/private.csv";
    fs::write(f.root.join(prior), b"prior release").unwrap();
    f.git(&["check-ignore", "-q", prior]);

    let result = f.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    let (_, receipt) = f.pending_receipt();
    let id = receipt["attempt_id"].as_str().unwrap();
    let snapshot: serde_json::Value =
        serde_json::from_slice(&f.git(&["show", &format!("HEAD:./.projr/attempts/{id}.json")]))
            .unwrap();
    assert_eq!(snapshot["operations"], serde_json::json!([]));
    assert!(!f.root.join("store/analysis-fixture").exists());
    assert!(!f.root.join("fixed").exists());
    f.git(&["check-ignore", "-q", prior]);
    f.git(&["check-ignore", "-q", "fixed/private.csv"]);
    assert_eq!(fs::read(f.root.join(prior)).unwrap(), b"prior release");
    assert_eq!(
        fs::read(f.root.join("store/branch/new.txt")).unwrap(),
        b"user data"
    );
    assert_eq!(
        f.text(&["ls-tree", "-r", "--name-only", "HEAD", "store"]),
        "store/branch/new.txt"
    );
    let r = f.text(&["show", "HEAD:.Rbuildignore"]);
    assert!(r.lines().any(|line| line == "^store/previous$"), "{r}");
    assert!(!r.contains("store/branch"), "{r}");
}

#[test]
fn scripts_only_build_keeps_the_empty_automatic_archive_out_of_git() {
    assert_empty_store_ignored("{path: store}");
}

#[test]
fn scripts_only_build_keeps_the_empty_automatic_cas_out_of_git() {
    assert_empty_store_ignored("{path: store, structure: cas}");
}

#[test]
fn scripts_only_build_keeps_the_empty_automatic_xet_out_of_git() {
    assert_empty_store_ignored("{path: store, structure: xet}");
}

#[test]
fn scripts_only_build_keeps_an_empty_legacy_cas_out_of_git() {
    assert_empty_store_ignored("{path: store, structure: cas, content: [], inspect: file}");
}

fn assert_empty_store_ignored(definition: &str) {
    let fixture = Fixture::new(false);
    fs::create_dir(fixture.root.join("analysis")).unwrap();
    fs::write(
        fixture.root.join("_projr.yml"),
        format!(
            "directories:
  scripts: {{path: analysis}}
build:
  scripts: []
  git: {{commit: true, push: false}}
  dest: [arch]
remotes:
  local:
    arch: {definition}
"
        ),
    )
    .unwrap();
    fs::write(
        fixture.root.join(".gitignore"),
        "# Start of projr section\nstore/**\n# End of projr section\n",
    )
    .unwrap();
    fixture.git(&["add", "_projr.yml", ".gitignore"]);
    fixture.git(&["commit", "-m", "Keep the existing local archive ignored"]);
    let before = fixture.text(&["rev-parse", "HEAD"]);
    fs::create_dir(fixture.root.join("store")).unwrap();
    let archived = fixture.root.join("store/private.csv");
    fs::write(&archived, b"prior release\n").unwrap();
    fixture.git(&["check-ignore", "-q", "store/private.csv"]);

    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert_ne!(fixture.text(&["rev-parse", "HEAD"]), before);
    let tracked = fixture.text(&["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(
        !tracked.lines().any(|path| path.starts_with("store/")),
        "{tracked}"
    );
    fixture.git(&["check-ignore", "-q", "store/private.csv"]);
    assert_eq!(fs::read(archived).unwrap(), b"prior release\n");
}

#[test]
fn existing_project_refreshes_ignores_before_a_git_build_with_credentials_present() {
    let fixture = Fixture::new(false);
    let head = fixture.text(&["rev-parse", "HEAD"]);
    fs::write(fixture.root.join(".env"), "# fixture").unwrap();
    let result = fixture.build(false);
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("repository already contains changes")
    );
    assert_eq!(fixture.text(&["rev-parse", "HEAD"]), head);

    let result = fixture
        .command(env!("CARGO_BIN_EXE_proj"))
        .args(["--non-interactive", "--project"])
        .arg(&fixture.root)
        .args(["init", "directories"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    fixture.git(&["add", ".gitignore"]);
    fixture.git(&["commit", "-m", "refresh project ignore rules"]);
    let build = fixture.build(false);
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    assert_eq!(fs::read(fixture.root.join(".env")).unwrap(), b"# fixture");
    assert!(fixture.git(&["ls-files", "--", ".env"]).is_empty());
}

#[test]
fn no_remote_allows_local_commit_but_requested_push_fails_before_analysis() {
    for push in [false, true] {
        let fixture = Fixture::new(push);
        fixture.git(&["remote", "remove", "fixture-upstream"]);
        assert_eq!(fixture.text(&["remote"]), "");
        let initial = fixture.text(&["rev-parse", "HEAD"]);
        let result = fixture.build(false);
        if push {
            assert!(!result.status.success());
            let diagnostic = String::from_utf8_lossy(&result.stderr);
            assert!(diagnostic.contains("tracking remote"), "{diagnostic}");
            assert!(
                !diagnostic.contains("Local build succeeded"),
                "{diagnostic}"
            );
            assert_eq!(fixture.text(&["rev-parse", "HEAD"]), initial);
            assert_eq!(
                fs::read(fixture.root.join("VERSION")).unwrap(),
                b"v1.2.3-4\n"
            );
            assert_eq!(
                fs::read(fixture.root.join("released/previous.csv")).unwrap(),
                b"previous\n21\n"
            );
            assert!(!fixture.root.join("released/results.csv").exists());
            assert!(
                !fixture.root.join("cache").exists(),
                "push preflight must precede analysis/cache writes"
            );
            assert!(!fixture.root.join("manifest.csv").exists());
            assert!(!fixture.root.join(".projr/manifests").exists());
            assert_eq!(fixture.text(&["status", "--porcelain"]), "");
        } else {
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_ne!(fixture.text(&["rev-parse", "HEAD"]), initial);
            fixture.assert_local_release();
            assert_eq!(
                fs::read(fixture.root.join("VERSION")).unwrap(),
                b"v1.2.4-1\n"
            );
        }
        fixture.assert_upstream_refs(&initial, &initial);
    }
}

#[test]
fn rejecting_real_pre_commit_hook_preserves_local_release_without_commit_or_push() {
    let fixture = Fixture::new(true);
    let initial = fixture.text(&["rev-parse", "HEAD"]);
    let hook = fixture.root.join(".git/hooks/pre-commit");
    fs::write(
        &hook,
        "#!/bin/sh\nprintf rejected > .git/pre-commit-witness\nexit 17\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let result = fixture.build(false);
    assert!(!result.status.success());
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert_eq!(
        fs::read(fixture.root.join(".git/pre-commit-witness")).unwrap(),
        b"rejected"
    );
    assert!(diagnostic.contains("Git operation failed"), "{diagnostic}");
    assert!(diagnostic.contains("Local build succeeded"), "{diagnostic}");
    assert!(
        diagnostic.contains("local release preserved"),
        "{diagnostic}"
    );
    fixture.assert_release_files();
    assert_eq!(fs::read(fixture.root.join("VERSION")).unwrap(), b"v1.2.4\n");
    assert_eq!(fixture.text(&["rev-parse", "HEAD"]), initial);
    assert_eq!(fixture.git(&["show", "HEAD:VERSION"]), b"v1.2.3-4\n");
    // Git staged the successful local release before the hook rejected its commit.
    // Do not claim that index state was rolled back or that publication succeeded.
    assert_eq!(
        fixture.git(&["show", ":released/results.csv"]),
        b"result\n84\n"
    );
    assert_eq!(fixture.git(&["show", ":VERSION"]), b"v1.2.4\n");
    assert_eq!(
        fixture.git(&["show", ":.projr/manifests/output/versions.csv"]),
        fs::read(fixture.root.join(".projr/manifests/output/versions.csv")).unwrap()
    );
    fixture.assert_upstream_refs(&initial, &initial);
}

#[test]
fn actual_noop_commit_succeeds_without_creating_a_commit_but_real_changes_commit() {
    let fixture = Fixture::new(false);
    let initial = fixture.text(&["rev-parse", "HEAD"]);
    fixture.provider_commit("no changes");
    assert_eq!(fixture.text(&["rev-parse", "HEAD"]), initial);
    fs::write(
        fixture.root.join("tracked-result.txt"),
        b"actual new bytes\n",
    )
    .unwrap();
    fixture.provider_commit("real change");
    let changed = fixture.text(&["rev-parse", "HEAD"]);
    assert_ne!(changed, initial);
    assert_eq!(
        fixture.git(&["show", "HEAD:tracked-result.txt"]),
        b"actual new bytes\n"
    );
    fixture.provider_commit("still no changes");
    assert_eq!(fixture.text(&["rev-parse", "HEAD"]), changed);
    assert_eq!(
        fixture.text(&["rev-list", "--count", &format!("{initial}..HEAD")]),
        "1"
    );
    fixture.assert_upstream_refs(&initial, &initial);
    assert_eq!(fixture.text(&["status", "--porcelain"]), "");
}

#[test]
fn rejected_real_push_preserves_successful_local_release_and_skips_next_dev_bump() {
    let fixture = Fixture::new(true);
    let initial = fixture.text(&["rev-parse", "HEAD"]);
    let tree = fixture.text(&["rev-parse", "HEAD^{tree}"]);
    // Advance only the bare branch with a sibling of the forthcoming build commit.
    let divergent = fixture.text(&[
        "commit-tree",
        &tree,
        "-p",
        &initial,
        "-m",
        "remote divergence",
    ]);
    fixture.git(&["push", "fixture-upstream", &format!("{divergent}:{TARGET}")]);
    let result = fixture.build(false);
    assert!(!result.status.success());
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(diagnostic.contains("Local build succeeded"), "{diagnostic}");
    assert!(
        diagnostic.contains("local release preserved"),
        "{diagnostic}"
    );
    let released = fixture.text(&["rev-parse", "HEAD"]);
    assert_ne!(released, initial);
    assert_ne!(released, divergent);
    assert_eq!(
        fixture.text(&["rev-list", "--count", &format!("{initial}..HEAD")]),
        "1"
    );
    fixture.assert_local_release();
    assert_eq!(fs::read(fixture.root.join("VERSION")).unwrap(), b"v1.2.4\n");
    fixture.assert_upstream_refs(&initial, &divergent);
    fixture.assert_pending_git_state(false);
}

#[test]
fn analysis_failure_is_not_publication_failure_and_changes_neither_git_reference() {
    let fixture = Fixture::new(true);
    let initial = fixture.text(&["rev-parse", "HEAD"]);
    let result = fixture.build(true);
    assert!(!result.status.success());
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(
        diagnostic.contains("DELIBERATE-ANALYSIS-FAILURE"),
        "{diagnostic}"
    );
    assert!(
        !diagnostic.contains("Local build succeeded"),
        "{diagnostic}"
    );
    assert_eq!(fixture.text(&["rev-parse", "HEAD"]), initial);
    fixture.assert_upstream_refs(&initial, &initial);
    assert_eq!(
        fs::read(fixture.root.join("VERSION")).unwrap(),
        b"v1.2.3-4\n"
    );
    assert_eq!(
        fs::read(fixture.root.join("released/previous.csv")).unwrap(),
        b"previous\n21\n"
    );
    assert!(!fixture.root.join("released/results.csv").exists());
    assert_eq!(
        fs::read(fixture.root.join(".projr/v1.2.4/output/results.csv")).unwrap(),
        b"result\n84\n"
    );
    assert_eq!(fixture.text(&["status", "--porcelain"]), "");
    let directory = fixture.root.join(".projr/logs/local-failures");
    let diagnostic = fs::read_dir(&directory)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|s| s == "json"))
        .unwrap();
    let bytes = fs::read(&diagnostic).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(record["stage"], "local_build");
    assert_eq!(record["distribution_may_have_started"], false);
    assert_eq!(record["version_before"], "v1.2.3.4");
    assert_eq!(record["version_after"], "v1.2.3.4");
    let success = fixture.build(false);
    assert!(
        success.status.success(),
        "{}",
        String::from_utf8_lossy(&success.stderr)
    );
    assert_eq!(fs::read(&diagnostic).unwrap(), bytes);
    let tracked = fixture.text(&["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(!tracked.contains("local-failures"));
    assert!(
        tracked
            .lines()
            .any(|p| p.starts_with(".projr/attempts/") && p.ends_with(".json"))
    );
    // Force-tracked diagnostics fail closed rather than silently hide tracked changes.
    fixture.git(&[
        "add",
        "-f",
        "--",
        diagnostic
            .strip_prefix(&fixture.root)
            .unwrap()
            .to_str()
            .unwrap(),
    ]);
    let rejected = fixture.build(false);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("must not be tracked"));
}

// Existing provider API inherits its process environment; run it only in the
// fixture-controlled child rather than changing global environment in parallel.
#[test]
#[ignore = "subprocess entrypoint invoked by the no-op and hostile-environment witnesses"]
fn provider_commit_in_isolated_child() {
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_0",
        "GITHUB_PAT",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "PROJCLI_GIT_TOKEN",
    ] {
        assert!(
            std::env::var_os(key).is_none(),
            "Inherited routing/credential override: {key}"
        );
    }
    assert_eq!(std::env::var("GIT_ALLOW_PROTOCOL").unwrap(), "file");
    let path = PathBuf::from(std::env::var_os("PROJCLI_TEST_PROVIDER_ROOT").unwrap());
    let root = camino::Utf8Path::from_path(&path).unwrap().to_path_buf();
    SystemGit::new(root)
        .commit_all(&std::env::var("PROJCLI_TEST_PROVIDER_MESSAGE").unwrap())
        .unwrap();
}

#[test]
#[ignore = "subprocess entrypoint invoked with deliberately hostile inherited Git routing"]
fn hostile_git_environment_child() {
    assert!(std::env::var_os("GIT_DIR").is_some());
    assert!(std::env::var_os("GIT_WORK_TREE").is_some());
    assert!(std::env::var_os("GIT_INDEX_FILE").is_some());
    let fixture = Fixture::new(true);
    let initial = fixture.text(&["rev-parse", "HEAD"]);
    fixture.provider_commit("isolated no-op under hostile inheritance");
    assert_eq!(fixture.text(&["rev-parse", "HEAD"]), initial);
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    fixture.assert_local_release();
    fixture.assert_upstream_refs(&initial, &fixture.text(&["rev-parse", "HEAD"]));
}

#[test]
fn hostile_inherited_git_routing_cannot_modify_another_temporary_repository() {
    fn bytes(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut result = std::collections::BTreeMap::new();
        let mut pending = vec![root.to_owned()];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    result.insert(
                        path.strip_prefix(root).unwrap().to_owned(),
                        fs::read(path).unwrap(),
                    );
                }
            }
        }
        result
    }
    let victim = Fixture::new(false);
    let before = bytes(victim._temporary.path());
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "hostile_git_environment_child",
            "--nocapture",
        ])
        .env("GIT_DIR", victim.root.join(".git"))
        .env("GIT_COMMON_DIR", victim.root.join(".git"))
        .env("GIT_WORK_TREE", &victim.root)
        .env("GIT_INDEX_FILE", victim.root.join(".git/index"))
        .env("GIT_OBJECT_DIRECTORY", victim.root.join(".git/objects"))
        .env(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            victim.root.join(".git/objects"),
        )
        .env("GIT_NAMESPACE", "hostile-fixture")
        .env("GIT_CONFIG", &victim.global)
        .env("GIT_CONFIG_GLOBAL", &victim.global)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.worktree")
        .env("GIT_CONFIG_VALUE_0", &victim.root)
        .env("GIT_CONFIG_PARAMETERS", "'core.bare=true'")
        .env("GIT_ASKPASS", victim.root.join("must-not-run"))
        .env("GIT_ALLOW_PROTOCOL", "https:ssh")
        .env("GH_TOKEN", "not-a-real-token")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        bytes(victim._temporary.path()) == before,
        "Hostile Git inheritance modified the other temporary project, Git metadata or upstream"
    );
}

#[test]
fn committing_build_refuses_temporary_storage_in_a_script_group_before_hooks() {
    let f = Fixture::new(false);
    let scripts = f.root.join("analysis");
    fs::create_dir(&scripts).unwrap();
    fs::write(
        scripts.join("start.py"),
        "from pathlib import Path\nPath('../hook-ran').touch()\n",
    )
    .unwrap();
    let base = f.root.join("_projr.yml");
    let config = fs::read_to_string(&base)
        .unwrap()
        .replace("directories:", "directories:\n  scripts: {path: analysis}")
        .replace(
            "scripts: [analysis.py]",
            "scripts: []\n  hooks: {pre: [analysis/start.py]}",
        );
    fs::write(base, config).unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "declare a visible script group"]);
    let head = f.text(&["rev-parse", "HEAD"]);
    let marker = f.root.parent().unwrap().join("hook-ran");
    let build = |scratch: &Path| {
        f.command(env!("CARGO_BIN_EXE_proj"))
            .args([
                "build",
                "--non-interactive",
                "--description",
                "script group",
            ])
            .env("TMPDIR", scratch)
            .env("TEMP", scratch)
            .env("TMP", scratch)
            .output()
            .unwrap()
    };

    let refused = build(&scripts);
    assert!(!refused.status.success());
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(error.contains("temporary directory overlaps"), "{error}");
    assert!(!marker.exists());
    assert_eq!(f.text(&["rev-parse", "HEAD"]), head);
    assert!(f.git(&["diff", "--cached", "--name-only"]).is_empty());
    assert_eq!(f.text(&["ls-files", "--", "analysis"]), "analysis/start.py");

    let sibling = f.root.parent().unwrap().join("scratch");
    fs::create_dir(&sibling).unwrap();
    let allowed = build(&sibling);
    assert!(
        allowed.status.success(),
        "{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    assert!(marker.exists());
    assert_ne!(f.text(&["rev-parse", "HEAD"]), head);
    assert_eq!(f.text(&["ls-files", "--", "analysis"]), "analysis/start.py");
}

#[test]
fn successful_git_build_never_commits_live_writer_claim() {
    let fixture = Fixture::new(false);
    let analysis = fs::read_to_string(fixture.root.join("analysis.py")).unwrap();
    fs::write(fixture.root.join("analysis.py"), analysis +
        "\nPath('.projr/v1.2.4-notes').mkdir()\nPath('.projr/v1.2.4-notes/review').write_text('authored')\n").unwrap();
    fixture.git(&["add", "analysis.py"]);
    fixture.git(&["commit", "-m", "inspect non-staging neighbors"]);
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fixture.git(&["show", "HEAD:.projr/v1.2.4-notes/review"]),
        b"authored"
    );
    assert!(
        fixture
            .git(&[
                "ls-tree",
                "-r",
                "--name-only",
                "HEAD",
                "--",
                ".projr/v1.2.4"
            ])
            .is_empty()
    );
    assert!(!fixture.root.join(".projr/build.lock").exists());
    let paths = fixture.git(&["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(
        !String::from_utf8_lossy(&paths)
            .lines()
            .any(|path| path == ".projr/build.lock")
    );
}

fn nested_fixture() -> Fixture {
    let mut fixture = Fixture::new(false);
    let repository = fixture.root.clone();
    let entries: Vec<_> = fs::read_dir(&repository)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.file_name().unwrap() != ".git")
        .collect();
    let nested = repository.join(" child[1]");
    fs::create_dir(&nested).unwrap();
    for path in entries {
        fs::rename(&path, nested.join(path.file_name().unwrap())).unwrap();
    }
    fixture.root = nested;
    fixture
}

#[test]
fn build_refuses_git_routed_to_another_worktree_before_analysis() {
    let project = Fixture::new(false);
    let other = Fixture::new(false);
    let scratch = other.root.join("scratch");
    fs::create_dir(&scratch).unwrap();
    let before = other.git(&["rev-parse", "HEAD"]);
    let index = other.git(&["ls-files", "--stage"]);
    let output = project
        .command(env!("CARGO_BIN_EXE_proj"))
        .args(["--non-interactive", "build", "--patch"])
        .env("GIT_DIR", other.root.join(".git"))
        .env("GIT_WORK_TREE", &other.root)
        .env("TMPDIR", &scratch)
        .env("TEMP", &scratch)
        .env("TMP", &scratch)
        .env("PROJCLI_TEST_BINARY", env!("CARGO_BIN_EXE_proj"))
        .env("PROJCLI_TEST_FAIL_ANALYSIS", "0")
        .output()
        .unwrap();
    assert_eq!(other.git(&["rev-parse", "HEAD"]), before);
    assert_eq!(other.git(&["ls-files", "--stage"]), index);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("outside the Git worktree"), "{error}");
    assert!(!project.root.join("released/results.csv").exists());
}

#[test]
fn git_build_rejects_temporary_files_in_an_unhashed_include_before_copying() {
    let fixture = Fixture::new(false);
    let input = fixture.root.join("input");
    fs::create_dir(&input).unwrap();
    fs::write(
        fixture.root.join("_projr.yml"),
        r#"directories:
  raw: {path: input, hash: false}
  output: {path: released, include: raw, ignore: []}
build:
  scripts: []
  git: {commit: true, push: false}
"#,
    )
    .unwrap();
    fixture.git(&["commit", "-am", "Include empty raw directory"]);
    let head = fixture.git(&["rev-parse", "HEAD"]);
    let index = fixture.git(&["ls-files", "--stage"]);
    let output = fixture
        .command(env!("CARGO_BIN_EXE_proj"))
        .args(["--non-interactive", "build", "--patch"])
        .env("TMPDIR", &input)
        .env("TEMP", &input)
        .env("TMP", &input)
        .output()
        .unwrap();
    assert_eq!(fixture.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(fixture.git(&["ls-files", "--stage"]), index);
    let released = fixture.root.join("released");
    assert_eq!(fs::read_dir(&released).unwrap().count(), 1);
    assert_eq!(
        fs::read(released.join("previous.csv")).unwrap(),
        b"previous\n21\n"
    );
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("temporary directory overlaps"), "{error}");
}

fn history_after_recovery_cleanup_error(commit: bool) -> serde_json::Value {
    let fixture = Fixture::new(false);
    let scratch = fixture.root.join("scratch");
    fs::create_dir(&scratch).unwrap();
    if !commit {
        let config = fixture.root.join("_projr.yml");
        let yaml = fs::read_to_string(&config).unwrap();
        fs::write(
            config,
            yaml.replace("git: {commit: true, push: false}", "git: false"),
        )
        .unwrap();
    }
    let script = fixture.root.join("analysis.py");
    let analysis = fs::read_to_string(&script).unwrap();
    fs::write(
        script,
        analysis
            + r#"
scratch = Path('scratch')
backup, = scratch.glob('proj-build-recovery-*')
backup.rename(scratch / 'moved-backup')
"#,
    )
    .unwrap();
    fixture.git(&[
        "commit",
        "-am",
        "Move the disposable recovery directory during analysis",
    ]);
    let head = fixture.git(&["rev-parse", "HEAD"]);
    let index = fixture.git(&["ls-files", "--stage"]);
    let output = fixture
        .command(env!("CARGO_BIN_EXE_proj"))
        .args(["--non-interactive", "build", "--patch"])
        .env("PROJCLI_TEST_BINARY", env!("CARGO_BIN_EXE_proj"))
        .env("PROJCLI_TEST_FAIL_ANALYSIS", "0")
        .env("TMPDIR", &scratch)
        .env("TEMP", &scratch)
        .env("TMP", &scratch)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("Owned staging retained at") && error.contains("proj-build-recovery-"),
        "{error}"
    );
    assert!(scratch.join("moved-backup").is_dir());
    assert_eq!(fixture.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(fixture.git(&["ls-files", "--stage"]), index);
    fixture.assert_release_files();
    let version = if commit { "v1.2.4\n" } else { "v1.2.4-1\n" };
    assert_eq!(
        fs::read_to_string(fixture.root.join("VERSION")).unwrap(),
        version
    );

    let root = fixture.root.canonicalize().unwrap();
    let history =
        proj::history::read(camino::Utf8Path::from_path(&root).unwrap(), None, 20).unwrap();
    let history = serde_json::to_value(history).unwrap();
    let entries = history["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry["release_version"], "v1.2.4");
    assert_eq!(entry["git"]["push"], "not_requested");
    assert!(entry["git"]["head"].is_null());
    entry.clone()
}

#[test]
fn local_cleanup_error_keeps_one_completed_local_record_without_publication() {
    let entry = history_after_recovery_cleanup_error(false);
    assert_eq!(entry["status"], "completed");
    assert_eq!(entry["git"]["commit"], "not_requested");
    assert_eq!(entry["distribution_may_have_started"], false);
}

#[test]
fn cleanup_error_stops_git_before_staging_and_keeps_one_failed_attempt() {
    let entry = history_after_recovery_cleanup_error(true);
    assert_eq!(entry["status"], "failed");
    assert_eq!(entry["git"]["commit"], "not_attempted");
}

#[cfg(unix)]
#[test]
fn git_keeps_sibling_edit_without_read_only_config_recovery_copy() {
    use std::os::unix::fs::PermissionsExt;

    // A failing build may leave a read-only copy in the disposable scratch tree.
    fn restore_writable_dirs(root: &Path) {
        for entry in fs::read_dir(root).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o700)).unwrap();
                restore_writable_dirs(&entry.path());
            }
        }
    }

    let fixture = Fixture::new(false);
    let config = fixture.root.join(".projr/config");
    let scratch = fixture.root.join("scratch");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir(&scratch).unwrap();
    fs::write(scratch.join("notes"), b"before").unwrap();
    fs::write(fixture.root.join(".gitignore"), "cache/\n/.projr/config/\n").unwrap();
    let local = config.join("local.yml");
    let settings = b"build:\n  scripts: [edit.py]\n";
    fs::write(&local, settings).unwrap();
    fs::write(
        fixture.root.join("edit.py"),
        "from pathlib import Path\nPath('scratch/notes').write_bytes(b'after')\n",
    )
    .unwrap();
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "-m", "Track ordinary scratch edit target"]);
    fixture.git(&["check-ignore", "-q", ".projr/config/local.yml"]);

    let original = fs::metadata(&config).unwrap().permissions();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o555)).unwrap();
    let probe = fs::write(config.join("write-probe"), b"");
    let result = fixture
        .command(env!("CARGO_BIN_EXE_proj"))
        .args(["--non-interactive", "build", "--patch"])
        .env("TMPDIR", &scratch)
        .env("TEMP", &scratch)
        .env("TMP", &scratch)
        .output();
    let mode = fs::metadata(&config).map(|meta| meta.permissions().mode() & 0o777);
    fs::set_permissions(&config, original).unwrap();
    restore_writable_dirs(&scratch);

    assert_eq!(
        probe.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let output = result.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(mode.unwrap(), 0o555);
    assert_eq!(fs::read(local).unwrap(), settings);
    assert_eq!(fixture.git(&["show", "HEAD:scratch/notes"]), b"after");
    assert_eq!(
        fixture.text(&[
            "ls-tree",
            "-r",
            "--name-only",
            "HEAD",
            "--",
            "scratch",
            ".projr/config"
        ]),
        "scratch/notes"
    );
    assert_eq!(fs::read_dir(scratch).unwrap().count(), 1);
}

#[test]
fn git_excludes_the_exact_build_context_and_rejects_it_if_already_staged() {
    for (nested, staged, alias) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        #[cfg(unix)]
        (true, false, true),
        #[cfg(unix)]
        (true, true, true),
    ] {
        let fixture = if nested {
            nested_fixture()
        } else {
            Fixture::new(false)
        };
        let repository = if nested {
            fixture.root.parent().unwrap()
        } else {
            &fixture.root
        };
        let scratch = repository.join("scratch [1]");
        fs::create_dir(&scratch).unwrap();
        let temp = if alias {
            repository.parent().unwrap()
        } else {
            &scratch
        };
        let config = fs::read_to_string(fixture.root.join("_projr.yml")).unwrap();
        fs::write(
            fixture.root.join("_projr.yml"),
            format!("{config}  hooks: {{post: [end.py]}}\n"),
        )
        .unwrap();
        fs::write(
            fixture.root.join("analysis.py"),
            r#"import os, subprocess
from pathlib import Path
context = Path(os.environ['PROJ_RUN_CONTEXT'])
assert context.parent.samefile(os.environ['TMPDIR'])
scratch = Path(os.environ['SCRATCH'])
if not scratch.samefile(context.parent):
    os.link(context, scratch / context.name)
(scratch / '.tmp-user').write_bytes(b'ordinary')
Path(context.name).write_bytes(b'same name elsewhere')
if os.environ['STAGE_CONTEXT'] == '1':
    subprocess.check_call(['git', 'add', '--', ':(top,literal)scratch [1]'])
"#,
        )
        .unwrap();
        fs::write(
            fixture.root.join("end.py"),
            r#"import json, os
from pathlib import Path
assert json.loads(Path(os.environ['PROJ_RUN_CONTEXT']).read_text(encoding='utf-8'))['directories']
"#,
        )
        .unwrap();
        fixture.git(&["add", "-A"]);
        fixture.git(&["commit", "-m", "temporary directory fixture"]);
        let before = fixture.text(&["rev-parse", "HEAD"]);
        let result = fixture
            .command(env!("CARGO_BIN_EXE_proj"))
            .args(["--non-interactive", "build", "--patch"])
            .env("STAGE_CONTEXT", if staged { "1" } else { "0" })
            .env("SCRATCH", &scratch)
            .env("TMPDIR", temp)
            .env("TEMP", temp)
            .env("TMP", temp)
            .output()
            .unwrap();
        if staged {
            assert!(!result.status.success());
            assert!(String::from_utf8_lossy(&result.stderr).contains("must not be staged"));
            assert_eq!(fixture.text(&["rev-parse", "HEAD"]), before);
            continue;
        }
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let paths = fixture.text(&["ls-tree", "--full-tree", "-r", "--name-only", "HEAD"]);
        let files: Vec<_> = paths
            .lines()
            .filter(|path| path.starts_with("scratch [1]/"))
            .collect();
        assert_eq!(files, ["scratch [1]/.tmp-user"]);
        assert_eq!(
            fixture.git(&["show", "HEAD:scratch [1]/.tmp-user"]),
            b"ordinary"
        );
        assert!(paths.lines().any(
            |path| path.split('/').next_back().unwrap().starts_with(".tmp")
                && !path.starts_with("scratch [1]/")
        ));
        assert_eq!(
            fs::read_dir(&scratch).unwrap().count(),
            if alias { 2 } else { 1 }
        );
    }
}

#[test]
fn nested_project_claim_exclusion_is_literal_and_keeps_whole_repository_scope() {
    let fixture = nested_fixture();
    let analysis = fs::read_to_string(fixture.root.join("analysis.py")).unwrap();
    fs::write(fixture.root.join("analysis.py"), analysis + "\nPath('../outside-generated').write_bytes(b'outside')\nPath('.projr/attempts').mkdir(exist_ok=True)\nPath('.projr/attempts/retained.json').write_text('{}')\n").unwrap();
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "-m", "nested fixture"]);
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let paths = fixture.text(&["ls-tree", "--full-tree", "-r", "--name-only", "HEAD"]);
    assert!(
        paths.lines().any(|path| path == "outside-generated"),
        "{paths}"
    );
    assert!(
        paths
            .lines()
            .any(|path| path == " child[1]/.projr/attempts/retained.json"),
        "{paths}"
    );
    assert!(
        !paths
            .lines()
            .any(|path| path.ends_with(".projr/build.lock")),
        "{paths}"
    );
    assert_eq!(fixture.git(&["show", "HEAD:./VERSION"]), b"v1.2.4\n");
    assert_eq!(
        fs::read(fixture.root.join("VERSION")).unwrap(),
        b"v1.2.4-1\n"
    );
    let repeated = fixture.build(false);
    assert!(
        repeated.status.success(),
        "{}",
        String::from_utf8_lossy(&repeated.stderr)
    );
    assert_eq!(fixture.git(&["show", "HEAD:./VERSION"]), b"v1.2.5\n");
    assert_eq!(
        fs::read(fixture.root.join("VERSION")).unwrap(),
        b"v1.2.5-1\n"
    );
}

#[test]
fn sibling_project_claims_are_preserved_but_never_staged() {
    let fixture = Fixture::new(false);
    let analysis = fs::read_to_string(fixture.root.join("analysis.py")).unwrap();
    fs::write(fixture.root.join("analysis.py"), analysis + "\nPath('sibling/.projr').mkdir(parents=True)\nPath('sibling/.projr/build.lock').write_bytes(b'other active attempt')\nPath('sibling/result').write_bytes(b'whole repository scope')\n").unwrap();
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "-m", "sibling ownership fixture"]);
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let paths = fixture.text(&["ls-tree", "--full-tree", "-r", "--name-only", "HEAD"]);
    assert!(
        !paths
            .lines()
            .any(|path| path.ends_with(".projr/build.lock")),
        "{paths}"
    );
    assert!(
        paths.lines().any(|path| path == "sibling/result"),
        "{paths}"
    );
    assert_eq!(
        fs::read(fixture.root.join("sibling/.projr/build.lock")).unwrap(),
        b"other active attempt"
    );
}

#[test]
fn tracked_sibling_control_files_are_rejected_before_analysis() {
    for path in ["sibling/.projr/build.lock", "sibling/.projr/v1.2.4/forced"] {
        let fixture = Fixture::new(false);
        let reserved = fixture.root.join(path);
        fs::create_dir_all(reserved.parent().unwrap()).unwrap();
        fs::write(&reserved, b"tracked control file").unwrap();
        fixture.git(&["add", "-f", path]);
        fixture.git(&["commit", "-m", "invalid tracked control file"]);
        let before = fs::read(fixture.root.join("VERSION")).unwrap();
        let result = fixture.build(false);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("must not be tracked"));
        assert_eq!(fs::read(fixture.root.join("VERSION")).unwrap(), before);
        assert_eq!(fs::read(reserved).unwrap(), b"tracked control file");
        assert!(!fixture.root.join(".projr/build.lock").exists());
        assert!(!fixture.root.join("released/results.csv").exists());
    }
}

#[test]
fn attempt_snapshot_and_receipt_follow_two_normal_commits_without_recursion() {
    let fixture = Fixture::new(false);
    let initial = fixture.text(&["rev-parse", "HEAD"]);
    let first = fixture.build(false);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(
        fixture.text(&["rev-list", "--count", &format!("{initial}..HEAD")]),
        "1"
    );
    let (name, receipt) = fixture.pending_receipt();
    assert_eq!(receipt["status"], "completed");
    assert_eq!(receipt["git"]["commit"], "completed");
    assert_eq!(receipt["git"]["push"], "not_requested");
    assert_eq!(receipt["git"]["head"], fixture.text(&["rev-parse", "HEAD"]));
    assert_eq!(receipt["version_after"], "v1.2.4.1");
    let id = receipt["attempt_id"].as_str().unwrap();
    let snapshot: serde_json::Value = serde_json::from_slice(
        &fixture.git(&["show", &format!("HEAD:./.projr/attempts/{id}.json")]),
    )
    .unwrap();
    assert_eq!(receipt["final_outputs"]["status"], "completed");
    assert_eq!(
        receipt["final_outputs"]["inventory"],
        snapshot["inventory"]["release_outputs"]
    );
    assert_eq!(snapshot["startup_provenance"]["source_head"], initial);
    assert_eq!(
        snapshot["startup_provenance"]["source_state"],
        "git_preflight_accepted"
    );
    assert_eq!(
        snapshot["startup_provenance"]["configuration"]["policy"]["git_commit"],
        true
    );
    assert_eq!(
        fixture.git(&["show", "HEAD:./.projr/manifests/FORMAT"]),
        b"1\n"
    );
    let root = fixture.root.canonicalize().unwrap();
    let rows =
        proj::manifest_store::read_project(camino::Utf8Path::from_path(&root).unwrap()).unwrap();
    let expected = blake3::hash(&proj::manifest_csv::encode(&rows).unwrap())
        .to_hex()
        .to_string();
    assert_eq!(
        snapshot["inventory"]["release_outputs"]["canonical_csv_blake3"],
        expected
    );
    let bytes = fs::read(fixture.root.join(".projr/attempts").join(&name)).unwrap();
    let csv = receipt["final_outputs"]["rows"]["file"].as_str().unwrap();
    let csv_bytes = fs::read(fixture.root.join(".projr/attempts").join(csv)).unwrap();
    let second = fixture.build(false);
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(
        fixture.text(&["rev-list", "--count", &format!("{initial}..HEAD")]),
        "2"
    );
    assert_eq!(
        fixture.git(&["show", &format!("HEAD:./.projr/attempts/{name}")]),
        bytes
    );
    assert_eq!(
        fixture.git(&["show", &format!("HEAD:./.projr/attempts/{csv}")]),
        csv_bytes
    );
    fixture.assert_pending_git_state(true);
}

#[test]
fn edited_forged_and_unwitnessed_pending_receipts_fail_closed() {
    for change in [
        "valid-field-edit",
        "forged-name",
        "missing-witness",
        "edited-csv",
        "missing-csv",
    ] {
        let fixture = Fixture::new(false);
        assert!(fixture.build(false).status.success());
        let initial = fixture.text(&["rev-parse", "HEAD"]);
        let (name, mut receipt) = fixture.pending_receipt();
        let path = fixture.root.join(".projr/attempts").join(&name);
        if change == "valid-field-edit" {
            receipt["version_after"] = serde_json::json!("v8.8.8.8");
            fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        } else if change == "forged-name" {
            fs::write(
                fixture
                    .root
                    .join(".projr/attempts/attempt-AAAAAAAAAAAAAAAAAAAAAAAA.git.json"),
                serde_json::to_vec(&receipt).unwrap(),
            )
            .unwrap();
        } else if change == "edited-csv" || change == "missing-csv" {
            let csv = fixture
                .root
                .join(".projr/attempts")
                .join(receipt["final_outputs"]["rows"]["file"].as_str().unwrap());
            if change == "missing-csv" {
                fs::remove_file(csv).unwrap()
            } else {
                fs::write(csv, b"edited").unwrap()
            }
        } else {
            let id = receipt["attempt_id"].as_str().unwrap();
            fs::remove_file(
                fixture
                    .root
                    .join(".git/projcli-attempt-receipts")
                    .join(format!("{id}.json")),
            )
            .unwrap();
        }
        let before = fs::read(fixture.root.join("VERSION")).unwrap();
        let result = fixture.build(false);
        assert!(!result.status.success(), "{change}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("already contains changes"),
            "{change}"
        );
        assert_eq!(fixture.text(&["rev-parse", "HEAD"]), initial);
        assert_eq!(fs::read(fixture.root.join("VERSION")).unwrap(), before);
    }
}

#[cfg(unix)]
#[test]
fn failed_commit_and_failed_receipt_write_preserve_both_diagnostics_and_snapshot() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new(false);
    let initial = fixture.text(&["rev-parse", "HEAD"]);
    let hook = fixture.root.join(".git/hooks/pre-commit");
    fs::write(&hook, "#!/bin/sh\nchmod 500 .projr/attempts\nexit 17\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let result = fixture.build(false);
    fs::set_permissions(
        fixture.root.join(".projr/attempts"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    assert!(!result.status.success());
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(diagnostic.contains("Git operation failed"), "{diagnostic}");
    assert!(
        diagnostic
            .to_lowercase()
            .contains("final attempt evidence could not be written"),
        "{diagnostic}"
    );
    assert!(
        diagnostic.to_lowercase().contains("permission denied"),
        "{diagnostic}"
    );
    assert_eq!(fixture.text(&["rev-parse", "HEAD"]), initial);
    assert_eq!(fs::read(fixture.root.join("VERSION")).unwrap(), b"v1.2.4\n");
    let logs: Vec<_> = fs::read_dir(fixture.root.join(".projr/attempts"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(logs.len(), 1);
    let snapshot: serde_json::Value = serde_json::from_slice(&fs::read(&logs[0]).unwrap()).unwrap();
    assert_eq!(snapshot["status"], "pre_git_snapshot");
    assert_eq!(snapshot["distribution_may_have_started"], true);
}

#[test]
fn git_receipt_observes_post_hook_changes_without_rewriting_the_committed_snapshot() {
    let fixture = Fixture::new(false);
    let config = fs::read_to_string(fixture.root.join("_projr.yml")).unwrap();
    fs::write(
        fixture.root.join("_projr.yml"),
        format!("{config}  hooks:\n    post: [end.py]\n"),
    )
    .unwrap();
    fs::write(
        fixture.root.join("end.py"),
        "from pathlib import Path\nPath('released/results.csv').rename('released/renamed.csv')\n",
    )
    .unwrap();
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "-m", "fixture end hook"]);
    let output = fixture.build(false);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (_, receipt) = fixture.pending_receipt();
    let id = receipt["attempt_id"].as_str().unwrap();
    let snapshot: serde_json::Value = serde_json::from_slice(
        &fixture.git(&["show", &format!("HEAD:./.projr/attempts/{id}.json")]),
    )
    .unwrap();
    assert_ne!(
        receipt["final_outputs"]["inventory"],
        snapshot["inventory"]["release_outputs"]
    );
    assert_eq!(receipt["git"]["commit"], "completed");
    assert_eq!(
        fixture.git(&["show", "HEAD:released/results.csv"]),
        b"result\n84\n"
    );
    assert_eq!(
        fs::read(fixture.root.join("released/renamed.csv")).unwrap(),
        b"result\n84\n"
    );
    assert!(!fixture.root.join("released/results.csv").exists());
    let released = fixture.root.join("released").canonicalize().unwrap();
    let rows = proj::manifest::capture_directory(
        "output",
        camino::Utf8Path::from_path(&released).unwrap(),
        "v1.2.4",
        false,
    )
    .unwrap();
    let expected = blake3::hash(&proj::manifest_csv::encode(&rows).unwrap())
        .to_hex()
        .to_string();
    assert_eq!(
        receipt["final_outputs"]["inventory"]["canonical_csv_blake3"],
        expected
    );
    let reference = &receipt["final_outputs"]["rows"];
    let bytes = fs::read(
        fixture
            .root
            .join(".projr/attempts")
            .join(reference["file"].as_str().unwrap()),
    )
    .unwrap();
    assert_eq!(proj::manifest_csv::decode(&bytes).unwrap(), rows);
    let physical_root = fixture.root.canonicalize().unwrap();
    let history = proj::history::read(
        camino::Utf8Path::from_path(&physical_root).unwrap(),
        Some(id),
        20,
    )
    .unwrap();
    let detail = serde_json::to_value(&history).unwrap();
    assert_eq!(detail["entries"][0]["status"], "completed");
    assert_eq!(
        detail["entries"][0]["final_files"]["rows"],
        serde_json::to_value(&rows).unwrap()
    );
    assert!(history.markdown().contains("renamed&#46;csv"));
    assert!(!history.markdown().contains("results&#46;csv"));
}

#[test]
fn nested_local_failure_exclusion_keeps_other_project_records_and_unrelated_files() {
    let fixture = Fixture::new(false);
    let nested = fixture
        .root
        .join("unrelated [project]/.projr/logs/local-failures");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("private.json"), b"local-only").unwrap();
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let paths = fixture.text(&["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(!paths.contains("local-failures"), "{paths}");
    assert!(
        paths
            .lines()
            .any(|p| p.starts_with(".projr/attempts/") && p.ends_with(".json"))
    );
    assert_eq!(
        fs::read(nested.join("private.json")).unwrap(),
        b"local-only"
    );
}

#[test]
fn package_metadata_tracks_two_owned_dev_bumps_but_not_arbitrary_edits() {
    let f = Fixture::new(false);
    fs::write(
        f.root.join("DESCRIPTION"),
        "Package: fixture\nVersion: 1.2.3.4\nTitle: Original\n",
    )
    .unwrap();
    f.git(&["add", "DESCRIPTION"]);
    f.git(&["commit", "-m", "fixture package metadata"]);
    for (release, dev) in [("1.2.4", "1.2.4.1"), ("1.2.5", "1.2.5.1")] {
        let o = f.build(false);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(
            f.text(&["show", "HEAD:./DESCRIPTION"]),
            format!("Package: fixture\nVersion: {release}\nTitle: Original")
        );
        assert_eq!(
            fs::read_to_string(f.root.join("DESCRIPTION")).unwrap(),
            format!("Package: fixture\nVersion: {dev}\nTitle: Original\n")
        );
    }
    let head = f.text(&["rev-parse", "HEAD"]);
    let desc = fs::read_to_string(f.root.join("DESCRIPTION"))
        .unwrap()
        .replace("Title: Original", "Title: user edit");
    fs::write(f.root.join("DESCRIPTION"), &desc).unwrap();
    assert!(!f.build(false).status.success());
    assert_eq!(f.text(&["rev-parse", "HEAD"]), head);
    assert_eq!(
        fs::read_to_string(f.root.join("DESCRIPTION")).unwrap(),
        desc
    );
}

#[test]
fn crlf_description_survives_git_lf_normalization_across_two_builds() {
    let f = Fixture::new(false);
    fs::write(f.root.join(".gitattributes"), "DESCRIPTION text eol=lf\n").unwrap();
    fs::write(
        f.root.join("DESCRIPTION"),
        "Package: fixture\r\nVersion: 1.2.3.4\r\nTitle: Original\r\n",
    )
    .unwrap();
    f.git(&["add", ".gitattributes", "DESCRIPTION"]);
    f.git(&["commit", "-m", "fixture CRLF metadata"]);
    for (release, dev) in [("1.2.4", "1.2.4.1"), ("1.2.5", "1.2.5.1")] {
        let o = f.build(false);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(
            f.git(&["show", "HEAD:./DESCRIPTION"]),
            format!("Package: fixture\nVersion: {release}\nTitle: Original\n").as_bytes()
        );
        assert_eq!(
            fs::read(f.root.join("DESCRIPTION")).unwrap(),
            format!("Package: fixture\r\nVersion: {dev}\r\nTitle: Original\r\n").as_bytes()
        );
    }
}

#[test]
fn reproduce_checkout_selects_build_and_code_independently_in_a_new_local_clone() {
    let f = Fixture::new(false);
    let seed = f.text(&["rev-parse", "HEAD"]);
    let first = f.build(false);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let release = f.text(&["rev-parse", "HEAD"]);
    let second = f.build(false);
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let latest = f.text(&["rev-parse", "HEAD"]);
    f.git(&["branch", "other", &seed]);
    let before_status = f.git(&["status", "--porcelain"]);
    let before_refs = f.git(&["show-ref"]);
    let parent = f.root.parent().unwrap().canonicalize().unwrap();
    let checkout = |name: &str, args: &[&str]| {
        f.command(env!("CARGO_BIN_EXE_proj"))
            .args(["--machine", "--project"])
            .arg(&f.root)
            .args(["reproduce", "checkout", "--path"])
            .arg(parent.join(name))
            .args(args)
            .env("GIT_DIR", f.root.join("unusable-directory"))
            .env("GIT_WORK_TREE", f.upstream.join("victim"))
            .output()
            .unwrap()
    };
    for (name, selectors, build, code, version) in [
        ("default", vec![], &latest, &latest, "v1.2.5"),
        (
            "earlier",
            vec!["--commit", &release[..10]],
            &release,
            &release,
            "v1.2.4",
        ),
        (
            "exact",
            vec!["--branch", "analysis-fixture", "--version", "1.2.4"],
            &release,
            &release,
            "v1.2.4",
        ),
        (
            "other-code",
            vec!["--commit", &seed, "--version", "v1.2.5"],
            &latest,
            &seed,
            "v1.2.5",
        ),
    ] {
        let out = checkout(name, &selectors);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let selected = &value["result"]["checkout"];
        assert_eq!(selected["build_commit"], build.as_str());
        assert_eq!(selected["code_commit"], code.as_str());
        assert_eq!(selected["version"], version);
        assert_eq!(selected["branch"], "analysis-fixture");
        let head = f.git_at(&parent.join(name), &["rev-parse", "HEAD"]);
        assert_eq!(String::from_utf8(head).unwrap().trim(), code);
    }
    // An existing destination survives. A failed selection creates no checkout.
    fs::write(parent.join("default/kept"), "kept").unwrap();
    assert!(!checkout("default", &[]).status.success());
    assert_eq!(fs::read(parent.join("default/kept")).unwrap(), b"kept");
    assert!(!checkout("missing", &["--commit", &seed]).status.success());
    assert!(!parent.join("missing").exists());
    assert!(
        !checkout("missing", &["--version", "4.3.2"])
            .status
            .success()
    );
    assert!(!parent.join("missing").exists());
    assert_eq!(f.git(&["status", "--porcelain"]), before_status);
    assert_eq!(f.git(&["show-ref"]), before_refs);
    assert!(!f.upstream.join("victim").exists());
    assert!(
        !checkout("off-branch", &["--branch", "other", "--commit", &latest])
            .status
            .success()
    );
    assert!(!parent.join("off-branch").exists());

    let (receipt_name, mut receipt) = f.pending_receipt();
    let receipt_path = format!(".projr/attempts/{receipt_name}");
    receipt["snapshot_hash"] = serde_json::Value::String("0".repeat(64));
    fs::write(
        f.root.join(&receipt_path),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    f.git(&["add", "-f", "--", &receipt_path]);
    f.git(&["commit", "-m", "retain broken receipt"]);
    let out = checkout("broken", &["--version", "1.2.5"]);
    assert!(
        !out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Invalid receipt"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!parent.join("broken").exists());
}

#[test]
#[ignore = "requires PROJCLI_TEST_PRE_STAGING_BINARY built from the parent of #947"]
fn reproduce_preserves_implicit_and_explicit_cache_for_an_older_recorded_build() {
    let binary = std::env::var_os("PROJCLI_TEST_PRE_STAGING_BINARY").unwrap();
    for marker in ["", ", safe: true", ", safe: false"] {
        let f = Fixture::new(false);
        let file = f.root.join("_projr.yml");
        let cache = if marker == ", safe: false" {
            "alternative"
        } else {
            "cache"
        };
        let yaml = fs::read_to_string(&file).unwrap().replace(
            "  cache: {path: cache}",
            &format!("  cache: {{path: cache{marker}}}\n  cache-extra: {{path: alternative}}"),
        );
        fs::write(file, yaml).unwrap();
        fs::write(f.root.join(".gitignore"), "cache/\nalternative/\n").unwrap();
        f.git(&["add", "-A"]);
        f.git(&["commit", "-m", "historical staging selection"]);

        let built = f
            .command(&binary)
            .args(["--non-interactive", "build"])
            .env("PROJCLI_TEST_BINARY", &binary)
            .env("PROJCLI_TEST_FAIL_ANALYSIS", "0")
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let old_stage = format!("{cache}/projr/v1.2.4/output/results.csv");
        assert_eq!(fs::read(f.root.join(&old_stage)).unwrap(), b"result\n84\n");
        let result = f.replay("older-cache", &["--version", "1.2.4"]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let clone = f.root.parent().unwrap().join("older-cache");
        assert_eq!(fs::read(clone.join(&old_stage)).unwrap(), b"result\n84\n");
        assert_eq!(
            fs::read(clone.join("released/results.csv")).unwrap(),
            b"result\n84\n"
        );
        assert!(!clone.join(".projr/v1.2.4").exists());
    }
}

#[test]
fn a_published_build_with_an_invalid_end_hook_stage_marker_retains_the_release_version() {
    let f = Fixture::new(false);
    let path = f.root.join("_projr.yml");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("  scripts:", "  hooks: {post: [marker.py]}\n  scripts:"),
    )
    .unwrap();
    fs::write(
        f.root.join("marker.py"),
        "from pathlib import Path\nPath('.projr/v1.2.4/.gitignore').write_text('!')\n",
    )
    .unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "invalid marker left by end hook"]);
    let built = f.build(false);
    assert!(!built.status.success());
    assert!(
        String::from_utf8_lossy(&built.stderr).contains("Internal staging .gitignore was modified")
    );
    assert_eq!(f.text(&["show", "HEAD:./VERSION"]), "v1.2.4");
    assert_eq!(fs::read(f.root.join("VERSION")).unwrap(), b"v1.2.4\n");
}

#[test]
fn replay_analysis_can_read_the_safe_output_written_by_a_start_hook_without_a_cache() {
    let f = Fixture::new(false);
    let path = f.root.join("_projr.yml");
    let config = fs::read_to_string(&path)
        .unwrap()
        .replace("  cache: {path: cache}\n", "")
        .replace("  scripts:", "  hooks: {pre: [prepare.py]}\n  scripts:");
    fs::write(path, config).unwrap();
    let locate = "import json, os, subprocess\nfrom pathlib import Path\np = Path(json.loads(subprocess.check_output([os.environ['PROJCLI_TEST_BINARY'], '--machine', 'path', 'get', '--label', 'output']))['result']['path'])\n";
    fs::write(
        f.root.join("prepare.py"),
        format!("{locate}p.parent.mkdir()\np.mkdir()\n(p/'input').write_text('from hook')\n"),
    )
    .unwrap();
    fs::write(
        f.root.join("analysis.py"),
        format!("{locate}(p/'result').write_bytes((p/'input').read_bytes())\n"),
    )
    .unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "stage input from start hook"]);
    let built = f.build(false);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let replay = f.replay("from-hook", &["--version", "1.2.4"]);
    assert!(
        replay.status.success(),
        "{}",
        String::from_utf8_lossy(&replay.stderr)
    );
    assert_eq!(
        fs::read(f.root.parent().unwrap().join("from-hook/released/result")).unwrap(),
        b"from hook"
    );
}

#[test]
fn reproduce_executes_release_scripts_in_a_detached_clone_without_publishing_or_bumping() {
    let f = Fixture::new(true);
    // The recorded raw files are tracked in Git. The analysis must actually
    // run at the selected version; the release's final result is also tracked.
    fs::create_dir(f.root.join("raw")).unwrap();
    fs::write(f.root.join("raw/in"), "known bytes").unwrap();
    let config = f.root.join("_projr.yml");
    let text = fs::read_to_string(&config)
        .unwrap()
        .replace("  cache:", "  raw: {path: raw, ignore: []}\n  cache:");
    fs::write(config, text).unwrap();
    fs::write(f.root.join("analysis.py"),r#"import os,json,subprocess
from pathlib import Path
def query(*args):
    return json.loads(subprocess.check_output([os.environ['PROJCLI_TEST_BINARY'],'--machine',*args]))['result']
out=Path(query('path','get','--label','output','results.csv')['path'])
out.parent.mkdir(parents=True,exist_ok=True)
out.write_bytes(Path('raw/in').read_bytes()+query('version','get')['text'].encode())
print('analysis replay witness')
"#).unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "tracked raw inputs and analysis"]);
    let build = f.build(false);
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let release = f.text(&["rev-parse", "HEAD"]);
    let version = fs::read(f.root.join("VERSION")).unwrap();
    let refs = f.git_at(&f.upstream, &["show-ref"]);
    let status = f.git(&["status", "--porcelain"]);
    let parent = f.root.parent().unwrap().canonicalize().unwrap();
    let replay = |name: &str, args: &[&str]| {
        f.command(env!("CARGO_BIN_EXE_proj"))
            .args(["--machine", "--project"])
            .arg(&f.root)
            .args(["reproduce", "--path"])
            .arg(parent.join(name))
            .args(args)
            .env("PROJCLI_TEST_BINARY", env!("CARGO_BIN_EXE_proj"))
            .output()
            .unwrap()
    };
    // previous.csv was a stale tracked output that the original build retained.
    // Its absence proves the clone really started clean.
    let out = replay("run", &["--version", "1.2.4"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let report = &value["result"]["replay"];
    assert_eq!(report["comparison"]["exact"], false);
    assert_eq!(report["comparison"]["directories"][0]["missing"], 1);
    assert_eq!(report["comparison"]["directories"][0]["identical"], 1);
    assert_eq!(report["checkout"]["build_commit"], release);
    assert!(String::from_utf8_lossy(&out.stderr).contains("analysis replay witness"));
    let fork = parent.join("run");
    assert_eq!(
        fs::read(fork.join("released/results.csv")).unwrap(),
        fs::read(f.root.join("released/results.csv")).unwrap()
    );
    assert!(!fork.join("released/previous.csv").exists());
    assert_eq!(
        f.git_at(&fork, &["show", "HEAD:VERSION"]),
        fs::read(fork.join("VERSION")).unwrap()
    );
    assert_eq!(
        f.git_at(&fork, &["rev-parse", "HEAD"]),
        f.git(&["rev-parse", "HEAD"])
    );
    assert_eq!(f.git_at(&f.upstream, &["show-ref"]), refs);
    assert_eq!(f.git(&["status", "--porcelain"]), status);
    assert_eq!(fs::read(f.root.join("VERSION")).unwrap(), version);

    // Run the first release's code against a newer build's changed raw bytes.
    // The baseline has no stale result; every generated file must now match.
    fs::write(f.root.join("raw/in"), "next input").unwrap();
    fs::remove_file(f.root.join("released/previous.csv")).unwrap();
    f.git(&["add", "-A"]);
    f.git(&[
        "commit",
        "-m",
        "change the raw input and remove the obsolete output",
    ]);
    let build = f.build(false);
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let baseline_commit = f.text(&["rev-parse", "HEAD"]);
    let refs = f.git_at(&f.upstream, &["show-ref"]);
    let out = replay("exact", &["--commit", &release, "--version", "1.2.5"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let report = &value["result"]["replay"];
    assert_eq!(report["comparison"]["exact"], true);
    assert_eq!(report["checkout"]["code_commit"], release);
    assert_eq!(report["checkout"]["build_commit"], baseline_commit);
    assert_eq!(
        fs::read(parent.join("exact/raw/in")).unwrap(),
        b"next input"
    );
    assert_eq!(
        fs::read(parent.join("exact/released/results.csv")).unwrap(),
        fs::read(f.root.join("released/results.csv")).unwrap()
    );
    assert_eq!(
        fs::read(parent.join("exact/VERSION")).unwrap(),
        f.git(&["show", &format!("{release}:VERSION")])
    );
    assert_eq!(f.git_at(&f.upstream, &["show-ref"]), refs);

    // An unsupported dependency environment stops before the analysis.
    fs::write(f.root.join("renv.lock"), "{}").unwrap();
    f.git(&["add", "renv.lock"]);
    f.git(&["commit", "-m", "declare dependency environment"]);
    let code = f.text(&["rev-parse", "HEAD"]);
    let out = replay("unsupported", &["--commit", &code, "--version", "1.2.5"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Dependency reconstruction"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("analysis replay witness"));
    assert_eq!(f.git_at(&f.upstream, &["show-ref"]), refs);
}

#[test]
fn push_first_latest_rejects_renv_overlap_before_claiming_the_profile() {
    let f = Fixture::new(true);
    let config = f.root.join("_projr.yml");
    let yaml = fs::read_to_string(&config).unwrap().replace(
        "  scripts:",
        "  renv: false\n  dest: [delivery]\n  scripts:",
    );
    fs::write(
        config,
        yaml + "profile: {renv: paper}\nremotes:\n  local:\n    delivery: {path: renv/profiles/paper, structure: latest, content: [output]}\n",
    ).unwrap();
    let profile = f.root.join("renv/profiles/paper");
    fs::create_dir_all(profile.join(".projr")).unwrap();
    fs::write(profile.join("renv.lock"), "{}").unwrap();
    // A foreign claim exposes even a transient lock attempt during history capture.
    let claim = profile.join(".projr/build.lock");
    fs::write(
        f.root.join(".gitignore"),
        "cache/\nrenv/profiles/paper/.projr/build.lock\n",
    )
    .unwrap();
    fs::write(&claim, "other writer").unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "select latest inside the renv profile"]);
    f.git(&["push", "fixture-upstream", &format!("HEAD:{TARGET}")]);
    assert_eq!(f.text(&["status", "--porcelain"]), "");

    let result = f.build(false);
    let error = String::from_utf8_lossy(&result.stderr);
    assert_eq!(fs::read(&claim).unwrap(), b"other writer");
    assert!(
        !result.status.success() && error.contains("overlaps selected renv state"),
        "{error}"
    );
}

#[test]
fn replay_refuses_a_selected_renv_profile_even_without_the_local_override() {
    let f = Fixture::new(false);
    let base = f.root.join("_projr.yml");
    fs::write(
        &base,
        fs::read_to_string(&base).unwrap().replace(
            "  scripts:",
            "  renv: false\n  hooks: {pre: [hook.py]}\n  scripts:",
        ),
    )
    .unwrap();
    fs::write(
        f.root.join("hook.py"),
        "import os\nprint('hook ran')\nassert os.environ['RENV_PROFILE'] == 'paper'\n",
    )
    .unwrap();
    fs::create_dir_all(f.root.join("renv/profiles/paper")).unwrap();
    fs::write(f.root.join("renv/profiles/paper/renv.lock"), "{}").unwrap();
    fs::write(f.root.join(".gitignore"), "cache/\n_projr-local.yml\n").unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "use a local renv selection"]);
    fs::write(f.root.join("_projr-local.yml"), "profile: {renv: paper}\n").unwrap();
    let result = f.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let replay = f.replay("without-profile", &["--version", "1.2.4"]);
    let error = String::from_utf8_lossy(&replay.stderr);
    assert!(
        !replay.status.success() && error.contains("selected renv profile"),
        "{error}"
    );
    assert!(!error.contains("hook ran"));
}

#[test]
fn replay_refuses_the_renv_profile_in_a_projr_markdown_entry_before_hooks() {
    let f = Fixture::new(false);
    fs::write(
        f.root.join("_projr.yml"),
        "directories: {output: {path: released}}\nbuild: {renv: false, hooks: {pre: [early.py]}, scripts: []}\n",
    ).unwrap();
    fs::write(f.root.join("early.py"), "raise RuntimeError('hook ran')\n").unwrap();
    fs::create_dir_all(f.root.join("renv/profiles/paper")).unwrap();
    fs::write(f.root.join("renv/profiles/paper/renv.lock"), "{}").unwrap();
    fs::create_dir_all(f.root.join(".projr")).unwrap();
    fs::write(
        f.root.join(".projr/BUILDLOG.md"),
        "#### v2.0.1: Completed\n\n**Metadata**\n\n**`projr` config**\n\n```yaml\nprofile: {renv: paper}\nbuild: {renv: false}\n```\n",
    ).unwrap();
    fs::write(f.root.join("VERSION"), "v2.0.1\n").unwrap();
    fs::write(
        f.root.join("manifest.csv"),
        "label,fn,version,hash\noutput,,v2.0.1,\n",
    )
    .unwrap();
    f.git(&["add", "-A"]);
    f.git(&[
        "commit",
        "-m",
        "Record a profile supplied by a local override",
    ]);
    let result = f.replay("markdown-renv", &["--version", "2.0.1"]);
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success() && error.contains("selected renv profile"),
        "{error}"
    );
    assert!(!error.contains("hook ran"));
}

#[test]
fn reproduce_requires_original_plan_and_all_recorded_raw_labels() {
    let f = Fixture::new(false);
    let ignore = f.root.join(".gitignore");
    let mut ignored = fs::read_to_string(&ignore).unwrap();
    ignored.push_str("_projr-local.yml\n");
    fs::write(ignore, ignored).unwrap();
    fs::write(f.root.join("hook.py"), "print('hook ran')\n").unwrap();
    let base = f.root.join("_projr.yml");
    fs::write(
        &base,
        fs::read_to_string(&base)
            .unwrap()
            .replace("  scripts:", "  hooks: {pre: [hook.py]}\n  scripts:"),
    )
    .unwrap();
    let alternate = f.text(&["rev-parse", "HEAD"]);
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "track hooks and leave local policy ignored"]);
    fs::write(
        f.root.join("_projr-local.yml"),
        "parameters: {value: local}\ndirectories:\n  raw-hidden: {path: hidden, ignore: []}\n",
    )
    .unwrap();
    fs::create_dir(f.root.join("hidden")).unwrap();
    fs::write(f.root.join("hidden/value"), "input").unwrap();
    f.git(&["add", "hidden/value"]);
    f.git(&["commit", "-m", "track input bytes"]);
    let built = f.build(false);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    for (name, args, message) in [
        (
            "same",
            vec!["--version", "1.2.4"],
            "Effective configuration differs",
        ),
        (
            "alternate",
            vec!["--version", "1.2.4", "--commit", &alternate],
            "raw label missing",
        ),
    ] {
        let out = f.replay(name, &args);
        assert!(!out.status.success());
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains(message), "{error}");
        assert!(!error.contains("hook ran"), "{error}");
    }
}

#[test]
fn reproduce_verifies_raw_after_start_hooks_and_protects_unselected_scripts() {
    let f = Fixture::new(false);
    let base = f.root.join("_projr.yml");
    let config = fs::read_to_string(&base)
        .unwrap()
        .replace("  cache:", "  raw: {path: raw, ignore: []}\n  cache:")
        .replace("  scripts:", "  hooks: {pre: [prepare.py]}\n  scripts:");
    fs::write(&base, &config).unwrap();
    fs::create_dir(f.root.join("raw")).unwrap();
    fs::write(f.root.join("raw/in"), "seed").unwrap();
    fs::write(
        f.root.join("prepare.py"),
        "with open('raw/in','ab') as f: f.write(b'append')\n",
    )
    .unwrap();
    fs::write(f.root.join("analysis.py"), "print('analysis ran')\n").unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "start hook prepares analysis input"]);
    let built = f.build(false);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let out = f.replay("twice", &[]);
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("differs from the recorded release after start hooks"),
        "{error}"
    );
    assert!(!error.contains("analysis ran"), "{error}");
    fs::write(
        &base,
        config.replace("  cache:", "  scripts-extra: {path: released}\n  cache:"),
    )
    .unwrap();
    fs::write(f.root.join("released/extra.py"), "keep").unwrap();
    f.git(&["add", "-A"]);
    f.git(&[
        "commit",
        "-m",
        "alternate checkout overlaps unselected script group",
    ]);
    let head = f.text(&["rev-parse", "HEAD"]);
    let out = f.replay("overlap", &["--version", "1.2.4", "--commit", &head]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("overlaps the source"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read(f.root.parent().unwrap().join("overlap/released/extra.py")).unwrap(),
        b"keep"
    );
}

#[test]
fn reproduce_validates_selected_source_bytes_and_promotes_empty_directories() {
    let f = Fixture::new(false);
    let base = f.root.join("_projr.yml");
    fs::write(
        &base,
        fs::read_to_string(&base)
            .unwrap()
            .replace("  scripts:", "  hooks: {post: [check.py]}\n  scripts:"),
    )
    .unwrap();
    fs::write(
        f.root.join("check.py"),
        "from pathlib import Path\nassert Path('released/empty').is_dir()\n",
    )
    .unwrap();
    let script = f.root.join("analysis.py");
    let analysis =
        fs::read_to_string(&script).unwrap() + "\n(target.parent/'empty').mkdir(exist_ok=True)\n";
    fs::write(&script, &analysis).unwrap();
    f.git(&["add", "-A"]);
    f.git(&[
        "commit",
        "-m",
        "post-hook consumes an empty output directory",
    ]);
    let built = f.build(false);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let out = f.replay("empty", &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        f.root
            .parent()
            .unwrap()
            .join("empty/released/empty")
            .is_dir()
    );

    // Git normalizes the original working copy's CRLF script to LF in the
    // commit. Its paths and outputs still match, but the startup bytes differ.
    fs::write(f.root.join(".gitattributes"), "analysis.py text eol=lf\n").unwrap();
    fs::write(&script, analysis.replace('\n', "\r\n")).unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "normalize script bytes when committing"]);
    let built = f.build(false);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let out = f.replay("changed-source", &[]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Selected scripts or hooks differ"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn reproduce_projr_buildlog_tracks_legacy_delayed_and_moved_records() {
    let f = Fixture::new(false);
    let parent = f.root.parent().unwrap().canonicalize().unwrap();
    let record = |msg| {
        f.git(&["add", "-A"]);
        f.git(&["commit", "-m", msg]);
        f.text(&["rev-parse", "HEAD"])
    };
    let replay = |name: &str, checkout: bool, args: &[&str]| {
        let mut cmd = f.command(env!("CARGO_BIN_EXE_proj"));
        cmd.args(["--machine", "--project"])
            .arg(&f.root)
            .arg("reproduce");
        if checkout {
            cmd.arg("checkout");
        }
        cmd.arg("--path")
            .arg(parent.join(name))
            .args(args)
            .output()
            .unwrap()
    };
    fs::write(
        f.root.join("_projr.yml"),
        "directories:\n  output: {path: released}\nbuild: {scripts: []}\n",
    )
    .unwrap();
    fs::write(
        f.root.join("_projr--report.yml"),
        "build: {pipeline: report}\npipelines:\n  report: {scripts: [analysis.py]}\n",
    )
    .unwrap();
    fs::write(
        f.root.join("analysis.py"),
        "from pathlib import Path\nPath('released/done').write_bytes(b'result')\n",
    )
    .unwrap();
    fs::write(f.root.join("VERSION"), "v1.2.1\n").unwrap();
    let earlier_code = record("Snapshot pre-build");
    fs::write(
        f.root.join("analysis.py"),
        "raise Exception('ordinary commit')\n",
    )
    .unwrap();
    f.git(&["add", "-A"]);
    f.git(&[
        "commit",
        "-m",
        "Ordinary commit",
        "-m",
        "Snapshot pre-build",
    ]);
    fs::write(f.root.join("VERSION"), "v1.2.2\n").unwrap();
    fs::write(
        f.root.join("analysis.py"),
        "raise Exception('wrong code')\n",
    )
    .unwrap();
    let log = "#### v1.2.1: 2026-12-01\n\n**Description**\n\n- `projr` profile: wrong\n\n**Metadata**\n\n- `projr` profile: \n-report\n\n";
    fs::write(f.root.join("BUILDLOG.md"), log).unwrap();
    fs::write(
        f.root.join("manifest.csv"),
        "label,fn,version,hash\noutput,done,v1.2.1,b4a88417b3d0170d754c647c30b7216a\n",
    )
    .unwrap();
    let first_record = record("Snapshot pre-build");
    let first = replay("earlier-code", false, &[]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    let result = &value["result"]["replay"];
    assert_eq!(result["checkout"]["build_commit"], first_record);
    assert_eq!(result["checkout"]["code_commit"], earlier_code);
    assert_eq!(result["comparison"]["exact"], true, "{value}");
    fs::create_dir_all(f.root.join(".projr")).unwrap();
    fs::remove_file(f.root.join("BUILDLOG.md")).unwrap();
    let newer = format!("### v1.2.2: 2026-12-02\n\n{log}");
    fs::write(f.root.join(".projr/BUILDLOG.md"), &newer).unwrap();
    let second = record("Build v1.2.2: move log to project metadata");
    for (name, args, build, code) in [
        ("new-release", vec![], &second, &second),
        (
            "moved-header",
            vec!["--version", "1.2.1"],
            &first_record,
            &earlier_code,
        ),
        (
            "two-selectors",
            vec!["--version", "1.2.1", "--commit", &second],
            &first_record,
            &second,
        ),
    ] {
        let out = replay(name, true, &args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["result"]["checkout"]["build_commit"], *build);
        assert_eq!(value["result"]["checkout"]["code_commit"], *code);
    }
    fs::write(f.root.join(".projr/BUILDLOG.md"), log).unwrap();
    record("Remove only the newest header");
    let out = replay("partial", true, &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["result"]["checkout"]["build_commit"], second);

    let claimed = "## v9.0.0: native release";
    fs::write(
        f.root.join(".projr/BUILDLOG.md"),
        format!("{claimed}\n\n- Attempt: attempt-000000000000000000000000\n\n{log}"),
    )
    .unwrap();
    record("Attempt-marked native entry without verified native evidence");
    fs::write(
        f.root.join(".projr/BUILDLOG.md"),
        format!("{claimed}\n\n{log}"),
    )
    .unwrap();
    record("Remove the attempt marker");
    assert!(
        !replay("not-legacy", true, &["--version", "9.0.0"])
            .status
            .success()
    );
    fs::write(f.root.join(".projr/BUILDLOG.md"), log).unwrap();
    record("Remove the native header");
    fs::write(
        f.root.join(".projr/BUILDLOG.md"),
        format!("{claimed}\n\n{log}"),
    )
    .unwrap();
    record("Reinsert native release without its marker");
    assert!(
        !replay("not-reintroduced", true, &["--version", "9.0.0"])
            .status
            .success()
    );

    fs::write(
        f.root.join(".projr/BUILDLOG.md"),
        format!("## v3.0.0: imported\n\n{newer}"),
    )
    .unwrap();
    let imported = record("Snapshot pre-build");
    let out = replay("missing-code", true, &["--version", "3.0.0"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Supply --commit and --version"));
    fs::remove_file(f.root.join(".projr/BUILDLOG.md")).unwrap();
    record("Remove the log from current project");
    let out = replay(
        "deleted",
        true,
        &["--version", "3.0.0", "--commit", &second],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["result"]["checkout"]["build_commit"], imported);
}

#[test]
fn reproduce_resolves_housekeeping_and_recorded_profile_and_pipeline_before_hooks() {
    let f = Fixture::new(false);
    let config = f.root.join("_projr.yml");
    let mut base = fs::read_to_string(&config).unwrap().replace(
        "  scripts: [analysis.py]",
        "  scripts: []\n  pipeline: other\n  hooks: {pre: [start.Py]}",
    );
    base.push_str(
        "profile: {always: [shared, plain]}\npipelines:\n  other: {scripts: [other.py]}\n  selected: {scripts: [selected.Py]}\n",
    );
    fs::write(&config, base).unwrap();
    fs::rename(f.root.join("analysis.py"), f.root.join("selected.Py")).unwrap();
    fs::write(f.root.join("_projr-shared.yml"), "parameters: {seed: 42}\n").unwrap();
    fs::write(f.root.join("start.Py"), r#"import json, os, subprocess
with open(os.environ['PROJ_RUN_CONTEXT'], encoding='utf-8') as stream:
    assert json.load(stream)['quarto_profiles'] == ['print']
# The build selects plain first, but an explicit reset keeps shared first.
config = json.loads(subprocess.check_output([os.environ['PROJCLI_TEST_BINARY'], 'yml', 'get', '--profile', 'default']))
assert config['parameters']['seed'] == 42, config
print('replay start hook')
"#).unwrap();
    fs::write(
        f.root.join("other.py"),
        "raise Exception('wrong pipeline')\n",
    )
    .unwrap();
    fs::write(f.root.join("README.Rmd"), "README opt-out fixture\n").unwrap();
    fs::create_dir_all(f.root.join(".projr/config")).unwrap();
    let profile = f.root.join(".projr/config/plain.yml");
    fs::write(
        &profile,
        "profile: {quarto: print}\nparameters: {seed: 7}\nbuild:\n  r: {readme: false}\n  cite: {cff: true}\n",
    )
    .unwrap();
    f.git(&["add", "-A"]);
    f.git(&[
        "commit",
        "-m",
        "tracked script-only profile and pipeline override",
    ]);
    let built = f
        .command(env!("CARGO_BIN_EXE_proj"))
        .args([
            "--non-interactive",
            "build",
            "--profile",
            "plain",
            "--pipeline",
            "selected",
            "--description",
            "pipeline override",
        ])
        .env("PROJCLI_TEST_FAIL_ANALYSIS", "0")
        .env("PROJCLI_TEST_BINARY", env!("CARGO_BIN_EXE_proj"))
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let result = f.replay("successful", &[]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stderr).contains("replay start hook"));
    let result_dir = f
        .root
        .parent()
        .unwrap()
        .join("successful/released/results.csv");
    assert_eq!(fs::read(result_dir).unwrap(), b"result\n84\n");

    // Selecting an absent file above is a no-op; an existing citation must be
    // rejected before the replay hook, even when its version is already current.
    fs::write(f.root.join("CITATION.cff"), "version: '1.2.4'\n").unwrap();
    f.git(&["add", "CITATION.cff"]);
    f.git(&["commit", "-m", "select an authored citation"]);
    let head = f.text(&["rev-parse", "HEAD"]);
    let result = f.replay(
        "selected-citation",
        &["--version", "1.2.4", "--commit", &head],
    );
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("Replay of citation updates"), "{error}");
    assert!(!error.contains("replay start hook"), "{error}");
    for name in ["automatic-readme", "automatic-renv"] {
        if name == "automatic-readme" {
            fs::write(&profile, "{}\n").unwrap();
        } else {
            fs::remove_file(f.root.join("README.Rmd")).unwrap();
            fs::create_dir(f.root.join("renv")).unwrap();
            fs::write(f.root.join("renv/activate.R"), "# fixture\n").unwrap();
        }
        f.git(&["add", "-A"]);
        f.git(&["commit", "-m", name]);
        let head = f.text(&["rev-parse", "HEAD"]);
        let result = f.replay(name, &["--version", "1.2.4", "--commit", &head]);
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("R package housekeeping"), "{error}");
        assert!(!error.contains("replay start hook"), "{error}");
    }
}

#[test]
fn replay_checks_tagged_inputs_after_hooks_and_compares_tagged_outputs() {
    let f = Fixture::new(false);
    use proj::manifest_store as store;
    fs::write(f.root.join("_projr.yml"), "directories: {raw: {path: raw}, raw-other: {path: other}, output: {path: released}}\nbuild: {scripts: [analysis.py], hooks: {pre: [start.py]}}\n").unwrap();
    fs::create_dir_all(f.root.join(".projr")).unwrap();
    fs::write(
        f.root.join(".projr/BUILDLOG.md"),
        "#### v2.0.0: Completed\n",
    )
    .unwrap();
    fs::write(f.root.join("VERSION"), "v2.0.0\n").unwrap();
    fs::create_dir_all(f.root.join("raw")).unwrap();
    fs::write(f.root.join("raw/in"), "abc").unwrap();
    let rows = format!(
        "label,fn,version,hash\nraw,in,v2.0.0,blake3:{}\nraw-other,in,v2.0.0,sha256:{}\noutput,done,v2.0.0,md5:900150983cd24fb0d6963f7d28e17f72\n",
        blake3::hash(b"abc"),
        store::sha256_hex(b"abc")
    );
    let physical_root = f.root.canonicalize().unwrap();
    let root = camino::Utf8Path::from_path(&physical_root).unwrap();
    fs::write(root.join("manifest.csv"), rows).unwrap();
    store::write_project(root, &[]).unwrap();
    // Git retains only the snapshot ID for the second input.
    let manifests = store::project_store(root);
    let index = store::read_index(&manifests, Some("raw-other")).unwrap();
    fs::remove_file(manifests.join(store::snapshot_path(&index[0]))).unwrap();
    fs::create_dir_all(root.join("_archive/raw-other/v2.0.0")).unwrap();
    fs::rename(
        root.join("manifest.csv"),
        root.join("_archive/manifest.csv"),
    )
    .unwrap();
    fs::write(root.join("_archive/raw-other/v2.0.0/in"), "abc").unwrap();
    fs::write(root.join(".gitignore"), "/_archive/\n").unwrap();
    fs::write(root.join("analysis.py"), "from pathlib import Path\nassert Path('other/in').read_bytes() == Path('raw/in').read_bytes()\nPath('released/done').write_bytes(Path('raw/in').read_bytes())\n").unwrap();
    fs::write(f.root.join("start.py"), "").unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "record tagged input and output"]);
    let result = f.replay("tagged", &["--version", "2.0.0"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        report["result"]["replay"]["comparison"]["exact"], true,
        "{report}"
    );

    // Only the earlier indexed version has the list and payload for Git's ID.
    let archive = root.join("_archive");
    let csv = archive.join("manifest.csv");
    let mut rows = proj::manifest::read(&csv).unwrap();
    rows.retain(|row| row.label == "raw-other");
    rows[0].version = "v1.9.0".into();
    store::write(&archive.join("manifests"), &rows, None, false).unwrap();
    fs::remove_file(csv).unwrap();
    fs::rename(
        archive.join("raw-other/v2.0.0"),
        archive.join("raw-other/v1.9.0"),
    )
    .unwrap();
    let result = f.replay("older", &["--version", "2.0.0"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    fs::write(
        f.root.join("start.py"),
        "open('raw/in', 'w').write('abd')\n",
    )
    .unwrap();
    f.git(&["commit", "-am", "change input in hook"]);
    let head = f.text(&["rev-parse", "HEAD"]);
    let result = f.replay("edited", &["--version", "2.0.0", "--commit", &head]);
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(
        error.contains("differs from the recorded release after start hooks"),
        "{error}"
    );

    // An older match cannot override a conflicting exact-version identity.
    rows[0].version = "v2.0.0".into();
    rows[0].hash = format!("sha256:{}", store::sha256_hex(b"different"));
    store::write(&archive.join("manifests"), &rows, None, false).unwrap();
    let result = f.replay("conflict", &["--version", "2.0.0", "--commit", &head]);
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(
        error.contains("Sources disagree about raw-other"),
        "{error}"
    );
}

#[test]
fn reproduce_projr_uses_recorded_pipeline_and_ordered_multiline_profiles() {
    let f = Fixture::new(false);
    // The checkout's current always list cannot add to historical metadata.
    fs::write(
        f.root.join("_projr-late.yml"),
        "directories: {output: {path: wrong}}\n",
    )
    .unwrap();
    let config = r#"profile: {always: late}
directories:
  output: {path: released}
build: {scripts: [inline.py], pipeline: default}
pipelines:
  default: {scripts: [configured.py]}
  fit: {scripts: [fit.py]}
  report: {scripts: [report.py]}
"#;
    fs::write(f.root.join("_projr.yml"), config).unwrap();
    fs::create_dir_all(f.root.join(".projr/config")).unwrap();
    for profile in ["research", "print"] {
        fs::write(f.root.join(format!(".projr/config/{profile}.yml")), "{}\n").unwrap();
    }
    for script in ["inline", "configured", "fit", "report"] {
        let code = format!(
            "import os\nassert os.environ['PROJR_PROFILE'] == 'research,print'\nwith open('released/done', 'ab') as f: f.write(b'{script} ')\n"
        );
        fs::write(f.root.join(format!("{script}.py")), code).unwrap();
    }
    // Native Metadata follows the full description, which may quote a BUILDLOG example.
    let description = "**Description**\n\n**Metadata**\n- `projr` profile: unrelated\n\n**Pipeline**\n\n```yaml\nname: unrelated\n```";
    let example = "~~~~markdown\n**Metadata**\n- `projr` profile: spurious\n**Pipeline**\n```yaml\nname: spurious\n```\n~~~~";
    let mut history = String::new();
    let cases = [
        (None, "inline configured "),
        (Some("name: []"), "inline "),
        (
            Some(
                "name:\n- report\n- fit\nscripts:\n- report.py\n- fit.py\nhooks: {pre: [], post: []}",
            ),
            "inline report fit ",
        ),
        (Some("name: fit"), "inline fit "),
    ];
    for (index, (pipeline, expected)) in cases.into_iter().enumerate() {
        let version = format!("v2.0.{index}");
        let section = pipeline
            .map(|yaml| format!("**Pipeline**\n\n```yaml\n{yaml}\n```\n"))
            .unwrap_or_default();
        history = format!(
            "#### {version}: Completed\n\n{description}\n\n**Metadata**\n\n- `projr` profile:\nresearch\nprint\n\n{section}\n{example}\n{history}"
        );
        fs::write(f.root.join(".projr/BUILDLOG.md"), &history).unwrap();
        let hash = md5::compute(expected);
        let manifest = format!("label,fn,version,hash\noutput,done,{version},{hash:x}\n");
        fs::write(f.root.join("manifest.csv"), manifest).unwrap();
        fs::write(f.root.join("VERSION"), format!("{version}\n")).unwrap();
        f.git(&["add", "-A"]);
        f.git(&["commit", "-m", &format!("Record {version}")]);
        let result = f.replay(&format!("history-{index}"), &["--version", &version]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(
            report["result"]["replay"]["comparison"]["exact"], true,
            "{report}"
        );
    }
}

#[test]
fn reproduce_retains_curated_package_data_and_checks_includes_before_hooks() {
    let f = Fixture::new(false);
    let base = f.root.join("_projr.yml");
    let config = fs::read_to_string(&base)
        .unwrap()
        .replace("  cache:", "  output-r-data: {}\n  cache:")
        .replace("  scripts:", "  hooks: {pre: [start.py]}\n  scripts:");
    fs::write(&base, &config).unwrap();
    fs::create_dir(f.root.join("data")).unwrap();
    fs::write(f.root.join("data/curated.rda"), b"curated dataset").unwrap();
    fs::write(f.root.join("start.py"), "print('include guard witness')\n").unwrap();
    let script = f.root.join("analysis.py");
    let analysis = fs::read_to_string(&script).unwrap().replace(
        "target.write_bytes(b'result\\n84\\n')",
        "target.write_bytes(Path('data/curated.rda').read_bytes())",
    );
    fs::write(script, analysis).unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "read tracked curated package data"]);
    let built = f.build(false);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let replay = f.replay("curated", &[]);
    assert!(
        replay.status.success(),
        "{}",
        String::from_utf8_lossy(&replay.stderr)
    );
    let clone = f.root.parent().unwrap().join("curated");
    assert_eq!(
        fs::read(clone.join("data/curated.rda")).unwrap(),
        b"curated dataset"
    );
    assert_eq!(
        fs::read(clone.join("released/results.csv")).unwrap(),
        b"curated dataset"
    );

    fs::write(
        base,
        config.replace(
            "  cache:",
            "  output-copy: {path: copy, include: [output]}\n  cache:",
        ),
    )
    .unwrap();
    f.git(&["add", "-A"]);
    f.git(&[
        "commit",
        "-m",
        "select directory includes in alternate revision",
    ]);
    let head = f.text(&["rev-parse", "HEAD"]);
    let result = f.replay("includes", &["--version", "1.2.4", "--commit", &head]);
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(error.contains("Replay of directory includes"), "{error}");
    assert!(!error.contains("include guard witness"), "{error}");
}

#[test]
fn reproduce_reads_git_ignored_raw_inputs_from_the_recorded_local_archive() {
    let f = Fixture::new(false);
    let config = f.root.join("_projr.yml");
    let yaml = fs::read_to_string(&config)
        .unwrap()
        .replace("  cache:", "  raw: {path: raw, ignore: [git]}\n  cache:")
        .replace("  scripts:", "  dest: [saved]\n  scripts:");
    fs::write(config,format!("{yaml}\nremotes:\n  local:\n    saved:\n      path: ~/saved/@uuid\n      content: [raw]\n      send: {{inspect: file}}\n")).unwrap();
    fs::create_dir_all(f.root.join("raw")).unwrap();
    fs::write(f.root.join("raw/in"), b"saved input").unwrap();
    fs::write(f.root.join(".gitignore"), "/raw/\n/cache/\n/~/\n").unwrap();
    fs::write(f.root.join("analysis.py"),"from pathlib import Path\nPath('released').mkdir(exist_ok=True)\nPath('released/result').write_bytes(Path('raw/in').read_bytes())\n").unwrap();
    fs::remove_file(f.root.join("released/previous.csv")).unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "keep raw inputs in a templated archive"]);
    let built = f.build(false);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    assert!(f.git(&["ls-tree", "HEAD", "--", "raw"]).is_empty());
    let store = fs::read_dir(f.root.join("~/saved"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let payload = store.join("raw/v1.2.4/in");
    assert_eq!(fs::read(&payload).unwrap(), b"saved input");
    fs::write(f.root.join("raw/in"), b"later workspace edit").unwrap();
    for (name, args) in [
        ("auto", vec![]),
        ("explicit", vec!["--destination", "local:saved"]),
    ] {
        let out = f.replay(name, &args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["result"]["replay"]["comparison"]["exact"], true, "{v}");
        assert_eq!(
            fs::read(f.root.parent().unwrap().join(name).join("raw/in")).unwrap(),
            b"saved input"
        );
    }
    fs::write(&payload, "corrupt").unwrap();
    let out = f.replay("bad-input", &[]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("exact archive payload contradicts"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!f.root.parent().unwrap().join("bad-input/raw/in").exists());
    assert_eq!(
        fs::read(f.root.join("raw/in")).unwrap(),
        b"later workspace edit"
    );
    assert_eq!(fs::read(&payload).unwrap(), b"corrupt");
}

#[test]
fn reproduce_renders_standalone_documents_with_the_installed_native_renderers() {
    let f = Fixture::new(false);
    let mut docs = Vec::new();
    if f.command("quarto")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        docs.push(("report.qmd", "format: html"));
    }
    if f.command("Rscript").args(["-e","quit(status=if(requireNamespace('rmarkdown', quietly=TRUE) && rmarkdown::pandoc_available()) 0L else 1L)"]).output().is_ok_and(|o|o.status.success()) {
        docs.push(("note.Rmd","output: html_document"));
    }
    if std::env::var_os("PROJCLI_TEST_REQUIRE_REPLAY_RENDERERS").is_some() {
        assert_eq!(
            docs.len(),
            2,
            "Both Quarto and R Markdown must be available"
        );
    }
    if docs.is_empty() {
        return;
    }
    let config = f.root.join("_projr.yml");
    let yml = fs::read_to_string(&config)
        .unwrap()
        .replace(
            "  cache:",
            "  scripts-reports: {path: reports}\n  docs: {path: site, ignore: []}\n  cache:",
        )
        .replace("  cache: {path: cache}\n", "")
        .replace(
            "scripts: [analysis.py]",
            "scripts: [scripts-reports, scratch.py]",
        );
    fs::write(
        config,
        format!("{yml}\nsettings: {{self-contained-html: false}}\n"),
    )
    .unwrap();
    fs::write(
        f.root.join("scratch.py"),
        "from pathlib import Path\nPath('site').mkdir(exist_ok=True)\nPath('site/discard.txt').write_text('analysis scratch')\n",
    )
    .unwrap();
    fs::create_dir_all(f.root.join("reports")).unwrap();
    fs::write(
        f.root.join("reports/sentinel.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="3" height="2"/>"#,
    )
    .unwrap();
    for (name, format) in &docs {
        let image = if name.ends_with(".qmd") {
            "![sentinel](sentinel.svg)"
        } else {
            ""
        };
        fs::write(
            f.root.join("reports").join(name),
            format!("---\ntitle: Replay fixture\n{format}\n---\n\nVerified document replay.\n\n{image}\n"),
        )
        .unwrap();
        fs::write(
            f.root.join("reports").join(name).with_extension("html"),
            b"original native output",
        )
        .unwrap();
    }
    f.git(&["add", "-A"]);
    f.git(&[
        "commit",
        "-m",
        "track standalone documents and original native products",
    ]);
    let build = f.build(false);
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let out = f.replay("rendered", &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let checkout = f.root.parent().unwrap().join("rendered");
    assert!(!f.root.join("site/discard.txt").exists());
    assert!(!checkout.join("site/discard.txt").exists());
    let files = value["result"]["replay"]["comparison"]["files"]
        .as_array()
        .unwrap();
    for &(name, _) in &docs {
        let filename = Path::new(name).with_extension("html");
        let result = checkout.join("site/reports").join(&filename);
        if name.ends_with(".qmd") {
            for path in [&result, &f.root.join("site/reports").join(&filename)] {
                assert!(
                    fs::read_to_string(path)
                        .unwrap()
                        .contains(r#"src="sentinel.svg""#)
                );
            }
        }
        assert!(
            fs::read_to_string(&result)
                .unwrap()
                .contains("Verified document replay.")
        );
        assert_eq!(
            fs::read(checkout.join("reports").join(&filename)).unwrap(),
            b"original native output"
        );
        assert_eq!(
            fs::read(checkout.join(".projr/v1.2.4/docs/reports").join(&filename)).unwrap(),
            fs::read(result).unwrap()
        );
        let path = format!("reports/{}", filename.display());
        assert!(
            files.iter().any(|row| row["label"] == "docs"
                && row["path"] == path
                && matches!(row["status"].as_str(), Some("identical" | "changed"))),
            "{files:?}"
        );
    }
    let (target, original) = docs[0];
    let changed = if target.ends_with(".qmd") {
        "format: pdf"
    } else {
        "output: pdf_document"
    };
    let config = f.root.join("_projr.yml");
    let yml = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        yml.replace(
            "[scripts-reports, scratch.py]",
            "[alter.py, scripts-reports, scratch.py]",
        ),
    )
    .unwrap();
    fs::write(f.root.join("alter.py"), format!(
        "from pathlib import Path\np=Path('reports/{target}')\np.write_text(p.read_text().replace('{original}', '{changed}'))\n"
    )).unwrap();
    f.git(&["add", "-A"]);
    f.git(&[
        "commit",
        "-m",
        "alter a document layout between preparation and launch",
    ]);
    let code = String::from_utf8(f.git(&["rev-parse", "HEAD"])).unwrap();
    let failed = f.replay(
        "altered-replay",
        &["--version", "1.2.4", "--commit", code.trim()],
    );
    assert!(!failed.status.success());
    let failed = String::from_utf8(failed.stderr).unwrap();
    assert!(failed.contains("Document layout changed"), "{failed}");
    let altered = f.root.parent().unwrap().join("altered-replay/reports");
    assert_eq!(
        fs::read(altered.join(target).with_extension("html")).unwrap(),
        b"original native output"
    );
    assert!(!altered.join(target).with_extension("pdf").exists());
    if target.ends_with(".qmd") {
        fs::write(f.root.join("reports/format.yml"), "format: pdf\n").unwrap();
        fs::write(
            f.root.join("hook.py"),
            "from pathlib import Path\nPath('hook-started').touch()\n",
        )
        .unwrap();
        fs::write(
            &config,
            yml.replace("  scripts:", "  hooks: {pre: [hook.py]}\n  scripts:"),
        )
        .unwrap();
        for key in ["metadata-file", "metadata-files"] {
            fs::write(
                f.root.join("reports").join(target),
                format!("---\n{key}: format.yml\n---\nbody\n"),
            )
            .unwrap();
            f.git(&["add", "-A"]);
            f.git(&[
                "commit",
                "-m",
                "standalone document depends on external format metadata",
            ]);
            let code = String::from_utf8(f.git(&["rev-parse", "HEAD"])).unwrap();
            let out = f.replay(key, &["--version", "1.2.4", "--commit", code.trim()]);
            assert!(!out.status.success());
            let error = String::from_utf8_lossy(&out.stderr);
            assert!(
                error.contains("Individual rendering does not support external metadata"),
                "{error}"
            );
            let failed_root = f.root.parent().unwrap().join(key);
            assert!(!failed_root.join("hook-started").exists());
            assert!(!failed_root.join("reports/report.pdf").exists());
        }
    }
}

#[test]
fn repaired_clone_preview_keeps_the_exact_git_witness_for_the_next_build() {
    for (dirty, hidden) in [
        (None, None),
        (Some("VERSION"), None),
        (Some("DESCRIPTION"), None),
        (Some("VERSION"), Some("--assume-unchanged")),
        (Some("DESCRIPTION"), Some("--skip-worktree")),
    ] {
        let f = Fixture::new(false);
        fs::create_dir_all(f.root.join(".projr")).unwrap();
        fs::write(
            f.root.join(".projr/BUILDLOG.md"),
            "~~~markdown\n## v9.9.9: example\n~~~\n- Example\n\n  ~~~text\n  sample\n    ~~~\n\n## v1.2.3: release\n",
        )
        .unwrap();
        let release = format!("Version: v1.2.3{}\n", " ".repeat(5000));
        fs::write(f.root.join("VERSION"), &release).unwrap();
        fs::write(
            f.root.join("DESCRIPTION"),
            "Package: fixture\nVersion: 1.2.3\nTitle: Original\n",
        )
        .unwrap();
        f.git(&["add", "-A"]);
        f.git(&["commit", "-m", "Recorded release checkout"]);
        let head = f.text(&["rev-parse", "HEAD"]);
        let changed = if dirty == Some("VERSION") {
            "1.2.3\n"
        } else {
            "Package: fixture\nVersion: 1.2.3\nTitle: Hand edited\n"
        };
        if let Some(path) = dirty {
            if let Some(flag) = hidden {
                f.git(&["update-index", flag, "--", path]);
            }
            fs::write(f.root.join(path), changed).unwrap();
        }
        // Force a stat-cache miss without changing tracked VERSION bytes.
        if dirty.is_none() {
            let version = fs::File::options()
                .write(true)
                .open(f.root.join("VERSION"))
                .unwrap();
            version
                .set_modified(
                    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(946684800),
                )
                .unwrap();
        }
        let index = f.root.join(".git/index");
        let index_before = fs::read(&index).unwrap();
        let legacy = f.root.join(".git/projcli-dev-transition.json");
        fs::write(&legacy, b"other project witness").unwrap();
        let out = f
            .command(env!("CARGO_BIN_EXE_proj"))
            .args(["--non-interactive", "build-dev"])
            .current_dir(&f.root)
            .env("PROJCLI_TEST_BINARY", env!("CARGO_BIN_EXE_proj"))
            .env("PROJCLI_TEST_FAIL_ANALYSIS", "0")
            .output()
            .unwrap();
        assert_eq!(
            out.status.success(),
            dirty.is_none(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(fs::read(legacy).unwrap(), b"other project witness");
        assert_eq!(fs::read(index).unwrap(), index_before);
        let witnesses = fs::read_dir(f.root.join(".git"))
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("projcli-dev-transition-")
            })
            .count();
        assert_eq!(f.text(&["rev-parse", "HEAD"]), head);
        if let Some(path) = dirty {
            assert_eq!(witnesses, 0);
            assert_eq!(fs::read_to_string(f.root.join(path)).unwrap(), changed);
            if hidden.is_none() {
                assert!(!f.build(false).status.success());
            }
        } else {
            assert_eq!(witnesses, 1);
            assert_eq!(
                fs::read_to_string(f.root.join("VERSION")).unwrap(),
                "v1.2.3-1\n"
            );
            let build = f.build(false);
            assert!(
                build.status.success(),
                "{}",
                String::from_utf8_lossy(&build.stderr)
            );
            assert_eq!(f.text(&["show", "HEAD:./VERSION"]), "v1.2.4");
        }
    }
}

fn files_containing(directory: &Path, needle: &str) -> usize {
    let mut found = 0;
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found += files_containing(&path, needle);
        } else if String::from_utf8_lossy(&fs::read(&path).unwrap()).contains(needle) {
            found += 1;
        }
    }
    found
}

#[test]
fn push_first_sends_archives_after_the_pushed_build_commit() {
    let fixture = Fixture::new(true);
    let delivery = fixture.with_local_destination();
    let initial = fixture.text(&["rev-parse", "HEAD"]);
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let build = fixture.text(&["rev-parse", "HEAD"]);
    assert_eq!(
        fixture.text(&["rev-list", "--count", &format!("{initial}..HEAD")]),
        "1"
    );
    fixture.assert_upstream_refs(&fixture.text(&["rev-parse", "HEAD~2"]), &build);
    assert_eq!(
        fs::read(delivery.join("output/v1.2.4/results.csv")).unwrap(),
        b"result\n84\n"
    );
    // The archive's history names the pushed build commit as its source.
    assert!(files_containing(&delivery, &build) > 0);
    assert!(!fixture.root.join(".projr/pending-publications").exists());
    // The committed snapshot lists the send as pending; the receipt completes it.
    let (_, receipt) = fixture.pending_receipt();
    let id = receipt["attempt_id"].as_str().unwrap();
    let snapshot: serde_json::Value = serde_json::from_slice(
        &fixture.git(&["show", &format!("HEAD:./.projr/attempts/{id}.json")]),
    )
    .unwrap();
    assert_eq!(
        snapshot["operations"],
        serde_json::json!([{"provider": "ordinary_local", "configured_targets": 1,
                            "status": "pending", "known_data_effects": null}])
    );
    assert_eq!(receipt["operations"][0]["provider"], "ordinary_local");
    assert_eq!(receipt["operations"][0]["status"], "completed");
    assert_eq!(receipt["git"]["push"], "completed");
    assert_eq!(receipt["status"], "completed");
    assert_eq!(
        fs::read(fixture.root.join("VERSION")).unwrap(),
        b"v1.2.4-1\n"
    );
}

#[test]
fn rejected_push_sends_nothing_and_blocks_the_next_build_until_resolved() {
    let fixture = Fixture::new(true);
    let delivery = fixture.with_local_destination();
    let initial = fixture.text(&["rev-parse", "HEAD"]);
    let tree = fixture.text(&["rev-parse", "HEAD^{tree}"]);
    let divergent = fixture.text(&[
        "commit-tree",
        &tree,
        "-p",
        &initial,
        "-m",
        "remote divergence",
    ]);
    fixture.git(&["push", "fixture-upstream", &format!("{divergent}:{TARGET}")]);
    let result = fixture.build(false);
    assert!(!result.status.success());
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(
        diagnostic.contains("publication is pending"),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains("local release preserved"),
        "{diagnostic}"
    );
    let build = fixture.text(&["rev-parse", "HEAD"]);
    assert_ne!(build, initial);
    fixture.assert_local_release();
    // Nothing was sent: the archive follows the push.
    assert_eq!(fs::read_dir(&delivery).unwrap().count(), 0);
    let pending = fixture.pending_publication();
    assert_eq!(pending["git"]["commit"], build.as_str());
    assert_eq!(pending["git"]["reference"], TARGET);
    assert_eq!(pending["version"], "v1.2.4");
    assert_eq!(
        pending["destinations"],
        serde_json::json!([{"provider": "ordinary_local", "targets": 1, "state": "pending"}])
    );
    let text = serde_json::to_string(&pending).unwrap();
    assert!(!text.contains(fixture.upstream.to_str().unwrap()), "{text}");
    // The receipt is never staged and blocks the next production build.
    assert!(
        !String::from_utf8(fixture.git(&["status", "--porcelain", "--untracked-files=all"]))
            .unwrap()
            .contains("pending-publications")
    );
    let next = fixture.build(false);
    assert!(!next.status.success());
    let diagnostic = String::from_utf8_lossy(&next.stderr);
    assert!(
        diagnostic.contains("is pending for ordinary_local"),
        "{diagnostic}"
    );
    assert_eq!(fixture.text(&["rev-parse", "HEAD"]), build);

    // A retry sends nothing while the upstream lacks the build commit.
    let refused = fixture.retry();
    assert!(!refused.status.success());
    let diagnostic = String::from_utf8_lossy(&refused.stderr);
    assert!(
        diagnostic.contains(&format!("must contain build commit {build}")),
        "{diagnostic}"
    );
    assert_eq!(fs::read_dir(&delivery).unwrap().count(), 0);
    fixture.git(&["push", "fixture-upstream", &format!("+{build}:{TARGET}")]);

    // Changed send settings or a changed frozen copy are refused.
    let config = fs::read_to_string(fixture.root.join("_projr.yml")).unwrap();
    for changed in [
        config.replace(
            "content: [output]",
            "content: [output]\n      structure: latest",
        ),
        // A selected snapshot label requires a send before the commit.
        config.replace("dest: [delivery]", "dest: [delivery, store]")
            + "    store: {path: ../store, structure: xet, content: [output]}\n",
        config.replace("dest: [delivery]", "dest: [delivery, store]")
            + "  github:\n    store: {structure: cas, manifest-style: tree}\n",
        // Opting into projcli manifests would write project references after the commit.
        config.replace(
            "content: [output]",
            "content: [output]\n      manifest: auto",
        ),
    ] {
        fs::write(fixture.root.join("_projr.yml"), changed).unwrap();
        let refused = fixture.retry();
        fs::write(fixture.root.join("_projr.yml"), &config).unwrap();
        assert!(!refused.status.success());
        let diagnostic = String::from_utf8_lossy(&refused.stderr);
        assert!(
            diagnostic.contains("Restore the original destination settings"),
            "{diagnostic}"
        );
        assert_eq!(fs::read_dir(&delivery).unwrap().count(), 0);
    }
    assert!(!fixture.root.join(".projr/remotes").exists());
    let receipt = fs::read_dir(fixture.root.join(".projr/pending-publications"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let extra = receipt.join("files/labels/output/extra.txt");
    fs::write(&extra, "not built").unwrap();
    let refused = fixture.retry();
    fs::remove_file(&extra).unwrap();
    let diagnostic = String::from_utf8_lossy(&refused.stderr);
    assert!(
        diagnostic.contains("have changed. Nothing was sent"),
        "{diagnostic}"
    );
    assert_eq!(fs::read_dir(&delivery).unwrap().count(), 0);

    // Once the commit is upstream, the retry sends the frozen build.
    let retried = fixture.retry();
    assert!(
        retried.status.success(),
        "{}",
        String::from_utf8_lossy(&retried.stderr)
    );
    assert!(String::from_utf8_lossy(&retried.stdout).contains("v1.2.4"));
    assert!(files_containing(&delivery, &build) > 0);
    assert!(delivery.join("output/v1.2.4/results.csv").is_file());
    assert!(!fixture.root.join(".projr/pending-publications").exists());
    assert_eq!(fixture.text(&["rev-parse", "HEAD"]), build);
    let next = fixture.build(false);
    assert!(
        next.status.success(),
        "{}",
        String::from_utf8_lossy(&next.stderr)
    );
}

/// Push a build to the bare upstream but block the local send under a foreign claim.
fn pending_local(
    structure: &str,
    earlier: Option<(&str, &str, Option<&str>)>,
) -> (Fixture, PathBuf) {
    let fixture = Fixture::new(true);
    fs::write(fixture.root.join("VERSION"), "v1.2.3\n").unwrap();
    let delivery = fixture.with_local_content(&format!("[output]\n      structure: {structure}"));
    if let Some((earlier_structure, strategy, advertisement)) = earlier {
        let completed = delivery.with_file_name("completed");
        if let Some(advertisement) = advertisement {
            fs::create_dir_all(completed.join("output")).unwrap();
            fs::write(completed.join("output/previous.csv"), "old").unwrap();
            fs::write(completed.join("output/results.csv"), "old").unwrap();
            fs::write(
                completed.join("VERSION"),
                format!("Project: v1.2.3\n{advertisement}"),
            )
            .unwrap();
        }
        let path = fixture.root.join("_projr.yml");
        let config = fs::read_to_string(&path)
            .unwrap()
            .replace("dest: [delivery]", "dest: [completed, delivery]");
        fs::write(path, config + &format!(
            "    completed:\n      path: {}\n      structure: {earlier_structure}\n      content: [output]\n      send: {{inspect: file, strategy: {strategy}}}\n",
            serde_json::to_string(completed.to_str().unwrap()).unwrap()
        )).unwrap();
        fixture.git(&["commit", "-am", "add an earlier send"]);
    }
    block_local_send(&fixture, &delivery, "Project: v1.2.3\n");
    (fixture, delivery)
}

fn block_local_send(fixture: &Fixture, delivery: &Path, version: &str) {
    fs::write(delivery.join("VERSION"), version).unwrap();
    fs::create_dir(delivery.join(".projr")).unwrap();
    let claim = delivery.join(".projr/build.lock");
    let script = fixture.root.join("analysis.py");
    let analysis = fs::read_to_string(&script).unwrap();
    fs::write(
        &script,
        // Only the first checkout has the delivery directory beside it.
        analysis
            + r#"
claim = Path('../delivery/.projr/build.lock')
if claim.parent.is_dir():
    with claim.open('xb') as lock:
        lock.write(b'busy')
"#,
    )
    .unwrap();
    fixture.git(&["commit", "-am", "claim delivery during analysis"]);
    let build = fixture.build(false);
    assert!(
        String::from_utf8_lossy(&build.stderr).contains("publication is pending"),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    assert_eq!(fs::read(&claim).unwrap(), b"busy");
    fs::remove_file(&claim).unwrap();
    let pending = fixture.pending_publication();
    assert_eq!(pending["version"], "v1.2.4");
    assert_eq!(pending["destinations"][0]["state"], "started");
    fixture.assert_upstream_refs(
        &fixture.text(&["rev-list", "--max-parents=0", "HEAD"]),
        pending["git"]["commit"].as_str().unwrap(),
    );
}

#[test]
fn retry_latest_refuses_a_busy_baseline_before_analysis_or_push() {
    let fixture = Fixture::new(true);
    let delivery = fixture.with_local_content(
        "[output]\n      structure: latest\n      send: {inspect: file, strategy: sync-diff, cue: if-change}",
    );
    let head = fixture.text(&["rev-parse", "HEAD"]);
    fs::create_dir(delivery.join(".projr")).unwrap();
    let claim = delivery.join(".projr/build.lock");
    fs::write(&claim, "busy").unwrap();
    fs::write(
        delivery.join("VERSION"),
        "Project: v1.2.3\noutput: v1.2.3\n",
    )
    .unwrap();
    fs::create_dir(delivery.join("output")).unwrap();
    fs::write(delivery.join("output/results.csv"), b"result\n84\n").unwrap();
    let build = fixture.build(false);
    let error = String::from_utf8_lossy(&build.stderr);
    assert!(!build.status.success());
    assert!(
        error.contains("Cannot claim project build writer"),
        "{error}"
    );
    assert_eq!(fs::read(&claim).unwrap(), b"busy");
    assert!(!fixture.root.join("released/results.csv").exists());
    assert!(!fixture.root.join(".projr/pending-publications").exists());
    assert_eq!(fixture.text(&["rev-parse", "HEAD"]), head);
    fixture.assert_upstream_refs(
        &fixture.text(&["rev-list", "--max-parents=0", "HEAD"]),
        &head,
    );
}

#[test]
fn retry_latest_keeps_the_pre_analysis_history_when_a_writer_intervenes_before_push() {
    let fixture = Fixture::new(true);
    let delivery = fixture.with_local_content("[output]\n      structure: latest");
    let script = fixture.root.join("analysis.py");
    fs::remove_dir(&delivery).unwrap();
    let version = delivery.join("VERSION");
    let path = serde_json::to_string(version.to_str().unwrap()).unwrap();
    let analysis = fs::read_to_string(&script).unwrap();
    fs::write(
        &script,
        format!("{analysis}\nPath({path}).parent.mkdir()\nPath({path}).write_bytes(b'Project: v1.2.5\\n')\n"),
    )
    .unwrap();
    fixture.git(&["commit", "-am", "simulate a second writer before the push"]);
    let build = fixture.build(false);
    assert!(!build.status.success());
    let pending = fixture.pending_publication();
    assert!(!fixture.retry().status.success());
    assert_eq!(fixture.pending_publication(), pending);
    assert_eq!(fs::read(&version).unwrap(), b"Project: v1.2.5\n");
    assert!(!delivery.join("output").exists());

    // Only the original state (all three metadata files absent) permits this send.
    fs::remove_file(version).unwrap();
    let retry = fixture.retry();
    assert!(
        retry.status.success(),
        "{}",
        String::from_utf8_lossy(&retry.stderr)
    );
    assert_eq!(
        fs::read(delivery.join("output/results.csv")).unwrap(),
        b"result\n84\n"
    );
}

#[test]
fn retry_latest_preserves_a_newer_publication_from_another_checkout() {
    assert_stale_retry_refused("latest", "output/results.csv");
}

#[test]
fn retry_archive_preserves_a_newer_publication_from_another_checkout() {
    assert_stale_retry_refused("archive", "output/v1.2.5/results.csv");
}

fn publication_bytes(base: &Path, result: &str) -> [Vec<u8>; 4] {
    [
        result,
        "VERSION",
        "VERSION-history.csv",
        "BUILD-history.csv",
    ]
    .map(|name| fs::read(base.join(name)).unwrap())
}

fn assert_stale_retry_refused(structure: &str, result: &str) {
    let (first, delivery) = pending_local(structure, None);
    let pending = first.pending_publication();
    let temporary = tempfile::tempdir().unwrap();
    let second = Fixture {
        root: temporary.path().join("second"),
        _temporary: temporary,
        upstream: first.upstream.clone(),
        global: first.global.clone(),
    };
    first.git(&[
        "clone",
        "-c",
        "core.autocrlf=false",
        "-b",
        "reviewed-fixture",
        first.upstream.to_str().unwrap(),
        second.root.to_str().unwrap(),
    ]);
    second.git(&["config", "user.name", "Fixture"]);
    second.git(&["config", "user.email", "fixture@example.invalid"]);
    let script = second.root.join("analysis.py");
    fs::write(
        &script,
        fs::read_to_string(&script).unwrap().replace("84", "99"),
    )
    .unwrap();
    second.git(&["commit", "-am", "change analysis"]);
    let build = second.build(false);
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let published = || publication_bytes(&delivery, result);
    let newer = published();
    assert_eq!(newer[0], b"result\n99\n");
    assert!(String::from_utf8_lossy(&newer[1]).contains("Project: v1.2.5"));
    let retry = first.retry();
    assert_eq!(
        published()[0],
        newer[0],
        "stale retry replaced the latest data"
    );
    assert_eq!(published(), newer);
    assert!(!delivery.join("output/v1.2.4").exists());
    assert!(!retry.status.success());
    let diagnostic = String::from_utf8_lossy(&retry.stderr);
    assert!(diagnostic.contains("history changed"), "{diagnostic}");
    assert_eq!(first.pending_publication(), pending);
}

#[test]
fn retry_archive_skips_a_completed_archive_before_a_pending_latest_send() {
    let (fixture, delivery) = pending_local("latest", Some(("archive", "sync-diff", None)));
    let completed = delivery.with_file_name("completed");
    let archive = || publication_bytes(&completed, "output/v1.2.4/results.csv");
    let before = archive();
    let pending = fixture.pending_publication();
    let id = pending["id"].as_str().unwrap();
    assert_eq!(before[0], b"result\n84\n");
    assert!(String::from_utf8_lossy(&before[3]).contains(id));
    assert!(!delivery.join("output").exists());

    let retry = fixture.retry();
    assert!(
        retry.status.success(),
        "{}",
        String::from_utf8_lossy(&retry.stderr)
    );
    assert_eq!(archive(), before);
    assert_eq!(
        fs::read(delivery.join("output/results.csv")).unwrap(),
        b"result\n84\n"
    );
    assert!(
        fs::read_to_string(delivery.join("BUILD-history.csv"))
            .unwrap()
            .contains(id)
    );
    assert!(!fixture.root.join(".projr/pending-publications").exists());
}

#[test]
fn retry_archive_refuses_a_missing_or_inconsistent_destination_group() {
    let (fixture, delivery) = pending_local("archive", None);
    let file = fixture.pending_file();
    let frozen = file
        .parent()
        .unwrap()
        .join("files/labels/output/results.csv");
    let mut receipt = fixture.pending_publication();
    let group = receipt["destinations"][0].clone();
    assert_eq!(group["provider"], "ordinary_local");
    assert_eq!(group["targets"], 1);
    assert_eq!(receipt["retry"]["latest"].as_array().unwrap().len(), 1);
    assert!(receipt["retry"].get("expected_latest").is_none());
    let mut false_completion = group.clone();
    false_completion["state"] = "done".into();
    let mut wrong_count = group.clone();
    wrong_count["targets"] = 2.into();
    let mut wrong_provider = group.clone();
    wrong_provider["provider"] = "github_release".into();
    for groups in [
        vec![],
        vec![false_completion],
        vec![wrong_count],
        vec![wrong_provider],
        vec![group.clone(), group],
    ] {
        receipt["destinations"] = groups.into();
        let bytes = serde_json::to_vec(&receipt).unwrap();
        fs::write(&file, &bytes).unwrap();
        let refused = fixture.retry();
        assert!(
            !refused.status.success(),
            "accepted {}",
            receipt["destinations"]
        );
        assert_eq!(fs::read(&file).unwrap(), bytes);
        assert_eq!(fs::read(&frozen).unwrap(), b"result\n84\n");
        if receipt["destinations"].as_array().unwrap().is_empty()
            || receipt["destinations"][0]["state"] == "done"
        {
            let next = fixture.build(false);
            let diagnostic = String::from_utf8_lossy(&next.stderr);
            assert!(!next.status.success());
            assert!(
                diagnostic.contains("Invalid pending receipt"),
                "{diagnostic}"
            );
            assert_eq!(fs::read(&file).unwrap(), bytes);
            assert_eq!(fs::read(&frozen).unwrap(), b"result\n84\n");
        }
        assert!(!delivery.join("output").exists());
        assert!(!delivery.join("BUILD-history.csv").exists());
        assert!(!delivery.join("VERSION-history.csv").exists());
        assert_eq!(
            fs::read(delivery.join("VERSION")).unwrap(),
            b"Project: v1.2.3\n"
        );
    }
}

#[test]
fn retry_archive_requires_original_history_even_if_the_tables_are_absent() {
    let (fixture, delivery) = pending_local("archive", None);
    let pending = fixture.pending_publication();
    let mut legacy = pending.clone();
    // The receipt keeps the original latest-only wire key for both layouts.
    assert_eq!(legacy["retry"]["latest"].as_array().unwrap().len(), 1);
    legacy["retry"].as_object_mut().unwrap().remove("latest");
    let file = fixture.pending_file();
    fs::write(&file, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let refused = fixture.retry();
    let diagnostic = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success());
    assert!(
        diagnostic.contains("Missing or unexpected original local publication history"),
        "{diagnostic}"
    );
    assert_eq!(fixture.pending_publication(), legacy);
    assert!(!delivery.join("output").exists());
    assert!(!delivery.join("BUILD-history.csv").exists());
    assert!(!delivery.join("VERSION-history.csv").exists());
    assert_eq!(
        fs::read(delivery.join("VERSION")).unwrap(),
        b"Project: v1.2.3\n"
    );

    fs::write(file, serde_json::to_vec(&pending).unwrap()).unwrap();
    // A writer can leave an empty variant before publishing any history.
    let empty = delivery.join("output/v1.2.4-empty");
    fs::create_dir_all(&empty).unwrap();
    let refused = fixture.retry();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("files changed since preflight"));
    assert_eq!(fixture.pending_publication(), pending);
    assert!(!delivery.join("output/v1.2.4").exists());
    fs::remove_dir(empty).unwrap();

    let retry = fixture.retry();
    assert!(
        retry.status.success(),
        "{}",
        String::from_utf8_lossy(&retry.stderr)
    );
    assert_eq!(
        fs::read(delivery.join("output/v1.2.4/results.csv")).unwrap(),
        b"result\n84\n"
    );
    assert!(!fixture.root.join(".projr/pending-publications").exists());
}

#[test]
fn retry_latest_skips_a_completed_destination_and_sends_only_the_pending_one() {
    let (fixture, delivery) = pending_local("latest", Some(("latest", "sync-diff", None)));
    let pending = fixture.pending_publication();
    let completed = delivery.with_file_name("completed");
    let history = completed.join("BUILD-history.csv");
    let version = completed.join("VERSION");
    let record = fs::read_to_string(&history).unwrap();
    assert!(record.contains(pending["id"].as_str().unwrap()));
    assert!(!delivery.join("output").exists());

    // An older receipt can identify the preflight but cannot prove completion.
    let mut older = pending.clone();
    let planned = older["retry"]
        .as_object_mut()
        .unwrap()
        .remove("expected_latest")
        .unwrap();
    assert_eq!(planned.as_object().unwrap().len(), 1);
    fs::write(fixture.pending_file(), serde_json::to_vec(&older).unwrap()).unwrap();
    assert!(!fixture.retry().status.success());
    assert_eq!(fixture.pending_publication(), older);
    assert!(!delivery.join("output").exists());
    fs::write(
        fixture.pending_file(),
        serde_json::to_vec(&pending).unwrap(),
    )
    .unwrap();

    let claim = completed.join(".projr/build.lock");
    fs::create_dir_all(claim.parent().unwrap()).unwrap();
    fs::write(&claim, "busy").unwrap();
    assert!(!fixture.retry().status.success());
    assert_eq!(fs::read(&claim).unwrap(), b"busy");
    fs::remove_file(claim).unwrap();
    assert_eq!(fixture.pending_publication(), pending);

    // A completed-build row alone is insufficient if the final VERSION never landed.
    let summary = fs::read(&version).unwrap();
    fs::remove_file(&version).unwrap();
    assert!(!fixture.retry().status.success());
    assert!(!delivery.join("output").exists());
    assert_eq!(fixture.pending_publication(), pending);
    fs::write(&version, &summary).unwrap();

    // A matching UUID cannot excuse a contradictory label version or commit.
    let dirs = completed.join("VERSION-history.csv");
    let rows = fs::read_to_string(&dirs).unwrap();
    let text = String::from_utf8(summary.clone()).unwrap();
    let earlier = rows.replace("\"output\",\"1.2.4\"", "\"output\",\"1.2.2\"");
    for (changed_summary, changed_rows) in [
        (text.replace("output: v1.2.4\n", ""), &rows),
        (text.replace("output: v1.2.4", "output: v1.2.2"), &earlier),
    ] {
        assert_ne!(text, changed_summary);
        fs::write(&version, &changed_summary).unwrap();
        fs::write(&dirs, changed_rows).unwrap();
        assert!(!fixture.retry().status.success());
        assert_eq!(fixture.pending_publication(), pending);
        assert_eq!(fs::read_to_string(&version).unwrap(), changed_summary);
        assert_eq!(&fs::read_to_string(&dirs).unwrap(), changed_rows);
        assert!(!delivery.join("output").exists());
    }
    fs::write(&version, &summary).unwrap();
    fs::write(&dirs, &rows).unwrap();
    for (path, changed) in [
        (
            &version,
            String::from_utf8_lossy(&summary).replace("output: v1.2.4", "output: v1.2.7"),
        ),
        (&dirs, earlier),
        (&dirs, rows.replace("\"available\"", "\"empty\"")),
        (
            &dirs,
            format!(
                "{rows}{}",
                rows.lines()
                    .nth(1)
                    .unwrap()
                    .replace(pending["id"].as_str().unwrap(), "other-run")
            ),
        ),
        (
            &history,
            record.replace(pending["git"]["commit"].as_str().unwrap(), "different"),
        ),
    ] {
        let original = fs::read(path).unwrap();
        assert_ne!(original, changed.as_bytes());
        fs::write(path, &changed).unwrap();
        assert!(!fixture.retry().status.success());
        assert_eq!(fs::read(path).unwrap(), changed.as_bytes());
        assert_eq!(fixture.pending_publication(), pending);
        assert!(!delivery.join("output").exists());
        fs::write(path, original).unwrap();
    }

    let retry = fixture.retry();
    assert!(
        retry.status.success(),
        "{}",
        String::from_utf8_lossy(&retry.stderr)
    );
    assert_eq!(fs::read(&version).unwrap(), summary);
    assert_eq!(fs::read_to_string(&history).unwrap(), record);
    assert_eq!(
        fs::read(delivery.join("output/results.csv")).unwrap(),
        b"result\n84\n"
    );
    assert!(!fixture.root.join(".projr/pending-publications").exists());
}

#[test]
fn retry_latest_does_not_certify_new_data_as_an_older_version_after_interruption() {
    let (fixture, delivery) = pending_local(
        "latest",
        Some(("latest", "sync-diff", Some("output: v1.2.3\n"))),
    );
    let pending = fixture.pending_publication();
    let first = delivery.with_file_name("completed");
    let version = first.join("VERSION");
    let original = "Project: v1.2.3\noutput: v1.2.3\n";
    // Simulate a failure before the first history write, after installing data.
    fs::write(&version, original).unwrap();
    let dirs = first.join("VERSION-history.csv");
    let builds = first.join("BUILD-history.csv");
    fs::remove_file(&dirs).unwrap();
    fs::remove_file(&builds).unwrap();
    assert_eq!(
        fs::read(first.join("output/results.csv")).unwrap(),
        b"result\n84\n"
    );

    let retry = fixture.retry();
    assert!(
        !retry.status.success(),
        "retry certified new bytes as an old version: {:?}",
        fs::read_to_string(&dirs)
    );
    // Even restoring the earlier files does not erase the writer's saved intent.
    fs::write(first.join("output/results.csv"), "old").unwrap();
    assert!(!fixture.retry().status.success());
    assert_eq!(fixture.pending_publication(), pending);
    assert_eq!(fs::read_to_string(&version).unwrap(), original);
    assert!(!dirs.exists() && !builds.exists());
    assert!(!delivery.join("output").exists());
}

#[test]
fn retry_latest_checks_pending_files_and_keeps_unchanged_and_empty_versions() {
    let fixture = Fixture::new(true);
    fs::write(fixture.root.join("VERSION"), "v1.2.3\n").unwrap();
    let config = fixture.root.join("_projr.yml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("directories:\n", "directories:\n  raw: {path: inputs}\n"),
    )
    .unwrap();
    fs::create_dir(fixture.root.join("inputs")).unwrap();
    let delivery = fixture.with_local_content(
        "[output, raw]\n      structure: latest\n      send: {inspect: file, strategy: sync-diff}",
    );
    fs::create_dir(delivery.join("output")).unwrap();
    let file = delivery.join("output/results.csv");
    let marker = delivery.join("raw-empty");
    fs::create_dir(&marker).unwrap();
    fs::write(&file, b"result\n84\n").unwrap();
    fs::write(delivery.join("output/previous.csv"), b"previous\n21\n").unwrap();
    let version = "Project: v1.2.3\noutput: v1.2.3\nraw: v1.2.3\n";
    block_local_send(&fixture, &delivery, version);
    let pending = fixture.pending_publication();

    // A different writer can replace files without reaching the first CSV write.
    fs::write(&file, "other send").unwrap();
    assert!(!fixture.retry().status.success());
    assert_eq!(fs::read(&file).unwrap(), b"other send");
    assert_eq!(fixture.pending_publication(), pending);
    fs::write(&file, b"result\n84\n").unwrap();
    fs::remove_dir(&marker).unwrap();
    assert!(!fixture.retry().status.success());
    assert!(!marker.exists());
    assert_eq!(fixture.pending_publication(), pending);
    assert_eq!(
        fs::read_to_string(delivery.join("VERSION")).unwrap(),
        version
    );
    fs::create_dir(&marker).unwrap();

    let retry = fixture.retry();
    assert!(
        retry.status.success(),
        "{}",
        String::from_utf8_lossy(&retry.stderr)
    );
    let summary = fs::read_to_string(delivery.join("VERSION")).unwrap();
    assert!(
        summary.contains("Project: v1.2.4\noutput: v1.2.3\nraw: v1.2.3\n"),
        "{summary}"
    );
    assert!(marker.is_dir());
    assert!(!delivery.join("raw").exists());
}

#[test]
fn retry_latest_accepts_reused_starred_and_unadvertised_directory_versions() {
    for (strategy, before, after) in [
        ("upload-missing", "output: v1.2.3\n", Some("output: v1.2.3")),
        ("upload-all", "output: v1.2.3\n", Some("output: v1.2.4*")),
        ("upload-missing", "", None),
    ] {
        let (fixture, delivery) = pending_local("latest", Some(("latest", strategy, Some(before))));
        let completed = delivery.with_file_name("completed");
        let version = completed.join("VERSION");
        let summary = fs::read_to_string(&version).unwrap();
        assert_eq!(
            summary.lines().find(|line| line.starts_with("output:")),
            after
        );
        let retry = fixture.retry();
        assert!(
            retry.status.success(),
            "{}",
            String::from_utf8_lossy(&retry.stderr)
        );
        assert_eq!(fs::read_to_string(&version).unwrap(), summary);
        assert_eq!(
            fs::read(delivery.join("output/results.csv")).unwrap(),
            b"result\n84\n"
        );
    }
}

#[test]
fn retry_latest_requires_original_history_even_if_the_tables_are_absent() {
    let (fixture, delivery) = pending_local("latest", None);
    let pending = fixture.pending_publication();
    let version = delivery.join("VERSION");
    fs::write(&version, "Project: v1.2.5\n").unwrap();
    assert!(!fixture.retry().status.success());
    assert_eq!(fixture.pending_publication(), pending);
    assert_eq!(fs::read(&version).unwrap(), b"Project: v1.2.5\n");
    fs::write(&version, "Project: v1.2.3\n").unwrap();

    let file = fixture.pending_file();
    let mut legacy = pending.clone();
    assert_eq!(legacy["retry"]["latest"].as_array().unwrap().len(), 1);
    legacy["retry"].as_object_mut().unwrap().remove("latest");
    fs::write(&file, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert!(!fixture.retry().status.success());
    assert_eq!(fixture.pending_publication(), legacy);
    assert!(!delivery.join("output").exists());
    assert_eq!(fs::read(&version).unwrap(), b"Project: v1.2.3\n");
}

#[cfg(unix)]
#[test]
fn a_send_failing_after_the_push_keeps_the_pushed_commit_and_the_receipt() {
    let fixture = Fixture::new(true);
    let (delivery, result) = fixture.build_with_read_only_delivery("[output]");
    assert!(!result.status.success());
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(
        diagnostic.contains("publication is pending"),
        "{diagnostic}"
    );
    let build = fixture.text(&["rev-parse", "HEAD"]);
    fixture.assert_upstream_refs(&fixture.text(&["rev-parse", "HEAD~2"]), &build);
    let pending = fixture.pending_publication();
    assert_eq!(pending["destinations"][0]["state"], "started");
    let (_, receipt) = fixture.pending_receipt();
    assert_eq!(receipt["git"]["push"], "completed");
    assert_eq!(receipt["operations"][0]["status"], "failed");
    assert_eq!(receipt["status"], "failed");

    // A retry resends the started destination from the frozen copy, even
    // after the working tree's outputs change.
    fs::write(fixture.root.join("released/results.csv"), "edited later\n").unwrap();
    let retried = fixture.retry();
    assert!(
        retried.status.success(),
        "{}",
        String::from_utf8_lossy(&retried.stderr)
    );
    assert!(files_containing(&delivery, &build) > 0);
    assert_ne!(
        fs::read_to_string(delivery.join("output/v1.2.4/results.csv")).unwrap(),
        "edited later\n"
    );
    assert!(!fixture.root.join(".projr/pending-publications").exists());
}

#[test]
fn commit_only_builds_commit_before_sending_without_a_pending_receipt() {
    let fixture = Fixture::new(false);
    let delivery = fixture.with_local_destination();
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let build = fixture.text(&["rev-parse", "HEAD"]);
    assert!(files_containing(&delivery, &build) > 0);
    assert!(!fixture.root.join(".projr/pending-publications").exists());
    let (_, receipt) = fixture.pending_receipt();
    assert_eq!(receipt["git"]["push"], "not_requested");
    assert_eq!(receipt["operations"][0]["status"], "completed");
}

#[test]
fn a_local_destination_inside_the_project_is_ignored_so_builds_stay_consecutive() {
    let fixture = Fixture::new(true);
    let config = fs::read_to_string(fixture.root.join("_projr.yml")).unwrap();
    fs::write(
        fixture.root.join("_projr.yml"),
        config.replace("  restrictions:\n", "  dest: [delivery]\n  restrictions:\n")
            + "remotes:\n  local:\n    delivery:\n      path: delivery\n      content: [output]\n",
    )
    .unwrap();
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "-m", "add an in-project destination"]);
    fixture.git(&["push", "fixture-upstream", &format!("HEAD:{TARGET}")]);
    for _ in 0..2 {
        let result = fixture.build(false);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    assert!(
        fixture
            .root
            .join("delivery/output/v1.2.4/results.csv")
            .is_file()
    );
    assert!(
        fs::read_to_string(fixture.root.join(".gitignore"))
            .unwrap()
            .contains("delivery/**")
    );
    assert!(fixture.git(&["ls-files", "delivery"]).is_empty());
}

#[test]
fn remotes_writing_project_manifests_keep_sending_before_the_commit() {
    let fixture = Fixture::new(true);
    let delivery = fixture.with_local_destination();
    let config = fs::read_to_string(fixture.root.join("_projr.yml")).unwrap();
    fs::write(
        fixture.root.join("_projr.yml"),
        config.replace(
            "      content: [output]\n",
            "      content: [output]\n      manifest: auto\n",
        ),
    )
    .unwrap();
    fixture.git(&["commit", "-am", "opt into projcli manifests"]);
    fixture.git(&["push", "fixture-upstream", &format!("HEAD:{TARGET}")]);
    for _ in 0..2 {
        let result = fixture.build(false);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        // Send-first: the project references written while sending are in
        // the build commit, so nothing is left behind and no receipt exists.
        assert!(!fixture.root.join(".projr/pending-publications").exists());
        assert!(
            fixture
                .text(&["status", "--porcelain", "--", ".projr/remotes"])
                .is_empty()
        );
        let build = fixture.text(&["rev-parse", "HEAD"]);
        assert_eq!(files_containing(&delivery, &build), 0);
    }
    assert!(
        !fixture
            .text(&["ls-files", "--", ".projr/remotes"])
            .is_empty()
    );
}

impl Fixture {
    /// Turns on `build.git.tag` and commits the change upstream.
    fn with_version_tag(&self, push: bool) {
        let config = fs::read_to_string(self.root.join("_projr.yml")).unwrap();
        fs::write(
            self.root.join("_projr.yml"),
            config.replace(
                &format!("push: {push}}}"),
                &format!("push: {push}, tag: true}}"),
            ),
        )
        .unwrap();
        self.git(&["commit", "-am", "tag builds"]);
        self.git(&["push", "fixture-upstream", &format!("HEAD:{TARGET}")]);
    }

    /// The upstream tag `name`'s target, if it exists.
    fn upstream_tag(&self, name: &str) -> Option<String> {
        let output = self.git_at(
            &self.upstream,
            &[
                "for-each-ref",
                "--format=%(objectname)",
                &format!("refs/tags/{name}"),
            ],
        );
        let text = String::from_utf8(output).unwrap().trim().to_owned();
        (!text.is_empty()).then_some(text)
    }
}

#[test]
fn a_tagged_build_pushes_its_version_tag_with_the_commit() {
    let fixture = Fixture::new(true);
    let delivery = fixture.with_local_destination();
    fixture.with_version_tag(true);
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let build = fixture.text(&["rev-parse", "HEAD"]);
    assert_eq!(
        fixture.upstream_tag("v1.2.4").as_deref(),
        Some(build.as_str())
    );
    assert!(files_containing(&delivery, &build) > 0);
}

#[test]
fn a_version_tag_needs_pushing() {
    let fixture = Fixture::new(false);
    fixture.with_version_tag(false);
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fixture.upstream_tag("v1.2.4"), None);
}

#[test]
fn a_tag_created_during_the_build_rejects_the_whole_push_and_retry_needs_both_refs() {
    let fixture = Fixture::new(true);
    let delivery = fixture.with_local_destination();
    fixture.with_version_tag(true);
    let main =
        String::from_utf8(fixture.git_at(&fixture.upstream, &["rev-parse", "refs/heads/main"]))
            .unwrap()
            .trim()
            .to_owned();
    // The tag appears upstream during the build, after the preflight check.
    let analysis = fs::read_to_string(fixture.root.join("analysis.py")).unwrap();
    fs::write(
        fixture.root.join("analysis.py"),
        analysis
            + "subprocess.check_call(['git','push','-q','fixture-upstream',\n"
            + "    'HEAD:refs/tags/v1.2.4'],cwd=Path(__file__).resolve().parent)\n",
    )
    .unwrap();
    fixture.git(&["commit", "-am", "race the version tag"]);
    fixture.git(&["push", "fixture-upstream", &format!("HEAD:{TARGET}")]);
    let initial = fixture.text(&["rev-parse", "HEAD"]);
    let result = fixture.build(false);
    assert!(!result.status.success());
    let build = fixture.text(&["rev-parse", "HEAD"]);
    assert_ne!(build, initial);
    // Atomic: the branch did not move either, and nothing was sent.
    fixture.assert_upstream_refs(&main, &initial);
    assert_eq!(
        fixture.upstream_tag("v1.2.4").as_deref(),
        Some(initial.as_str())
    );
    assert_eq!(fs::read_dir(&delivery).unwrap().count(), 0);
    assert_eq!(
        fixture.pending_publication()["git"]["version_tag"],
        "v1.2.4"
    );

    // The branch alone is not enough for a retry.
    fixture.git(&["push", "fixture-upstream", &format!("{build}:{TARGET}")]);
    let refused = fixture.retry();
    assert!(!refused.status.success());
    let diagnostic = String::from_utf8_lossy(&refused.stderr);
    assert!(diagnostic.contains("and tag v1.2.4"), "{diagnostic}");
    assert_eq!(fs::read_dir(&delivery).unwrap().count(), 0);

    fixture.git(&[
        "push",
        "--force",
        "fixture-upstream",
        &format!("{build}:refs/tags/v1.2.4"),
    ]);
    let retried = fixture.retry();
    assert!(
        retried.status.success(),
        "{}",
        String::from_utf8_lossy(&retried.stderr)
    );
    assert!(files_containing(&delivery, &build) > 0);
}

#[test]
fn an_existing_upstream_version_tag_fails_before_the_build() {
    let fixture = Fixture::new(true);
    fixture.with_version_tag(true);
    let initial = fixture.text(&["rev-parse", "HEAD"]);
    fixture.git(&[
        "push",
        "fixture-upstream",
        &format!("{initial}:refs/tags/v1.2.4"),
    ]);
    let result = fixture.build(false);
    assert!(!result.status.success());
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(
        diagnostic.contains("already has tag v1.2.4"),
        "{diagnostic}"
    );
    assert_eq!(fixture.text(&["rev-parse", "HEAD"]), initial);
    assert!(!fixture.root.join("released/results.csv").exists());
    assert!(!fixture.root.join(".projr/pending-publications").exists());
}

/// Runs `git archive --format=tar.gz` of `commit` in the fixture.
fn code_archive(fixture: &Fixture, commit: &str) -> Vec<u8> {
    fixture.git(&["archive", "--format=tar.gz", commit])
}

#[test]
fn a_committed_build_publishes_the_code_archive_without_recording_it_in_the_project() {
    let fixture = Fixture::new(false);
    let delivery = fixture.with_local_content("[output, code]");
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let build = fixture.text(&["rev-parse", "HEAD"]);
    let archive = delivery.join("code/v1.2.4/source-v1.2.4.tar.gz");
    assert_eq!(fs::read(&archive).unwrap(), code_archive(&fixture, &build));
    assert_eq!(
        fs::read(delivery.join("output/v1.2.4/results.csv")).unwrap(),
        b"result\n84\n"
    );
    // The destination's manifests record the artifact.
    let store = camino::Utf8PathBuf::from_path_buf(delivery.join("manifests")).unwrap();
    let rows = proj::manifest_store::read(&store, Some("code"), None).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].r#fn, "source-v1.2.4.tar.gz");
    assert_eq!(rows[0].version, "v1.2.4");
    assert_eq!(
        rows[0].hash,
        format!("{:x}", md5::compute(fs::read(&archive).unwrap()))
    );
    // The project's own manifests never do.
    assert!(!fixture.root.join(".projr/manifests/code").exists());
    assert!(
        fixture
            .git(&["ls-tree", "-r", "--name-only", "HEAD", ".projr/manifests"])
            .split(|b| *b == b'\n')
            .all(|path| !path.starts_with(b".projr/manifests/code"))
    );
}

#[cfg(unix)]
#[test]
fn a_retry_resends_the_frozen_code_archive() {
    let fixture = Fixture::new(true);
    let (delivery, result) = fixture.build_with_read_only_delivery("[output, code]");
    assert_frozen_code_retry(&fixture, &delivery, result);
}

#[cfg(unix)]
#[test]
fn a_retry_resends_the_frozen_code_archive_when_automatic_cas_skips_scripts() {
    let fixture = Fixture::new(true);
    let parent = fixture.root.parent().unwrap().canonicalize().unwrap();
    let delivery = parent.join("delivery");
    fs::create_dir(&delivery).unwrap();
    fs::create_dir(fixture.root.join("analysis")).unwrap();
    fixture.git(&["mv", "analysis.py", "analysis/analysis.py"]);
    fs::write(
        fixture.root.join("analysis/analysis.py"),
        "from pathlib import Path\nPath('../delivery').chmod(0o555)\n",
    )
    .unwrap();
    fs::write(
        fixture.root.join("_projr.yml"),
        r#"directories:
  scripts: {path: analysis}
build:
  scripts: []
  hooks: {pre: [analysis/analysis.py]}
  git: {commit: true, push: true}
  restrictions: {not_behind: false}
  dest: [delivery, store]
remotes:
  local:
    delivery: {path: ../delivery, content: [code]}
    store: {path: ../store, structure: cas}
"#,
    )
    .unwrap();
    fixture.git(&["commit", "-am", "select automatic CAS with only scripts"]);
    let result = fixture.build_restoring_permissions(&delivery);
    assert_frozen_code_retry(&fixture, &delivery, result);
    assert!(!parent.join("store").exists());
}

#[cfg(unix)]
fn assert_frozen_code_retry(fixture: &Fixture, delivery: &Path, result: Output) {
    assert!(!result.status.success());
    let build = fixture.text(&["rev-parse", "HEAD"]);
    assert_eq!(
        fixture.git_at(&fixture.upstream, &["rev-parse", TARGET]),
        format!("{build}\n").as_bytes(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    let expected = code_archive(fixture, &build);
    let pending = fixture.pending_publication();
    let payload = fixture
        .root
        .join(".projr/pending-publications")
        .join(pending["id"].as_str().unwrap())
        .join("files");
    assert_eq!(
        fs::read(payload.join("labels/code/source-v1.2.4.tar.gz")).unwrap(),
        expected
    );
    assert!(payload.join(".projr/manifests/code/versions.csv").is_file());
    assert!(!fixture.root.join(".projr/manifests/code").exists());

    let retried = fixture.retry();
    assert!(
        retried.status.success(),
        "{}",
        String::from_utf8_lossy(&retried.stderr)
    );
    assert_eq!(
        fs::read(delivery.join("code/v1.2.4/source-v1.2.4.tar.gz")).unwrap(),
        expected
    );
    assert!(!fixture.root.join(".projr/pending-publications").exists());
}

#[test]
fn remotes_content_is_the_default_and_explicit_content_wins() {
    let fixture = Fixture::new(false);
    let parent = fixture.root.parent().unwrap().canonicalize().unwrap();
    let config = fs::read_to_string(fixture.root.join("_projr.yml")).unwrap();
    fs::write(
        fixture.root.join("_projr.yml"),
        config.replace("  restrictions:\n", "  dest: [a, b]\n  restrictions:\n")
            + &format!(
                "remotes:\n  content: [code]\n  local:\n    a:\n      path: {}\n    b:\n      path: {}\n      content: [output]\n",
                serde_json::to_string(parent.join("a").to_str().unwrap()).unwrap(),
                serde_json::to_string(parent.join("b").to_str().unwrap()).unwrap()
            ),
    )
    .unwrap();
    fixture.git(&["commit", "-qam", "two destinations"]);
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(parent.join("a/code/v1.2.4/source-v1.2.4.tar.gz").is_file());
    assert!(!parent.join("a/output").exists());
    assert!(parent.join("b/output/v1.2.4/results.csv").is_file());
    assert!(!parent.join("b/code").exists());
}

/// A build with `config` added refuses before any hook or script runs.
fn refused(fixture: &Fixture, config: &str, message: &str) {
    let original = fs::read_to_string(fixture.root.join("_projr.yml")).unwrap();
    fs::write(fixture.root.join("_projr.yml"), original + config).unwrap();
    fixture.git(&[
        "commit",
        "--allow-empty",
        "-qam",
        "configure a refused destination",
    ]);
    let head = fixture.text(&["rev-parse", "HEAD"]);
    let result = fixture.build(false);
    assert!(!result.status.success());
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(diagnostic.contains(message), "{diagnostic}");
    assert!(!fixture.root.join("released/results.csv").exists());
    assert_eq!(fixture.text(&["rev-parse", "HEAD"]), head);
    assert_eq!(
        fs::read(fixture.root.join("VERSION")).unwrap(),
        b"v1.2.3-4\n"
    );
}

#[test]
fn code_is_refused_before_hooks_without_build_commits() {
    let fixture = Fixture::new(false);
    let config = fs::read_to_string(fixture.root.join("_projr.yml")).unwrap();
    fs::write(
        fixture.root.join("_projr.yml"),
        config.replace("commit: true", "commit: false"),
    )
    .unwrap();
    let delivery = fixture.with_local_content("[output, code]");
    refused(
        &fixture,
        "",
        "Publishing code requires a Git checkout and build commits",
    );
    assert_eq!(fs::read_dir(&delivery).unwrap().count(), 0);
}

#[test]
fn code_is_refused_for_github_and_cas_destinations() {
    for (config, message) in [
        (
            "remotes:\n  github:\n    release:\n      content: [code]\n",
            "Publishing code to GitHub destination release is not supported yet",
        ),
        (
            "remotes:\n  local:\n    store:\n      path: ../store\n      structure: cas\n      manifest-style: flat\n      content: [code]\n",
            "Publishing code to CAS destination store is not supported yet",
        ),
    ] {
        let fixture = Fixture::new(false);
        let original = fs::read_to_string(fixture.root.join("_projr.yml")).unwrap();
        let title = if config.contains("github") {
            "release"
        } else {
            "store"
        };
        fs::write(
            fixture.root.join("_projr.yml"),
            original.replace(
                "  restrictions:\n",
                &format!("  dest: [{title}]\n  restrictions:\n"),
            ),
        )
        .unwrap();
        refused(&fixture, config, message);
    }
}

#[test]
fn package_is_refused_before_hooks_when_a_committing_build_sends_first() {
    let fixture = Fixture::new(false);
    let delivery = fixture.with_local_content("[output, package]");
    let config = fs::read_to_string(fixture.root.join("_projr.yml")).unwrap();
    // A destination with a manifest field makes the build send before committing.
    fs::write(
        fixture.root.join("_projr.yml"),
        config.replace("dest: [delivery]", "dest: [delivery, catalogued]"),
    )
    .unwrap();
    refused(
        &fixture,
        "    catalogued:\n      path: ../catalogued\n      content: [output]\n      manifest: remote\n",
        "Publishing package needs the build commit, but this build sends before committing",
    );
    assert_eq!(fs::read_dir(&delivery).unwrap().count(), 0);
}

#[test]
fn generated_content_is_refused_on_a_destination_with_a_manifest_field() {
    let fixture = Fixture::new(false);
    let config = fs::read_to_string(fixture.root.join("_projr.yml")).unwrap();
    fs::write(
        fixture.root.join("_projr.yml"),
        config.replace("commit: true", "commit: false"),
    )
    .unwrap();
    fixture.with_local_content("[output, package]");
    refused(
        &fixture,
        "      manifest: remote\n",
        "Publishing package to local destination delivery with a manifest field is not supported yet",
    );
}

#[test]
fn package_publishes_the_r_source_tarball_built_from_the_commit() {
    let available = Command::new("R")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if !available {
        eprintln!("skipping: R is not available");
        return;
    }
    let fixture = Fixture::new(false);
    fs::write(
        fixture.root.join("DESCRIPTION"),
        "Package: artpkg\nTitle: Release Artifact Fixture\nVersion: 1.2.3-4\n\
         Authors@R: person('A', 'B', email = 'a@example.invalid', role = c('aut', 'cre'))\n\
         Description: A fixture package.\nLicense: MIT\nEncoding: UTF-8\n",
    )
    .unwrap();
    fs::write(fixture.root.join("NAMESPACE"), "").unwrap();
    fs::write(
        fixture.root.join(".Rbuildignore"),
        "^analysis\\.py$\n^released$\n^_projr\\.yml$\n^VERSION$\n",
    )
    .unwrap();
    let delivery = fixture.with_local_content("[package]");
    let result = fixture.build(false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    // settings.sync-description-version gives the build commit's DESCRIPTION
    // the build version, so the tarball carries it too.
    assert!(
        String::from_utf8(fixture.git(&["show", "HEAD:DESCRIPTION"]))
            .unwrap()
            .contains("Version: 1.2.4\n")
    );
    let published: Vec<_> = fs::read_dir(delivery.join("package/v1.2.4"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(published, ["artpkg_1.2.4.tar.gz"]);
    assert!(!fixture.root.join(".projr/manifests/package").exists());
}

/// Force a real post-push send failure without depending on Unix permissions.
fn pending_text_build(fixture: &Fixture) -> (PathBuf, PathBuf) {
    let config = fixture.root.join("_projr.yml");
    fs::write(
        &config,
        fs::read_to_string(&config).unwrap().replace(
            "    not_behind: false",
            "    not_behind: false\n    not_behind_remote: false",
        ),
    )
    .unwrap();
    let delivery = fixture.with_local_destination();
    block_local_send(fixture, &delivery, "Project: v1.2.3\n");
    let saved = fixture
        .root
        .join(".projr/pending-publications")
        .join(fixture.pending_publication()["id"].as_str().unwrap())
        .join("files");
    (delivery, saved)
}

#[test]
fn retry_allows_git_text_conversion_and_only_the_projr_manifest_lock() {
    let fixture = Fixture::new(true);
    fixture.git(&["config", "core.autocrlf", "true"]);
    fs::create_dir_all(fixture.root.join(".projr/manifests")).unwrap();
    let controls = [
        ("CHANGELOG.md", "# Changelog\r\n\r\nRelease notes\r\n"),
        (".projr/manifests/FORMAT", "1\r\n"),
        (
            ".projr/manifests/.gitattributes",
            "files-*.csv -text\r\nversions.csv -text\r\n",
        ),
    ];
    for (name, content) in controls {
        fs::write(fixture.root.join(name), content).unwrap();
    }
    let lock = ".projr/manifests/.versions.lock";
    fs::write(fixture.root.join(".gitignore"), format!("cache/\n{lock}\n")).unwrap();
    fs::write(fixture.root.join(lock), "").unwrap();
    let (delivery, saved) = pending_text_build(&fixture);
    assert!(saved.join(lock).is_file());
    for (name, _) in controls {
        let frozen = fs::read(saved.join(name)).unwrap();
        assert!(frozen.windows(2).any(|w| w == b"\r\n"), "{name}");
        assert!(
            !fixture
                .git(&["show", &format!("HEAD:{name}")])
                .contains(&b'\r'),
            "{name}"
        );
    }
    let changelog = saved.join("CHANGELOG.md");
    let original = fs::read(&changelog).unwrap();
    for edit in [
        fixture.git(&["show", "HEAD:CHANGELOG.md"]),
        b"edited\r\n".to_vec(),
    ] {
        fs::write(&changelog, edit).unwrap();
        let rejected = fixture.retry();
        assert!(!rejected.status.success());
        assert!(
            String::from_utf8_lossy(&rejected.stderr)
                .contains("saved publication files have changed")
        );
        assert!(!delivery.join("output").exists());
    }
    fs::write(&changelog, original).unwrap();

    let attributes = fixture.root.join(".git/info/attributes");
    fixture.git(&[
        "config",
        "filter.unspecified.clean",
        "echo ran > filter-ran && cat",
    ]);
    for attr in ["-text", "filter=unspecified", "working-tree-encoding=UTF-8"] {
        fs::write(&attributes, format!("CHANGELOG.md {attr}\n")).unwrap();
        let rejected = fixture.retry();
        assert!(!fixture.root.join("filter-ran").exists());
        assert!(!rejected.status.success(), "{attr}");
        assert!(
            String::from_utf8_lossy(&rejected.stderr).contains("differ from the Git build"),
            "{attr}"
        );
        assert!(!delivery.join("output").exists());
    }
    fs::remove_file(attributes).unwrap();
    fs::write(fixture.root.join("CHANGELOG.md"), "edited later\n").unwrap();
    let retried = fixture.retry();
    assert!(
        retried.status.success(),
        "{}",
        String::from_utf8_lossy(&retried.stderr)
    );
    assert_eq!(
        fs::read(delivery.join("output/v1.2.4/results.csv")).unwrap(),
        b"result\n84\n"
    );
    assert!(!fixture.root.join(".projr/pending-publications").exists());
}

#[test]
fn retry_requires_exact_csv_and_tracked_lock_bytes_and_rejects_other_ignored_files() {
    for name in ["other.csv", ".versions.lock", ".other.lock"] {
        let fixture = Fixture::new(true);
        fixture.git(&["config", "core.autocrlf", "true"]);
        let relative = format!(".projr/manifests/{name}");
        fs::create_dir_all(fixture.root.join(".projr/manifests")).unwrap();
        if name == ".other.lock" {
            fs::write(
                fixture.root.join(".gitignore"),
                format!("cache/\n{relative}\n"),
            )
            .unwrap();
        }
        fs::write(fixture.root.join(&relative), "content\r\n").unwrap();
        let (delivery, saved) = pending_text_build(&fixture);
        assert_eq!(fs::read(saved.join(&relative)).unwrap(), b"content\r\n");
        if name != ".other.lock" {
            assert_eq!(
                fixture.git(&["show", &format!("HEAD:{relative}")]),
                b"content\n"
            );
        }
        let rejected = fixture.retry();
        assert!(!rejected.status.success(), "{name}");
        assert!(
            String::from_utf8_lossy(&rejected.stderr).contains("differ from the Git build"),
            "{name}"
        );
        assert!(!delivery.join("output").exists());
        assert!(saved.is_dir());
    }
}

#[test]
fn retry_conversion_rejects_a_missing_nested_filter_override() {
    let fixture = Fixture::new(true);
    let store = fixture.root.join(".projr/manifests");
    fs::create_dir_all(&store).unwrap();
    fs::write(
        fixture.root.join(".gitattributes"),
        "FORMAT text filter=unspecified\n",
    )
    .unwrap();
    let attributes = store.join(".gitattributes");
    fs::write(
        &attributes,
        "files-*.csv -text\nversions.csv -text\nFORMAT !filter\n",
    )
    .unwrap();
    fs::write(store.join("FORMAT"), b"1\r\n").unwrap();
    let (delivery, saved) = pending_text_build(&fixture);
    assert_eq!(
        fixture.git(&["show", "HEAD:.projr/manifests/FORMAT"]),
        b"1\n"
    );
    fixture.git(&[
        "config",
        "filter.unspecified.clean",
        "echo ran > filter-ran && cat",
    ]);
    fs::remove_file(attributes).unwrap();
    let rejected = fixture.retry();
    assert!(!fixture.root.join("filter-ran").exists());
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("differ from the Git build"));
    assert!(!delivery.join("output").exists());
    assert!(saved.is_dir());
}

#[test]
fn retry_conversion_preserves_a_latin1_attributes_comment() {
    let fixture = Fixture::new(true);
    let store = fixture.root.join(".projr/manifests");
    fs::create_dir_all(&store).unwrap();
    fs::write(fixture.root.join(".gitattributes"), ".gitattributes text\n").unwrap();
    let contents = b"# caf\xe9\r\nfiles-*.csv -text\r\nversions.csv -text\r\n";
    fs::write(store.join(".gitattributes"), contents).unwrap();
    let (delivery, saved) = pending_text_build(&fixture);
    assert_eq!(
        fs::read(saved.join(".projr/manifests/.gitattributes")).unwrap(),
        contents
    );
    assert_eq!(
        fixture.git(&["show", "HEAD:.projr/manifests/.gitattributes"]),
        b"# caf\xe9\nfiles-*.csv -text\nversions.csv -text\n"
    );
    let retried = fixture.retry();
    assert!(
        retried.status.success(),
        "{}",
        String::from_utf8_lossy(&retried.stderr)
    );
    assert!(delivery.join("output/v1.2.4/results.csv").is_file());
}

#[test]
fn ignored_preview_steps_do_not_change_production_hook_counts() {
    let f = Fixture::new(false);
    let path = f.root.join("_projr.yml");
    let config = fs::read_to_string(&path).unwrap().replace(
        "scripts: [analysis.py]",
        "hooks: {pre: [check.py], both: [check.py]}",
    );
    fs::write(path, config).unwrap();
    fs::write(f.root.join(".gitignore"), "cache/\n_projr-local.yml\n").unwrap();
    fs::write(f.root.join("_projr-local.yml"), "dev: {steps: []}\n").unwrap();
    fs::write(
        f.root.join("check.py"),
        "with open('../calls', 'a') as f: f.write('x')\n",
    )
    .unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "ignore preview overrides"]);
    let built = f.build(false);
    assert!(built.status.success(), "{built:?}");
    let calls = f.root.parent().unwrap().join("calls");
    assert_eq!(fs::read_to_string(&calls).unwrap(), "xxx");
    fs::remove_file(&calls).unwrap();
    let replay = f.replay("hooks", &["--version", "1.2.4"]);
    assert!(replay.status.success(), "{replay:?}");
    assert!(
        !f.root
            .parent()
            .unwrap()
            .join("hooks/_projr-local.yml")
            .exists()
    );
    assert_eq!(fs::read_to_string(calls).unwrap(), "xxx");
}

#[test]
fn replay_excludes_scratch_through_a_declared_script_label() {
    let f = Fixture::new(false);
    let path = f.root.join("_projr.yml");
    let config = fs::read_to_string(&path).unwrap()
        .replace("directories:", "directories:\n  scripts: {path: analysis}")
        .replace("scripts: [analysis.py]", "steps: ['analysis/*.py', {exclude: '@scripts/scratch.py'}]\n  hooks: {pre: '@scripts/hooks/check.py'}");
    fs::write(path, config).unwrap();
    fs::create_dir_all(f.root.join("analysis/hooks")).unwrap();
    fs::rename(f.root.join("analysis.py"), f.root.join("analysis/main.py")).unwrap();
    fs::write(f.root.join("analysis/hooks/check.py"), "pass\n").unwrap();
    fs::write(
        f.root.join("analysis/scratch.py"),
        "raise AssertionError('excluded scratch script')\n",
    )
    .unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "exclude scratch by label"]);
    let built = f.build(false);
    assert!(built.status.success(), "{built:?}");
    let replay = f.replay("labels", &["--version", "1.2.4"]);
    assert!(replay.status.success(), "{replay:?}");
    assert!(
        f.root
            .parent()
            .unwrap()
            .join("labels/released/results.csv")
            .exists()
    );
}

#[test]
fn replay_keeps_interleaved_pipeline_positions_and_literal_repeats() {
    for (args, expected) in [
        (vec![], "start ready before analysis before "),
        (vec!["--pipeline", "mid*"], "start ready analysis "),
        (
            vec![
                "--steps",
                r#"[{"pipeline":"middle"},"before.py","before.py","!private-token-*"]"#,
            ],
            "start ready analysis before before ",
        ),
        (
            vec![
                "--steps",
                r#"["before.py","@scripts/*/run.py",{"exclude":"@scripts/scratch/run.py"},"before.py"]"#,
            ],
            "start before analysis/model-prep/run analysis/model/run before ",
        ),
    ] {
        let f = Fixture::new(false);
        let path = f.root.join("_projr.yml");
        let mut config = fs::read_to_string(&path).unwrap()
            .replace("directories:", "directories:\n  scripts: {path: analysis}")
            .replace("  scripts: [analysis.py]", "  steps: [before.py, {pipeline: middle}, before.py, {pipeline: middle}]\n  hooks: {pre: start.py}");
        config.push_str(
            "pipelines:\n  middle: {steps: analysis.py, hooks: {pre: [start.py, ready.py]}}\n",
        );
        fs::write(path, config).unwrap();
        for name in [
            "before",
            "analysis",
            "start",
            "ready",
            "analysis/model/run",
            "analysis/model-prep/run",
            "analysis/scratch/run",
        ] {
            let script = f.root.join(format!("{name}.py"));
            fs::create_dir_all(script.parent().unwrap()).unwrap();
            fs::write(script, format!("import json, os, subprocess\nfrom pathlib import Path\np = Path(json.loads(subprocess.check_output([os.environ['PROJCLI_TEST_BINARY'], '--machine', 'path', 'get', '--label', 'output']))['result']['path'])\np.mkdir(parents=True,exist_ok=True)\nwith (p/'result').open('a') as out: out.write('{name} ')\n")).unwrap();
        }
        f.git(&["add", "-A"]);
        f.git(&["commit", "-m", "interleave a named pipeline"]);
        let built = f.build_with_args(false, &args);
        assert!(built.status.success(), "{built:?}");
        for entry in fs::read_dir(f.root.join(".projr/attempts")).unwrap() {
            let record = fs::read_to_string(entry.unwrap().path()).unwrap();
            assert!(!record.contains("private-token"));
        }
        let replay = f.replay("ordered", &["--version", "1.2.4"]);
        assert!(replay.status.success(), "{replay:?}");
        for path in [
            f.root.join("released/result"),
            f.root.parent().unwrap().join("ordered/released/result"),
        ] {
            assert_eq!(fs::read_to_string(path).unwrap(), expected);
        }
    }
}

#[test]
fn replay_refuses_a_redacted_one_off_script_before_hooks() {
    let f = Fixture::new(false);
    let path = f.root.join("_projr.yml");
    let config = fs::read_to_string(&path)
        .unwrap()
        .replace("scripts: [analysis.py]", "hooks: {pre: [early.py]}");
    fs::write(path, config).unwrap();
    fs::write(
        f.root.join("early.py"),
        "from pathlib import Path\nPath('hook-ran').touch()\n",
    )
    .unwrap();
    fs::write(f.root.join(".gitignore"), "cache/\nhook-ran\n").unwrap();
    fs::write(f.root.join("private@script.py"), "pass\n").unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "redacted source name"]);
    let built = f.build_with_args(false, &["--steps", r#"["private@script.py"]"#]);
    assert!(built.status.success(), "{built:?}");
    assert!(f.root.join("hook-ran").is_file());
    let replay = f.replay("redacted", &["--version", "1.2.4"]);
    assert!(!replay.status.success(), "{replay:?}");
    assert!(
        String::from_utf8_lossy(&replay.stderr).contains("redacted startup source"),
        "{replay:?}"
    );
    assert!(!f.root.parent().unwrap().join("redacted/hook-ran").exists());
}

fn replay_hook_fixture(configured: &str, body: &str) -> Fixture {
    let f = Fixture::new(false);
    let config = format!(
        "directories: {{output: {{path: released}}}}\nbuild: {{{configured}hooks: {{pre: early.py}}}}\n"
    );
    fs::write(f.root.join("_projr.yml"), config).unwrap();
    fs::write(
        f.root.join("early.py"),
        "raise Exception('reached early hook')\n",
    )
    .unwrap();
    fs::create_dir_all(f.root.join(".projr")).unwrap();
    fs::write(
        f.root.join(".projr/BUILDLOG.md"),
        format!("#### v2.0.1: Completed\n\n{body}"),
    )
    .unwrap();
    fs::write(f.root.join("VERSION"), "v2.0.1\n").unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "record pipeline selection"]);
    f
}

#[test]
fn replay_rejects_a_names_only_reader_for_ordered_projr_history() {
    for (configured, recorded, reject) in [
        ("steps: [analysis.py], ", "", true),
        ("steps: [analysis.py], ", "steps: []", true),
        ("", "steps: []", true),
        ("", "scripts_placement: steps_override", true),
        ("scripts: [analysis.py], ", "steps: []", true),
        ("", "steps: [other.py]", true),
        ("", "steps: null", false),
        ("scripts: [analysis.py], ", "", false),
    ] {
        let list_example = if configured.is_empty() && recorded == "steps: []" {
            "- ```text\n  example\n  ```\n\n- Example\n\n  ~~~text\n  sample\n    ~~~\n\n- Example\n  - Detail\n\n  ~~~text\n  sample\n    ~~~\n\n- - ~~~text\n    example\n    ~~~\n\n"
        } else if recorded == "steps: [other.py]" {
            "12. ~~~text\n    example\n    ~~~\n\n"
        } else {
            ""
        };
        let body = format!(
            "```markdown\n#### v1.0.0: Example\n- Attempt: attempt-example\n```\n\n```example```\n\n{list_example}**Metadata**\n\n**Pipeline**\n\n```yaml\nname: []\n{recorded}\n```\n"
        );
        let f = replay_hook_fixture(configured, &body);
        if configured.is_empty() && recorded == "steps: []" {
            let example = f.replay("example", &["--version", "1.0.0"]);
            assert!(!example.status.success());
            assert!(
                String::from_utf8_lossy(&example.stderr).contains("No matching committed build"),
                "{example:?}"
            );
        }
        if recorded == "steps: [other.py]" {
            let checkout = f
                .command(env!("CARGO_BIN_EXE_proj"))
                .args(["reproduce", "checkout", "--version", "2.0.1", "--path"])
                .arg(
                    f.root
                        .parent()
                        .unwrap()
                        .canonicalize()
                        .unwrap()
                        .join("inspect"),
                )
                .output()
                .unwrap();
            assert!(checkout.status.success(), "{checkout:?}");
        }
        let output = f.replay("history-steps", &["--version", "2.0.1"]);
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            error.contains("requires the recorded step list"),
            reject,
            "{configured} {recorded}: {output:?}"
        );
        assert_eq!(
            error.contains("reached early hook"),
            !reject,
            "{configured} {recorded}: {output:?}"
        );
    }
}

#[test]
fn replay_refuses_a_renv_profile_hidden_by_an_unfinished_description_fence() {
    for (closing, expected) in [("~~~\n", "selected renv profile"), ("", "unfinished fence")] {
        let body = format!(
            "**Description**\n\n~~~text\nexample\n{closing}\n**Metadata**\n\n**`projr` config**\n\n```yaml\nprofile: {{renv: paper}}\nbuild: {{renv: false}}\n```\n"
        );
        let f = replay_hook_fixture("renv: false, scripts: [], ", &body);
        let result = f.replay("markdown-renv", &["--version", "2.0.1"]);
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(!error.contains("reached early hook"), "{error}");
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn replay_refuses_a_pipeline_hidden_by_an_unfinished_description_fence() {
    let pipeline = "**Pipeline**\n\n```yaml\nname: []\nsteps: []\n```\n";
    let resources = "\n**System Resources**\n\n```yaml\nos: linux\n```\n";
    let sections = format!("{resources}\n**`projr` config**\n\n```yaml\nbuild: {{}}\n```\n");
    let closed = format!("{sections}````\n");
    let older = "----\n\n#### v2.0.0: Previous\n\n**Description**\n\n~~~text\nolder example\n~~~\n\n**Metadata**\n";
    let older_with_pipeline =
        format!("{older}\n**Pipeline**\n\n```yaml\nname: []\nsteps: null\n```\n");
    for (open, section, tail, reject) in [
        ("~~~", "", "", false),
        ("~~~", "**Pipeline**\nplain text", "", false),
        ("~~~", pipeline, "~~~", false),
        ("````", pipeline, "````", false),
        ("~~~", pipeline, "", true),
        ("~~~", pipeline, older, true),
        ("~~~", pipeline, older_with_pipeline.as_str(), true),
        ("````", pipeline, closed.as_str(), false),
        ("```", pipeline, "", true),
        ("```", pipeline, resources, true),
        ("```", pipeline, sections.as_str(), true),
    ] {
        let f = replay_hook_fixture(
            "",
            &format!("**Description**\n\n{open}text\nexample\n\n**Metadata**\n\n{section}{tail}"),
        );
        let output = f.replay("unfinished", &["--version", "2.0.1"]);
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(error.contains("reached early hook"), !reject, "{output:?}");
        if reject {
            assert!(error.contains("Pipeline"), "{output:?}");
        }
    }
}

#[test]
fn retry_loads_required_environment_from_always_profile() {
    let fixture = Fixture::new(true);
    let root = &fixture.root;
    fs::write(root.join("_projr-local.yml"), "profile: {always: shared}\n").unwrap();
    fs::write(root.join("_environment.required"), "STUDY_MODE\n").unwrap();
    fs::write(root.join("_environment-shared"), "STUDY_MODE=local\n").unwrap();
    let (delivery, _) = pending_text_build(&fixture);
    // The probe can see a new profile. The saved send must still use only shared.
    fs::write(
        root.join("_projr-local.yml"),
        "profile: {always: [shared, late]}\n",
    )
    .unwrap();
    fs::write(root.join("_projr-late.yml"), "build: {dest: []}\n").unwrap();
    let retry = fixture.retry();
    assert!(
        retry.status.success(),
        "{}",
        String::from_utf8_lossy(&retry.stderr)
    );
    assert_eq!(
        fs::read(delivery.join("output/v1.2.4/results.csv")).unwrap(),
        b"result\n84\n"
    );
}

#[test]
fn replay_without_analysis_keeps_tracked_outputs_for_post_hooks() {
    for (configured, args) in [
        ("scripts: []", vec![]),
        ("steps: []", vec![]),
        ("", vec![]),
        ("steps: [analysis.py]", vec!["--steps", "[]"]),
    ] {
        let f = Fixture::new(false);
        if configured.is_empty() {
            fs::remove_file(f.root.join("analysis.py")).unwrap();
        }
        let path = f.root.join("_projr.yml");
        let config = fs::read_to_string(&path)
            .unwrap()
            .replace(
                "cache: {path: cache}",
                "cache: {path: cache, projr: true, ignore: []}",
            )
            .replace(
                "scripts: [analysis.py]",
                &format!("{configured}\n  hooks: {{post: [post.py]}}"),
            );
        fs::write(path, config).unwrap();
        let staged = "cache/projr/v1.2.4/output/kept";
        fs::create_dir_all(f.root.join(staged).parent().unwrap()).unwrap();
        fs::write(f.root.join(staged), b"staged").unwrap();
        f.git(&["add", "-f", staged]);
        fs::write(f.root.join("post.py"), format!("from pathlib import Path\nassert Path('released/previous.csv').read_text() == 'previous\\n21\\n'\nassert Path('{staged}').read_bytes() == b'staged'\nassert not Path('released/kept').exists()\n")).unwrap();
        f.git(&["add", "-A"]);
        f.git(&["commit", "-m", "post hook needs previous results"]);
        let built = f.build_with_args(false, &args);
        assert!(built.status.success(), "{configured} {built:?}");
        let replay = f.replay("empty", &["--version", "1.2.4"]);
        assert!(replay.status.success(), "{configured} {replay:?}");
        let clone = f.root.parent().unwrap().join("empty");
        assert_eq!(fs::read(clone.join(staged)).unwrap(), b"staged");
        let output = clone.join("released");
        assert!(!output.join("kept").exists());
        assert!(output.join("previous.csv").is_file());
        assert!(!output.join("results.csv").exists());
    }
}

#[test]
fn ignored_preview_hook_cannot_add_a_repeat_during_replay() {
    let f = Fixture::new(false);
    let path = f.root.join("_projr.yml");
    let mut config = fs::read_to_string(&path).unwrap().replace(
        "scripts: [analysis.py]",
        "steps: [analysis.py, {pipeline: rest}]",
    );
    config.push_str("pipelines: {rest: {steps: ['!unused.py']}}\n");
    fs::write(path, config).unwrap();
    fs::write(f.root.join(".gitignore"), "cache/\n_projr-local.yml\n").unwrap();
    fs::write(
        f.root.join("_projr-local.yml"),
        "dev: {hooks: {pre: [analysis.py]}}\n",
    )
    .unwrap();
    fs::write(
        f.root.join("analysis.py"),
        "with open('../calls', 'a') as f: f.write('x')\n",
    )
    .unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-m", "exclude a preview hook from discovery"]);
    let built = f.build(false);
    assert!(built.status.success(), "{built:?}");
    let calls = f.root.parent().unwrap().join("calls");
    assert_eq!(fs::read_to_string(&calls).unwrap(), "x");
    let replay = f.replay("repeat", &["--version", "1.2.4"]);
    assert!(!replay.status.success(), "{replay:?}");
    assert!(
        String::from_utf8_lossy(&replay.stderr).contains("Selected scripts or hooks differ"),
        "{replay:?}"
    );
    assert_eq!(fs::read_to_string(calls).unwrap(), "x");
}

#[test]
fn replay_checks_hooks_even_when_the_same_file_runs_as_analysis() {
    for (phase, selection, args) in [
        ("pre", "steps: [check1.py]", vec![]),
        ("post", "steps: [check1.py]", vec![]),
        (
            "pre",
            "scripts: [analysis.py]",
            vec!["--steps", r#"["check1.py"]"#],
        ),
    ] {
        let f = Fixture::new(false);
        let path = f.root.join("_projr.yml");
        let config = fs::read_to_string(&path).unwrap().replace(
            "scripts: [analysis.py]",
            &format!("{selection}\n  hooks: {{{phase}: [check1.py, '!check[1].py']}}"),
        );
        fs::write(path, config).unwrap();
        fs::write(f.root.join(".gitignore"), "cache/\ncheck?1?.py\n").unwrap();
        fs::write(f.root.join("check[1].py"), "pass\n").unwrap();
        fs::write(
            f.root.join("check1.py"),
            "with open('../calls', 'a') as f: f.write('x')\n",
        )
        .unwrap();
        f.git(&["add", "-A"]);
        f.git(&["commit", "-m", "exclude a local literal hook"]);
        let built = f.build_with_args(false, &args);
        assert!(built.status.success(), "{built:?}");
        let calls = f.root.parent().unwrap().join("calls");
        assert_eq!(fs::read_to_string(&calls).unwrap(), "xx");
        let replay = f.replay("hook-role", &["--version", "1.2.4"]);
        assert!(
            !f.root
                .parent()
                .unwrap()
                .join("hook-role/check[1].py")
                .exists()
        );
        assert_eq!(
            fs::read_to_string(calls).unwrap(),
            "xx",
            "{phase}: {replay:?}"
        );
        assert!(!replay.status.success(), "{replay:?}");
        assert!(
            String::from_utf8_lossy(&replay.stderr).contains("Selected scripts or hooks differ"),
            "{replay:?}"
        );
    }
}

#[test]
fn ordered_production_and_replay_keep_the_startup_post_hook_selection() {
    for (selection, args) in [
        ("steps: [analysis.py]", vec![]),
        ("scripts: []", vec!["--steps", r#"["analysis.py"]"#]),
    ] {
        let f = Fixture::new(false);
        let path = f.root.join("_projr.yml");
        let config = fs::read_to_string(&path).unwrap().replace(
            "scripts: [analysis.py]",
            &format!("{selection}\n  hooks: {{post: ['hooks/*.py']}}"),
        );
        fs::write(path, config).unwrap();
        fs::write(f.root.join(".gitignore"), "cache/\nhooks/02.py\n").unwrap();
        fs::create_dir(f.root.join("hooks")).unwrap();
        fs::write(
            f.root.join("hooks/01.py"),
            "with open('../calls', 'a') as f: f.write('1')\n",
        )
        .unwrap();
        fs::write(
            f.root.join("analysis.py"),
            r#"from pathlib import Path
late = Path('hooks/02.py')
assert not late.exists()
late.write_text("with open('../calls', 'a') as f: f.write('2')\n")
"#,
        )
        .unwrap();
        f.git(&["add", "-A"]);
        f.git(&["commit", "-m", "generate a second hook during analysis"]);
        let built = f.build_with_args(false, &args);
        assert!(built.status.success(), "{built:?}");
        assert!(f.root.join("hooks/02.py").is_file());
        let parent = f.root.parent().unwrap();
        let calls = parent.join("calls");
        let production = fs::read_to_string(&calls).unwrap();
        fs::remove_file(&calls).unwrap();
        let replay = f.replay("post-hooks", &["--version", "1.2.4"]);
        assert!(replay.status.success(), "{replay:?}");
        assert!(parent.join("post-hooks/hooks/02.py").is_file());
        let replayed = fs::read_to_string(calls).unwrap();
        assert_eq!([production, replayed], ["1", "1"]);
    }
}
