"""Unconditional tests against a fake CLI; no proj installation is needed."""

import json
import os
import shutil
import stat
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import projcli  # noqa: E402
from projcli import _transport  # noqa: E402

FAKE = Path(__file__).resolve().parent / "fake_proj.py"
WINDOWS = os.name == "nt"


def envelope(ok=True, result=None, error=None, protocol=1, version="0.4.0-preview.6"):
    return json.dumps(
        {
            "protocol_version": protocol,
            "cli_version": version,
            "ok": ok,
            "result": {"path": "a b"} if result is None and ok else result,
            "error": error,
        }
    )


class Base(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp(prefix="projcli py "))
        self.addCleanup(shutil.rmtree, self.dir, True)
        self.record = self.dir / "record.jsonl"
        if WINDOWS:
            # Windows requires a native .exe; run the fake through the
            # interpreter by replacing only the executable resolution seam.
            patcher = mock.patch.object(
                _transport, "command_prefix", lambda binary: [sys.executable, str(FAKE)]
            )
            patcher.start()
            self.addCleanup(patcher.stop)
            self.binary = None
        else:
            self.binary = self.dir / "proj"
            self.binary.write_text(f"#!{sys.executable}\n" + FAKE.read_text())
            self.binary.chmod(self.binary.stat().st_mode | stat.S_IXUSR)
        self.project = self.dir / "project é"
        self.project.mkdir()

    def call(self, function, *args, mode="", extra=None, **kwargs):
        env = {"FAKE_RECORD": str(self.record), "FAKE_MODE": mode}
        env.update(extra or {})
        kwargs.setdefault("binary", self.binary)
        return function(*args, env=env, **kwargs)

    def calls(self):
        if not self.record.exists():
            return []
        return [json.loads(line) for line in self.record.read_text().splitlines()]

    def last_argv(self):
        return self.calls()[-1]["argv"]

    def assert_safe(self, error, code):
        self.assertIsInstance(error, projcli.ProjcliError)
        self.assertEqual(error.code, code)
        text = repr(error) + str(error) + repr(vars(error))
        self.assertNotIn("secret-canary", text)
        self.assertIsNone(error.__cause__)
        self.assertIsNone(error.__context__)


class DecodeTests(unittest.TestCase):
    def test_valid_and_invalid_envelopes(self):
        self.assertEqual(_transport.decode(envelope(), 0)["result"]["path"], "a b")
        self.assertEqual(_transport.decode(envelope().encode(), 0)["result"]["path"], "a b")
        bad = [
            ("secret-canary not JSON", 1),
            (envelope(), 17),
            ('{"protocol_version":1,"protocol_version":1}', 0),
            (envelope() + envelope(), 0),
            (envelope(version="not a version"), 0),
            (envelope(ok=True, result={}, error={"code": "query_failed"}), 0),
            (b"\xff\xfe", 0),
        ]
        for text, status in bad:
            with self.assertRaises(projcli.ProtocolError) as caught:
                _transport.decode(text, status)
            self.assertEqual(caught.exception.code, "invalid_protocol")
        with self.assertRaises(projcli.ProtocolError) as caught:
            _transport.decode(envelope(protocol=2), 0)
        self.assertEqual(caught.exception.code, "incompatible_protocol")
        with self.assertRaises(projcli.ProtocolError):
            _transport.decode(envelope(protocol=True), 0)
        # Deep nesting is a protocol error, not a RecursionError.
        with self.assertRaises(projcli.ProtocolError) as caught:
            _transport.decode("[" * 200000, 0)
        self.assertEqual(caught.exception.code, "invalid_protocol")

    def test_failure_codes_map_to_fixed_messages(self):
        error = {"code": "command_failed", "message": "secret-canary"}
        with self.assertRaises(projcli.CommandError) as caught:
            _transport.decode(envelope(False, None, error), 17)
        self.assertEqual((caught.exception.code, caught.exception.status), ("command_failed", 17))
        self.assertNotIn("secret-canary", str(caught.exception))
        for wrong in ("secret-canary", 42, ["x"], {"code": "other", "message": "m"}):
            with self.assertRaises(projcli.ProtocolError):
                _transport.decode(envelope(False, None, wrong), 1)

    def test_capabilities(self):
        valid = {"capability_version": 1, "non_interactive": True, "machine_commands": ["x"]}
        self.assertEqual(_transport.capabilities_commands({"result": valid}), ["x"])
        for change in (
            {"capability_version": 2},
            {"capability_version": True},
            {"non_interactive": False},
            {"machine_commands": []},
            {"machine_commands": [""]},
        ):
            with self.assertRaises(projcli.ProtocolError) as caught:
                _transport.capabilities_commands({"result": {**valid, **change}})
            self.assertEqual(caught.exception.code, "incompatible_capabilities")

    def test_argv(self):
        argv = _transport.argv("path get", ["--label", "output", "a;$(echo x)&.csv"], "p q")
        self.assertEqual(argv[:4], ["--machine", "--non-interactive", "--project", "p q"])
        self.assertEqual(argv[-1], "a;$(echo x)&.csv")
        self.assertNotIn("--project", _transport.argv("version get", [], None))
        for flag in ("--project=x", "--machine", "--non-interactive", "--help", "-h"):
            with self.assertRaises(projcli.InvalidArgumentError):
                _transport.argv("build", [flag], "p")
        self.assertEqual(_transport.argv("path get", ["--", "--project"], "p")[-1], "--project")
        # A subcommand's own --version option is not the global version flag.
        self.assertEqual(
            _transport.argv("restore", ["--version=1.0.0"], None)[-1], "--version=1.0.0"
        )


class EnvironmentTests(unittest.TestCase):
    inherited = {
        "PATH": "/usr/bin",
        "HOME": "/home/u",
        "LANG": "C.UTF-8",
        "PROJ_PROJECT_ROOT": "/managed",
        "PROJ_RUN_CONTEXT": "{}",
        "VIRTUAL_ENV": "/stale",
        "PYTHONPATH": "/leak",
        "PROJCLI_SESSION_CANARY": "secret-canary",
        "SYSTEMROOT": "C:\\Windows",
    }

    def test_allowlist_and_extras(self):
        env = _transport.child_environment(
            {"PROJCLI_TEST_TOKEN": "t"}, self.inherited, None, windows=False
        )
        self.assertEqual(
            env,
            {
                "PATH": "/usr/bin",
                "HOME": "/home/u",
                "LANG": "C.UTF-8",
                "PROJ_PROJECT_ROOT": "/managed",
                "PROJ_RUN_CONTEXT": "{}",
                "PROJCLI_TEST_TOKEN": "t",
            },
        )

    def test_windows_control_variables(self):
        env = _transport.child_environment(
            None, {"Path": "C:\\bin", "SystemRoot": "C:\\Windows"}, None, windows=True
        )
        self.assertEqual(env, {"PATH": "C:\\bin", "SYSTEMROOT": "C:\\Windows"})

    def test_virtual_environment(self):
        python = {"VIRTUAL_ENV": "/venv", "bin": "/venv/bin"}
        env = _transport.child_environment(None, self.inherited, python, windows=False)
        self.assertEqual(env["PATH"], os.pathsep.join(["/venv/bin", "/usr/bin"]))
        self.assertEqual(env["VIRTUAL_ENV"], "/venv")
        self.assertEqual(
            _transport.child_environment(None, {}, None, windows=False, binary="/b/proj"),
            {"PROJCLI_BIN": "/b/proj"},
        )
        again = _transport.child_environment(None, env, python, windows=False)
        self.assertEqual(again["PATH"], env["PATH"])
        alone = _transport.child_environment(None, {}, python, windows=False)
        self.assertEqual(alone["PATH"], "/venv/bin")

    def test_python_environment_detection(self):
        self.assertIsNone(_transport.python_environment("/usr", "/usr", "/usr/bin/python3"))
        found = _transport.python_environment("/p/.venv", "/usr", "/p/.venv/bin/python")
        self.assertEqual(found["VIRTUAL_ENV"], "/p/.venv")
        self.assertEqual(found["bin"], os.path.abspath("/p/.venv/bin"))

    def test_rejected_extras(self):
        for env in (
            {"PATH": "x"},
            {"PROJCLI_BIN": "x"},
            {"virtual_env": "x"},
            {"PROJ_RUN_CONTEXT": "x"},
            {"A": "1", "a": "2"},
            {"": "x"},
            {"1A": "x"},
            {"A": 1},
            {"A": "nul\0"},
            ["A"],
        ):
            with self.assertRaises(projcli.InvalidArgumentError):
                _transport.child_environment(env, {}, None, windows=False)
        with self.assertRaises(projcli.InvalidArgumentError):
            _transport.child_environment({"SystemRoot": "x"}, {}, None, windows=True)


class DiscoveryTests(unittest.TestCase):
    def test_missing_binary_downloads_nothing(self):
        missing = os.path.join(tempfile.gettempdir(), "projcli-missing-command")
        with self.assertRaises(projcli.CliNotFoundError) as caught:
            projcli.cli(binary=missing)
        self.assertEqual(caught.exception.code, "binary_missing")
        with (
            mock.patch.dict(os.environ, {"PROJCLI_BIN": ""}),
            mock.patch.object(_transport.shutil, "which", return_value=None),
        ):
            with self.assertRaises(projcli.CliNotFoundError):
                _transport.resolve_binary()

    def test_invalid_binary_types(self):
        for value in (["proj"], 3, "a\0b"):
            with self.assertRaises(projcli.InvalidArgumentError):
                _transport.resolve_binary(value)

    @unittest.skipUnless(WINDOWS, "Windows launcher rule")
    def test_windows_requires_native_exe(self):
        with tempfile.TemporaryDirectory() as directory:
            launcher = Path(directory, "proj.cmd")
            launcher.write_text("@echo off\n")
            with self.assertRaises(projcli.InvalidArgumentError) as caught:
                _transport.resolve_binary(launcher)
            self.assertEqual(caught.exception.code, "invalid_binary")

    @unittest.skipIf(WINDOWS, "POSIX executable bit")
    def test_environment_variable_and_path_discovery(self):
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory, "proj")
            target.write_text("#!/bin/sh\n")
            with mock.patch.dict(os.environ, {"PROJCLI_BIN": str(target)}):
                with self.assertRaises(projcli.CliNotFoundError):
                    _transport.resolve_binary()  # not executable
                target.chmod(0o700)
                self.assertEqual(_transport.resolve_binary(), str(target))
            with mock.patch.dict(os.environ, {"PROJCLI_BIN": "", "PATH": directory}):
                self.assertEqual(_transport.resolve_binary(), str(target))


class FakeCliTests(Base):
    def test_capabilities_and_versions(self):
        reply = self.call(projcli.cli)
        self.assertEqual(reply["result"]["capability_version"], 1)
        self.assertEqual(self.calls(), [])  # capabilities is never recorded as a command
        self.assertEqual(self.call(projcli.version_get), "1.2.3")
        self.assertEqual(
            self.last_argv(), ["--machine", "--non-interactive", "version", "get", "--no-v"]
        )

    def test_project_none_keeps_discovery_and_cwd(self):
        before = os.getcwd()
        self.call(projcli.path_get, "output", "a b.csv")
        self.assertNotIn("--project", self.last_argv())
        self.assertEqual(os.getcwd(), before)
        self.call(projcli.path_get, "output", project=self.project)
        argv = self.last_argv()
        self.assertEqual(argv[2:4], ["--project", os.path.abspath(str(self.project))])

    def test_environment_reaches_child_through_allowlist_only(self):
        with mock.patch.dict(
            os.environ,
            {"PROJCLI_SESSION_CANARY": "secret-canary", "PROJ_PROJECT_ROOT": str(self.project)},
        ):
            self.call(projcli.version_get, extra={"PROJCLI_TEST_TOKEN": "token"})
        env = self.calls()[-1]["env"]
        self.assertEqual(env["PROJCLI_TEST_TOKEN"], "token")
        self.assertEqual(env["PROJ_PROJECT_ROOT"], str(self.project))
        self.assertNotIn("PROJCLI_SESSION_CANARY", env)
        if not WINDOWS:
            self.assertEqual(env["PROJCLI_BIN"], str(self.binary))
        if sys.prefix != getattr(sys, "base_prefix", sys.prefix):
            self.assertEqual(env["VIRTUAL_ENV"], sys.prefix)
            self.assertTrue(
                env["PATH"].startswith(os.path.dirname(os.path.abspath(sys.executable)))
            )
        else:
            self.assertNotIn("VIRTUAL_ENV", env)

    def test_argument_vectors(self):
        path = self.call(
            projcli.path_get, "output", "x;$(rm -rf y)&.csv", safe=False, format="absolute"
        )
        self.assertEqual(path, "/root/x;$(rm -rf y)&.csv")
        self.assertEqual(
            self.last_argv()[2:],
            [
                "path",
                "get",
                "--label=output",
                "--target=final",
                "--format=absolute",
                "--",
                "x;$(rm -rf y)&.csv",
            ],
        )
        cases = [
            (
                lambda **k: projcli.build(
                    "patch",
                    msg="-starts with dash\n\nbody",
                    profile="a,b",
                    pipeline=["p1", "p*"],
                    archive_local=True,
                    archive_github=["output", "docs"],
                    always_archive=False,
                    args_engine={"quiet": True, "rmd": {"params": {"n": 1}}},
                    clear_output="never",
                    execution_dir="project",
                    **k,
                ),
                [
                    "build",
                    "--patch",
                    "--description=-starts with dash\n\nbody",
                    "--profile=a,b",
                    "--execution-dir=project",
                    "--output-clear-stage=none",
                    "--pipeline=p1,p*",
                    '--args-engine={"quiet": true, "rmd": {"params": {"n": 1}}}',
                    "--archive-local",
                    "--archive-github=output,docs",
                    "--always-archive=false",
                ],
            ),
            (lambda **k: projcli.build_minor(**k), ["build", "--minor"]),
            (
                lambda **k: projcli.build_dev(pipeline=False, scripts=[], **k),
                ["build-dev", "--pipeline=false", "--scripts"],
            ),
            (
                lambda **k: projcli.build_dev(scripts=["a.py", "!b.py"], **k),
                ["build-dev", "--scripts=a.py", "--scripts=!b.py"],
            ),
            (
                lambda **k: projcli.yml_get(profile="p", check=True, **k),
                ["yml", "get", "--profile=p", "--check"],
            ),
            (
                lambda **k: projcli.param_get("model", "-seed", **k),
                ["yml", "parameter", "--", "model", "-seed"],
            ),
            (
                lambda **k: projcli.restore(
                    ["raw-data", "output"],
                    version="1.0.0",
                    destination="local:archive",
                    clear=True,
                    **k,
                ),
                [
                    "restore",
                    "--label=raw-data",
                    "--label=output",
                    "--version=1.0.0",
                    "--destination=local:archive",
                    "--clear",
                ],
            ),
            (
                lambda **k: projcli.get_local(
                    "../producer", labels="output", out="in", overwrite=True, **k
                ),
                ["get", "local", "--path=../producer", "--label=output", "--out=in", "--overwrite"],
            ),
            (
                lambda **k: projcli.get_github("o/r", tag="v1", **k),
                ["get", "github", "--repo=o/r", "--tag=v1"],
            ),
            (
                lambda **k: projcli.source("raw-data", remote="r", conflict="overwrite", **k),
                ["source", "--label=raw-data", "--remote=r", "--conflict=overwrite"],
            ),
            (
                lambda **k: projcli.init_readme(True, "T", "P", **k),
                ["init", "readme", "--rmd", "--title=T", "--description=P"],
            ),
            (
                lambda **k: projcli.init_license("proprietary", None, "A", "B", **k),
                ["init", "license", "--license=proprietary", "--first-name=A", "--last-name=B"],
            ),
            (lambda **k: projcli.init_renv(**k), ["init", "renv"]),
            (
                lambda **k: projcli.history("a1", limit=5, **k),
                ["history", "--attempt=a1", "--limit=5"],
            ),
            (
                lambda **k: projcli.init(
                    citation=True,
                    title="T",
                    author_family=["F"],
                    author_given=["G"],
                    git=True,
                    **k,
                ),
                [
                    "init",
                    "--citation",
                    "--git=true",
                    "--github=false",
                    "--title=T",
                    "--author-family=F",
                    "--author-given=G",
                ],
            ),
        ]
        for function, expected in cases:
            result = self.call(function, project=self.project)
            self.assertTrue(result is True or isinstance(result, dict), expected)
            self.assertEqual(self.last_argv()[4:], expected)
        # restore-repo runs before project selection and takes no project.
        self.call(projcli.restore_repo, "o/r", "dir", labels=["raw-data"])
        self.assertEqual(
            self.last_argv()[2:], ["restore-repo", "--label=raw-data", "--", "o/r", "dir"]
        )
        self.assertEqual(self.call(projcli.restore), {"labels": ["raw-data"]})
        self.assertEqual(self.call(projcli.publish_retry, version="1.2.3"), "v1.2.3")
        self.assertEqual(self.last_argv()[2:], ["publish", "retry", "--version=1.2.3"])
        self.assertEqual(self.call(projcli.param_get, "model"), {"seed": 42})
        self.assertEqual(self.call(projcli.yml_get), {"build": {"git": False}})
        self.assertTrue(self.call(projcli.yml_check))
        self.assertFalse(any(self.call(projcli.init_plan).values()))

    def test_init_defaults_to_working_directory(self):
        self.call(projcli.init_plan)
        self.assertEqual(self.last_argv()[2:4], ["--project", os.getcwd()])

    def test_version_set_only_if_exists(self):
        with mock.patch.object(projcli._api, "path_get", return_value=str(self.project)):
            self.assertTrue(self.call(projcli.version_set, "1.0.0"))
            self.assertEqual(self.calls(), [])
            (self.project / "VERSION").write_text("v0.1.0\n")
            self.assertTrue(self.call(projcli.version_set, "-1.0.0"))
        self.assertEqual(
            self.last_argv(), ["--machine", "--non-interactive", "version", "set", "--", "-1.0.0"]
        )

    def test_steps_are_one_json_array(self):
        steps = ["a, é.py", {"pipeline": ["model-*", "fit"]}, {"exclude": "draft.py"}, "a, é.py"]
        for build in (
            projcli.build_major,
            projcli.build_minor,
            projcli.build_patch,
            projcli.build_dev,
        ):
            for selection in ([], ["one.py"], steps):
                self.call(build, steps=selection)
                (arg,) = [item for item in self.last_argv() if item.startswith("--steps=")]
                self.assertEqual(json.loads(arg.removeprefix("--steps=")), selection)

    def test_local_validation_happens_before_any_subprocess(self):
        for function, args, kwargs in [
            (projcli.build, ("weekly",), {}),
            (projcli.build, ("patch",), {"archive_local": []}),
            (projcli.build, ("patch",), {"pipeline": True}),
            (projcli.build, ("patch",), {"pipeline": []}),
            (projcli.build, ("patch",), {"msg": "a\0b"}),
            (projcli.build, ("patch",), {"args_engine": '{"quiet": true}'}),
            (projcli.build, ("patch",), {"args_engine": {"x": float("nan")}}),
            (projcli.build, ("patch",), {"execution_dir": "elsewhere"}),
            (projcli.build, ("patch",), {"always_archive": "yes"}),
            (projcli.build_dev, (), {"scripts": "a.py"}),
            (projcli.build_patch, (), {"steps": [], "pipeline": False}),
            (projcli.build_dev, (), {"steps": [], "pipeline": "fit"}),
            (projcli.build_dev, (), {"steps": [], "scripts": []}),
            (projcli.build_dev, (), {"steps": "a.py"}),
            (projcli.build_dev, (), {"steps": {"pipeline": "fit"}}),
            (projcli.build_dev, (), {"steps": [" "]}),
            (projcli.build_dev, (), {"steps": [None]}),
            (projcli.build_dev, (), {"steps": [{"unknown": "a.py"}]}),
            (projcli.build_dev, (), {"steps": [{"pipeline": "fit", "script": "a.py"}]}),
            (projcli.build_dev, (), {"steps": [{"pipeline": []}]}),
            (projcli.build_dev, (), {"steps": [{"pipeline": ["fit", " "]}]}),
            (projcli.build_dev, (), {"steps": [{"pipeline": False}]}),
            (projcli.build_dev, (), {"steps": [{"exclude": ["a.py"]}]}),
            (projcli.build_dev, (), {"steps": [{"exclude": "a\0b"}]}),
            (projcli.path_get, ("output",), {"safe": 1}),
            (projcli.path_get, ("output",), {"format": "posix"}),
            (projcli.restore, (["a,b"],), {}),
            (projcli.restore, ([],), {}),
            (projcli.source, ((),), {}),
            (projcli.history, (), {"limit": 0}),
            (projcli.init, (), {"author_family": ["F"], "author_given": ["G", "H"]}),
            (projcli.init, (), {"title": "two\nlines"}),
            (projcli.init_license, ("gpl",), {}),
            (projcli.init_license, ("proprietary",), {}),
        ]:
            with self.assertRaises(projcli.InvalidArgumentError, msg=(function, args, kwargs)):
                self.call(function, *args, project=self.project, **kwargs)
        self.assertEqual(self.calls(), [])
        with self.assertRaises(projcli.InvalidArgumentError):
            self.call(projcli.cli, "path get", "--label output")
        with self.assertRaises(projcli.InvalidArgumentError):
            self.call(projcli.cli, timeout=0)
        with self.assertRaises(projcli.InvalidArgumentError) as caught:
            self.call(projcli.cli, "path get", project=self.dir / "missing")
        self.assertEqual(caught.exception.code, "invalid_project")

    def test_error_mapping_is_safe(self):
        cases = [
            ("fail:command_failed", projcli.CommandError, "command_failed"),
            ("fail:query_failed", projcli.CommandError, "query_failed"),
            ("garbage", projcli.ProtocolError, "invalid_protocol"),
            ("protocol2", projcli.ProtocolError, "incompatible_protocol"),
            ("capability2", projcli.ProtocolError, "incompatible_capabilities"),
            ("version_change", projcli.ProtocolError, "cli_changed"),
            ("status_mismatch", projcli.ProtocolError, "invalid_protocol"),
        ]
        for mode, kind, code in cases:
            with self.assertRaises(kind, msg=mode) as caught:
                self.call(projcli.build_dev, mode=mode, extra={"TOKEN": "secret-canary"})
            self.assert_safe(caught.exception, code)
        self.assertEqual(caught.exception.status, None)
        with self.assertRaises(projcli.CommandError) as caught:
            self.call(projcli.build_dev, mode="fail:command_failed")
        self.assertEqual(caught.exception.status, 1)

    def test_unadvertised_command(self):
        with self.assertRaises(projcli.ProtocolError) as caught:
            self.call(projcli.build_dev, extra={"FAKE_COMMANDS": "capabilities;build"})
        self.assert_safe(caught.exception, "unsupported_command")
        self.assertEqual(self.calls(), [])

    def test_timeout_kills_child_tree(self):
        pid_file = self.dir / "grandchild.pid"
        with self.assertRaises(projcli.TransportError) as caught:
            self.call(projcli.build_dev, mode="sleep", timeout=8, extra={"FAKE_PID": str(pid_file)})
        self.assert_safe(caught.exception, "timeout")
        self.assertTrue(pid_file.exists(), "the command itself must have started")
        if not WINDOWS:
            pid = int(pid_file.read_text())
            for _ in range(50):
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    break
                time.sleep(0.1)
            else:
                self.fail("the grandchild survived the timeout")

    @unittest.skipIf(WINDOWS, "processx-style tree cleanup after exit is POSIX only")
    def test_descendants_are_cleaned_up_after_a_normal_exit(self):
        pid_file = self.dir / "linger.pid"
        self.call(projcli.build_dev, mode="linger", extra={"FAKE_PID": str(pid_file)})
        pid = int(pid_file.read_text())
        for _ in range(50):
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                break
            time.sleep(0.1)
        else:
            self.fail("a descendant outlived a successful call")

    def test_crash_and_help_replies(self):
        with self.assertRaises(projcli.TransportError) as caught:
            self.call(projcli.build_dev, mode="crash")
        self.assert_safe(caught.exception, "terminated")
        self.assertEqual(caught.exception.status, 3)
        with self.assertRaises(projcli.ProtocolError) as caught:
            self.call(projcli.cli, "build-dev", mode="help")
        self.assert_safe(caught.exception, "invalid_protocol")
        for args in (["help"], ["-hh"], ["-xh"]):
            with self.assertRaises(projcli.InvalidArgumentError):
                self.call(projcli.cli, "init", args)

    def test_generator_arguments_are_kept(self):
        self.call(projcli.cli, "build-dev", (a for a in ["--profile=p"]))
        self.assertEqual(self.last_argv()[2:], ["build-dev", "--profile=p"])

    def test_argument_errors_start_no_subprocess(self):
        with mock.patch.object(_transport, "process") as process:
            for kwargs in (
                {"project": self.dir / "missing"},
                {"args": ["--project=x"]},
            ):
                with self.assertRaises(projcli.InvalidArgumentError):
                    projcli.cli("path get", binary=self.binary, **kwargs)
            with self.assertRaises(projcli.InvalidArgumentError):
                projcli.cli("capabilities", ["x"], binary=self.binary)
        process.assert_not_called()


if __name__ == "__main__":
    unittest.main()
