pub mod build;
pub mod build_plan;
pub mod build_pre;
pub mod cas;
pub mod cas_tree;
/// Production citation updates for selected existing metadata files.
pub mod citations;
pub mod clear;
mod directory_include;
/// Build engine planning: project, standalone document and script order.
pub mod engines;
pub mod env;
pub mod fs_utils;
pub mod git;
pub mod ignore;
pub mod init;
pub mod init_setup;
/// projr named pipelines selected by `build.pipeline`, `dev.pipeline` or `--pipeline`.
pub mod pipeline;
pub mod profile;
/// Guarded project input restrictions for the native Quarto renderer.
pub mod quarto_selection;
mod r_housekeeping;
pub mod snapshot_format;
pub mod version;
pub mod yml;

pub use build::*;
pub use build_pre::*;
pub use cas::*;
pub use clear::*;
pub use env::*;
pub use fs_utils::*;
pub use git::*;
pub use ignore::*;
pub use init::*;
pub use profile::*;
pub use version::*;
pub use yml::*;

pub mod project;
pub use project::*;

pub(crate) mod path_safety;

pub(crate) mod build_state;

pub(crate) mod run_environment;

pub mod run_context;
pub use run_context::{RUN_CONTEXT_ENV, configured_path_from, run_version_from};

pub mod paths;
pub use paths::resource_path_from;

pub use paths::{PathFormat, RelativeBase, present_resource_path};

mod embedding;

pub mod manifest;
pub mod manifest_csv;
/// projr 0.6+ `.projr/manifests/` directory manifest store.
pub mod manifest_store;

pub mod local_remote;

pub mod local_store;

pub mod github_release;

pub mod github_zip;

/// Shared verified download backend for restore and get.
pub mod get;

/// Raw-input sources: `build.source`, `proj source` and `proj restore-repo`.
pub mod source;
mod source_project;
mod source_url;
mod source_zenodo;

/// Replay a recorded local production analysis.
pub mod replay;
/// Compare an executed checkout to a recorded build.
pub mod reproduce;
/// Prepare a detached checkout of a tracked projcli build.
pub mod reproduce_checkout;
pub mod restore;

/// Push-first publication receipts under `.projr/pending-publications/`.
pub(crate) mod pending_publication;
/// Configured ordinary publication, separate from CAS storage.
pub mod publication;
pub mod publication_history;
/// `proj publish retry`: resend a pushed build's pending destinations.
pub mod publish_retry;
/// `code` and `package` release artifacts generated for ordinary local destinations.
pub(crate) mod release_artifacts;

/// Configured ordinary GitHub Release publication through guarded ZIP staging.
pub mod github_publication;

mod attempt;

mod attempt_log;

mod provenance;

/// Read-only attempt history and exact final CSV observations.
pub mod history;
/// Production Markdown histories shared with projr.
pub mod markdown_history;

mod config_evidence;

pub mod catalogue;

pub mod remote_registry;

/// projr's one-off `--archive-local`/`--archive-github` build archives.
pub mod one_off_archive;

mod cas_remote;

/// Explicit named local CAS verification and guarded snapshot recovery.
pub mod configured_cas;

/// Flat CAS catalogue publication and explicit verified recovery.
pub mod cas_flat;

pub(crate) mod ordinary_manifest;

pub(crate) mod github_manifest;

pub(crate) mod ordinary_tree;

mod r_session;

/// Optional pinned local Xet storage with independently verified reconstruction.
pub mod xet;
mod xet_engine;

mod xet_remote;

/// Closed-writer portable Xet store exports and verified private imports.
pub mod xet_archive;

/// Immutable complete-store Xet ZIP transfer over the existing GitHub client.
pub mod xet_github;

/// Configured experimental GitHub Xet build and explicit snapshot recovery.
pub mod configured_xet_github;

/// Portable verified complete CAS store exports/imports.
pub mod cas_archive;
mod store_archive;

/// Immutable complete CAS-store ZIPs over the existing GitHub transport.
pub mod cas_github;
mod store_github;

/// Configured complete-CAS-store GitHub publication and explicit recovery.
pub mod configured_cas_github;

mod script_selection;

/// projr destination placeholders (`@version`, `@branch`, `@uuid`).
pub(crate) mod template;

/// Pre-render archive version check (`build.restrictions.not_behind_remote`).
mod archive_check;
