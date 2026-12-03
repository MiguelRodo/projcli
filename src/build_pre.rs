use crate::git::{create_git_provider_in, fetch_remote_in, git_command_in, tracking_target_in};
use crate::run_environment::RunEnvironment;
use crate::yml::GlobalConfig;
use anyhow::Context;
use std::io::{self, BufRead, IsTerminal};

pub fn pre_flight_git_check(
    config: &GlobalConfig,
    repo_dir: &camino::Utf8Path,
) -> anyhow::Result<()> {
    pre_flight_git_check_in(config, repo_dir, &RunEnvironment::inherited())
}

fn pre_flight_git_check_in(
    config: &GlobalConfig,
    repo_dir: &camino::Utf8Path,
    environment: &RunEnvironment,
) -> anyhow::Result<()> {
    let provider = create_git_provider_in(config.git.engine, repo_dir.to_path_buf(), environment)?;

    // Check if user has context configurations mapped out
    let name = provider
        .get_user_name()
        .unwrap_or_else(|| "Unknown".to_string());
    let email = provider
        .get_user_email()
        .unwrap_or_else(|| "unknown@example.com".to_string());

    println!(
        "Git context verified successfully for R workflow: {} <{}>",
        name, email
    );

    Ok(())
}

/// Extracts the YAML frontmatter sequence from the beginning of a document.
pub fn extract_frontmatter(content: &str) -> Option<String> {
    let mut lines = content.lines();
    if let Some(first) = lines.next() {
        if first.trim() != "---" {
            return None;
        }
    } else {
        return None;
    }

    let mut frontmatter = String::new();
    for line in lines {
        if line.trim() == "---" {
            return Some(frontmatter);
        }
        frontmatter.push_str(line);
        frontmatter.push('\n');
    }
    None
}

/// Parses the frontmatter to extract the target format and output-file keys.
pub fn parse_frontmatter_options(content: &str) -> (Option<String>, Option<String>) {
    let mut format = None;
    let mut output_file = None;

    if let Some(fm) = extract_frontmatter(content) {
        if let Ok(yaml) = serde_yaml::from_str::<serde_yaml::Value>(&fm) {
            if let Some(map) = yaml.as_mapping() {
                if let Some(f) = map.get("format").and_then(|v| v.as_str()) {
                    format = Some(f.to_string());
                } else if let Some(o) = map.get("output") {
                    if let Some(s) = o.as_str() {
                        format = Some(s.to_string());
                    } else if let Some(omap) = o.as_mapping() {
                        if let Some(k) = omap.keys().next() {
                            if let Some(s) = k.as_str() {
                                format = Some(s.to_string());
                            }
                        }
                    }
                }

                if let Some(of) = map.get("output-file").or_else(|| map.get("output_file")) {
                    if let Some(s) = of.as_str() {
                        output_file = Some(s.to_string());
                    }
                }
            }
        }
    }

    (format, output_file)
}

/// Maps a document format to its output file extension.
pub fn map_format_to_extension(format: Option<&str>) -> anyhow::Result<String> {
    let extension = match format.unwrap_or("html") {
        "html" | "html_document" | "revealjs" => "html",
        "html_notebook" => "nb.html",
        "word_document" | "docx" => "docx",
        "pdf" | "pdf_document" | "beamer" | "beamer_presentation" | "typst" => "pdf",
        "pptx" => "pptx",
        "epub" => "epub",
        _ => anyhow::bail!(
            "Unsupported individual document format; supported layouts are HTML, PDF, Word, PowerPoint and EPUB"
        ),
    };
    Ok(extension.to_owned())
}

/// Model one document-local format. External metadata and multiple formats need a separate plan.
pub(crate) fn individual_output_options(
    content: &str,
    is_rmd: bool,
) -> anyhow::Result<(String, Option<String>)> {
    let mut lines = content.lines();
    let metadata = if lines.next().is_some_and(|line| line.trim() == "---") {
        let mut header = String::new();
        let mut closed = false;
        for line in lines {
            if line.trim() == "---" {
                closed = true;
                break;
            }
            header.push_str(line);
            header.push('\n');
        }
        if !closed {
            anyhow::bail!("Document YAML frontmatter is not closed");
        }
        let value: serde_yaml::Value =
            serde_yaml::from_str(&header).context("Invalid document YAML frontmatter")?;
        if value.is_null() {
            serde_yaml::Value::Mapping(Default::default())
        } else {
            value
        }
    } else {
        serde_yaml::Value::Mapping(Default::default())
    };
    let mapping = metadata
        .as_mapping()
        .context("Document YAML frontmatter must be a mapping")?;
    let get = |key: &str| mapping.get(serde_yaml::Value::String(key.to_owned()));
    for key in [
        "output-dir",
        "output_dir",
        "output-ext",
        "output_ext",
        "lib_dir",
        "lib-dir",
        "keep_md",
        "keep-md",
        "metadata-file",
        "metadata-files",
        "output_yaml",
        "output-yaml",
    ] {
        if get(key).is_some() {
            anyhow::bail!(
                "Individual rendering does not support external metadata or output-directory overrides"
            );
        }
    }
    if is_rmd
        && get("runtime").is_some_and(|value| !matches!(value.as_str(), Some("auto" | "static")))
    {
        anyhow::bail!("Only static individual R Markdown runtime layouts are supported");
    }
    let key = if is_rmd { "output" } else { "format" };
    let format = match get(key) {
        None => if is_rmd { "html_document" } else { "html" }.to_owned(),
        Some(serde_yaml::Value::String(name)) => name.clone(),
        Some(serde_yaml::Value::Mapping(formats)) if formats.len() == 1 => {
            let (name, options) = formats.iter().next().unwrap();
            if let Some(options) = options.as_mapping() {
                if [
                    "output-file",
                    "output_file",
                    "output-dir",
                    "output_dir",
                    "output-ext",
                    "output_ext",
                    "lib_dir",
                    "lib-dir",
                    "keep_md",
                    "keep-md",
                ]
                .iter()
                .any(|key| options.contains_key(serde_yaml::Value::String((*key).to_owned())))
                {
                    anyhow::bail!(
                        "Format-specific output overrides are unsupported for individual rendering"
                    );
                }
            } else if !options.is_null() && options.as_str() != Some("default") {
                anyhow::bail!("Individual format options must be a mapping or default");
            }
            name.as_str()
                .context("Individual format name must be a string")?
                .to_owned()
        }
        _ => anyhow::bail!("Individual rendering requires exactly one named output format"),
    };
    let supported = if is_rmd {
        [
            "html_document",
            "html_notebook",
            "pdf_document",
            "word_document",
            "beamer_presentation",
        ]
        .contains(&format.as_str())
    } else {
        [
            "html", "pdf", "docx", "typst", "beamer", "revealjs", "pptx", "epub",
        ]
        .contains(&format.as_str())
    };
    if !supported {
        anyhow::bail!("Unsupported individual document format for this renderer");
    }
    let first = get("output-file");
    let second = get("output_file");
    if first.is_some() && second.is_some() {
        anyhow::bail!("Document output filename aliases are ambiguous");
    }
    if is_rmd && (first.is_some() || second.is_some()) {
        anyhow::bail!(
            "Individual R Markdown output filename overrides are unsupported; use the input-basename layout"
        );
    }
    let output = first
        .or(second)
        .map(|value| {
            value
                .as_str()
                .context("Document output filename must be a string")
                .map(str::to_owned)
        })
        .transpose()?;
    Ok((format, output))
}

/// Find the first usable Python interpreter under the inherited build policy.
pub fn find_python_command() -> Option<String> {
    find_python_command_in(&RunEnvironment::inherited()).map(|(command, _)| command)
}

/// The interpreter of the run environment's absolute `VIRTUAL_ENV`, if present:
/// `Scripts/python.exe` on Windows, otherwise `bin/python3` then `bin/python`.
/// Returns the absolute command and the runner name recorded as evidence (no path).
fn virtual_env_python(environment: &RunEnvironment) -> Option<(String, &'static str)> {
    let root = std::path::Path::new(environment.value("VIRTUAL_ENV")?);
    if !root.is_absolute() {
        return None;
    }
    let candidates: &[(&str, &str, &'static str)] = if cfg!(windows) {
        &[("Scripts", "python.exe", "python")]
    } else {
        &[("bin", "python3", "python3"), ("bin", "python", "python")]
    };
    candidates.iter().find_map(|(dir, file, name)| {
        let path = root.join(dir).join(file);
        let text = path.to_str()?.to_owned();
        path.is_file().then_some((text, *name))
    })
}

fn find_python_command_in(
    environment: &RunEnvironment,
) -> Option<(String, crate::provenance::RunnerEvidence)> {
    let probe = |command: String, name: &str| {
        let output = environment
            .command(&command)
            .arg("--version")
            .output()
            .ok()?;
        output.status.success().then(|| {
            (
                command,
                crate::provenance::RunnerEvidence::from_probe(name, &output),
            )
        })
    };
    if let Some(configured) = environment
        .value("PROJR_PYTHON")
        .filter(|value| !value.is_empty())
    {
        return probe(configured.to_str()?.to_owned(), "python")
            .filter(|(_, evidence)| evidence.has_reported_version());
    }
    virtual_env_python(environment)
        .and_then(|(command, name)| probe(command, name))
        .or_else(|| {
            ["python3", "python"]
                .into_iter()
                .find_map(|name| probe(name.into(), name))
        })
}

use crate::yml::ValidatedConfig;

pub fn run_pre_flight_checks(
    project_root: &camino::Utf8Path,
    config: &ValidatedConfig,
    is_prod_run: bool,
    resolved_files: &[camino::Utf8PathBuf],
    quarto_exists: bool,
    bookdown_exists: bool,
) -> anyhow::Result<(Option<String>, Option<String>)> {
    run_pre_flight_checks_in(
        project_root,
        config,
        is_prod_run,
        resolved_files,
        quarto_exists,
        bookdown_exists,
        &RunEnvironment::inherited(),
    )
    .map(|(token, python, _)| (token, python))
}

pub(crate) fn run_pre_flight_checks_in(
    project_root: &camino::Utf8Path,
    config: &ValidatedConfig,
    is_prod_run: bool,
    resolved_files: &[camino::Utf8PathBuf],
    quarto_exists: bool,
    bookdown_exists: bool,
    environment: &RunEnvironment,
) -> anyhow::Result<(
    Option<String>,
    Option<String>,
    Vec<crate::provenance::RunnerEvidence>,
)> {
    let mut runners = Vec::new();
    let resolved_token = None; // Authentication uses native Git or explicitly enabled environment data.
    if is_prod_run {
        let restrictions = &config.restrictions;
        let git = |args: &[&str]| -> anyhow::Result<std::process::Output> {
            Ok(git_command_in(Some(project_root), environment)?
                .current_dir(project_root)
                .args(args)
                .output()?)
        };
        // Like projr's `.git_repo_check_exists`, restrictions apply only inside a
        // repository, detected from a `.git` entry (directory or worktree file)
        // without starting Git. projcli also checks ancestors, because its Git
        // publication runs for projects nested inside a repository.
        let in_repository = project_root
            .ancestors()
            .any(|directory| directory.join(".git").exists());
        let allowed = match &restrictions.branch {
            None | Some(crate::yml::BranchRestriction::Any(true)) => None,
            Some(crate::yml::BranchRestriction::Any(false)) => Some(&[][..]),
            Some(crate::yml::BranchRestriction::Only(names)) => Some(names.as_slice()),
        };
        if let Some(allowed) = allowed.filter(|_| in_repository) {
            let output = git(&["symbolic-ref", "--quiet", "--short", "HEAD"])
                .context("Cannot inspect branch for build.restrictions.branch")?;
            if !output.status.success() {
                anyhow::bail!("build.restrictions.branch requires a checked-out branch");
            }
            let branch = String::from_utf8(output.stdout)?.trim().to_owned();
            if allowed.is_empty() {
                anyhow::bail!(
                    "Production builds are restricted on all branches (current branch: {branch}). Update build.restrictions.branch to allow builds"
                );
            }
            if !allowed.contains(&branch) {
                anyhow::bail!(
                    "Current branch '{branch}' is not allowed by build.restrictions.branch"
                );
            }
        }
        // Defaults on like projr. Outside a repository it is skipped; otherwise,
        // without an explicit true, a missing upstream skips the check and a failed
        // fetch only warns.
        let not_behind = restrictions.not_behind_git()?;
        if in_repository && not_behind != Some(false) {
            let strict = not_behind == Some(true);
            let remote = match tracking_target_in(project_root, environment) {
                Ok((remote, _)) => Some(remote),
                Err(error) if strict => return Err(error),
                Err(_) => None,
            };
            if let Some(remote) = remote {
                match fetch_remote_in(project_root, &remote, environment) {
                    Err(error) if strict => return Err(error),
                    Err(_) => eprintln!(
                        "Warning: could not fetch the tracking remote; skipping the build.restrictions.not_behind_git check"
                    ),
                    Ok(()) => {
                        let output = git(&["rev-list", "--count", "HEAD..@{u}"])?;
                        // A configured upstream whose remote branch is gone (pruned
                        // after a merge, or never fetched) cannot be compared; projr
                        // finds nothing behind, so only explicit `true` fails.
                        let count: usize = if output.status.success() {
                            String::from_utf8(output.stdout)?
                                .trim()
                                .parse()
                                .context("Invalid upstream comparison result")?
                        } else if strict {
                            anyhow::bail!("Cannot inspect configured upstream state");
                        } else {
                            eprintln!(
                                "Warning: the tracking upstream could not be compared; skipping the build.restrictions.not_behind_git check"
                            );
                            0
                        };
                        if count > 0 {
                            anyhow::bail!(
                                "The local branch is behind its tracking remote. Merge upstream changes first, or set build.restrictions.not_behind_git to false"
                            );
                        }
                    }
                }
            }
        }
    }

    let mut r_needed = false;
    let mut quarto_needed = quarto_exists;
    let mut python_needed = false;
    let mut rmd_present = false;
    if bookdown_exists {
        r_needed = true;
    }

    for file in resolved_files {
        let ext = file.extension().unwrap_or("");
        match ext {
            "Rmd" | "rmd" => {
                r_needed = true;
                rmd_present = true;
            }
            "qmd" => {
                quarto_needed = true;
            }
            "R" | "r" => {
                r_needed = true;
            }
            ext if ext.eq_ignore_ascii_case("py") => {
                python_needed = true;
            }
            _ => {}
        }
    }

    // A. R Validation
    if r_needed {
        let probe=environment.command("Rscript").arg("--version").output()
            .map_err(|_|anyhow::anyhow!("'Rscript' executable not found on the system PATH. A working R installation is required to build this project"))?;
        runners.push(crate::provenance::RunnerEvidence::from_probe(
            "Rscript", &probe,
        ));

        let mut required_packages = Vec::new();
        if bookdown_exists {
            required_packages.push("bookdown");
        } else if rmd_present {
            required_packages.push("rmarkdown");
        }

        for package_name in required_packages {
            let mut probe = environment.command("Rscript");
            probe.args(&[
                "-e",
                &format!(
                    "if (!requireNamespace('{}', quietly = TRUE)) q(status = 1)",
                    package_name
                ),
            ]);
            if environment.non_interactive() {
                probe.stdin(std::process::Stdio::null());
            }
            let status = probe.status();

            let is_installed = status.map(|s| s.success()).unwrap_or(false);

            if !is_installed {
                let auto_install = environment.text("PROJR_AUTO_INSTALL").unwrap_or_default();
                let should_install = if environment.non_interactive() {
                    false
                } else if auto_install == "true" {
                    true
                } else if auto_install == "false" {
                    false
                } else {
                    let is_terminal = io::stdin().is_terminal();
                    if is_terminal {
                        let mut input = String::new();
                        let stdin = io::stdin();
                        loop {
                            println!(
                                "Required R package '{}' is not installed. Would you like to install it now? (y/n): ",
                                package_name
                            );
                            input.clear();
                            match stdin.lock().read_line(&mut input) {
                                Ok(0) => break false, // EOF
                                Ok(_) => {
                                    let trimmed = input.trim().to_lowercase();
                                    if trimmed == "y" || trimmed == "yes" {
                                        break true;
                                    } else if trimmed == "n" || trimmed == "no" {
                                        break false;
                                    }
                                }
                                Err(_) => break false,
                            }
                        }
                    } else {
                        false
                    }
                };

                if should_install {
                    let install_status = environment
                        .command("Rscript")
                        .args(&[
                            "-e",
                            &format!(
                                "install.packages('{}', repos='https://cloud.r-project.org')",
                                package_name
                            ),
                        ])
                        .status()
                        .context(format!(
                            "Failed to execute Rscript to install package '{}'",
                            package_name
                        ))?;

                    if !install_status.success() {
                        anyhow::bail!("Failed to install R package '{}'", package_name);
                    }
                } else {
                    anyhow::bail!(
                        "Required R package '{}' is not installed.\n\
                        To install this dependency programmatically, run:\n    \
                        Rscript -e \"install.packages('{}', repos='https://cloud.r-project.org')\"",
                        package_name,
                        package_name
                    );
                }
            }
        }
    }

    // B. Quarto Validation
    if quarto_needed {
        let probe = environment.command("quarto").arg("--version").output();
        if probe.is_err() {
            anyhow::bail!(
                "'quarto' binary not found on the system PATH. \n\
                        Please download and install Quarto before proceeding: https://quarto.org/docs/get-started/"
            );
        }
        runners.push(crate::provenance::RunnerEvidence::from_probe(
            "quarto", &probe?,
        ));
    }

    // C. Python Validation
    let mut resolved_python_cmd = None;
    if python_needed {
        match find_python_command_in(environment) {
            Some((cmd, evidence)) => {
                runners.push(evidence);
                resolved_python_cmd = Some(cmd);
            }
            None if environment
                .value("PROJR_PYTHON")
                .is_some_and(|value| !value.is_empty()) =>
            {
                anyhow::bail!(
                    "PROJR_PYTHON must name a working Python executable for scripts and hooks"
                );
            }
            None => {
                anyhow::bail!(
                    "Python interpreter not found on the system PATH. \
                            Please ensure either 'python3' or 'python' is installed and accessible"
                );
            }
        }
    }

    Ok((resolved_token, resolved_python_cmd, runners))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_frontmatter() {
        let content = "---\ntitle: abc\nformat: html_notebook\n---\nBody";
        assert_eq!(
            extract_frontmatter(content).unwrap(),
            "title: abc\nformat: html_notebook\n"
        );

        let content2 = "No frontmatter";
        assert!(extract_frontmatter(content2).is_none());
    }

    #[test]
    fn test_parse_frontmatter_options() {
        let content = "---\ntitle: abc\nformat: html_notebook\noutput-file: out.html\n---\nBody";
        let (fmt, of) = parse_frontmatter_options(content);
        assert_eq!(fmt, Some("html_notebook".to_string()));
        assert_eq!(of, Some("out.html".to_string()));

        let content_rmd =
            "---\noutput:\n  word_document: default\noutput_file: test.docx\n---\nBody";
        let (fmt, of) = parse_frontmatter_options(content_rmd);
        assert_eq!(fmt, Some("word_document".to_string()));
        assert_eq!(of, Some("test.docx".to_string()));
    }
}
