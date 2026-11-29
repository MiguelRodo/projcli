"""Exception hierarchy with safe messages: no argv, environment or child logs."""

from __future__ import annotations

from typing import Optional


class ProjcliError(Exception):
    """Base class for every error raised by the projcli Python frontend.

    Attributes:
        code: Stable machine-readable error code, such as ``"command_failed"``.
        message: Safe human-readable message. It never contains command
            arguments, environment values, credentials or child diagnostics.
        status: Exit status of the ``proj`` subprocess, when one is known.
    """

    def __init__(self, code: str, message: str, status: Optional[int] = None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.status = status

    def __str__(self) -> str:
        return self.message

    def __repr__(self) -> str:
        return f"{type(self).__name__}(code={self.code!r}, status={self.status!r})"


class InvalidArgumentError(ProjcliError, ValueError):
    """A Python argument was rejected before any subprocess started."""


class CliNotFoundError(ProjcliError):
    """No usable ``proj`` executable was found. Nothing was downloaded."""


class ProtocolError(ProjcliError):
    """The CLI reply, protocol version or capabilities are incompatible."""


class CommandError(ProjcliError):
    """The CLI ran and reported a failure in its machine response.

    Effects, including partial distribution, may already exist; inspect the
    project before retrying. Diagnostics are on the child's standard error.
    """


class TransportError(ProjcliError):
    """The subprocess could not start, timed out or ended without a status.

    Effects may already exist; inspect before retrying.
    """
