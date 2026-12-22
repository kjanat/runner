//! GNU Make, build automation via `Makefile`.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::Path;
use std::process::Stdio;

use anyhow::Context as _;

use super::files;

/// Configuration filenames in lookup order.
pub const FILENAMES: &[&str] = &["GNUmakefile", "makefile", "Makefile"];
const EVALUATE_MAKEFILE_ENV: &str = "RUNNER_MAKE_EVALUATE";
const SPECIAL_TARGETS: &[&str] = &[
    ".PHONY",
    ".SUFFIXES",
    ".DEFAULT",
    ".PRECIOUS",
    ".INTERMEDIATE",
    ".NOTINTERMEDIATE",
    ".SECONDARY",
    ".SECONDEXPANSION",
    ".DELETE_ON_ERROR",
    ".SILENT",
    ".IGNORE",
    ".LOW_RESOLUTION_TIME",
    ".EXPORT_ALL_VARIABLES",
    ".NOTPARALLEL",
    ".ONESHELL",
    ".POSIX",
];

/// Detected via `Makefile`, `GNUmakefile`, or `makefile`.
#[must_use]
pub fn detect(dir: &Path) -> bool {
    FILENAMES.iter().any(|n| dir.join(n).exists())
}

/// Expanded Make targets and any diagnostic from falling back to source text.
struct MakeTasks {
    tasks: Vec<(String, Option<String>)>,
    degraded: Option<String>,
}

/// Ask GNU make for its expanded target database, preserving source comments.
///
/// The final makefile deliberately stops parsing, before make can remake an
/// included makefile or run any goal (including recursive `+` recipes). Make
/// still evaluates parse-time functions such as `$(shell ...)` and `$(file ...)`.
fn extract_tasks(dir: &Path, evaluate: bool) -> anyhow::Result<MakeTasks> {
    let Some(path) = files::find_first(dir, FILENAMES) else {
        return Ok(MakeTasks {
            tasks: vec![],
            degraded: None,
        });
    };
    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let source = extract_tasks_from_source(&content);
    let program = evaluate
        .then(|| runner_core::probe_with("make", &[]))
        .flatten();
    Ok(expanded_tasks(dir, &path, source, program.as_deref()))
}

fn expanded_tasks(
    dir: &Path,
    path: &Path,
    source: Vec<(String, Option<String>)>,
    program: Option<&Path>,
) -> MakeTasks {
    let Some(program) = program else {
        return MakeTasks {
            tasks: source,
            degraded: None,
        };
    };
    match query_database(dir, path, program) {
        Ok(mut names) => {
            // This query has no requested goals or command-line variable assignments.
            // A missing literal target may be enabled only for the actual invocation.
            let mut tasks = source;
            for (name, _) in &tasks {
                names.remove(name);
            }
            let mut generated: Vec<_> = names.into_iter().collect();
            generated.sort_unstable();
            tasks.extend(generated.into_iter().map(|name| (name, None)));
            MakeTasks {
                tasks,
                degraded: None,
            }
        }
        Err(error) => MakeTasks {
            tasks: source,
            degraded: Some(format!(
                "make target discovery fell back to source text: {error:#}"
            )),
        },
    }
}

fn query_database(dir: &Path, path: &Path, program: &Path) -> anyhow::Result<HashSet<String>> {
    // An intentional parse error is essential: -q/-n alone still allow make
    // to regenerate missing includes and execute recursive recipes. GNU make
    // prints the database on this exit path, after all the user's input was
    // expanded but before the remake phase. A real parse error never reaches
    // this marker, so an incomplete database is not accepted as authoritative.
    let marker = format!("__runner_make_database_complete_{}__", std::process::id());
    let mut child = std::process::Command::new(program)
        .args(["--print-data-base", "--question", "--no-print-directory"])
        .arg("--file")
        .arg(path.strip_prefix(dir).unwrap_or(path))
        .args(["--file", "-"])
        .env("LC_ALL", "C")
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not start make's database query")?;
    if let Some(mut input) = child.stdin.take() {
        // A parser failure can close stdin early; wait and report its actual
        // diagnostic below rather than losing the child or the useful error.
        let _ = writeln!(input, "$(error {marker})");
    }
    let output = child
        .wait_with_output()
        .context("make's database query failed")?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    anyhow::ensure!(
        output.status.code() == Some(2) && stderr.contains(&format!("*** {marker}.  Stop.")),
        "make did not finish reading its input ({}): {}",
        output.status,
        stderr.trim()
    );
    let stdout = std::str::from_utf8(&output.stdout).context("make's database is not UTF-8")?;
    parse_database(stdout)
}

fn parse_database(output: &str) -> anyhow::Result<HashSet<String>> {
    let (_, files) = output
        .split_once("\n# Files\n")
        .context("make did not print its target database")?;
    let (files, _) = files
        .split_once("\n# files hash-table stats:")
        .context("make's target database was incomplete")?;
    let mut names = HashSet::new();
    let mut not_target = false;
    let mut in_recipe = false;
    for line in files.lines() {
        if line.is_empty() {
            not_target = false;
            in_recipe = false;
            continue;
        }
        if in_recipe {
            continue;
        }
        if line.starts_with("#  recipe to execute (") {
            // Recipes can use a non-tab prefix. Make prints them last in each record.
            in_recipe = true;
        } else if line == "# Not a target:" {
            not_target = true;
        } else if !line.starts_with(['#', '\t', ' ']) {
            if !not_target && let Some(colon) = rule_colon(line) {
                let name = line[..colon].trim();
                if visible_target(name) {
                    names.insert(name.to_owned());
                }
            }
            not_target = false;
        }
    }
    Ok(names)
}

/// Parse literal Makefile targets, capturing `## Doc comment` descriptions.
///
/// Extracts lines matching `target:` while skipping recipe lines (tab-
/// indented), special targets (`.PHONY` etc.), variable assignments (`:=`,
/// `:::=`), and pattern rules (`%`). Both self-documenting idioms are
/// supported: a `## comment` line immediately before a target, and the
/// inline `target: deps ## comment` form (the one `grep -E '.*?## '`
/// help targets are built on); the preceding-line form wins when both
/// are present. A target header appearing twice (legal in make) yields
/// one row; a later duplicate can still contribute the description if
/// the first occurrence had none.
fn extract_tasks_from_source(content: &str) -> Vec<(String, Option<String>)> {
    let mut targets: Vec<(String, Option<String>)> = Vec::new();
    let mut index_by_name: HashMap<String, usize> = HashMap::new();
    let mut last_doc: Option<String> = None;
    let mut defines = 0_usize;
    for line in content.lines() {
        if line.starts_with('\t') {
            last_doc = None;
            continue;
        }
        let word = line.split_whitespace().next().unwrap_or_default();
        if word == "define" {
            defines += 1;
        } else if word == "endef" {
            defines = defines.saturating_sub(1);
            last_doc = None;
            continue;
        }
        if defines > 0 || matches!(word, "include" | "-include" | "sinclude") {
            last_doc = None;
            continue;
        }
        if let Some(comment) = line.strip_prefix("##") {
            last_doc = Some(comment.trim().to_string());
            continue;
        }
        if line.starts_with(' ') || line.starts_with('#') {
            last_doc = None;
            continue;
        }
        let Some(colon) = rule_colon(line) else {
            last_doc = None;
            continue;
        };
        let after = &line[colon..];
        if after.starts_with("::=") || after.starts_with(":=") || after.starts_with(":::=") {
            last_doc = None;
            continue;
        }
        let target = line[..colon].trim();
        if SPECIAL_TARGETS.contains(&target) || is_suffix_rule(target) {
            last_doc = None;
            continue;
        }
        let names = literal_names(target);
        if !names.is_empty() {
            let inline_doc = after
                .find("##")
                .map(|at| after[at + 2..].trim().to_string())
                .filter(|doc| !doc.is_empty());
            let doc = last_doc.take().filter(|d| !d.is_empty()).or(inline_doc);
            for name in names {
                if let Some(&at) = index_by_name.get(name) {
                    if targets[at].1.is_none() {
                        targets[at].1.clone_from(&doc);
                    }
                } else {
                    index_by_name.insert(name.to_string(), targets.len());
                    targets.push((name.to_string(), doc.clone()));
                }
            }
        }
        last_doc = None;
    }
    targets
}

fn visible_target(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['$', '%'])
        && !SPECIAL_TARGETS.contains(&name)
        && !is_suffix_rule(name)
}

/// Characters outside variable references and backslash escapes.
fn outer_chars(line: &str) -> impl Iterator<Item = (usize, char)> {
    let mut closing = Vec::new();
    let mut chars = line.char_indices().peekable();
    std::iter::from_fn(move || {
        while let Some((index, character)) = chars.next() {
            if character == '\\' {
                chars.next();
            } else if character == '$' {
                if let Some(&(_, opener @ ('(' | '{'))) = chars.peek() {
                    closing.push(if opener == '(' { ')' } else { '}' });
                    chars.next();
                }
            } else if closing.last() == Some(&character) {
                closing.pop();
            } else if closing.is_empty() {
                return Some((index, character));
            }
        }
        None
    })
}

/// The first rule separator outside a variable reference or comment.
fn rule_colon(line: &str) -> Option<usize> {
    for (index, character) in outer_chars(line) {
        match character {
            ':' => return Some(index),
            '#' | '=' => return None,
            _ => {}
        }
    }
    None
}

fn literal_names(target: &str) -> Vec<&str> {
    let mut start = 0;
    let mut names = Vec::new();
    for (at, ch) in outer_chars(target).filter(|(_, ch)| ch.is_whitespace()) {
        let name = &target[start..at];
        if visible_target(name) {
            names.push(name);
        }
        start = at + ch.len_utf8();
    }
    let last = &target[start..];
    if visible_target(last) {
        names.push(last);
    }
    names
}

fn is_suffix_rule(target: &str) -> bool {
    target.starts_with('.') && target[1..].contains('.')
}

/// The first forwarded word make would not treat as a variable assignment.
///
/// GNU make has no recipe-argument passthrough: a word after the goal is
/// either one of make's own options or another goal. A variable assignment
/// is the one form that reaches the recipe, through `$(NAME)`.
pub fn first_non_assignment(args: &[String]) -> Option<&str> {
    args.iter()
        .map(String::as_str)
        .find(|arg| !is_assignment(arg))
}

/// GNU make's command-line assignment grammar: `NAME` followed by `=`,
/// `:=`, `::=`, `:::=`, `+=`, `?=` or `!=`, where the name is any run of
/// characters without whitespace, `:`, `#` or `=`.
fn is_assignment(arg: &str) -> bool {
    let Some((lhs, _)) = arg.split_once('=') else {
        return false;
    };
    let name = lhs
        .strip_suffix(['+', '?', '!'])
        .unwrap_or_else(|| lhs.trim_end_matches(':'));
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains([':', '#'])
        && !name.chars().any(char::is_whitespace)
}

/// Tasks declared by this provider in its observed scope.
///
/// # Errors
/// Returns a warning when the source or the provider query cannot be read.
pub fn tasks(
    present: &runner_core::Present,
    tree: &runner_core::Tree,
) -> Result<runner_core::Extracted, runner_core::Warning> {
    let root = runner_core::plan::scope_dir(tree, &present.scope);
    // A setting inside the project would let the Makefile author grant trust.
    let evaluate = std::env::var_os(EVALUATE_MAKEFILE_ENV).as_deref() == Some("1".as_ref());
    let extracted = extract_tasks(&root, evaluate)
        .map_err(|e| runner_core::Warning::about(present.provider, format!("{e:#}")))?;
    let mut result: runner_core::Extracted = extracted
        .tasks
        .into_iter()
        .map(|(name, description)| super::task(present, name, description))
        .collect::<Vec<_>>()
        .into();
    if let Some(message) = extracted.degraded {
        result
            .warnings
            .push(runner_core::Warning::about(present.provider, message));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::test_support::TempDir;
    use std::fs;

    fn gnu_make() -> Option<std::path::PathBuf> {
        let path = runner_core::probe_with("make", &[])?;
        let version = std::process::Command::new(&path)
            .arg("--version")
            .output()
            .ok()?;
        String::from_utf8_lossy(&version.stdout)
            .starts_with("GNU Make")
            .then_some(path)
    }

    #[test]
    fn source_parser_ignores_include_directives_assignments_and_define_bodies() {
        let source = "SRCS := a.c b.c\nOBJS := $(SRCS:.c=.o)\ninclude $(OBJS:.o=.d)\n-include \
                      ${OBJS:.o=.d}\nsinclude $(call deps,$(OBJS:.o=.d))\n$(OBJS:.o=.d)\ndefine \
                      target\nhello-$1:\n\t@echo hello\nendef\n$(eval $(call \
                      target,world))\nplain: ## A literal target\n\t@echo plain\n";
        assert_eq!(
            extract_tasks_from_source(source),
            [("plain".into(), Some("A literal target".into()))]
        );
        assert_eq!(rule_colon("$(NAMES:old=new): deps"), Some(16));
        assert_eq!(rule_colon("${NAMES:old=new}: deps"), Some(16));
        assert_eq!(
            literal_names("literal $(if $(x),generated) another"),
            ["literal", "another"]
        );
    }

    #[test]
    fn recipe_lines_do_not_change_define_depth() {
        let source = "define outer\n\tendef\ndefine nested\n\tdefine ignored\nendef\nendef\n## \
                      Build\nbuild:\n";
        assert_eq!(
            extract_tasks_from_source(source),
            [("build".into(), Some("Build".into()))]
        );
    }

    #[test]
    fn default_discovery_does_not_evaluate_makefiles() {
        let dir = TempDir::new("make-literal-only");
        fs::write(
            dir.path().join("Makefile"),
            "plain:\n$(error discovery must not evaluate this)\n",
        )
        .unwrap();
        let tasks = extract_tasks(dir.path(), false).unwrap();
        assert_eq!(tasks.tasks, [("plain".into(), None)]);
        assert!(tasks.degraded.is_none());
    }

    #[test]
    fn database_excludes_prerequisite_only_and_pattern_records() {
        let db = "# GNU Make\n# Files\n\n# Not a target:\ndep.c:\n# metadata\n\n.PHONY: build\n# \
                  metadata\n\nbuild: dep.c\n# metadata\n\n%.o: %.c\n# metadata\n\n# files \
                  hash-table stats:\n";
        let names = parse_database(db).unwrap();
        assert_eq!(names, HashSet::from(["build".to_owned()]));
    }

    #[test]
    fn expanded_database_finds_eval_targets_and_includes_with_source_descriptions() {
        let Some(make) = gnu_make() else {
            return;
        };
        let dir = TempDir::new("make-expanded");
        let path = dir.path().join("Makefile");
        fs::write(
            &path,
            "define target\n.PHONY: hello-$1\nhello-$1:\n\t@echo hello $1\nendef\n$(eval $(call \
             target,world))\ninclude included.mk\nifeq (yes,no)\ninactive:\nendif\nplain: ## \
             Plain task\n\t@echo plain\nbuiltin-$(if $(filter undefined,$(origin CC)),no,yes):\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("included.mk"),
            "included:\n\t@echo included\n",
        )
        .unwrap();
        let source = extract_tasks_from_source(&fs::read_to_string(&path).unwrap());
        let tasks = expanded_tasks(dir.path(), &path, source, Some(&make));
        assert!(tasks.degraded.is_none(), "{:?}", tasks.degraded);
        assert_eq!(
            tasks.tasks,
            [
                ("inactive".into(), None),
                ("plain".into(), Some("Plain task".into())),
                ("builtin-yes".into(), None),
                ("hello-world".into(), None),
                ("included".into(), None),
            ]
        );
    }

    #[test]
    fn database_query_accepts_a_relative_working_directory() {
        let Some(make) = gnu_make() else {
            return;
        };
        let temp = tempfile::tempdir_in(".").unwrap();
        let dir = Path::new(temp.path().file_name().unwrap());
        let path = dir.join("Makefile");
        fs::write(&path, "include included.mk\n").unwrap();
        fs::write(dir.join("included.mk"), "included:\n").unwrap();
        assert!(
            query_database(dir, &path, &make)
                .unwrap()
                .contains("included")
        );
    }

    #[test]
    fn database_query_ignores_recipes_with_custom_prefixes() {
        let Some(make) = gnu_make() else {
            return;
        };
        let dir = TempDir::new("make-custom-recipe-prefix");
        let path = dir.path().join("Makefile");
        fs::write(&path, "include included.mk\n").unwrap();
        fs::write(
            dir.path().join("included.mk"),
            ".RECIPEPREFIX = >\nreal:\n>echo phantom: text\n",
        )
        .unwrap();
        let names = query_database(dir.path(), &path, &make).unwrap();
        assert_eq!(names, HashSet::from(["real".to_owned()]));
    }

    #[test]
    fn database_query_never_runs_recipes_or_remakes_present_and_missing_includes() {
        let Some(make) = gnu_make() else {
            return;
        };
        let dir = TempDir::new("make-query-no-recipes");
        let path = dir.path().join("Makefile");
        fs::write(
            dir.path().join("included.mk"),
            "included:\n\t+touch included-recipe\n",
        )
        .unwrap();
        fs::write(
            &path,
            "default:\n\t+touch default-recipe\n\t$(MAKE) recursive\nrecursive:\n\ttouch \
             recursive-recipe\ninclude included.mk\n-include missing.mk\ninclude \
             required.mk\nincluded.mk: FORCE\n\t+touch present-remake\nmissing.mk:\n\t+touch \
             missing-remake\n\t$(MAKE) recursive\nrequired.mk:\n\t+touch \
             required-remake\nFORCE:\n\t+touch force-recipe\n",
        )
        .unwrap();
        let tasks = query_database(dir.path(), &path, &make)
            .expect("database query reaches its stop marker");
        assert!(
            tasks.contains("included") && tasks.contains("default"),
            "{tasks:?}"
        );
        let mut files: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        files.sort();
        assert_eq!(
            files,
            [
                std::ffi::OsString::from("Makefile"),
                std::ffi::OsString::from("included.mk")
            ]
        );
    }

    #[test]
    fn missing_make_uses_the_literal_target_fallback() {
        let dir = TempDir::new("make-unavailable");
        let source = extract_tasks_from_source("-include $(DEPS:.o=.d)\nplain: ## plain task\n");
        let tasks = expanded_tasks(dir.path(), &dir.path().join("Makefile"), source, None);
        assert_eq!(tasks.tasks, [("plain".into(), Some("plain task".into()))]);
        assert!(tasks.degraded.is_none());
    }

    #[test]
    fn real_parse_errors_warn_and_keep_the_literal_target_fallback() {
        let Some(make) = gnu_make() else {
            return;
        };
        let dir = TempDir::new("make-query-error");
        let path = dir.path().join("Makefile");
        let content = "plain:\n\t@echo plain\n$(error broken input)\n";
        fs::write(&path, content).unwrap();
        let tasks = expanded_tasks(
            dir.path(),
            &path,
            extract_tasks_from_source(content),
            Some(&make),
        );
        assert_eq!(tasks.tasks, [("plain".into(), None)]);
        let warning = tasks.degraded.expect("degraded discovery is visible");
        assert!(warning.contains("broken input"), "{warning}");
    }

    #[test]
    fn makefile_selection_matches_gnu_make_precedence() {
        let dir = TempDir::new("make-filenames");
        for (name, task) in [
            ("Makefile", "upper"),
            ("makefile", "lower"),
            ("GNUmakefile", "gnu"),
        ] {
            fs::write(dir.path().join(name), format!("{task}:\n")).unwrap();
        }
        let tasks = extract_tasks(dir.path(), false).unwrap();
        assert_eq!(tasks.tasks, [("gnu".into(), None)]);
    }
    #[test]
    fn extract_tasks_keeps_double_colon_rules() {
        let dir = TempDir::new("make-double-colon");
        fs::write(
            dir.path().join("Makefile"),
            "build::\n\t@echo first\nvalue :::= thing\n",
        )
        .expect("Makefile should be written");

        let tasks =
            extract_tasks_from_source(&fs::read_to_string(dir.path().join("Makefile")).unwrap());
        let names: Vec<&str> = tasks.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["build"]);
    }

    #[test]
    fn extract_tasks_splits_multi_target_rules() {
        let dir = TempDir::new("make-multi-target");
        fs::write(
            dir.path().join("Makefile"),
            "## shared docs\nbuild test:\n\t@echo ok\n",
        )
        .expect("Makefile should be written");

        let tasks =
            extract_tasks_from_source(&fs::read_to_string(dir.path().join("Makefile")).unwrap());
        let names: Vec<&str> = tasks.iter().map(|(n, _)| n.as_str()).collect();
        let docs: Vec<Option<&str>> = tasks.iter().map(|(_, d)| d.as_deref()).collect();

        assert_eq!(names, ["build", "test"]);
        assert_eq!(docs, [Some("shared docs"), Some("shared docs")]);
    }

    #[test]
    fn extract_tasks_keeps_dot_prefixed_targets() {
        let dir = TempDir::new("make-dot-target");
        fs::write(
            dir.path().join("Makefile"),
            ".PHONY: build\n.DELETE_ON_ERROR:\n.NOTPARALLEL:\n.c.o:\n.dev:\n\t@echo hi\n",
        )
        .expect("Makefile should be written");

        let tasks =
            extract_tasks_from_source(&fs::read_to_string(dir.path().join("Makefile")).unwrap());
        let names: Vec<&str> = tasks.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, [".dev"]);
    }

    #[test]
    fn extract_tasks_captures_inline_double_hash_comments() {
        // The dominant self-documenting idiom puts the doc on the target
        // line itself: `build: ## Build the project`. Preceding-line form
        // wins when both are present.
        let dir = TempDir::new("make-inline-comments");
        fs::write(
            dir.path().join("Makefile"),
            "build: deps ## Build the project\n\t@echo build\n## Preceding wins\ntest: ## Inline \
             loses\n\t@echo test\nclean:\n\t@echo clean\n",
        )
        .expect("Makefile should be written");

        let tasks =
            extract_tasks_from_source(&fs::read_to_string(dir.path().join("Makefile")).unwrap());

        assert_eq!(
            tasks,
            [
                ("build".to_string(), Some("Build the project".to_string())),
                ("test".to_string(), Some("Preceding wins".to_string())),
                ("clean".to_string(), None),
            ]
        );
    }

    #[test]
    fn extract_tasks_dedups_repeated_target_headers() {
        // A target header may legally appear twice (e.g. conditional
        // includes appending recipes); list it once, and let a later
        // documented occurrence fill in a missing description.
        let dir = TempDir::new("make-duplicate-targets");
        fs::write(
            dir.path().join("Makefile"),
            "build:\n\t@echo one\nbuild: ## Build the project\n\t@echo two\n",
        )
        .expect("Makefile should be written");

        let tasks =
            extract_tasks_from_source(&fs::read_to_string(dir.path().join("Makefile")).unwrap());

        assert_eq!(
            tasks,
            [("build".to_string(), Some("Build the project".to_string()))]
        );
    }

    #[test]
    fn extract_tasks_captures_double_hash_comments() {
        let dir = TempDir::new("make-comments");
        fs::write(
            dir.path().join("Makefile"),
            "## Build the project\nbuild:\n\t@echo build\n\n## Run the test suite\ntest:\n\t@echo \
             test\n\nclean:\n\t@echo clean\n",
        )
        .expect("Makefile should be written");

        let tasks =
            extract_tasks_from_source(&fs::read_to_string(dir.path().join("Makefile")).unwrap());

        assert_eq!(
            tasks,
            [
                ("build".to_string(), Some("Build the project".to_string())),
                ("test".to_string(), Some("Run the test suite".to_string())),
                ("clean".to_string(), None),
            ]
        );
    }
}

#[cfg(test)]
mod first_non_assignment_tests {

    #[test]
    fn variable_assignments_pass_and_anything_else_is_named() {
        use super::first_non_assignment;
        let ok = [String::from("CC=clang"), String::from("ARGS=-run TestFoo")];
        assert_eq!(first_non_assignment(&ok), None);
        let flag = [String::from("CC=clang"), String::from("--help")];
        assert_eq!(first_non_assignment(&flag), Some("--help"));
        let goal = [String::from("clean")];
        assert_eq!(first_non_assignment(&goal), Some("clean"));
        let odd = [String::from("1X=y"), String::from("=y")];
        assert_eq!(first_non_assignment(&odd), Some("=y"));
        let forms = [
            String::from("CFLAGS+=-g"),
            String::from("CC:=clang"),
            String::from("V::=1"),
            String::from("W:::=1"),
            String::from("DEBUG?=1"),
            String::from("REV!=git rev-parse HEAD"),
            String::from("foo-bar=1"),
        ];
        assert_eq!(first_non_assignment(&forms), None);
        let option = [String::from("-j=4")];
        assert_eq!(first_non_assignment(&option), Some("-j=4"));
        let spaced = [String::from("A B=1")];
        assert_eq!(first_non_assignment(&spaced), Some("A B=1"));
    }
}
