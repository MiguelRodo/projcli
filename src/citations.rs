//! Production version updates to the project's selected, existing citation files.
use crate::{run_environment::RunEnvironment, yml::CiteConfig};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use std::fs;

struct Edit {
    path: Utf8PathBuf,
    original: String,
    updated: String,
}

/// A preflighted set of source-preserving citation updates.
#[derive(Default)]
pub(crate) struct Citations(Vec<Edit>);

impl Citations {
    /// Existing guarded paths selected by the production citation settings.
    pub(crate) fn selected_paths(
        root: &Utf8Path,
        config: Option<&CiteConfig>,
    ) -> Result<Vec<(&'static str, Utf8PathBuf)>> {
        let enabled = match config {
            None | Some(CiteConfig::All(false)) => return Ok(Vec::new()),
            Some(CiteConfig::All(true)) => [true; 3],
            Some(CiteConfig::Files(files)) => [
                files.cff.unwrap_or(false),
                files.codemeta.unwrap_or(false),
                files.inst_citation.unwrap_or(false),
            ],
        };
        let mut files = Vec::new();
        for (name, enabled) in ["CITATION.cff", "codemeta.json", "inst/CITATION"]
            .into_iter()
            .zip(enabled)
        {
            if !enabled {
                continue;
            }
            let path = root.join(name);
            crate::path_safety::validate_native_names(root, name, false)?;
            crate::path_safety::resolve_path(path.as_std_path(), true)?;
            if !crate::yml::configuration_entry_exists(&path)? {
                continue;
            }
            files.push((name, path));
        }
        Ok(files)
    }

    /// Parse selected files before hooks. Unselected files and missing files need no runner.
    pub(crate) fn prepare(
        root: &Utf8Path,
        config: Option<&CiteConfig>,
        version: &str,
        env: &RunEnvironment,
    ) -> Result<Self> {
        let mut files = Vec::new();
        for (name, path) in Self::selected_paths(root, config)? {
            let original = crate::fs_utils::read_managed_text(&path)?;
            let updated = match name {
                "CITATION.cff" => cff(&original, version),
                "codemeta.json" => codemeta(&original, version),
                _ => r_citation(&original, version, env),
            }
            .with_context(|| format!("Cannot update {name}"))?;
            files.push(Edit {
                path,
                original,
                updated,
            });
        }
        Ok(Self(files))
    }

    /// Files protected from output or source replacement and included in local recovery.
    pub(crate) fn paths(&self) -> impl Iterator<Item = &Utf8PathBuf> {
        self.0.iter().map(|file| &file.path)
    }

    /// Revalidate all files before writing. A substituted hard link retains its outside bytes.
    pub(crate) fn apply(&self) -> Result<()> {
        for file in &self.0 {
            ensure!(
                crate::fs_utils::read_managed_text(&file.path)? == file.original,
                "Citation file changed after preflight: {}",
                file.path
            );
        }
        for file in &self.0 {
            if file.updated != file.original {
                crate::fs_utils::replace_managed_file(&file.path, &file.updated)?;
            }
        }
        Ok(())
    }
}

// Find the authored scalar without serializing the document. Accept a candidate only
// if parsing the whole result proves that exactly the intended field changed. This
// preserves comments, nested dependency versions, field order and line endings.
fn replace_field<T: PartialEq>(
    source: &str,
    old: &str,
    new: &str,
    expected: &T,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<String> {
    if old == new {
        return Ok(source.to_owned());
    }
    ensure!(!old.is_empty(), "Expected a nonempty citation version");
    for (at, _) in source.match_indices(old) {
        let mut candidate = source.to_owned();
        candidate.replace_range(at..at + old.len(), new);
        if parse(&candidate).as_ref() == Some(expected) {
            return Ok(candidate);
        }
    }
    anyhow::bail!(
        "Cannot update the citation value while preserving authored fields and formatting"
    )
}

fn cff(source: &str, version: &str) -> Result<String> {
    use serde_yaml::Value;
    let mut data: Value = serde_yaml::from_str(source)?;
    ensure!(data.is_mapping(), "Expected a CFF mapping");
    let old = data
        .get("version")
        .map(|v| v.as_str().context("Expected a CFF version string"))
        .transpose()?
        .map(str::to_owned);
    let mut text = source.to_owned();
    data["version"] = Value::String(version.to_owned());
    let parse = |s: &str| serde_yaml::from_str::<Value>(s).ok();
    if let Some(old) = &old {
        text = replace_field(&text, old, version, &data, parse)?;
    } else {
        let newline = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        // Retain a YAML preamble and insert the field inside an explicit document.
        let bom = source.len() - source.trim_start_matches('\u{feff}').len();
        let mut insert = bom;
        for line in source[bom..].split_inclusive('\n') {
            let content = line.trim();
            if content.is_empty() || content.starts_with('#') || line.starts_with('%') {
                insert += line.len();
                continue;
            }
            if let Some(rest) = line.strip_prefix("---")
                && (rest.trim().is_empty()
                    || rest.starts_with(char::is_whitespace) && rest.trim_start().starts_with('#'))
            {
                insert += line.len();
            }
            break;
        }
        text.insert_str(insert, &format!("version: {version}{newline}"));
        ensure!(
            parse(&text).as_ref() == Some(&data),
            "Cannot insert the release version into this CFF layout"
        );
    }
    let preferred = &data["preferred-citation"];
    if preferred.get("title") == data.get("title")
        && matches!(preferred["type"].as_str(), Some("software" | "manual"))
    {
        if let Some(previous) = preferred["version"].as_str().map(str::to_owned) {
            data["preferred-citation"]["version"] = version.into();
            text = replace_field(&text, &previous, version, &data, parse)?;
        }
        if let Some(previous) = old.map(|v| format!("R package version {v}"))
            && data["preferred-citation"]["notes"].as_str() == Some(&previous)
        {
            let note = format!("R package version {version}");
            data["preferred-citation"]["notes"] = note.clone().into();
            text = replace_field(&text, &previous, &note, &data, parse)?;
        }
    }
    Ok(text)
}

fn codemeta(source: &str, version: &str) -> Result<String> {
    use serde_json::Value;
    let mut data: Value = serde_json::from_str(source)?;
    let object = data
        .as_object_mut()
        .context("Expected a CodeMeta project object")?;
    let empty = object.is_empty();
    let old = object.insert("version".into(), version.into());
    let encoded = serde_json::to_string(version)?;
    let parse = |s: &str| serde_json::from_str::<Value>(s).ok();
    let mut text = source.to_owned();
    if let Some(old) = old {
        let previous = old.as_str().context("Expected a CodeMeta version string")?;
        text = replace_field(
            &text,
            &serde_json::to_string(previous)?,
            &encoded,
            &data,
            parse,
        )?;
        // codemetar emits the package's own citation separately from dependency
        // and article citations. Update its conventional literal note only.
        let note = format!("R package version {previous}");
        let new_note = format!("R package version {version}");
        let matching: Vec<usize> = data["citation"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, item)| {
                item["@type"] == "SoftwareSourceCode"
                    && item["name"].is_string()
                    && item["name"] == data["name"]
                    && item["description"].as_str() == Some(&note)
            })
            .map(|(i, _)| i)
            .collect();
        for i in matching {
            data["citation"][i]["description"] = new_note.clone().into();
            text = replace_field(
                &text,
                &serde_json::to_string(&note)?,
                &serde_json::to_string(&new_note)?,
                &data,
                parse,
            )?;
        }
    } else {
        let start = source.find('{').context("Missing CodeMeta root")? + 1;
        text.insert_str(
            start,
            &format!("\"version\": {encoded}{}", if empty { "" } else { "," }),
        );
        ensure!(
            parse(&text).as_ref() == Some(&data),
            "Cannot insert the project version in CodeMeta"
        );
    }
    Ok(text)
}

fn r_citation(source: &str, version: &str, env: &RunEnvironment) -> Result<String> {
    let temporary = tempfile::tempdir()?;
    fs::write(temporary.path().join("CITATION"), source)?;
    let status = env
        .command("Rscript")
        .args(["--vanilla", "-e", R_UPDATE, version])
        .current_dir(temporary.path())
        .status()
        .context("Cannot launch Rscript to parse inst/CITATION")?;
    ensure!(status.success(), "Cannot prepare inst/CITATION");
    fs::read_to_string(temporary.path().join("updated"))
        .context("Rscript did not confirm citation preparation")
}

const R_UPDATE: &str = r#"
source <- rawToChar(readBin("CITATION", "raw", file.info("CITATION")$size))
version <- commandArgs(TRUE)[1L]
read_code <- function(text) parse(text = gsub("\r\n", "\n", text, fixed = TRUE), keep.source = FALSE)
code <- tryCatch(read_code(source), error = function(e) stop("Invalid inst/CITATION syntax", call. = FALSE))
entry_call <- function(x) {
    if (!is.call(x)) return(FALSE)
    head <- x[[1L]]
    identical(head, quote(bibentry)) || identical(head, quote(utils::bibentry)) ||
        identical(head, quote(citEntry)) || identical(head, quote(utils::citEntry))
}
entries <- which(vapply(as.list(code), entry_call, logical(1)))
if (length(entries) == 1L) {
    i <- entries[[1L]]
    entry <- code[[i]]
    bib <- identical(entry[[1L]], quote(bibentry)) || identical(entry[[1L]], quote(utils::bibentry))
    fun <- if (bib) utils::bibentry else utils::citEntry
    matched <- match.call(fun, entry)
    kind <- matched[[if (bib) "bibtype" else "entry"]]
    if (is.character(kind) && length(kind) == 1L && tolower(kind) %in% c("manual", "software")) {
        for (field in c("version", "note")) {
            old <- code[[i]][[field]]
            if (!is.character(old) || length(old) != 1L || !nzchar(old)) next
            if (field == "note" && !grepl("^R package version [0-9]+([.][0-9]+)+$", old)) next
            new <- if (field == "note") paste("R package version", version) else version
            if (identical(new, old)) next
            expected <- code
            expected[[i]][[field]] <- new
            matches <- gregexpr(old, source, fixed = TRUE)[[1L]]
            for (at in matches[matches > 0]) {
                candidate <- paste0(substr(source, 1, at - 1), new, substring(source, at + nchar(old)))
                parsed <- tryCatch(read_code(candidate), error = function(e) NULL)
                if (identical(parsed, expected)) {
                    code <- expected
                    source <- candidate
                    break
                }
            }
            if (!identical(code, expected)) stop("Cannot preserve authored inst/CITATION expression")
        }
    }
}
writeBin(charToRaw(source), "updated")
"#;
