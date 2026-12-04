\name{projr_restore}
\alias{projr_restore}
\title{Restore the Raw Inputs Used by a Checked-out Build}
\usage{
projr_restore(label = NULL, version = NULL, destination = NULL,
  clear = FALSE, profile = NULL, backend = "cli", project = NULL,
  binary = NULL, env = character(), timeout = Inf)
}
\arguments{
\item{label}{Directory labels; NULL restores every declared raw directory
(returning FALSE when none is declared, as in projr). An empty vector is an
error, as in projr.}
\item{version}{Exact build version; NULL uses the checkout's completed build.}
\item{destination}{A registered GitHub title, a concrete Release tag, or the projcli
extension local:<title> for a registered local remote. NULL reads archive, then
each raw label's Zenodo record or draft recorded by the build (as in projr 0.16.0);
an explicit destination never falls back to Zenodo.}
\item{clear}{Replace local files that differ from the build, including extra files.
FALSE fills missing files and fails if local changes would be lost.}
\item{profile}{projcli extension: profiles for this project's configuration. The R
session's PROJR_PROFILE is not forwarded; pass it here or through env.}
\item{backend,project,binary,env,timeout}{See \code{\link{projr_yml_get}}. GitHub
tokens reach the CLI only through env.}
}
\value{Invisibly TRUE after restoring and verifying, or FALSE when the checkout
declares no raw directories, as in projr. A callback's result is unchanged.}
\description{Calls proj restore, which follows projr 0.9's projr_restore(). It
restores the checkout's build version (VERSION, then recorded attempts, then a projr
BUILDLOG), checks every file's MD5 against the recorded manifest and stages each label
before replacing it.}
\details{
Requires a proj CLI newer than 0.4.0-preview.6; an older CLI fails with an
unsupported_command error naming the command. Failures signal projcli_error with code
command_failed; partial local effects are rolled back by the CLI where it can.
}
\examples{
projr_restore(backend = function(...) invisible(TRUE))
}
