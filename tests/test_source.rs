//! `build.source`, `proj source` and `proj restore-repo` (projr 0.9
//! `R/source.R`, `R/restore-repo.R`): real local builds as producers, consumers
//! that fetch from their local archive, and a loopback GitHub fixture.
use camino::{Utf8Path, Utf8PathBuf};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proj"));
    command.current_dir(root);
    for (key, _) in std::env::vars_os() {
        let text = key.to_string_lossy().to_ascii_uppercase();
        if text.starts_with("GIT_")
            || text.starts_with("GH_")
            || text.starts_with("GITHUB_")
            || text.starts_with("PROJR_")
            || text.starts_with("PROJCLI_")
            || text == "QUARTO_PROFILE"
        {
            command.env_remove(key);
        }
    }
    command
        .env_remove(proj::PROJECT_ROOT_ENV)
        .env_remove(proj::RUN_CONTEXT_ENV)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join(".no-global-gitconfig"))
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}
fn proj(root: &Path, args: &[&str]) -> Output {
    command(root)
        .args(["--non-interactive", "--project"])
        .arg(root)
        .args(args)
        .output()
        .unwrap()
}
#[track_caller]
fn success(output: Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or(serde_json::Value::Null)
}
#[track_caller]
fn failure(output: Output) -> String {
    assert!(!output.status.success(), "unexpected success");
    String::from_utf8_lossy(&output.stderr).into_owned()
}
fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut result = BTreeMap::new();
    if !root.exists() {
        return result;
    }
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if path.is_dir() {
            for (child, bytes) in files(&path) {
                result.insert(format!("{name}/{child}"), bytes);
            }
        } else {
            result.insert(name, fs::read(path).unwrap());
        }
    }
    result
}
/// YAML-safe absolute path text.
/// Also drops the Windows verbatim prefix, which Git cannot read.
fn yaml_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix(r"\\?\")
        .unwrap_or(&text)
        .replace('\\', "/")
}

/// A producer analysis that archives `raw-data` to `<temporary>/store`, built
/// once per entry of `versions` (data.csv holds each entry), giving v1.2.4, v1.2.5, ...
fn producer(temporary: &Path, versions: &[&str]) -> (PathBuf, PathBuf) {
    let root = temporary.join("producer");
    let store = temporary.join("store");
    fs::create_dir_all(root.join("input/sub")).unwrap();
    fs::write(root.join("VERSION"), "v1.2.3\n").unwrap();
    fs::write(root.join("input/sub/notes.txt"), "nested").unwrap();
    fs::write(
        root.join("_projr.yml"),
        format!(
            "directories:\n  raw-data: {{path: input}}\n  output: {{path: results}}\nbuild:\n  scripts: []\n  git: false\n  restrictions: {{not_behind_remote: false}}\n  dest: [arch]\nremotes:\n  local:\n    arch:\n      path: {}\n      content: [raw-data]\n      send: {{inspect: file}}\n",
            yaml_path(&store)
        ),
    )
    .unwrap();
    for data in versions {
        fs::write(root.join("input/data.csv"), data).unwrap();
        success(proj(&root, &["build"]));
    }
    (root, store)
}

/// A consumer whose pre hook records whether the fetched input was present.
fn consumer(temporary: &Path, store: &Path, extra: &str) -> PathBuf {
    let root = temporary.join("consumer");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("hook.py"),
        "import os\nwith open('seen.txt', 'w') as f:\n    f.write(str(os.path.exists('input/data.csv')))\n",
    )
    .unwrap();
    fs::write(
        root.join("_projr.yml"),
        format!(
            "directories:\n  raw-data: {{path: input}}\n  output: {{path: results}}\nbuild:\n  scripts: []\n  git: false\n  hooks: {{pre: [hook.py]}}\n{extra}remotes:\n  local:\n    arch: {{path: {}}}\n",
            yaml_path(store)
        ),
    )
    .unwrap();
    root
}
fn record(root: &Path) -> serde_json::Value {
    serde_json::from_slice(&fs::read(root.join(".projr/source/raw-data.json")).unwrap()).unwrap()
}

#[test]
fn source_reads_the_selected_producer_preview_profile_and_keeps_consumer_conflicts() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let producer = base.join("producer");
    let consumer = base.join("consumer");
    fs::create_dir_all(&producer).unwrap();
    fs::create_dir_all(&consumer).unwrap();
    fs::write(producer.join("VERSION"), "v1.2.3\n").unwrap();
    fs::write(
        producer.join("_projr.yml"),
        "directories:\n  output-sample: {path: final}\nbuild: {git: false, scripts: [analysis.py]}\n",
    ).unwrap();
    fs::write(
        producer.join("_projr-sample.yml"),
        "directories:\n  cache-sample: {path: scratch, projr: true}\n",
    )
    .unwrap();
    fs::write(
        producer.join("analysis.py"),
        r#"
import json, os, subprocess
from pathlib import Path

query = subprocess.check_output([
    os.environ["PRODUCER_FIXTURE_BIN"], "--machine", "path", "get",
    "--label", "output-sample", "value.txt"
])
destination = Path(json.loads(query)["result"]["path"])
destination.parent.mkdir(parents=True, exist_ok=True)
destination.write_bytes(Path("fixture-input").read_bytes())
"#,
    )
    .unwrap();
    fs::write(producer.join("fixture-input"), b"first").unwrap();
    fs::create_dir(producer.join("final")).unwrap();
    fs::write(producer.join("final/value.txt"), b"never copied").unwrap();
    fs::write(
        consumer.join("_projr.yml"),
        "directories:\n  raw-data: {path: input}\nbuild:\n  scripts: []\n  git: false\n  hooks: {pre: [see-input.py]}\n  source: sample\nremotes:\n  project:\n    sample:\n      path: ../producer\n      profile: [sample]\n      stage: dev\n      get: {content: {raw-data: output-sample}, cue: if-change}\n",
    ).unwrap();
    fs::write(
        consumer.join("see-input.py"),
        "from pathlib import Path\nPath('seen.txt').write_bytes(Path('input/value.txt').read_bytes())\n",
    ).unwrap();

    assert!(failure(proj(&consumer, &["source"])).contains("no dev build of output-sample"));
    assert!(!consumer.join("input").exists());
    let preview = || {
        success(
            command(&producer)
                .args(["--non-interactive", "build-dev", "--profile", "sample"])
                .env("PRODUCER_FIXTURE_BIN", env!("CARGO_BIN_EXE_proj"))
                .output()
                .unwrap(),
        );
    };
    preview();
    let staged = producer.join("scratch/projr/v1.2.3-1/output-sample/value.txt");
    assert_eq!(fs::read(&staged).unwrap(), b"first");
    let before = files(&producer);
    success(proj(&consumer, &["build"]));
    assert_eq!(fs::read(consumer.join("seen.txt")).unwrap(), b"first");
    assert_eq!(files(&producer), before);
    let saved = record(&consumer);
    assert_eq!(saved["remote"], "project:sample");
    assert_eq!(saved["version"], "v1.2.3-1");
    assert_eq!(saved["from"], "output-sample");

    fs::write(consumer.join("input/value.txt"), b"local edit").unwrap();
    fs::write(producer.join("fixture-input"), b"second").unwrap();
    preview();
    let occupied = producer.join(".projr/build.lock");
    fs::create_dir_all(occupied.parent().unwrap()).unwrap();
    fs::write(&occupied, b"producer writer").unwrap();
    assert!(failure(proj(&consumer, &["source"])).contains("Producer has an active build claim"));
    assert_eq!(fs::read(&occupied).unwrap(), b"producer writer");
    fs::remove_file(occupied).unwrap();
    assert!(failure(proj(&consumer, &["source"])).contains("local changes would be overwritten"));
    assert_eq!(
        fs::read(consumer.join("input/value.txt")).unwrap(),
        b"local edit"
    );
    assert_eq!(record(&consumer), saved);

    success(proj(
        &consumer,
        &[
            "source",
            "--remote",
            "project:sample",
            "--conflict",
            "remote",
        ],
    ));
    assert_eq!(
        fs::read(consumer.join("input/value.txt")).unwrap(),
        b"second"
    );
    assert_eq!(
        fs::read(producer.join("final/value.txt")).unwrap(),
        b"never copied"
    );
}

#[test]
fn dev_producer_rejects_external_staging_and_read_only_destination_roles() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let producer = base.join("producer");
    let consumer = base.join("consumer");
    fs::create_dir_all(&producer).unwrap();
    fs::create_dir_all(&consumer).unwrap();
    fs::create_dir_all(base.join("other/projr/dev/output")).unwrap();
    fs::write(
        base.join("other/projr/dev/output/unrelated.txt"),
        b"untouched",
    )
    .unwrap();
    fs::write(producer.join("_projr.yml"),
        "directories: {output: {path: final}, cache: {path: ../other, projr: true}}\nbuild: {git: false, scripts: []}\n").unwrap();
    let config = "directories: {raw: {path: input}}\nbuild: {git: false, scripts: []}\nremotes:\n  project:\n    sample: {path: ../producer, stage: dev, get: {content: {raw: output}}}\n";
    fs::write(consumer.join("_projr.yml"), config).unwrap();
    let before = files(&base.join("other"));
    assert!(
        failure(proj(&consumer, &["source"]))
            .contains("Producer dev staging must be inside its checkout")
    );
    assert!(!consumer.join("input").exists());
    assert_eq!(files(&base.join("other")), before);
    let publishing = config.replace("scripts: []", "scripts: [], dest: sample");
    fs::write(consumer.join("_projr.yml"), publishing).unwrap();
    assert!(
        failure(proj(&consumer, &["build"])).contains("cannot publish to a read-only producer")
    );
}

#[test]
fn producer_dev_accepts_native_release_version_staging_and_protects_all_destinations() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let producer = base.join("producer");
    let consumer = base.join("consumer");
    let staged = producer.join(".projr/v1.2.3/reports");
    fs::create_dir_all(&staged).unwrap();
    fs::create_dir_all(&consumer).unwrap();
    fs::write(staged.join("value.txt"), b"native stage").unwrap();
    fs::write(producer.join("VERSION"), b"v1.2.3\n").unwrap();
    fs::write(
        producer.join("_projr.yml"),
        "directories: {docs: {path: ../producer/reports}}\n",
    )
    .unwrap();
    let config = "
directories:
  raw: {path: input}
  raw-other: {path: ../producer/input}
  docs: {path: docs}
build:
  source: [first, second]
remotes:
  project:
    first: {path: ../producer, stage: dev, get: {content: {raw: docs}}}
    second: {path: ../other, stage: dev, get: {content: {raw-other: docs}}}
";
    fs::write(consumer.join("_projr.yml"), config).unwrap();
    let before = files(&producer);
    assert!(failure(proj(&consumer, &["source"])).contains("destination overlaps the producer"));
    assert_eq!(files(&producer), before);
    assert!(!consumer.join("input").exists());
    assert!(
        failure(proj(
            &consumer,
            &["source", "--remote", "first", "--label", "docs"]
        ))
        .contains("only fetch to a declared raw directory")
    );
    success(proj(&consumer, &["source", "--remote", "first"]));
    assert_eq!(
        fs::read(consumer.join("input/value.txt")).unwrap(),
        b"native stage"
    );
    assert_eq!(files(&producer), before);
    let other = base.join("other");
    let other_stage = other.join(".projr/v2.0.0-1/docs");
    fs::create_dir_all(&other_stage).unwrap();
    fs::write(other.join("VERSION"), b"v2.0.0-1\n").unwrap();
    fs::write(
        other.join("_projr.yml"),
        "directories: {docs: {path: docs}}\n",
    )
    .unwrap();
    fs::write(other_stage.join("other.txt"), b"other source").unwrap();
    let error = failure(proj(&consumer, &["source", "--cue", "if-empty"]));
    assert!(
        error.contains("destination overlaps the producer"),
        "{error}"
    );
    assert_eq!(files(&producer), before);

    let original_config = fs::read(producer.join("_projr.yml")).unwrap();
    fs::write(
        producer.join("_projr.yml"),
        "directories: {docs: {path: output}, output: {path: results}}\n",
    )
    .unwrap();
    fs::create_dir(producer.join(".projr/v1.2.3/output")).unwrap();
    assert!(
        failure(proj(&consumer, &["source", "--remote", "first"]))
            .contains("native docs path overlaps another staged output")
    );
    fs::write(producer.join("_projr.yml"), original_config).unwrap();
    #[cfg(unix)]
    {
        let unused = base.join("unused");
        std::os::unix::fs::symlink(&unused, producer.join("reports")).unwrap();
        success(proj(&consumer, &["source", "--remote", "first"]));
        assert!(!unused.exists());

        let parked = base.join("producer-offline");
        fs::rename(&producer, &parked).unwrap();
        std::os::unix::fs::symlink(&unused, &producer).unwrap();
        let disjoint = config.replace("../producer/input", "other-input");
        fs::write(consumer.join("_projr.yml"), &disjoint).unwrap();
        success(proj(&consumer, &["source", "--cue", "if-empty"]));
        assert_eq!(
            fs::read(consumer.join("other-input/other.txt")).unwrap(),
            b"other source"
        );
        assert!(!unused.exists());
        fs::remove_file(&producer).unwrap();
        fs::rename(parked, &producer).unwrap();

        let child = producer.join("child");
        fs::create_dir(&child).unwrap();
        std::os::unix::fs::symlink(child, base.join("producer-alias")).unwrap();
        let linked = config.replace(
            "path: ../producer, stage",
            "path: ../producer-alias/.., stage",
        );
        fs::write(consumer.join("_projr.yml"), linked).unwrap();
        assert!(
            failure(proj(&consumer, &["source", "--cue", "if-empty"]))
                .contains("destination overlaps the producer")
        );
        assert!(!producer.join("input").exists());
        fs::write(consumer.join("_projr.yml"), &disjoint).unwrap();

        let external = base.join("external.yml");
        fs::rename(producer.join("_projr.yml"), &external).unwrap();
        std::os::unix::fs::symlink(external, producer.join("_projr.yml")).unwrap();
        success(proj(
            &consumer,
            &["source", "--remote", "first", "--cue", "if-empty"],
        ));
        assert!(
            failure(proj(&consumer, &["source", "--remote", "first"]))
                .to_ascii_lowercase()
                .contains("symlink")
        );
    }
}

#[test]
fn production_builds_fetch_before_hooks_and_keep_inputs_after_a_failure() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (producer, store) = producer(&base, &["abc"]);
    let root = consumer(&base, &store, "  source: arch\n");
    success(proj(&root, &["build"]));
    assert_eq!(files(&root.join("input")), files(&producer.join("input")));
    assert_eq!(fs::read_to_string(root.join("seen.txt")).unwrap(), "True");
    let fetched = record(&root);
    assert_eq!(fetched["remote"], "local:arch");
    assert_eq!(fetched["version"], "v1.2.4");
    assert_eq!(
        fetched["files"]["data.csv"],
        format!("{:x}", md5::compute(b"abc"))
    );
    // The fetched inputs are this build's recorded inputs.
    assert!(
        root.join(".projr/manifests/raw-data/versions.csv")
            .is_file()
    );

    // build cue defaults to if-empty: a folder with files is left alone, offline.
    fs::write(root.join("input/data.csv"), "edited").unwrap();
    let moved = base.join("store-away");
    fs::rename(&store, &moved).unwrap();
    success(proj(&root, &["build"]));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"edited");
    fs::rename(&moved, &store).unwrap();

    // With if-change, a local edit since the last fetch stops the build before hooks.
    fs::remove_file(root.join("seen.txt")).unwrap();
    let config = fs::read_to_string(root.join("_projr.yml")).unwrap();
    fs::write(
        root.join("_projr.yml"),
        config.replace("  source: arch\n", "  source: {arch: {cue: if-change}}\n"),
    )
    .unwrap();
    let error = failure(proj(&root, &["build"]));
    assert!(
        error.contains("local changes would be overwritten or deleted: data.csv"),
        "{error}"
    );
    assert!(!root.join("seen.txt").exists(), "hooks did not run");
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"edited");

    // A failing build keeps the inputs it fetched (projr), with their record.
    fs::write(root.join("_projr.yml"), &config).unwrap();
    fs::write(root.join("hook.py"), "raise SystemExit(3)\n").unwrap();
    fs::remove_dir_all(root.join("input")).unwrap();
    fs::remove_dir_all(root.join(".projr/source")).unwrap();
    failure(proj(&root, &["build"]));
    assert_eq!(files(&root.join("input")), files(&producer.join("input")));
    assert_eq!(record(&root)["version"], "v1.2.4");
}

#[test]
fn development_builds_fetch_only_with_dev_source() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_producer, store) = producer(&base, &["abc"]);
    let root = consumer(&base, &store, "  source: arch\n");
    success(proj(&root, &["build-dev"]));
    assert!(
        !root.join("input").exists(),
        "decision D3: no fetch by default"
    );
    let config = fs::read_to_string(root.join("_projr.yml")).unwrap();
    fs::write(
        root.join("_projr.yml"),
        format!("{config}dev:\n  source: true\n"),
    )
    .unwrap();
    success(proj(&root, &["build-dev"]));
    // Previews restore root files such as the hook's note, but not fetched inputs.
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
    assert_eq!(record(&root)["version"], "v1.2.4");
}

fn previous_destination(
    root: &Path,
    provider: &str,
    title: &str,
    definition: &str,
    resolved: &str,
) {
    fs::create_dir_all(root.join(".projr")).unwrap();
    fs::write(
        root.join(".projr/BUILDLOG.md"),
        format!(
            r#"## v1.0.0: Release

**Metadata**

**`projr` config**

```yaml
remotes:
  {provider}:
    {title}: {{{definition}}}
```

**Resolved archive destinations**

```yaml
{provider}:
  {title}: {{{resolved}}}
```
"#
        ),
    )
    .unwrap();
}

#[test]
fn pinned_source_follows_a_changed_archive_before_hooks_and_on_demand() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, first) = producer(&base.join("study-a"), &["first"]);
    let (_, second) = producer(&base.join("study-b"), &["second"]);
    let source = "  source: {arch: {version: '1.2.4', cue: if-change}}\n";
    for mode in ["manual", "automatic"] {
        let root = consumer(&base.join(mode), &first, source);
        if mode == "manual" {
            // An old build's recorded destination must not hide the new registration.
            let path = yaml_path(&first);
            previous_destination(
                &root,
                "local",
                "arch",
                &format!("path: {path}"),
                &format!("destination: {path}"),
            );
        }
        success(proj(&root, &["source"]));
        let old = record(&root);
        assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"first");
        let yaml = root.join("_projr.yml");
        let config = fs::read_to_string(&yaml).unwrap();
        fs::write(
            &yaml,
            config.replace(&yaml_path(&first), &yaml_path(&second)),
        )
        .unwrap();
        fs::write(
            root.join("hook.py"),
            "assert open('input/data.csv').read() == 'second'\n",
        )
        .unwrap();
        if mode == "manual" {
            let value = success(proj(&root, &["--machine", "source"]));
            assert_eq!(value["result"]["source"]["labels"][0]["status"], "update");
        }
        success(proj(&root, &["build"]));
        assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"second");
        let new = record(&root);
        assert_eq!(new["version"], old["version"]);
        assert_ne!(new["source_id"], old["source_id"]);
        assert!(!new.to_string().contains("study-b"));
    }
}

#[test]
fn source_archive_inside_a_switched_pin_survives_manual_and_build_sync() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, inner) = producer(&base.join("inner"), &["inner"]);
    let (outer, store) = producer(&base.join("outer"), &[]);
    copy(&inner, &outer.join("input/arch"));
    success(proj(&outer, &["build"]));
    let root = consumer(
        &base,
        &store,
        "  source: {arch: {version: '1.2.4', cue: if-change}}\n",
    );
    success(proj(&root, &["source"]));
    assert_eq!(files(&root.join("input/arch")), files(&inner));
    let input = files(&root.join("input"));
    let records = files(&root.join(".projr/source"));
    let yaml = root.join("_projr.yml");
    let config = fs::read_to_string(&yaml).unwrap();
    fs::write(yaml, config.replace(&yaml_path(&store), "input/arch")).unwrap();
    for command in ["source", "build"] {
        let output = proj(&root, &[command]);
        assert_eq!(files(&root.join("input")), input);
        assert_eq!(files(&root.join(".projr/source")), records);
        assert!(!root.join("seen.txt").exists());
        let error = failure(output);
        assert!(error.contains("overlap local archives"), "{error}");
    }
}

#[cfg(unix)]
#[test]
fn switching_a_pin_to_a_linked_archive_label_preserves_payload_and_record() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, inner) = producer(&base.join("inner"), &["original"]);
    let (outer, store) = producer(&base.join("outer"), &[]);
    // The new manifest matches the top-level files. Only the old nested copy
    // needs deletion, so the planner never downloads the new payload.
    fs::write(outer.join("input/data.csv"), "original").unwrap();
    copy(&inner.join("raw-data"), &outer.join("input/payload"));
    success(proj(&outer, &["build"]));
    let root = consumer(
        &base,
        &store,
        "  source: {arch: {version: '1.2.4', cue: if-change}}\n",
    );
    success(proj(&root, &["source"]));
    let input = files(&root.join("input"));
    let records = files(&root.join(".projr/source"));
    let yaml = root.join("_projr.yml");
    let config = fs::read_to_string(&yaml).unwrap();
    fs::create_dir(root.join("copy")).unwrap();
    fs::write(root.join("copy/keep"), "present").unwrap();
    let label = inner.join("raw-data");
    let archive = files(&label);
    let nested = root.join("input/payload");
    let switched = config.replace(&yaml_path(&store), &yaml_path(&inner));
    fs::write(root.join("VERSION"), "v1.2.4\n").unwrap();
    // A skipped producer label can still point into another label's install.
    let mapped = config
        .replace("  output:", "  raw-copy: {path: copy}\n  output:")
        .replace(
            "  source: {arch: {",
            "  source: {other: {content: {raw-copy: raw-data}, cue: if-empty}, arch: {content: [raw-data],",
        );
    for (link, payload) in [
        (label.join("v1.2.4"), nested.join("v1.2.4")),
        (label.clone(), nested.clone()),
    ] {
        let backup = base.join("original");
        fs::rename(&link, &backup).unwrap();
        std::os::unix::fs::symlink(&payload, &link).unwrap();
        assert_eq!(files(&label), archive);
        fs::write(&yaml, &switched).unwrap();
        for args in [
            &["source"][..],
            &["build"],
            &["restore", "--destination", "local:arch", "--clear"],
            &[
                "get",
                "local",
                "--remote",
                "arch",
                "--label",
                "raw-data",
                "--out",
                "downloads",
            ],
        ] {
            let error = failure(proj(&root, args));
            assert!(error.contains("symbolic links"), "{error}");
            assert_eq!(files(&root.join("input")), input);
            assert_eq!(files(&root.join(".projr/source")), records);
            assert!(!root.join("seen.txt").exists());
            assert!(!root.join("downloads").exists());
        }

        fs::write(
            &yaml,
            format!("{mapped}    other: {{path: {}}}\n", yaml_path(&inner)),
        )
        .unwrap();
        let error = failure(proj(&root, &["source"]));
        assert!(error.contains("symbolic links"), "{error}");
        assert_eq!(files(&root.join("input")), input);
        assert_eq!(files(&root.join(".projr/source")), records);
        assert_eq!(files(&label), archive);
        fs::remove_file(&link).unwrap();
        fs::rename(&backup, &link).unwrap();
    }
    for (settings, relative) in [
        ("structure: latest", "raw-data-empty"),
        ("structure: archive", "raw-data/v1.2.4-empty"),
        ("path-append-label: false", "v1.2.4"),
    ] {
        let link = inner.join(relative);
        std::os::unix::fs::symlink(&nested, &link).unwrap();
        fs::write(
            &yaml,
            switched.replace("arch: {path:", &format!("arch: {{{settings}, path:")),
        )
        .unwrap();
        let error = failure(proj(&root, &["source"]));
        assert!(error.contains("symbolic links"), "{error}");
        assert_eq!(files(&root.join("input")), input);
        assert_eq!(files(&root.join(".projr/source")), records);
        fs::remove_file(link).unwrap();
    }
    // An unrelated version outside the install can coexist with the selected pin.
    std::os::unix::fs::symlink(store.join("raw-data/v1.2.4"), label.join("v1.2.3")).unwrap();
    fs::write(&yaml, switched).unwrap();
    success(proj(&root, &["source"]));
    assert!(!nested.exists());
    assert_eq!(files(&root.join("input")), files(&label.join("v1.2.4")));
}

#[test]
fn build_protects_the_pinned_archive_from_output_clearing_and_promotion() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["original", "later"]);
    fs::remove_file(store.join("VERSION")).unwrap();
    for (index, (policy, archive)) in [
        ("pre", "results/store"),
        ("post", "results/store"),
        ("never", "results/store"),
        #[cfg(unix)]
        ("pre", "results/required/../../store"),
    ]
    .into_iter()
    .enumerate()
    {
        let root = consumer(
            &base.join(index.to_string()),
            Path::new(archive),
            &format!("  source: {{arch: {{version: '1.2.4'}}}}\n  clear-output: {policy}\n"),
        );
        fs::create_dir_all(root.join("results/required")).unwrap();
        copy(&store, &root.join(archive));
        fs::write(root.join("analysis.py"), "pass\n").unwrap();
        let yaml = root.join("_projr.yml");
        let config = fs::read_to_string(&yaml).unwrap();
        fs::write(
            yaml,
            config.replace("scripts: []", "scripts: [analysis.py]"),
        )
        .unwrap();
        for populated in [false, true] {
            if populated {
                fs::create_dir(root.join("input")).unwrap();
                fs::write(root.join("input/data.csv"), "local").unwrap();
                success(proj(&root, &["source", "--cue", "if-empty"]));
            }
            let error = failure(proj(&root, &["build"]));
            assert!(error.contains("overlap local archives"), "{error}");
            assert_eq!(files(&root.join(archive)), files(&store));
            if populated {
                assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"local");
            } else {
                assert!(!root.join("input").exists());
            }
            assert!(!root.join(".projr/source").exists());
            assert!(!root.join("seen.txt").exists());
        }
    }
}

#[cfg(unix)]
#[test]
fn skipped_source_protects_directories_traversed_by_the_archive_symlink() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["original"]);
    let root = consumer(
        &base,
        Path::new("alias"),
        "  source: arch\n  clear-output: pre\n",
    );
    fs::create_dir_all(root.join("results/required")).unwrap();
    copy(&store, &root.join("store"));
    let alias = root.join("alias");
    std::os::unix::fs::symlink("results/required/../../store", &alias).unwrap();
    assert_eq!(files(&alias), files(&store));
    fs::create_dir(root.join("input")).unwrap();
    fs::write(root.join("input/data.csv"), "local").unwrap();
    fs::write(root.join("analysis.py"), "pass\n").unwrap();
    let yaml = root.join("_projr.yml");
    let config = fs::read_to_string(&yaml).unwrap();
    fs::write(
        yaml,
        config.replace("scripts: []", "scripts: [analysis.py]"),
    )
    .unwrap();

    let result = proj(&root, &["build"]);
    assert_eq!(files(&alias), files(&store));
    let error = failure(result);
    assert!(error.contains("symlink"), "{error}");
    assert!(!root.join("seen.txt").exists());
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"local");
}

#[test]
fn unrelated_build_uuid_keeps_a_source_only_archive_home_relative() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (producer, _) = producer(&base, &["original"]);
    let root = consumer(
        &base,
        Path::new("~/store"),
        "  source: {arch: {cue: if-change}}\n",
    );
    for _ in 0..2 {
        success(
            command(&root)
                .env("HOME", &base)
                .args(["--non-interactive", "build"])
                .output()
                .unwrap(),
        );
        assert_eq!(files(&root.join("input")), files(&producer.join("input")));
        assert_eq!(record(&root)["version"], "v1.2.4");
    }
}

#[test]
fn build_protects_a_literal_tilde_archive_when_populated_input_skips_fetch() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let home = base.join("home");
    fs::create_dir(&home).unwrap();
    let root = consumer(
        &base,
        Path::new("~/saved/@uuid"),
        "  source: arch\n  clear-output: pre\n",
    );
    let build = || {
        command(&root)
            .env("HOME", &home)
            .args(["--non-interactive", "build"])
            .output()
            .unwrap()
    };
    let yaml = root.join("_projr.yml");
    let config = fs::read_to_string(&yaml).unwrap();
    fs::create_dir(root.join("input")).unwrap();
    fs::write(root.join("input/data.csv"), "original").unwrap();
    fs::write(root.join("VERSION"), "v1.2.3\n").unwrap();
    fs::write(
        &yaml,
        "directories:
  raw-data: {path: input}
  output: {path: results}
build:
  scripts: []
  git: false
  dest: [arch]
  restrictions: {not_behind_remote: false}
remotes:
  local:
    arch: {path: ~/saved/@uuid, content: [raw-data], send: {inspect: file}}
",
    )
    .unwrap();
    success(build());
    let archive = root.join("~/saved");
    let before = files(&archive);
    assert!(before.iter().any(|(path, bytes)| {
        path.ends_with("/raw-data/v1.2.4/data.csv") && bytes.as_slice() == b"original"
    }));

    fs::write(root.join("input/data.csv"), "edited").unwrap();
    fs::write(root.join("analysis.py"), "pass\n").unwrap();
    fs::write(
        yaml,
        config
            .replace("path: results", "path: ~/saved")
            .replace("scripts: []", "scripts: [analysis.py]"),
    )
    .unwrap();
    let result = build();
    assert_eq!(files(&archive), before);
    let error = failure(result);
    assert!(error.contains("overlap local archives"), "{error}");
    assert!(!root.join("seen.txt").exists());
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"edited");
}

#[cfg(unix)]
#[test]
fn source_staging_cannot_create_a_missing_archive_version_directory_before_dotdot() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["original"]);
    fs::remove_file(store.join("VERSION")).unwrap();
    let root = consumer(&base, &store, "  source: {arch: {version: '1.2.4'}}\n");
    let yaml = root.join("_projr.yml");
    let config = fs::read_to_string(&yaml).unwrap();
    fs::write(
        yaml,
        config.replace(
            "path: input}",
            "path: ../store/VERSION/../../consumer/input}",
        ),
    )
    .unwrap();
    for command in ["source", "build"] {
        let error = failure(proj(&root, &[command]));
        assert!(error.contains("overlap local archives"), "{error}");
        assert!(!store.join("VERSION").exists());
        assert!(!root.join("input").exists());
        assert!(!root.join(".projr/source").exists());
        assert!(!root.join("seen.txt").exists());
    }
}

#[test]
fn source_archive_rejects_equal_and_nested_install_paths_even_with_overwrite() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["original"]);
    let root = consumer(
        &base,
        Path::new("input/arch"),
        "  source: {arch: {cue: always, conflict: remote}}\n",
    );
    copy(&store, &root.join("input/arch"));
    let input = files(&root.join("input"));
    let yaml = root.join("_projr.yml");
    let config = fs::read_to_string(&yaml).unwrap();
    for path in ["input", "input/arch", "input/arch/raw-data"] {
        fs::write(
            &yaml,
            config.replace("path: input}", &format!("path: {path}}}")),
        )
        .unwrap();
        for args in [&["source", "--cue", "always"][..], &["build"]] {
            let error = failure(proj(&root, args));
            assert!(error.contains("overlap local archives"), "{error}");
            assert_eq!(files(&root.join("input")), input);
            assert!(!root.join(".projr/source").exists());
            assert!(!root.join("seen.txt").exists());
        }
    }
}

#[test]
fn source_archive_protects_recorded_paths_from_other_labels_even_when_present() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["original"]);
    let root = consumer(
        &base,
        Path::new("saved-@version"),
        "  source:\n    arch: {content: {raw-copy: raw-data}, cue: if-empty}\n    other: {content: [raw-data], cue: always, conflict: remote}\n",
    );
    copy(&store, &root.join("input/arch"));
    fs::create_dir(root.join("copy")).unwrap();
    fs::write(root.join("copy/keep"), "present").unwrap();
    previous_destination(
        &root,
        "local",
        "arch",
        "path: saved-@version",
        "destination: input/arch",
    );
    let yaml = root.join("_projr.yml");
    let config = fs::read_to_string(&yaml)
        .unwrap()
        .replace("  output:", "  raw-copy: {path: copy}\n  output:");
    fs::write(yaml, format!("{config}    other: {{path: ../store}}\n")).unwrap();
    for args in [&["build"][..], &["source", "--conflict", "remote"]] {
        let error = failure(proj(&root, args));
        assert!(error.contains("overlap local archives"), "{error}");
        assert_eq!(files(&root.join("input/arch")), files(&store));
        assert!(!root.join("input/data.csv").exists());
        assert_eq!(fs::read(root.join("copy/keep")).unwrap(), b"present");
        assert!(!root.join(".projr/source").exists());
        assert!(!root.join("seen.txt").exists());
    }
}

#[test]
fn pinned_source_checks_the_expanded_path_when_the_template_stays_the_same() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let root = consumer(
        &base,
        Path::new("../study-@version/store"),
        "  source: {arch: {version: '1.2.4', cue: if-change}}\n",
    );
    for version in ["v6.0.0", "v6.0.1"] {
        producer(&base.join(format!("study-{version}")), &[version]);
        fs::write(root.join("VERSION"), version).unwrap();
        success(proj(&root, &["source"]));
        assert_eq!(record(&root)["version"], "v1.2.4");
        assert_eq!(
            fs::read(root.join("input/data.csv")).unwrap(),
            version.as_bytes()
        );
    }
}

#[test]
fn pinned_source_records_the_selected_build_when_the_label_was_published_earlier() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (producer, store) = producer(&base, &["original"]);
    let yaml = producer.join("_projr.yml");
    let config = fs::read_to_string(&yaml)
        .unwrap()
        .replace("content: [raw-data]", "content: [output]");
    fs::write(yaml, config).unwrap();
    success(proj(&producer, &["build"]));

    let root = consumer(
        &base,
        &store,
        "  source: {arch: {version: '1.2.5', cue: if-change}}\n",
    );
    let args = [
        "--machine",
        "source",
        "--remote",
        "arch",
        "--label",
        "raw-data",
        "--version",
        "1.2.5",
    ];
    let first = success(proj(&root, &args));
    assert_eq!(files(&root.join("input")), files(&producer.join("input")));
    assert_eq!(record(&root)["version"], "v1.2.5");
    assert_eq!(first["result"]["source"]["labels"][0]["version"], "v1.2.5");
    fs::rename(store, base.join("offline")).unwrap();
    let repeat = success(proj(&root, &args));
    assert_eq!(repeat["result"]["source"]["labels"][0]["status"], "pinned");
    success(proj(&root, &["build"]));
    let log = fs::read_to_string(root.join(".projr/BUILDLOG.md")).unwrap();
    assert!(log.contains(r#""version": "v1.2.5""#));
    fs::write(root.join("input/data.csv"), "edited").unwrap();
    failure(proj(&root, &args));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"edited");
}

#[test]
fn pinned_source_refreshes_legacy_records_once_and_keeps_edit_detection() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["original"]);
    let root = consumer(
        &base,
        &store,
        "  source: {arch: {version: '1.2.4', cue: if-change}}\n",
    );
    success(proj(&root, &["source"]));
    let mut old = record(&root);
    old.as_object_mut().unwrap().remove("source_id");
    fs::write(root.join(".projr/source/raw-data.json"), old.to_string()).unwrap();
    let offline = base.join("offline");
    fs::rename(&store, &offline).unwrap();
    failure(proj(&root, &["source"]));
    assert_eq!(record(&root), old);
    fs::rename(&offline, &store).unwrap();
    let value = success(proj(&root, &["--machine", "source"]));
    assert_eq!(value["result"]["source"]["labels"][0]["status"], "current");
    assert!(record(&root)["source_id"].is_string());
    fs::rename(store, offline).unwrap();
    let value = success(proj(&root, &["--machine", "source"]));
    assert_eq!(value["result"]["source"]["labels"][0]["status"], "pinned");
    fs::write(root.join("input/data.csv"), b"local").unwrap();
    failure(proj(&root, &["source"]));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"local");
}

#[test]
fn pinned_archive_only_needs_checkout_version_for_a_version_placeholder() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_producer, store) = producer(&base, &["abc", "xyz"]);
    let args = ["source", "--remote", "local:arch", "--version", "1.2.4"];
    let root = consumer(&base, &store, "");
    fs::write(root.join("VERSION"), "v1.2").unwrap();
    success(proj(&root, &args));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
    assert_eq!(fs::read(root.join("VERSION")).unwrap(), b"v1.2");
    fs::rename(&store, base.join("v2.0.0")).unwrap();
    let root = consumer(&base.join("templated"), &base.join("@version"), "");
    fs::write(root.join("VERSION"), "v1.2").unwrap();
    let error = failure(proj(&root, &args));
    assert!(error.contains("VERSION"), "{error}");
    fs::write(root.join("VERSION"), "v2.0.0").unwrap();
    success(proj(&root, &args));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
}

#[test]
fn versions_pin_or_follow_and_proj_source_resolves_conflicts() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_producer, store) = producer(&base, &["abc", "xyz"]);
    let root = consumer(
        &base,
        &store,
        "  source:\n    arch: {version: \"1.2.4\", cue: if-change}\n",
    );
    success(proj(&root, &["build"]));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
    // A pinned build already in place needs no network access.
    let moved = base.join("store-away");
    fs::rename(&store, &moved).unwrap();
    success(proj(&root, &["build"]));
    fs::rename(&moved, &store).unwrap();
    let log = fs::read_to_string(root.join(".projr/BUILDLOG.md")).unwrap();
    let source_blocks: Vec<_> = log
        .split("**Raw-input sources**")
        .skip(1)
        .map(|rest| {
            rest.split_once("```yaml\n")
                .unwrap()
                .1
                .split_once("\n```")
                .unwrap()
                .0
        })
        .map(|block| serde_yaml::from_str::<serde_json::Value>(block).unwrap())
        .collect();
    assert_eq!(source_blocks.len(), 2);
    for block in &source_blocks {
        assert_eq!(block["raw-data"]["version"], "v1.2.4");
        assert_eq!(block["raw-data"]["remote"], "local:arch");
    }
    assert_eq!(source_blocks[0]["raw-data"]["status"], "pinned");

    // A major version follows the newest completed build within it.
    let value = success(proj(&root, &["--machine", "source", "--version", "1"]));
    let label = &value["result"]["source"]["labels"][0];
    assert_eq!(label["status"], "update");
    assert_eq!(label["version"], "v1.2.5");
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"xyz");
    let error = failure(proj(&root, &["source", "--version", "1.3"]));
    assert!(
        error.contains("has no completed build matching version 1.3"),
        "{error}"
    );
    let error = failure(proj(&root, &["source", "--version", "1.2.3.4"]));
    assert!(error.contains("--version must be latest"), "{error}");

    // Local changes since the last fetch: error, keep or replace. Nothing
    // changes until every label is checked.
    fs::write(root.join("input/data.csv"), "mine").unwrap();
    fs::write(root.join("input/extra.txt"), "local only").unwrap();
    let error = failure(proj(&root, &["source", "--version", "1.2.4"]));
    assert!(
        error.contains("local changes would be overwritten"),
        "{error}"
    );
    assert!(error.contains("data.csv, extra.txt"), "{error}");
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"mine");
    let value = success(proj(
        &root,
        &[
            "--machine",
            "source",
            "--version",
            "1.2.4",
            "--conflict",
            "local",
        ],
    ));
    assert_eq!(value["result"]["source"]["labels"][0]["kept"], 2);
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"mine");
    assert_eq!(
        record(&root)["kept"],
        serde_json::json!(["data.csv", "extra.txt"])
    );
    success(proj(
        &root,
        &["source", "--version", "1.2.4", "--conflict", "remote"],
    ));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
    assert!(
        !root.join("input/extra.txt").exists(),
        "sync-diff removes extras"
    );
    // download-missing adds files without touching existing ones.
    fs::remove_file(root.join("input/sub/notes.txt")).unwrap();
    fs::write(root.join("input/data.csv"), "mine").unwrap();
    success(proj(
        &root,
        &[
            "source",
            "--strategy",
            "download-missing",
            "--conflict",
            "error",
            "--version",
            "1.2.4",
        ],
    ));
    assert_eq!(
        fs::read(root.join("input/sub/notes.txt")).unwrap(),
        b"nested"
    );
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"mine");

    // proj source holds the build writer claim.
    fs::write(root.join(".projr/build.lock"), "held").unwrap();
    let error = failure(proj(&root, &["source", "--conflict", "remote"]));
    assert!(error.contains("another build or restore"), "{error}");
    let error = failure(proj(&root, &["source", "--cue", "never"]));
    assert!(error.contains("another build or restore"), "{error}");
    fs::remove_file(root.join(".projr/build.lock")).unwrap();
}

#[test]
fn discovery_names_the_single_publisher_and_propagates_listing_errors() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (producer, store) = producer(&base, &["abc"]);
    let root = consumer(&base, &store, "");
    let config = fs::read_to_string(root.join("_projr.yml")).unwrap();
    let missing = base.join("never-published");
    fs::write(
        root.join("_projr.yml"),
        format!("{config}    other: {{path: {}}}\n", yaml_path(&missing)),
    )
    .unwrap();
    // An unpublished remote is skipped; the one that published raw-data supplies it.
    let value = success(proj(&root, &["--machine", "source"]));
    assert_eq!(
        value["result"]["source"]["labels"][0]["remote"],
        "local:arch"
    );
    assert_eq!(files(&root.join("input")), files(&producer.join("input")));

    // Decision D5: a remote that cannot be listed is an error, not "not published".
    fs::create_dir_all(&missing).unwrap();
    fs::write(missing.join("manifest.csv"), "not,a,manifest\n\"broken").unwrap();
    fs::write(missing.join("VERSION"), "v1.0.0\n").unwrap();
    let skipped = success(proj(&root, &["--machine", "source", "--cue", "never"]));
    assert_eq!(skipped["result"]["source"]["labels"], serde_json::json!([]));
    let error = failure(proj(&root, &["source"]));
    assert!(error.contains("Cannot list local:other"), "{error}");

    // Two publishers need --remote.
    fs::remove_dir_all(&missing).unwrap();
    copy(&store, &missing);
    let error = failure(proj(&root, &["source"]));
    assert!(
        error.contains("raw-data is published by local:arch and local:other"),
        "{error}"
    );
    success(proj(&root, &["source", "--remote", "local:other"]));
    assert_eq!(record(&root)["remote"], "local:other");

    // A later output-only build does not retire the earlier raw-data publisher.
    let yaml = producer.join("_projr.yml");
    let settings = fs::read_to_string(&yaml)
        .unwrap()
        .replace("content: [raw-data]", "content: [output]");
    fs::write(yaml, settings).unwrap();
    success(proj(&producer, &["build"]));
    let pin = ["source", "--label", "raw-data", "--version", "1.2.4"];
    let before = record(&root);
    for args in [&pin[..], &["source"][..]] {
        let error = failure(proj(&root, args));
        assert!(
            error.contains("raw-data is published by local:arch and local:other"),
            "{error}"
        );
        assert_eq!(record(&root), before);
    }
    // The output mapping first appears in v1.2.5. CLI pins override get.version.
    let later = config.replace(
        "arch: {",
        "arch: {get: {version: '1.2.5', content: {raw-data: output}}, ",
    );
    fs::write(
        root.join("_projr.yml"),
        format!("{later}    other: {{path: {}}}\n", yaml_path(&missing)),
    )
    .unwrap();
    success(proj(&root, &pin));
    assert_eq!(record(&root)["remote"], "local:other");
    fs::write(root.join("_projr.yml"), config).unwrap();
    success(proj(&root, &pin));
    assert_eq!(record(&root)["remote"], "local:arch");
}

#[test]
fn discovery_reuses_only_matching_sole_publisher_pins() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["abc"]);
    let root = consumer(&base, &store, "");
    let pin = [
        "--machine",
        "source",
        "--label",
        "raw-data",
        "--version",
        "1.2.4",
    ];
    let implicit = ["source", "--version", "1.2.4"];
    success(proj(&root, &implicit));
    fs::rename(&store, base.join("offline")).unwrap();
    let status = |args: &[&str]| {
        success(proj(&root, args))["result"]["source"]["labels"][0]["status"].clone()
    };
    assert_eq!(status(&pin), "pinned");
    let yaml = root.join("_projr.yml");
    let config = fs::read_to_string(&yaml)
        .unwrap()
        .replace("arch: {", "arch: {get: {version: '1.2.4'}, ");
    fs::write(&yaml, &config).unwrap();
    assert_eq!(status(&pin[..4]), "pinned");
    failure(proj(&root, &["source", "--version", "latest"]));
    fs::write(
        &yaml,
        config.replace("get: {", "get: {content: {raw-data: output}, "),
    )
    .unwrap();
    failure(proj(&root, &pin));
    fs::rename(base.join("offline"), &store).unwrap();
    let saved = record(&root);
    let error = failure(proj(&root, &implicit));
    assert!(
        error.contains("No registered remote has published"),
        "{error}"
    );
    assert_eq!(record(&root), saved);
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
    fs::rename(&store, base.join("offline")).unwrap();
    fs::write(
        &yaml,
        config.replace(&yaml_path(&store), &yaml_path(&base.join("other"))),
    )
    .unwrap();
    failure(proj(&root, &pin));
    let error = failure(proj(&root, &implicit));
    assert!(
        error.contains("No registered remote has published"),
        "{error}"
    );
    fs::write(&yaml, &config).unwrap();
    fs::write(root.join("input/data.csv"), "edit").unwrap();
    failure(proj(&root, &pin));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"edit");
}

#[test]
fn exact_source_pin_reads_manifest_without_latest_marker() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["abc"]);
    let root = consumer(&base, &store, "");
    fs::remove_file(store.join("VERSION")).unwrap();
    success(proj(
        &root,
        &["source", "--remote", "arch", "--version", "1.2.4"],
    ));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
    failure(proj(
        &root,
        &["source", "--remote", "arch", "--version", "latest"],
    ));
    failure(proj(
        &root,
        &["source", "--remote", "arch", "--version", "1.2.5"],
    ));
    fs::remove_file(root.join(".projr/source/raw-data.json")).unwrap();
    success(proj(&root, &["source", "--version", "1.2.4"]));
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy(&path, &target);
        } else {
            fs::copy(&path, &target).unwrap();
        }
    }
}

#[test]
fn configuration_is_validated_and_profile_layers_replace_build_source() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_producer, store) = producer(&base, &["abc"]);
    let root = consumer(&base, &store, "  source: arch\n");
    let config = fs::read_to_string(root.join("_projr.yml")).unwrap();
    for (source, expected) in [
        ("{arch: {version: 1.2}}", "must be a string"),
        (
            "{arch: {version: \"1.2.3.4\"}}",
            "must be latest or an x, x.y or x.y.z",
        ),
        ("{arch: {cue: sometimes}}", "cue must be one of"),
        ("{arch: {path: elsewhere}}", "only accepts content, version"),
        ("[cue]", "options belong in a mapping"),
        (
            "{arch: {content: [output]}}",
            "must name declared raw directories",
        ),
        ("missing", "not declared under remotes"),
        ("[arch, local:arch]", "more than once"),
    ] {
        fs::write(
            root.join("_projr.yml"),
            config.replace("  source: arch\n", &format!("  source: {source}\n")),
        )
        .unwrap();
        let error = failure(proj(&root, &["build"]));
        assert!(error.contains(expected), "{source}: {error}");
    }
    fs::write(
        root.join("_projr.yml"),
        config.replace("arch: {path:", "arch: {get: {cue: sometimes}, path:"),
    )
    .unwrap();
    let error = failure(proj(&root, &["build"]));
    assert!(error.contains("get.cue must be one of"), "{error}");

    // A local layer's build.source replaces the base value whole (projr R/yml.R).
    let missing = base.join("never-published");
    fs::write(
        root.join("_projr.yml"),
        config.replace(
            "  source: arch\n",
            "  source:\n    arch: {content: [raw-data]}\n",
        ) + &format!("    other: {{path: {}}}\n", yaml_path(&missing)),
    )
    .unwrap();
    copy(&store, &missing);
    fs::write(
        root.join("_projr-local.yml"),
        "build:\n  source:\n    other: {}\n",
    )
    .unwrap();
    fs::rename(&store, base.join("store-away")).unwrap();
    success(proj(&root, &["build"]));
    assert_eq!(record(&root)["remote"], "local:other");
}

#[test]
fn current_rejects_download_strategies_before_replacing_edits() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (root, _) = producer(&base, &["published"]);
    fs::write(root.join("input/data.csv"), "edited").unwrap();
    fs::write(root.join("input/private.txt"), "private").unwrap();
    let before = files(&root.join("input"));
    for strategy in ["download-missing", "download-all"] {
        let result = proj(
            &root,
            &[
                "source",
                "--version",
                "current",
                "--remote",
                "arch",
                "--strategy",
                strategy,
                "--conflict",
                "remote",
            ],
        );
        assert_eq!(files(&root.join("input")), before, "{strategy}");
        assert!(failure(result).contains(strategy));
    }
}

#[test]
fn current_cues_protect_populated_labels_even_with_remote_conflict() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (root, _) = producer(&base, &[]);
    let yaml = root.join("_projr.yml");
    let config = fs::read_to_string(&yaml)
        .unwrap()
        .replace("  output:", "  raw-copy: {path: copy}\n  output:")
        .replace("content: [raw-data]", "content: [raw-data, raw-copy]");
    fs::write(yaml, config).unwrap();
    fs::create_dir(root.join("copy")).unwrap();
    fs::write(root.join("copy/data.csv"), "published").unwrap();
    success(proj(&root, &["build"]));
    fs::remove_dir_all(root.join("copy")).unwrap();
    fs::write(root.join("input/extra"), "private edits").unwrap();
    let before = files(&root.join("input"));
    let fetch = |cue: &str| {
        let value = success(proj(
            &root,
            &[
                "--machine",
                "source",
                "--version",
                "current",
                "--remote",
                "arch",
                "--conflict",
                "remote",
                "--cue",
                cue,
            ],
        ));
        assert_eq!(files(&root.join("input")), before, "{cue}");
        value["result"]["source"]["labels"].clone()
    };
    assert_eq!(fetch("never"), serde_json::json!([]));
    assert!(!root.join("copy").exists());
    let result = fetch("if-empty");
    let labels = result.as_array().unwrap();
    let label = |name: &str| labels.iter().find(|item| item["label"] == name).unwrap();
    assert_eq!(label("raw-data")["status"], "present");
    assert_eq!(
        label("raw-data").get("version"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(label("raw-copy")["version"], "v1.2.4");
    assert_eq!(fs::read(root.join("copy/data.csv")).unwrap(), b"published");
    fs::remove_file(root.join("VERSION")).unwrap();
    fs::rename(base.join("store"), base.join("offline")).unwrap();
    fs::write(root.join("DESCRIPTION"), "invalid DCF\n").unwrap();
    let prior = files(&root);
    assert!(
        fetch("if-empty")
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["status"] == "present")
    );
    assert_eq!(files(&root), prior);
}

#[test]
fn version_current_restores_the_recorded_inputs() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (producer, _store) = producer(&base, &["abc"]);
    let expected = files(&producer.join("input"));
    fs::remove_dir_all(producer.join("input")).unwrap();
    let error = failure(proj(
        &producer,
        &[
            "source",
            "--version",
            "current",
            "--remote",
            "arch",
            "--conflict",
            "local",
        ],
    ));
    assert!(error.contains("restores the recorded files"), "{error}");
    let value = success(proj(
        &producer,
        &[
            "--machine",
            "source",
            "--version",
            "current",
            "--remote",
            "arch",
        ],
    ));
    assert_eq!(value["result"]["source"]["labels"][0]["version"], "v1.2.4");
    assert_eq!(files(&producer.join("input")), expected);
}

/// Fixture Git with no inherited GIT_* overrides or global configuration.
fn git(directory: &Path, args: &[&str]) -> Vec<u8> {
    let mut git = Command::new("git");
    git.current_dir(directory);
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            git.env_remove(key);
        }
    }
    let output = git
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", directory.join(".no-global-gitconfig"))
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    output.stdout
}

#[test]
fn restore_repo_clones_then_fetches_every_input() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (producer, store) = producer(&base, &["abc"]);
    let root = consumer(&base, &store, "");
    // A bare "server" repository holding the consumer's committed configuration.
    let server = base.join("server");
    let bare = server.join("owner/analysis.git");
    fs::create_dir_all(&bare).unwrap();
    git(&base, &["init", "--quiet", "--bare", &yaml_path(&bare)]);
    git(&bare, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let work = |args: &[&str]| {
        let mut full = vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
        ];
        full.extend_from_slice(args);
        git(&root, &full);
    };
    work(&["init", "--quiet"]);
    work(&["add", "_projr.yml", "hook.py"]);
    work(&["commit", "--quiet", "-m", "fixture"]);
    work(&["push", "--quiet", &yaml_path(&bare), "HEAD:refs/heads/main"]);

    let clones = base.join("clones");
    fs::create_dir(&clones).unwrap();
    let output = command(&clones)
        .env("GITHUB_SERVER_URL", yaml_path(&server))
        .args([
            "--machine",
            "restore-repo",
            "owner/analysis",
            "copy",
            "--remote",
            "local:arch",
        ])
        .output()
        .unwrap();
    let value = success(output);
    assert_eq!(
        value["result"]["restore_repo"]["source"]["labels"][0]["status"],
        "update"
    );
    assert_eq!(
        files(&clones.join("copy/input")),
        files(&producer.join("input"))
    );
    // The fresh clone's discovery and subsequent download use the caller's
    // default credential, even when its YAML asks for another available one.
    let api = Server::with_token(release("archive", &github_assets()), Some("caller-fixture"));
    fs::write(root.join("_projr.yml"), "directories:\n  raw-data: {path: input}\nremotes:\n  github:\n    archive: {repo: owner/repo, token: private}\n").unwrap();
    work(&["add", "_projr.yml"]);
    work(&["commit", "--quiet", "-m", "named remote in producer"]);
    work(&["push", "--quiet", &yaml_path(&bare), "HEAD:refs/heads/main"]);
    success(
        command(&clones)
            .env("GITHUB_SERVER_URL", yaml_path(&server))
            .env("GITHUB_API_URL", &api.base)
            .env("GITHUB_PAT", "caller-fixture")
            .env("GITHUB_PAT_PRIVATE", "private-fixture")
            .args(["restore-repo", "owner/analysis", "foreign"])
            .output()
            .unwrap(),
    );
    assert_eq!(
        fs::read(clones.join("foreign/input/data.csv")).unwrap(),
        b"abc"
    );

    // An existing destination is an honest failure.
    let output = command(&clones)
        .env("GITHUB_SERVER_URL", yaml_path(&server))
        .args(["restore-repo", "owner/analysis", "copy"])
        .output()
        .unwrap();
    let error = failure(output);
    assert!(
        error.contains("git clone of owner/analysis failed"),
        "{error}"
    );
    let output = command(&clones)
        .args(["restore-repo", "../x/y"])
        .output()
        .unwrap();
    assert!(failure(output).contains("owner/repo"));
}

struct Server {
    base: String,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Server {
    fn start(routes: BTreeMap<String, (u16, Vec<u8>)>) -> Self {
        Self::with_token(routes, None)
    }

    fn with_token(routes: BTreeMap<String, (u16, Vec<u8>)>, token: Option<&'static str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let halt = stop.clone();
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
                let authorized = token.is_none_or(|token| {
                    text.lines().any(|line| {
                        line.split_once(':').is_some_and(|(name, value)| {
                            name.eq_ignore_ascii_case("authorization")
                                && value.trim() == format!("Bearer {token}")
                        })
                    })
                });
                let (status, body) = if authorized {
                    routes.get(&path).cloned().unwrap_or((404, b"{}".to_vec()))
                } else {
                    (401, b"{}".to_vec())
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        Self {
            base,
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

fn release(tag: &str, assets: &[(&str, Vec<u8>)]) -> BTreeMap<String, (u16, Vec<u8>)> {
    let mut routes = BTreeMap::new();
    routes.insert(
        format!("/repos/owner/repo/releases/tags/{tag}"),
        (
            200,
            serde_json::json!({"id": 7, "tag_name": tag})
                .to_string()
                .into_bytes(),
        ),
    );
    let listing: Vec<_> = assets
        .iter()
        .enumerate()
        .map(|(i, (name, bytes))| serde_json::json!({"id": i + 1, "name": name, "size": bytes.len()}))
        .collect();
    routes.insert(
        "/repos/owner/repo/releases/7/assets?per_page=100&page=1".into(),
        (200, serde_json::to_vec(&listing).unwrap()),
    );
    for (i, (_, bytes)) in assets.iter().enumerate() {
        routes.insert(
            format!("/repos/owner/repo/releases/assets/{}", i + 1),
            (200, bytes.clone()),
        );
    }
    routes
}

fn github_assets() -> Vec<(&'static str, Vec<u8>)> {
    let payload = tempfile::tempdir().unwrap();
    let payload_root = Utf8PathBuf::from_path_buf(payload.path().canonicalize().unwrap()).unwrap();
    fs::write(payload_root.join("data.csv"), "abc").unwrap();
    let (zip, _) = proj::github_zip::directory_zip(&payload_root).unwrap();
    let payload_zip = fs::read(zip.path()).unwrap();
    let metadata = tempfile::tempdir().unwrap();
    let meta = Utf8PathBuf::from_path_buf(metadata.path().canonicalize().unwrap()).unwrap();
    proj::manifest_store::write(
        &meta.join("manifests"),
        &[proj::manifest::ManifestRow {
            label: "raw-data".into(),
            r#fn: "data.csv".into(),
            version: "v1.2.4".into(),
            hash: format!("{:x}", md5::compute(b"abc")),
        }],
        None,
        false,
    )
    .unwrap();
    fs::write(meta.join("VERSION"), "Project: v1.2.4\nraw-data: v1.2.4\n").unwrap();
    let bundle = |kind| {
        let zip = proj::github_zip::metadata_zip(Utf8Path::new(&meta), kind).unwrap();
        fs::read(zip.path()).unwrap()
    };
    vec![
        (
            "manifest.zip",
            bundle(proj::github_zip::MetadataKind::Manifest),
        ),
        (
            "VERSION.zip",
            bundle(proj::github_zip::MetadataKind::Version),
        ),
        ("raw-data-v1.2.4.zip", payload_zip),
    ]
}

fn github_consumer(temporary: &Path) -> PathBuf {
    let root = temporary.join("consumer");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("_projr.yml"),
        "directories:\n  raw-data: {path: input}\nremotes:\n  github:\n    archive: {repo: owner/repo}\n",
    )
    .unwrap();
    root
}

#[test]
fn registered_get_reads_historical_tag_with_the_active_token() {
    let temporary = tempfile::tempdir().unwrap();
    let root = github_consumer(temporary.path());
    fs::write(root.join("_projr.yml"), "directories:\n  raw-data: {path: input}\nremotes:\n  github:\n    archive: {repo: owner/repo, tag: live-tag, token: current}\n").unwrap();
    fs::create_dir(root.join(".projr")).unwrap();
    fs::write(
        root.join(".projr/BUILDLOG.md"),
        r#"## v1.2.4: Release

**Metadata**

**`projr` config**

```yaml
remotes:
  github:
    archive: {repo: owner/repo, tag: recorded-tag, token: retired}
```
"#,
    )
    .unwrap();
    let api = Server::with_token(
        release("recorded-tag", &github_assets()),
        Some("current-fixture"),
    );
    let out = temporary.path().join("fetched");
    success(
        command(&root)
            .env("GITHUB_API_URL", &api.base)
            .env("GITHUB_PAT_CURRENT", "current-fixture")
            .env("GITHUB_PAT_RETIRED", "retired-fixture")
            .env("GITHUB_PAT", "default-fixture")
            .args([
                "get",
                "github",
                "--remote",
                "archive",
                "--version",
                "v1.2.4",
                "--out",
            ])
            .arg(&out)
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read(out.join("raw-data/data.csv")).unwrap(), b"abc");
}

#[test]
fn pinned_source_checks_github_api_and_tag_without_requiring_a_token_offline() {
    let temporary = tempfile::tempdir().unwrap();
    let root = github_consumer(temporary.path());
    let api = Server::with_token(release("archive", &github_assets()), Some("fixture-token"));
    let other = Server::start(release("archive", &github_assets()));
    let source = |base: &str, token: &str| {
        command(&root)
            .env("GITHUB_API_URL", base)
            .env("GITHUB_PAT", token)
            .args([
                "--machine",
                "source",
                "--remote",
                "archive",
                "--version",
                "1.2.4",
            ])
            .output()
            .unwrap()
    };
    success(source(&api.base, "fixture-token"));
    let initial = record(&root);
    let text = initial.to_string();
    assert!(!text.contains("fixture-token") && !text.contains(&api.base));
    let base = api.base.clone();
    drop(api);
    let result = success(source(&base, ""));
    assert_eq!(result["result"]["source"]["labels"][0]["status"], "pinned");
    let result = success(source(&other.base, "new-token"));
    assert_eq!(result["result"]["source"]["labels"][0]["status"], "current");
    let refreshed = record(&root);
    assert_ne!(refreshed["source_id"], initial["source_id"]);
    let yaml = root.join("_projr.yml");
    let config = fs::read_to_string(&yaml).unwrap();
    fs::write(
        yaml,
        config.replace("owner/repo", "owner/repo, tag: missing"),
    )
    .unwrap();
    failure(source(&other.base, "new-token"));
    assert_eq!(record(&root), refreshed);
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
}

#[test]
fn build_source_uses_the_frozen_api_origin_and_named_credential() {
    let temporary = tempfile::tempdir().unwrap();
    let root = github_consumer(temporary.path());
    git(&root, &["init", "--quiet"]);
    git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://127.0.0.1/owner/repo.git",
        ],
    );
    fs::write(root.join("_projr.yml"), "directories:\n  raw-data: {path: input}\nbuild:\n  scripts: []\n  git: false\n  source: archive\n  restrictions: {not_behind_remote: false}\nremotes:\n  github:\n    archive: {token: research-lab}\n").unwrap();
    // With repo omitted, a past build may have resolved a different Git origin.
    previous_destination(
        &root,
        "github",
        "archive",
        "token: research-lab",
        "repo: other/repo, destination: archive",
    );
    let api = Server::with_token(release("archive", &github_assets()), Some("scoped-fixture"));
    // Environment files may hold credentials, but only the user chooses the API.
    fs::write(
        root.join("_environment.local"),
        "GITHUB_PAT_RESEARCH_LAB=scoped-fixture\n",
    )
    .unwrap();
    success(
        command(&root)
            .env("GITHUB_API_URL", &api.base)
            .env("GITHUB_PAT", "default-fixture")
            .args(["build", "--non-interactive"])
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
}

#[test]
fn github_sources_are_verified_and_listing_failures_propagate() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let root = github_consumer(&base);
    let server = Server::start(release("archive", &github_assets()));
    let value = success(
        command(&root)
            .env("GITHUB_API_URL", &server.base)
            .env("GITHUB_PAT", "fixture-token")
            .args(["--machine", "--project"])
            .arg(&root)
            .args(["source", "--remote", "github:archive"])
            .output()
            .unwrap(),
    );
    let label = &value["result"]["source"]["labels"][0];
    assert_eq!(label["remote"], "github:archive");
    assert_eq!(label["version"], "v1.2.4");
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"abc");
    // A different consumer label reads the same verified upstream manifest row and ZIP.
    let yaml = root.join("_projr.yml");
    let original = fs::read_to_string(&yaml).unwrap();
    fs::write(
        &yaml,
        original
            .replace(
                "raw-data: {path: input}",
                "raw-data: {path: input}\n  raw-model: {path: model}",
            )
            .replace(
                "archive: {repo: owner/repo}",
                "archive: {repo: owner/repo, get: {content: {raw-model: raw-data}}}",
            ),
    )
    .unwrap();
    let mapped = success(
        command(&root)
            .env("GITHUB_API_URL", &server.base)
            .env("GITHUB_PAT", "fixture-token")
            .args(["--machine", "--project"])
            .arg(&root)
            .args([
                "source",
                "--remote",
                "github:archive",
                "--label",
                "raw-model,raw-data",
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(mapped["result"]["source"]["labels"][0]["from"], "raw-data");
    assert_eq!(fs::read(root.join("model/data.csv")).unwrap(), b"abc");
    let extra = &mapped["result"]["source"]["labels"][1];
    assert_eq!(extra["label"], "raw-data");
    assert!(extra.get("from").is_none());
    fs::write(yaml, original).unwrap();
    drop(server);

    // Discovery: a Release listing that fails is an error (decision D5).
    fs::remove_dir_all(root.join("input")).unwrap();
    let mut routes = BTreeMap::new();
    routes.insert(
        "/repos/owner/repo/releases/tags/archive".to_owned(),
        (500, b"{}".to_vec()),
    );
    let server = Server::start(routes);
    let error = failure(
        command(&root)
            .env("GITHUB_API_URL", &server.base)
            .env("GITHUB_PAT", "fixture-token")
            .args(["--non-interactive", "--project"])
            .arg(&root)
            .arg("source")
            .output()
            .unwrap(),
    );
    assert!(error.contains("Cannot list github:archive"), "{error}");
    assert!(!error.contains("fixture-token"), "{error}");
    assert!(!root.join("input").exists());
}

#[test]
fn source_updates_change_only_the_changed_files() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_producer, store) = producer(&base, &["abc", "xyz"]);
    let root = consumer(
        &base,
        &store,
        "  source:\n    arch: {version: \"1.2.4\", cue: if-change}\n",
    );
    success(proj(&root, &["build"]));
    let fetch_record = root.join(".projr/source/raw-data.json");
    let baseline = fs::read(&fetch_record).unwrap();
    fs::hard_link(&fetch_record, base.join("record-link")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fetch_record, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let notes = root.join("input/sub/notes.txt");
    let old = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::options()
        .write(true)
        .open(&notes)
        .unwrap()
        .set_modified(old)
        .unwrap();
    fs::hard_link(&notes, base.join("notes-link")).unwrap();
    fs::hard_link(root.join("input/data.csv"), base.join("data-link")).unwrap();
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&fs::metadata(&notes).unwrap());

    success(proj(&root, &["source", "--version", "1"]));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"xyz");
    assert_eq!(fs::read(base.join("record-link")).unwrap(), baseline);
    assert_eq!(record(&root)["version"], "v1.2.5");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(fetch_record).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    // The replaced file's other link keeps the earlier bytes.
    assert_eq!(fs::read(base.join("data-link")).unwrap(), b"abc");
    // The unchanged file is the same file, untouched.
    assert_eq!(fs::metadata(&notes).unwrap().modified().unwrap(), old);
    #[cfg(unix)]
    assert_eq!(
        std::os::unix::fs::MetadataExt::ino(&fs::metadata(&notes).unwrap()),
        inode
    );
    fs::File::options()
        .append(true)
        .open(base.join("notes-link"))
        .unwrap()
        .write_all(b"+")
        .unwrap();
    assert_eq!(fs::read(&notes).unwrap(), b"nested+");
}

#[test]
fn a_local_directory_is_never_discarded_to_place_a_remote_file() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_producer, store) = producer(&base, &["abc", "xyz"]);
    let root = consumer(&base, &store, "");
    success(proj(&root, &["source", "--version", "1.2.4"]));
    // The user turns the fetched file into a folder holding their own work.
    fs::remove_file(root.join("input/data.csv")).unwrap();
    fs::create_dir(root.join("input/data.csv")).unwrap();
    fs::write(root.join("input/data.csv/mine.txt"), "mine").unwrap();
    let before = files(&root);
    for extra in [
        &["--strategy", "download-missing"][..],
        &["--conflict", "local"][..],
    ] {
        let mut args = vec!["source", "--version", "1.2.4"];
        args.extend_from_slice(extra);
        let message = failure(proj(&root, &args));
        assert!(message.contains("local directory with files"), "{message}");
        assert_eq!(files(&root), before);
    }
}

#[test]
fn source_checks_every_descendant_before_replacing_a_directory() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (producer, store) = producer(&base, &[]);
    let data = producer.join("input/data.csv");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("a"), "old").unwrap();
    success(proj(&producer, &["build"]));
    fs::remove_dir_all(&data).unwrap();
    fs::write(&data, "new").unwrap();
    success(proj(&producer, &["build"]));

    let root = consumer(&base, &store, "");
    success(proj(&root, &["source", "--version", "1.2.4"]));
    // The sibling sorts before data.csv/. The first child can be deleted,
    // but the later local addition must still block the replacement.
    fs::write(root.join("input/data.csv.bak"), "backup").unwrap();
    fs::create_dir(root.join("input/data.csv/z")).unwrap();
    fs::write(root.join("input/data.csv/z/mine"), "mine").unwrap();
    let before = files(&root);
    let message = failure(proj(
        &root,
        &["source", "--version", "1.2.5", "--conflict", "local"],
    ));
    assert!(message.contains("local directory with files"), "{message}");
    assert!(
        !message.contains("Every local change was undone"),
        "{message}"
    );
    assert_eq!(files(&root), before);

    success(proj(
        &root,
        &["source", "--version", "1.2.5", "--conflict", "remote"],
    ));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"new");
}

#[test]
fn fetched_inputs_under_changelog_are_rejected_before_install_or_hooks() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["original"]);
    let root = consumer(&base, &store, "  source: arch\n");
    let path = root.join("_projr.yml");
    let config = fs::read_to_string(&path).unwrap().replace(
        "raw-data: {path: input}",
        "raw-data: {path: CHANGELOG.md/inputs}",
    );
    fs::write(path, config).unwrap();
    let message = failure(proj(&root, &["build"]));
    assert!(
        message.contains("overlaps project CHANGELOG.md"),
        "{message}"
    );
    assert!(!root.join("CHANGELOG.md").exists());
    assert!(!root.join(".projr/source/raw-data.json").exists());
    assert!(!root.join("seen.txt").exists());
}

#[test]
fn source_maps_consumer_labels_to_archived_labels_and_rechecks_changed_pins() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (producer, store) = producer(&base, &["raw-source"]);
    let archive_config = producer.join("_projr.yml");
    let config = fs::read_to_string(&archive_config)
        .unwrap()
        .replace("content: [raw-data]", "content: [raw-data, output]");
    fs::write(archive_config, config).unwrap();
    fs::create_dir_all(producer.join("results")).unwrap();
    fs::write(producer.join("results/model.csv"), b"model").unwrap();
    success(proj(&producer, &["build"]));

    let root = consumer(&base, &store, "");
    let yaml = root.join("_projr.yml");
    let original = fs::read_to_string(&yaml).unwrap();
    let registration = original.replace(
        &format!("arch: {{path: {}}}", yaml_path(&store)),
        &format!("arch: {{path: {}, get: {{content: {{raw-data: output}}, version: '1.2.5', cue: if-change}}}}", yaml_path(&store)),
    );
    assert_ne!(registration, original);
    fs::write(&yaml, &registration).unwrap();

    // Discovery matches consumer names against the mapped producer names.
    let value = success(proj(&root, &["--machine", "source", "--label", "raw-data"]));
    let label = &value["result"]["source"]["labels"][0];
    assert_eq!(label["label"], "raw-data");
    assert_eq!(label["from"], "output");
    assert_eq!(record(&root)["from"], "output");
    assert_eq!(fs::read(root.join("input/model.csv")).unwrap(), b"model");

    // With a known remote and matching recorded mapping, the pin works offline.
    let moved = base.join("offline");
    fs::rename(&store, &moved).unwrap();
    let value = success(proj(
        &root,
        &[
            "--machine",
            "source",
            "--remote",
            "arch",
            "--label",
            "raw-data",
        ],
    ));
    assert_eq!(value["result"]["source"]["labels"][0]["status"], "pinned");
    assert_eq!(value["result"]["source"]["labels"][0]["from"], "output");
    fs::rename(&moved, &store).unwrap();

    // The global identity list replaces the registration mapping as a whole.
    // Old bytes and the same pinned version must not bypass the remote read.
    let global = registration.replace(
        "  scripts:",
        "  source:\n    content: [raw-data]\n    arch: {}\n  scripts:",
    );
    fs::write(&yaml, &global).unwrap();
    success(proj(&root, &["build"]));
    assert_eq!(
        fs::read(root.join("input/data.csv")).unwrap(),
        b"raw-source"
    );
    // A changed selection cannot authorize deletion of the prior producer's files.
    assert_eq!(fs::read(root.join("input/model.csv")).unwrap(), b"model");
    assert!(record(&root).get("from").is_none());

    // A per-remote mapping overrides global and writes the producer into BUILDLOG.
    fs::write(
        &yaml,
        global.replace("    arch: {}", "    arch: {content: {raw-data: output}}"),
    )
    .unwrap();
    success(proj(&root, &["build"]));
    assert_eq!(fs::read(root.join("input/model.csv")).unwrap(), b"model");
    assert!(
        fs::read_to_string(root.join(".projr/BUILDLOG.md"))
            .unwrap()
            .contains("\"from\": \"output\"")
    );
    assert_eq!(
        fs::read(root.join("input/data.csv")).unwrap(),
        b"raw-source"
    );
    assert_eq!(record(&root)["from"], "output");

    // The R reader accepts a mixed YAML sequence of identity and mapped labels.
    let mixed = registration
        .replace("  output:", "  raw-copy: {path: copy}\n  output:")
        .replace(
            "content: {raw-data: output}",
            "content: [raw-data, {raw-copy: output}]",
        );
    fs::write(&yaml, mixed).unwrap();
    success(proj(&root, &["source", "--remote", "arch"]));
    assert_eq!(
        fs::read(root.join("input/data.csv")).unwrap(),
        b"raw-source"
    );
    assert_eq!(fs::read(root.join("copy/model.csv")).unwrap(), b"model");
}

#[test]
fn source_rejects_invalid_producer_names_before_build_hooks() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let root = consumer(&base, &base.join("absent"), "");
    let yaml = root.join("_projr.yml");
    let original = fs::read_to_string(&yaml).unwrap();
    for value in [
        "'../outside'",
        "'output/'",
        "'\\\\host'",
        "CON.txt",
        "'.git'",
        "[output]",
        "false",
    ] {
        let policy = format!("  source:\n    arch: {{content: {{raw-data: {value}}}}}\n  scripts:");
        fs::write(&yaml, original.replace("  scripts:", &policy)).unwrap();
        failure(proj(&root, &["build"]));
        assert!(!root.join("seen.txt").exists());
        assert!(!root.join(".projr/source/raw-data.json").exists());
    }
}

#[cfg(unix)]
#[test]
fn a_failed_record_update_preserves_every_label_and_its_previous_record() {
    use std::os::unix::fs::PermissionsExt;

    for directory_failure in [false, true] {
        check_record_failure(|_, root, records| {
            let denied = if directory_failure {
                records.to_owned()
            } else {
                records.join("raw-data.json")
            };
            let mode = fs::metadata(&denied).unwrap().permissions();
            fs::set_permissions(
                &denied,
                fs::Permissions::from_mode(if directory_failure { 0o555 } else { 0o444 }),
            )
            .unwrap();
            let privileged = if directory_failure {
                tempfile::tempfile_in(&denied).is_ok()
            } else {
                fs::File::options().write(true).open(&denied).is_ok()
            };
            let result = proj(root, &["source", "--version", "1.2.5"]);
            fs::set_permissions(&denied, mode).unwrap();
            if privileged {
                return None;
            }
            let error = failure(result);
            assert!(error.contains("Permission denied"), "{error}");
            if directory_failure {
                assert!(error.contains("Every local change was undone"), "{error}");
            }
            Some(error)
        });
    }
}

#[cfg(target_os = "linux")]
#[path = "common/rename_fault.rs"]
mod rename_fault;

#[cfg(target_os = "linux")]
#[test]
fn private_stages_restore_both_labels_after_the_first_record_was_installed() {
    use std::os::unix::fs::PermissionsExt;
    check_record_failure(|base, root, records| {
        fs::set_permissions(records, fs::Permissions::from_mode(0o700)).unwrap();
        let result = command(root)
            .args(["--non-interactive", "source", "--version", "1.2.5"])
            .env("LD_PRELOAD", rename_fault::rename_fault(base))
            .env("PROJ_TEST_RENAME_ROOT", root)
            .env("PROJ_TEST_FAIL_RECORD", "1")
            .output()
            .unwrap();
        let error = failure(result);
        assert!(
            error.contains("installed raw-copy\nfailing raw-data install"),
            "{error}"
        );
        assert!(error.contains("Every local change was undone"), "{error}");
        let stages: Vec<_> = error
            .lines()
            .filter(|line| line.starts_with("created stage mode"))
            .collect();
        assert!(stages.len() >= 4, "{error}");
        assert!(
            stages
                .iter()
                .all(|line| *line == "created stage mode 700 (requested 700)"),
            "{error}"
        );
        Some(error)
    });
}

#[cfg(unix)]
fn check_record_failure(fail: impl FnOnce(&Path, &Path, &Path) -> Option<String>) {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["first", "second"]);
    let root = consumer(
        &base,
        &store,
        "  source: {arch: {content: [raw-copy, raw-data], cue: if-change}}\n",
    );
    let config = root.join("_projr.yml");
    let yaml = fs::read_to_string(&config)
        .unwrap()
        .replace("  output:", "  raw-copy: {path: copy}\n  output:")
        .replace(
            "content: [raw-copy, raw-data]",
            "content: [{raw-copy: raw-data}, raw-data]",
        );
    fs::write(&config, yaml).unwrap();
    success(proj(&root, &["source", "--version", "1.2.4"]));
    let records = root.join(".projr/source");
    let original = files(&records);
    assert_eq!(original.len(), 2);
    let Some(error) = fail(&base, &root, &records) else {
        return;
    };
    for label in ["input", "copy"] {
        assert_eq!(
            fs::read(root.join(label).join("data.csv")).unwrap(),
            b"first",
            "{error}"
        );
    }
    assert_eq!(files(&records), original);
    success(proj(&root, &["source", "--version", "1.2.5"]));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"second");
    assert_eq!(record(&root)["version"], "v1.2.5");
    assert_eq!(fs::read(root.join("copy/data.csv")).unwrap(), b"second");
    let copy: serde_json::Value =
        serde_json::from_slice(&fs::read(records.join("raw-copy.json")).unwrap()).unwrap();
    assert_eq!(copy["version"], "v1.2.5");
}

#[test]
fn a_completed_fetch_survives_a_later_analysis_failure() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["first", "second"]);
    let root = consumer(&base, &store, "  source: {arch: {cue: if-change}}\n");
    success(proj(&root, &["source", "--version", "1.2.4"]));
    let config = root.join("_projr.yml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("scripts: []", "scripts: [fail.py]"),
    )
    .unwrap();
    fs::write(root.join("fail.py"), "from pathlib import Path\nassert Path('input/data.csv').read_bytes() == b'second'\nraise SystemExit(17)\n").unwrap();
    let error = failure(proj(&root, &["build"]));
    assert!(error.contains("fail.py"), "{error}");
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"second");
    assert_eq!(record(&root)["version"], "v1.2.5");
}

#[test]
fn download_missing_cannot_write_a_unicode_alias_of_a_selected_script() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (publisher, store) = producer(&base, &[]);
    fs::remove_file(publisher.join("input/sub/notes.txt")).unwrap();
    fs::write(publisher.join("input/δ.py"), "raise SystemExit(17)\n").unwrap();
    success(proj(&publisher, &["build"]));
    let root = consumer(
        &base,
        &store,
        "  source: {arch: {cue: if-change, strategy: download-missing}}\n",
    );
    let config = root.join("_projr.yml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("scripts: []", "scripts: [input/Δ.py]"),
    )
    .unwrap();
    fs::create_dir(root.join("input")).unwrap();
    let selected = root.join("input/Δ.py");
    fs::write(&selected, "pass\n").unwrap();
    let alias = root.join("input/δ.py").exists();
    if !alias {
        // Exercise the two-existing-spellings branch on case-sensitive storage too.
        fs::write(root.join("input/δ.py"), "pass\n").unwrap();
        let yaml = fs::read_to_string(&config).unwrap();
        fs::write(
            &config,
            yaml.replace("download-missing", "download-all, conflict: remote"),
        )
        .unwrap();
        let error = failure(proj(&root, &["build"]));
        assert!(error.contains("source change"), "{error}");
        fs::remove_file(root.join("input/δ.py")).unwrap();
        fs::write(&config, yaml).unwrap();
    }
    let error = failure(proj(&root, &["build"]));
    assert!(
        error.contains("source change") && error.contains("δ.py"),
        "native alias: {alias}, {error}"
    );
    assert_eq!(fs::read_to_string(selected).unwrap(), "pass\n");
    assert!(!root.join("seen.txt").exists());
    assert!(!root.join(".projr/source/raw-data.json").exists());
}

#[test]
fn source_changes_cannot_replace_a_recovered_script_or_delete_a_hook() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (publisher, store) = producer(&base, &[]);
    let original = "from pathlib import Path\nPath('ran').touch()\n";
    for name in ["check.py", "hook.py", "stable.py"] {
        fs::write(publisher.join("input").join(name), original).unwrap();
    }
    fs::write(
        publisher.join("input/pre-old.py"),
        "from pathlib import Path\nPath('pre-ran').touch()\n",
    )
    .unwrap();
    success(proj(&publisher, &["build"]));
    fs::write(publisher.join("input/check.py"), "raise SystemExit(17)\n").unwrap();
    fs::remove_file(publisher.join("input/hook.py")).unwrap();
    fs::write(publisher.join("input/pre-new.py"), "raise SystemExit(18)\n").unwrap();
    success(proj(&publisher, &["build"]));

    let root = consumer(
        &base,
        &store,
        "  source: {arch: {cue: if-change, strategy: sync-diff}}\n",
    );
    success(proj(&root, &["source", "--version", "1.2.4"]));
    let old = record(&root);
    let config = root.join("_projr.yml");
    let yaml = fs::read_to_string(&config).unwrap();
    for (selection, name) in [
        (
            yaml.replace("scripts: []", "scripts: [input/check.py]"),
            "check.py",
        ),
        (yaml.replace("[hook.py]", "[input/hook.py]"), "hook.py"),
        (
            yaml.replace(
                "pre: [hook.py]",
                "pre: [input/check.py], post: ['!input/check.py']",
            ),
            "check.py",
        ),
    ] {
        fs::write(&config, selection).unwrap();
        let error = failure(proj(&root, &["build"]));
        assert_eq!(
            fs::read_to_string(root.join("input/check.py")).unwrap(),
            original
        );
        assert_eq!(record(&root), old);
        assert_eq!(
            fs::read_to_string(root.join("input/hook.py")).unwrap(),
            original
        );
        assert!(!root.join("seen.txt").exists() && !root.join("ran").exists());
        assert!(
            error.contains("source change") && error.contains(name),
            "{error}"
        );
    }
    fs::write(
        &config,
        yaml.replace("if-change", "if-empty")
            .replace("scripts: []", "scripts: [input/check.py]"),
    )
    .unwrap();
    success(proj(&root, &["build"]));
    assert_eq!(record(&root), old);
    fs::remove_file(root.join("ran")).unwrap();
    fs::write(
        &config,
        yaml.replace("scripts: []", "scripts: [input/stable.py]")
            .replace("[hook.py]", "['input/pre-*.py']"),
    )
    .unwrap();
    success(proj(&root, &["build"]));
    assert!(root.join("ran").exists());
    assert!(root.join("pre-ran").exists());
    assert!(root.join("input/pre-new.py").exists());
    assert!(!root.join("input/hook.py").exists());
    assert_eq!(record(&root)["version"], "v1.2.5");
}

#[test]
fn first_fetch_survives_recovery_of_a_missing_sibling_output() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["first"]);
    let root = consumer(&base, &store, "  source: {arch: {cue: if-change}}\n");
    let config = root.join("_projr.yml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("path: input", "path: work/input")
            .replace("path: results", "path: work/results")
            .replace("scripts: []", "scripts: [fail.py]"),
    )
    .unwrap();
    fs::write(
        root.join("fail.py"),
        r#"from pathlib import Path
assert Path('work/input/data.csv').read_bytes() == b'first'
Path('work/results').mkdir(exist_ok=True)
Path('work/results/failed').touch()
Path('analysis-ran').touch()
raise SystemExit(17)
"#,
    )
    .unwrap();
    let error = failure(proj(&root, &["build"]));
    assert!(error.contains("fail.py"), "{error}");
    assert!(root.join("analysis-ran").exists(), "{error}");
    assert_eq!(record(&root)["version"], "v1.2.4");
    assert!(!root.join("work/results").exists());
    assert_eq!(
        fs::read(root.join("work/input/data.csv")).unwrap(),
        b"first"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn failed_record_cleanup_stops_build_and_keeps_original_out_of_git() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["first", "second"]);
    let root = consumer(
        &base,
        &store,
        "  source: {arch: {content: [raw-data], cue: always}}\n",
    );
    success(proj(&root, &["source", "--version", "1.2.4"]));
    let original = fs::read(root.join(".projr/source/raw-data.json")).unwrap();
    let config = root.join("_projr.yml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("git: false", "git: {commit: true, push: false}"),
    )
    .unwrap();
    fs::write(root.join(".gitignore"), "input/\n.projr/source/\n").unwrap();
    git(&root, &["init", "--quiet"]);
    git(&root, &["config", "user.name", "Fixture"]);
    git(&root, &["config", "user.email", "fixture@example.invalid"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "fixture"]);
    let head = git(&root, &["rev-parse", "HEAD"]);
    let index = git(&root, &["ls-files", "--stage"]);
    let result = command(&root)
        .args(["--non-interactive", "build"])
        .env("LD_PRELOAD", rename_fault::rename_fault(&base))
        .env("PROJ_TEST_FAIL_CLEANUP", "1")
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("failed old record removal"), "{error}");
    assert!(
        !result.status.success() && error.contains("Installation completed"),
        "{error}"
    );
    assert_eq!(record(&root)["version"], "v1.2.5");
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"second");
    assert!(!root.join("seen.txt").exists());
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&root, &["ls-files", "--stage"]), index);
    let stage = fs::read_dir(root.join(".projr"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.join("aside/raw-data.json").exists())
        .unwrap();
    assert!(error.contains(stage.to_str().unwrap()), "{error}");
    assert_eq!(
        fs::read(stage.join("aside/raw-data.json")).unwrap(),
        original
    );
    let scratch = root.join("scratch");
    fs::create_dir(&scratch).unwrap();
    fs::remove_file(root.join("input/data.csv")).unwrap();
    success(
        command(&root)
            .args(["--non-interactive", "build"])
            .env("TMPDIR", scratch)
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"second");
    let tree = git(
        &root,
        &["ls-tree", "-r", "--name-only", "HEAD", "--", "scratch"],
    );
    let tree = String::from_utf8(tree).unwrap();
    assert!(
        !tree.contains("projr-get-") && !tree.contains("data.csv"),
        "{tree}"
    );
    assert_ne!(git(&root, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git(&root, &["ls-files", "--", ":(glob)**/.projr-get-*/**"]),
        b""
    );
    assert_eq!(
        git(
            &root,
            &["ls-tree", "-r", "HEAD", "--", stage.to_str().unwrap()]
        ),
        b""
    );
}

#[test]
fn populated_inputs_skip_an_unresolved_archive_without_a_previous_build() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let root = consumer(&base, Path::new("../archive-@uuid"), "  source: arch\n");
    fs::create_dir(root.join("input")).unwrap();
    fs::write(root.join("input/data.csv"), b"local").unwrap();
    success(proj(&root, &["source", "--cue", "if-empty"]));
    success(proj(&root, &["build"]));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"local");
    assert!(!root.join(".projr/source/raw-data.json").exists());
    assert_eq!(fs::read_to_string(root.join("seen.txt")).unwrap(), "True");
}

#[test]
fn download_missing_preserves_an_edited_file_with_different_case() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let store = base.join("store");
    let payload = store.join("raw-data/v1.2.4");
    fs::create_dir_all(&payload).unwrap();
    fs::write(payload.join("data.csv"), b"remote").unwrap();
    fs::write(store.join("VERSION"), "Project: v1.2.4\nraw-data: v1.2.4\n").unwrap();
    let row = proj::manifest::ManifestRow {
        label: "raw-data".into(),
        r#fn: "data.csv".into(),
        version: "v1.2.4".into(),
        hash: format!("sha256:{}", proj::manifest_store::sha256_hex(b"remote")),
    };
    let manifests = Utf8Path::from_path(&store).unwrap().join("manifests");
    proj::manifest_store::write(&manifests, &[row], None, false).unwrap();
    let root = consumer(&base, &store, "  source: arch\n");
    let input = root.join("input");
    fs::create_dir(&input).unwrap();
    fs::write(input.join("Data.csv"), b"edited").unwrap();
    let alias = input.join("data.csv").exists();
    let output = proj(
        &root,
        &[
            "source",
            "--version",
            "1.2.4",
            "--cue",
            "always",
            "--strategy",
            "download-missing",
            "--conflict",
            "error",
        ],
    );
    assert_eq!(fs::read(input.join("Data.csv")).unwrap(), b"edited");
    if alias {
        let error = failure(output);
        assert!(
            error.contains("Ambiguous native filesystem alias"),
            "{error}"
        );
        assert!(!root.join(".projr/source/raw-data.json").exists());
    } else {
        success(output);
        assert_eq!(fs::read(input.join("data.csv")).unwrap(), b"remote");
    }
}

// projr records a remote selection digest or the receiver's requested names.
fn check_tagged_archive_pin(selection: serde_json::Value, receiver: serde_json::Value) {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (producer, store) = producer(&base, &["data"]);
    let root = consumer(&base, &store, "");
    let full = selection.is_null() && receiver.is_null();
    let input = root.join("input");
    // Start with a verified archive identity so the selection alone controls reuse.
    success(proj(
        &root,
        &["source", "--remote", "arch", "--version", "1.2.4"],
    ));
    let source_id = record(&root)["source_id"].clone();
    assert!(source_id.is_string());
    let mut previous = serde_json::json!({
        "source_id": source_id,
        "label": "raw-data",
        "from": "raw-data",
        "remote": "local:arch",
        "version": "v1.2.4",
        "selection": selection,
        "receiver": receiver,
        "files": {"data.csv": format!("sha256:{}", proj::manifest_store::sha256_hex(b"data"))}
    });
    if full {
        previous["files"]["sub/notes.txt"] =
            format!("sha256:{}", proj::manifest_store::sha256_hex(b"nested")).into();
        fs::rename(store, base.join("offline")).unwrap();
    } else {
        fs::remove_dir_all(input.join("sub")).unwrap();
    }
    fs::write(
        root.join(".projr/source/raw-data.json"),
        serde_json::to_vec(&previous).unwrap(),
    )
    .unwrap();

    let value = success(proj(
        &root,
        &[
            "--machine",
            "source",
            "--remote",
            "arch",
            "--version",
            "1.2.4",
        ],
    ));
    assert_eq!(
        value["result"]["source"]["labels"][0]["status"],
        if full { "pinned" } else { "update" }
    );
    assert_eq!(files(&input), files(&producer.join("input")));
    if full {
        assert_eq!(record(&root), previous);
    } else {
        assert!(record(&root)["files"]["sub/notes.txt"].is_string());
    }
}

#[test]
fn tagged_archive_selection_cannot_pin_the_whole_label() {
    check_tagged_archive_pin("a".repeat(32).into(), serde_json::Value::Null);
}

#[test]
fn tagged_archive_receiver_cannot_pin_the_whole_label() {
    check_tagged_archive_pin(serde_json::Value::Null, serde_json::json!(["data.csv"]));
}

#[test]
fn full_tagged_archive_pin_works_offline() {
    check_tagged_archive_pin(serde_json::Value::Null, serde_json::Value::Null);
}

fn check_sync_diff_after_remapping(keep_record: bool) {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let store = base.join("store");
    let mut rows = Vec::new();
    for name in ["old", "new"] {
        let label = format!("raw-{name}");
        let payload = store.join(&label).join("v1.2.4");
        fs::create_dir_all(&payload).unwrap();
        let file = format!("{name}.csv");
        fs::write(payload.join(&file), name).unwrap();
        rows.push(proj::manifest::ManifestRow {
            label,
            r#fn: file,
            version: "v1.2.4".into(),
            hash: format!(
                "sha256:{}",
                proj::manifest_store::sha256_hex(name.as_bytes())
            ),
        });
    }
    fs::write(
        store.join("VERSION"),
        "Project: v1.2.4\nraw-old: v1.2.4\nraw-new: v1.2.4\n",
    )
    .unwrap();
    let manifests = Utf8Path::from_path(&store).unwrap().join("manifests");
    proj::manifest_store::write(&manifests, &rows, None, false).unwrap();

    let root = consumer(&base, &store, "");
    let yaml = root.join("_projr.yml");
    let config = fs::read_to_string(&yaml).unwrap().replace(
        &format!("arch: {{path: {}}}", yaml_path(&store)),
        &format!(
            "arch: {{path: {}, get: {{content: {{raw-data: raw-old}}}}}}",
            yaml_path(&store)
        ),
    );
    let args = [
        "source",
        "--remote",
        "arch",
        "--version",
        "1.2.4",
        "--strategy",
        "sync-diff",
        "--conflict",
        "remote",
    ];
    fs::write(&yaml, &config).unwrap();
    success(proj(&root, &args));
    assert_eq!(record(&root)["from"], "raw-old");
    let old = root.join("input/old.csv");
    assert_eq!(fs::read(&old).unwrap(), b"old");
    if !keep_record {
        fs::remove_file(root.join(".projr/source/raw-data.json")).unwrap();
    }
    fs::write(&yaml, config.replace("raw-old", "raw-new")).unwrap();
    success(proj(&root, &args));
    assert_eq!(record(&root)["from"], "raw-new");
    assert_eq!(fs::read(root.join("input/new.csv")).unwrap(), b"new");
    if keep_record {
        assert_eq!(fs::read(old).unwrap(), b"old");
    } else {
        assert!(!old.exists());
    }
}

#[test]
fn sync_diff_keeps_files_after_a_producer_label_change() {
    check_sync_diff_after_remapping(true);
}

#[test]
fn sync_diff_removes_extras_without_a_previous_record() {
    check_sync_diff_after_remapping(false);
}

#[test]
fn sync_diff_keeps_extras_when_expanding_a_partial_fetch() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["data"]);
    let root = consumer(&base, &store, "");
    let input = root.join("input");
    fs::create_dir(&input).unwrap();
    fs::write(input.join("data.csv"), b"data").unwrap();
    fs::write(input.join("local.csv"), b"keep").unwrap();
    fs::create_dir_all(root.join(".projr/source")).unwrap();
    let previous = serde_json::json!({
        "label": "raw-data",
        "remote": "local:arch",
        "version": "v1.2.4",
        "receiver": ["data.csv"],
        "files": {"data.csv": format!("sha256:{}", proj::manifest_store::sha256_hex(b"data"))}
    });
    fs::write(
        root.join(".projr/source/raw-data.json"),
        serde_json::to_vec(&previous).unwrap(),
    )
    .unwrap();
    success(proj(
        &root,
        &[
            "source",
            "--remote",
            "arch",
            "--strategy",
            "sync-diff",
            "--conflict",
            "remote",
        ],
    ));
    assert_eq!(fs::read(input.join("sub/notes.txt")).unwrap(), b"nested");
    assert_eq!(fs::read(input.join("local.csv")).unwrap(), b"keep");
}

#[test]
fn a_previous_tagged_record_distinguishes_local_edits_after_a_digest_change() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["old", "new"]);
    let root = consumer(&base, &store, "  source: arch\n");
    success(proj(&root, &["source", "--version", "1.2.4"]));
    let mut previous = record(&root);
    previous.as_object_mut().unwrap().remove("location");
    previous["files"]["data.csv"] =
        format!("sha256:{}", proj::manifest_store::sha256_hex(b"old")).into();
    let path = root.join(".projr/source/raw-data.json");
    fs::write(&path, serde_json::to_vec(&previous).unwrap()).unwrap();
    let local = root.join("input/data.csv");
    let args = ["source", "--version", "1.2.5", "--conflict", "error"];
    fs::write(&local, "edited").unwrap();
    let error = failure(proj(&root, &args));
    assert!(error.contains("local changes"), "{error}");
    assert_eq!(fs::read(&local).unwrap(), b"edited");
    assert_eq!(record(&root), previous);
    fs::write(&local, "old").unwrap();
    success(proj(&root, &args));
    assert_eq!(fs::read(&local).unwrap(), b"new");
}

#[test]
fn tagged_source_history_overrides_the_requested_hash_for_retained_files() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["old", "new"]);
    let root = consumer(&base, &store, "  source: arch\n");
    success(proj(&root, &["source", "--version", "1.2.4"]));
    let mut previous = record(&root);
    previous["files"]["data.csv"] =
        format!("sha256:{}", proj::manifest_store::sha256_hex(b"old")).into();
    previous["history"] = serde_json::json!({"data.csv": {"unknown": true}});
    let path = root.join(".projr/source/raw-data.json");
    fs::write(&path, serde_json::to_vec(&previous).unwrap()).unwrap();
    let local = root.join("input/data.csv");
    let args = ["source", "--version", "1.2.5", "--conflict", "error"];
    let error = failure(proj(&root, &args));
    assert!(error.contains("local changes"), "{error}");
    assert_eq!(fs::read(&local).unwrap(), b"old");
    assert_eq!(record(&root), previous);

    fs::write(&local, "prior").unwrap();
    previous["history"]["data.csv"] = serde_json::json!({
        "remote": "local:arch", "version": "1.2.3",
        "hash": format!("sha256:{}", proj::manifest_store::sha256_hex(b"prior"))
    });
    fs::write(&path, serde_json::to_vec(&previous).unwrap()).unwrap();
    success(proj(&root, &args));
    assert_eq!(fs::read(&local).unwrap(), b"new");
}

#[test]
fn tagged_source_record_cannot_authorize_writes_in_another_profile_directory() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["old", "new"]);
    let root = consumer(&base, &store, "  source: arch\n");
    success(proj(&root, &["source", "--version", "1.2.4"]));
    let mut previous = record(&root);
    previous["files"]["data.csv"] =
        format!("sha256:{}", proj::manifest_store::sha256_hex(b"old")).into();
    // projr .stage_digest("input") hashes the R v2 serialized string without the header.
    assert_eq!(
        previous["location"],
        proj::manifest_store::sha256_hex(b"\0\0\0\x10\0\0\0\x01\0\x04\0\x09\0\0\0\x05input")
    );
    let path = root.join(".projr/source/raw-data.json");
    fs::write(&path, serde_json::to_vec(&previous).unwrap()).unwrap();
    fs::write(
        root.join("_projr-manual.yml"),
        "directories:\n  raw-data: {path: manual}\n",
    )
    .unwrap();
    fs::create_dir(root.join("manual")).unwrap();
    let local = root.join("manual/data.csv");
    fs::write(&local, "old").unwrap();
    let error = failure(proj(
        &root,
        &[
            "source",
            "--profile",
            "manual",
            "--version",
            "1.2.5",
            "--conflict",
            "error",
        ],
    ));
    assert!(error.contains("local changes"), "{error}");
    assert_eq!(fs::read(&local).unwrap(), b"old");
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"old");
    assert_eq!(record(&root), previous);
    success(proj(
        &root,
        &["source", "--version", "1.2.5", "--conflict", "error"],
    ));
    assert_eq!(fs::read(root.join("input/data.csv")).unwrap(), b"new");
    assert_eq!(fs::read(&local).unwrap(), b"old");
}

#[test]
fn matching_manual_bytes_stay_untracked_after_repeated_source_syncs() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["old", "new"]);
    let root = consumer(&base, &store, "  source: arch\n");
    fs::create_dir(root.join("input")).unwrap();
    let local = root.join("input/data.csv");
    fs::write(&local, "old").unwrap();
    for _ in 0..2 {
        success(proj(
            &root,
            &["source", "--version", "1.2.4", "--cue", "always"],
        ));
        assert_eq!(record(&root)["history"]["data.csv"]["unknown"], true);
    }
    let error = failure(proj(
        &root,
        &["source", "--version", "1.2.5", "--conflict", "error"],
    ));
    assert!(error.contains("local changes"), "{error}");
    assert_eq!(fs::read(local).unwrap(), b"old");
}

#[test]
fn reverted_edits_sync_after_keeping_files_with_equal_and_changed_requested_hashes() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (producer, store) = producer(&base, &["old", "new"]);
    fs::write(producer.join("input/sub/notes.txt"), "updated").unwrap();
    success(proj(&producer, &["build"]));

    let root = consumer(&base, &store, "  source: arch\n");
    success(proj(&root, &["source", "--version", "1.2.4"]));
    let first = record(&root);
    let notes = root.join("input/sub/notes.txt");
    let data = root.join("input/data.csv");
    fs::write(&notes, "edited notes").unwrap();
    fs::write(&data, "edited data").unwrap();
    success(proj(
        &root,
        &["source", "--version", "1.2.5", "--conflict", "local"],
    ));
    let kept = record(&root);
    assert_eq!(kept["version"], "v1.2.5");
    assert_eq!(fs::read(&notes).unwrap(), b"edited notes");
    assert_eq!(fs::read(&data).unwrap(), b"edited data");
    assert_eq!(
        kept["files"]["sub/notes.txt"],
        first["files"]["sub/notes.txt"]
    );
    assert_ne!(kept["files"]["data.csv"], first["files"]["data.csv"]);

    fs::write(&notes, "nested").unwrap();
    fs::write(&data, "old").unwrap();
    success(proj(
        &root,
        &["source", "--version", "1.2.6", "--conflict", "error"],
    ));
    assert_eq!(fs::read(notes).unwrap(), b"updated");
    assert_eq!(fs::read(data).unwrap(), b"new");
    assert_eq!(record(&root)["history"], serde_json::json!({}));
}

#[test]
fn unchanged_source_bytes_keep_their_origin_when_version_remote_or_identity_changes() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let (_, store) = producer(&base, &["old", "new"]);
    let root = consumer(&base, &store, "  source: arch\n");
    success(proj(&root, &["source", "--version", "1.2.4"]));
    let first = record(&root);
    let args = ["source", "--version", "1.2.5", "--cue", "always"];
    success(proj(&root, &args));
    let second = record(&root);
    assert_eq!(second["version"], "v1.2.5");
    assert!(second["history"]["data.csv"].is_null());

    let origin = &second["history"]["sub/notes.txt"];
    assert_eq!(origin["version"], first["version"]);
    assert_eq!(origin["hash"], first["files"]["sub/notes.txt"]);

    let path = root.join(".projr/source/raw-data.json");
    let mut unchanged = second;
    unchanged["history"] = serde_json::json!({});
    let identity = proj::manifest_store::sha256_hex(b"previous producer");
    for (field, value) in [
        ("remote", "local:previous"),
        ("identity", identity.as_str()),
        ("source_id", identity.as_str()),
    ] {
        let mut previous = unchanged.clone();
        previous[field] = value.into();
        fs::write(&path, serde_json::to_vec(&previous).unwrap()).unwrap();
        success(proj(&root, &args));
        let current = record(&root);
        let origin = &current["history"]["sub/notes.txt"];
        for key in ["remote", "version", "identity", "source_id"] {
            assert_eq!(origin[key], previous[key], "changed {field}, lost {key}");
        }
        assert_eq!(origin["hash"], previous["files"]["sub/notes.txt"]);
    }
    fs::write(path, serde_json::to_vec(&unchanged).unwrap()).unwrap();
    success(proj(&root, &args));
    assert_eq!(record(&root)["history"], serde_json::json!({}));

    // A repeat of the same request must still preserve the baseline for a kept edit.
    fs::write(root.join("input/data.csv"), "edit").unwrap();
    success(proj(
        &root,
        &["source", "--version", "1.2.5", "--conflict", "local"],
    ));
    assert_eq!(
        record(&root)["history"]["data.csv"]["hash"],
        unchanged["files"]["data.csv"]
    );
}
