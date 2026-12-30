# Public argument adaptation only; build/version/path behavior stays in Rust.
.proj_flag <- function(value) {
  if (!is.logical(value) || length(value) != 1L || is.na(value)) {
    .proj_error(
      "invalid_arguments",
      "Provide TRUE or FALSE for boolean options."
    )
  }
  value
}
.proj_complete <- function(reply) {
  if (!isTRUE(.proj_query_value(reply, "completed"))) {
    .proj_error(
      "invalid_protocol",
      paste0(
        "The CLI did not confirm completion. Inspect possible ",
        "effects before retrying."
      )
    )
  }
  invisible(TRUE)
}
.proj_r_path <- function(path) {
  if (.Platform$OS.type != "windows") {
    return(path)
  }
  # Native Rust absolute paths may use the verbatim namespace. Windows forbids
  # mixed '/' separators there; R file.path adds '/', so return ordinary syntax.
  if (startsWith(path, "\\\\?\\UNC\\")) {
    path <- paste0("//", substring(path, 9L))
  } else if (startsWith(path, "\\\\?\\")) {
    path <- substring(path, 5L)
  }
  gsub("\\", "/", path, fixed = TRUE)
}
.proj_version_root <- function(project, binary, env, timeout) {
  reply <- proj_cli(
    "path get",
    c("--label", "project", "--format", "absolute"),
    project,
    binary,
    env,
    timeout
  )
  root <- .proj_query_value(reply, "path")
  if (!.proj_strings(root, scalar = TRUE, empty = FALSE)) {
    .proj_error("invalid_protocol", "The CLI returned an invalid project path.")
  }
  root <- .proj_r_path(root)

  root
}
.proj_build_root <- function(project, binary, env, timeout) {
  root <- .proj_version_root(project, binary, env, timeout)
  if (file.exists(file.path(root, "_bookdown.yml"))) {
    .proj_error(
      "unsupported_bookdown_semantics",
      paste0(
        "The legacy Bookdown build uses render_book; the standalone ",
        "CLI site driver is different. Select an explicit existing R ",
        "build function for books."
      )
    )
  }
  root
}
.proj_execution_arg <- function(value) {
  if (is.null(value)) {
    return(character())
  }
  if (
    !.proj_strings(value, scalar = TRUE) || !value %in% c("native", "project")
  ) {
    .proj_error(
      "invalid_arguments",
      "execution_dir must be NULL, native or project."
    )
  }
  paste0("--execution-dir=", value)
}
# Argument adapters for options added after preview.6. Values are passed
# through; the CLI validates labels, pipelines and renderer options.
# jsonlite writes an empty list as [], but the CLI expects option objects.
.proj_json_objects <- function(x) {
  if (!is.list(x)) {
    return(x)
  }
  if (!length(x)) {
    return(structure(list(), names = character()))
  }
  x[] <- lapply(x, .proj_json_objects)
  x
}
.proj_engine_arg <- function(args_engine) {
  if (is.null(args_engine) || (is.list(args_engine) && !length(args_engine))) {
    return(character())
  }
  keys <- names(args_engine)
  if (
    !is.list(args_engine) ||
      is.null(keys) ||
      anyNA(keys) ||
      !all(nzchar(keys)) ||
      anyDuplicated(keys)
  ) {
    .proj_error(
      "invalid_arguments",
      paste0(
        "args_engine must be a named list, such as list(quiet = TRUE) or ",
        "list(rmd = list(quiet = TRUE))."
      )
    )
  }
  json <- tryCatch(
    jsonlite::toJSON(
      .proj_json_objects(args_engine),
      auto_unbox = TRUE,
      null = "null",
      na = "null",
      digits = NA
    ),
    error = function(e) {
      .proj_error(
        "invalid_arguments",
        "args_engine must contain only lists, strings, numbers and logicals."
      )
    }
  )
  paste0("--args-engine=", json)
}
.proj_names_arg <- function(value, name) {
  if (
    !.proj_strings(value, empty = FALSE) ||
      any(grepl(",", value, fixed = TRUE))
  ) {
    .proj_error(
      "invalid_arguments",
      paste0(name, " must be nonempty character values without commas.")
    )
  }
  value
}
.proj_pipeline_arg <- function(pipeline) {
  if (is.null(pipeline)) {
    return(character())
  }
  if (identical(pipeline, FALSE)) {
    return("--pipeline=false")
  }
  values <- .proj_names_arg(pipeline, "pipeline (or FALSE)")
  paste0("--pipeline=", paste(values, collapse = ","))
}
.proj_steps_arg <- function(steps, pipeline, scripts = NULL) {
  if (is.null(steps)) {
    return(character())
  }
  if (!is.null(pipeline) || !is.null(scripts)) {
    .proj_error("invalid_arguments", "Use steps without pipeline or scripts.")
  }
  # Classes and dimensions can change the JSON shape even for a single string.
  unnamed <- function(x, mode) is.vector(x, mode) && is.null(names(x))
  if (unnamed(steps, "character")) {
    steps <- as.list(steps)
  }
  strings <- function(x, scalar = TRUE) {
    unnamed(x, "character") &&
      .proj_strings(x, scalar = scalar, empty = FALSE) &&
      all(nzchar(trimws(x, whitespace = "[\\h\\v]")))
  }
  valid <- function(entry) {
    if (!is.vector(entry, "list")) {
      return(strings(entry))
    }
    if (identical(names(entry), "pipeline")) {
      refs <- entry[[1L]]
      if (unnamed(refs, "list")) {
        return(length(refs) > 0L && all(vapply(refs, strings, logical(1))))
      }
      return(strings(refs, scalar = FALSE))
    }
    identical(names(entry), "exclude") && strings(entry[[1L]])
  }
  json <- tryCatch(
    if (unnamed(steps, "list") && all(vapply(steps, valid, logical(1)))) {
      jsonlite::toJSON(steps, auto_unbox = TRUE)
    },
    error = function(e) NULL
  )
  if (is.null(json)) {
    .proj_error(
      "invalid_arguments",
      paste0(
        "Use an unnamed character vector or unnamed list of nonblank paths, ",
        "pipeline or exclude entries."
      )
    )
  }
  paste0("--steps=", json)
}
.proj_archive_arg <- function(value, name) {
  # projr treats NULL like FALSE.
  if (is.null(value) || identical(value, FALSE)) {
    return(character())
  }
  flag <- paste0("--", chartr("_", "-", name))
  if (identical(value, TRUE)) {
    return(flag)
  }
  paste0(flag, "=", .proj_names_arg(value, paste0(name, " (or TRUE/FALSE)")))
}
# An old CLI rejects the newer build options as unknown arguments. It also
# lacks the restore command, which distinguishes it from a value the current
# CLI rejected.
.proj_old_cli <- function(binary, env) {
  commands <- tryCatch(
    unlist(proj_cli(binary = binary, env = env)$result$machine_commands),
    error = function(e) "restore"
  )
  !"restore" %in% commands
}
.proj_newer_options <- function(reply, argv, binary, env) {
  newer <- "^--(scripts|pipeline|args-engine|archive-|always-archive)"
  tryCatch(reply, projcli_error = function(e) {
    if (
      identical(e$code, "invalid_arguments") &&
        any(grepl(newer, argv)) &&
        .proj_old_cli(binary, env)
    ) {
      .proj_error(
        "invalid_arguments",
        paste0(
          "proj rejected the build arguments. scripts, pipeline, ",
          "args_engine and the archive options need a proj CLI newer than ",
          "0.4.0-preview.6."
        ),
        e$status
      )
    }
    stop(e)
  })
}
.proj_build_options <- function(
  msg = NULL,
  args_engine = list(),
  profile = NULL,
  pipeline = NULL,
  archive_github = FALSE,
  archive_local = FALSE,
  always_archive = TRUE,
  clear_output = NULL,
  execution_dir = NULL,
  steps = NULL
) {
  list(
    msg = msg,
    args_engine = args_engine,
    profile = profile,
    pipeline = pipeline,
    archive_github = archive_github,
    archive_local = archive_local,
    always_archive = always_archive,
    clear_output = clear_output,
    execution_dir = execution_dir,
    steps = steps,
    provided = names(match.call())[-1L]
  )
}
.proj_build_argv <- function(component, options) {
  if (!is.null(options$msg) && !.proj_strings(options$msg, scalar = TRUE)) {
    .proj_error("invalid_arguments", "msg must be NULL or one character value.")
  }
  if (
    !is.null(options$profile) &&
      !.proj_strings(options$profile, scalar = TRUE, empty = FALSE)
  ) {
    .proj_error(
      "invalid_arguments",
      "profile must be NULL or one profile-list string."
    )
  }
  stage <- options$clear_output
  if (
    !is.null(stage) &&
      (!.proj_strings(stage, scalar = TRUE) ||
        !stage %in% c("none", "never", "pre", "post"))
  ) {
    .proj_error(
      "invalid_arguments",
      "clear_output must be NULL, none, never, pre or post."
    )
  }
  always <- .proj_flag(options$always_archive)
  c(
    paste0("--", component),
    .proj_execution_arg(options$execution_dir),
    if (!is.null(options$msg)) paste0("--description=", options$msg),
    if (!is.null(options$profile)) paste0("--profile=", options$profile),
    if (!is.null(stage)) {
      paste0("--output-clear-stage=", if (stage == "never") "none" else stage)
    },
    .proj_steps_arg(options$steps, options$pipeline),
    .proj_pipeline_arg(options$pipeline),
    .proj_archive_arg(options$archive_github, "archive_github"),
    .proj_archive_arg(options$archive_local, "archive_local"),
    if ("always_archive" %in% options$provided) {
      paste0("--always-archive=", tolower(always))
    },
    .proj_engine_arg(options$args_engine)
  )
}
.proj_build_call <- function(
  component,
  args,
  backend,
  project,
  binary,
  env,
  timeout
) {
  if (is.function(backend)) {
    return(.proj_callback(backend, args, project, binary, env, timeout))
  }
  .proj_cli_backend(backend)
  if (
    !.proj_strings(component, scalar = TRUE) ||
      !component %in% c("major", "minor", "patch")
  ) {
    .proj_error(
      "unsupported_bump",
      paste0(
        "Select an explicit major, minor or patch bump, or an ",
        "existing R function backend."
      )
    )
  }
  options <- tryCatch(
    do.call(.proj_build_options, args, quote = TRUE),
    error = function(e) {
      .proj_error(
        "unsupported_arguments",
        paste0(
          "Unsupported build arguments; the CLI wrapper accepts msg, ",
          "args_engine, profile, pipeline, archive_github, archive_local, ",
          "always_archive, clear_output, execution_dir and steps."
        )
      )
    }
  )
  argv <- .proj_build_argv(component, options)
  .proj_build_root(project, binary, env, timeout)
  .proj_complete(.proj_newer_options(
    proj_cli("build", argv, project, binary, env, timeout),
    argv,
    binary,
    env
  ))
}

#' Build a configured VERSION project
#'
#' The production build wrappers take projr 0.9's build arguments and pass them
#' to `proj build`. The CLI validates their values before hooks run.
#'
#' @param bump_component Explicit major, minor or patch.
#' @param ... Build options, as in projr 0.9: `msg`, `args_engine`, `profile`,
#'   `pipeline`, `archive_github`, `archive_local`, `always_archive`,
#'   `clear_output`, plus `execution_dir` and one-off `steps` as in
#'   projr_build_dev.
#' @param backend,project,binary,env,timeout See projr_yml_get.
#' @return Invisible TRUE on CLI success; callback results stay unchanged.
#' @export
projr_build <- function(
  bump_component,
  ...,
  backend = "cli",
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  args <- list(...)
  if (is.function(backend)) {
    if (!missing(bump_component)) {
      args <- c(list(bump_component = bump_component), args)
    }
    return(.proj_callback(backend, args, project, binary, env, timeout))
  }
  if (missing(bump_component)) {
    .proj_error(
      "unsupported_implicit_bump",
      paste0(
        "Choose an explicit bump component; no legacy configured ",
        "bump is inferred."
      )
    )
  }
  .proj_build_call(bump_component, args, backend, project, binary, env, timeout)
}
#' @rdname projr_build
#' @export
projr_build_major <- function(
  ...,
  backend = "cli",
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  .proj_build_call("major", list(...), backend, project, binary, env, timeout)
}
#' @rdname projr_build
#' @export
projr_build_minor <- function(
  ...,
  backend = "cli",
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  .proj_build_call("minor", list(...), backend, project, binary, env, timeout)
}
#' @rdname projr_build
#' @export
projr_build_patch <- function(
  ...,
  backend = "cli",
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  .proj_build_call("patch", list(...), backend, project, binary, env, timeout)
}
.proj_dev_argv <- function(
  scripts,
  args_engine,
  profile,
  pipeline,
  clear_output,
  execution_dir,
  steps,
  supplied
) {
  if (
    !is.null(profile) && !.proj_strings(profile, scalar = TRUE, empty = FALSE)
  ) {
    .proj_error(
      "invalid_arguments",
      "profile must be NULL or one profile-list string."
    )
  }
  if (
    !.proj_strings(clear_output, scalar = TRUE) ||
      !clear_output %in% c("none", "never", "pre", "post")
  ) {
    .proj_error("invalid_arguments", "Select a supported clear policy.")
  }
  if (!is.null(scripts) && !.proj_strings(scripts)) {
    .proj_error(
      "invalid_arguments",
      "scripts must be NULL or a character vector of paths and globs."
    )
  }
  # projr treats character() and "" as "run no scripts": a bare --scripts.
  none <- !is.null(scripts) && (!length(scripts) || identical(scripts, ""))
  if (!is.null(scripts) && !none && !all(nzchar(scripts))) {
    .proj_error("invalid_arguments", "scripts entries must be nonempty.")
  }
  c(
    .proj_execution_arg(execution_dir),
    if (!is.null(profile)) paste0("--profile=", profile),
    if ("clear_output" %in% supplied) {
      paste0(
        "--output-clear-stage=",
        if (clear_output == "never") "none" else clear_output
      )
    },
    .proj_steps_arg(steps, pipeline, scripts),
    .proj_pipeline_arg(pipeline),
    if (none) {
      "--scripts"
    } else if (!is.null(scripts)) {
      paste0("--scripts=", scripts)
    },
    .proj_engine_arg(args_engine)
  )
}

#' Preview configured steps without version or publication changes
#'
#' Arguments follow projr 0.9's `projr_build_dev()`. Development builds take no
#' archive arguments; those are production-only.
#'
#' @param scripts NULL for configured scripts, paths/globs/exclusions to run
#'   instead, or `character()`/`""` to run no scripts.
#' @param steps NULL to inherit selection, an unnamed character vector or an
#'   unnamed list of paths, globs, pipeline or exclude entries. Use plain
#'   nonblank strings and flat, unnamed sequences. Use character() or list()
#'   for no analysis. Incompatible with scripts and pipeline.
#' @param bump TRUE warns and runs an ordinary development build (projr 0.9).
#' @param old_dev_remove FALSE (projr's default is TRUE); TRUE requires an
#'   existing R callback because CLI previews never delete earlier
#'   development caches.
#' @param args_engine Named list of renderer options; see projr_build.
#' @param profile,pipeline,clear_output As for projr_build; clear_output
#'   defaults to never.
#' @param execution_dir NULL to inherit policy, or native/project.
#' @param backend,project,binary,env,timeout See projr_yml_get.
#' @return Invisible TRUE on CLI success; callback results stay unchanged.
#' @export
projr_build_dev <- function(
  scripts = NULL,
  bump = FALSE,
  old_dev_remove = FALSE,
  args_engine = list(),
  profile = NULL,
  pipeline = NULL,
  clear_output = "never",
  backend = "cli",
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf,
  execution_dir = NULL,
  steps = NULL
) {
  supplied <- names(match.call())[-1L]
  values <- list(
    scripts = scripts,
    bump = bump,
    old_dev_remove = old_dev_remove,
    args_engine = args_engine,
    profile = profile,
    pipeline = pipeline,
    clear_output = clear_output,
    execution_dir = execution_dir,
    steps = steps
  )
  if (is.function(backend)) {
    return(.proj_callback(
      backend,
      values[intersect(names(values), supplied)],
      project,
      binary,
      env,
      timeout
    ))
  }
  .proj_cli_backend(backend)
  if (.proj_flag(old_dev_remove)) {
    .proj_error(
      "unsupported_arguments",
      paste0(
        "CLI previews never delete earlier development caches. Use ",
        "old_dev_remove = FALSE or an explicit existing R function."
      )
    )
  }
  if (.proj_flag(bump)) {
    warning(
      "Development builds do not change the project version. ",
      "Remove bump = TRUE.",
      call. = FALSE
    )
  }
  argv <- .proj_dev_argv(
    scripts,
    args_engine,
    profile,
    pipeline,
    clear_output,
    execution_dir,
    steps,
    supplied
  )
  .proj_build_root(project, binary, env, timeout)
  .proj_complete(.proj_newer_options(
    proj_cli("build-dev", argv, project, binary, env, timeout),
    argv,
    binary,
    env
  ))
}

#' Resolve one logical project path without creating directories
#' @param label One declared logical label or supported builtin.
#' @param ... Unnamed character scalar fragments.
#' @param create FALSE for CLI lookup; TRUE requires an existing R callback.
#' @param format auto, relative or absolute. Omission preserves core configured
#'   policy.
#' @param safe Use the captured versioned safe target or configured final
#'   target.
#' @param backend,project,binary,env,timeout See projr_yml_get.
#' @return One character path, or the existing callback result.
#' @export
projr_path_get <- function(
  label,
  ...,
  create = FALSE,
  format = c("auto", "relative", "absolute"),
  safe = TRUE,
  backend = "cli",
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  parts <- list(...)
  supplied <- names(match.call())[-1L]
  if (is.function(backend)) {
    flags <- list(create = create, format = format, safe = safe)
    return(.proj_callback(
      backend,
      c(list(label = label), parts, flags[intersect(names(flags), supplied)]),
      project,
      binary,
      env,
      timeout
    ))
  }
  .proj_cli_backend(backend)
  if (
    !.proj_strings(label, scalar = TRUE, empty = FALSE) ||
      !all(vapply(parts, .proj_strings, logical(1), scalar = TRUE)) ||
      (!is.null(names(parts)) && any(nzchar(names(parts))))
  ) {
    .proj_error(
      "invalid_arguments",
      paste0(
        "Use one label and unnamed character scalar fragments; use ",
        "format for path presentation."
      )
    )
  }
  if (tolower(label) %in% c("code", "data")) {
    .proj_error(
      "unsupported_legacy_label",
      paste0(
        "Legacy code/data lookups have special behavior. Use ",
        "explicit supported CLI roles or an existing R function ",
        "backend."
      )
    )
  }
  if (.proj_flag(create)) {
    .proj_error(
      "unsupported_creation",
      paste0(
        "CLI lookup is read-only. Create the analysis folder ",
        "explicitly or choose an existing R function backend."
      )
    )
  }
  safe <- .proj_flag(safe)
  selected <- tryCatch(
    match.arg(format, c("auto", "relative", "absolute")),
    error = function(e) {
      .proj_error(
        "invalid_arguments",
        "format must be auto, relative or absolute."
      )
    }
  )
  args <- c(
    "--label",
    label,
    paste0("--target=", if (safe) "safe" else "final"),
    if ("format" %in% supplied) paste0("--format=", selected),
    "--",
    unlist(parts, use.names = FALSE)
  )
  reply <- proj_cli("path get", args, project, binary, env, timeout)
  path <- .proj_query_value(reply, "path")
  if (!.proj_strings(path, scalar = TRUE, empty = FALSE)) {
    .proj_error("invalid_protocol", "The CLI returned an invalid path.")
  }
  .proj_r_path(path)
}

#' Read the captured VERSION using the CLI canonical spelling
#' @param backend,project,binary,env,timeout See projr_yml_get.
#' @return Character version without v, or unchanged callback result.
#' @export
projr_version_get <- function(
  backend = "cli",
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  if (is.function(backend)) {
    return(.proj_callback(backend, list(), project, binary, env, timeout))
  }
  .proj_cli_backend(backend)
  .proj_version_root(project, binary, env, timeout)
  reply <- proj_cli("version get", "--no-v", project, binary, env, timeout)
  text <- .proj_query_value(reply, "text")
  if (!.proj_strings(text, scalar = TRUE, empty = FALSE)) {
    .proj_error("invalid_protocol", "The CLI returned invalid version text.")
  }
  text
}
#' Set VERSION and synchronize existing DESCRIPTION unless disabled in settings
#' @param version One CLI-supported version string.
#' @param only_if_exists Leave an absent VERSION absent when TRUE.
#' @param backend,project,binary,env,timeout See projr_yml_get.
#' @return Invisible TRUE on CLI success/no-op; callback result otherwise.
#' @export
projr_version_set <- function(
  version,
  only_if_exists = TRUE,
  backend = "cli",
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  if (missing(version)) {
    .proj_error("invalid_arguments", "Supply a version string.")
  }
  if (is.function(backend)) {
    args <- list(version = version)
    if (!missing(only_if_exists)) {
      args$only_if_exists <- only_if_exists
    }
    return(.proj_callback(backend, args, project, binary, env, timeout))
  }
  .proj_cli_backend(backend)
  if (!.proj_strings(version, scalar = TRUE, empty = FALSE)) {
    .proj_error(
      "unsupported_version_value",
      "Use a version string or an existing R function for R version objects."
    )
  }
  only_if_exists <- .proj_flag(only_if_exists)
  root <- .proj_version_root(project, binary, env, timeout)
  if (only_if_exists && !file.exists(file.path(root, "VERSION"))) {
    return(invisible(TRUE))
  }
  .proj_complete(proj_cli(
    "version set",
    c("--", version),
    project,
    binary,
    env,
    timeout
  ))
}
