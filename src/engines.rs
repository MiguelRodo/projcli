//! Build engine planning: which selected inputs a Quarto or Bookdown project
//! renders together, which render standalone, and in what order the steps run.
//!
//! Follows projr 0.9 `.engines_get` (SATVILab/projr@5f915ef `R/engines.R:1-89`):
//! a project renders once, at the position of its last selected project
//! document; other documents render standalone where they were selected; an
//! automatic build renders the project first and then runs top-level scripts.
use camino::{Utf8Path, Utf8PathBuf};

/// The project renderer configured at the project root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectEngine {
    /// A Quarto project (`_quarto.yml`); its documents are `.qmd` files.
    Quarto,
    /// A Bookdown book (`_bookdown.yml`); its documents are `.Rmd`/`.rmd` files.
    Bookdown,
}

impl ProjectEngine {
    /// Whether `file` is a document of this project type, as in projr: `.qmd`
    /// belongs to a Quarto project and `.Rmd`/`.rmd` to a Bookdown book. Any
    /// other document renders standalone, even inside the project directory.
    ///
    /// ```rust
    /// use proj::engines::ProjectEngine;
    /// assert!(ProjectEngine::Quarto.owns(camino::Utf8Path::new("index.qmd")));
    /// assert!(!ProjectEngine::Quarto.owns(camino::Utf8Path::new("appendix.Rmd")));
    /// assert!(ProjectEngine::Bookdown.owns(camino::Utf8Path::new("index.Rmd")));
    /// ```
    pub fn owns(self, file: &Utf8Path) -> bool {
        match self {
            Self::Quarto => file.extension() == Some("qmd"),
            Self::Bookdown => matches!(file.extension(), Some("Rmd" | "rmd")),
        }
    }
}

/// Whether `file` is a renderable document (`.qmd`, `.Rmd` or `.rmd`).
pub fn is_document(file: &Utf8Path) -> bool {
    matches!(file.extension(), Some("qmd" | "Rmd" | "rmd"))
}

/// One step of a build's analysis plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Run a script or render a standalone document.
    Run(Utf8PathBuf),
    /// Render the project (restricted to its selected documents when explicit).
    Project,
}

/// Orders a build's analysis steps.
///
/// `files` is the resolved selection: the explicit include order when
/// `explicit`, or the automatic top-level scripts otherwise. `project` is the
/// project renderer that will run, if any. Explicit selections render the
/// project once, in place of its last selected document, with earlier project
/// documents removed; every other entry keeps its position. An automatic
/// selection renders the project first, then the scripts. Without a project
/// every file runs in order.
///
/// ```rust
/// use camino::Utf8PathBuf;
/// use proj::engines::{plan, ProjectEngine, Step};
/// let files: Vec<Utf8PathBuf> = ["a.R", "index.qmd", "b.R", "about.qmd", "c.Rmd"]
///     .into_iter().map(Utf8PathBuf::from).collect();
/// let steps = plan(&files, true, Some(ProjectEngine::Quarto));
/// assert_eq!(steps, vec![
///     Step::Run("a.R".into()), Step::Run("b.R".into()), Step::Project, Step::Run("c.Rmd".into()),
/// ]);
/// ```
pub fn plan(files: &[Utf8PathBuf], explicit: bool, project: Option<ProjectEngine>) -> Vec<Step> {
    let Some(project) = project else {
        return files.iter().cloned().map(Step::Run).collect();
    };
    if !explicit {
        return std::iter::once(Step::Project)
            .chain(files.iter().cloned().map(Step::Run))
            .collect();
    }
    let last = files.iter().rposition(|file| project.owns(file));
    files
        .iter()
        .enumerate()
        .filter_map(|(index, file)| {
            if Some(index) == last {
                Some(Step::Project)
            } else if project.owns(file) && last.is_some() {
                None
            } else {
                Some(Step::Run(file.clone()))
            }
        })
        .collect()
}

/// projr's build engine names (`R/build-engines.R:7`), used by `--args-engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Engine {
    /// `quarto render` of a Quarto project.
    QuartoProject,
    /// `quarto render` of one standalone `.qmd` document.
    QuartoDocument,
    /// Bookdown book render.
    Bookdown,
    /// `rmarkdown::render` of one standalone `.Rmd` document.
    Rmd,
    /// A plain R script (takes no options).
    R,
}

impl Engine {
    const ALL: [(&'static str, Engine); 5] = [
        ("quarto_project", Engine::QuartoProject),
        ("quarto_document", Engine::QuartoDocument),
        ("bookdown", Engine::Bookdown),
        ("rmd", Engine::Rmd),
        ("r", Engine::R),
    ];

    fn name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(_, engine)| *engine == self)
            .map(|(name, _)| *name)
            .expect("every engine is named")
    }

    fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, engine)| *engine)
    }

    /// Options proj can pass without changing the output layout it plans and
    /// stages; output-affecting arguments (formats, output files or directories,
    /// execution directories, raw renderer flags) stay under proj's control.
    fn allowed(self) -> &'static [&'static str] {
        match self {
            Self::QuartoProject | Self::QuartoDocument => &["profile", "quiet", "execute_params"],
            Self::Rmd => &["quiet", "params"],
            Self::Bookdown => &["quiet"],
            Self::R => &[],
        }
    }

    /// The engine that runs `step` of a project of type `project`; `None` for
    /// Python scripts (a projcli addition that takes no options).
    pub fn of(step: &Step, project: Option<ProjectEngine>) -> Option<Self> {
        match step {
            Step::Project => project.map(|project| match project {
                ProjectEngine::Quarto => Self::QuartoProject,
                ProjectEngine::Bookdown => Self::Bookdown,
            }),
            Step::Run(file) => match file.extension() {
                Some("qmd") => Some(Self::QuartoDocument),
                Some("Rmd" | "rmd") => Some(Self::Rmd),
                Some("R" | "r") => Some(Self::R),
                _ => None,
            },
        }
    }
}

/// Validated renderer options for one engine (a bounded subset of projr's
/// `args_engine`, `R/build.R:82-91`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineOptions {
    /// Quarto profiles (`quarto_render(profile =)`); they take precedence over
    /// `QUARTO_PROFILE` and `profile.quarto`.
    pub profile: Option<Vec<String>>,
    /// Quiet rendering (`quiet = TRUE` / `quarto render --quiet`).
    pub quiet: bool,
    /// Document parameters: Quarto `execute_params` or R Markdown `params`.
    pub params: Option<serde_json::Map<String, serde_json::Value>>,
}

/// Per-engine options for one build, resolved against its selected engines.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineArgs(std::collections::BTreeMap<Engine, EngineOptions>);

impl EngineArgs {
    /// Resolves an `--args-engine` JSON object against the build's steps, as
    /// projr's `.build_args_by_engine` does (`R/build-engines.R:1-27`).
    ///
    /// With one selected engine, options may be given directly
    /// (`{"quiet": true}`); otherwise group them by engine name
    /// (`{"quarto_project": {"profile": "print"}, "rmd": {"quiet": true}}`).
    /// Options for engines the build does not use are ignored. Unknown engine
    /// names, ungrouped options for several engines, and options outside each
    /// engine's allowed set are errors.
    ///
    /// ```rust
    /// use proj::engines::{EngineArgs, Step};
    /// let steps = [Step::Run("a.Rmd".into())];
    /// let args = EngineArgs::resolve(&serde_json::json!({"quiet": true}), &steps, None).unwrap();
    /// assert!(args.for_step(&steps[0], None).unwrap().quiet);
    /// assert!(EngineArgs::resolve(&serde_json::json!({"output_file": "x"}), &steps, None).is_err());
    /// ```
    pub fn resolve(
        value: &serde_json::Value,
        steps: &[Step],
        project: Option<ProjectEngine>,
    ) -> anyhow::Result<Self> {
        let object = value
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("--args-engine must be a JSON object"))?;
        let mut selected: Vec<Engine> = steps
            .iter()
            .filter_map(|step| Engine::of(step, project))
            .collect();
        selected.sort();
        selected.dedup();
        if object.is_empty() || selected.is_empty() {
            return Ok(Self::default());
        }
        let grouped: Vec<(Engine, &serde_json::Value)> = if selected.len() == 1
            && !object.keys().any(|key| Engine::parse(key).is_some())
        {
            vec![(selected[0], value)]
        } else {
            let names = selected
                .iter()
                .map(|engine| engine.name())
                .collect::<Vec<_>>();
            let mut grouped = Vec::new();
            for (key, options) in object {
                match (Engine::parse(key), options.is_object()) {
                    (Some(engine), true) => grouped.push((engine, options)),
                    _ => anyhow::bail!(
                        "Supply --args-engine as a JSON object of option objects, one per engine. Selected engines: {}.",
                        names.join(", ")
                    ),
                }
            }
            grouped
        };
        let mut resolved = std::collections::BTreeMap::new();
        for (engine, options) in grouped {
            if selected.contains(&engine) {
                resolved.insert(engine, Self::options(engine, options)?);
            }
        }
        Ok(Self(resolved))
    }

    fn options(engine: Engine, value: &serde_json::Value) -> anyhow::Result<EngineOptions> {
        let mut options = EngineOptions::default();
        for (key, value) in value.as_object().expect("grouped options are objects") {
            anyhow::ensure!(
                engine.allowed().contains(&key.as_str()),
                "--args-engine option '{key}' is not supported for {}; supported: {}",
                engine.name(),
                if engine.allowed().is_empty() {
                    "none".to_owned()
                } else {
                    engine.allowed().join(", ")
                }
            );
            let name = engine.name();
            match key.as_str() {
                "quiet" => {
                    options.quiet = value.as_bool().ok_or_else(|| {
                        anyhow::anyhow!("--args-engine {name}.quiet must be true or false")
                    })?;
                }
                "profile" => {
                    let names = match value {
                        serde_json::Value::String(profile) => vec![profile.clone()],
                        serde_json::Value::Array(items) => items
                            .iter()
                            .map(|item| item.as_str().map(str::to_owned))
                            .collect::<Option<Vec<_>>>()
                            .unwrap_or_default(),
                        _ => Vec::new(),
                    };
                    anyhow::ensure!(
                        !names.is_empty()
                            && names.iter().all(|profile| {
                                !profile.is_empty()
                                    && profile
                                        .chars()
                                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                            }),
                        "--args-engine {name}.profile must be a profile name or a nonempty list of names (letters, digits, '_' or '-')"
                    );
                    options.profile = Some(names);
                }
                _ => {
                    options.params = Some(value.as_object().cloned().ok_or_else(|| {
                        anyhow::anyhow!(
                            "--args-engine {name}.{key} must be an object of named values"
                        )
                    })?);
                }
            }
        }
        Ok(options)
    }

    /// Options for the engine running `step`, if any were given.
    pub fn for_step(&self, step: &Step, project: Option<ProjectEngine>) -> Option<&EngineOptions> {
        Engine::of(step, project).and_then(|engine| self.0.get(&engine))
    }

    /// Profiles given for the build's Quarto engine. A build uses at most one:
    /// with a Quarto project every `.qmd` belongs to it.
    pub fn quarto_profile(&self) -> Option<&[String]> {
        [Engine::QuartoProject, Engine::QuartoDocument]
            .iter()
            .find_map(|engine| self.0.get(engine)?.profile.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(names: &[&str]) -> Vec<Utf8PathBuf> {
        names.iter().map(Utf8PathBuf::from).collect()
    }

    fn run(name: &str) -> Step {
        Step::Run(name.into())
    }

    #[test]
    fn project_renders_at_its_last_selected_document() {
        // SATVILab/projr tests/testthat/test-build-engines.R:1-36.
        let selected = files(&["b.R", "index.Rmd", "a.R", "chapter.Rmd", "a.qmd"]);
        assert_eq!(
            plan(&selected, true, Some(ProjectEngine::Bookdown)),
            vec![run("b.R"), run("a.R"), Step::Project, run("a.qmd")]
        );
    }

    #[test]
    fn automatic_project_runs_first_then_scripts() {
        assert_eq!(
            plan(&files(&["a.R", "b.R"]), false, Some(ProjectEngine::Quarto)),
            vec![Step::Project, run("a.R"), run("b.R")]
        );
        assert_eq!(
            plan(&[], false, Some(ProjectEngine::Bookdown)),
            vec![Step::Project]
        );
    }

    #[test]
    fn selections_without_project_documents_keep_their_order() {
        let selected = files(&["z.qmd", "a.R", "a.Rmd"]);
        assert_eq!(
            plan(&selected, true, None),
            vec![run("z.qmd"), run("a.R"), run("a.Rmd")]
        );
        // A Quarto project with only standalone R Markdown selected does not render.
        assert_eq!(
            plan(&files(&["a.Rmd", "b.R"]), true, Some(ProjectEngine::Quarto)),
            vec![run("a.Rmd"), run("b.R")]
        );
    }

    #[test]
    fn engine_options_follow_projr_grouping_rules() {
        use serde_json::json;
        let mixed = [run("a.R"), Step::Project, run("x.Rmd")];
        let quarto = Some(ProjectEngine::Quarto);
        // Ungrouped options need exactly one selected engine.
        assert!(EngineArgs::resolve(&json!({"quiet": true}), &mixed, quarto).is_err());
        let args = EngineArgs::resolve(
            &json!({
                "quarto_project": {"profile": ["print", "a4"]},
                "rmd": {"quiet": true, "params": {"n": 2}},
                "bookdown": {"quiet": true}
            }),
            &mixed,
            quarto,
        )
        .unwrap();
        assert_eq!(args.quarto_profile().unwrap(), ["print", "a4"]);
        let rmd = args.for_step(&mixed[2], quarto).unwrap();
        assert!(rmd.quiet && rmd.params.as_ref().unwrap()["n"] == 2);
        assert!(args.for_step(&mixed[0], quarto).is_none());
        // Unselected engines are ignored; unknown names and options fail.
        let unused = json!({"quarto_document": {"profile": "p"}});
        assert!(
            EngineArgs::resolve(&unused, &mixed, quarto)
                .unwrap()
                .0
                .is_empty()
        );
        for bad in [
            json!({"python": {}}),
            json!({"rmd": true}),
            json!({"rmd": {"output_file": "x.html"}}),
            json!({"quarto_project": {"quarto_args": ["--to", "pdf"]}}),
            json!({"quarto_project": {"profile": "a b"}}),
            json!({"r": {"quiet": true}}),
            json!(["quiet"]),
        ] {
            assert!(EngineArgs::resolve(&bad, &mixed, quarto).is_err(), "{bad}");
        }
        // No selected engines: options are ignored, as in projr.
        let none = EngineArgs::resolve(&json!({"quiet": true}), &[run("a.py")], None).unwrap();
        assert!(none.0.is_empty());
    }

    #[test]
    fn document_ownership_follows_the_project_type() {
        assert!(ProjectEngine::Bookdown.owns(Utf8Path::new("x.rmd")));
        assert!(!ProjectEngine::Bookdown.owns(Utf8Path::new("x.qmd")));
        assert!(is_document(Utf8Path::new("x.rmd")));
        assert!(!is_document(Utf8Path::new("x.py")));
    }
}
