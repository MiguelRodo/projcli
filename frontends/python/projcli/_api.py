"""Named helpers: argument adaptation only; workflow behaviour stays in Rust."""

from __future__ import annotations

import json
import os
from typing import Any, Dict, Mapping, Optional, Sequence, Union

from ._errors import InvalidArgumentError, ProtocolError
from ._transport import PathLike, cli

Labels = Union[str, Sequence[str], None]
_Step = Union[str, Dict[str, Union[str, Sequence[str]]]]

_LICENSES = ("ccby", "apache", "cc0", "proprietary")
_CLEAR = {"none": "none", "never": "none", "pre": "pre", "post": "post"}


def _invalid(message: str, code: str = "invalid_arguments") -> InvalidArgumentError:
    return InvalidArgumentError(code, message)


def _flag(value: Any, name: str) -> bool:
    if not isinstance(value, bool):
        raise _invalid(f"{name} must be True or False.")
    return value


def _text(value: Any, name: str) -> str:
    if not isinstance(value, str) or not value or any(ord(c) < 32 or ord(c) == 127 for c in value):
        raise _invalid(f"{name} must be one nonempty single-line string.")
    return value


def _message(value: Any, name: str) -> str:
    # A build description becomes the commit message: any text but NUL.
    if not isinstance(value, str) or "\0" in value:
        raise _invalid(f"{name} must be a string without NUL characters.")
    return value


def _option(flag: str, value: Any, name: str) -> list:
    # Equals syntax keeps values that start with '-' literal, without quoting.
    return [] if value is None else [f"--{flag}={_text(value, name)}"]


def _names(value: Any, name: str) -> list:
    """Normalise one label or a sequence of labels; commas would be split."""
    if value is None:
        return []
    items = [value] if isinstance(value, str) else value
    if isinstance(items, (bytes, Mapping)) or not isinstance(items, Sequence):
        raise _invalid(f"{name} must be a string or a sequence of strings.")
    items = [_text(item, name) for item in items]
    if any("," in item for item in items):
        raise _invalid(f"{name} entries cannot contain commas.")
    return items


def _label_options(labels: Labels) -> list:
    # None selects the CLI default; an empty list is an error, as in projr.
    names = _names(labels, "labels")
    if labels is not None and not names:
        raise _invalid("labels must be None or a nonempty label list.")
    return [f"--label={label}" for label in names]


def _value(reply: Dict[str, Any], key: str) -> Any:
    payload = reply.get("result")
    if not isinstance(payload, dict) or key not in payload:
        raise ProtocolError(
            "invalid_protocol",
            "The CLI returned an invalid result; raw output was withheld.",
        )
    return payload[key]


def _complete(reply: Dict[str, Any]) -> bool:
    if _value(reply, "completed") is not True:
        raise ProtocolError(
            "invalid_protocol",
            "The CLI did not confirm completion. Inspect possible effects " "before retrying.",
        )
    return True


def _mapping(reply: Dict[str, Any], key: str) -> Dict[str, Any]:
    value = _value(reply, key)
    if not isinstance(value, dict):
        raise ProtocolError("invalid_protocol", f"The CLI {key} result is invalid.")
    return value


def _native_path(path: str) -> str:
    """Drop the Windows verbatim prefix that native absolute paths may carry."""
    if os.name == "nt":
        if path.startswith("\\\\?\\UNC\\"):
            return "\\\\" + path[8:]
        if path.startswith("\\\\?\\"):
            return path[4:]
    return path


def _transport(project, binary, env, timeout) -> Dict[str, Any]:
    return {"project": project, "binary": binary, "env": env, "timeout": timeout}


def _steps(steps, pipeline, scripts=None) -> list:
    if steps is None:
        return []
    if pipeline is not None or scripts is not None:
        raise _invalid("Use steps without pipeline or scripts.")
    if not isinstance(steps, (list, tuple)):
        raise _invalid("steps must be a list of script paths, globs or step objects.")
    for entry in steps:
        if isinstance(entry, dict) and entry.keys() == {"pipeline"}:
            refs = entry["pipeline"]
            names = refs if isinstance(refs, (list, tuple)) else [refs]
            if not names or any(not _text(name, "pipeline").strip() for name in names):
                raise _invalid("A pipeline step needs a name, glob or nonempty list of them.")
            continue
        if isinstance(entry, dict):
            if entry.keys() != {"exclude"}:
                raise _invalid("A step object must contain only 'pipeline' or 'exclude'.")
            entry = entry["exclude"]
        if not _text(entry, "step").strip():
            raise _invalid("A step needs a nonblank path or glob.")
    return ["--steps=" + json.dumps(steps)]


def _common(
    execution_dir: Optional[str], clear_output: Optional[str], pipeline: Any, args_engine: Any
) -> list:
    args = []
    if execution_dir is not None:
        if execution_dir not in ("native", "project"):
            raise _invalid("execution_dir must be None, 'native' or 'project'.")
        args.append(f"--execution-dir={execution_dir}")
    if clear_output is not None:
        if clear_output not in _CLEAR:
            raise _invalid("clear_output must be None, 'none', 'never', 'pre' or 'post'.")
        args.append(f"--output-clear-stage={_CLEAR[clear_output]}")
    if pipeline is not None:
        if pipeline is False:
            args.append("--pipeline=false")
        elif pipeline is True:
            raise _invalid("pipeline must be names, globs or False.")
        else:
            names = _names(pipeline, "pipeline")
            if not names:
                raise _invalid("pipeline must be False or a nonempty list of names or globs.")
            args.append("--pipeline=" + ",".join(names))
    if args_engine is not None:
        if not isinstance(args_engine, Mapping):
            raise _invalid("args_engine must be a dict; proj validates its options.")
        try:
            text = json.dumps(dict(args_engine), allow_nan=False)
        except (TypeError, ValueError):
            raise _invalid("args_engine must be JSON-serialisable.") from None
        args.append("--args-engine=" + text)
    return args


def _archive(flag: str, value: Any, name: str) -> list:
    if value is None or value is False:
        return []
    if value is True:
        return [f"--{flag}"]
    labels = _names(value, name)
    if not labels:
        raise _invalid(f"{name} must be True, False/None or a nonempty list of labels.")
    return [f"--{flag}=" + ",".join(labels)]


# --- Configuration -----------------------------------------------------------


def yml_get(
    profile: Optional[str] = None,
    check: bool = False,
    *,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> Dict[str, Any]:
    """Return the merged active configuration (``proj yml get``).

    Args:
        profile: Profile list for this query; None uses the CLI's selection.
        check: Also validate the runtime schema.
        project, binary, env, timeout: Transport options; see :func:`cli`.

    Returns:
        The configuration as a dict. Values can include secrets; treat them
        as requested data, not redacted logs.
    """
    args = _option("profile", profile, "profile") + (["--check"] if _flag(check, "check") else [])
    reply = cli("yml get", args, **_transport(project, binary, env, timeout))
    return _mapping(reply, "configuration")


def yml_check(
    profile: Optional[str] = None,
    *,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> bool:
    """Validate the merged active configuration; return True or raise."""
    yml_get(profile, True, project=project, binary=binary, env=env, timeout=timeout)
    return True


def param_get(
    *keys: str,
    profile: Optional[str] = None,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> Any:
    """Read a parameter by literal mapping keys (``proj yml parameter``).

    Keys are literal names, never expressions or dotted paths. With no keys
    the whole ``parameters`` value is returned; an absent value returns None.
    """
    for key in keys:
        _text(key, "parameter keys")
    args = _option("profile", profile, "profile") + ["--", *keys]
    return _value(cli("yml parameter", args, **_transport(project, binary, env, timeout)), "value")


par_get = param_get


# --- Builds ------------------------------------------------------------------


def build(
    bump: str,
    *,
    msg: Optional[str] = None,
    profile: Optional[str] = None,
    pipeline: Union[str, Sequence[str], bool, None] = None,
    steps: Optional[Sequence[_Step]] = None,
    archive_local: Union[bool, str, Sequence[str], None] = None,
    archive_github: Union[bool, str, Sequence[str], None] = None,
    always_archive: Optional[bool] = None,
    args_engine: Optional[Mapping[str, Any]] = None,
    clear_output: Optional[str] = None,
    execution_dir: Optional[str] = None,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> bool:
    """Run a production build (``proj build --major|--minor|--patch``).

    Args:
        bump: ``"major"``, ``"minor"`` or ``"patch"``.
        msg: Build description (``--description``).
        profile: Profile list (``--profile``).
        pipeline: Pipeline names/globs (string or list), or False for none.
        steps: Replace the entire selection with paths, globs, exclusions and
            pipeline references. [] skips analysis. Omit pipeline when set.
        archive_local, archive_github: One-off archives: True for every
            output/raw/docs label, or a label/list of labels.
        always_archive: Cue for one-off archives (``--always-archive``).
        args_engine: Renderer options dict, sent as ``--args-engine`` JSON;
            proj validates it.
        clear_output: ``"none"`` (or ``"never"``), ``"pre"`` or ``"post"``.
        execution_dir: ``"native"`` or ``"project"``.
        project, binary, env, timeout: Transport options; see :func:`cli`.

    Returns:
        True once the CLI confirms completion.
    """
    if bump not in ("major", "minor", "patch"):
        raise _invalid("bump must be 'major', 'minor' or 'patch'.", "unsupported_bump")
    args = (
        [f"--{bump}"]
        + ([] if msg is None else [f"--description={_message(msg, 'msg')}"])
        + _option("profile", profile, "profile")
    )
    args += _common(execution_dir, clear_output, pipeline, args_engine)
    args += _steps(steps, pipeline)
    args += _archive("archive-local", archive_local, "archive_local")
    args += _archive("archive-github", archive_github, "archive_github")
    if always_archive is not None:
        args.append(f"--always-archive={str(_flag(always_archive, 'always_archive')).lower()}")
    return _complete(cli("build", args, **_transport(project, binary, env, timeout)))


def build_major(**options: Any) -> bool:
    """Run a major build; options as for :func:`build`."""
    return build("major", **options)


def build_minor(**options: Any) -> bool:
    """Run a minor build; options as for :func:`build`."""
    return build("minor", **options)


def build_patch(**options: Any) -> bool:
    """Run a patch build; options as for :func:`build`."""
    return build("patch", **options)


def build_dev(
    *,
    profile: Optional[str] = None,
    pipeline: Union[str, Sequence[str], bool, None] = None,
    steps: Optional[Sequence[_Step]] = None,
    scripts: Optional[Sequence[str]] = None,
    args_engine: Optional[Mapping[str, Any]] = None,
    clear_output: Optional[str] = None,
    execution_dir: Optional[str] = None,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> bool:
    """Run a preview build without version or publication changes (``proj build-dev``).

    Args:
        scripts: Scripts, globs or ``!exclusions`` replacing dev.scripts and
            build.scripts; an empty list runs no scripts.
        steps: As for :func:`build`. Omit scripts and pipeline when set.
        profile, pipeline, args_engine, clear_output, execution_dir: As for
            :func:`build`.
        project, binary, env, timeout: Transport options; see :func:`cli`.

    Returns:
        True once the CLI confirms completion.
    """
    args = _option("profile", profile, "profile")
    args += _common(execution_dir, clear_output, pipeline, args_engine)
    args += _steps(steps, pipeline, scripts)
    if scripts is not None:
        if isinstance(scripts, (str, bytes)) or not isinstance(scripts, Sequence):
            raise _invalid("scripts must be a list of strings.")
        args += [f"--scripts={_text(s, 'scripts')}" for s in scripts] or ["--scripts"]
    return _complete(cli("build-dev", args, **_transport(project, binary, env, timeout)))


# --- Paths and versions ------------------------------------------------------


def path_get(
    label: str,
    *parts: str,
    safe: bool = True,
    format: Optional[str] = None,
    relative_to: Optional[str] = None,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> str:
    """Resolve one logical project path without creating it (``proj path get``).

    Args:
        label: Declared directory label or builtin, such as ``"output"``.
        parts: Relative fragments appended under the label's root.
        safe: True for the captured versioned safe target, False for the
            configured final target.
        format: ``"auto"``, ``"relative"`` or ``"absolute"``; None keeps the
            configured policy.
        relative_to: Base for relative output (``--relative-to``).
        project, binary, env, timeout: Transport options; see :func:`cli`.

    Returns:
        The path as a string.
    """
    _text(label, "label")
    for part in parts:
        if not isinstance(part, str) or "\0" in part:
            raise _invalid("Path fragments must be strings.")
    args = [f"--label={label}", f"--target={'safe' if _flag(safe, 'safe') else 'final'}"]
    if format is not None:
        if format not in ("auto", "relative", "absolute"):
            raise _invalid("format must be None, 'auto', 'relative' or 'absolute'.")
        args.append(f"--format={format}")
    args += _option("relative-to", relative_to, "relative_to")
    args += ["--", *parts]
    path = _value(cli("path get", args, **_transport(project, binary, env, timeout)), "path")
    if not isinstance(path, str) or not path:
        raise ProtocolError("invalid_protocol", "The CLI returned an invalid path.")
    return _native_path(path)


def version_get(
    *,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> str:
    """Return the captured project version without a leading ``v``."""
    reply = cli("version get", ["--no-v"], **_transport(project, binary, env, timeout))
    text = _value(reply, "text")
    if not isinstance(text, str) or not text:
        raise ProtocolError("invalid_protocol", "The CLI returned invalid version text.")
    return text


def version_set(
    version: str,
    only_if_exists: bool = True,
    *,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> bool:
    """Set VERSION, synchronising an existing DESCRIPTION unless disabled.

    Args:
        version: A version string supported by the CLI.
        only_if_exists: Leave an absent VERSION absent (a no-op) when True.

    Returns:
        True on success or no-op.
    """
    _text(version, "version")
    transport = _transport(project, binary, env, timeout)
    if _flag(only_if_exists, "only_if_exists"):
        root = path_get("project", format="absolute", **transport)
        if not os.path.exists(os.path.join(root, "VERSION")):
            return True
    return _complete(cli("version set", ["--", version], **transport))


# --- Restore, get and source -------------------------------------------------


def restore(
    labels: Labels = None,
    *,
    version: Optional[str] = None,
    destination: Optional[str] = None,
    clear: bool = False,
    profile: Optional[str] = None,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> Dict[str, Any]:
    """Restore directories of this checkout's build (``proj restore``).

    Args:
        labels: Label or labels; None restores the CLI default (raw).
        version: Exact build version; None uses the checkout's version.
        destination: Recorded destination title; None uses ``archive``, then
            each raw label's recorded Zenodo record or draft.
        clear: Discard destination-only files after staging succeeds.

    Returns:
        The CLI's ``restore`` result dict.
    """
    args = _label_options(labels) + _option("version", version, "version")
    args += _option("destination", destination, "destination")
    args += (["--clear"] if _flag(clear, "clear") else []) + _option("profile", profile, "profile")
    return _mapping(cli("restore", args, **_transport(project, binary, env, timeout)), "restore")


def publish_retry(
    *,
    version: Optional[str] = None,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> str:
    """Send what a pushed build left unpublished (``proj publish retry``).

    Sends the pending destinations from the copy of the build's files frozen
    in the checkout's ``.projr/pending-publications/`` receipt. The upstream
    branch must already contain the build commit, and the destination settings
    must match the build's. Runs no scripts or hooks.

    Args:
        version: Build version, with or without a leading v; needed when this
            branch has several pending publications.

    Returns:
        The published build version, such as ``"v1.2.3"``.
    """
    reply = cli(
        "publish retry",
        _option("version", version, "version"),
        **_transport(project, binary, env, timeout),
    )
    published = _value(reply, "published")
    if not isinstance(published, str) or not published:
        raise ProtocolError("invalid_protocol", "The CLI publish result is invalid.")
    return published


def _get_common(labels, version, out, overwrite, profile) -> list:
    args = _label_options(labels) + _option("version", version, "version")
    if out is not None:
        args += _option("out", os.fspath(out), "out")
    args += (["--overwrite"] if _flag(overwrite, "overwrite") else []) + _option(
        "profile", profile, "profile"
    )
    return args


def get_local(
    path: Optional[PathLike] = None,
    *,
    remote: Optional[str] = None,
    labels: Labels = None,
    version: Optional[str] = None,
    out: Optional[PathLike] = None,
    overwrite: bool = False,
    profile: Optional[str] = None,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> Dict[str, Any]:
    """Copy directories from a local analysis or registered local remote (``proj get local``).

    Args:
        path: Root of the producing analysis (exclusive with ``remote``).
        remote: A local remote registered in this project.
        labels, version: Labels and exact build version; None uses the
            producer's recorded labels and completed build.
        out: Directory receiving ``<out>/<label>/``; None uses ``.``.
        overwrite: Replace changed or extra files.

    Returns:
        The CLI's ``get`` result dict.
    """
    args = []
    if path is not None:
        args += _option("path", os.fspath(path), "path")
    args += _option("remote", remote, "remote") + _get_common(
        labels, version, out, overwrite, profile
    )
    return _mapping(cli("get local", args, **_transport(project, binary, env, timeout)), "get")


def get_github(
    repo: Optional[str] = None,
    *,
    remote: Optional[str] = None,
    tag: Optional[str] = None,
    labels: Labels = None,
    version: Optional[str] = None,
    out: Optional[PathLike] = None,
    overwrite: bool = False,
    profile: Optional[str] = None,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> Dict[str, Any]:
    """Copy directories from GitHub Releases (``proj get github``).

    Args:
        repo: ``owner/repo`` or ``owner/repo@branch`` (exclusive with ``remote``).
        remote: A GitHub remote registered in this project.
        tag: A concrete Release tag.
        labels, version, out, overwrite, profile: As for :func:`get_local`.

    Credentials such as ``GITHUB_TOKEN`` must be passed explicitly in ``env``.
    """
    args = _option("repo", repo, "repo") + _option("remote", remote, "remote")
    args += _option("tag", tag, "tag") + _get_common(labels, version, out, overwrite, profile)
    return _mapping(cli("get github", args, **_transport(project, binary, env, timeout)), "get")


def source(
    labels: Labels = None,
    *,
    remote: Optional[str] = None,
    version: Optional[str] = None,
    cue: Optional[str] = None,
    strategy: Optional[str] = None,
    inspect: Optional[str] = None,
    conflict: Optional[str] = None,
    profile: Optional[str] = None,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> Dict[str, Any]:
    """Fetch raw inputs as configured by ``build.source`` (``proj source``).

    Machine calls never prompt: ``conflict`` or the configured policy decides
    what happens to local edits. Returns the CLI's ``source`` result dict.
    """
    args = _label_options(labels)
    for flag, value in (
        ("remote", remote),
        ("version", version),
        ("cue", cue),
        ("strategy", strategy),
        ("inspect", inspect),
        ("conflict", conflict),
        ("profile", profile),
    ):
        args += _option(flag, value, flag)
    return _mapping(cli("source", args, **_transport(project, binary, env, timeout)), "source")


def restore_repo(
    repo: str,
    path: Optional[PathLike] = None,
    *,
    labels: Labels = None,
    remote: Optional[str] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> Dict[str, Any]:
    """Clone a repository with the installed Git and restore its inputs (``proj restore-repo``).

    A relative ``path`` is resolved against the Python working directory.
    Returns the CLI's ``restore_repo`` result dict.
    """
    args = (
        _label_options(labels) + _option("remote", remote, "remote") + ["--", _text(repo, "repo")]
    )
    if path is not None:
        args.append(_text(os.fspath(path), "path"))
    reply = cli("restore-repo", args, binary=binary, env=env, timeout=timeout)
    return _mapping(reply, "restore_repo")


def history(
    attempt: Optional[str] = None,
    limit: int = 20,
    *,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> Dict[str, Any]:
    """Inspect recorded build outcomes (``proj history``).

    Args:
        attempt: None for recent summaries, or one attempt ID for its final files.
        limit: Number of summaries, 1 to 100.

    Returns:
        The CLI's ``history`` result dict (summaries in ``entries``).
    """
    if isinstance(limit, bool) or not isinstance(limit, int) or not 1 <= limit <= 100:
        raise _invalid("limit must be a whole number, 1 to 100.")
    args = _option("attempt", attempt, "attempt") + [f"--limit={limit}"]
    return _mapping(cli("history", args, **_transport(project, binary, env, timeout)), "history")


# --- Initialization ----------------------------------------------------------


def _init_project(project: Optional[PathLike]) -> PathLike:
    # Like the R helpers, initialization targets the working directory rather
    # than a configured ancestor that discovery could otherwise select.
    return os.getcwd() if project is None else project


def init_plan(
    *,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> Dict[str, bool]:
    """Inspect existing setup without writes (``proj init plan``).

    ``project`` defaults to the current working directory.
    """
    reply = cli("init plan", [], **_transport(_init_project(project), binary, env, timeout))
    value = _mapping(reply, "initialization")
    fields = {
        "git_available",
        "git_repository",
        "remote",
        "readme_md",
        "readme_rmd",
        "description",
        "citation",
    }
    if set(value) != fields or not all(isinstance(v, bool) for v in value.values()):
        raise ProtocolError("invalid_protocol", "The CLI returned invalid initialization state.")
    return value


def init(
    *,
    description_file: bool = False,
    readme_rmd: bool = False,
    renv: bool = False,
    citation: bool = False,
    title: Optional[str] = None,
    purpose: Optional[str] = None,
    contact_name: Optional[str] = None,
    contact_email: Optional[str] = None,
    code_license: Optional[str] = None,
    copyright_holder: Optional[str] = None,
    author_family: Sequence[str] = (),
    author_given: Sequence[str] = (),
    author_name: Sequence[str] = (),
    git: bool = False,
    github: bool = False,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> bool:
    """Create missing project files noninteractively (``proj init``).

    Every metadata value is explicit; nothing is prompted for. ``renv`` uses
    an already installed renv and installs nothing. Setup is incremental, not
    a transaction. ``project`` defaults to the current working directory.
    """
    flags = {
        "description-file": description_file,
        "readme-rmd": readme_rmd,
        "renv": renv,
        "citation": citation,
    }
    args = [f"--{name}" for name, value in flags.items() if _flag(value, name.replace("-", "_"))]
    args += [
        f"--git={str(_flag(git, 'git')).lower()}",
        f"--github={str(_flag(github, 'github')).lower()}",
    ]
    if code_license is not None and code_license not in _LICENSES + ("none",):
        raise _invalid("code_license must be ccby, apache, cc0, proprietary or none.")
    for flag, value in (
        ("title", title),
        ("purpose", purpose),
        ("contact-name", contact_name),
        ("contact-email", contact_email),
        ("code-license", code_license),
        ("copyright-holder", copyright_holder),
    ):
        args += _option(flag, value, flag.replace("-", "_"))
    authors = {"family": author_family, "given": author_given, "name": author_name}
    for kind, values in authors.items():
        if isinstance(values, (str, bytes)) or not isinstance(values, Sequence):
            raise _invalid(f"author_{kind} must be a list of strings.")
        args += [f"--author-{kind}={_text(v, 'author_' + kind)}" for v in values]
    if author_given and len(author_given) != len(author_family):
        raise _invalid("Supply one given name per family name, or omit all given names.")
    transport = _transport(_init_project(project), binary, env, timeout)
    return _complete(cli("init", args, **transport))


def init_readme(
    readme_rmd: bool = False,
    title: Optional[str] = None,
    purpose: Optional[str] = None,
    *,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> bool:
    """Create a missing README without rendering or replacing one (``proj init readme``)."""
    args = (["--rmd"] if _flag(readme_rmd, "readme_rmd") else []) + _option("title", title, "title")
    args += _option("description", purpose, "purpose")
    transport = _transport(_init_project(project), binary, env, timeout)
    return _complete(cli("init readme", args, **transport))


def init_license(
    license: str,
    label: Optional[str] = None,
    first_name: Optional[str] = None,
    last_name: Optional[str] = None,
    *,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> bool:
    """License root code or one declared directory (``proj init license``).

    Args:
        license: ``ccby``, ``apache``, ``cc0`` or ``proprietary``.
        label: None for root code, else one declared directory label.
        first_name, last_name: Required for ``proprietary``.
    """
    if license not in _LICENSES:
        raise _invalid("Select an explicit supported code licence.")
    if license == "proprietary" and (first_name is None or last_name is None):
        raise _invalid("Supply first_name and last_name for proprietary licensing.")
    args = _option("license", license, "license") + _option("label", label, "label")
    args += _option("first-name", first_name, "first_name") + _option(
        "last-name", last_name, "last_name"
    )
    transport = _transport(_init_project(project), binary, env, timeout)
    return _complete(cli("init license", args, **transport))


def init_renv(
    *,
    project: Optional[PathLike] = None,
    binary: Optional[PathLike] = None,
    env: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
) -> bool:
    """Initialise bare renv with already installed renv (``proj init renv``).

    Nothing is installed or restored; existing renv state is protected.
    """
    transport = _transport(_init_project(project), binary, env, timeout)
    return _complete(cli("init renv", [], **transport))
