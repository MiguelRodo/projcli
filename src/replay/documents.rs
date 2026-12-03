//! Standalone document layouts and renderer recovery for local replay.
use crate::{build, build_state::BuildState, path_safety, yml::ValidatedConfig};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use std::{collections::BTreeMap, fs};

/// Frozen native artifacts and their destinations for a standalone render.
pub(super) struct Documents {
    layouts: BTreeMap<Utf8PathBuf, build::DocumentOutputPaths>,
    final_docs: Utf8PathBuf,
    cached_docs: Utf8PathBuf,
}

impl Documents {
    /// Plan every selected document before a hook or cleanup can change its input.
    pub(super) fn plan(
        root: &Utf8Path,
        scripts: &[Utf8PathBuf],
        sources: &[Utf8PathBuf],
        config: &ValidatedConfig,
        dirs: &BTreeMap<String, Utf8PathBuf>,
        cache: Option<&str>,
        version: &str,
    ) -> Result<Option<Self>> {
        let documents: Vec<_> = scripts
            .iter()
            .filter(|file| crate::engines::is_document(file))
            .collect();
        if documents.is_empty() {
            return Ok(None);
        }
        let cache = cache.context("Document rendering requires an eligible cache directory")?;
        let (label, final_docs) = dirs
            .iter()
            .find(|(label, _)| label.eq_ignore_ascii_case("docs"))
            .context("Document rendering requires a declared docs directory")?;
        let cached_docs = dirs[cache].join("projr").join(version).join(label);
        let mut layouts = BTreeMap::new();
        let mut targets = Vec::new();
        for file in documents {
            if file.extension() == Some("qmd") {
                build::validate_quarto_input(root, file)?;
            }
            let dest = crate::script_selection::document_directory(root, file, final_docs, config)?;
            let layout = build::document_output_paths(file, &dest, root)?;
            for path in [&layout.target, &layout.assets]
                .into_iter()
                .chain(layout.intermediate.as_ref())
            {
                ensure!(
                    !dirs
                        .values()
                        .chain(sources)
                        .any(|p| path_safety::portable_paths_overlap(p, path)),
                    "Native document output overlaps an input or managed directory: {path}"
                );
            }
            for path in [
                &layout.target,
                &layout.assets,
                &layout.destination,
                &layout.destination_assets,
            ]
            .into_iter()
            .chain(layout.intermediate.as_ref())
            {
                ensure!(
                    !targets
                        .iter()
                        .any(|p: &Utf8PathBuf| path_safety::portable_paths_overlap(p, path)),
                    "Selected document outputs overlap: {path}"
                );
                targets.push(path.clone());
            }
            layouts.insert(file.clone(), layout);
        }
        Ok(Some(Self {
            layouts,
            final_docs: final_docs.clone(),
            cached_docs,
        }))
    }

    /// Preserve any tracked or pre-existing native products for the checkout.
    pub(super) fn preserve(&self) -> Result<BuildState> {
        let paths = self
            .layouts
            .values()
            .flat_map(|layout| {
                [&layout.target, &layout.assets]
                    .into_iter()
                    .chain(layout.intermediate.as_ref())
            })
            .map(|p| p.as_std_path().to_owned())
            .collect::<Vec<_>>();
        BuildState::capture(&[], &paths)
    }

    /// Recheck the frozen layout and remove stale native results at the renderer.
    pub(super) fn before_render(&self, root: &Utf8Path, file: &Utf8Path) -> Result<()> {
        let layout = self
            .layouts
            .get(file)
            .context("Document was not selected for replay")?;
        if file.extension() == Some("qmd") {
            build::validate_quarto_input(root, file)?;
            for name in ["_quarto.yml", "_quarto.yaml"] {
                ensure!(
                    !crate::yml::configuration_entry_exists(&root.join(name))?,
                    "Quarto project appeared during standalone replay"
                );
            }
        }
        let directory = layout
            .destination
            .parent()
            .context("Missing docs directory")?;
        ensure!(
            *layout == build::document_output_paths(file, directory, root)?,
            "Document layout changed during replay"
        );
        for path in [&layout.target, &layout.assets]
            .into_iter()
            .chain(layout.intermediate.as_ref())
        {
            build::remove_native_artifact(path)?;
        }
        Ok(())
    }

    /// Collect exactly the files selected by the production renderer layout.
    pub(super) fn collect(&self, root: &Utf8Path, config: &ValidatedConfig) -> Result<()> {
        let (_guard, stage) = crate::get::workspace()?;
        for layout in self.layouts.values() {
            let relative = layout
                .destination
                .parent()
                .context("Missing docs parent")?
                .strip_prefix(&self.final_docs)?;
            let directory = stage.join(relative);
            fs::create_dir_all(&directory)?;
            build::stage_frozen_document(&layout.target, &layout.assets, &directory)?;
        }
        crate::copy_dir_recursive(&stage, &self.cached_docs)?;
        crate::clear::clear_post(root, false, config, Some("never"), true)?;
        crate::copy_dir_recursive(&stage, &self.final_docs)?;
        Ok(())
    }
}
