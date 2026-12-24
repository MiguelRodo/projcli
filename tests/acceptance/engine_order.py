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
    retained = root / ".projr/v1.1.0/output/copied-site/_quarto.yml"
    retained.parent.mkdir(parents=True)
    retained.write_text("project: {type: website}\n")
    script(root, "z.R")
    script(root, "_helper.R")
    document(root, "index.qmd", "Home")
    run(root)
    assert order(root) == ["index", "z"], order(root)
    assert retained.read_text() == "project: {type: website}\n"
    evidence["automatic_project_then_scripts"] = {"order": order(root), "retained_stage_excluded": True}

# The automatic project render alone counts as analysis even with no root scripts.
with tempfile.TemporaryDirectory(prefix="proj-engine-render-only-") as temporary:
    root = Path(temporary)
    setup(root, "  clear-output: post\n")
    config = root / "_projr.yml"
    config.write_text(config.read_text().replace("directories:\n", "directories:\n  output: {path: results}\n"))
    (root / "_quarto.yml").write_text("project:\n  type: default\n")
    document(root, "index.qmd", "Home")
    (root / "results").mkdir()
    old = root / "results" / "previous.csv"
    old.write_text("earlier release")
    run(root)
    assert order(root) == ["index"], order(root)
    assert (root / "docs" / "index.html").is_file()
    assert not old.exists()
    evidence["automatic_project_only"] = {"order": order(root), "post_clear": True}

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

# Effective chapters come from both the root and included YAML. Render once per
# selection and check the actual navigable book, source bytes, and surviving files.
for selected in ("['!nested/rejected.qmd', '!skip.R']", "[appendix.qmd, index.qmd, chapter.qmd, references.qmd]"):
    with tempfile.TemporaryDirectory(prefix="proj-engine-book-") as temporary:
        root = Path(temporary)
        setup(root, f"  scripts: {selected}\n")
        (root / "nested").mkdir()
        main = (b"# original bytes\r\nproject: {type: book}\r\nbook:\r\n  title: Grouped book\r\n"
                b"  chapters: [index.qmd, {part: First group, chapters: [chapter.qmd, nested/rejected.qmd]}, references.qmd]\r\n"
                b"metadata-files: [part.yml]\r\n")
        metadata = "part.yml"
        if not selected.startswith("['!"):
            metadata = "_quarto-print.yml"
            main = main.replace(b"metadata-files: [part.yml]\r\n", b"")
            (root / "_projr.yml").write_text("profile: {quarto: [print]}\n" + (root / "_projr.yml").read_text())
        include = b"# included bytes\nbook:\n  appendices: [appendix.qmd]\n  references: references.qmd\n"
        (root / "_quarto.yml").write_bytes(main)
        (root / metadata).write_bytes(include)
        for filename in ("index.qmd", "chapter.qmd", "nested/rejected.qmd", "references.qmd", "appendix.qmd"):
            (root / filename).write_text("# " + Path(filename).stem.capitalize() + "\n\nBody\n")
        script(root, "last.R")
        script(root, "skip.R")
        run(root, "--patch")
        assert (root / "_quarto.yml").read_bytes() == main
        assert (root / metadata).read_bytes() == include
        html = (root / "docs/index.html").read_text()
        assert all(label in html for label in ("First group", "Appendices", "references.html", "appendix.html"))
        assert "rejected.html" not in html
        assert sorted(p.name for p in (root / "docs").rglob("*.html")) == ["appendix.html", "chapter.html", "index.html", "references.html"]
        if selected.startswith("['!"):
            assert order(root) == ["last"], order(root)
            record, = (json.loads(path.read_text()) for path in (root / ".projr/attempts").glob("*.json"))
            sources = record["startup_provenance"]["selected_sources"]
            assert {item["name"] for item in sources} == {"last.R", "index.qmd", "chapter.qmd", "references.qmd", "appendix.qmd"}
            assert all(item["status"] == "observed" for item in sources)
        else:
            assert not (root / "log/order.txt").exists()
        evidence["book_selection_" + ("exclusions" if selected.startswith("['!") else "explicit")] = {
            "inputs": ["index", "chapter", "references", "appendix"], "group": "First group", "sources_restored": True}


def failed(root):
    result = subprocess.run([binary, "--non-interactive", "--project", str(root), "build", "--patch"],
                            cwd=root, env=env, capture_output=True, text=True)
    assert result.returncode != 0, result.stdout
    return result.stderr


with tempfile.TemporaryDirectory(prefix="proj-engine-book-index-") as temporary:
    root = Path(temporary)
    setup(root, "  scripts: ['!index.qmd']\n")
    main = b"project: {type: book}\nbook: {title: Book, chapters: [index.qmd, other.qmd]}\n"
    (root / "_quarto.yml").write_bytes(main)
    for name in ("index", "other"):
        document(root, f"{name}.qmd", name)
    script(root, "last.R")
    assert "index" in failed(root)
    assert not (root / "log/order.txt").exists()
    assert (root / "_quarto.yml").read_bytes() == main
    # If no documents survive, the remaining top-level script still runs.
    (root / "_projr.yml").write_text((root / "_projr.yml").read_text().replace("!index.qmd", "!*.qmd"))
    run(root, "--patch")
    assert order(root) == ["last"]
    evidence["book_index_and_empty"] = {"index_required": True, "scripts_only": order(root)}


with tempfile.TemporaryDirectory(prefix="proj-engine-book-part-") as temporary:
    root = Path(temporary)
    setup(root, "  scripts: ['!part.qmd']\n")
    main = b"project: {type: book}\nbook: {title: Book, chapters: [index.qmd, {part: part.qmd, chapters: [chapters/selected.qmd]}]}\n"
    (root / "_quarto.yml").write_bytes(main)
    (root / "chapters").mkdir()
    for name in ("index", "part", "chapters/selected"):
        (root / (name + ".qmd")).write_text("# Book chapter\n")
    assert "Cannot preserve a book group" in failed(root)
    assert (root / "_quarto.yml").read_bytes() == main
    # The selected nested chapter is managed before any hook, including in preview.
    selected = root / "chapters/selected.qmd"
    original = selected.read_bytes()
    (root / "_projr.yml").write_text((root / "_projr.yml").read_text().replace("'!part.qmd'", "'!unused.qmd'") +
                                    "dev:\n  hooks:\n    pre: [change.py]\n")
    (root / "change.py").write_text("from pathlib import Path\nPath('chapters/selected.qmd').write_bytes(b'changed')\n"
                                    "Path('log/hook-ran').touch()\nraise SystemExit(1)\n")
    result = subprocess.run([binary, "--non-interactive", "--project", str(root), "build-dev"],
                            cwd=root, env=env, capture_output=True, text=True)
    assert result.returncode and (root / "log/hook-ran").exists(), result.stderr
    assert selected.read_bytes() == original
    assert (root / "_quarto.yml").read_bytes() == main
    evidence["file_backed_part"] = {"group_preserved_on_error": True, "preview_recovered_nested_input": True}


with tempfile.TemporaryDirectory(prefix="proj-engine-external-") as temporary:
    outer = Path(temporary)
    root = outer / "project"
    root.mkdir()
    setup(root, "  scripts: [start.R, index.qmd]\n")
    main = b"project: {type: default}\nmetadata-files: [../external.yml]\n"
    external = b"project: {render: [unselected.qmd]}\n"
    (root / "_quarto.yml").write_bytes(main)
    (outer / "external.yml").write_bytes(external)
    for name in ("index", "unselected"):
        document(root, f"{name}.qmd", name)
    script(root, "start.R")
    # A captured restriction must account for the read-only include, even if
    # its extra document is the only rule that would require changing it.
    outer.chmod(0o555)
    try:
        error = failed(root)
    finally:
        outer.chmod(0o755)
    assert "Effective Quarto inputs" in error, error
    assert not (root / "log/order.txt").exists()
    assert (outer / "external.yml").read_bytes() == external
    assert (root / "_quarto.yml").read_bytes() == main
    evidence["external_config"] = {"leading_script_started": False, "external_bytes_preserved": True}


with tempfile.TemporaryDirectory(prefix="proj-engine-include-change-") as temporary:
    root = Path(temporary)
    setup(root, "  scripts: [change.py, index.qmd]\n")
    main = b"project: {type: default}\nmetadata-files: [part.yml]\n"
    include = b"project: {render: [index.qmd, rejected.qmd]}\n"
    (root / "_quarto.yml").write_bytes(main)
    (root / "part.yml").write_bytes(include)
    (root / "change.py").write_text("from pathlib import Path\nPath('part.yml').write_text('title: Changed\\n')\n")
    for name in ("index", "rejected"):
        document(root, f"{name}.qmd", name)
    error = failed(root)
    assert f"Quarto inherited metadata changed after embedding preparation: {root.resolve() / 'part.yml'}" in error, error
    assert not (root / "log/order.txt").exists()
    assert (root / "part.yml").read_bytes() == include
    assert (root / "_quarto.yml").read_bytes() == main
    evidence["changed_include"] = {"render_started": False, "original_sources_restored": True}

Path(args.evidence).write_text(json.dumps(evidence, indent=2) + "\n")
print("PASS last-document project order, standalone R Markdown, automatic scripts after project, profile.quarto, args_engine and guarded native book selections")
