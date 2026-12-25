//! R housekeeping, separate from analysis sessions.
//! Batches production post-actions in one short-lived R child; never a daemon.
use crate::{run_environment::RunEnvironment, yml::RenvSnapshot};
use anyhow::Context;
use camino::Utf8Path;
use std::{fs, io::Write, path::PathBuf};

/// Resolved production housekeeping, captured before any hook or managed write.
#[derive(Clone, Copy)]
pub(crate) struct Actions {
    /// Generate package documentation after analysis.
    pub(crate) document: bool,
    /// Render the root README after analysis.
    pub(crate) readme: bool,
    renv: RenvSnapshot,
}

impl Default for Actions {
    fn default() -> Self {
        Self {
            document: false,
            readme: false,
            renv: RenvSnapshot::Never,
        }
    }
}

impl Actions {
    /// Whether the early phase checks dependencies without writing a snapshot.
    pub(crate) fn post_only(self) -> bool {
        self.renv == RenvSnapshot::Post
    }

    /// Whether snapshots or their dependency checks are required.
    pub(crate) fn uses_renv(self) -> bool {
        self.renv != RenvSnapshot::Never
    }
}

/// Resolve the first non-null layer after loading environment files. An inherited
/// profile alone does not turn a project without renv markers into a renv project.
pub(crate) fn selected_profile(
    root: &Utf8Path,
    layers: &[serde_json::Value],
    environment: &RunEnvironment,
) -> anyhow::Result<Option<String>> {
    let configured = layers
        .iter()
        .find_map(|layer| layer.pointer("/profile/renv")?.as_str());
    let inherited = environment.value("RENV_PROFILE").filter(|v| !v.is_empty());
    let value = match (inherited, configured) {
        (None, None) => return Ok(None),
        (Some(_), None) if !renv_detected(root)? && !has_profiles_directory(root)? => {
            return Ok(None);
        }
        (Some(value), _) => value.to_str().context("Invalid RENV_PROFILE encoding")?,
        (None, Some(name)) => name,
    };
    let name = crate::profile::renv_name(value)?;
    for key in ["RENV_PATHS_RENV", "RENV_PATHS_LOCKFILE"] {
        anyhow::ensure!(
            environment.value(key).is_none_or(|v| v.is_empty()),
            "profile.renv does not support {key}"
        );
    }
    let directory = if name == "default" {
        root.to_owned()
    } else {
        root.join("renv/profiles").join(name)
    };
    let lock = directory.join("renv.lock");
    let regular = |path: &Utf8Path| -> anyhow::Result<bool> {
        crate::path_safety::resolve_path(path.as_std_path(), true)?;
        match fs::metadata(path) {
            Ok(meta) => {
                anyhow::ensure!(meta.is_file(), "Expected a regular renv marker at {path}");
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e).with_context(|| format!("Cannot inspect renv marker at {path}")),
        }
    };
    let activation = regular(&root.join("renv/activate.R"))?;
    anyhow::ensure!(
        regular(&lock)? || (activation && directory.try_exists()?),
        "renv profile '{name}' has no lockfile ({lock}) or activation in this project"
    );
    if name != "default" {
        crate::path_safety::validate_native_names(&root.join("renv/profiles"), name, false)?;
    }
    Ok(Some(name.to_owned()))
}

/// Freeze production README and snapshot selection before any hook or managed write.
pub(crate) fn production_actions(
    root: &Utf8Path,
    build: &crate::yml::BuildConfig,
    output_run: bool,
) -> anyhow::Result<Actions> {
    let readme = output_run
        && match build.readme {
            Some(enabled) => enabled,
            None => crate::yml::configuration_entry_exists(&root.join("README.Rmd"))?,
        };
    let renv = if output_run && build.renv != RenvSnapshot::Never && renv_detected(root)? {
        build.renv
    } else {
        RenvSnapshot::Never
    };
    Ok(Actions {
        document: build.r.document,
        readme,
        renv,
    })
}

fn has_profiles_directory(root: &Utf8Path) -> anyhow::Result<bool> {
    match fs::metadata(root.join("renv/profiles")) {
        Ok(meta) => Ok(meta.is_dir()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error).context("Cannot inspect renv/profiles"),
    }
}

fn renv_detected(root: &Utf8Path) -> anyhow::Result<bool> {
    if crate::yml::configuration_entry_exists(&root.join("renv.lock"))? {
        return Ok(true);
    }
    match fs::symlink_metadata(root.join("renv/activate.R")) {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error).context("Cannot inspect renv/activate.R"),
    }
}

/// Whether the resolved production action set needs an R housekeeping driver.
pub(crate) fn enabled(actions: Actions) -> bool {
    actions.document || actions.readme || actions.uses_renv()
}

/// Exact project-local output roots captured by the existing build recovery layer.
pub(crate) fn managed_paths(root: &Utf8Path, actions: Actions) -> Vec<PathBuf> {
    let mut names = Vec::new();
    if actions.document {
        names.extend(["man", "NAMESPACE", "DESCRIPTION"]);
    }
    if actions.readme {
        names.extend(["README.md", "README_files"]);
    }
    if actions.uses_renv() {
        names.extend(["renv.lock", "renv/activate.R", ".Rbuildignore"]);
    }
    names
        .into_iter()
        .map(|name| root.join(name).into_std_path_buf())
        .collect()
}

/// Paths for which housekeeping preflight requires every regular file to have
/// a single link. Recovery applies the same rule to any captured entries here.
pub(crate) fn checked_paths(root: &Utf8Path, actions: Actions) -> Vec<PathBuf> {
    let mut paths = managed_paths(root, actions);
    if actions.document {
        paths.push(root.join("R").into_std_path_buf());
    }
    if actions.readme {
        paths.extend(["DESCRIPTION", "README.Rmd"].map(|name| root.join(name).into_std_path_buf()));
    }
    paths
}

// Native R tools write their own outputs. Check their fixed inputs/outputs before
// launch, not merely while capturing recovery. This is not a sandbox for R code.
fn check_tree(path: &Utf8Path) -> anyhow::Result<()> {
    crate::path_safety::resolve_path(path.as_std_path(), true)?;
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
        Ok(metadata) if metadata.is_dir() => {
            for entry in fs::read_dir(path)? {
                let path = camino::Utf8PathBuf::try_from(entry?.path())?;
                check_tree(&path)?;
            }
        }
        Ok(metadata) => {
            anyhow::ensure!(
                metadata.is_file(),
                "R housekeeping requires regular files/directories: {path}"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                anyhow::ensure!(
                    metadata.nlink() == 1,
                    "R housekeeping rejects hard-linked files: {path}"
                );
            }
        }
    }
    Ok(())
}

fn validate(root: &Utf8Path, actions: Actions) -> anyhow::Result<()> {
    if actions.uses_renv() {
        for name in ["renv.lock", "renv/activate.R", ".Rbuildignore"] {
            let path = root.join(name);
            anyhow::ensure!(
                !path.try_exists()? || path.is_file(),
                "build.renv requires a regular file or absent {name}"
            );
        }
    }
    if actions.document {
        anyhow::ensure!(
            root.join("DESCRIPTION").is_file() && root.join("R").is_dir(),
            "build.r.document requires DESCRIPTION and an R directory"
        );
    }
    if actions.readme {
        let description = root.join("DESCRIPTION");
        if crate::yml::configuration_entry_exists(&description)? {
            anyhow::ensure!(
                fs::symlink_metadata(&description)?.is_file(),
                "R housekeeping requires a regular DESCRIPTION"
            );
        }
        anyhow::ensure!(
            root.join("README.Rmd").is_file(),
            "build.readme requires README.Rmd; create it explicitly with proj init readme --rmd"
        );
    }
    for path in checked_paths(root, actions) {
        check_tree(Utf8Path::from_path(&path).context("Non-UTF-8 R housekeeping path")?)?;
    }
    Ok(())
}

/// Check fixed paths and already installed packages before hooks or managed writes.
/// Missing dependencies are errors, never implicit package installation.
pub(crate) fn preflight(
    root: &Utf8Path,
    actions: Actions,
    env: &RunEnvironment,
) -> anyhow::Result<()> {
    if !enabled(actions) {
        return Ok(());
    }
    validate(root, actions)?;
    invoke(root, actions, env, "check")
}

/// Check post-only dependencies or take the pre snapshot before analysis.
/// Run selected post actions after promotion.
/// The post batch shares one child to avoid repeatedly activating the R project.
pub(crate) fn run(
    root: &Utf8Path,
    actions: Actions,
    env: &RunEnvironment,
    before: bool,
) -> anyhow::Result<()> {
    let needed = if before {
        actions.uses_renv()
    } else {
        actions.document
            || actions.readme
            || matches!(actions.renv, RenvSnapshot::Post | RenvSnapshot::PreAndPost)
    };
    if !needed {
        return Ok(());
    }
    validate(root, actions)?;
    invoke(root, actions, env, if before { "pre" } else { "post" })
}

/// Render the selected README after citation updates with the preflighted R libraries.
pub(crate) fn render_readme(
    root: &Utf8Path,
    mut actions: Actions,
    env: &RunEnvironment,
) -> anyhow::Result<()> {
    actions.document = false;
    validate(root, actions)?;
    invoke(root, actions, env, "readme")
}

/// Explicit initialization is separate from snapshots and restoration.
pub(crate) fn initialize_renv(root: &Utf8Path, env: &RunEnvironment) -> anyhow::Result<()> {
    for name in ["renv", "renv.lock", ".Rprofile"] {
        let path = root.join(name);
        crate::path_safety::resolve_path(path.as_std_path(), true)?;
        anyhow::ensure!(
            !path.try_exists()?,
            "renv initialization preserves existing {name}; use renv explicitly for an existing project"
        );
    }
    for name in [".gitignore", ".Rbuildignore"] {
        check_tree(&root.join(name))?;
    }
    let backup = crate::build_state::BuildState::capture(
        &[],
        &[
            root.join("renv").into_std_path_buf(),
            root.join("renv.lock").into_std_path_buf(),
            root.join(".Rprofile").into_std_path_buf(),
            root.join(".gitignore").into_std_path_buf(),
            root.join(".Rbuildignore").into_std_path_buf(),
        ],
    )?;
    let result = invoke(root, Actions::default(), env, "init");
    match result {
        Ok(()) => Ok(()),
        Err(error) => Err(backup.restore(error)),
    }
}

fn invoke(
    root: &Utf8Path,
    actions: Actions,
    env: &RunEnvironment,
    stage: &str,
) -> anyhow::Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("proj-r-housekeeping-")
        .tempdir()?;
    let driver = directory.path().join("driver.R");
    let receipt = directory.path().join("complete");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&driver)?;
    file.write_all(DRIVER.as_bytes())?;
    drop(file);
    let mut command = env.command("Rscript");
    if actions.uses_renv() {
        // A fresh checkout's stock activation script otherwise installs its pinned
        // renv package at process startup, before our preflight driver runs.
        command.env("RENV_CONFIG_AUTOLOADER_ENABLED", "FALSE");
    }
    let snapshot = match (stage, actions.renv) {
        ("pre", RenvSnapshot::Post) => "check",
        ("pre", RenvSnapshot::Pre | RenvSnapshot::PreAndPost)
        | ("post", RenvSnapshot::Post | RenvSnapshot::PreAndPost) => "write",
        _ => "skip",
    };
    let status = command
        .args(["--no-save", "--no-restore"])
        .arg(&driver)
        .arg(stage)
        .arg(root)
        .arg(if actions.document { "1" } else { "0" })
        .arg(if actions.readme { "1" } else { "0" })
        .arg(if actions.uses_renv() { "1" } else { "0" })
        .arg(snapshot)
        .arg(&receipt)
        .current_dir(root)
        .status()
        .context("Cannot launch R housekeeping; install R or configure config.r.rscript")?;
    anyhow::ensure!(
        status.success(),
        "R housekeeping {stage} failed; no distribution attempted by this action"
    );
    anyhow::ensure!(
        fs::read(receipt).ok().as_deref() == Some(b"complete\n"),
        "R housekeeping {stage} ended without confirming all requested actions"
    );
    Ok(())
}

const DRIVER: &str = r#"local({
args <- commandArgs(trailingOnly = TRUE)
stopifnot(length(args) == 7L)
stage <- args[[1L]]
r_path <- function(path) {
    if (.Platform$OS.type == "windows") {
        path <- chartr(intToUtf8(92L), "/", path)
        if (startsWith(path, "//?/UNC/")) path <- paste0("//", substring(path, 9L))
        else if (startsWith(path, "//?/")) path <- substring(path, 5L)
    }
    path
}
root <- r_path(args[[2L]])
document <- identical(args[[3L]], "1")
readme <- identical(args[[4L]], "1")
use_renv <- identical(args[[5L]], "1")
snapshot <- args[[6L]]
setwd(root)
need <- function(package) {
    if (!requireNamespace(package, quietly = TRUE))
        stop(paste("Install the requested R housekeeping dependency first:", package))
}
if (identical(stage, "init")) {
    need("renv")
    renv::init(project = root, bare = TRUE, restart = FALSE)
    # bare init does not create a lockfile. Record only its installed project
    # library, without discovering/installing missing analysis dependencies.
    renv::snapshot(project = root, type = "all", prompt = FALSE)
} else {
    if (use_renv) {
        need("renv")
        # Add any already provisioned project library without activating/bootstrap.
        .libPaths(c(renv::paths$library(project = root), .libPaths()))
        # A selected renv profile, redirected state directory or Python snapshot
        # could update files beyond the paths captured for recovery.
        same_path <- function(a, b) identical(
            normalizePath(a, winslash = "/", mustWork = FALSE),
            normalizePath(b, winslash = "/", mustWork = FALSE))
        if (!same_path(Sys.getenv("RENV_PATHS_RENV", "renv"), "renv") ||
            !same_path(renv::paths$lockfile(project = root), file.path(root, "renv.lock"))) {
            stop("build.renv requires the project renv directory and root renv.lock")
        }
        if (nzchar(Sys.getenv("RENV_PYTHON"))) {
            stop("build.renv captures R dependencies only. Set build.renv: false to manage a joint Python snapshot with renv.")
        }
    }
    if (document) need("devtools")
    readme_path <- file.path(root, "README.Rmd")
    if (readme) {
        need("rmarkdown")
        package_readme <- FALSE
        if (file.exists("DESCRIPTION")) {
            package <- read.dcf("DESCRIPTION", fields = "Package")[[1L]]
            if (!is.na(package) && grepl("^[A-Za-z][A-Za-z0-9.]*$", package)) {
                name <- gsub(".", "[.]", package, fixed = TRUE)
                use <- paste0("(?<![[:alnum:]_.])", name, "::|(?<![[:alnum:]_.])(library|require|requireNamespace)\\s*\\(\\s*",
                    "(?:package\\s*=\\s*)?['\"]?", name, "['\"]?\\s*[,)]")
                package_readme <- grepl(use, paste(readLines(readme_path, warn = FALSE), collapse = "\n"), perl = TRUE)
            }
        }
        if (package_readme) need("pkgbuild")
    }
    if (stage %in% c("check", "pre", "post", "readme")) {
        if (snapshot != "skip") {
            # Follow the project's renv snapshot mode. Resolve the package set once
            # so the missing-dependency check and snapshot see the same selection.
            type <- renv::settings$snapshot.type(project = root)
            packages <- NULL
            if (type != "all") {
                desc <- file.path(root, "DESCRIPTION")
                if (type == "custom") {
                    filter <- getOption("renv.snapshot.filter")
                    if (is.character(filter)) filter <- eval(str2lang(filter), .GlobalEnv)
                    if (!is.function(filter)) stop("A custom renv snapshot requires renv.snapshot.filter")
                    packages <- filter(root)
                } else {
                    path <- if (type == "explicit") desc else root
                    # renv 1.1 defaults to runtime dependencies. 1.2 adds snapshot.dev.
                    dev <- renv::settings$snapshot.dev
                    if (file.exists(path)) packages <- renv::dependencies(
                        path = path, root = root, dev = is.function(dev) && dev(project = root),
                        progress = FALSE, errors = renv::config$dependency.errors())$Package
                }
                packages <- unique(c(packages, "renv"))
                # renv has no public accessor for its full ignored set (including
                # the current package). Use the same rule as this installed snapshot().
                ignored <- getFromNamespace("renv_project_ignored_packages", "renv")(root)
                required <- setdiff(packages, ignored)
                missing <- setdiff(required, basename(find.package(required, lib.loc = .libPaths(), quiet = TRUE)))
                if (length(missing)) stop("Missing renv snapshot dependencies: ",
                    paste(sort(missing), collapse = ", "), ". Install them before building.", call. = FALSE)
            }
            if (snapshot == "write") {
                renv::snapshot(project = root, lockfile = file.path(root, "renv.lock"),
                    packages = packages, library = .libPaths(), prompt = FALSE)
            }
        }
        if (stage %in% c("post", "readme")) {
            if (document) devtools::document(pkg = root)
            if (readme) {
                render_readme <- function(root) {
                    rmarkdown::render(input = file.path(root, "README.Rmd"), output_format = "md_document",
                        output_file = "README.md", output_dir = root, knit_root_dir = root,
                        envir = new.env(parent = globalenv()), quiet = TRUE)
                }
                if (package_readme) {
                    # Install the checked-out source, without changing the caller's libraries.
                    # devtools or project startup may already have loaded an older namespace.
                    library <- tempfile("proj-readme-library-")
                    dir.create(library)
                    archive <- pkgbuild::build(root, dest_path = tempdir(), vignettes = FALSE, quiet = TRUE)
                    callr::rcmd("INSTALL", c("-l", library, archive), libpath = .libPaths(),
                        show = TRUE, user_profile = FALSE, system_profile = FALSE, fail_on_status = TRUE)
                    callr::r(render_readme, args = list(root), libpath = c(library, .libPaths()),
                        show = TRUE, user_profile = FALSE, system_profile = FALSE)
                } else render_readme(root)
            }
        }
    } else stop("Invalid housekeeping stage")
}
connection <- file(r_path(args[[7L]]), open = "wb")
writeBin(charToRaw("complete\n"), connection)
close(connection)
})
"#;
