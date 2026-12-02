library(projcli)

# Run a real Rscript as a failing worker without needing a proj installation.
capture <- getFromNamespace(".proj_capture", "projcli")
root <- tempfile("projcli-diagnostic-test-")
dir.create(root)
script <- file.path(root, "worker.R")
writeLines(
  c(
    'cat(strrep("x", 17000L), "actionable failure\\n", file = stderr())',
    'cat("{}")',
    "quit(status = 9L)"
  ),
  script
)
messages <- utils::capture.output(
  result <- capture(
    file.path(R.home("bin"), "Rscript"),
    c("--vanilla", script),
    getFromNamespace(".proj_environment", "projcli")(character()),
    15000
  ),
  type = "message"
)
stopifnot(
  result$status == 9L,
  identical(result$text, "{}"),
  any(grepl("earlier proj diagnostics omitted", messages, fixed = TRUE)),
  any(grepl("actionable failure", messages, fixed = TRUE)),
  sum(nchar(messages, type = "bytes")) < 17000
)
unlink(root, recursive = TRUE)
