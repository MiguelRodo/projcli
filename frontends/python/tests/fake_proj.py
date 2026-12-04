"""A fake proj CLI for unit tests: records argv/environment, replies in protocol 1.

FAKE_RECORD (an explicit env extra) names a JSON-lines file for observations;
FAKE_MODE selects malformed or failing behaviour.
"""

import json
import os
import sys
import time

COMMANDS = [
    "capabilities",
    "init plan",
    "init readme",
    "init license",
    "init renv",
    "history",
    "restore",
    "publish retry",
    "source",
    "restore-repo",
    "get local",
    "get github",
    "path get",
    "version get",
    "version set",
    "yml get",
    "yml parameter",
    "init",
    "build",
    "build-dev",
]


def reply(result=None, error=None, version="0.4.0-preview.6", status=0):
    envelope = {
        "protocol_version": 1,
        "cli_version": version,
        "ok": error is None,
        "result": result,
        "error": error,
    }
    sys.stdout.write(json.dumps(envelope) + "\n")
    sys.stdout.flush()
    sys.exit(status)


def main():
    args = sys.argv[1:]
    mode = os.environ.get("FAKE_MODE", "")
    sys.stderr.write("secret-canary fake diagnostic on stderr\n")
    if args == ["--machine", "--non-interactive", "capabilities"]:
        if mode == "protocol2":
            sys.stdout.write(
                json.dumps(
                    {
                        "protocol_version": 2,
                        "cli_version": "9.0.0",
                        "ok": True,
                        "result": {},
                        "error": None,
                    }
                )
            )
            sys.exit(0)
        if mode == "capability2":
            reply({"capability_version": 2, "non_interactive": True, "machine_commands": COMMANDS})
        commands = os.environ.get("FAKE_COMMANDS")
        commands = commands.split(";") if commands else COMMANDS
        reply({"capability_version": 1, "non_interactive": True, "machine_commands": commands})
    record = os.environ.get("FAKE_RECORD")
    if record:
        with open(record, "a", encoding="utf-8") as handle:
            handle.write(json.dumps({"argv": args, "env": dict(os.environ)}) + "\n")
    if mode == "garbage":
        sys.stdout.write("secret-canary not JSON")
        sys.exit(0)
    if mode == "sleep":
        import subprocess

        grandchild = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
        with open(os.environ["FAKE_PID"], "w") as handle:
            handle.write(str(grandchild.pid))
        time.sleep(60)
    if mode == "linger":
        import subprocess

        # A stray background process, then a normal successful reply.
        grandchild = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(60)"], stderr=subprocess.DEVNULL
        )
        with open(os.environ["FAKE_PID"], "w") as handle:
            handle.write(str(grandchild.pid))
        reply({"completed": True})
    if mode == "crash":
        sys.exit(3)
    if mode == "help":
        reply({"capability_version": 1, "non_interactive": True, "machine_commands": COMMANDS})
    if mode.startswith("fail:"):
        reply(error={"code": mode[5:], "message": "secret-canary raw"}, status=1)
    if mode == "version_change":
        reply({"completed": True}, version="0.4.0-preview.7")
    if mode == "status_mismatch":
        reply({"completed": True}, status=3)
    position = 2
    if "--project" in args[:4]:
        position = 4
    command = args[position]
    if command in ("path", "version", "yml", "init", "get", "publish") and len(args) > position + 1:
        subcommand = args[position + 1]
        if not subcommand.startswith("-"):
            command += " " + subcommand
    if command == "path get":
        tail = args[args.index("--") + 1 :] if "--" in args else []
        reply({"path": "/root/" + "/".join(tail)})
    if command == "version get":
        reply({"version": {"major": 1}, "text": "1.2.3"})
    if command == "yml get":
        reply({"configuration": {"build": {"git": False}}})
    if command == "yml parameter":
        reply({"value": {"seed": 42}})
    if command == "init plan":
        fields = ["git_available", "git_repository", "remote"]
        fields += ["readme_md", "readme_rmd", "description", "citation"]
        reply({"initialization": {name: False for name in fields}})
    if command == "history":
        reply({"history": {"entries": []}})
    if command == "publish retry":
        reply({"published": "v1.2.3"})
    if command in ("restore", "source", "restore-repo", "get local", "get github"):
        key = {"restore-repo": "restore_repo", "get local": "get", "get github": "get"}
        reply({key.get(command, command): {"labels": ["raw-data"]}})
    reply({"completed": True})


main()
