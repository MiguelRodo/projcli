//! Newest-first production history in projr's Markdown files.
use crate::attempt::Attempt;
use crate::attempt_log::{Destinations, InventoryEvidence, PipelineEvidence};
use crate::build::BuildMode;
use anyhow::{Context, Result};
use camino::Utf8Path;
use serde_json::{Value, json};
use std::{fmt::Write as _, io::Write as _};

/// Prior contents of each production history, captured before hooks.
pub(crate) struct HistoryFiles {
    build: Option<String>,
    legacy: Option<String>,
    changes: Option<String>,
}

fn read(root: &Utf8Path, relative: &str) -> Result<Option<String>> {
    let path = root.join(relative);
    crate::path_safety::resolve_path(path.as_std_path(), true)?;
    crate::path_safety::validate_native_names(root, relative, false)?;
    if crate::yml::configuration_entry_exists(&path)? {
        Ok(Some(crate::fs_utils::read_managed_text(path)?))
    } else {
        Ok(None)
    }
}

/// Insert below the existing title and blank line, preserving the rest byte for byte.
/// Free-form files without a title retain their entire original body.
fn prepend(old: Option<&str>, title: &str, entry: &str) -> String {
    let original = old.unwrap_or_default();
    if original.starts_with("# ")
        && let Some((line, rest)) = original.split_once('\n')
    {
        let eol = if line.ends_with('\r') { "\r\n" } else { "\n" };
        let rest = rest.strip_prefix(eol).unwrap_or(rest);
        format!("{line}\n{eol}{}{eol}{eol}{rest}", entry.replace('\n', eol))
    } else {
        format!("# {title}\n\n{entry}\n\n{original}")
    }
}

fn install(root: &Utf8Path, name: &str, prior: Option<&str>, new: String) -> Result<()> {
    anyhow::ensure!(
        read(root, name)?.as_deref() == prior,
        "{name} changed during the build"
    );
    let path = root.join(name);
    if prior.is_some() {
        crate::fs_utils::replace_managed_file(&path, new)?;
    } else {
        let mut file =
            tempfile::NamedTempFile::new_in(path.parent().context("Missing history directory")?)?;
        file.write_all(new.as_bytes())?;
        file.persist_noclobber(path).map_err(|err| err.error)?;
    }
    Ok(())
}

// Only publish plain labels and relative locations. Configured titles can be arbitrary
// printable strings, including URLs, credential queries or absolute machine paths.
fn log_name(value: &str) -> bool {
    value.len() <= 1024
        && !value.starts_with(['/', '\\'])
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ' ' | '@'))
}

fn block(entry: &mut String, title: &str, fields: Value) -> Result<()> {
    // JSON syntax is valid YAML and escapes newlines even in user-selected names.
    write!(
        entry,
        "\n\n**{title}**\n\n```yaml\n{}\n```",
        serde_json::to_string_pretty(&fields)?
    )?;
    Ok(())
}

impl HistoryFiles {
    /// Load existing tracked histories, falling back to projr's older root BUILDLOG.
    pub(crate) fn read(root: &Utf8Path) -> Result<Self> {
        let build = read(root, ".projr/BUILDLOG.md")?;
        let legacy = if build.is_none() {
            read(root, "BUILDLOG.md")?
        } else {
            None
        };
        Ok(Self {
            build,
            legacy,
            changes: read(root, "CHANGELOG.md")?,
        })
    }

    /// Write the release history after inventory capture and before publication.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write(
        &self,
        root: &Utf8Path,
        mode: BuildMode,
        attempt: &Attempt,
        inventory: &InventoryEvidence,
        destinations: Option<&Destinations>,
        pipelines: &crate::pipeline::Plan,
        sources: &[crate::source::LabelOutcome],
        profiles: &str,
    ) -> Result<()> {
        let (level, bump) = match mode {
            BuildMode::ProdPatch => ("####", "Patch"),
            BuildMode::ProdMinor => ("###", "*Minor*"),
            BuildMode::ProdMajor => ("##", "**Major**"),
            BuildMode::Dev => anyhow::bail!("Development builds have no release history"),
        };
        let version = &inventory.release_outputs.csv_version;
        let started = attempt.started_at();
        let mut entry = format!(
            "{level} {version}: {started}\n\n- Attempt: {}\n- Input files: {}\n- Release output files: {}",
            attempt.id(),
            inventory.inputs.files,
            inventory.release_outputs.files
        );
        for profile in crate::profile::parse_active_profiles(profiles) {
            write!(entry, "\n- `projr` profile: {profile}")?;
        }
        let mut recorded = serde_json::Map::new();
        for target in destinations.into_iter().flat_map(|dest| &dest.targets) {
            let Some(destination) = target.tag.as_deref().or(target.path.as_deref()) else {
                continue;
            };
            let title = target.name.as_ref().unwrap_or(&target.title);
            if [destination, title, &target.title]
                .iter()
                .any(|value| !log_name(value))
            {
                continue;
            }
            let fields = recorded
                .entry(&target.provider)
                .or_insert_with(|| json!({}));
            fields[&target.title] = json!({
                "title": title, "destination": destination
            });
            if let Some(repository) = &target.repository {
                fields[&target.title]["repo"] = json!(repository);
            }
        }
        if !recorded.is_empty() {
            block(
                &mut entry,
                "Resolved archive destinations",
                Value::Object(recorded),
            )?;
        }
        if let Some(pipeline) = PipelineEvidence::from_plan(pipelines) {
            block(
                &mut entry,
                "Pipeline",
                json!({"name": pipeline.names, "omitted_names": pipeline.omitted_names, "scripts_placement": pipeline.scripts_placement, "hooks_placement": pipeline.hooks_placement}),
            )?;
        }
        let mut inputs = serde_json::Map::new();
        for source in sources {
            if let Some(version) = &source.version
                && log_name(&source.label)
                && source
                    .remote
                    .split_once(':')
                    .is_some_and(|(_, title)| log_name(title))
            {
                let mut fields = json!({
                    "remote": source.remote, "version": version, "status": source.status
                });
                if let Some(from) = source.from.as_deref().filter(|from| log_name(from)) {
                    fields["from"] = json!(from);
                }
                inputs.insert(source.label.clone(), fields);
            }
        }
        if !inputs.is_empty() {
            block(&mut entry, "Raw-input sources", Value::Object(inputs))?;
        }
        let build = prepend(
            self.build.as_deref().or(self.legacy.as_deref()),
            "BUILDLOG",
            &entry,
        );
        let change = format!("- {bump} ({version}): {started}");
        let changes = prepend(self.changes.as_deref(), "CHANGELOG", &change);
        install(root, ".projr/BUILDLOG.md", self.build.as_deref(), build)?;
        install(root, "CHANGELOG.md", self.changes.as_deref(), changes)
    }
}
