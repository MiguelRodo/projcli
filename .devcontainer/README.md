# Development and renderer diagnostics

`.devcontainer/devcontainer.json` pins the published `v1.1.0` image by its
immutable registry digest. The configuration uses digest-only spelling for
Dev Containers CLI 0.87.0 metadata parser compatibility:

```text
ghcr.io/miguelrodo/devcontainers-projcli@sha256:d1d2ac07c8ff60cd1e84f28d10b9557f091ff28940af41b6aae6e61f523b5af1
```

The [image definition](https://github.com/MiguelRodo/devcontainers/tree/5f5da0df4a78220d904cdabd6a4a13b4e1af42df/.devcontainer)
uses the repository's established Bioconductor 3.23 base and non-root `rstudio`
user. It supplies stable Rust, C/C++ build tools, Python 3/venv, knitr/rmarkdown,
Quarto with bundled Pandoc/TinyTeX, and qpdf/Poppler for actual image/PDF inspection.
The standard Rust feature's extra container permissions are avoided.

## Verified remote environment

The [normal prebuild publication](https://github.com/MiguelRodo/devcontainers/actions/runs/49085617719)
built source `5f5da0df4a78220d904cdabd6a4a13b4e1af42df`, injected version `v1.1.0`
and pushed the digest above. The [registry-image verification](https://github.com/MiguelRodo/devcontainers/actions/runs/49086203666)
selected that immutable image without adding features, then passed the complete
smoke and fresh nonempty `PASS.txt` witness. Artifacts retain commands, named
versions, relocated HTML/PDF and extracted PDF image pixels.

The smoke reads sibling CSV data with Rust/Python/R and renders R Markdown plus
Quarto to embedded HTML/PDF. It checks exact embedded PNG bytes, PDF structure,
CSV-derived text and decoded PDF image pixels after relocating reports and
hiding the entire source tree. TeX package auto-install is disabled during renders.
This validates installed tools on Linux x86-64; it does not establish projcli path
behavior, R/IDE/projr parity or production readiness.

Read the recorded tool versions in the registry-image verification artifacts.
Use the digest above for repeat runs. A rebuild can resolve a newer Rust or TeX
toolchain. To roll back, restore the previous digest across the configuration
and ordinary CI jobs, then run the metadata check again. The explicitly selected
Weisberger comparison stays on the original v1.0.0 image.

## Usage and maintenance boundaries

No project build or dependency installation runs on container creation. No
Docker socket, host home, extra capabilities, privileged mode or authentication
state is configured. Codex installation and login are the user's later step.
The metadata check covers CLI 0.87.0. Verify local editor attachment separately.
While local memory is constrained, keep Docker builds, Rust compilation,
dependency-heavy checks and R/Quarto/PDF renders in remote Actions.

Image updates use the existing prebuild workflow on the long-lived `projcli`
branch, with monthly Dependabot maintenance configured in devcontainers `main`.
The pinned publisher's JSONC comment stripper requires JSON-escaped slashes in
the CRAN URL; they decode to the identical mirror. This limitation and the
serialization-only fix are documented in [devcontainers PR15](https://github.com/MiguelRodo/devcontainers/pull/15).
No alternative publisher, credentials or visibility changes were introduced.

SATVILab/projr remains read-only. No copy, patch or installation of it is part of
this image. Unmerged diagnostic source
`488adaf727668bdd6c3f46c544e3801ce92de24b` informed the narrow image checks without
being merged wholesale. Later comparisons must use unchanged pinned remote source
and record differences in `docs/compatibility.qmd`.
