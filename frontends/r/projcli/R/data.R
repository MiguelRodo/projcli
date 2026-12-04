# Thin adapters for restore, get, source, restore-repo and history. Selection,
# verification and installation stay in the CLI.
.proj_data_call <- function(command, args, project, binary, env, timeout) {
  tryCatch(
    proj_cli(command, args, project, binary, env, timeout),
    projcli_error = function(e) {
      if (identical(e$code, "unsupported_command")) {
        .proj_error(
          "unsupported_command",
          paste0(
            "This proj CLI does not provide '",
            command,
            "'. Install a newer proj CLI",
            if (command != "history") " (after 0.4.0-preview.6)",
            "."
          )
        )
      }
      stop(e)
    }
  )
}
.proj_option <- function(value, flag) {
  if (is.null(value)) {
    return(character())
  }
  if (!.proj_strings(value, scalar = TRUE, empty = FALSE)) {
    .proj_error(
      "invalid_arguments",
      paste0(chartr("-", "_", flag), " must be NULL or one nonempty string.")
    )
  }
  # Equals syntax keeps a value that starts with '-' a value.
  paste0("--", flag, "=", value)
}
.proj_labels <- function(label) {
  if (is.null(label)) {
    return(character())
  }
  paste0("--label=", .proj_names_arg(label, "label"))
}
.proj_supplied <- function(values, supplied) {
  values[intersect(names(values), supplied)]
}
.proj_installed <- function(result) {
  labels <- if (is.list(result)) result[["labels"]]
  entry <- function(x) {
    is.list(x) &&
      .proj_strings(x[["label"]], scalar = TRUE, empty = FALSE) &&
      .proj_strings(x[["path"]], scalar = TRUE, empty = FALSE)
  }
  if (
    !is.list(labels) ||
      !is.null(names(labels)) ||
      !all(vapply(labels, entry, logical(1)))
  ) {
    .proj_error(
      "invalid_protocol",
      "The CLI returned invalid installed directories."
    )
  }
  paths <- vapply(labels, function(x) .proj_r_path(x[["path"]]), character(1))
  names(paths) <- vapply(labels, function(x) x[["label"]], character(1))
  paths
}

#' Restore the raw inputs used by a checked-out build
#'
#' Calls `proj restore`, which follows projr 0.9's `projr_restore()`: it
#' restores the checkout's build version (VERSION, then recorded attempts, then
#' a projr BUILDLOG), verifies every file's MD5 against the recorded manifest
#' and stages each label before replacing it.
#'
#' @param label Directory labels; NULL restores every declared raw directory
#'   (returning FALSE when none is declared, as in projr). An empty vector is
#'   an error, as in projr.
#' @param version Exact build version; NULL uses the checkout's build.
#' @param destination A registered GitHub title, a concrete Release tag, or
#'   the projcli extension `local:<title>` for a registered local remote.
#'   NULL reads `archive`, then each raw label's Zenodo record or draft
#'   recorded by the build (as in projr 0.16.0); an explicit destination
#'   never falls back to Zenodo.
#' @param clear Replace local files that differ from the build, including extra
#'   files. FALSE fills missing files and fails if local changes would be lost.
#' @param profile projcli extension: profiles for this project's configuration.
#'   The R session's PROJR_PROFILE is not forwarded; pass it here or in env.
#' @param backend,project,binary,env,timeout See projr_yml_get.
#' @return Invisibly TRUE after restoring, or FALSE when the checkout declares
#'   no raw directories, as in projr.
#' @export
projr_restore <- function(
  label = NULL,
  version = NULL,
  destination = NULL,
  clear = FALSE,
  profile = NULL,
  backend = "cli",
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  if (is.function(backend)) {
    values <- list(
      label = label,
      version = version,
      destination = destination,
      clear = clear,
      profile = profile
    )
    return(.proj_callback(
      backend,
      .proj_supplied(values, names(match.call())[-1L]),
      project,
      binary,
      env,
      timeout
    ))
  }
  .proj_cli_backend(backend)
  args <- c(
    .proj_labels(label),
    .proj_option(version, "version"),
    .proj_option(destination, "destination"),
    if (.proj_flag(clear)) "--clear",
    .proj_option(profile, "profile")
  )
  reply <- .proj_data_call("restore", args, project, binary, env, timeout)
  result <- .proj_query_value(reply, "restore")
  .proj_installed(result)
  invisible(!is.null(result[["version"]]))
}

#' Copy directories from another projr build
#'
#' Calls `proj get local` or `proj get github`, which follow projr 0.9's
#' `projr_get_local()` and `projr_get_github()`: every file is verified
#' against the producer's manifest before any selected directory is installed.
#'
#' @param type "local" or "github".
#' @param ... Arguments for projr_get_local or projr_get_github.
#' @param path Root of the producing local analysis.
#' @param repo Producing GitHub repository, owner/repo or owner/repo@@branch.
#' @param remote Title of a remote registered in this project; supply exactly
#'   one of it and the direct source.
#' @param tag Concrete GitHub Release tag.
#' @param label Directory labels; NULL copies the labels recorded for the build.
#' @param version Exact build version, with or without a leading v.
#' @param out Directory receiving out/label/. Relative paths, like path,
#'   resolve against the R working directory, not project.
#' @param overwrite Replace changed or extra files in the selected directories.
#' @param profile projcli extension: profiles for this project's configuration
#'   when remote is used.
#' @param backend,project,binary,env,timeout See projr_yml_get. GitHub tokens
#'   reach the CLI only through env.
#' @return A named character vector of absolute paths to the verified
#'   directories, as in projr.
#' @export
projr_get <- function(type, ...) {
  if (!.proj_strings(type, scalar = TRUE) || !type %in% c("local", "github")) {
    .proj_error("invalid_arguments", "type must be local or github.")
  }
  if (type == "local") projr_get_local(...) else projr_get_github(...)
}
.proj_get <- function(
  type,
  direct,
  remote,
  tag,
  label,
  version,
  out,
  overwrite,
  profile,
  project,
  binary,
  env,
  timeout
) {
  args <- c(
    .proj_option(direct, if (type == "local") "path" else "repo"),
    .proj_option(remote, "remote"),
    .proj_option(tag, "tag"),
    .proj_labels(label),
    .proj_option(version, "version"),
    .proj_option(out, "out"),
    if (.proj_flag(overwrite)) "--overwrite",
    .proj_option(profile, "profile")
  )
  reply <- .proj_data_call(
    paste("get", type),
    args,
    project,
    binary,
    env,
    timeout
  )
  .proj_installed(.proj_query_value(reply, "get"))
}
#' @rdname projr_get
#' @export
projr_get_local <- function(
  path = NULL,
  remote = NULL,
  label = NULL,
  version = NULL,
  out = ".",
  overwrite = FALSE,
  profile = NULL,
  backend = "cli",
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  if (is.function(backend)) {
    values <- list(
      path = path,
      remote = remote,
      label = label,
      version = version,
      out = out,
      overwrite = overwrite,
      profile = profile
    )
    return(.proj_callback(
      backend,
      .proj_supplied(values, names(match.call())[-1L]),
      project,
      binary,
      env,
      timeout
    ))
  }
  .proj_cli_backend(backend)
  .proj_get(
    "local",
    path,
    remote,
    NULL,
    label,
    version,
    out,
    overwrite,
    profile,
    project,
    binary,
    env,
    timeout
  )
}
#' @rdname projr_get
#' @export
projr_get_github <- function(
  repo = NULL,
  remote = NULL,
  tag = NULL,
  label = NULL,
  version = NULL,
  out = ".",
  overwrite = FALSE,
  profile = NULL,
  backend = "cli",
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  if (is.function(backend)) {
    values <- list(
      repo = repo,
      remote = remote,
      tag = tag,
      label = label,
      version = version,
      out = out,
      overwrite = overwrite,
      profile = profile
    )
    return(.proj_callback(
      backend,
      .proj_supplied(values, names(match.call())[-1L]),
      project,
      binary,
      env,
      timeout
    ))
  }
  .proj_cli_backend(backend)
  .proj_get(
    "github",
    repo,
    remote,
    tag,
    label,
    version,
    out,
    overwrite,
    profile,
    project,
    binary,
    env,
    timeout
  )
}

#' Fetch raw inputs from the remotes that supply them
#'
#' Calls `proj source`, which follows projr 0.9's `projr_source()`. Nothing
#' changes until every selected label has been checked.
#'
#' @param label Directory labels; NULL uses each source's selection.
#' @param remote A registered remote title, or type:title.
#' @param version latest, x, x.y, x.y.z or current.
#' @param cue if-change, always, if-empty or never.
#' @param strategy sync-diff, sync-purge, download-all or download-missing.
#' @param inspect manifest, file or none.
#' @param conflict error, local (keep changed local files) or remote (replace
#'   them). Unlike projr in an interactive session, this call never asks:
#'   without conflict the configured policy applies.
#' @param profile projcli extension: profiles for this project's configuration.
#' @param backend,project,binary,env,timeout See projr_yml_get.
#' @return Invisibly TRUE, as in projr.
#' @export
projr_source <- function(
  label = NULL,
  remote = NULL,
  version = NULL,
  cue = NULL,
  strategy = NULL,
  inspect = NULL,
  conflict = NULL,
  profile = NULL,
  backend = "cli",
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  if (is.function(backend)) {
    values <- list(
      label = label,
      remote = remote,
      version = version,
      cue = cue,
      strategy = strategy,
      inspect = inspect,
      conflict = conflict,
      profile = profile
    )
    return(.proj_callback(
      backend,
      .proj_supplied(values, names(match.call())[-1L]),
      project,
      binary,
      env,
      timeout
    ))
  }
  .proj_cli_backend(backend)
  args <- c(
    .proj_labels(label),
    .proj_option(remote, "remote"),
    .proj_option(version, "version"),
    .proj_option(cue, "cue"),
    .proj_option(strategy, "strategy"),
    .proj_option(inspect, "inspect"),
    .proj_option(conflict, "conflict"),
    .proj_option(profile, "profile")
  )
  reply <- .proj_data_call("source", args, project, binary, env, timeout)
  .proj_query_value(reply, "source")
  invisible(TRUE)
}

#' Clone a GitHub project and fetch its raw inputs
#'
#' Calls `proj restore-repo`, which follows projr 0.9's `projr_restore_repo()`:
#' it clones with the installed git, then fetches with cue always and conflict
#' error. `projr_restore_repo_wd()` clones into the current directory.
#'
#' @param repo owner/repo, or repo for one owned by the user that a GitHub
#'   token in env identifies.
#' @param path Directory to clone into, relative to the R working directory;
#'   NULL uses the repository name.
#' @param label,remote See projr_source.
#' @param backend,binary,env,timeout See projr_yml_get. Git uses its own
#'   credential configuration; GITHUB_SERVER_URL and tokens reach the CLI only
#'   through env.
#' @return Invisibly TRUE. Unlike projr, a failed clone or fetch signals a
#'   projcli_error instead of returning FALSE; a completed clone is kept.
#' @export
projr_restore_repo <- function(
  repo,
  path = NULL,
  label = NULL,
  remote = NULL,
  backend = "cli",
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  if (is.function(backend)) {
    values <- list(repo = repo, path = path, label = label, remote = remote)
    return(.proj_callback(
      backend,
      .proj_supplied(values, names(match.call())[-1L]),
      NULL,
      binary,
      env,
      timeout
    ))
  }
  .proj_cli_backend(backend)
  if (!.proj_strings(repo, scalar = TRUE, empty = FALSE)) {
    .proj_error("invalid_arguments", "repo must be one owner/repo string.")
  }
  if (!is.null(path) && !.proj_strings(path, scalar = TRUE, empty = FALSE)) {
    .proj_error("invalid_arguments", "path must be NULL or one directory.")
  }
  args <- c(
    .proj_labels(label),
    .proj_option(remote, "remote"),
    "--",
    repo,
    path
  )
  reply <- .proj_data_call("restore-repo", args, NULL, binary, env, timeout)
  .proj_query_value(reply, "restore_repo")
  invisible(TRUE)
}
#' @rdname projr_restore_repo
#' @export
projr_restore_repo_wd <- function(
  repo,
  label = NULL,
  remote = NULL,
  backend = "cli",
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  if (is.function(backend)) {
    values <- list(repo = repo, label = label, remote = remote)
    return(.proj_callback(
      backend,
      .proj_supplied(values, names(match.call())[-1L]),
      NULL,
      binary,
      env,
      timeout
    ))
  }
  .proj_cli_backend(backend)
  projr_restore_repo(
    repo,
    path = ".",
    label = label,
    remote = remote,
    binary = binary,
    env = env,
    timeout = timeout
  )
}

#' Inspect recorded build outcomes
#'
#' Calls `proj history`, which reads attempt records without Git, active
#' configuration, a build lock or a remote. There is no projr equivalent;
#' projr's manifest queries answer different questions.
#'
#' @param attempt NULL for a summary of recent attempts, or one attempt ID for
#'   its final observed files.
#' @param limit Number of summaries, 1 to 100.
#' @param project,binary,env,timeout See proj_cli.
#' @return The history result as a list; summaries are in `entries`, and an
#'   attempt query adds `final_files` to its entry.
#' @export
proj_history <- function(
  attempt = NULL,
  limit = 20,
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  if (
    !is.numeric(limit) ||
      length(limit) != 1L ||
      is.na(limit) ||
      limit != round(limit) ||
      limit < 1 ||
      limit > 100
  ) {
    .proj_error("invalid_arguments", "limit must be a whole number, 1 to 100.")
  }
  args <- c(
    .proj_option(attempt, "attempt"),
    paste0("--limit=", format(limit, scientific = FALSE))
  )
  reply <- .proj_data_call("history", args, project, binary, env, timeout)
  .proj_query_value(reply, "history")
}
