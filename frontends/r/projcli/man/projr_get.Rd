\name{projr_get}
\alias{projr_get}
\alias{projr_get_local}
\alias{projr_get_github}
\title{Copy Directories from Another projr Build}
\usage{
projr_get(type, ...)
projr_get_local(path = NULL, remote = NULL, label = NULL, version = NULL,
  out = ".", overwrite = FALSE, profile = NULL, backend = "cli",
  project = NULL, binary = NULL, env = character(), timeout = Inf)
projr_get_github(repo = NULL, remote = NULL, tag = NULL, label = NULL,
  version = NULL, out = ".", overwrite = FALSE, profile = NULL,
  backend = "cli", project = NULL, binary = NULL, env = character(),
  timeout = Inf)
}
\arguments{
\item{type}{"local" or "github".}
\item{...}{Arguments for projr_get_local or projr_get_github.}
\item{path}{Root of the producing local analysis.}
\item{repo}{Producing GitHub repository, owner/repo or owner/repo@branch.}
\item{remote}{Title of a remote registered in this project. Supply exactly one of
it and the direct source (path or repo).}
\item{tag}{Concrete GitHub Release tag.}
\item{label}{Directory labels; NULL copies the labels recorded for the build.}
\item{version}{Exact build version, with or without a leading v.}
\item{out}{Directory receiving out/label/.}
\item{overwrite}{Replace changed or extra files in the selected directories.}
\item{profile}{projcli extension: profiles for this project's configuration when
remote is used.}
\item{backend,project,binary,env,timeout}{See \code{\link{projr_yml_get}}. GitHub
tokens reach the CLI only through env.}
}
\value{A named character vector of absolute paths to the verified directories, as
in projr. A callback's result is unchanged.}
\description{Calls proj get local or proj get github, which follow projr 0.9's
projr_get_local() and projr_get_github(): every file is verified against the
producer's manifest before any selected directory is installed.}
\details{
Relative out and path values resolve against the R working directory, as in projr,
not against project. project selects this project's configuration, used with remote.
Requires a proj CLI newer than 0.4.0-preview.6; an older CLI fails with an
unsupported_command error naming the command.
}
\examples{
projr_get_local(path = "../analysis", backend = function(...) list(...))
}
