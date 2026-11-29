\name{proj_history}
\alias{proj_history}
\title{Inspect Recorded Build Outcomes}
\usage{
proj_history(attempt = NULL, limit = 20, project = NULL, binary = NULL,
  env = character(), timeout = Inf)
}
\arguments{
\item{attempt}{NULL for a summary of recent attempts, or one attempt ID for its final
observed files.}
\item{limit}{Number of summaries, 1 to 100.}
\item{project,binary,env,timeout}{See \code{\link{proj_cli}}.}
}
\value{The history result as a list. Summaries are in entries; an attempt query adds
final_files to its entry (entries[[1]]$final_files).}
\description{Calls proj history, which reads attempt records without Git, active
configuration, a build lock or a remote.}
\details{
There is no projr equivalent: projr's manifest queries answer different questions.
}
