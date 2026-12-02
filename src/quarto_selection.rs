//! Restrict Quarto projects using the effective native book and input inventory.
use crate::embedding;
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use serde_yaml::Value;
use std::collections::HashSet;

/// Config files observed by native inspection, with any planned internal edits.
struct ConfigFile {
    path: Utf8PathBuf,
    original: String,
    prepared: Option<String>,
}

/// Exact native inputs expected after applying a restricted project selection.
pub(crate) struct Selection {
    files: Vec<ConfigFile>,
    expected: Vec<Utf8PathBuf>,
    book: Option<serde_yaml::Mapping>,
    overlays: Vec<(Utf8PathBuf, Option<Vec<u8>>)>,
}

fn relative(root: &Utf8Path, path: &Utf8Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)?
        .iter()
        .collect::<Vec<_>>()
        .join("/"))
}

fn documents(
    value: Value,
    selected: &HashSet<String>,
    native: &HashSet<String>,
) -> Result<Vec<Value>> {
    match value {
        Value::Sequence(items) => {
            let mut kept = Vec::new();
            for item in items {
                kept.extend(documents(item, selected, native)?);
            }
            Ok(kept)
        }
        Value::String(ref text) => Ok(selected
            .contains(text.trim_start_matches("./"))
            .then_some(value)
            .into_iter()
            .collect()),
        Value::Mapping(mut map) => {
            if let Some(chapters) = map.remove("chapters") {
                let kept = documents(chapters, selected, native)?;
                let part = map
                    .get("part")
                    .and_then(Value::as_str)
                    .map(|p| p.trim_start_matches("./"));
                if kept.is_empty() {
                    return Ok(part
                        .filter(|p| selected.contains(*p))
                        .map(|p| Value::String(p.to_owned()))
                        .into_iter()
                        .collect());
                }
                ensure!(
                    !part.is_some_and(|p| native.contains(p) && !selected.contains(p)),
                    "Cannot preserve a book group with surviving chapters when its part document is excluded"
                );

                map.insert("chapters".into(), Value::Sequence(kept));
                return Ok(vec![Value::Mapping(map)]);
            }
            let path = map
                .get("href")
                .and_then(Value::as_str)
                .context("Unsupported Quarto book chapter entry")?;
            Ok(selected
                .contains(path.trim_start_matches("./"))
                .then(|| Value::Mapping(map))
                .into_iter()
                .collect())
        }
        _ => anyhow::bail!("Unsupported Quarto book chapter metadata"),
    }
}

impl Selection {
    /// Prepare restrictions from native metadata before any hook or source rewrite.
    /// External metadata is read-only. Files are rechecked before applying and launching.
    pub(crate) fn capture(
        root: &Utf8Path,
        info: &serde_json::Value,
        selected: &[Utf8PathBuf],
    ) -> Result<Self> {
        let book = info
            .pointer("/config/project/type")
            .and_then(|t| t.as_str())
            .context("Quarto inspection must identify the project type")?
            == "book";
        let inputs = embedding::project_paths(root, info, "input")?;
        let chosen = selected
            .iter()
            .map(|p| relative(root, p))
            .collect::<Result<Vec<_>>>()?;
        let chosen_set = chosen.iter().cloned().collect::<HashSet<_>>();
        let native = inputs
            .iter()
            .map(|p| relative(root, p))
            .collect::<Result<HashSet<_>>>()?;
        let expected = if book {
            ensure!(
                chosen_set.is_subset(&native),
                "Explicit book selection includes a document outside the native book"
            );
            ensure!(
                chosen
                    .iter()
                    .any(|p| p.starts_with("index.") && !p.contains('/')),
                "Quarto book selection must retain its root index"
            );
            inputs
                .into_iter()
                .filter(|p| selected.contains(p))
                .collect()
        } else {
            selected.to_vec()
        };
        let mut fields = serde_yaml::Mapping::new();
        if book {
            for key in ["chapters", "appendices", "references"] {
                if let Some(value) = info["config"]["book"].get(key) {
                    let value = serde_yaml::to_value(value)?;
                    let is_list = value.is_sequence();
                    let mut kept = documents(value, &chosen_set, &native)?;
                    if !kept.is_empty() {
                        fields.insert(
                            key.into(),
                            if key == "references" && !is_list {
                                kept.remove(0)
                            } else {
                                Value::Sequence(kept)
                            },
                        );
                    }
                }
            }
        }
        let main = root.join("_quarto.yml");
        let configs = embedding::project_paths(root, info, "config")?;
        ensure!(
            configs.contains(&main),
            "Quarto inspection did not identify the captured project config"
        );
        let mut files = Vec::new();
        for path in configs {
            ensure!(
                !path.components().any(|part| [".git", ".projr"]
                    .iter()
                    .any(|name| part.as_str().eq_ignore_ascii_case(name))),
                "Quarto selection cannot use project or Git control metadata: {path}"
            );
            let original = crate::fs_utils::read_managed_text(&path)?;
            let mut yaml: Value = serde_yaml::from_str(&original)?;
            if path == main {
                ensure!(
                    yaml.is_mapping()
                        && ["project", "book"]
                            .iter()
                            .all(|key| yaml.get(key).is_none_or(|v| v.is_null() || v.is_mapping())),
                    "Expected Quarto project and book mappings in the project configuration"
                );
            }
            let before = yaml.clone();
            if path == main {
                yaml["project"]["render"] = serde_yaml::to_value(&chosen)?;
                for (key, value) in &fields {
                    yaml["book"][key.clone()] = value.clone();
                }
            }
            if path.starts_with(root) {
                if path != main
                    && let Some(project) = yaml.get_mut("project").and_then(Value::as_mapping_mut)
                {
                    project.remove("render");
                }
                if book && let Some(section) = yaml.get_mut("book").and_then(Value::as_mapping_mut)
                {
                    for key in ["chapters", "appendices", "references"] {
                        if path != main || !fields.contains_key(key) {
                            section.remove(key);
                        }
                    }
                }
            }
            let prepared = (yaml != before)
                .then(|| serde_yaml::to_string(&yaml))
                .transpose()?;
            files.push(ConfigFile {
                path,
                original,
                prepared,
            });
        }
        // Native inspect may omit the local overlay from files.config.
        let mut overlays = Vec::new();
        for name in ["_quarto.yml.local", "_quarto.yaml.local"] {
            let path = root.join(name);
            if !files.iter().any(|f| f.path == path) {
                overlays.push((path.clone(), embedding::metadata_bytes(&path)?));
            }
        }
        Ok(Self {
            files,
            expected,
            book: book.then_some(fields),
            overlays,
        })
    }

    /// Rewrites strictly local to this selection, for the caller's managed recovery.
    pub(crate) fn originals(&self, root: &Utf8Path) -> impl Iterator<Item = (&Utf8Path, &str)> {
        self.files
            .iter()
            .filter(move |f| f.path.starts_with(root))
            .map(|f| (f.path.as_path(), f.original.as_str()))
    }

    /// Rendering inputs which cannot overlap managed outputs, including external dependencies.
    pub(crate) fn dependencies(&self) -> impl Iterator<Item = &Utf8PathBuf> {
        self.files
            .iter()
            .map(|f| &f.path)
            .chain(self.overlays.iter().map(|(path, _)| path))
    }

    fn check_overlays(&self) -> Result<()> {
        for (path, original) in &self.overlays {
            ensure!(
                embedding::metadata_bytes(path)? == *original,
                "Quarto configuration changed since selection: {path}"
            );
        }
        Ok(())
    }

    /// Check every source before installing a planned edit.
    pub(crate) fn apply(&self) -> Result<()> {
        self.check_overlays()?;
        for file in &self.files {
            ensure!(
                crate::fs_utils::read_managed_text(&file.path)? == file.original,
                "Quarto configuration changed since selection: {}",
                file.path
            );
        }
        for file in &self.files {
            if let Some(text) = &file.prepared {
                crate::fs_utils::replace_managed_file(&file.path, text)?;
            }
        }
        Ok(())
    }

    /// Confirm that native inspection still selects just the requested inputs, including book order.
    pub(crate) fn verify(&self, root: &Utf8Path, info: &serde_json::Value) -> Result<()> {
        self.check_overlays()?;
        for file in self
            .files
            .iter()
            .filter(|f| f.path != root.join("_quarto.yml"))
        {
            ensure!(
                crate::fs_utils::read_managed_text(&file.path)?
                    == file.prepared.as_ref().unwrap_or(&file.original).as_str(),
                "Effective Quarto configuration changed: {}",
                file.path
            );
        }
        if let Some(book) = &self.book {
            for key in ["chapters", "appendices", "references"] {
                let actual = info["config"]["book"]
                    .get(key)
                    .map(serde_yaml::to_value)
                    .transpose()?;
                ensure!(
                    actual.as_ref() == book.get(key),
                    "Effective Quarto book {key} do not match the selected chapter structure"
                );
            }
        }
        let actual = embedding::project_paths(root, info, "input")?;
        let mut expected = self.expected.clone();
        let mut actual_sorted = actual.clone();
        if self.book.is_none() {
            actual_sorted.sort();
            expected.sort();
        }
        ensure!(
            actual_sorted == expected,
            "Effective Quarto inputs do not match the selected project documents"
        );
        let configs = embedding::project_paths(root, info, "config")?;
        ensure!(
            configs.iter().eq(self.files.iter().map(|f| &f.path)),
            "Effective Quarto configuration changed since selection"
        );
        Ok(())
    }
}
