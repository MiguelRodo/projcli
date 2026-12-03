library(projcli)

# Run a real Rscript as a failing worker without needing a proj installation.
capture <- getFromNamespace(".proj_capture", "projcli")
root <- tempfile("projcli-diagnostic-test-")
dir.create(root)
script <- file.path(root, "worker.R")
writeLines(
  c(
    'cat(strrep("x", 17000L), "actionable failure\\n", file = stderr())',
    'cat(strrep("y", 65536L), "\\u00e9", sep = "")',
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
  identical(result$text, paste0(strrep("y", 65536L), "\u00e9")),
  any(grepl("earlier proj diagnostics omitted", messages, fixed = TRUE)),
  any(grepl("actionable failure", messages, fixed = TRUE)),
  sum(nchar(messages, type = "bytes")) < 17000
)
# A large reply must be drained even after the retained bytes reach the cap.
writeLines('cat(strrep("x", 8 * 1024^2 + 1))', script)
failure <- tryCatch(
  capture(
    file.path(R.home("bin"), "Rscript"),
    c("--vanilla", script),
    getFromNamespace(".proj_environment", "projcli")(character()),
    30
  ),
  projcli_error = identity
)
stopifnot(identical(failure$code, "invalid_protocol"))
# Feed malformed bytes directly to the adapter using the OS file copier.
payload <- file.path(root, "reply.bin")
if (.Platform$OS.type == "windows") {
  copier <- Sys.getenv("COMSPEC")
  args <- c("/d", "/c", "type", chartr("/", "\\", payload))
} else {
  copier <- Sys.which("cat")
  args <- payload
}
reply <- charToRaw(
  paste0(
    '{"protocol_version":1,"cli_version":"1.0.0",',
    '"ok":true,"result":{},"error":null}'
  )
)
for (bad in c(as.raw(0), as.raw(255))) {
  for (contents in list(c(reply, bad), c(bad, reply))) {
    writeBin(contents, payload)
    failure <- tryCatch(
      getFromNamespace(".proj_process", "projcli")(
        copier,
        args,
        getFromNamespace(".proj_environment", "projcli")(character()),
        30
      ),
      projcli_error = identity
    )
    stopifnot(identical(failure$code, "invalid_protocol"))
  }
}
unlink(root, recursive = TRUE)
