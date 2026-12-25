"""Compare CLI plans and previews with stored native_steps.py results from projr 0.27.0."""
import json
from pathlib import Path
import tempfile

import native_steps

PIN = "c9c7fc6db7f6a831da50b653c23a32eddb8c9994"
# Native plans and successful traces were identical on first, repeat and retry.
RECORDED = {
    "inherit": "devpre before fit after devpost",
    "empty": "devpre devpost",
    "explicit": "devpre pre fit devpost post",
    "repeat_script": "devpre before before devpost",
    "repeat_pipeline": "devpre pre fit before devpost post",
    "discovery": "devpre after before fit devpost",
    "exclude": "devpre after before fit devpost",
}
FAILURE = {"exit": 1, "trace": ["devpre"], "deliberate": True}


def snapshot(root):
    entries = {}
    for path in root.rglob("*"):
        info = path.lstat()
        entries[path] = (info.st_mode, info.st_mtime_ns, path.read_bytes() if path.is_file() else None)
    return entries


def compare(binary: Path) -> None:
    if PIN != native_steps.PIN or RECORDED.keys() != native_steps.CASES.keys():
        raise SystemExit("Stored projr pin or case set differs from native_steps")
    print(f"Comparing CLI plans and previews with stored projr traces at {PIN}", flush=True)
    cli = [str(binary), "--non-interactive"]
    mismatches = []
    with tempfile.TemporaryDirectory() as directory:
        for case, order in RECORDED.items():
            steps, plan = native_steps.CASES[case]
            if plan != order:
                raise SystemExit(f"{case} differs from the recorded native plan")
            root = Path(directory) / case
            native_steps.setup(root, case, steps)
            success = {"exit": 0, "trace": order.split(), "deliberate": False}
            attempts = ["first", "repeat"]
            if case == "explicit":
                attempts.extend(["failure", "retry"])
            for attempt in attempts:
                if attempt == "failure":
                    (root / "fail").touch()
                elif attempt == "retry":
                    (root / "fail").unlink()
                expected = FAILURE if attempt == "failure" else success
                name = f"{case}/{attempt}"
                before = snapshot(root)
                query = native_steps.invoke(root, cli + ["build-plan", "--dev"])
                if before != snapshot(root):
                    raise SystemExit(f"{name} build-plan changed the project")
                if query.returncode:
                    raise SystemExit(f"{name} build-plan failed: {query.stderr!r}")
                report = json.loads(query.stdout)
                files = report["hooks"]["pre"] + report["steps"] + report["hooks"]["post"]
                actual = native_steps.run(root, cli + ["build-dev"])
                passed = (files == [f"{step}.R" for step in order.split()]
                          and report["mode"] == "dev" and report["blocked"] == []
                          and report["tools"] == ["Rscript"] and actual == expected)
                print(name, "plan", files, "tools", report["tools"], "blocked", report["blocked"],
                      "preview", actual, "PASS" if passed else "FAIL", flush=True)
                if not passed:
                    mismatches.append(name)
    if mismatches:
        raise SystemExit("Stored plan or trace mismatch in " + ", ".join(mismatches))
    print("All 16 CLI plans and previews matched stored projr outcomes.")
