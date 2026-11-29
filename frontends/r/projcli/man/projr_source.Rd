\name{projr_source}
\alias{projr_source}
\alias{projr_restore_repo}
\alias{projr_restore_repo_wd}
\title{Fetch Raw Inputs from Their Sources}
\usage{
projr_source(label = NULL, remote = NULL, version = NULL, cue = NULL,
  strategy = NULL, inspect = NULL, conflict = NULL, profile = NULL,
  backend = "cli", project = NULL, binary = NULL, env = character(),
  timeout = Inf)
projr_restore_repo(repo, path = NULL, label = NULL, remote = NULL,
  backend = "cli", binary = NULL, env = character(), timeout = Inf)
projr_restore_repo_wd(repo, label = NULL, remote = NULL, backend = "cli",
  binary = NULL, env = character(), timeout = Inf)
}
\arguments{
\item{label}{Directory labels; NULL uses each source's selection.}
\item{remote}{A registered remote title, or type:title when both types use it.}
\item{version}{latest, x, x.y, x.y.z or current.}
\item{cue}{if-change, always, if-empty or never.}
\item{strategy}{sync-diff, sync-purge, download-all or download-missing.}
\item{inspect}{manifest, file or none.}
\item{conflict}{error, local (keep changed local files) or remote (replace them).}
\item{profile}{projcli extension: profiles for this project's configuration.}
\item{repo}{owner/repo, or repo for one owned by the user that a GitHub token in env
identifies.}
\item{path}{Directory to clone into, relative to the R working directory; NULL uses
the repository name.}
\item{backend,project,binary,env,timeout}{See \code{\link{projr_yml_get}}.}
}
\value{Invisibly TRUE, as in projr. A callback's result is unchanged.}
\description{projr_source() calls proj source, which follows projr 0.9's
projr_source(): nothing changes until every selected label has been checked.
projr_restore_repo() calls proj restore-repo, which clones with the installed git and
then fetches with cue always and conflict error; projr_restore_repo_wd() clones into
the R working directory.}
\details{
Differences from projr: projr_source() never asks about conflicting local files, even
in an interactive R session; without conflict, the configured policy applies. A failed
clone or fetch in projr_restore_repo() signals projcli_error instead of returning
FALSE with a message; a completed clone is kept. Git uses its own credential
configuration. GITHUB_SERVER_URL and GitHub tokens reach the CLI only through env.

These require a proj CLI newer than 0.4.0-preview.6; an older CLI fails with an
unsupported_command error naming the command.
}
\examples{
projr_source(remote = "github:archive", backend = function(...) list(...))
}
