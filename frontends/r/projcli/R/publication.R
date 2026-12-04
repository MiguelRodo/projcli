#' Retry publication of a pushed build
#'
#' Calls `proj publish retry`, which follows projr 0.16's
#' `projr_publish_retry()`. It sends the destinations a pushed production
#' build left pending, from the copy of its files frozen in the checkout's
#' `.projr/pending-publications/` receipt. The upstream branch must already
#' contain the build commit, and the destination settings must match the
#' build's. A retry runs no scripts or hooks and keeps the checkout version.
#'
#' @param version Build version, with or without a leading v. Supply it when
#'   this branch has several pending publications.
#' @param backend,project,binary,env,timeout See projr_yml_get. Pass project
#'   explicitly in an unattended session, as projr advises.
#' @return Invisibly TRUE after every pending destination has been sent.
#' @export
projr_publish_retry <- function(
  project = NULL,
  version = NULL,
  backend = "cli",
  binary = NULL,
  env = character(),
  timeout = Inf
) {
  if (is.function(backend)) {
    return(.proj_callback(
      backend,
      .proj_supplied(list(version = version), names(match.call())[-1L]),
      project,
      binary,
      env,
      timeout
    ))
  }
  .proj_cli_backend(backend)
  reply <- .proj_data_call(
    "publish retry",
    .proj_option(version, "version"),
    project,
    binary,
    env,
    timeout
  )
  published <- .proj_query_value(reply, "published")
  if (!.proj_strings(published, scalar = TRUE, empty = FALSE)) {
    .proj_error(
      "invalid_protocol",
      "The CLI returned an invalid publication result."
    )
  }
  invisible(TRUE)
}
