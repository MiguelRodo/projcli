# Remote-only native acceptance; dependencies must be provisioned explicitly.
stopifnot(identical(Sys.getenv("PROJCLI_R_HOUSEKEEPING_REQUIRED"), "1"))
binary <- Sys.getenv("PROJCLI_R_API_TEST_BINARY")
stopifnot(nzchar(binary), file.exists(binary))
for (package in c("processx", "devtools", "rmarkdown", "renv", "jsonlite")) {
  stopifnot(requireNamespace(package, quietly = TRUE))
}
root <- tempfile("R housekeeping with spaces ")
dir.create(root)
root <- normalizePath(root, winslash = "/", mustWork = TRUE)
# The fixture owns only its temporary root; retained on failure.
run <- function(args, success = TRUE, env = character()) {
  environment <- Sys.getenv()
  environment <- environment[
    !names(environment) %in%
      c(
        "PROJ_PROJECT_ROOT",
        "PROJ_RUN_CONTEXT",
        "PROJR_PROFILE",
        "QUARTO_PROFILE"
      )
  ]
  environment <- environment[!toupper(names(environment)) %in% names(env)]
  environment[names(env)] <- env
  result <- processx::run(
    binary,
    c("--non-interactive", "--project", root, args),
    wd = root,
    error_on_status = FALSE,
    env = environment
  )
  if (!identical(result$status == 0L, success)) {
    diagnostics <- paste(result$stdout, result$stderr)
    stop(
      "Unexpected native housekeeping status ",
      result$status,
      ": ",
      substr(
        diagnostics,
        max(1L, nchar(diagnostics) - 700L),
        nchar(diagnostics)
      ),
      call. = FALSE
    )
  }
  result
}
writeLines("Preserve plain README", file.path(root, "README.md"))
run(c("init", "readme", "--rmd", "--title", "A: quoted project"))
stopifnot(identical(
  readLines(file.path(root, "README.md")),
  "Preserve plain README"
))
# Explicit bare setup, not restoration; no broad installs in this fixture.
run(c("init", "renv"))
stopifnot(
  file.exists(file.path(root, "renv.lock")),
  file.exists(file.path(root, "renv/activate.R")),
  file.exists(file.path(root, ".Rprofile"))
)
# Simulate a fresh checkout with the standard activation profile and no project
# library. A snapshot may use provisioned R libraries; it must never bootstrap.
stopifnot(any(grepl(
  "renv/activate.R",
  readLines(file.path(root, ".Rprofile"))
)))
unlink(file.path(root, "renv/library"), recursive = TRUE)
writeLines("build: {scripts: [], git: false}", file.path(root, "_projr.yml"))
writeLines("1.2.3", file.path(root, "VERSION"))
run(c("build", "--patch"))
stopifnot(!dir.exists(file.path(root, "renv/library")))
# The following mixed-task fixture uses the provisioned renderer library.
unlink(file.path(root, ".Rprofile"))
# A post-only build must leave the preexisting lockfile intact for the start
# hook, then snapshot with the current R version after analysis.
lock_path <- file.path(root, "renv.lock")
stale_lock <- jsonlite::fromJSON(lock_path, simplifyVector = FALSE)
stale_lock$R$Version <- "0.0.1"
jsonlite::write_json(stale_lock, lock_path, auto_unbox = TRUE, pretty = TRUE)
writeLines(
  c(
    "lock <- jsonlite::fromJSON('renv.lock', simplifyVector = FALSE)",
    "writeLines(lock$R$Version, 'snapshot-hook-version')"
  ),
  file.path(root, "inspect-lock.R")
)
writeLines(
  c(
    "lock <- jsonlite::fromJSON('renv.lock', simplifyVector = FALSE)",
    "lock$R$Version <- '0.0.2'",
    "jsonlite::write_json(lock, 'renv.lock', auto_unbox = TRUE, pretty = TRUE)"
  ),
  file.path(root, "analysis.R")
)
writeLines(
  c(
    "build:",
    "  git: false",
    "  scripts: [analysis.R]",
    "  renv: post",
    "  r: {readme: false}",
    "  hooks: {pre: [inspect-lock.R]}"
  ),
  file.path(root, "_projr.yml")
)
run(c("build", "--patch"))
stopifnot(
  identical(readLines(file.path(root, "snapshot-hook-version")), "0.0.1"),
  identical(
    jsonlite::fromJSON(lock_path, simplifyVector = FALSE)$R$Version,
    as.character(getRversion())
  )
)
unlink(file.path(
  root,
  c("inspect-lock.R", "analysis.R", "snapshot-hook-version")
))
fence <- strrep(intToUtf8(96L), 3L)
writeLines(
  c(
    "---",
    "output: md_document",
    "---",
    "",
    paste0(fence, "{r}"),
    "library(",
    "    housekeepingfixture",
    ")",
    "cat('Housekeeping result: ', answer())",
    "writeLines(find.package('housekeepingfixture'), 'readme-library')",
    fence
  ),
  file.path(root, "README.Rmd")
)
dir.create(file.path(root, "R"))
writeLines(
  c(
    "Package: housekeepingfixture",
    "Version: 1.2.3",
    "Title: Housekeeping Fixture",
    "Description: A minimal documentation fixture.",
    paste0(
      "Authors@R: person('Test', 'Author', ",
      "email='test@example.invalid', role=c('aut','cre'))"
    ),
    "License: MIT",
    "Encoding: UTF-8"
  ),
  file.path(root, "DESCRIPTION")
)
writeLines(
  c(
    "#' Return a value",
    "#' @return Forty two.",
    "#' @export",
    "answer <- function() 42"
  ),
  file.path(root, "R/answer.R")
)
writeLines("v1.2.3.7", file.path(root, "VERSION"))
# Explicit native executable also exercises Windows R installation paths.
executable <- unname(Sys.which("Rscript"))
stopifnot(nzchar(executable))
config <- c(
  "config:",
  "  r:",
  paste0("    rscript: ", jsonlite::toJSON(executable, auto_unbox = TRUE)),
  "build:",
  "  scripts: []",
  "  git: false",
  "  r: {document: true}"
)
writeLines(config, file.path(root, "_projr.yml"))
prior <- readBin(file.path(root, "README.md"), "raw", n = 1e6)
run("build-dev")
stopifnot(
  identical(readBin(file.path(root, "README.md"), "raw", n = 1e6), prior),
  !dir.exists(file.path(root, "man"))
)
run(c("build", "--patch"))
stopifnot(
  file.exists(file.path(root, "man/answer.Rd")),
  !dir.exists(readLines(file.path(root, "readme-library"))),
  any(grepl(
    "export(answer)",
    readLines(file.path(root, "NAMESPACE")),
    fixed = TRUE
  )),
  any(grepl(
    "Housekeeping result:.*42",
    readLines(file.path(root, "README.md"))
  ))
)
lock <- jsonlite::fromJSON(file.path(root, "renv.lock"), simplifyVector = FALSE)
stopifnot(is.list(lock$R), !is.null(lock$R$Version))
paths <- c(
  "VERSION",
  "renv.lock",
  "README.md",
  "NAMESPACE",
  "DESCRIPTION",
  "man/answer.Rd"
)
before <- lapply(file.path(root, paths), function(path) {
  readBin(path, "raw", n = 1e7)
})
writeLines(
  c(
    "---",
    "output: md_document",
    "---",
    paste0(fence, "{r}"),
    "stop('deliberate README failure')",
    fence
  ),
  file.path(root, "README.Rmd")
)
failure <- run(c("build", "--patch"), success = FALSE)
stopifnot(grepl(
  "deliberate README failure",
  paste(failure$stdout, failure$stderr),
  fixed = TRUE
))
after <- lapply(file.path(root, paths), function(path) {
  readBin(path, "raw", n = 1e7)
})
stopifnot(identical(before, after))
unlink(file.path(root, "README.Rmd"))
# An uninstalled project package follows the installed renv's own self policy.
# renv 1.1.5 and 1.2.2 ignore self by default, even with this field.
cat(
  "Config/renv/snapshot/include-self: true\n",
  file = file.path(root, "DESCRIPTION"),
  append = TRUE
)
writeLines("housekeepingfixture::answer()", file.path(root, "reference.R"))
writeLines("build: {scripts: [], git: false}", file.path(root, "_projr.yml"))
run(c("build", "--patch"))
unlink(file.path(root, "reference.R"))
# Post-only still detects a missing dependency before hooks or a new snapshot.
writeLines("library(projclimissingfixture)", file.path(root, "missing.R"))
writeLines("file.create('hook-ran')", file.path(root, "start.R"))
writeLines(
  c(
    config,
    "  renv: post",
    "  hooks: {pre: [start.R]}",
    "  dest: fixture",
    "  restrictions: {not_behind_remote: false}",
    "remotes:",
    "  github:",
    "    fixture: {repo: owner/repo, tag: fixture, content: [output]}",
    "directories:",
    "  output: {path: output}"
  ),
  file.path(root, "_projr.yml")
)
# If preflight regresses it would reach Release setup at this loopback origin.
github <- c(
  GITHUB_API_URL = "http://127.0.0.1:1",
  GITHUB_PAT = "fixture-token"
)
unrelated <- file.path(root, "notes.txt")
writeLines("untouched", unrelated)
unrelated_alias <- file.path(root, "notes-copy.txt")
if (.Platform$OS.type == "unix") {
  stopifnot(file.link(unrelated, unrelated_alias))
}
Sys.setFileTime(unrelated, as.POSIXct("2001-01-01", tz = "UTC"))
unrelated_mtime <- file.mtime(unrelated)
dir.create(file.path(root, "output"))
untouched_output <- file.path(root, "output", "untouched.txt")
writeLines("untouched", untouched_output)
Sys.setFileTime(untouched_output, unrelated_mtime)
output_mtime <- file.mtime(untouched_output)
managed <- file.path(root, "managed.txt")
writeLines("abcd", managed)
lock_before <- readBin(file.path(root, "renv.lock"), "raw", n = 1e7)
missing <- run(c("build", "--patch"), success = FALSE, env = github)
stopifnot(
  grepl(
    "Missing renv snapshot dependencies:.*projclimissingfixture",
    missing$stderr
  ),
  !file.exists(file.path(root, "hook-ran")),
  identical(file.mtime(unrelated), unrelated_mtime),
  identical(file.mtime(untouched_output), output_mtime),
  identical(lock_before, readBin(file.path(root, "renv.lock"), "raw", n = 1e7))
)
# The same configuration reaches Release setup when renv is disabled.
config_path <- file.path(root, "_projr.yml")
post_config <- readLines(config_path)
writeLines(
  sub("renv: post", "renv: never", post_config, fixed = TRUE),
  config_path
)
release_setup <- run(c("build", "--patch"), success = FALSE, env = github)
stopifnot(
  grepl("GitHub", release_setup$stderr, fixed = TRUE),
  !file.exists(file.path(root, "hook-ran"))
)
writeLines(post_config, config_path)
activation_path <- file.path(root, "renv", "activate.R")
activation_copy <- file.path(root, "activation-copy")
stopifnot(file.copy(activation_path, activation_copy, copy.mode = TRUE))
readme_path <- file.path(root, "README.Rmd")
readme_copy <- file.path(root, "readme-copy")
writeLines(c("---", "output: md_document", "---"), readme_path)
stopifnot(file.copy(readme_path, readme_copy, copy.mode = TRUE))
# A project-defined renv dependency filter may write before it fails. Recovery
# must be in place before running it, including in post-only builds.
writeLines(
  c(
    "options(renv.settings.snapshot.type = function(...) {",
    "  if (!nzchar(Sys.getenv('PROJ_RUN_CONTEXT'))) return('all')",
    "  writeLines('changed by snapshot setting', 'renv.lock')",
    "  writeLines('wxyz', 'managed.txt')",
    "  if (.Platform$OS.type == 'unix') {",
    "    unlink('renv/activate.R')",
    "    stopifnot(file.link('activation-copy', 'renv/activate.R'))",
    "    unlink('README.Rmd')",
    "    stopifnot(file.link('readme-copy', 'README.Rmd'))",
    "  }",
    "  'custom'",
    "})",
    "options(renv.snapshot.filter = function(project) {",
    "  stop('deliberate dependency filter failure')",
    "})"
  ),
  file.path(root, ".Rprofile")
)
custom <- run(
  c("build", "--patch"),
  success = FALSE,
  env = c(github, R_PROFILE_USER = file.path(root, ".Rprofile"))
)
if (!grepl("deliberate dependency filter failure", custom$stderr)) {
  stop(custom$stderr, call. = FALSE)
}
stopifnot(
  identical(lock_before, readBin(file.path(root, "renv.lock"), "raw", n = 1e7)),
  identical(readLines(managed), "abcd"),
  identical(file.mtime(unrelated), unrelated_mtime),
  identical(file.mtime(untouched_output), output_mtime),
  !file.exists(file.path(root, "hook-ran"))
)
if (.Platform$OS.type == "unix") {
  writeLines("disposable notes edit", unrelated)
  stopifnot(identical(readLines(unrelated_alias), "disposable notes edit"))
  original_activation <- readLines(activation_copy)
  writeLines("# disposable activation edit", activation_path)
  stopifnot(identical(readLines(activation_copy), original_activation))
  stopifnot(file.copy(activation_copy, activation_path, overwrite = TRUE))
  original_readme <- readLines(readme_copy)
  writeLines("disposable README edit", readme_path)
  stopifnot(identical(readLines(readme_copy), original_readme))
}
unlink(c(file.path(root, ".Rprofile"), readme_path, readme_copy))
# A redirected renv state directory must not be updated outside recovery.
outside <- tempfile("external-renv-")
dir.create(outside)
activation <- file.path(outside, "activate.R")
writeLines("# original activation", activation)
writeLines(paste0("RENV_PATHS_RENV=", outside), file.path(root, "_environment"))
redirected <- run(c("build", "--patch"), success = FALSE, env = github)
stopifnot(
  grepl("requires the project renv directory", redirected$stderr),
  identical(readLines(activation), "# original activation"),
  !file.exists(file.path(root, "hook-ran"))
)
unlink(outside, recursive = TRUE)
# A dotted dependency name alone does not select a project package build.
writeLines(
  c("build:", "  git: false", "  renv: false", "  scripts: []"),
  file.path(root, "_projr.yml")
)
writeLines(
  c(
    "A usage example in another package: R.housekeepingfixture::value().",
    paste0(fence, "{r}"),
    "stopifnot(!length(find.package('housekeepingfixture', quiet = TRUE)))",
    fence
  ),
  file.path(root, "README.Rmd")
)
run(c("build", "--patch"))
cat("R housekeeping native acceptance passed\n")
unlink(root, recursive = TRUE)
