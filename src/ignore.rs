use anyhow::Context;
use std::env;

use crate::yml::{IgnoreConfig, ValidatedConfig};
use std::fs;

/// Filter selection for ignore targeting.
///
/// Controls whether manual ignores apply to all tracking surfaces or only specific ones.
#[derive(Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum IgnoreType {
    /// Target both tracking surfaces.
    All,
    /// Target `.gitignore` only.
    Git,
    /// Target `.Rbuildignore` only.
    Rbuild,
}

impl Default for IgnoreType {
    fn default() -> Self {
        IgnoreType::All
    }
}

/// Synchronizes ignore rules dynamically across `.gitignore` and `.Rbuildignore`.
///
/// Modifies the ignore files in place within the demarcated regions defined by
/// projr's `# Start of projr section` / `# End of projr section` markers. It
/// resolves the specific rules outlined in the `ValidatedConfig`. A file
/// without that block first receives projr's editable starter defaults (such
/// as `_projr-local.yml`) outside the block.
///
/// # Errors
///
/// Rejects generated rules containing CR, LF or NUL before updating either file.
/// Returns an error if an ignore file cannot be created, written to, or if
/// the target physical directory doesn't have required permission layers.
///
/// ```rust
///
/// use std::collections::HashMap;
/// use tempfile::TempDir;
/// use proj::yml::{ValidatedConfig, ResolvedDir, IgnoreConfig};
/// use proj::ignore::update_ignores_for;
///
/// let temp = TempDir::new().unwrap();
/// let canonical_root = temp.path().canonicalize().unwrap();
/// let root = camino::Utf8Path::from_path(&canonical_root).unwrap();
///
/// use proj::yml::{ResolvedGitConfig, RestrictionsConfig, GlobalConfig};
/// let mut dirs = HashMap::new();
/// dirs.insert("raw".to_string(), ResolvedDir {
///     safe: None, hash: None,
///     path: root.join("_raw"),
///     ignore: IgnoreConfig::Single("all".to_string())
/// });
///
/// let validated = ValidatedConfig {
///     remotes: Default::default(),
///     dest: vec![],
///     config: GlobalConfig::default(),
///     settings: Default::default(),
///     directories: dirs,
///     git: ResolvedGitConfig { commit: false, push: false, tag: false },
///     restrictions: RestrictionsConfig::default(),
///     clear_output: None,
///     output_run: None,
///     old_dev_remove: None,
///     parameters: Default::default()
/// };
/// update_ignores_for(&root, &validated).unwrap();
///
/// assert!(root.join(".gitignore").exists());
/// ```
/// The supplied project root must use its resolved identity; controlled writes
/// reject symlinks in the root or metadata path rather than following them.
pub fn update_ignores_for(
    project_root: &camino::Utf8Path,
    validated: &ValidatedConfig,
) -> anyhow::Result<()> {
    update_ignores_for_generated(project_root, validated, &[], &[])
}

pub(crate) fn update_ignores_for_generated(
    project_root: &camino::Utf8Path,
    validated: &ValidatedConfig,
    generated: &[std::path::PathBuf],
    destinations: &[camino::Utf8PathBuf],
) -> anyhow::Result<()> {
    let mut git_dirs = Vec::new();
    let mut rbuild_dirs = Vec::new();

    // Local archive destinations inside the project are ignored by both surfaces
    // (projr `.ignore_auto_dest_local`, no remote `ignore` field).
    let destinations = destinations.iter().map(|path| {
        (
            path.clone(),
            IgnoreConfig::Single("all".to_owned()),
            String::new(),
        )
    });
    let directories = validated
        .directories
        .iter()
        .map(|(label, dir)| (dir.path.clone(), dir.ignore.clone(), label.clone()));
    for (path, ignore, label) in directories.chain(destinations) {
        let label = &label;
        crate::yml::validate_ignore(&ignore)?;
        // Collect ignores based on the ignore config
        let (should_git, should_rbuild) = match &ignore {
            IgnoreConfig::Unspecified if label.eq_ignore_ascii_case("output-r-data") => {
                (false, false)
            }
            IgnoreConfig::Unspecified => {
                let scripts = crate::script_selection::is_scripts(label);
                let path = validated.get_path(project_root, label)?;
                let package_source = path
                    .strip_prefix(project_root)
                    .ok()
                    .and_then(|path| path.components().next())
                    .is_some_and(|part| {
                        ["R", "man", "inst", "src", "data", "tests", "vignettes"]
                            .iter()
                            .any(|name| part.as_str().eq_ignore_ascii_case(name))
                    });
                (!scripts, !(scripts && package_source))
            }
            IgnoreConfig::Single(s) => {
                let s = s.to_lowercase();
                (s == "all" || s == "git", s == "all" || s == "rbuild")
            }
            IgnoreConfig::Multiple(vec) => {
                let lower_vec: Vec<String> = vec.iter().map(|s| s.to_lowercase()).collect();
                (
                    lower_vec.contains(&"all".to_string())
                        || lower_vec.contains(&"git".to_string()),
                    lower_vec.contains(&"all".to_string())
                        || lower_vec.contains(&"rbuild".to_string()),
                )
            }
        };

        if should_git || should_rbuild {
            let path_str_opt = if path.is_absolute() {
                // Only process if it is within the project root
                if let Ok(rel_path) = path.strip_prefix(project_root) {
                    Some(rel_path.as_str().to_string())
                } else {
                    None
                }
            } else {
                Some(path.as_str().to_string())
            };

            if let Some(path_str) = path_str_opt {
                validate_directory(camino::Utf8Path::new(&path_str))?;
                let path_str = if cfg!(windows) {
                    path_str.replace('\\', "/")
                } else {
                    path_str
                };
                if should_git {
                    let literal = git_literal(&path_str);
                    let git_pattern = format!("{}/**", literal.trim_end_matches('/'));
                    git_dirs.push(git_pattern);
                }
                if should_rbuild {
                    let rbuild_pattern =
                        format!("^{}/$", regex::escape(path_str.trim_end_matches('/')));
                    rbuild_dirs.push(rbuild_pattern);
                    let rbuild_pattern_2 =
                        format!("^{}$", regex::escape(path_str.trim_end_matches('/')));
                    rbuild_dirs.push(rbuild_pattern_2);
                }
            }
        }
    }

    // Automatic metadata ignores share the same conditional Rbuild policy.
    let mut git_ignores = Vec::new();
    let mut rbuild_ignores = Vec::new();
    if project_root.join("_environment.local").exists() {
        git_ignores.push("/_environment.local".to_owned());
        rbuild_ignores.push(r"^_environment\.local$".to_owned());
    }
    // projr's project-state rules (`R/ignore-auto.R:125-132`).
    git_ignores.extend(
        [
            "/.projr/manifests/.versions.lock",
            "/.projr/logs/**",
            "/.projr/source/**",
            "/.projr/dev/",
            // projr 0.16.0 keeps push-first receipts out of Git.
            "/.projr/pending-publications/",
        ]
        .map(str::to_owned),
    );
    // These are ordinary Git basename rules, including in existing managed blocks.
    const CREDENTIAL_FILES: [&str; 4] = [".Renviron", ".env", ".env.local", ".httr-oauth"];
    git_ignores.extend(CREDENTIAL_FILES.map(str::to_owned));
    // Local configuration files, matched by profile (`R/ignore-auto.R:134-142`).
    for file in crate::profile::config_files(project_root)? {
        if crate::profile::config_file_profile(&file) == "local" {
            git_ignores.push(file);
        }
    }
    // projr's Quarto directory rules (`R/ignore-auto.R:59-80`).
    for directory in [".quarto", "index_files"] {
        if project_root.join(directory).is_dir() {
            git_ignores.push(format!("{directory}/**"));
        }
    }
    if project_root.join("DESCRIPTION").exists() {
        // Only dots in these four basenames need escaping in projr's glob2rx output.
        rbuild_ignores
            .extend(CREDENTIAL_FILES.map(|name| format!("^{}$", name.replace('.', r"\."))));
        // projr's conditional R-build rules (`R/ignore-auto.R:59-160`).
        for directory in [
            "_extensions",
            "index_files",
            ".quarto",
            ".devcontainer",
            ".github",
            ".vscode",
        ] {
            if project_root.join(directory).is_dir() {
                let escaped = regex::escape(directory);
                rbuild_ignores.extend([format!("^{escaped}/"), format!("^{escaped}$")]);
            }
        }
        let entries = fs::read_dir(project_root).map_err(|error| {
            anyhow::anyhow!("Cannot list {project_root} for ignore rules: {error}")
        })?;
        for entry in entries {
            let name = entry?.file_name();
            let Some(name) = name.to_str() else { continue };
            let lower = name.to_ascii_lowercase();
            if name.ends_with(".code-workspace")
                || name == "_environment"
                || name == "_environment.required"
                || name.starts_with("_environment-")
                || lower.ends_with(".qmd")
                || lower.ends_with(".rmd")
            {
                rbuild_ignores.push(format!("^{}$", regex::escape(name)));
            }
        }
        rbuild_ignores.extend(
            [
                r"^\.git$",
                r"^\.projr$",
                r"^_projr$",
                r"^_projr(-[^/]+)?\.yml$",
                r"^VERSION$",
                r"^manifest\.csv$",
                r"^CITATION\.cff$",
                r"^_quarto\.ya?ml$",
                r"^_bookdown\.ya?ml$",
                r"^README\.Rmd$",
                r"^README_files$",
                r"^.*\.Rproj$",
                r"^\.Rproj\.user$",
            ]
            .into_iter()
            .map(str::to_owned),
        );
    }
    // Frozen native outputs only: never all HTML/assets or final docs.
    for (label, directory) in &validated.directories {
        if !crate::script_selection::is_scripts(label) {
            continue;
        }
        let auto_git = match &directory.ignore {
            IgnoreConfig::Unspecified => true,
            IgnoreConfig::Single(value) => ["all", "git"]
                .iter()
                .any(|allowed| value.eq_ignore_ascii_case(allowed)),
            IgnoreConfig::Multiple(values) => values.iter().any(|value| {
                ["all", "git"]
                    .iter()
                    .any(|allowed| value.eq_ignore_ascii_case(allowed))
            }),
        };
        if !auto_git {
            continue;
        }
        let source = validated.get_path(project_root, label)?;
        for path in generated {
            let path = camino::Utf8Path::from_path(path)
                .ok_or_else(|| anyhow::anyhow!("Generated path must be UTF-8"))?;
            if path.starts_with(&source) {
                let relative = path.strip_prefix(project_root)?;
                let value = if cfg!(windows) {
                    relative.as_str().replace('\\', "/")
                } else {
                    relative.to_string()
                };
                let escaped = git_literal(&value);
                git_ignores.push(format!("/{escaped}"));
            }
        }
    }
    let mut targets = vec![(
        project_root.join(".gitignore"),
        git_dirs,
        git_ignores,
        GIT_STARTER,
    )];
    let rbuildignore_path = project_root.join(".Rbuildignore");
    if project_root.join("DESCRIPTION").exists() || rbuildignore_path.exists() {
        targets.push((
            rbuildignore_path,
            rbuild_dirs,
            rbuild_ignores,
            RBUILD_STARTER,
        ));
    }
    // Validate both sets before changing either file.
    for (_, directories, others, _) in &targets {
        for rule in directories.iter().chain(others) {
            validate_rule(rule)?;
        }
    }
    for (path, directories, others, starter) in targets {
        update_ignore_file(&path, directories, others, starter)?;
    }

    Ok(())
}

fn git_literal(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if matches!(character, '\\' | '#' | '!' | '*' | '?' | '[' | ']') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// Keep a relative directory name on one line in both managed ignore files.
pub(crate) fn validate_directory(relative: &camino::Utf8Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        !relative.as_str().contains(['\r', '\n', '\0']),
        "Invalid line break or NUL in ignore directory"
    );
    Ok(())
}

// Only walk the components of a selected, recognised projr template. Never
// follow a link, expand a user glob or descend into an archive's contents.
fn inherited_directories(
    root: &camino::Utf8Path,
    template: &str,
) -> anyhow::Result<Vec<camino::Utf8PathBuf>> {
    let mut parents = vec![root.to_owned()];
    for part in template.split('/') {
        let matcher = crate::template::archive_pattern(part)
            .map(|(pattern, _)| regex::Regex::new(&pattern))
            .transpose()?;
        let mut children = Vec::new();
        for parent in parents {
            if let Some(matcher) = &matcher {
                for entry in fs::read_dir(&parent)? {
                    let entry = entry?;
                    if let Some(name) = entry.file_name().to_str()
                        && matcher.is_match(name)
                        && entry.file_type()?.is_dir()
                    {
                        children.push(parent.join(name));
                    }
                }
            } else {
                let child = parent.join(part);
                match fs::symlink_metadata(&child) {
                    Ok(metadata) if metadata.is_dir() => children.push(child),
                    Ok(_) => (),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        parents = children;
    }
    Ok(parents)
}

/// Keep concrete managed directory rules and narrow exact projr template
/// rules to existing directories. Never copy wildcards from the ignore file.
pub(crate) fn prior_archives(
    root: &camino::Utf8Path,
    templates: &[String],
) -> anyhow::Result<Vec<camino::Utf8PathBuf>> {
    let path = root.join(".gitignore");
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    let text = crate::fs_utils::read_managed_text(&path)?;
    let lines: Vec<_> = text.lines().map(str::to_owned).collect();
    let Some((start, end)) = managed_block(&lines, &path)? else {
        return Ok(Vec::new());
    };
    let rules = &lines[start + 1..end];
    let mut paths = Vec::new();
    let mut patterns = Vec::new();
    for template in templates {
        if let Some((pattern, git)) = crate::template::archive_pattern(template) {
            if rules.contains(&git) {
                paths.extend(inherited_directories(root, template)?);
            }
            patterns.push(pattern);
        }
    }
    let patterns = regex::RegexSet::new(patterns)?;
    for line in rules {
        let Some(rule) = line.strip_suffix("/**") else {
            continue;
        };
        let mut literal = String::new();
        let mut chars = rule.chars();
        while let Some(c) = chars.next() {
            literal.push(if c == '\\' {
                chars.next().unwrap_or(c)
            } else {
                c
            });
        }
        if patterns.is_match(&literal) && git_literal(&literal) == rule {
            paths.push(root.join(literal));
        }
    }
    Ok(paths)
}

/// Start line written for a new managed block, byte-identical to projr's.
const START_MARKER: &str =
    "# Start of projr section: do not edit by hand (update with projr_ignore_auto())";
/// End line of the managed block, byte-identical to projr's.
const END_MARKER: &str = "# End of projr section";

/// Hide retained internal scratch in ordinary Git status even after restoring a previous root .gitignore.
pub(crate) fn mark_internal_stage(
    root: &camino::Utf8Path,
    stage: &camino::Utf8Path,
) -> anyhow::Result<()> {
    use std::io::Write;
    if stage.parent() != Some(root.join(".projr").as_path()) {
        return Ok(());
    }
    crate::path_safety::resolve_path(stage.as_std_path(), true)?;
    if !stage.try_exists()? {
        return Ok(());
    }
    let path = stage.join(".gitignore");
    crate::path_safety::resolve_path(path.as_std_path(), true)?;
    if path.try_exists()? {
        anyhow::ensure!(
            crate::fs_utils::read_managed_bounded(&path, 2)? == b"*\n",
            "Internal staging .gitignore was modified: {path}"
        );
    } else {
        let mut file = tempfile::NamedTempFile::new_in(stage)?;
        file.write_all(b"*\n")?;
        file.persist_noclobber(&path).map_err(|error| error.error)?;
    }
    Ok(())
}

/// Editable `.gitignore` defaults projr seeds once, outside the managed block.
const GIT_STARTER: &[&str] = &[
    ".vdoc.*",
    ".DS_Store",
    "Thumbs.db",
    ".Rproj.user",
    ".Rhistory",
    ".RData",
    ".Ruserdata",
    "_projr-local.yml",
    "_environment.local",
];

/// Editable `.Rbuildignore` defaults projr seeds once, outside the managed block.
const RBUILD_STARTER: &[&str] = &[
    r"(^|/)\.vdoc\.",
    r"(^|/)(\.DS_Store|Thumbs\.db)$",
    r"^.*\.Rproj$",
    r"^\.Rproj\.user$",
    r"^_projr-local\.yml$",
];

/// Matches projr's `^# Start of projr section(:.*)?[[:blank:]]*$`.
fn is_start_marker(line: &str) -> bool {
    line.strip_prefix("# Start of projr section")
        .is_some_and(|rest| rest.starts_with(':') || rest.trim_matches([' ', '\t']).is_empty())
}

/// Matches projr's `^# End of projr section[[:blank:]]*$`.
fn is_end_marker(line: &str) -> bool {
    line.strip_prefix("# End of projr section")
        .is_some_and(|rest| rest.trim_matches([' ', '\t']).is_empty())
}

/// Locates the single managed block, rejecting repeated, unpaired or reversed
/// markers instead of guessing.
fn managed_block(
    lines: &[&str],
    path: &camino::Utf8Path,
) -> anyhow::Result<Option<(usize, usize)>> {
    let find = |matches: fn(&str) -> bool| -> Vec<usize> {
        let marked = lines.iter().enumerate().filter(|(_, line)| matches(line));
        marked.map(|(index, _)| index).collect()
    };
    match (
        find(is_start_marker).as_slice(),
        find(is_end_marker).as_slice(),
    ) {
        ([], []) => Ok(None),
        ([start], [end]) if start < end => Ok(Some((*start, *end))),
        ([_], [_]) => anyhow::bail!("Reversed managed ignore markers in {path}"),
        _ => anyhow::bail!("Malformed or repeated managed ignore markers in {path}"),
    }
}

/// Rewrites the managed block in projr's layout: configured directory rules, a
/// blank separator, then the other automatic rules. A file without a block first
/// receives the starter defaults it lacks, then the block, then its existing
/// lines, so later user exceptions still win (projr's `.init_ignore_starter`).
fn update_ignore_file(
    path: &camino::Utf8Path,
    mut directories: Vec<String>,
    mut others: Vec<String>,
    starter: &[&str],
) -> anyhow::Result<()> {
    for rules in [&mut directories, &mut others] {
        rules.sort();
        rules.dedup();
    }
    directories.push(String::new());
    directories.extend(others);
    sync_ignore_block(path, starter, Some(&directories))
}

fn validate_rule(rule: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !rule.contains(['\r', '\n', '\0']),
        "Ignore rule contains a line break or NUL byte: {rule:?}"
    );
    Ok(())
}

/// Logical lines without the byte-order mark, with original byte offsets for refresh.
struct IgnoreLines<'a> {
    text: &'a str,
    lines: Vec<&'a str>,
    offsets: Vec<usize>,
    ending: &'a str,
}

fn ignore_lines<'a>(path: &camino::Utf8Path, original: &'a str) -> anyhow::Result<IgnoreLines<'a>> {
    anyhow::ensure!(!original.contains('\0'), "NUL byte in ignore file {path}");
    let text = original.strip_prefix('\u{feff}').unwrap_or(original);
    let mut offsets = Vec::new();
    let mut lines = Vec::new();
    let mut rest = text;
    let mut ending = "\n";
    while !rest.is_empty() {
        offsets.push(original.len() - rest.len());
        let Some(i) = rest.find(['\r', '\n']) else {
            lines.push(rest);
            break;
        };
        lines.push(&rest[..i]);
        let newline = &rest[i..];
        let width = if newline.starts_with("\r\n") { 2 } else { 1 };
        let delimiter = &newline[..width];
        anyhow::ensure!(
            delimiter != "\r" || path.file_name() != Some(".gitignore"),
            "Bare CR in {path}. Git requires LF or CRLF line endings. Convert the file and retry."
        );
        if lines.len() == 1 {
            ending = delimiter;
        }
        rest = &newline[width..];
    }

    Ok(IgnoreLines {
        text,
        lines,
        offsets,
        ending,
    })
}

/// With no rules, only seed a missing block. Keep offsets into the original
/// text so unchanged lines, including the two markers, retain their endings.
fn sync_ignore_block(
    path: &camino::Utf8Path,
    starter: &[&str],
    rules: Option<&[String]>,
) -> anyhow::Result<()> {
    let existing = if path.try_exists()? {
        Some(crate::fs_utils::read_managed_text(path)?)
    } else {
        None
    };
    let original = existing.as_deref().unwrap_or_default();
    let IgnoreLines {
        text,
        lines,
        offsets,
        ending,
    } = ignore_lines(path, original)?;
    let mut updated = String::new();
    match managed_block(&lines, path)? {
        Some((start, end)) => {
            let Some(mut rules) = rules else {
                return Ok(());
            };
            let (mut first, mut last) = (start + 1, end);
            while first < last && rules.first().is_some_and(|rule| rule == lines[first]) {
                first += 1;
                rules = &rules[1..];
            }
            while first < last && rules.last().is_some_and(|rule| rule == lines[last - 1]) {
                last -= 1;
                rules = &rules[..rules.len() - 1];
            }
            if first == last && rules.is_empty() {
                return Ok(());
            }
            updated.push_str(&original[..offsets[first]]);
            // A bare CR and a separate LF would merge into one line ending.
            for rule in rules {
                updated.push_str(rule);
                if ending == "\n" && updated.ends_with('\r') {
                    updated.push('\r');
                }
                updated.push_str(ending);
            }
            let tail = &original[offsets[last]..];
            if updated.ends_with('\r') && tail.starts_with('\n') {
                updated.push('\n');
            }
            updated.push_str(tail);
        }
        None => {
            updated.push_str(&original[..original.len() - text.len()]);
            for rule in starter
                .iter()
                .copied()
                .filter(|rule| !lines.contains(rule))
                .chain([START_MARKER])
                .chain(rules.unwrap_or_default().iter().map(String::as_str))
                .chain([END_MARKER])
            {
                updated.push_str(rule);
                updated.push_str(ending);
            }
            updated.push_str(text);
        }
    }
    write_ignore_file(path, updated, existing.is_some())
}

fn write_ignore_file(
    path: &camino::Utf8Path,
    updated: String,
    existing: bool,
) -> anyhow::Result<()> {
    if existing {
        crate::fs_utils::replace_managed_file(path, updated)
    } else {
        crate::fs_utils::write_managed_file(path, updated)
    }
}

/// Finds the project root: the nearest folder at or above a starting directory
/// holding a projr configuration (`_projr.yml`, or `_projr.yml`/`default.yml` in
/// its `.projr/config/` or `_projr/config/`), as projr's root criterion does.
///
/// Other markers (VERSION, Git, DESCRIPTION, ...) are not consulted: when no
/// configuration exists anywhere above, the starting directory is the root, so a
/// first build or init writes the starter there. Child directories are never
/// searched. Invalid paths and configuration inspection errors return `None`.
///
/// ```rust
/// let project = tempfile::tempdir().unwrap();
/// std::fs::write(project.path().join("_projr.yml"), "directories: {}").unwrap();
/// let nested = project.path().join("analysis");
/// std::fs::create_dir(&nested).unwrap();
/// std::fs::write(nested.join("VERSION"), "v1.0.0").unwrap();
/// let path = camino::Utf8Path::from_path(&nested).unwrap();
/// let root = camino::Utf8Path::from_path(project.path()).unwrap();
/// assert_eq!(proj::root_from(path), Some(root.canonicalize_utf8().unwrap()));
/// ```
pub fn root_from(start_path: &camino::Utf8Path) -> Option<camino::Utf8PathBuf> {
    discover_root(start_path).ok()
}

fn discover_root(start_path: &camino::Utf8Path) -> anyhow::Result<camino::Utf8PathBuf> {
    let start = start_path.canonicalize_utf8()?;
    anyhow::ensure!(start.is_dir(), "Project path '{start}' is not a directory");
    for path in start.ancestors() {
        if crate::profile::has_base_config(path)? {
            return Ok(path.to_owned());
        }
    }
    Ok(start)
}

/// Seeds projr's editable starter lines and an empty managed block into
/// `.gitignore` (and `.Rbuildignore` in a package) when no block exists yet,
/// as projr's `.init_ignore_starter` does. Files with a block are untouched.
pub(crate) fn seed_ignore_starter(project_root: &camino::Utf8Path) -> anyhow::Result<()> {
    let mut targets = vec![(project_root.join(".gitignore"), GIT_STARTER)];
    if project_root.join("DESCRIPTION").exists() || project_root.join(".Rbuildignore").exists() {
        targets.push((project_root.join(".Rbuildignore"), RBUILD_STARTER));
    }
    for (path, starter) in targets {
        sync_ignore_block(&path, starter, None)?;
    }
    Ok(())
}

/// Thin production wrapper: discovers the conceptual project root directory via heuristic path traversal.
///
/// An inherited absolute `PROJ_PROJECT_ROOT` pins the root across cwd changes.
/// Otherwise this uses the current directory as the starting search context.
/// An invalid inherited root fails instead of silently rediscovering a different project.
///
/// # Errors
///
/// Returns `None` if the root cannot be located or if the environment's current working directory is invalid.
///
/// ```rust,ignore
/// use proj::ignore::root;
/// let result = root();
/// ```
pub fn root() -> Option<camino::Utf8PathBuf> {
    checked_root().ok()
}

/// Resolves the pinned or discovered root, preserving inspection errors for the CLI.
pub(crate) fn checked_root() -> anyhow::Result<camino::Utf8PathBuf> {
    if let Some(inherited) = env::var_os(crate::project::PROJECT_ROOT_ENV) {
        let path = std::path::PathBuf::from(inherited);
        anyhow::ensure!(
            path.is_absolute() && path.is_dir(),
            "Could not find project root"
        );
        return camino::Utf8PathBuf::try_from(fs::canonicalize(path)?)
            .context("Project root is not valid UTF-8");
    }
    let current_dir = env::current_dir()?;
    discover_root(
        camino::Utf8Path::from_path(&current_dir)
            .context("Current directory is not valid UTF-8")?,
    )
}

/// Thin production wrapper: synchronizes ignore rules dynamically across `.gitignore` and `.Rbuildignore`.
///
/// # Errors
///
/// Returns an error if the files cannot be updated or if required permissions are lacking.
///
/// ```rust,ignore
/// use proj::ignore::update_ignores;
/// update_ignores(project_root, validated_config).unwrap();
/// ```
pub fn update_ignores(
    project_root: &camino::Utf8Path,
    validated: &ValidatedConfig,
) -> anyhow::Result<()> {
    update_ignores_for(project_root, validated)
}

/// Classifies a path string based on disk status and trailing slash.
fn is_directory(path_str: &str, project_root: &camino::Utf8Path) -> bool {
    if path_str.ends_with('/') {
        return true;
    }
    let full_path = project_root.join(path_str);
    full_path.is_dir()
}

fn format_gitignore_path(path_str: &str, is_dir: bool) -> String {
    let mut formatted = path_str.to_string();
    if is_dir && !formatted.ends_with('/') {
        formatted.push('/');
    }
    formatted
}

fn format_unignore_gitignore_path(path_str: &str, is_dir: bool) -> String {
    let stripped = path_str.trim_start_matches('!');
    let mut formatted = stripped.to_string();
    if is_dir && !formatted.ends_with('/') {
        formatted.push('/');
    }
    format!("!{}", formatted)
}

fn format_rbuildignore_path(path_str: &str, is_dir: bool) -> Vec<String> {
    let mut trimmed = path_str.trim_end_matches('/').trim().to_string();
    trimmed = trimmed.replace(".", "\\.");
    trimmed = trimmed.replace("*", ".*");
    trimmed = trimmed.replace("?", ".");

    if is_dir {
        vec![format!("^{}/", trimmed), format!("^{}$", trimmed)]
    } else {
        vec![format!("^{}$", trimmed)]
    }
}

/// Retains the legacy `^!` prefix. R treats `!` as a literal in exclusion regexes.
fn format_unignore_rbuildignore_path(path_str: &str, is_dir: bool) -> Vec<String> {
    let stripped = path_str.trim_start_matches('!');
    let mut trimmed = stripped.trim_end_matches('/').trim().to_string();
    trimmed = trimmed.replace(".", "\\.");
    trimmed = trimmed.replace("*", ".*");
    trimmed = trimmed.replace("?", ".");

    if is_dir {
        vec![format!("^!{}/", trimmed), format!("^!{}$", trimmed)]
    } else {
        vec![format!("^!{}$", trimmed)]
    }
}

/// A manual edit keeps the byte-order mark and uses only validated marker positions.
#[derive(Default)]
struct ManualLines {
    existing: bool,
    has_bom: bool,
    lines: Vec<String>,
    block: Option<(usize, usize)>,
}

fn manual_lines(path: &camino::Utf8Path) -> anyhow::Result<ManualLines> {
    if !path.try_exists()? {
        return Ok(ManualLines::default());
    }
    let original = crate::fs_utils::read_managed_text(path)?;
    let parsed = ignore_lines(path, &original)?;
    Ok(ManualLines {
        existing: true,
        has_bom: parsed.text.len() != original.len(),
        block: managed_block(&parsed.lines, path)?,
        lines: parsed.lines.into_iter().map(str::to_owned).collect(),
    })
}

fn write_manual_lines(
    path: &camino::Utf8Path,
    existing: bool,
    has_bom: bool,
    lines: &[String],
) -> anyhow::Result<()> {
    let mut content = lines.join("\n");
    if has_bom {
        content.insert(0, '\u{feff}');
    }
    if !content.ends_with('\n') {
        content.push('\n');
    }
    write_ignore_file(path, content, existing)
}

/// Appends entries to an ignore file outside the managed block.
///
/// Modifies the ignore file by appending user-specified manual exclusions
/// strictly above the `# Start of projr section` block, ensuring separating whitespace.
fn append_manual_ignores(path: &camino::Utf8Path, ignores: &[String]) -> anyhow::Result<()> {
    if ignores.is_empty() {
        return Ok(());
    }

    let ManualLines {
        existing,
        has_bom,
        mut lines,
        block,
    } = manual_lines(path)?;
    // A matching rule inside the block can disappear on the next refresh.
    let tail = block.map(|(start, _)| lines.split_off(start));
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let before = lines.len();
    for ignore in ignores {
        let rule = ignore.trim_start_matches('\u{feff}');
        anyhow::ensure!(
            !is_start_marker(rule) && !is_end_marker(rule),
            "Cannot add a managed marker as an ignore rule in {path}"
        );
        if !lines.contains(ignore) {
            lines.push(ignore.clone());
        }
    }
    if lines.len() == before {
        return Ok(());
    }
    if let Some(tail) = tail {
        lines.push(String::new());
        lines.extend(tail);
    }
    write_manual_lines(path, existing, has_bom, &lines)
}

/// Appends manual `remove` entries below the managed block, creating it if absent.
fn append_unignores(path: &camino::Utf8Path, ignores: &[String]) -> anyhow::Result<()> {
    if ignores.is_empty() {
        return Ok(());
    }

    let ManualLines {
        existing,
        has_bom,
        mut lines,
        block,
    } = manual_lines(path)?;
    let below = if let Some((_, end)) = block {
        end + 1
    } else {
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(START_MARKER.to_owned());
        lines.push(END_MARKER.to_owned());
        lines.len()
    };

    // A later managed Git rule can override an exception above the block.
    let before = lines.len();
    for ignore in ignores {
        if !lines[below..].contains(ignore) {
            lines.push(ignore.clone());
        }
    }
    if lines.len() == before {
        return Ok(());
    }
    write_manual_lines(path, existing, has_bom, &lines)
}

/// Adds exclusions above the managed block. Only a matching entry above
/// the block prevents insertion, so automatic refresh cannot remove the rule.
///
/// Converts a list of raw string paths into properly formatted regular expressions
/// or pattern rules, and injects them into `.gitignore` or `.Rbuildignore` accordingly.
///
/// If `force_create` is `false`, it skips creating `.gitignore` if no `.git` context exists,
/// and skips `.Rbuildignore` if no `DESCRIPTION` file exists in the project root.
///
/// # Errors
///
/// Rejects paths containing CR, LF or NUL before updating either file.
/// Returns an error for malformed managed markers or a file read or write failure.
///
/// ```rust
/// use std::fs;
/// use tempfile::TempDir;
/// use proj::ignore::{add_manual_ignores, IgnoreType};
///
/// let temp = TempDir::new().unwrap();
/// let canonical_root = temp.path().canonicalize().unwrap();
/// let root = camino::Utf8Path::from_path(&canonical_root).unwrap();
/// fs::write(root.join(".gitignore"), "# Start of projr section\n# End of projr section\n").unwrap();
///
/// add_manual_ignores(root, &["temp.log".to_string()], true, IgnoreType::Git).unwrap();
///
/// let contents = fs::read_to_string(root.join(".gitignore")).unwrap();
/// assert!(contents.contains("temp.log"));
/// assert!(contents.find("temp.log").unwrap() < contents.find("# Start of projr section").unwrap());
/// ```
pub fn add_manual_ignores(
    project_root: &camino::Utf8Path,
    paths: &[String],
    force_create: bool,
    ignore_type: IgnoreType,
) -> anyhow::Result<()> {
    let mut git_ignores = Vec::new();
    let mut rbuild_ignores = Vec::new();

    for path_str in paths {
        validate_rule(path_str)?;
        let is_dir = is_directory(path_str, project_root);

        if ignore_type == IgnoreType::All || ignore_type == IgnoreType::Git {
            git_ignores.push(format_gitignore_path(path_str, is_dir));
        }

        if ignore_type == IgnoreType::All || ignore_type == IgnoreType::Rbuild {
            rbuild_ignores.extend(format_rbuildignore_path(path_str, is_dir));
        }
    }

    let should_git = ignore_type == IgnoreType::All || ignore_type == IgnoreType::Git;
    let should_rbuild = ignore_type == IgnoreType::All || ignore_type == IgnoreType::Rbuild;

    if should_git {
        let gitignore_path = project_root.join(".gitignore");
        let valid_env = project_root.join(".git").exists();
        if gitignore_path.exists() || force_create || (!force_create && valid_env) {
            append_manual_ignores(&gitignore_path, &git_ignores)?;
        }
    }

    if should_rbuild {
        let rbuildignore_path = project_root.join(".Rbuildignore");
        let valid_env = project_root.join("DESCRIPTION").exists();
        if rbuildignore_path.exists() || force_create || (!force_create && valid_env) {
            append_manual_ignores(&rbuildignore_path, &rbuild_ignores)?;
        }
    }

    Ok(())
}

/// Appends patterns for `paths` below the managed block in the selected ignore
/// files at `project_root`. Only duplicates below the end marker are skipped.
/// Existing rules stay in place. Missing files are
/// created, except that `.Rbuildignore` is skipped without a root `DESCRIPTION`.
///
/// Git treats `!path` as an exception if parent directories are visible.
/// R treats the `!` in `^!path$` literally. To include a path excluded by
/// `.Rbuildignore`, narrow or remove every matching exclusion.
///
/// # Validation & Errors
///
/// Leading `!` characters are stripped before formatting each pattern.
/// Rejects paths containing CR, LF or NUL before updating either file.
/// Returns an error for malformed managed markers or a file read or write failure.
///
/// ```rust
/// use std::fs;
/// use tempfile::TempDir;
/// use proj::ignore::{remove_manual_ignores, IgnoreType};
///
/// let temp = TempDir::new().unwrap();
/// let canonical_root = temp.path().canonicalize().unwrap();
/// let root = camino::Utf8Path::from_path(&canonical_root).unwrap();
/// fs::write(root.join(".gitignore"), "# Start of projr section\n# End of projr section\n").unwrap();
///
/// remove_manual_ignores(root, &["!!temp.log".to_string()], IgnoreType::Git).unwrap();
///
/// let contents = fs::read_to_string(root.join(".gitignore")).unwrap();
/// assert!(contents.contains("!temp.log"));
/// assert!(contents.contains("# End of projr section"));
/// assert!(contents.find("# End of projr section").unwrap() < contents.find("!temp.log").unwrap());
/// ```
pub fn remove_manual_ignores(
    project_root: &camino::Utf8Path,
    paths: &[String],
    ignore_type: IgnoreType,
) -> anyhow::Result<()> {
    let mut git_ignores = Vec::new();
    let mut rbuild_ignores = Vec::new();

    let mut clean_paths = Vec::new();
    for p in paths {
        validate_rule(p)?;
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            clean_paths.push(trimmed.to_string());
        }
    }
    clean_paths.sort();
    clean_paths.dedup();

    for path_str in clean_paths {
        let is_dir = is_directory(&path_str, project_root);

        if ignore_type == IgnoreType::All || ignore_type == IgnoreType::Git {
            git_ignores.push(format_unignore_gitignore_path(&path_str, is_dir));
        }

        if ignore_type == IgnoreType::All || ignore_type == IgnoreType::Rbuild {
            rbuild_ignores.extend(format_unignore_rbuildignore_path(&path_str, is_dir));
        }
    }

    let should_git = ignore_type == IgnoreType::All || ignore_type == IgnoreType::Git;
    let should_rbuild = ignore_type == IgnoreType::All || ignore_type == IgnoreType::Rbuild;

    if should_git {
        let gitignore_path = project_root.join(".gitignore");
        append_unignores(&gitignore_path, &git_ignores)?;
    }

    if should_rbuild {
        let valid_env = project_root.join("DESCRIPTION").exists();
        if valid_env {
            let rbuildignore_path = project_root.join(".Rbuildignore");
            append_unignores(&rbuildignore_path, &rbuild_ignores)?;
        }
    }

    Ok(())
}
