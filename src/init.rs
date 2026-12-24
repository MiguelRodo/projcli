use std::io::{self, BufRead, IsTerminal, Write};

use crate::ignore::root;
use std::fs;

pub fn is_prompt_enabled() -> bool {
    if crate::env::is_non_interactive() {
        return false;
    }
    if !std::io::stdin().is_terminal() {
        return false;
    }
    std::env::var("PROJR_INIT_PROMPT")
        .map(|v| v.to_uppercase() != "FALSE")
        .unwrap_or(true)
}

pub fn ask_yes_no(prompt: &str, default: bool) -> bool {
    if !is_prompt_enabled() {
        return default;
    }
    let default_str = if default { "[Y/n]" } else { "[y/N]" };
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut input = String::new();
    loop {
        print!("{} {} ", prompt, default_str);
        stdout.flush().unwrap();
        input.clear();
        match stdin.lock().read_line(&mut input) {
            Ok(0) | Err(_) => return false,
            Ok(_) => {}
        }
        {
            let trimmed = input.trim().to_lowercase();
            if trimmed.is_empty() {
                return default;
            }
            if trimmed == "y" || trimmed == "yes" {
                return true;
            }
            if trimmed == "n" || trimmed == "no" {
                return false;
            }
        }
        println!("Please enter 'y' or 'n'.");
    }
}

pub fn ask_string(prompt: &str, default: Option<&str>) -> String {
    if !is_prompt_enabled() {
        return default.unwrap_or("").to_string();
    }
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut input = String::new();
    let default_prompt = default.map(|d| format!(" [{}]", d)).unwrap_or_default();
    loop {
        print!("{}{}: ", prompt, default_prompt);
        stdout.flush().unwrap();
        input.clear();
        match stdin.lock().read_line(&mut input) {
            Ok(0) | Err(_) => return String::new(),
            Ok(_) => {}
        }
        {
            let trimmed = input.trim();
            if trimmed.is_empty() {
                if let Some(d) = default {
                    return d.to_string();
                } else {
                    println!("A value is required.");
                    continue;
                }
            }
            return trimmed.to_string();
        }
    }
}

pub fn ask_choice(prompt: &str, choices: &[&str], default: Option<&str>) -> String {
    if !is_prompt_enabled() {
        return default.unwrap_or(choices[0]).to_string();
    }
    let default_prompt = default.map(|d| format!(" [{}]", d)).unwrap_or_default();
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut input = String::new();
    loop {
        print!("{} ({}) {}: ", prompt, choices.join("/"), default_prompt);
        stdout.flush().unwrap();
        input.clear();
        match stdin.lock().read_line(&mut input) {
            Ok(0) | Err(_) => return "later".to_owned(),
            Ok(_) => {}
        }
        {
            let trimmed = input.trim().to_lowercase();
            if trimmed.is_empty() {
                if let Some(d) = default {
                    return d.to_string();
                }
            }
            if choices.iter().any(|c| c.to_lowercase() == trimmed) {
                return trimmed;
            }
            println!("Invalid choice. Please select from: {}", choices.join(", "));
        }
    }
}

use anyhow::Context;

/// Seed a missing VERSION from DESCRIPTION or the default initial version.
/// Fails if the project writer is busy or the version cannot be written.
pub fn init_version() -> anyhow::Result<()> {
    let project_root = root().context("Failed to find project root.")?;
    let (_claim, sync) = crate::version::claim_version_writer(&project_root)?;
    init_version_at(&project_root, sync)
}

/// Seed VERSION under the caller's claim and synchronization policy.
pub(crate) fn init_version_at(project_root: &camino::Utf8Path, sync: bool) -> anyhow::Result<()> {
    let version_file = project_root.join("VERSION");
    let desc_file = project_root.join("DESCRIPTION");

    if !version_file.exists() {
        let mut initial_version = "v0.0.1".to_string();

        if desc_file.exists() {
            if let Ok(content) = fs::read_to_string(desc_file.as_std_path()) {
                for line in content.lines() {
                    if line.starts_with("Version:") {
                        initial_version = line.trim_start_matches("Version:").trim().to_string();
                        if !initial_version.starts_with('v') {
                            initial_version = format!("v{}", initial_version);
                        }
                        break;
                    }
                }
            }
        }

        println!("Initializing VERSION file with {}", initial_version);
        let version = crate::version::prepare_version_write(project_root, &initial_version, sync)?;
        crate::version::version_set_at_with_sync(project_root, &version, sync)
            .context("Failed to set initial version.")?;
    } else {
        println!("VERSION file already exists. Skipping.");
    }

    Ok(())
}

/// Initializes only explicitly declared directories; creates a missing base config once.
/// The preset is projr's starter (raw-data/cache/output/docs paths, no scripts value).
/// Existing base/profile files are preserved, and Git/GitHub setup is not invoked.
pub fn init_directories() -> anyhow::Result<()> {
    let project_root = root().context("Failed to find project root.")?;
    // projr's starter configuration (`inst/project_structure/_projr.yml`).
    const PRESET: &str = crate::profile::STARTER;
    let base = crate::yml::base_configuration_path(&project_root)?;
    let mut active_profile = false;
    for profile in crate::run_context::select_profiles(None, &project_root)? {
        active_profile |= crate::profile::existing_config(&project_root, &profile)?.is_some();
    }
    let create_base = base.is_none() && !active_profile;
    let combined = crate::yml::get_combined_yml(None, &project_root)?;
    let combined = if create_base {
        crate::yml::deep_merge(serde_yaml::from_str::<serde_json::Value>(PRESET)?, combined)
    } else {
        combined
    };
    let raw: crate::yml::ProjConfig = serde_json::from_value(combined)
        .context("Invalid directory initialization configuration")?;
    let config = raw.validate_and_resolve(&project_root, false)?;
    crate::path_safety::validate_build_paths(&project_root, &config, &[])?;
    for name in [".gitignore", ".Rbuildignore"] {
        let path = project_root.join(name);
        crate::path_safety::resolve_path(path.as_std_path(), true)?;
        if path.exists() {
            fs::read_to_string(&path).with_context(|| format!("Failed to read existing {name}"))?;
        }
    }
    for label in config.directories.keys() {
        let path = config.get_path(&project_root, label)?;
        if path.exists() && !path.is_dir() {
            anyhow::bail!("Declared directory '{label}' is not a directory");
        }
    }
    if create_base {
        let mut file = tempfile::NamedTempFile::new_in(project_root.as_std_path())?;
        file.write_all(PRESET.as_bytes())?;
        file.persist_noclobber(project_root.join("_projr.yml"))
            .map_err(|error| error.error)
            .context("Failed to create _projr.yml without overwriting existing configuration")?;
        println!("Created _projr.yml with explicit directory paths.");
    }
    crate::ignore::update_ignores(&project_root, &config)
        .context("Failed to update project ignores during initialization")?;
    let mut labels: Vec<_> = config.directories.keys().collect();
    labels.sort();
    for label in labels {
        let path = config.get_path(&project_root, label)?;
        if !path.exists() {
            fs::create_dir_all(&path)
                .with_context(|| format!("Failed to create declared directory '{label}'"))?;
            println!("Created directory: {path}");
        }
    }
    Ok(())
}

pub fn init_readme(
    title_opt: Option<String>,
    description_opt: Option<String>,
) -> anyhow::Result<()> {
    let project_root = root().context("Failed to find project root.")?;
    let readme_path = project_root.join("README.md");

    crate::path_safety::resolve_path(readme_path.as_std_path(), true)?;
    if readme_path.exists() {
        anyhow::ensure!(
            fs::symlink_metadata(&readme_path)?.is_file(),
            "Existing README.md must be a regular file"
        );
    } else {
        if ask_yes_no("Create a README.md?", true) {
            let title =
                title_opt.unwrap_or_else(|| ask_string("Project Title", Some("My Project")));
            let description = description_opt
                .unwrap_or_else(|| ask_string("Project Description", Some("A projr project.")));

            anyhow::ensure!(
                !title.is_empty(),
                "README initialization cancelled before writing"
            );
            let content = format!("# {}\n\n{}\n", title, description);
            crate::init_setup::create(&project_root, "README.md", content.as_bytes())?;
            println!("Created README.md.");
        }
    }

    Ok(())
}

pub fn init_license(
    license_opt: Option<String>,
    first_name_opt: Option<String>,
    last_name_opt: Option<String>,
) -> anyhow::Result<()> {
    let project_root = root().context("Failed to find project root.")?;
    let license_path = project_root.join("LICENSE");
    for name in ["LICENSE", "LICENSE.md"] {
        let path = project_root.join(name);
        crate::path_safety::resolve_path(path.as_std_path(), true)?;
        if path.exists() {
            anyhow::ensure!(
                fs::symlink_metadata(&path)?.is_file(),
                "Existing licence must be a regular file"
            );
            println!("Existing {name} preserved.");
            return Ok(());
        }
    }

    if !license_path.exists() {
        if ask_yes_no("Add a LICENSE?", true) {
            let choice = match license_opt {
                Some(value) => value,
                None if is_prompt_enabled() => ask_choice(
                    "Code licence",
                    &["ccby", "apache", "cc0", "proprietary", "later"],
                    Some("later"),
                ),
                None => return Ok(()),
            };
            let holder = if choice.eq_ignore_ascii_case("proprietary") {
                let first = first_name_opt
                    .unwrap_or_else(|| ask_string("Copyright holder first name", None));
                let last =
                    last_name_opt.unwrap_or_else(|| ask_string("Copyright holder last name", None));
                Some(format!("{first} {last}").trim().to_owned())
            } else {
                None
            };
            let Some(content) = crate::init_setup::licence(&choice, holder.as_deref())? else {
                return Ok(());
            };

            crate::init_setup::create(&project_root, "LICENSE", content.as_bytes())?;
            println!("Created LICENSE ({})", choice);
        }
    } else {
        println!("LICENSE already exists. Skipping.");
    }

    Ok(())
}

use std::process::Command;

pub fn init_git(commit_opt: Option<bool>) -> anyhow::Result<()> {
    let project_root = root().context("Failed to find project root.")?;
    let git_dir = project_root.join(".git");

    let mut is_new = false;
    if !git_dir.exists() {
        if ask_yes_no("Initialize a Git repository?", true) {
            let output = Command::new("git")
                .arg("init")
                .current_dir(project_root.as_std_path())
                .output()
                .context("Failed to execute git init.")?;

            if !output.status.success() {
                anyhow::bail!("{}", String::from_utf8_lossy(&output.stderr).into_owned());
            }
            println!("Initialized empty Git repository.");
            is_new = true;
        }
    } else {
        println!("Git repository already initialized.");
        is_new = true; // Offer commit even if it was already initialized, if requested
    }

    let should_commit = commit_opt.unwrap_or_else(|| ask_yes_no("Commit initial changes?", true));
    if is_new && should_commit {
        let add_output = Command::new("git")
            .args(["add", "."])
            .current_dir(project_root.as_std_path())
            .output()
            .context("Failed to execute git add")?;
        anyhow::ensure!(
            add_output.status.success(),
            "Failed to stage initial files: {}",
            String::from_utf8_lossy(&add_output.stderr)
        );

        let commit_output = Command::new("git")
            .args(["commit", "-m", "Initial commit from proj init"])
            .current_dir(project_root.as_std_path())
            .output()
            .context("Failed to execute git commit.")?;

        if commit_output.status.success() {
            println!("Initial commit created.");
        } else {
            let err = String::from_utf8_lossy(&commit_output.stderr);
            if err.contains("nothing to commit")
                || String::from_utf8_lossy(&commit_output.stdout).contains("nothing to commit")
            {
                println!("Nothing to commit.");
            } else {
                anyhow::bail!("Failed to create initial commit: {}", err);
            }
        }
    }

    Ok(())
}

pub fn init_github(public_opt: Option<bool>) -> anyhow::Result<()> {
    let project_root = root().context("Failed to find project root.")?;

    let remote_output = Command::new("git")
        .arg("remote")
        .current_dir(project_root.as_std_path())
        .output()
        .context("Failed to check git remotes.")?;

    anyhow::ensure!(
        remote_output.status.success(),
        "Failed to check git remotes: {}",
        String::from_utf8_lossy(&remote_output.stderr)
    );
    let remotes = String::from_utf8_lossy(&remote_output.stdout);
    if remotes.trim().is_empty() {
        if ask_yes_no("Create a GitHub repository?", true) {
            let is_public = match public_opt {
                Some(value) => value,
                None => {
                    let choice = ask_choice("Visibility", &["public", "private"], Some("private"));
                    if choice == "later" {
                        return Ok(());
                    }
                    choice == "public"
                }
            };

            let mut args = vec!["repo", "create", "--source=.", "--push"];
            if is_public {
                args.push("--public");
            } else {
                args.push("--private");
            }

            println!("Creating GitHub repository...");
            let gh_output = Command::new("gh")
                .args(&args)
                .current_dir(project_root.as_std_path())
                .output()
                .context("Failed to execute gh repo create.")?;

            if gh_output.status.success() {
                println!("Successfully created and pushed to GitHub repository.");
            } else {
                let err = String::from_utf8_lossy(&gh_output.stderr);
                anyhow::bail!("Failed to create GitHub repository: {}", err);
            }
        }
    } else {
        println!("Git remotes already configured. Skipping GitHub creation.");
    }

    Ok(())
}

pub fn init_full() -> anyhow::Result<()> {
    crate::init_setup::initialize(crate::init_setup::InitOptions::default())
}

/// Create README.Rmd explicitly without replacing either existing README.
/// The template renders to Markdown; generating README.md is a separate build action.
/// Does not install packages, execute R or modify project configuration.
pub fn init_readme_rmd(title: Option<String>, description: Option<String>) -> anyhow::Result<()> {
    let root = crate::ignore::root().context("Failed to find project root")?;
    let path = root.join("README.Rmd");
    crate::path_safety::resolve_path(path.as_std_path(), true)?;
    if path.exists() {
        anyhow::ensure!(path.is_file(), "README.Rmd must be a regular file");
        return Ok(());
    }
    let header = serde_yaml::to_string(&serde_json::json!({
        "title": title.unwrap_or_else(|| "My Project".into()),
        "output": "md_document"
    }))?;
    let contents = format!(
        "---\n{}---\n\n{}\n",
        header,
        description.unwrap_or_else(|| "Describe your project here.".into())
    );
    let mut file = tempfile::NamedTempFile::new_in(root.as_std_path())?;
    file.write_all(contents.as_bytes())?;
    crate::path_safety::resolve_path(path.as_std_path(), true)?;
    file.persist_noclobber(path)
        .map_err(|error| error.error)
        .context("Cannot create README.Rmd without overwriting an existing file")?;
    Ok(())
}

/// Explicitly initialize bare renv scaffolding using already installed renv.
/// Honors config.r.rscript, never installs renv or restores project dependencies.
/// Refuses existing renv state; external package/cache effects are not rolled back.
pub fn init_renv() -> anyhow::Result<()> {
    let root = crate::ignore::root().context("Failed to find project root")?;
    let combined = crate::yml::get_combined_yml(None, &root)?;
    let config: crate::yml::ProjConfig = serde_json::from_value(combined)?;
    let mut environment = crate::run_environment::RunEnvironment::resolve(None, &root)?;
    environment.set_rscript(config.config.r.executable(&root)?);
    crate::r_housekeeping::initialize_renv(&root, &environment)
}

/// Explicitly license one declared project-contained directory, or root source code.
/// General init never applies licences to resource labels. Existing LICENSE is preserved.
/// External paths and project-root aliases are rejected in label mode.
pub fn init_license_for(
    label: Option<&str>,
    license: Option<String>,
    first: Option<String>,
    last: Option<String>,
) -> anyhow::Result<()> {
    let Some(label) = label else {
        return init_license(license, first, last);
    };
    let root = root().context("Cannot find project root")?;
    let config: crate::yml::ProjConfig =
        serde_json::from_value(crate::yml::merged_configuration_from(&root, None, false)?)?;
    let target = config
        .validate_and_resolve(&root, false)?
        .get_path(&root, label)?;
    let target = crate::path_safety::resolve_path(target.as_std_path(), true)?;
    anyhow::ensure!(
        target.starts_with(root.as_std_path()) && target != root.as_std_path(),
        "Directory licensing requires a declared project-contained folder distinct from the root"
    );
    let target = camino::Utf8Path::from_path(&target).context("Non-UTF8 licence directory")?;
    for name in ["LICENSE", "LICENSE.md"] {
        let path = target.join(name);
        crate::path_safety::resolve_path(path.as_std_path(), true)?;
        if path.exists() {
            anyhow::ensure!(
                fs::symlink_metadata(&path)?.is_file(),
                "Existing licence must be a regular file"
            );
            return Ok(());
        }
    }
    let choice = match license {
        Some(value) => value,
        None if is_prompt_enabled() => ask_choice(
            "Directory licence",
            &["ccby", "apache", "cc0", "proprietary", "later"],
            Some("later"),
        ),
        None => return Ok(()),
    };
    let holder = if choice.eq_ignore_ascii_case("proprietary") {
        let first = first.unwrap_or_else(|| ask_string("Copyright holder first name", None));
        let last = last.unwrap_or_else(|| ask_string("Copyright holder last name", None));
        Some(format!("{first} {last}").trim().to_owned())
    } else {
        None
    };
    let Some(text) = crate::init_setup::directory_licence(&choice, holder.as_deref())? else {
        return Ok(());
    };
    crate::path_safety::resolve_path(target.as_std_path(), true)?;
    fs::create_dir_all(target)?;
    crate::init_setup::create(target, "LICENSE", text.as_bytes())?;
    Ok(())
}
