//! Release artifacts generated for a production build (projr 0.16.1
//! `.build_publication_artifacts`, SATVILab/projr@859d7ca1 `R/build-release.R`).
//!
//! A destination may list `code` or `package` as content even when neither is
//! a declared directory. `code` is a `git archive` of the build commit and
//! `package` is an `R CMD build` source tarball. Both are written into a
//! workspace laid out like a frozen publication payload, with their manifest
//! rows added to the workspace copy of `.projr/manifests`, never to the
//! project's committed store. Only ordinary local destinations send them.
use crate::manifest::ManifestRow;
use crate::run_environment::RunEnvironment;
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use std::fs;

/// Content names that generate an artifact unless declared as directories.
pub(crate) const NAMES: [&str; 2] = ["code", "package"];

/// Whether `label` names a generated artifact: `code` or `package` without a
/// declared directory of that name.
pub(crate) fn is_generated(label: &str, declared: impl Fn(&str) -> bool) -> bool {
    NAMES.contains(&label) && !declared(label)
}

/// The `code` archive's file name for a build version (with its leading `v`).
fn code_name(version: &str) -> String {
    format!("source-{version}.tar.gz")
}

/// Refuse generated content a build cannot produce, before any hook runs
/// (projr `.build_release_check`). A committing build must commit before it
/// sends, so both artifacts come from the build commit; `code` also needs
/// build commits and Git, and `package` a root `DESCRIPTION` and R.
pub(crate) fn check(
    root: &Utf8Path,
    environment: &RunEnvironment,
    labels: &[String],
    commits: bool,
    commit_before_send: bool,
) -> Result<()> {
    if labels.is_empty() {
        return Ok(());
    }
    if labels.iter().any(|label| label == "code") {
        anyhow::ensure!(
            commits,
            "Publishing code requires a Git checkout and build commits (build.git.commit)"
        );
        anyhow::ensure!(
            crate::git::is_git_installed_in(environment),
            "Publishing code requires the Git executable"
        );
    }
    anyhow::ensure!(
        !commits || commit_before_send,
        "Publishing {} needs the build commit, but this build sends before committing \
         (it has CAS, Xet or manifest-writing destinations)",
        labels.join(" and ")
    );
    if labels.iter().any(|label| label == "package") {
        anyhow::ensure!(
            fs::symlink_metadata(root.join("DESCRIPTION")).is_ok_and(|m| m.is_file()),
            "Publishing package requires an R package DESCRIPTION at the project root"
        );
        // Without a commit R reads the live project while recovery copies still exist.
        if !commits {
            let check = crate::path_safety::temporary_directory_check()?;
            check(root).context("Cannot use the project directory as the package source")?;
        }
        r_executable(environment)?;
    }
    Ok(())
}

/// Writes each generated label's artifact into `<workspace>/labels/<label>/`
/// and records its manifest row (MD5) in `<workspace>/.projr/manifests`.
///
/// `code` archives `commit`; `package` builds from `commit` when there is one,
/// otherwise (a build without commits) from the project directory.
///
/// # Errors
///
/// `code` without a commit, a failed `git archive`, R being unavailable, or
/// `R CMD build` failing or producing other than one tarball.
pub(crate) fn generate(
    root: &Utf8Path,
    environment: &RunEnvironment,
    commit: Option<&str>,
    version: &str,
    labels: &[String],
    workspace: &Utf8Path,
) -> Result<()> {
    for label in labels {
        let destination = workspace
            .join("labels")
            .join(crate::manifest_store::encode_component(label));
        fs::create_dir_all(&destination)?;
        match label.as_str() {
            "code" => {
                let commit =
                    commit.context("Cannot archive source code without a completed Git commit")?;
                git_archive(
                    root,
                    environment,
                    commit,
                    "tar.gz",
                    &destination.join(code_name(version)),
                )?;
            }
            "package" => package(root, environment, commit, &destination)?,
            other => anyhow::bail!("{other} is not a generated artifact"),
        }
        let files = crate::manifest::inventory_directory(&destination, false)?;
        anyhow::ensure!(
            files.len() == 1,
            "The {label} artifact must be exactly one file"
        );
        let rows: Vec<_> = files
            .into_iter()
            .map(|(name, hash)| ManifestRow {
                label: label.clone(),
                r#fn: name,
                version: version.to_owned(),
                hash,
            })
            .collect();
        crate::manifest_store::write(
            &crate::manifest_store::project_store(workspace),
            &rows,
            Some(&root.join("manifest.csv")),
            false,
        )?;
    }
    Ok(())
}

fn git_archive(
    root: &Utf8Path,
    environment: &RunEnvironment,
    commit: &str,
    format: &str,
    output: &Utf8Path,
) -> Result<()> {
    let status = crate::git::git_command_in(Some(root), environment)?
        .current_dir(root)
        .args(["archive", &format!("--format={format}")])
        .arg(commit)
        // proj writes the file: Git for Windows cannot open verbatim paths.
        .stdout(fs::File::create(output)?)
        .status()
        .context("Cannot run git archive")?;
    anyhow::ensure!(status.success(), "git archive of the build commit failed");
    Ok(())
}

/// Builds the R source package into `destination` (projr
/// `.build_release_package`).
fn package(
    root: &Utf8Path,
    environment: &RunEnvironment,
    commit: Option<&str>,
    destination: &Utf8Path,
) -> Result<()> {
    let r = r_executable(environment)?;
    let extracted;
    let source = match commit {
        Some(commit) => {
            extracted = tempfile::Builder::new()
                .prefix("proj-package-source-")
                .tempdir_in(temporary_root()?)?;
            let base =
                Utf8Path::from_path(extracted.path()).context("Temporary path must be UTF-8")?;
            let archive = base.join("source.zip");
            git_archive(root, environment, commit, "zip", &archive)?;
            let source = base.join("source");
            zip::ZipArchive::new(fs::File::open(&archive)?)?
                .extract(&source)
                .context("Cannot extract the build commit")?;
            source
        }
        None => root.to_owned(),
    };
    eprintln!("Building the R source package for publication");
    let status = environment
        .command(&r)
        .current_dir(destination)
        .args([
            "CMD",
            "build",
            "--no-build-vignettes",
            "--no-manual",
            "--no-resave-data",
        ])
        // R appends /DESCRIPTION, which fails under Windows verbatim path rules.
        .arg(crate::path_safety::tool_path_text(&source)?)
        .stdout(std::process::Stdio::from(std::io::stderr()))
        .status()
        .context("Cannot run R CMD build")?;
    let tarballs = fs::read_dir(destination)?
        .filter(|entry| {
            entry
                .as_ref()
                .is_ok_and(|e| e.file_name().to_string_lossy().ends_with(".tar.gz"))
        })
        .count();
    anyhow::ensure!(
        status.success() && tarballs == 1,
        "Could not build the R source package"
    );
    Ok(())
}

/// The system temporary directory, resolved on Unix (macOS reaches it through
/// the `/var` link, which managed writes refuse). Windows keeps the plain path:
/// Git and R do not accept verbatim (`\\?\`) paths.
pub(crate) fn temporary_root() -> Result<std::path::PathBuf> {
    let path = std::env::temp_dir();
    if cfg!(windows) {
        Ok(path)
    } else {
        Ok(fs::canonicalize(path)?)
    }
}

/// The `R` executable beside the configured `Rscript` (`R.home("bin")`).
fn r_executable(environment: &RunEnvironment) -> Result<Utf8PathBuf> {
    let output = environment
        .command("Rscript")
        .args([
            "--vanilla",
            "-e",
            "cat(file.path(R.home('bin'), if (.Platform$OS.type == 'windows') 'R.exe' else 'R'))",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .context("Publishing package requires R, but Rscript could not be run")?;
    anyhow::ensure!(
        output.status.success(),
        "Publishing package requires R, but Rscript failed"
    );
    let path = Utf8PathBuf::from(String::from_utf8(output.stdout)?.trim());
    anyhow::ensure!(
        path.is_file(),
        "Publishing package requires R, but the R executable was not found"
    );
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_archives_are_named_by_version() {
        assert_eq!(code_name("v1.2.3"), "source-v1.2.3.tar.gz");
    }

    #[test]
    fn declared_directories_keep_their_ordinary_meaning() {
        assert!(is_generated("code", |_| false));
        assert!(is_generated("package", |_| false));
        assert!(!is_generated("code", |label| label == "code"));
        assert!(!is_generated("output", |_| false));
        assert!(!is_generated("Code", |_| false));
    }
}
