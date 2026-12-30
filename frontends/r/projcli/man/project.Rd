\name{projr_build}
\alias{projr_build}
\alias{projr_build_major}
\alias{projr_build_minor}
\alias{projr_build_patch}
\alias{projr_build_dev}
\alias{projr_path_get}
\alias{projr_version_get}
\alias{projr_version_set}
\title{Build, Preview and Query a Supported VERSION Project}
\usage{
projr_build(bump_component, ..., backend = "cli", project = NULL,
  binary = NULL, env = character(), timeout = Inf)
projr_build_major(..., backend = "cli", project = NULL, binary = NULL,
  env = character(), timeout = Inf)
projr_build_minor(..., backend = "cli", project = NULL, binary = NULL,
  env = character(), timeout = Inf)
projr_build_patch(..., backend = "cli", project = NULL, binary = NULL,
  env = character(), timeout = Inf)
projr_build_dev(scripts = NULL, bump = FALSE, old_dev_remove = FALSE,
  args_engine = list(), profile = NULL, pipeline = NULL,
  clear_output = "never", backend = "cli", project = NULL, binary = NULL,
  env = character(), timeout = Inf, execution_dir = NULL, steps = NULL)
projr_path_get(label, ..., create = FALSE,
  format = c("auto", "relative", "absolute"), safe = TRUE,
  backend = "cli", project = NULL, binary = NULL, env = character(), timeout = Inf)
projr_version_get(backend = "cli", project = NULL, binary = NULL,
  env = character(), timeout = Inf)
projr_version_set(version, only_if_exists = TRUE, backend = "cli",
  project = NULL, binary = NULL, env = character(), timeout = Inf)
}
\arguments{
\item{bump_component}{Explicit major, minor or patch; no legacy implicit bump is inferred.}
\item{...}{For production builds, projr 0.9's build arguments: msg, args_engine,
profile, pipeline, archive_github, archive_local, always_archive and clear_output,
plus execution_dir and steps. For paths: unnamed character scalar fragments.}
\item{scripts}{NULL for configured dev.scripts/build.scripts; a character vector of
paths, globs or !exclusions to run instead (sent as --scripts); or character() or ""
to run no scripts.}
\item{bump}{TRUE warns and runs an ordinary development build, as in projr 0.9.}
\item{old_dev_remove}{FALSE. CLI previews never delete earlier development caches,
so TRUE (projr's default) requires an explicit R callback.}
\item{args_engine}{Named list of renderer options, sent as --args-engine JSON. As in
projr, a single selected engine takes its options directly (list(quiet = TRUE));
several engines take one list per engine name (quarto_project, quarto_document, rmd,
bookdown). Length-one vectors become JSON scalars; wrap a value in I() to keep an
array. The CLI validates the options and accepts only Quarto
profile/quiet/execute_params, rmd quiet/params and bookdown quiet.}
\item{profile}{NULL or an explicit CLI profile-list string for builds.}
\item{pipeline}{NULL for the configured selection, pipeline names or globs, or FALSE
for none in legacy projects.}
\item{steps}{One-off selection for the development CLI. Omit or use NULL to
keep the configured sequence. Supply an unnamed character vector or an unnamed list of
paths, globs, !exclusions, \code{list(exclude = "draft.R")} or
\code{list(pipeline = "analysis")} entries. Pipeline names may also be a
nonempty unnamed character vector or unnamed list. Use plain, nonblank strings.
The adapter rejects matrices and classed objects before looking up the project.
Use \code{character()} or \code{list()} to skip analysis.
Outer hooks and production versioning and publication can still run. Do not
combine steps with scripts or pipeline.}
\item{clear_output}{NULL or none/never/pre/post. Never is the explicit none alias.}
\item{execution_dir}{NULL to inherit policy, or explicit native/project execution.}
\item{label}{One supported logical label. Legacy code/data special lookups require callbacks.}
\item{create}{FALSE for CLI lookup. TRUE needs a supplied existing R function.}
\item{format}{auto, relative or absolute; omission retains configured core presentation.}
\item{safe}{Select safe versioned output or configured final target.}
\item{version}{One CLI-supported version string, not an arbitrary R version object.}
\item{only_if_exists}{Do not create absent VERSION when TRUE.}
\item{backend,project,binary,env,timeout}{See \code{\link{projr_yml_get}}.}
}
\value{Build/dev/set return invisible TRUE on CLI success. Path and version getters
return character values (version without v, using the CLI canonical spelling).
Callbacks retain their original results.}
\description{Thin calls to the standalone CLI for a documented subset. No renderer,
YAML, version parser, Git workflow or dependency installer is duplicated in R.}
\details{
Production builds also accept archive_github and archive_local (TRUE for every output,
raw and docs label, FALSE, or directory labels) and always_archive. They map to
--archive-github, --archive-local and --always-archive; always_archive is sent only when
supplied (the CLI default is also TRUE). Development builds have no archive arguments,
as in projr. When a CLI older than these options (0.4.0-preview.6 or earlier) rejects
scripts, pipeline, args_engine or an archive option, the error names that requirement.
Pass steps by name for previews and production builds. The adapter sends a single
--steps JSON array. The CLI expands each pipeline once in place, runs pipeline
hooks around the sequence and retains repeated literal scripts.

CLI build/version wrappers use VERSION authority and synchronize an existing
DESCRIPTION Version by default; settings.sync-description-version can disable this. Bookdown builds with _bookdown.yml
require explicit existing R callbacks: legacy render_book and the CLI site driver
are different. Direct proj_cli still exposes its documented core capabilities.
Renderer options outside the CLI subset and prior-cache removal are rejected rather
than ignored. CLI preview never publishes or bumps VERSION. Unspecified clear policy
follows the core; it does not silently adopt the legacy production pre-clear default.
Path lookup never creates directories, changes ignores or rewrites renderer YAML.
Create defaults FALSE in this frontend; missing callback options retain the existing
R function's own defaults. Unlike clean3ac legacy auto presentation, CLI auto follows
the core configured/captured presentation policy, not YAML spelling. Explicit relative
is caller-relative; absolute is native absolute. No relative=/absolute= flag API from
a different local mirror is advertised. Construct output parents explicitly when needed.
R callbacks run in the calling R session, without CLI-only transport options; they
can retain legacy globals, prompts, side effects and diagnostics. No silent fallback
occurs. This subset is not full R/IDE or arbitrary-hook-state compatibility.
}
\examples{
# An explicit callback needs neither a CLI nor automatic legacy package loading:
projr_build_patch(backend = function(...) invisible(TRUE))
}
