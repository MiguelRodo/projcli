"""Compare ordered production builds and local archive reads in an offline Linux image."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from native_steps import PIN

CONFIG = """directories:
  raw-data: {path: input}
  output: {path: results}
pipelines:
  analysis: {steps: [fit.R]}
build:
  git: false
  steps: [before.R, {pipeline: analysis}, after.R]
  dest: [arch]
remotes:
  local:
    arch:
      path: ../archive
      structure: archive
      content: [raw-data, output]
      send: {inspect: file}
"""
FIT = r"""
value <- as.integer(readLines("input/n.csv"))
if (nzchar(Sys.getenv("PROJ_PROJECT_ROOT"))) {
  out <- system2(Sys.getenv("FIXTURE_PROJ"),
                 c("path", "get", "--label", "output", "--format", "absolute", "result.csv"),
                 stdout = TRUE)
  stopifnot(length(out) == 1L, is.null(attr(out, "status")))
  dir.create(dirname(out), recursive = TRUE, showWarnings = FALSE)
} else {
  out <- projr::projr_path_get("output", "result.csv", create = TRUE)
}
writeLines(as.character(value * 2L), out)
"""
NATIVE = r"""
library(projr)
args <- commandArgs(TRUE)
pkg <- packageDescription("projr")
stopifnot(identical(pkg$Version, "0.27.0"), identical(pkg$RemoteSha, args[[1]]))
project <- getwd()
usethis::with_project(project, {
  if (args[[2]] == "build") {
    stopifnot(isTRUE(projr_build_patch(project = project, msg = "fixture")))
  } else if (args[[2]] == "restore") {
    stopifnot(isTRUE(projr_restore(label = "raw-data", version = args[[3]],
                                   destination = "local:arch")))
  } else {
    stopifnot(args[[2]] == "get")
    projr_get_local(remote = "arch", label = c("raw-data", "output"),
                    version = args[[3]], out = file.path(project, "download"))
  }
}, force = TRUE, quiet = TRUE)
"""
TOOLS = ("projr", "proj")
CASES = (("1.2.4", "21\n", "42\n"), ("1.2.5", "22\n", "44\n"))


def project(root):
    root.mkdir()
    (root / "_projr.yml").write_text(CONFIG)


def run(root, command, env, expected):
    result = subprocess.run(command, cwd=root, env=env, stdin=subprocess.DEVNULL,
                            capture_output=True, timeout=180)
    actual = {}
    for name in expected:
        path = root / name
        actual[name] = path.read_bytes().decode("ascii", "replace") if path.is_file() else None
    return dict(exit=result.returncode, expected=expected, actual=actual,
                stdout=result.stdout.decode(errors="replace"),
                stderr=result.stderr.decode(errors="replace"),
                passed=result.returncode == 0 and actual == expected)


def history(root, folders):
    return {path.relative_to(root): path.read_bytes()
            for folder in folders for path in (root / folder).rglob("*") if path.is_file()}


def compare(base, producer, binary, runs):
    base.mkdir()
    env = {key: os.environ[key] for key in ("PATH", "SystemRoot") if key in os.environ}
    env.update(HOME=str(base), R_USER=str(base), GIT_CONFIG_NOSYSTEM="1",
               OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1", FIXTURE_PROJ=binary)
    native = ["Rscript", "--vanilla", "-e", NATIVE, PIN]
    cli = [binary, "--non-interactive"]
    root = base / "producer"
    project(root)
    (root / "input").mkdir()
    (root / "VERSION").write_text("v1.2.3\n")
    (root / "miss.R").write_text('stop("unselected script executed")\n')
    for name in ("before", "fit", "after"):
        marker = f'cat("{name}\\n", file = "events", append = TRUE)\n'
        (root / f"{name}.R").write_text(marker + (FIT if name == "fit" else ""))

    for version, source, output in CASES:
        (root / "input/n.csv").write_text(source)
        (root / "events").unlink(missing_ok=True)
        command = native + ["build"] if producer == "projr" else cli + [
            "build", "--description", "fixture"]
        working_version = f"v{version}-1" if producer == "proj" else f"v{version}"
        runs[f"{producer}/build/{version}"] = run(root, command, env, {
            "events": "before\nfit\nafter\n", "VERSION": f"{working_version}\n",
            "input/n.csv": source, "results/result.csv": output,
        })

    # Both releases must remain accessible from the final producer state.
    folders = (".projr/manifests", ".projr/builds" if producer == "projr" else ".projr/attempts")
    recorded = history(root, folders)
    final_version = (root / "VERSION").read_bytes().decode("ascii")
    for reader in TOOLS:
        for version, source, output in CASES:
            receiver = base / f"receiver-{reader}-{version}"
            project(receiver)
            command = native + ["get", version] if reader == "projr" else cli + [
                "get", "local", "--remote", "arch", "--label", "raw-data,output",
                "--version", version, "--out", str(receiver / "download")]
            runs[f"{producer}/get/{reader}/{version}"] = run(receiver, command, env, {
                "download/raw-data/n.csv": source, "download/output/result.csv": output,
            })

            # Copy only checkout metadata. No input, output or cached payload can satisfy restore.
            checkout = base / f"restore-{reader}-{version}"
            project(checkout)
            shutil.copyfile(root / "VERSION", checkout / "VERSION")
            for folder in folders:
                shutil.copytree(root / folder, checkout / folder)
            command = native + ["restore", version] if reader == "projr" else cli + [
                "restore", "--label", "raw-data", "--destination", "local:arch",
                "--version", version]
            result = run(checkout, command, env, {
                "input/n.csv": source, "results/result.csv": None, "VERSION": final_version,
            })
            result["history_unchanged"] = history(checkout, folders) == recorded
            result["inputs"] = sorted(p.name for p in (checkout / "input").glob("*"))
            result["passed"] &= result["history_unchanged"] and result["inputs"] == ["n.csv"]
            runs[f"{producer}/restore/{reader}/{version}"] = result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--evidence", type=Path, required=True)
    args = parser.parse_args()
    binary = str(args.binary.resolve(strict=True))
    runs = {}
    with args.evidence.open("x") as file, tempfile.TemporaryDirectory(prefix="proj-archive-") as temp:
        try:
            for producer in TOOLS:
                compare(Path(temp).resolve() / producer, producer, binary, runs)
        finally:
            json.dump({"projr": PIN, "binary": binary, "runs": runs}, file, indent=2)
    failed = [name for name, run in runs.items() if not run["passed"]]
    if failed:
        raise SystemExit("Archive comparison failed in " + ", ".join(failed))


if __name__ == "__main__":
    main()
