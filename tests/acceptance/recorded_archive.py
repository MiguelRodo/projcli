"""Exercise CLI builds and reads, including a synthetic archive with recorded projr CSVs."""
import hashlib
import os
from pathlib import Path
import tempfile
from unittest.mock import patch

import native_archive_steps as fixture

# Recorded projr 0.27.0 rows, with line breaks represented by " | ".
CSV = """
output files-e8754325ec7f4ccacad67f048d918f55e3ba1dc89ba2bc3bf0ce981c41922bf3.csv "fn","hash" | "result.csv","blake3:a16072b1b0f8588ee724b9d9fef7771759b1a884dedd56b869049e07fee3559b"
output files-fc523b946219547f0545f96bf55b2285f64d9fcaed3ccce83ca69c9ec3a9e0cc.csv "fn","hash" | "result.csv","blake3:116cdf094d3eec38f8bf6b9d59dc7ba7742945f77d9a4aedcba65d3e2173c250"
output versions.csv "label","version","directory_version","snapshot" | "output","v1.2.4","v1.2.4","e8754325ec7f4ccacad67f048d918f55e3ba1dc89ba2bc3bf0ce981c41922bf3" | "output","v1.2.5","v1.2.5","fc523b946219547f0545f96bf55b2285f64d9fcaed3ccce83ca69c9ec3a9e0cc"
raw-data files-7ed2675a385a214151e7d2635f07f3d54ee66d6c105609fe307d18b61773c981.csv "fn","hash" | "n.csv","blake3:0b76b5f3b7fde3f31082c26f3c7a432dc392a717fc49400afd3738c4c27d5152"
raw-data files-ace6f91c1cb4518619455c320066bf604eb9204be73a244abe093b8ddc43fcc5.csv "fn","hash" | "n.csv","blake3:74029cd652aced29ef684a73aa08627e545b0ce5a69cb0b77960cca0a2f9e2d5"
raw-data versions.csv "label","version","directory_version","snapshot" | "raw-data","v1.2.4","v1.2.4","7ed2675a385a214151e7d2635f07f3d54ee66d6c105609fe307d18b61773c981" | "raw-data","v1.2.5","v1.2.5","ace6f91c1cb4518619455c320066bf604eb9204be73a244abe093b8ddc43fcc5"
"""


def tagged_reads(base, binary, runs):
    archive = base / "archive"
    manifests = archive / "manifests"
    manifests.mkdir(parents=True)
    (manifests / "FORMAT").write_bytes(b"1\n")
    (archive / "VERSION").write_bytes(b"Project: v1.2.5\nraw-data: v1.2.5\noutput: v1.2.5\n")
    for line in CSV.strip().splitlines():
        label, filename, rows = line.split(" ", 2)
        payload = (rows.replace(" | ", "\n") + "\n").encode("ascii")
        if filename != "versions.csv" and filename != f"files-{hashlib.sha256(payload).hexdigest()}.csv":
            raise SystemExit(f"Recorded snapshot filename mismatch for {label}/{filename}")
        (manifests / label).mkdir(exist_ok=True)
        (manifests / label / filename).write_bytes(payload)
        print("Recorded projr CSV", label, filename, flush=True)

    for version, source, output in fixture.CASES:
        for label, filename, value in (("raw-data", "n.csv", source), ("output", "result.csv", output)):
            folder = archive / label / f"v{version}"
            folder.mkdir(parents=True)
            (folder / filename).write_bytes(value.encode("ascii"))

    for version, source, output in fixture.CASES:
        receiver = base / f"receiver-{version}"
        fixture.project(receiver)
        env = dict(PATH=os.environ["PATH"], HOME=str(receiver), GIT_CONFIG_NOSYSTEM="1")
        command = [binary, "--non-interactive", "get", "local", "--remote", "arch",
                   "--label", "raw-data,output", "--version", version, "--out", "download"]
        runs[f"synthetic-blake3/get/proj/{version}"] = fixture.run(receiver, command, env, {
            "download/raw-data/n.csv": source, "download/output/result.csv": output,
        })


def compare_archive(binary: Path) -> None:
    print("CLI builds and reads with recorded projr CSVs in a separate synthetic archive", flush=True)
    runs = {}
    with tempfile.TemporaryDirectory() as temp:
        base = Path(temp).resolve()
        with patch.object(fixture, "TOOLS", ("proj",)):
            fixture.compare(base / "cli", "proj", str(binary), runs)
        tagged_reads(base / "synthetic", str(binary), runs)
    for name, result in runs.items():
        print(name, "exit", result["exit"], "actual", result["actual"],
              "expected", result["expected"], "passed", result["passed"], flush=True)
    if len(runs) != 6 or not all(result["passed"] for result in runs.values()):
        raise SystemExit("CLI archive verification failed")
