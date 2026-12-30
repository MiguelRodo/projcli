"""Subprocess transport for a separately installed ``proj`` CLI.

The transport has no workflow, renderer or dependency installer. It locates the
executable, negotiates machine protocol 1 and capability version 1, starts the
CLI with an argument list (never a shell string) and an explicit environment,
and validates the single JSON envelope the CLI writes to standard output.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
from typing import Any, Dict, List, Mapping, Optional, Sequence, Union

from ._errors import (
    CliNotFoundError,
    CommandError,
    InvalidArgumentError,
    ProtocolError,
    TransportError,
)

PathLike = Union[str, "os.PathLike[str]"]

#: Environment variable naming the ``proj`` executable (as in the R adapter).
BINARY_ENV = "PROJCLI_BIN"
#: Largest accepted machine response, in bytes.
MAX_RESPONSE_BYTES = 8 * 1024 * 1024
#: Inherited variables forwarded to the CLI on every platform when set.
BASELINE_ENV = (
    "PATH",
    "HOME",
    "LANG",
    "LC_CTYPE",
    "PROJ_PROJECT_ROOT",
    "PROJ_RUN_CONTEXT",
)
#: Additional inherited variables forwarded on Windows when set. Many Windows
#: programs fail without them; the list matches what processx adds for R.
WINDOWS_ENV = (
    "HOMEDRIVE",
    "HOMEPATH",
    "LOGONSERVER",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
)
#: Set from the active interpreter, never inherited or caller-supplied.
VIRTUAL_ENV = "VIRTUAL_ENV"

_WINDOWS = os.name == "nt"
_NAME = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
_CLI_VERSION = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9.-]+)?(\+[A-Za-z0-9.-]+)?$")
# Global transport flags and help (which prints non-JSON text). Subcommand
# options such as restore's --version are not the top-level --version flag.
_TRANSPORT_FLAG = re.compile(
    r"^(--(machine|non-interactive|project|help)(=|$)|-[A-Za-z]*h[A-Za-z]*$|help$)"
)
_REMOTE_MESSAGES = {
    "invalid_arguments": "proj rejected the command arguments.",
    "project_selection_failed": "proj could not select the project directory.",
    "query_failed": "The requested proj query failed.",
    "command_failed": (
        "The proj command failed. Changes or partial distribution may " "already have occurred."
    ),
    "worker_unavailable": "proj could not start its command worker.",
}


def _is_text(value: Any, empty: bool = True) -> bool:
    return isinstance(value, str) and "\0" not in value and (empty or value != "")


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _absolute_path(path: str) -> str:
    # POSIX resolves link/.. through the symlink, which abspath would discard.
    if _WINDOWS:
        return os.path.abspath(path)
    return path if os.path.isabs(path) else os.path.join(os.getcwd(), path)


def resolve_binary(binary: Optional[PathLike] = None) -> str:
    """Return the absolute path of the ``proj`` executable to run.

    Args:
        binary: Explicit executable path. When None, ``PROJCLI_BIN`` is used
            if set and nonempty, otherwise ``proj`` on PATH.

    Returns:
        An absolute path to an existing executable file.

    Raises:
        InvalidArgumentError: ``binary`` is not one path, or on Windows the
            selection is not a native ``.exe`` (batch launchers re-parse
            arguments through cmd.exe).
        CliNotFoundError: No executable was found. Nothing is downloaded.
    """
    if binary is None:
        binary = os.environ.get(BINARY_ENV) or None
    if binary is not None:
        if not isinstance(binary, (str, os.PathLike)):
            raise InvalidArgumentError(
                "invalid_binary", "Choose one executable path, not a command line."
            )
        binary = os.fspath(binary)
        if not _is_text(binary):
            raise InvalidArgumentError(
                "invalid_binary", "Choose one executable path, not a command line."
            )
    if not binary:
        binary = shutil.which("proj")
    if (
        not binary
        or not os.path.isfile(binary)
        or (not _WINDOWS and not os.access(binary, os.X_OK))
    ):
        raise CliNotFoundError(
            "binary_missing",
            "Install the separate proj CLI, then pass binary= or set "
            "PROJCLI_BIN. No download was attempted.",
        )
    if _WINDOWS and not binary.lower().endswith(".exe"):
        raise InvalidArgumentError(
            "invalid_binary",
            "On Windows choose the native proj.exe, not a batch or shell launcher.",
        )
    return _absolute_path(binary)


def python_environment(
    prefix: str = sys.prefix,
    base_prefix: str = getattr(sys, "base_prefix", sys.prefix),
    executable: str = sys.executable,
) -> Optional[Dict[str, str]]:
    """Describe the active virtual environment, the Python analogue of R_LIBS.

    proj runs ``.py`` scripts with the first of ``python3``/``python`` that
    answers on PATH. When the calling interpreter runs in a virtual
    environment (``sys.prefix != sys.base_prefix``), its scripts directory is
    prepended to the child PATH and ``VIRTUAL_ENV`` is set, so those scripts
    see the caller's packages even when the environment was not activated.

    Returns:
        ``{"VIRTUAL_ENV": prefix, "bin": scripts_directory}``, or None outside
        a virtual environment (PATH is then forwarded unchanged).
    """
    if (
        not prefix
        or not executable
        or os.path.normcase(os.path.abspath(prefix))
        == os.path.normcase(os.path.abspath(base_prefix or prefix))
    ):
        return None
    return {VIRTUAL_ENV: prefix, "bin": os.path.dirname(os.path.abspath(executable))}


def child_environment(
    env: Optional[Mapping[str, str]] = None,
    inherited: Optional[Mapping[str, str]] = None,
    python: Optional[Dict[str, str]] = None,
    windows: bool = _WINDOWS,
    binary: Optional[str] = None,
) -> Dict[str, str]:
    """Build the complete child environment from an explicit allowlist.

    The child receives only: the inherited baseline variables (PATH, HOME,
    LANG, LC_CTYPE and the managed PROJ_PROJECT_ROOT/PROJ_RUN_CONTEXT), the
    Windows control variables on Windows, the active virtual environment (see
    :func:`python_environment`), ``PROJCLI_BIN`` set to the selected
    executable (so projcli calls inside analysis scripts reach the same CLI),
    and the explicit ``env`` additions, such as credentials. Nothing else from
    the Python process environment is passed.

    Raises:
        InvalidArgumentError: ``env`` is not a mapping of unique valid names
            to strings, or tries to replace a forwarded or managed variable.
    """
    env = {} if env is None else env
    if not isinstance(env, Mapping) or not all(
        isinstance(k, str) and _NAME.match(k) and _is_text(v) for k, v in env.items()
    ):
        raise InvalidArgumentError(
            "invalid_environment", "env must map variable names to string values."
        )
    if len({k.upper() for k in env}) != len(env):
        raise InvalidArgumentError("invalid_environment", "env names must be unique ignoring case.")
    forwarded = BASELINE_ENV + (WINDOWS_ENV if windows else ())
    if any(k.upper() in forwarded + (VIRTUAL_ENV, BINARY_ENV) for k in env):
        raise InvalidArgumentError(
            "invalid_environment",
            "env cannot replace forwarded variables, VIRTUAL_ENV or PROJCLI_BIN.",
        )
    source = os.environ if inherited is None else inherited
    upper = {k.upper(): v for k, v in source.items()} if windows else dict(source)
    values = {name: upper[name] for name in forwarded if name in upper}
    if python is not None:
        entries = values.get("PATH", "").split(os.pathsep) if "PATH" in values else []
        if not entries or entries[0] != python["bin"]:
            entries.insert(0, python["bin"])
        values["PATH"] = os.pathsep.join(entries)
        values[VIRTUAL_ENV] = python[VIRTUAL_ENV]
    if binary is not None:
        values[BINARY_ENV] = binary
    values.update(env)
    return values


_INVALID = object()


def _terminated(status: int) -> TransportError:
    return TransportError(
        "terminated",
        "The proj subprocess ended without a machine response. Changes or partial "
        "distribution may already have occurred; inspect before retrying.",
        status,
    )


def _no_duplicates(pairs: List[Any]) -> Dict[str, Any]:
    keys = [key for key, _ in pairs]
    if len(set(keys)) != len(keys):
        raise ValueError("duplicate key")
    return dict(pairs)


def _reject_constant(_: str) -> Any:
    raise ValueError("non-standard JSON constant")


def decode(text: Union[str, bytes], status: int) -> Dict[str, Any]:
    """Validate one protocol-1 machine envelope and return it as a dict.

    Raises:
        ProtocolError: The reply is malformed, oversized, inconsistent with
            the exit status, or uses another protocol version. Raw output is
            withheld.
        CommandError: The CLI reported a known failure code; the message is
            the adapter's own fixed text and ``status`` is the exit status.
    """

    def bad() -> ProtocolError:
        return ProtocolError(
            "invalid_protocol",
            "proj returned an invalid machine response. Install a compatible "
            "CLI; raw output was withheld.",
        )

    if isinstance(text, bytes):
        if len(text) > MAX_RESPONSE_BYTES:
            raise bad()
        # Exceptions are raised outside except blocks so that neither
        # __cause__ nor __context__ keeps raw output, argv or file names.
        try:
            text = text.decode("utf-8")
        except UnicodeDecodeError:
            text = None
    if not _is_text(text) or not _is_int(status):
        raise bad()
    value = _INVALID
    try:
        value = json.loads(text, object_pairs_hook=_no_duplicates, parse_constant=_reject_constant)
    except (ValueError, RecursionError):
        pass
    if value is _INVALID and status != 0 and not text.strip():
        raise _terminated(status)
    required = ("protocol_version", "cli_version", "ok", "result", "error")
    if not isinstance(value, dict) or not all(k in value for k in required):
        raise bad()
    if not _is_int(value["protocol_version"]) or value["protocol_version"] != 1:
        raise ProtocolError(
            "incompatible_protocol",
            "This Python adapter requires machine protocol 1. Install a " "compatible proj CLI.",
        )
    ok = value["ok"]
    if (
        not _is_text(value["cli_version"])
        or not _CLI_VERSION.match(value["cli_version"])
        or not isinstance(ok, bool)
        or (status == 0) != ok
    ):
        raise bad()
    if ok:
        if value["error"] is not None:
            raise bad()
        return value
    error = value["error"]
    if (
        not isinstance(error, dict)
        or not _is_text(error.get("message"), empty=False)
        or error.get("code") not in _REMOTE_MESSAGES
        or value["result"] is not None
    ):
        raise bad()
    code = error["code"]
    raise CommandError(code, _REMOTE_MESSAGES[code], status)


def capabilities_commands(reply: Dict[str, Any]) -> List[str]:
    """Return the advertised machine commands of a capabilities envelope.

    Raises:
        ProtocolError: The CLI does not offer capability version 1 with
            noninteractive machine commands.
    """
    cap = reply.get("result")
    commands = cap.get("machine_commands") if isinstance(cap, dict) else None
    if (
        not isinstance(cap, dict)
        or not _is_int(cap.get("capability_version"))
        or cap.get("capability_version") != 1
        or cap.get("non_interactive") is not True
        or not isinstance(commands, list)
        or not commands
        or not all(_is_text(c, empty=False) for c in commands)
    ):
        raise ProtocolError(
            "incompatible_capabilities",
            "This Python adapter requires capability version 1 and "
            "noninteractive machine commands.",
        )
    return list(commands)


def argv(command: str, args: Sequence[str], project: Optional[str]) -> List[str]:
    """Return the CLI argument list after the executable.

    Arguments after a literal ``--`` are passed unchanged; before it, the
    transport, project and help flags are reserved for the adapter.
    """
    before = list(args[: list(args).index("--")]) if "--" in args else list(args)
    if any(_TRANSPORT_FLAG.match(arg) for arg in before):
        raise InvalidArgumentError(
            "invalid_arguments",
            "Use the adapter's project argument; transport and help flags " "cannot be overridden.",
        )
    return [
        "--machine",
        "--non-interactive",
        *(["--project", project] if project is not None else []),
        *command.split(" "),
        *args,
    ]


def _kill_tree(process: "subprocess.Popen[bytes]") -> None:
    try:
        if _WINDOWS:
            root = os.environ.get("SYSTEMROOT", r"C:\Windows")
            subprocess.run(
                [
                    os.path.join(root, "System32", "taskkill.exe"),
                    "/F",
                    "/T",
                    "/PID",
                    str(process.pid),
                ],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
                timeout=30,
            )
        else:
            os.killpg(process.pid, signal.SIGKILL)
    except (OSError, subprocess.SubprocessError):
        pass
    try:
        process.kill()
        process.wait(timeout=30)
    except (OSError, subprocess.SubprocessError):
        pass


def capture(
    command: Sequence[str], env: Dict[str, str], timeout: Optional[float]
) -> "tuple[bytes, int]":
    """Run ``command`` and return its standard output bytes and exit status.

    Standard input is closed, standard output goes to a private temporary
    file (bounded to :data:`MAX_RESPONSE_BYTES`) and standard error is
    inherited, so CLI logs stay visible without entering Python exceptions.
    On timeout or interrupt the child's process group (POSIX) or process tree
    (Windows taskkill) is killed without giving proj a chance to recover. On
    POSIX, processes left in proj's session after it exits are also killed,
    as processx ``cleanup_tree`` does for the R frontend.

    Raises:
        TransportError: The process could not start or timed out.
        ProtocolError: The response is too large.
    """
    options: Dict[str, Any] = {}
    if _WINDOWS:
        options["creationflags"] = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    else:
        options["start_new_session"] = True
    with tempfile.TemporaryFile(prefix="projcli-response-") as output:
        process = None
        try:
            process = subprocess.Popen(
                list(command),
                stdin=subprocess.DEVNULL,
                stdout=output,
                stderr=None,
                env=env,
                shell=False,
                **options,
            )
        except (OSError, ValueError):
            pass
        if process is None:
            raise TransportError(
                "transport_failed",
                "Could not start the proj subprocess. Raw diagnostics were withheld.",
            )
        status = None
        try:
            status = process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            pass
        except BaseException:
            # KeyboardInterrupt and friends: stop the child tree, then re-raise.
            _kill_tree(process)
            raise
        if status is None:
            _kill_tree(process)
            raise TransportError(
                "timeout",
                "The proj subprocess timed out. Changes or partial distribution "
                "may already have occurred; inspect before retrying.",
            )
        if not _WINDOWS:
            # Like processx cleanup_tree: stop descendants left in proj's
            # session after it exits (Windows cannot find an exited tree).
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except OSError:
                pass
        size = os.fstat(output.fileno()).st_size
        if size > MAX_RESPONSE_BYTES:
            raise ProtocolError("invalid_protocol", "The CLI response exceeds the supported size.")
        output.seek(0)
        return output.read(), status


def process(
    command: Sequence[str], env: Dict[str, str], timeout: Optional[float]
) -> Dict[str, Any]:
    """Run one machine command and return its validated envelope."""
    text, status = capture(command, env, timeout)
    return decode(text, status)


def command_prefix(binary: Optional[PathLike]) -> List[str]:
    """Return the executable part of the command (a seam for tests)."""
    return [resolve_binary(binary)]


def cli(
    command: str = "capabilities",
    args: Sequence[str] = (),
    *,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> Dict[str, Any]:
    """Call one advertised machine command of the separately installed CLI.

    This low-level interface returns the validated protocol envelope. It does
    not install software, restore dependencies or run analysis code in this
    Python process.

    Args:
        command: One advertised machine command, such as ``"path get"``.
        args: Command-specific arguments, each a separate string; no shell
            quoting or expansion is applied.
        project: Existing project directory passed as ``--project``. None
            keeps the CLI's own discovery and any managed root of a running
            build; the working directory is never forced.
        binary: Executable path; None uses ``PROJCLI_BIN`` then PATH.
        env: Explicit additional child variables, such as credentials.
        timeout: Time limit in seconds; None allows long builds.

    Returns:
        A dict with ``protocol_version``, ``cli_version``, ``ok``, ``result``
        and ``error``; ``result`` holds the requested data.

    Raises:
        ProjcliError: A subclass with a safe ``code``, ``message`` and
            optional ``status``; never raw arguments, environment or logs.

    Example:
        >>> import projcli
        >>> projcli.cli("capabilities")["result"]["capability_version"]  # doctest: +SKIP
        1
    """
    if isinstance(args, (str, bytes)):
        args = None
    else:
        try:
            args = list(args)
        except TypeError:
            args = None
    if (
        not _is_text(command, empty=False)
        or args is None
        or not all(_is_text(a) for a in args)
        or (
            timeout is not None
            and (
                isinstance(timeout, bool)
                or not isinstance(timeout, (int, float))
                or not timeout > 0
            )
        )
    ):
        raise InvalidArgumentError(
            "invalid_arguments",
            "Supply one command, a sequence of string arguments and a positive timeout.",
        )
    if command == "capabilities" and args:
        raise InvalidArgumentError("invalid_arguments", "capabilities takes no command arguments.")
    selected: Optional[str] = None
    if project is not None:
        if not isinstance(project, (str, os.PathLike)) or not os.path.isdir(project):
            raise InvalidArgumentError("invalid_project", "Choose one existing project directory.")
        selected = _absolute_path(os.fspath(project))
    command_args = argv(command, args, selected)
    prefix = command_prefix(binary)
    child_env = child_environment(env, python=python_environment(), binary=prefix[0])
    cap_timeout = 15.0 if timeout is None else min(float(timeout), 15.0)
    capabilities = process(
        prefix + ["--machine", "--non-interactive", "capabilities"],
        child_env,
        cap_timeout,
    )
    commands = capabilities_commands(capabilities)
    if command not in commands:
        raise ProtocolError(
            "unsupported_command",
            "This CLI does not advertise the requested machine command.",
        )
    if command == "capabilities":
        return capabilities
    reply = process(prefix + command_args, child_env, timeout)
    result = reply.get("result")
    if isinstance(result, dict) and "capability_version" in result:
        # In machine mode clap help requests answer with the capabilities
        # envelope; never mistake that for a completed command.
        raise ProtocolError(
            "invalid_protocol",
            "proj answered with help instead of running the command; remove help arguments.",
        )
    if reply["cli_version"] != capabilities["cli_version"]:
        raise ProtocolError(
            "cli_changed",
            "The CLI version changed during the call. Check any effects before retrying.",
        )
    return reply
