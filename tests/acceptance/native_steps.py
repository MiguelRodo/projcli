"""Compare development builds in pinned projr and proj using identical inputs."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

PIN = "c9c7fc6db7f6a831da50b653c23a32eddb8c9994"
NATIVE = r"""
library(projr)
pkg <- packageDescription("projr")
stopifnot(identical(pkg$Version, "0.27.0"),
          identical(pkg$RemoteSha, commandArgs(TRUE)[[1]]))
plan <- projr_build_plan("dev", project = getwd())
stopifnot(!length(plan$hooks[["post-output"]]))
files <- c(plan$hooks$pre, unlist(lapply(plan$steps, "[[", "engines")), plan$hooks$post)
writeLines(tools::file_path_sans_ext(basename(files)), "plan.txt")
stopifnot(isTRUE(projr_build_dev(project = getwd())))
"""

# dev.steps override and expected order including both hook phases.
EXPLICIT = "[{pipeline: analysis}]"
CASES = {
    "inherit": (None, "devpre before fit after devpost"),
    "empty": ("[]", "devpre devpost"),
    "explicit": (EXPLICIT, "devpre pre fit devpost post"),
    "repeat_script": ("[before.R, before.R]", "devpre before before devpost"),
    "repeat_pipeline": ("[{pipeline: analysis}, before.R, {pipeline: analysis}]",
                        "devpre pre fit before devpost post"),
    "discovery": (None, "devpre after before fit devpost"),
    "exclude": ("['!miss.R']", "devpre after before fit devpost"),
}


def setup(root, case, steps):
    root.mkdir()
    config = """directories: {output: {path: _output}, cache: {path: cache}}
pipelines:
  analysis: {steps: [fit.R], hooks: {pre: [pre.R], post: [post.R]}}
build:
  git: false
  hooks: {pre: [begin.R], post: [end.R]}
"""
    if case != "discovery":
        config += "  steps: [before.R, {pipeline: analysis}, after.R]\n"
        (root / "miss.R").write_text('stop("unselected script executed")\n')
    config += "dev:\n  hooks: {pre: [devpre.R], post: [devpost.R]}\n"
    if steps is not None:
        config += f"  steps: {steps}\n"
    (root / "_projr.yml").write_text(config)
    (root / "VERSION").write_text("v1.2.3\n")
    for name in "before fit after pre post begin end devpre devpost".split():
        script = f'cat("{name}\\n", file = "events", append = TRUE)\n'
        if name == "devpre":
            script += 'if (file.exists("fail")) stop("deliberate failure")\n'
        (root / f"{name}.R").write_text(script)


def invoke(root, command):
    env = {key: os.environ[key] for key in ("PATH", "SystemRoot") if key in os.environ}
    env.update(HOME=str(root), R_USER=str(root), GIT_CONFIG_NOSYSTEM="1",
               OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1")
    return subprocess.run(command, cwd=root, env=env, capture_output=True,
                          stdin=subprocess.DEVNULL, timeout=60)


def run(root, command):
    # Preview recovery restores pre-existing root files after execution.
    events = root / "events"
    events.unlink(missing_ok=True)
    result = invoke(root, command)
    trace = events.read_text().split() if events.exists() else []
    return {"exit": result.returncode, "trace": trace,
            "deliberate": b"deliberate failure" in result.stderr}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--evidence", type=Path, required=True)
    args = parser.parse_args()
    cli = [str(args.binary.resolve(strict=True)), "--non-interactive", "build-dev"]
    native = ["Rscript", "--vanilla", "-e", NATIVE, PIN]
    runs = {}
    with tempfile.TemporaryDirectory(prefix="proj-steps-") as temp:
        for case, (steps, order) in CASES.items():
            left, right = (Path(temp) / f"{case}-{tool}" for tool in ("projr", "proj"))
            setup(left, case, steps)
            shutil.copytree(left, right)
            attempts = ["first", "repeat"]
            if case == "explicit":
                attempts.extend(["failure", "retry"])
            for attempt in attempts:
                fail = attempt == "failure"
                for root in (left, right):
                    if fail:
                        (root / "fail").touch()
                    elif attempt == "retry":
                        (root / "fail").unlink()
                plan = left / "plan.txt"
                plan.unlink(missing_ok=True)
                reference = run(left, native)
                selected = plan.read_text().split() if plan.exists() else []
                candidate = run(right, cli)
                expected = ["devpre"] if fail else order.split()
                passed = selected == order.split() and all(
                    result["trace"] == expected and result["deliberate"] == fail
                    and (result["exit"] > 0 if fail else result["exit"] == 0)
                    for result in (reference, candidate))
                runs[f"{case}/{attempt}"] = dict(plan=selected, projr=reference,
                                                proj=candidate, passed=passed)
    with args.evidence.open("x") as file:
        json.dump({"projr": PIN, "runs": runs}, file, indent=2)
    failed = [name for name, run in runs.items() if not run["passed"]]
    if failed:
        raise SystemExit("Development step mismatch in " + ", ".join(failed))


if __name__ == "__main__":
    main()
