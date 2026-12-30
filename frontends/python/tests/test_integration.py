"""Native integration against a real proj CLI.

Set PROJCLI_PY_TEST_BINARY to a CLI built from this source to make the tests
required; otherwise they run against ``proj`` on PATH when it is compatible
and are skipped when no CLI is installed. Run from a virtual environment in
which ``projcli`` is importable: analysis scripts import it in the child.
"""

import contextlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import projcli  # noqa: E402

REQUIRED = os.environ.get("PROJCLI_PY_TEST_BINARY", "")
BINARY = REQUIRED or shutil.which("proj")
IN_VENV = sys.prefix != getattr(sys, "base_prefix", sys.prefix)

CONFIG = textwrap.dedent(
    """\
    directories:
      raw-data: {path: input}
      cache: {path: _tmp}
      output: {path: released}
      docs: {path: docs}
    build:
      scripts: [analysis.py]
      git: false
    parameters:
      model: {seed: 42}
    """
)

ANALYSIS = textwrap.dedent(
    """\
    import json, os, sys
    import projcli

    observed = {
        "prefix": sys.prefix,
        "token": os.environ.get("PROJCLI_TEST_TOKEN"),
        "pollution": os.environ.get("PROJCLI_SESSION_CANARY", "absent"),
    }
    out = projcli.path_get("output", "result.json", format="absolute")
    os.makedirs(os.path.dirname(out), exist_ok=True)
    root = projcli.path_get("project", format="absolute")
    # Change cwd and (in the preview) VERSION: nested calls keep the managed
    # build snapshot.
    mutate = "MUTATE_VERSION" in os.environ
    if mutate:
        with open(os.path.join(root, "VERSION"), "w") as handle:
            handle.write("v9.9.9\\n")
    os.chdir(os.environ["DECOY"])
    observed["nested_version"] = projcli.version_get()
    observed["seed"] = projcli.param_get("model", "seed")
    observed["out"] = out
    for target in (out, os.path.join(root, "observed.json")):
        with open(target, "w") as handle:
            json.dump(observed, handle)
    if mutate:
        with open(os.path.join(root, "VERSION"), "w") as handle:
            handle.write("v0.1.0\\n")
    print("secret-canary private child diagnostic", file=sys.stderr)
    """
)


@contextlib.contextmanager
def stderr_capture():
    """Capture file descriptor 2 (inherited by the CLI) on POSIX; None elsewhere."""
    if os.name == "nt":
        yield None
        return
    sys.stderr.flush()
    saved = os.dup(2)
    with tempfile.TemporaryFile() as handle:
        os.dup2(handle.fileno(), 2)
        text = []
        try:
            yield lambda: text[0]
        finally:
            os.dup2(saved, 2)
            os.close(saved)
            handle.seek(0)
            text.append(handle.read().decode("utf-8", "replace"))
            sys.stderr.write(text[0])


def compatible():
    if REQUIRED:
        return True
    if not BINARY:
        return False
    try:
        projcli.cli(binary=BINARY)
    except projcli.ProjcliError:
        return False
    return True


@unittest.skipUnless(compatible(), "no compatible proj CLI installed")
class NativeIntegration(unittest.TestCase):
    def setUp(self):
        if REQUIRED:
            self.assertTrue(os.path.isfile(REQUIRED), "PROJCLI_PY_TEST_BINARY must exist")
            self.assertTrue(IN_VENV, "required integration runs from a virtual environment")
        root = Path(tempfile.mkdtemp(prefix="projcli py space "))
        self.addCleanup(shutil.rmtree, root, True)
        suffix = ".exe" if os.name == "nt" else ""
        self.binary = root / f"proj command{suffix}"
        shutil.copy2(BINARY, self.binary)
        self.project = root / "project é"
        for name in ("input", "docs"):
            (self.project / name).mkdir(parents=True)
        (self.project / "input" / "data.csv").write_text("raw\n")
        (self.project / "docs" / "index.html").write_text("<p>doc</p>\n")
        (self.project / "_projr.yml").write_text(CONFIG)
        (self.project / "analysis.py").write_text(ANALYSIS)
        self.decoy = root / "another project"
        self.decoy.mkdir()
        (self.decoy / "VERSION").write_text("v8.8.8\n")
        self.options = {"project": self.project, "binary": self.binary}

    @unittest.skipUnless(os.name == "posix", "POSIX symlink traversal")
    def test_parent_after_symlink(self):
        (self.project / "VERSION").write_text("v1.2.3\n")
        link = self.decoy / "link"
        link.symlink_to(self.project / "input")
        selected = Path(os.path.relpath(link)) / ".."
        direct = subprocess.check_output(
            [self.binary, "--project", selected, "version", "get", "--no-v"], text=True
        ).strip()
        self.assertEqual(direct, "1.2.3")
        self.assertEqual(projcli.version_get(project=selected, binary=self.binary), direct)

        (self.project / "proj").symlink_to(self.binary)
        self.assertEqual(
            projcli.version_get(project=self.project, binary=selected / "proj"), direct
        )

    def test_one_off_steps(self):
        (self.project / "_projr.yml").write_text(
            "directories: {output: {path: released}}\n"
            "pipelines: {model: {steps: [fit.py]}}\n"
            "build: {git: false, steps: [skip.py]}\n"
        )
        (self.project / "VERSION").write_text("v1.2.3\n")
        (self.project / "skip.py").write_text("raise SystemExit(1)\n")
        for name in ("fit", "before"):
            (self.project / f"{name}.py").write_text(
                f'with open("events", "a") as f: print("{name}", file=f)\n'
            )
        options = dict(self.options, execution_dir="project")
        events = self.project / "events"
        for build in (projcli.build_dev, projcli.build_patch):
            self.assertTrue(build(steps=[], **options))
            self.assertFalse(events.exists())
            steps = ["before.py", {"pipeline": "model"}, "before.py"]
            self.assertTrue(build(steps=steps, **options))
            self.assertEqual(events.read_text().splitlines(), ["before", "fit", "before"])
            events.unlink()

    def test_round_trip(self):
        options = self.options
        cap = projcli.cli(binary=self.binary)
        self.assertEqual(cap["protocol_version"], 1)
        self.assertTrue(projcli.version_set("0.1.0", only_if_exists=False, **options))
        self.assertEqual(projcli.version_get(**options), "0.1.0")
        self.assertFalse(projcli.yml_get(**options)["build"]["git"])
        self.assertTrue(projcli.yml_check(**options))
        self.assertEqual(projcli.param_get("model", "seed", **options), 42)
        self.assertIsNone(projcli.param_get("model", "missing", **options))
        fragment = "data é;$(echo literal)&.csv"
        self.assertTrue(projcli.path_get("output", fragment, **options).endswith(fragment))
        with self.assertRaises(projcli.CommandError) as caught:
            projcli.path_get("not-declared", **options)
        self.assertEqual(caught.exception.code, "query_failed")

        # Preview: explicit extra reaches the child, the session canary does not.
        os.environ["PROJCLI_SESSION_CANARY"] = "secret-canary"
        self.addCleanup(os.environ.pop, "PROJCLI_SESSION_CANARY", None)
        extra = {"PROJCLI_TEST_TOKEN": "dummy-token", "DECOY": str(self.decoy)}
        mutate = {**extra, "MUTATE_VERSION": "1"}
        self.assertTrue(projcli.build_dev(execution_dir="project", env=mutate, **options))
        observed = json.loads((self.project / "observed.json").read_text())
        expected = self.project / ".projr" / "v0.1.0-1" / "output" / "result.json"
        self.assertEqual(Path(observed["out"]).resolve(), expected.resolve())
        self.assertFalse((self.project / "released" / "result.json").exists())
        self.assertEqual(observed["token"], "dummy-token")
        self.assertEqual(observed["pollution"], "absent")
        # The captured development run version, not the edited VERSION file.
        self.assertTrue(observed["nested_version"].startswith("0.1.0"), observed)
        self.assertEqual(observed["seed"], 42)
        if IN_VENV:
            # The Python analogue of R_LIBS: proj ran the caller's interpreter.
            self.assertEqual(os.path.realpath(observed["prefix"]), os.path.realpath(sys.prefix))
        self.assertEqual(projcli.version_get(**options), "0.1.0")

        # The CLI validates args_engine for the selected engines; its reason goes
        # to the inherited standard error, never into the Python exception.
        (self.project / "report.Rmd").write_text("# Report\n")
        with stderr_capture() as captured, self.assertRaises(projcli.CommandError) as caught:
            projcli.build_dev(
                scripts=["report.Rmd"], args_engine={"output_file": "x"}, env=extra, **options
            )
        (self.project / "report.Rmd").unlink()
        self.assertEqual(caught.exception.code, "command_failed")
        self.assertNotIn("output_file", repr(vars(caught.exception)) + str(caught.exception))
        if captured is not None:
            self.assertIn("--args-engine option 'output_file' is not supported", captured())

        # Production build with a one-off local archive.
        self.assertTrue(
            projcli.build_patch(
                msg="Python frontend",
                execution_dir="project",
                archive_local=True,
                env=extra,
                **options,
            )
        )
        # The release is v0.1.1; VERSION then moves to the next development version.
        self.assertTrue(projcli.version_get(**options).startswith("0.1.1"))
        final = Path(
            projcli.path_get("output", "result.json", safe=False, format="absolute", **options)
        )
        self.assertEqual(json.loads(final.read_text())["token"], "dummy-token")
        archive = self.project / "_archive"
        self.assertEqual((archive / "raw-data" / "v0.1.1" / "data.csv").read_text(), "raw\n")
        self.assertTrue((archive / "output" / "v0.1.1" / "result.json").is_file())

        self.assertTrue(projcli.history(**options)["entries"])

        # Restore round trip from the registered local archive.
        (self.project / "input" / "data.csv").unlink()
        result = projcli.restore("raw-data", destination="local:archive", **options)
        self.assertIsInstance(result, dict)
        self.assertEqual((self.project / "input" / "data.csv").read_text(), "raw\n")

        # A failing analysis maps to CommandError and keeps the version.
        (self.project / "analysis.py").write_text("raise SystemExit('secret-canary failure')\n")
        with self.assertRaises(projcli.CommandError) as caught:
            projcli.build_patch(env=extra, **options)
        self.assertEqual(caught.exception.code, "command_failed")
        self.assertNotIn("secret-canary", str(caught.exception))
        self.assertTrue(projcli.version_get(**options).startswith("0.1.1"))

    def test_project_none_uses_cli_discovery(self):
        nested = self.project / "input"
        before = os.getcwd()
        os.chdir(nested)
        self.addCleanup(os.chdir, before)
        root = projcli.path_get("project", format="absolute", binary=self.binary)
        self.assertEqual(os.path.realpath(root), os.path.realpath(self.project))
        self.assertEqual(os.getcwd(), str(nested))

    def test_init_plan_and_readme(self):
        target = self.decoy
        plan = projcli.init_plan(project=target, binary=self.binary)
        self.assertFalse(plan["readme_md"])
        self.assertTrue(
            projcli.init_readme(title="T", purpose="P", project=target, binary=self.binary)
        )
        self.assertTrue(projcli.init_plan(project=target, binary=self.binary)["readme_md"])


if __name__ == "__main__":
    unittest.main()
