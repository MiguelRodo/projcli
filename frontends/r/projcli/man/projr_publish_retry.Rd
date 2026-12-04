\name{projr_publish_retry}
\alias{projr_publish_retry}
\title{Retry Publication of a Pushed Build}
\usage{
projr_publish_retry(project = NULL, version = NULL, backend = "cli",
  binary = NULL, env = character(), timeout = Inf)
}
\arguments{
\item{project}{Root of the original publishing checkout; see
\code{\link{projr_yml_get}}. Pass it explicitly in an unattended session.}
\item{version}{Build version, with or without a leading v. Supply it when this
branch has several pending publications.}
\item{backend,binary,env,timeout}{See \code{\link{projr_yml_get}}. GitHub tokens
reach the CLI only through env.}
}
\value{Invisibly TRUE after every pending destination has been sent. A callback's
result is unchanged.}
\description{Calls proj publish retry, which follows projr 0.16's
projr_publish_retry(). It sends the destinations a pushed production build left
pending, from the copy of its files frozen in the checkout's
.projr/pending-publications/ receipt.}
\details{
The upstream branch must already contain the build commit, and the destination
settings must match the build's; otherwise nothing is sent. The frozen copy is
checked against the build commit's manifests and changelog. A retry runs no scripts
or hooks and keeps the checkout version. Requires a proj CLI that advertises
publish retry; an older CLI fails with an unsupported_command error naming the
command. Failures signal projcli_error with code command_failed, and the receipt
stays for another retry.
}
\examples{
projr_publish_retry(backend = function(...) invisible(TRUE))
}
