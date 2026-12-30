library(projcli)
code <- function(expr, expected) {
  got <- tryCatch(force(expr), projcli_error = identity)
  stopifnot(inherits(got, "projcli_error"), identical(got$code, expected))
  invisible(got)
}
# Replace the transport with a recorder: argument vectors are checked without a
# CLI, and replies follow the protocol result shapes.
recorder <- new.env()
recorder$calls <- list()
fake <- function(
  command = "capabilities",
  args = character(),
  project = NULL,
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  recorder$calls[[length(recorder$calls) + 1L]] <- list(
    command = command,
    args = args,
    project = project
  )
  installed <- list(
    labels = list(list(
      label = "raw-data",
      path = "/abs/raw",
      status = "installed"
    ))
  )
  result <- switch(
    command,
    "path get" = list(path = "/abs/project"),
    "build" = ,
    "build-dev" = list(completed = TRUE),
    "restore" = list(
      restore = c(list(version = "1.2.3", source = "local:arch"), installed)
    ),
    "get local" = ,
    "get github" = list(get = c(list(version = "1.2.3"), installed)),
    "source" = list(source = list(labels = list())),
    "restore-repo" = list(
      restore_repo = list(path = "/abs/clone", source = list(labels = list()))
    ),
    "history" = list(history = list(entries = list())),
    "publish retry" = list(published = "v1.2.3")
  )
  list(result = result)
}
namespace <- asNamespace("projcli")
original <- get("proj_cli", namespace)
unlockBinding("proj_cli", namespace)
assign("proj_cli", fake, namespace)
last <- function(command) {
  for (call in rev(recorder$calls)) {
    if (identical(call$command, command)) return(call$args)
  }
  stop("no call")
}

stopifnot(isTRUE(projr_build_patch(
  msg = "m",
  pipeline = c("prep", "fit*"),
  archive_github = TRUE,
  archive_local = c("output", "raw-data"),
  always_archive = FALSE,
  args_engine = list(rmd = list(quiet = TRUE, params = list(n = 2)))
)))
stopifnot(identical(
  last("build"),
  c(
    "--patch",
    "--description=m",
    "--pipeline=prep,fit*",
    "--archive-github",
    "--archive-local=output",
    "--archive-local=raw-data",
    "--always-archive=false",
    '--args-engine={"rmd":{"quiet":true,"params":{"n":2}}}'
  )
))
# Defaults send nothing new, so older CLIs keep working.
projr_build("minor")
stopifnot(identical(last("build"), "--minor"))
projr_build_major(args_engine = list(quiet = TRUE), pipeline = FALSE)
stopifnot(identical(
  last("build"),
  c("--major", "--pipeline=false", '--args-engine={"quiet":true}')
))
# Empty lists are JSON objects, as the CLI expects for option groups.
projr_build_patch(args_engine = list(rmd = list(params = list())))
stopifnot(identical(
  last("build"),
  c("--patch", '--args-engine={"rmd":{"params":{}}}')
))
code(projr_build_patch(args_engine = list(TRUE)), "invalid_arguments")
code(projr_build_patch(args_engine = "quiet"), "invalid_arguments")
code(projr_build_patch(pipeline = TRUE), "invalid_arguments")
code(projr_build_patch(pipeline = "a,b"), "invalid_arguments")
code(projr_build_patch(archive_local = NA), "invalid_arguments")
code(projr_build_patch(archive_github = character()), "invalid_arguments")
# projr treats NULL like FALSE: no archive flag is sent.
projr_build_patch(archive_github = NULL, archive_local = NULL)
stopifnot(!any(grepl("^--archive-", last("build"))))
code(projr_build_patch(always_archive = "yes"), "invalid_arguments")
# Archive arguments are production-only, as in projr.
dev_archive <- tryCatch(projr_build_dev(archive_local = TRUE), error = identity)
stopifnot(
  inherits(dev_archive, "error"),
  !inherits(dev_archive, "projcli_error")
)

projr_build_dev(
  scripts = c("a.R", "!b.R"),
  pipeline = "p",
  args_engine = list(quiet = TRUE)
)
stopifnot(identical(
  last("build-dev"),
  c(
    "--pipeline=p",
    "--scripts=a.R",
    "--scripts=!b.R",
    '--args-engine={"quiet":true}'
  )
))
projr_build_dev(scripts = character())
stopifnot(identical(last("build-dev"), "--scripts"))
projr_build_dev(scripts = "")
stopifnot(identical(last("build-dev"), "--scripts"))
projr_build_dev()
stopifnot(identical(last("build-dev"), character()))
bumped <- tryCatch(projr_build_dev(bump = TRUE), warning = identity)
stopifnot(inherits(bumped, "warning"))
code(projr_build_dev(scripts = c("a.R", "")), "invalid_arguments")
code(projr_build_dev(scripts = NA_character_), "invalid_arguments")

# Keep the outer JSON array even for one path, and preserve empty overrides.
projr_build_patch(steps = NULL)
stopifnot(identical(last("build"), "--patch"))
projr_build_dev(steps = character())
stopifnot(identical(last("build-dev"), "--steps=[]"))
projr_build_minor(steps = list())
stopifnot(identical(last("build"), c("--minor", "--steps=[]")))
projr_build_dev(steps = "one file.R")
stopifnot(identical(last("build-dev"), '--steps=["one file.R"]'))
projr_build("major", "message", steps = c("a.R", "a.R"))
stopifnot(identical(
  last("build"),
  c("--major", "--description=message", '--steps=["a.R","a.R"]')
))
ordered <- list("*.R", list(exclude = "b.R"), list(pipeline = c("fit", "x*")))
projr_build_patch(steps = ordered)
stopifnot(identical(
  last("build"),
  c("--patch", '--steps=["*.R",{"exclude":"b.R"},{"pipeline":["fit","x*"]}]')
))
projr_build_dev(steps = list(list(pipeline = list("fit"))))
stopifnot(identical(last("build-dev"), '--steps=[{"pipeline":["fit"]}]'))
projr_build_dev(steps = list(list(pipeline = "fit")))
stopifnot(identical(last("build-dev"), '--steps=[{"pipeline":"fit"}]'))
callback <- function(...) list(...)
quoted <- quote(stop("evaluated"))
echo_steps <- function(steps) steps
stopifnot(
  identical(projr_build_dev(steps = quoted, backend = echo_steps), quoted),
  identical(projr_build_patch(steps = quoted, backend = echo_steps), quoted),
  identical(projr_build_dev(backend = callback), list()),
  identical(
    projr_build_dev(steps = ordered, backend = callback),
    list(steps = ordered)
  )
)
before <- length(recorder$calls)
code(
  projr_build_dev(steps = list(list(pipeline = list()))),
  "invalid_arguments"
)
code(projr_build_dev(character(), steps = list()), "invalid_arguments")
code(projr_build_patch(pipeline = FALSE, steps = "a.R"), "invalid_arguments")
code(projr_build_dev(pipeline = "fit", steps = list()), "invalid_arguments")
code(projr_build_patch(steps = quote(stop("evaluated"))), "invalid_arguments")
code(projr_build_patch(steps = list(pipeline = "fit")), "invalid_arguments")
unencodable <- rawToChar(as.raw(255))
Encoding(unencodable) <- "bytes"
for (bad in list(
  c(exclude = "scratch.R"),
  list(c(exclude = "scratch.R")),
  matrix("a.R"),
  matrix(list("a.R")),
  list(matrix("a.R")),
  list(I("a.R")),
  list(data.frame(pipeline = "fit")),
  unencodable,
  " \t",
  list(list(exclude = NA)),
  list(list(exclude = "  ")),
  list(list(exclude = matrix("a.R"))),
  list(list(pipeline = c(name = "fit"))),
  list(list(pipeline = list(name = "fit"))),
  list(list(pipeline = c("fit", "\u00a0"))),
  list(list(pipeline = list("fit", 1L))),
  list(list(pipeline = list("fit", " "))),
  list(list(pipeline = matrix("fit"))),
  list(list(pipeline = matrix(list("fit"))))
)) {
  code(projr_build_patch(steps = bad), "invalid_arguments")
  code(projr_build_dev(steps = bad), "invalid_arguments")
}
code(
  projr_build_dev(steps = list(list(pipeline = "fit", script = "a.R"))),
  "invalid_arguments"
)
stopifnot(length(recorder$calls) == before)

# Restore, get, source, restore-repo and history.
stopifnot(isTRUE(projr_restore(
  label = c("raw-data", "raw-extra"),
  version = "1.2.3",
  destination = "local:arch",
  clear = TRUE,
  profile = "ci"
)))
stopifnot(identical(
  last("restore"),
  c(
    "--label=raw-data",
    "--label=raw-extra",
    "--version=1.2.3",
    "--destination=local:arch",
    "--clear",
    "--profile=ci"
  )
))
projr_restore()
stopifnot(identical(last("restore"), character()))
stopifnot(isTRUE(projr_publish_retry(version = "1.2.3")))
stopifnot(identical(last("publish retry"), "--version=1.2.3"))
projr_publish_retry()
stopifnot(identical(last("publish retry"), character()))
code(projr_publish_retry(version = c("1", "2")), "invalid_arguments")
paths <- projr_get_local(path = "../producer", label = "raw-data", out = "got")
stopifnot(
  identical(paths, c("raw-data" = "/abs/raw")),
  identical(
    last("get local"),
    c("--path=../producer", "--label=raw-data", "--out=got")
  )
)
projr_get(
  "github",
  repo = "o/r@dev",
  tag = "v1",
  version = "1.2.3",
  overwrite = TRUE
)
stopifnot(identical(
  last("get github"),
  c("--repo=o/r@dev", "--tag=v1", "--version=1.2.3", "--out=.", "--overwrite")
))
code(projr_get("other"), "invalid_arguments")
code(projr_get_local(remote = c("a", "b")), "invalid_arguments")
stopifnot(isTRUE(projr_source(
  label = "raw-data",
  remote = "local:arch",
  version = "1.2",
  cue = "always",
  strategy = "sync-diff",
  inspect = "file",
  conflict = "remote"
)))
stopifnot(identical(
  last("source"),
  c(
    "--label=raw-data",
    "--remote=local:arch",
    "--version=1.2",
    "--cue=always",
    "--strategy=sync-diff",
    "--inspect=file",
    "--conflict=remote"
  )
))
stopifnot(isTRUE(projr_restore_repo("o/r", "copy", label = "raw-data")))
stopifnot(
  identical(last("restore-repo"), c("--label=raw-data", "--", "o/r", "copy")),
  is.null(recorder$calls[[length(recorder$calls)]]$project)
)
projr_restore_repo_wd("-odd/name")
stopifnot(identical(last("restore-repo"), c("--", "-odd/name", ".")))
stopifnot(identical(proj_history(limit = 5), list(entries = list())))
stopifnot(identical(last("history"), "--limit=5"))
proj_history("attempt-1")
stopifnot(identical(last("history"), c("--attempt=attempt-1", "--limit=20")))
code(proj_history(limit = 0), "invalid_arguments")
code(proj_history(limit = 1.5), "invalid_arguments")
code(proj_history(limit = 101), "invalid_arguments")
code(projr_restore_repo_wd("o/r", backend = "legacy"), "invalid_backend")
before <- length(recorder$calls)
code(projr_restore(label = character()), "invalid_arguments")
stopifnot(length(recorder$calls) == before)

# Explicit callbacks receive only supplied projr arguments.
stopifnot(
  identical(
    projr_restore(label = "raw", backend = function(...) list(...)),
    list(label = "raw")
  ),
  identical(
    projr_get_github(repo = "o/r", backend = function(...) list(...)),
    list(repo = "o/r")
  ),
  identical(
    projr_source(conflict = "local", backend = function(...) list(...)),
    list(conflict = "local")
  ),
  identical(
    projr_restore_repo_wd("o/r", backend = function(...) list(...)),
    list(repo = "o/r")
  )
)

# An old CLI: unadvertised commands and unknown build options name the
# requirement. A current CLI's own rejection keeps its message.
advertised <- list("capabilities", "build")
assign(
  "proj_cli",
  function(command = "capabilities", ...) {
    if (command == "capabilities") {
      return(list(result = list(machine_commands = advertised)))
    }
    if (command %in% c("build", "build-dev")) {
      get(".proj_error", namespace)("invalid_arguments", "rejected", 2L)
    }
    if (command != "path get") {
      get(".proj_error", namespace)("unsupported_command", "not advertised")
    }
    list(result = list(path = "/abs/project"))
  },
  namespace
)
old <- code(projr_restore(), "unsupported_command")
stopifnot(grepl("'restore'", old$message, fixed = TRUE))
old <- code(projr_build_patch(archive_local = TRUE), "invalid_arguments")
stopifnot(grepl("newer than 0.4.0-preview.6", old$message, fixed = TRUE))
old <- code(projr_build_patch(), "invalid_arguments")
stopifnot(identical(old$message, "rejected"))
advertised <- list("capabilities", "build", "restore")
old <- code(projr_build_patch(pipeline = " "), "invalid_arguments")
stopifnot(identical(old$message, "rejected"))
assign("proj_cli", original, namespace)
lockBinding("proj_cli", namespace)
# Machine help can return capabilities even for an advertised command.
probe <- proj_cli
environment(probe) <- new.env(parent = namespace)
environment(probe)$.proj_binary <- function(binary) "fake-proj"
environment(probe)$.proj_process <- function(...) {
  list(
    cli_version = "1.0.0",
    result = list(
      capability_version = 1L,
      non_interactive = TRUE,
      machine_commands = list("capabilities", "build")
    )
  )
}
stopifnot(
  probe("capabilities")$result$capability_version == 1L,
  identical(probe(c(check = "capabilities")), probe())
)
code(probe(c(check = "capabilities"), "extra"), "invalid_arguments")
code(probe("build"), "invalid_protocol")
# A subcommand's --version=<value> passes the transport; the bare flag does not.
argv <- get(".proj_argv", namespace)
stopifnot(identical(
  tail(argv("restore", "--version=1.2.3", NULL), 1L),
  "--version=1.2.3"
))
code(argv("restore", "--version", NULL), "invalid_arguments")
code(argv("restore", "-V", NULL), "invalid_arguments")
cat("PASS projr 0.9 build, restore, get, source and history argument vectors\n")

binary <- Sys.getenv("PROJCLI_R_API_TEST_BINARY", unset = "")
if (!nzchar(binary)) {
  cat("SKIP projr 0.9 parity integration: candidate supplied by CI\n")
} else {
  stopifnot(file.exists(binary))
  run <- function() {
    base <- tempfile("R parity ")
    dir.create(base)
    base <- normalizePath(base, winslash = "/")
    on.exit(unlink(base, recursive = TRUE, force = TRUE), add = TRUE)
    code(proj_cli("init", "help", base, binary), "invalid_protocol")
    files <- function(dir) {
      names <- sort(list.files(dir, recursive = TRUE, all.files = TRUE))
      contents <- lapply(file.path(dir, names), function(f) {
        readBin(f, "raw", n = file.info(f)$size)
      })
      names(contents) <- names
      contents
    }
    write_yaml <- function(path, value) {
      writeLines(jsonlite::toJSON(value, auto_unbox = TRUE), path)
    }
    # Record outside the project so preview recovery leaves the trace intact.
    project <- file.path(base, "ordered")
    dir.create(project)
    writeLines("v1.2.3", file.path(project, "VERSION"))
    writeLines(
      c(
        "directories: {output: {path: results}}",
        "pipelines:",
        "  fit: {steps: [fit.R], hooks: {pre: [pre.R], post: [post.R]}}",
        "build:",
        "  git: false",
        "  restrictions: {not_behind_remote: false}",
        "  steps: [usual.R]"
      ),
      file.path(project, "_projr.yml")
    )
    trace <- file.path(base, "events")
    for (name in c("pre", "post", "fit", "extra", "usual")) {
      writeLines(
        sprintf('write("%s", "../events", append = TRUE)', name),
        file.path(project, paste0(name, ".R"))
      )
    }
    for (build in list(projr_build_dev, projr_build_patch)) {
      build(
        steps = list("extra.R", list(pipeline = "fit"), "extra.R"),
        execution_dir = "project",
        project = project,
        binary = binary
      )
      stopifnot(identical(
        readLines(trace),
        c("pre", "extra", "fit", "extra", "post")
      ))
      unlink(trace)
      build(
        steps = list(),
        project = project,
        binary = binary,
        execution_dir = "project"
      )
      stopifnot(!file.exists(trace))
    }
    cat("PASS ordered steps and empty overrides in preview and production\n")

    producer <- file.path(base, "producer")
    store <- file.path(base, "store")
    dir.create(file.path(producer, "input", "sub"), recursive = TRUE)
    writeLines("v1.2.3", file.path(producer, "VERSION"))
    writeLines("nested", file.path(producer, "input", "sub", "notes.txt"))
    writeLines("abc", file.path(producer, "input", "data.csv"))
    writeLines('cat("analysis ran\\n")', file.path(producer, "analysis.R"))
    write_yaml(
      file.path(producer, "_projr.yml"),
      list(
        directories = list(
          "raw-data" = list(path = "input"),
          output = list(path = "results"),
          cache = list(path = "_tmp")
        ),
        build = list(
          scripts = list("analysis.R"),
          git = FALSE,
          restrictions = list(not_behind_remote = FALSE),
          dest = list("arch")
        ),
        remotes = list(
          local = list(
            arch = list(
              path = store,
              content = list("raw-data"),
              send = list(inspect = "file")
            )
          )
        )
      )
    )
    args <- list(project = producer, binary = binary)
    call <- function(fn, ...) do.call(fn, c(list(...), args))

    # Renderer options reach the CLI as JSON: the selected R script engine takes
    # no options directly, and an unselected grouped engine is ignored.
    code(
      call(projr_build_dev, args_engine = list(quiet = TRUE)),
      "command_failed"
    )
    stopifnot(isTRUE(call(
      projr_build_dev,
      args_engine = list(rmd = list(quiet = TRUE)),
      pipeline = FALSE
    )))
    stopifnot(isTRUE(call(projr_build_dev, scripts = character())))

    # One-off local archive with labels and a cue, then a production history.
    stopifnot(isTRUE(call(
      projr_build_patch,
      archive_local = "raw-data",
      always_archive = FALSE,
      args_engine = list(rmd = list(quiet = TRUE))
    )))
    stopifnot(
      call(projr_version_get) == "1.2.4.1",
      identical(
        files(file.path(producer, "_archive", "raw-data", "v1.2.4")),
        files(file.path(producer, "input"))
      ),
      identical(
        files(file.path(store, "raw-data", "v1.2.4")),
        files(file.path(producer, "input"))
      )
    )
    history <- call(proj_history, limit = 5)
    stopifnot(length(history$entries) >= 1L)

    # Restore a deleted input from the recorded local remote.
    unlink(file.path(producer, "input", "data.csv"))
    # An explicit version exercises the transport's --version=<value> path.
    stopifnot(isTRUE(call(
      projr_restore,
      version = "1.2.4",
      destination = "local:arch"
    )))
    stopifnot(readLines(file.path(producer, "input", "data.csv")) == "abc")

    # A consumer fetches from the same store and copies from the producer.
    consumer <- file.path(base, "consumer")
    dir.create(consumer)
    write_yaml(
      file.path(consumer, "_projr.yml"),
      list(
        directories = list(
          "raw-data" = list(path = "input"),
          output = list(path = "results")
        ),
        build = list(scripts = list(), git = FALSE),
        remotes = list(local = list(arch = list(path = store)))
      )
    )
    stopifnot(isTRUE(projr_source(
      remote = "local:arch",
      version = "1.2.4",
      project = consumer,
      binary = binary
    )))
    stopifnot(identical(
      files(file.path(consumer, "input")),
      files(file.path(producer, "input"))
    ))
    out <- file.path(base, "copied")
    got <- projr_get_local(
      path = producer,
      label = "raw-data",
      out = out,
      project = consumer,
      binary = binary
    )
    stopifnot(
      identical(names(got), "raw-data"),
      identical(
        normalizePath(got[["raw-data"]], winslash = "/"),
        normalizePath(file.path(out, "raw-data"), winslash = "/")
      ),
      identical(files(got[["raw-data"]]), files(file.path(producer, "input")))
    )
    code(
      projr_get_local(
        path = file.path(base, "missing"),
        project = consumer,
        binary = binary
      ),
      "command_failed"
    )

    # restore-repo clones from a local bare "server" and fetches the inputs.
    git <- Sys.which("git")
    if (!nzchar(git)) {
      stop("git is required for the restore-repo integration")
    }
    git_env <- c(
      GIT_CONFIG_NOSYSTEM = "1",
      GIT_CONFIG_GLOBAL = file.path(base, ".no-global-gitconfig")
    )
    run_git <- function(...) {
      status <- processx::run(
        git,
        c(
          "-c",
          "user.name=Fixture",
          "-c",
          "user.email=fixture@example.invalid",
          "-c",
          "commit.gpgsign=false",
          "-c",
          "core.autocrlf=false",
          ...
        ),
        env = c("current", git_env),
        error_on_status = FALSE
      )$status
      stopifnot(status == 0L)
    }
    server <- file.path(base, "server")
    bare <- file.path(server, "owner", "analysis.git")
    dir.create(bare, recursive = TRUE)
    run_git("init", "--quiet", "--bare", bare)
    run_git("-C", bare, "symbolic-ref", "HEAD", "refs/heads/main")
    unlink(file.path(consumer, "input"), recursive = TRUE)
    unlink(file.path(consumer, ".projr"), recursive = TRUE)
    run_git("-C", consumer, "init", "--quiet")
    run_git("-C", consumer, "add", "_projr.yml")
    run_git("-C", consumer, "commit", "--quiet", "-m", "fixture")
    run_git("-C", consumer, "push", "--quiet", bare, "HEAD:refs/heads/main")
    clones <- file.path(base, "clones")
    dir.create(clones)
    old_wd <- setwd(clones)
    on.exit(setwd(old_wd), add = TRUE, after = FALSE)
    stopifnot(isTRUE(projr_restore_repo(
      "owner/analysis",
      "copy",
      remote = "local:arch",
      binary = binary,
      env = c(GITHUB_SERVER_URL = server, git_env)
    )))
    stopifnot(identical(
      files(file.path(clones, "copy", "input")),
      files(file.path(producer, "input"))
    ))
    code(
      projr_restore_repo(
        "owner/analysis",
        "copy",
        binary = binary,
        env = c(GITHUB_SERVER_URL = server, git_env)
      ),
      "command_failed"
    )
    cat(
      paste0(
        "PASS projr 0.9 parity integration: args_engine, pipeline, scripts, ",
        "one-off archive, history, restore, source, get and restore-repo\n"
      )
    )
  }
  run()
}
