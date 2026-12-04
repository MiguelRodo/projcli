"""Call a separately installed ``proj`` CLI from Python.

A thin subprocess adapter: every function runs the native CLI with an
argument list and an explicit environment, negotiates machine protocol 1 and
capability version 1, and returns values parsed from the CLI's JSON reply.
Workflow, paths, rendering and recovery stay in the CLI. Nothing is
downloaded or installed.
"""

from ._api import (
    build,
    build_dev,
    build_major,
    build_minor,
    build_patch,
    get_github,
    get_local,
    history,
    init,
    init_license,
    init_plan,
    init_readme,
    init_renv,
    par_get,
    param_get,
    path_get,
    publish_retry,
    restore,
    restore_repo,
    source,
    version_get,
    version_set,
    yml_check,
    yml_get,
)
from ._errors import (
    CliNotFoundError,
    CommandError,
    InvalidArgumentError,
    ProjcliError,
    ProtocolError,
    TransportError,
)
from ._transport import cli

__version__ = "0.0.0.dev0"

__all__ = [
    "CliNotFoundError",
    "CommandError",
    "InvalidArgumentError",
    "ProjcliError",
    "ProtocolError",
    "TransportError",
    "build",
    "build_dev",
    "build_major",
    "build_minor",
    "build_patch",
    "cli",
    "get_github",
    "get_local",
    "history",
    "init",
    "init_license",
    "init_plan",
    "init_readme",
    "init_renv",
    "par_get",
    "param_get",
    "path_get",
    "publish_retry",
    "restore",
    "restore_repo",
    "source",
    "version_get",
    "version_set",
    "yml_check",
    "yml_get",
]
