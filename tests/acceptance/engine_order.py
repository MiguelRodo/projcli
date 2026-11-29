"""Real Quarto/R engine order (projr 0.9 R/engines.R) and profile.quarto.

A Quarto project renders at its last selected document; a selected .Rmd renders
standalone with R Markdown; an automatic project build runs top-level R scripts
after the project; profile.quarto reaches Quarto without redirecting output.
"""
import argparse, json, os, subprocess, tempfile
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("binary")
parser.add_argument("--evidence", required=True)
args = parser.parse_args()
binary = str(Path(args.binary).resolve())
env = {k: v for k, v in os.environ.items()
       if not k.startswith(("GIT_", "GH_", "GITHUB_", "PROJR_"))
       and k not in ("PROJ_PROJECT_ROOT", "PROJ_RUN_CONTEXT", "QUARTO_PROFILE")}
FENCE = chr(96) * 3
MARK = 'cat("{0}\\n", file = file.path(Sys.getenv("PROJ_PROJECT_ROOT"), "log", "order.txt"), append = TRUE)\n'


def run(root, *extra):
    result = subprocess.run([binary, "--non-interactive", "--project", str(root), "build", *extra],
                            cwd=root, env=env, capture_output=True, text=True)
    assert result.returncode == 0, result.stderr[-5000:] + result.stdout[-1000:]


def setup(root, config):
    (root / "log").mkdir()
    (root / "VERSION").write_text("v1.2.3-4\n")
    (root / "_projr.yml").write_text(
        "directories:\n  cache: {path: _tmp}\n  docs: {path: docs, ignore: []}\nbuild:\n  git: false\n" + config)


def script(root, name):
    (root / name).write_text(MARK.format(Path(name).stem))


def document(root, name, title, header=""):
    (root / name).write_text(f"---\ntitle: {title}\n{header}---\n\n{FENCE}{{r}}\n{MARK.format(Path(name).stem)}{FENCE}\n")


def order(root):
    return (root / "log" / "order.txt").read_text().split()


evidence = {}
with tempfile.TemporaryDirectory(prefix="proj-engine-order-") as temporary:
    root = Path(temporary)
    setup(root, "  scripts: [a.R, index.qmd, b.R, about.qmd, appendix.Rmd, c.R]\n")
    quarto = "project:\n  type: default\n"
    (root / "_quarto.yml").write_text(quarto)
    for name in ("a.R", "b.R", "c.R"):
        script(root, name)
    document(root, "index.qmd", "Home")
    document(root, "about.qmd", "About")
    document(root, "appendix.Rmd", "Appendix", "output: html_document\n")
    run(root)
    assert order(root) == ["a", "b", "index", "about", "appendix", "c"], order(root)
    for name in ("index.html", "about.html", "appendix.html"):
        assert (root / "docs" / name).is_file(), name
    assert "Appendix" in (root / "docs/appendix.html").read_text()
    assert (root / "_quarto.yml").read_text() == quarto
    assert not (root / "appendix.html").exists()
    evidence["explicit_project_last_document"] = {"order": order(root), "standalone_rmd": True}

with tempfile.TemporaryDirectory(prefix="proj-engine-auto-") as temporary:
    root = Path(temporary)
    setup(root, "")
    (root / "_quarto.yml").write_text("project:\n  type: default\n")
    script(root, "z.R")
    script(root, "_helper.R")
    document(root, "index.qmd", "Home")
    run(root)
    assert order(root) == ["index", "z"], order(root)
    evidence["automatic_project_then_scripts"] = {"order": order(root)}

with tempfile.TemporaryDirectory(prefix="proj-engine-profile-") as temporary:
    root = Path(temporary)
    setup(root, "  scripts: [index.qmd]\n")
    (root / "_projr.yml").write_text("profile:\n  quarto: [print]\n" + (root / "_projr.yml").read_text())
    (root / "_quarto.yml").write_text("project:\n  type: default\n")
    (root / "_quarto-print.yml").write_text("project:\n  output-dir: print-site\ntitle: Printed edition\n")
    (root / "index.qmd").write_text("Body\n")
    run(root)
    html = (root / "docs/index.html").read_text()
    assert "Printed edition" in html, "profile.quarto did not reach Quarto"
    assert not (root / "print-site").exists(), "a Quarto profile redirected project output"
    evidence["profile_quarto"] = {"profile_metadata_applied": True, "output_redirected": False}

with tempfile.TemporaryDirectory(prefix="proj-engine-args-") as temporary:
    root = Path(temporary)
    setup(root, "  scripts: [index.qmd, appendix.Rmd]\n")
    (root / "_quarto.yml").write_text("project:\n  type: default\n")
    mark = MARK.replace('"{0}\\n"', 'paste0(params$who, "\\n")')
    (root / "index.qmd").write_text(f"---\ntitle: Home\nparams:\n  who: default\n---\n\n{FENCE}{{r}}\n{mark}{FENCE}\n")
    (root / "appendix.Rmd").write_text(f"---\ntitle: Appendix\noutput: html_document\nparams:\n  who: default\n---\n\n{FENCE}{{r}}\n{mark}{FENCE}\n")
    run(root, "--args-engine", json.dumps({"quarto_project": {"quiet": True, "execute_params": {"who": "on"}},
                                           "rmd": {"quiet": True, "params": {"who": "no"}}}))
    # YAML 1.1 words stay strings for both renderers.
    assert order(root) == ["on", "no"], order(root)
    evidence["args_engine_params"] = {"order": order(root)}

Path(args.evidence).write_text(json.dumps(evidence, indent=2) + "\n")
print("PASS last-document project order, standalone R Markdown, automatic scripts after project, profile.quarto, args_engine")
