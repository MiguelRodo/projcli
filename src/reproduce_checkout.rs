//! Select a tracked projr or projcli build in a fresh local Git clone.
use crate::run_context::BuildProfiles;
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;
use std::{fs, process::Stdio};

/// The prepared detached checkout and the immutable Git revisions selected for replay.
#[derive(Serialize)]
pub struct Checkout {
    /// Path of the isolated clone.
    pub path: Utf8PathBuf,
    /// Local source branch used for ancestry selection.
    pub branch: String,
    /// Canonical release version found in the build commit.
    pub version: String,
    /// Commit that introduced the release snapshot.
    pub build_commit: String,
    /// Commit checked out for execution.
    pub code_commit: String,
    /// Active and always profiles recorded in the original build.
    #[serde(skip)]
    pub(crate) profiles: BuildProfiles,
    /// Pipeline selection recorded by projr or projcli.
    #[serde(skip)]
    pub(crate) pipeline: PipelineRecord,
    /// Whether the original native snapshot or projr configuration selected renv.
    #[serde(skip)]
    pub(crate) recorded_renv_profile: bool,
    /// Optional recorded startup checks for native same-revision replay.
    #[serde(skip)]
    pub(crate) startup: Option<crate::provenance::Snapshot>,
}

/// A projcli attempt records resolved names and placement. Projr replay
/// distinguishes ordered selections from older name-only or unrecorded ones.
pub(crate) enum PipelineRecord {
    Projr(Option<crate::pipeline::Selection>),
    ProjrSteps,
    Projcli(Option<crate::attempt_log::PipelineEvidence>),
}

/// Run local Git with the resolved executable and no repository/credential overrides.
/// The source is an existing local repository, so no network protocol is needed.
fn git(directory: &Utf8Path, args: &[&str]) -> Result<Vec<u8>> {
    let environment = crate::run_environment::RunEnvironment::inherited();
    let mut cmd = crate::git::git_command_in(Some(directory), &environment)?;
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            cmd.env_remove(key);
        }
    }
    let out = cmd
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .args(args)
        .output()
        .context("Cannot run local Git")?;
    ensure!(
        out.status.success(),
        "Local git {} failed ({})",
        args[0],
        out.status
    );
    Ok(out.stdout)
}

fn git_text(dir: &Utf8Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git(dir, args)?)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

fn hex_commit(value: &str) -> bool {
    (4..=64).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_hexdigit())
}

fn regular_blob(dir: &Utf8Path, rev: &str, path: &str, limit: u64) -> Result<Option<Vec<u8>>> {
    let tree = git_text(dir, &["ls-tree", rev, "--", path])?;
    if tree.is_empty() {
        return Ok(None);
    }
    let entry = tree.split_once('\t').context("Invalid Git tree entry")?.0;
    let mut fields = entry.split_whitespace();
    ensure!(
        matches!(fields.next(), Some("100644" | "100755")) && fields.next() == Some("blob"),
        "Build evidence must be a regular file"
    );
    let object = fields.next().context("Missing blob identity")?;
    let size: u64 = git_text(dir, &["cat-file", "-s", object])?.parse()?;
    ensure!(size <= limit, "Build evidence exceeds its byte limit");
    Ok(Some(git(dir, &["cat-file", "blob", object])?))
}

fn native_build(
    dir: &Utf8Path,
    limit: &str,
    version: Option<&str>,
) -> Result<Option<(String, crate::attempt_log::Record)>> {
    // The original build commit adds the immutable snapshot. A later commit
    // usually adds a receipt and may contain many unrelated source changes.
    let log = git_text(
        dir,
        &[
            "log",
            "--topo-order",
            "--format=%H",
            "--name-only",
            "--diff-filter=A",
            "--no-renames",
            limit,
            "--",
            ":(glob).projr/attempts/attempt-*.json",
        ],
    )?;
    let mut rev = "";
    for line in log.lines() {
        if hex_commit(line) {
            rev = line;
            continue;
        }
        let Some(id) = line
            .strip_prefix(".projr/attempts/")
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        if !crate::history::valid_id(id) {
            continue;
        }
        let bytes = regular_blob(dir, rev, line, crate::attempt_log::LIMIT)?
            .context("Snapshot absent in its build commit")?;
        let record: crate::attempt_log::Record =
            serde_json::from_slice(&bytes).context("Invalid tracked attempt record")?;
        ensure!(
            record.schema_version == 1 && record.attempt_id == id,
            "Invalid tracked attempt identity"
        );
        if record.status != "pre_git_snapshot"
            || record.stage != "git"
            || record.local_build != "completed"
            || record.git.commit != crate::attempt_log::Status::Pending
            || version.is_some_and(|v| v != record.release_version)
        {
            continue;
        }
        // A receipt can appear later on the selected history. Its hash binds
        // it to this exact snapshot. A known failed outcome is ineligible.
        if let Some(receipt) = regular_blob(
            dir,
            limit,
            &format!(".projr/attempts/{id}.git.json"),
            crate::attempt_log::LIMIT,
        )? {
            let receipt: crate::attempt_log::Receipt = serde_json::from_slice(&receipt)?;
            ensure!(
                receipt.schema_version == 1
                    && receipt.attempt_id == id
                    && receipt.stage == "git_and_finalization"
                    && receipt.snapshot_hash == blake3::hash(&bytes).to_hex().as_str(),
                "Invalid receipt for tracked build"
            );
            ensure!(
                matches!(receipt.status.as_str(), "completed" | "failed"),
                "Invalid recorded Git outcome"
            );
            if receipt.status == "failed" {
                continue;
            }
        }
        let release = regular_blob(dir, rev, "VERSION", crate::attempt_log::LIMIT)?
            .context("Build commit has no VERSION")?;
        let release = crate::version::ProjVersion::parse(std::str::from_utf8(&release)?)
            .context("Invalid VERSION in build commit")?;
        ensure!(
            release.dev == 0 && release.to_string(true) == record.release_version,
            "Build record disagrees with committed VERSION"
        );
        return Ok(Some((rev.to_owned(), record)));
    }
    Ok(None)
}

const LOG_PATHS: [&str; 2] = [".projr/BUILDLOG.md", "BUILDLOG.md"];

/// Find a projr header in the preferred log at a revision. A native Markdown
/// entry cites an attempt and must pass the independent snapshot/receipt checks.
fn log_at(dir: &Utf8Path, revision: &str) -> Result<String> {
    for path in LOG_PATHS {
        if let Some(bytes) = regular_blob(dir, revision, path, crate::get::METADATA_LIMIT)? {
            return String::from_utf8(bytes).context("BUILDLOG is not UTF-8");
        }
    }
    Ok(String::new())
}

/// Select by the commit that first introduced a dated header, even when a
/// later revision removed just that entry or moved the whole log.
fn projr_build(
    dir: &Utf8Path,
    limit: &str,
    version: Option<&str>,
) -> Result<Option<(String, String)>> {
    let history = |revision: &str, flags: &[&str]| {
        let mut args = vec![
            "log",
            "--full-history",
            "--topo-order",
            "-m",
            "--format=%H",
            "--no-renames",
            "--diff-filter=AM",
        ];
        args.extend_from_slice(flags);
        args.extend([revision, "--"]);
        args.extend(LOG_PATHS);
        git_text(dir, &args)
    };
    let pattern = match version {
        Some(v) => format!("-G^#{{2,4}} {}:", v.replace('.', "[.]")),
        None => "-G^#{2,4} v[0-9]+([.-][0-9]+)*:".into(),
    };
    let mut seen = std::collections::HashSet::new();
    let changes = history(limit, &[&pattern])?;
    for revision in changes.lines().filter(|rev| seen.insert(*rev)) {
        let log = log_at(dir, revision)?;
        let entries: Vec<_> = crate::get::buildlog_entries(&log)
            .filter(|entry| {
                version.is_none_or(|v| entry.version == v) && !entry.has_attempt_marker()
            })
            .collect();
        if entries.is_empty() {
            continue;
        }
        let parents = git_text(dir, &["show", "-s", "--format=%P", revision])?;
        let mut inherited = std::collections::HashSet::new();
        for parent in parents.split_whitespace() {
            inherited.extend(
                crate::get::buildlog_entries(&log_at(dir, parent)?).map(|e| e.header.to_owned()),
            );
        }
        for entry in entries
            .into_iter()
            .filter(|entry| !inherited.contains(entry.header))
        {
            // A header copied back after a deletion still belongs to its
            // original commit, where its attempt marker is authoritative.
            for original in
                history(revision, &["--reverse", &format!("-S{}", entry.header)])?.lines()
            {
                if original == revision {
                    return Ok(Some((revision.to_owned(), entry.header.to_owned())));
                }
                if crate::get::buildlog_entries(&log_at(dir, original)?)
                    .any(|e| e.header == entry.header)
                {
                    break;
                }
            }
        }
    }
    Ok(None)
}

fn projr_profiles(entry: &crate::get::BuildlogEntry<'_>) -> String {
    let Some(at) = entry.metadata_start() else {
        return String::new();
    };
    let mut metadata = entry.body[at + 1..]
        .iter()
        .copied()
        .take_while(|line| !line.starts_with("**") && *line != "----")
        .peekable();
    let mut profiles = Vec::new();
    while let Some(line) = metadata.next() {
        if let Some(value) = line.strip_prefix("- `projr` profile:") {
            if !value.trim().is_empty() {
                profiles.push(value.trim());
            } else {
                // projr 0.12 writes the values on following lines. A hyphen
                // within a profile name is distinct from a Markdown list item.
                while let Some(value) =
                    metadata.next_if(|v| !v.trim().is_empty() && !v.starts_with("- "))
                {
                    profiles.push(value.trim());
                }
            }
        }
    }
    profiles.join(",")
}

fn replay_yaml(
    entry: &crate::get::BuildlogEntry<'_>,
    heading: &str,
) -> Result<Option<serde_json::Value>> {
    ensure!(
        !entry.has_unfinished_example_with(heading),
        "An unfinished fence hides the {} section in the build log for {}.",
        heading.trim_matches('*'),
        entry.version
    );
    entry.yaml_block(heading)
}

fn projr_pipeline(entry: &crate::get::BuildlogEntry<'_>) -> Result<PipelineRecord> {
    use crate::pipeline::Selection;
    let Some(block) = replay_yaml(entry, "**Pipeline**")? else {
        return Ok(PipelineRecord::Projr(None));
    };
    let names = match block.get("name") {
        Some(serde_json::Value::String(name)) => vec![name.clone()],
        Some(serde_json::Value::Array(names)) => names
            .iter()
            .map(|name| {
                name.as_str()
                    .map(str::to_owned)
                    .context("Invalid pipeline name in BUILDLOG")
            })
            .collect::<Result<Vec<_>>>()?,
        _ => anyhow::bail!("Missing or invalid pipeline name in BUILDLOG"),
    };
    if block.get("steps").is_some_and(|steps| !steps.is_null())
        || block
            .get("scripts_placement")
            .and_then(serde_json::Value::as_str)
            == Some(crate::pipeline::Placement::StepsOverride.as_str())
    {
        return Ok(PipelineRecord::ProjrSteps);
    }
    Ok(PipelineRecord::Projr(Some(if names.is_empty() {
        Selection::None
    } else {
        Selection::Entries(names)
    })))
}

fn delayed_code(dir: &Utf8Path, build: &str, version: &str) -> Result<String> {
    let pre_build = |rev| -> Result<bool> {
        let subject = git_text(dir, &["show", "-s", "--format=%s", rev])?;
        Ok(subject.starts_with("Snapshot pre-") && subject.ends_with("build"))
    };
    if !pre_build(build)? {
        return Ok(build.to_owned());
    }
    let commits = git_text(
        dir,
        &[
            "log",
            "--first-parent",
            "--format=%H",
            "--grep=^Snapshot pre-.*build$",
            build,
        ],
    )?;
    for rev in commits.lines().filter(|rev| *rev != build) {
        if pre_build(rev)?
            && let Some(bytes) = regular_blob(dir, rev, "VERSION", crate::attempt_log::LIMIT)?
            && crate::get::v_add(std::str::from_utf8(&bytes)?.trim()) == version
        {
            return Ok(rev.to_owned());
        }
    }
    anyhow::bail!(
        "The build was logged later and its code snapshot is missing. Supply --commit and --version together."
    )
}

/// Create a detached clone of a trusted local repository at a recorded build.
/// `source` is the Git project (or bare repository) and `destination` is a new
/// directory outside it; the destination's parent must exist. With neither
/// selector, choose the newest tracked projr or projcli build on the selected branch.
/// With only `commit`, select the last build at or before it. With both `commit`
/// and `version`, stage that commit's code against the version's baseline.
///
/// Fails for an unknown build, unreachable commit, unsafe destination or
/// inconsistent records. The source worktree and its refs are only read.
pub fn checkout(
    source: &Utf8Path,
    destination: &Utf8Path,
    branch: Option<&str>,
    commit: Option<&str>,
    version: Option<&str>,
) -> Result<Checkout> {
    let source = crate::resolve_project_root(Some(source))?;
    ensure!(
        destination.file_name().is_some() && !destination.as_str().is_empty(),
        "Supply a new checkout directory"
    );
    let path: Utf8PathBuf =
        crate::path_safety::resolve_path(destination.as_std_path(), true)?.try_into()?;
    ensure!(
        !path.starts_with(&source) && !source.starts_with(&path),
        "Checkout must be outside the source repository"
    );
    let common = git_text(
        &source,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common = fs::canonicalize(common)?;
    ensure!(
        !path.as_std_path().starts_with(common),
        "Checkout must be outside the source Git directory"
    );
    ensure!(!path.try_exists()?, "Checkout destination must be new");
    let parent = path.parent().context("Missing checkout parent")?;
    let version = version.map(crate::get::check_version).transpose()?;
    if let Some(commit) = commit {
        ensure!(
            hex_commit(commit),
            "Commit must be 4 to 64 hexadecimal characters"
        );
    }
    if let Some(branch) = branch {
        git(
            &source,
            &["check-ref-format", &format!("refs/heads/{branch}")],
        )?;
    }
    let stage = tempfile::Builder::new()
        .prefix(".projr-reproduce-")
        .tempdir_in(parent)?;
    let stage_path = Utf8Path::from_path(stage.path()).context("Checkout path must be UTF-8")?;
    git(
        parent,
        &[
            "clone",
            "--quiet",
            "--no-checkout",
            "--no-local",
            "--template=",
            "--",
            &crate::path_safety::tool_path_text(&source)?,
            &crate::path_safety::tool_path_text(stage_path)?,
        ],
    )?;
    let branch = match branch {
        Some(branch) => branch.to_owned(),
        None => git_text(stage_path, &["symbolic-ref", "refs/remotes/origin/HEAD"])?
            .strip_prefix("refs/remotes/origin/")
            .context("Clone has no default branch")?
            .to_owned(),
    };
    let tip = git_text(
        stage_path,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/remotes/origin/{branch}^{{commit}}"),
        ],
    )?;
    let code = commit
        .map(|commit| {
            git_text(
                stage_path,
                &["rev-parse", "--verify", &format!("{commit}^{{commit}}")],
            )
        })
        .transpose()?;
    if let (Some(prefix), Some(code)) = (commit, code.as_deref()) {
        ensure!(
            code.starts_with(&prefix.to_ascii_lowercase()),
            "Commit must resolve by its object ID"
        );
        git(stage_path, &["merge-base", "--is-ancestor", code, &tip])
            .context("Requested commit is outside the selected branch")?;
    }
    let limit = if version.is_some() {
        &tip
    } else {
        code.as_ref().unwrap_or(&tip)
    };
    let native = native_build(stage_path, limit, version.as_deref())?;
    let projr = projr_build(stage_path, limit, version.as_deref())?;
    let use_native = match (&native, &projr) {
        (Some((a, _)), Some((b, _))) if a != b => {
            let changes = git_text(
                stage_path,
                &[
                    "log",
                    "--full-history",
                    "--topo-order",
                    "--format=%H",
                    limit,
                    "--",
                    ".projr/attempts",
                    LOG_PATHS[0],
                    LOG_PATHS[1],
                ],
            )?;
            changes.lines().find(|rev| rev == a || rev == b) == Some(a)
        }
        (Some(_), _) => true,
        _ => false,
    };
    let explicit = code.filter(|_| version.is_some());
    let (build_commit, code_commit, version, profiles, pipeline, recorded_renv_profile, startup) =
        if let Some((build, record)) = native.filter(|_| use_native) {
            let code = explicit.unwrap_or_else(|| build.clone());
            (
                build,
                code,
                record.release_version,
                BuildProfiles {
                    active: record.profiles,
                    always: record.always_profiles,
                },
                PipelineRecord::Projcli(record.pipelines),
                record
                    .startup_provenance
                    .as_ref()
                    .is_some_and(|s| s.selected_renv_profile()),
                record.startup_provenance,
            )
        } else {
            let (build, header) =
                projr.context("No matching committed build at or before the selected revision")?;
            let log = log_at(stage_path, &build)?;
            let entry = crate::get::buildlog_entries(&log)
                .find(|entry| entry.header == header)
                .context("Original build entry is missing")?;
            let profiles = crate::run_context::normalized_profiles(&projr_profiles(&entry))?;
            let code = match explicit {
                Some(code) => code,
                None => delayed_code(stage_path, &build, entry.version)?,
            };
            (
                build,
                code,
                entry.version.to_owned(),
                BuildProfiles {
                    active: profiles,
                    always: Vec::new(),
                },
                projr_pipeline(&entry)?,
                replay_yaml(&entry, "**`projr` config**")?.is_some_and(|config| {
                    config
                        .pointer("/profile/renv")
                        .is_some_and(|v| !v.is_null())
                }),
                None,
            )
        };
    git(
        stage_path,
        &["checkout", "--quiet", "--detach", &code_commit],
    )?;
    ensure!(
        !path.try_exists()?,
        "Checkout destination appeared during preparation"
    );
    fs::rename(stage_path, &path).context("Cannot install the reproduction checkout")?;
    Ok(Checkout {
        path,
        branch,
        version,
        profiles,
        pipeline,
        recorded_renv_profile,
        startup,
        build_commit,
        code_commit,
    })
}

/// Inspect a separate checkout of the release commit for the duration of replay.
pub(crate) fn with_baseline<T>(
    checkout: &Checkout,
    f: impl FnOnce(&Utf8Path) -> Result<T>,
) -> Result<T> {
    let temp = tempfile::tempdir()?;
    let baseline = Utf8PathBuf::try_from(temp.path().canonicalize()?)?.join("release");
    let git_baseline = crate::path_safety::tool_path_text(&baseline)?;
    git(
        &checkout.path,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            &git_baseline,
            &checkout.build_commit,
        ],
    )?;
    let result = f(&baseline);
    let cleanup = git(
        &checkout.path,
        &["worktree", "remove", "--force", &git_baseline],
    )
    .map(|_| ());
    match (result, cleanup) {
        (Err(primary), Err(error)) => {
            Err(primary.context(format!("Baseline cleanup also failed: {error:#}")))
        }
        (Err(error), _) | (_, Err(error)) => Err(error),
        (Ok(value), Ok(())) => Ok(value),
    }
}
