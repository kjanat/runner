//! Cargo `[alias]` table, surfaces user-defined and built-in aliases from
//! the hierarchical `.cargo/config.toml` chain as runnable tasks.
//!
//! Cargo probes config files from the current directory up to the filesystem
//! root, then `$CARGO_HOME/config.toml`, merging tables with deeper directories
//! taking precedence. A user alias may redefine a built-in alias
//! (`b/c/d/t/r/rm`), and cargo ignores a user alias named after a built-in
//! command (`build`, `test`, ...).
//!
//! Each surfaced task carries the *fully-expanded* command string as its alias
//! target: chains like `recursive_example = "rr --example recursions"` resolve
//! through `rr = "run --release"` to `"run --release --example recursions"` so
//! `runner list` shows what cargo will actually execute.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::Deserialize;

const BUILTINS: &[(&str, &str)] = &[
    ("b", "build"),
    ("c", "check"),
    ("d", "doc"),
    ("t", "test"),
    ("r", "run"),
    ("rm", "remove"),
];

/// Maximum recursion depth when expanding alias chains. Cargo errors on
/// genuine cycles; this guard exists so a malicious or pathological config
/// can't make us spin.
const MAX_EXPANSION_DEPTH: usize = 32;

/// One alias as surfaced to the rest of the codebase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedAlias {
    /// The alias name (the cargo subcommand a user types after `cargo `).
    pub name: String,
    /// Fully recursion-expanded token list, suitable for display as
    /// `cargo {tokens...}`. Empty array forms (which cargo would reject)
    /// are filtered out before this point.
    pub expansion: Vec<String>,
    /// The config that declares this alias, before recursive expansion.
    /// Implicit Cargo aliases and built-in commands have no declaring config.
    pub source: Option<PathBuf>,
}

#[derive(Debug)]
struct AliasDefinition {
    tokens: Vec<String>,
    source: Option<PathBuf>,
}

impl ExtractedAlias {
    /// Render the expansion as a shell-quoted string for alias targets, so
    /// whitespace-bearing tokens round-trip with `tokenize`.
    pub fn display_command(&self) -> String {
        shlex::try_join(self.expansion.iter().map(String::as_str))
            .unwrap_or_else(|_| self.expansion.join(" "))
    }
}

/// Discover every `.cargo/config{,.toml}` that applies to `start`, in the
/// order cargo would consult them: deepest directory first, then ancestors,
/// then `$CARGO_HOME/config{,.toml}`.
///
/// When both extensioned and non-extensioned forms exist in the same
/// `.cargo/` directory, cargo prefers the file *without* the extension; we
/// mirror that.
pub(crate) fn find_configs(start: &Path) -> Vec<PathBuf> {
    let mut configs = Vec::new();

    for ancestor in start.ancestors() {
        if let Some(path) = pick_config_in(&ancestor.join(".cargo")) {
            configs.push(path);
        }
    }

    if let Some(home) = cargo_home()
        && let Some(path) = pick_config_in(&home)
    {
        // Don't double-list when CARGO_HOME happens to live inside the
        // ancestor walk (e.g. a project under `~`).
        if !configs.iter().any(|existing| existing == &path) {
            configs.push(path);
        }
    }

    configs
}

/// Picks `<dir>/config` if present, else `<dir>/config.toml`, else nothing.
/// Mirrors cargo's "no-extension wins when both exist" rule.
fn pick_config_in(dir: &Path) -> Option<PathBuf> {
    let no_ext = dir.join("config");
    if no_ext.is_file() {
        return Some(no_ext);
    }
    let with_ext = dir.join("config.toml");
    with_ext.is_file().then_some(with_ext)
}

/// Resolve `$CARGO_HOME`, falling back to the platform default
/// (`~/.cargo`) when unset.
fn cargo_home() -> Option<PathBuf> {
    let home = std::env::var_os("CARGO_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".cargo")))?;
    // `absolute` alone retains `..`, which could make an external home
    // look like a child of the project during source-origin comparisons.
    Some(home.canonicalize().unwrap_or(home))
}

/// Extract merged + recursion-expanded aliases starting at `dir`.
///
/// Applies cargo's merge rules: deeper > shallower > home > built-in aliases,
/// and built-in commands are never redefined.
pub(crate) fn extract_tasks(dir: &Path) -> anyhow::Result<Vec<ExtractedAlias>> {
    let configs = find_configs(dir);
    let raw = merge_alias_tables(&configs)?;
    Ok(expand_all(&raw))
}

/// The file that represents the cargo-aliases source for `root`.
///
/// The deepest applicable `.cargo/config{,.toml}` if one exists, otherwise
/// `<root>/Cargo.toml` so built-ins-only projects still anchor at a real
/// file.
#[must_use]
pub fn find_anchor(root: &Path) -> Option<PathBuf> {
    find_configs(root).into_iter().next().or_else(|| {
        let cargo_toml = root.join("Cargo.toml");
        cargo_toml.is_file().then_some(cargo_toml)
    })
}

fn find_local_anchor(dir: &Path) -> Option<PathBuf> {
    find_configs(dir)
        .into_iter()
        .find(|config| config.starts_with(dir))
        .or_else(|| {
            let cargo_toml = dir.join("Cargo.toml");
            cargo_toml.is_file().then_some(cargo_toml)
        })
}

fn is_cargo_default(alias: &ExtractedAlias) -> bool {
    BUILTINS.iter().any(|(short, canonical)| {
        alias.expansion == [*canonical] && (alias.name == *short || alias.name == *canonical)
    })
}

/// Read every config in `paths` (in cargo's discovery order: deepest first)
/// and produce a single alias table where deeper entries win, built-in
/// aliases fill names no user alias takes, and built-in commands stay
/// themselves.
fn merge_alias_tables(paths: &[PathBuf]) -> anyhow::Result<HashMap<String, AliasDefinition>> {
    let mut merged = HashMap::new();

    // Walk shallow → deep so deeper writes overwrite shallower ones.
    for path in paths.iter().rev() {
        let aliases =
            read_alias_table(path).with_context(|| format!("reading {}", path.display()))?;
        for (name, value) in aliases {
            let Some(tokens) = tokenize(&value) else {
                anyhow::bail!(
                    "cargo alias `{name}` in {} is unparseable or empty",
                    path.display()
                );
            };
            merged.insert(
                name,
                AliasDefinition {
                    tokens,
                    source: Some(path.clone()),
                },
            );
        }
    }

    for (name, expansion) in BUILTINS {
        merged
            .entry((*name).to_string())
            .or_insert_with(|| AliasDefinition {
                tokens: vec![(*expansion).to_string()],
                source: None,
            });
    }

    for (_, canonical) in BUILTINS {
        merged.insert(
            (*canonical).to_string(),
            AliasDefinition {
                tokens: vec![(*canonical).to_string()],
                source: None,
            },
        );
    }

    Ok(merged)
}

#[derive(Deserialize)]
struct ConfigDoc {
    #[serde(default)]
    alias: HashMap<String, AliasValue>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AliasValue {
    Str(String),
    Arr(Vec<String>),
}

fn read_alias_table(path: &Path) -> anyhow::Result<HashMap<String, AliasValue>> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let doc: ConfigDoc =
        toml::from_str(&content).with_context(|| format!("failed to parse {}", path.display()))?;
    Ok(doc.alias)
}

/// Convert one alias value into its token list. String form gets shell-style
/// splitting via `shlex` so `["command list"]` survives quoting; array form
/// passes through verbatim.
fn tokenize(value: &AliasValue) -> Option<Vec<String>> {
    match value {
        AliasValue::Arr(tokens) => (!tokens.is_empty()).then(|| tokens.clone()),
        AliasValue::Str(raw) => {
            let split = shlex::split(raw)?;
            (!split.is_empty()).then_some(split)
        }
    }
}

/// Expand every alias's head token recursively until it bottoms out at a
/// non-alias or hits the cycle/depth guard. Returns sorted by name.
fn expand_all(map: &HashMap<String, AliasDefinition>) -> Vec<ExtractedAlias> {
    let mut out: Vec<ExtractedAlias> = map
        .iter()
        .map(|(name, definition)| ExtractedAlias {
            name: name.clone(),
            expansion: expand_chain(definition.tokens.clone(), map),
            source: definition.source.clone(),
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn expand_chain(mut tokens: Vec<String>, map: &HashMap<String, AliasDefinition>) -> Vec<String> {
    let mut visited: HashSet<String> = HashSet::new();
    for _ in 0..MAX_EXPANSION_DEPTH {
        let Some(head) = tokens.first().cloned() else {
            return tokens;
        };
        let Some(definition) = map.get(&head) else {
            return tokens;
        };
        // Canonical subcommands are self-entries (`run → [run]`), so the
        // cycle guard, not the Some() check, terminates them: the head
        // is revisited on the next pass and we bail with the expansion so
        // far. Genuine alias cycles bottom out the same way.
        if !visited.insert(head) {
            return tokens;
        }
        let mut next = definition.tokens.clone();
        next.extend(tokens.drain(1..));
        tokens = next;
    }
    tokens
}

/// Tasks available in the observed project scope.
///
/// # Errors
/// Reports errors reading task sources.
pub fn tasks(
    present: &runner_core::Present,
    tree: &runner_core::Tree,
) -> Result<runner_core::Extracted, runner_core::Warning> {
    let root = runner_core::plan::scope_dir(tree, &present.scope);
    let warn = |e: anyhow::Error| runner_core::Warning::about(present.provider, format!("{e:#}"));
    let extracted = extract_tasks(&root).map_err(warn)?;
    let anchor = find_local_anchor(&root);
    Ok(extracted
        .into_iter()
        .filter(|entry| {
            present.scope == runner_core::Scope::Root
                || is_cargo_default(entry)
                || entry
                    .source
                    .as_ref()
                    .is_none_or(|source| source.starts_with(&root))
        })
        .map(|entry| {
            let expansion = entry.display_command();
            let mut task = super::task(present, entry.name, None);
            task.alias_of = (expansion != task.name).then_some(expansion);
            task.detail.source = entry.source.or_else(|| anchor.clone());
            task
        })
        .collect::<Vec<_>>()
        .into())
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::test_support::TempDir;
    use std::fs;
    #[test]
    fn pick_config_prefers_no_extension_when_both_present() {
        let dir = TempDir::new("cargo-aliases-pick");
        fs::create_dir_all(dir.path().join(".cargo")).unwrap();
        fs::write(
            dir.path().join(".cargo").join("config"),
            "[alias]\nx = \"build\"\n",
        )
        .unwrap();
        fs::write(
            dir.path().join(".cargo").join("config.toml"),
            "[alias]\ny = \"build\"\n",
        )
        .unwrap();

        let picked = pick_config_in(&dir.path().join(".cargo")).expect("config should resolve");

        assert!(picked.ends_with("config"));
        assert!(!picked.to_string_lossy().ends_with(".toml"));
    }

    #[test]
    fn find_configs_walks_up_from_nested_dir() {
        let dir = TempDir::new("cargo-aliases-walk");
        let nested = dir.path().join("a").join("b");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(dir.path().join(".cargo")).unwrap();
        fs::write(dir.path().join(".cargo").join("config.toml"), "").unwrap();
        fs::create_dir_all(nested.join(".cargo")).unwrap();
        fs::write(nested.join(".cargo").join("config.toml"), "").unwrap();

        let configs = find_configs(&nested);
        let names: Vec<_> = configs
            .iter()
            .map(|p| p.parent().unwrap().parent().unwrap().to_path_buf())
            .collect();

        // Deepest first: nested dir's `.cargo` should appear before the
        // ancestor's.
        assert!(names[0].ends_with("b"));
        assert!(names.iter().any(|p| p == dir.path()));
    }

    #[test]
    fn tokenize_string_form_handles_quoted_args() {
        let tokens = tokenize(&AliasValue::Str("run -- \"a b\"".into())).unwrap();
        assert_eq!(tokens, ["run", "--", "a b"]);
    }

    #[test]
    fn tokenize_array_form_passes_through_verbatim() {
        let tokens = tokenize(&AliasValue::Arr(vec!["run".into(), "--release".into()])).unwrap();
        assert_eq!(tokens, ["run", "--release"]);
    }

    #[test]
    fn tokenize_rejects_empty_values() {
        assert!(tokenize(&AliasValue::Str(String::new())).is_none());
        assert!(tokenize(&AliasValue::Arr(Vec::new())).is_none());
    }

    #[test]
    fn a_user_alias_redefines_a_builtin_alias_but_never_a_builtin_command() {
        let dir = TempDir::new("cargo-aliases-builtin-override");
        fs::create_dir_all(dir.path().join(".cargo")).unwrap();
        fs::write(
            dir.path().join(".cargo").join("config.toml"),
            "[alias]\nb = \"check\"\ntest = \"check\"\n",
        )
        .unwrap();

        let merged = merge_alias_tables(&[dir.path().join(".cargo").join("config.toml")]).unwrap();

        assert_eq!(merged["b"].tokens, ["check"]);
        assert_eq!(merged["t"].tokens, ["test"]);
        assert_eq!(merged["test"].tokens, ["test"]);
        assert_eq!(
            merged["b"].source,
            Some(dir.path().join(".cargo/config.toml"))
        );
        assert_eq!(merged["t"].source, None);
        assert_eq!(merged["test"].source, None);
    }

    #[test]
    fn merge_deeper_config_wins_over_ancestor() {
        let dir = TempDir::new("cargo-aliases-deep-wins");
        let nested = dir.path().join("crate");
        fs::create_dir_all(nested.join(".cargo")).unwrap();
        fs::create_dir_all(dir.path().join(".cargo")).unwrap();
        fs::write(
            dir.path().join(".cargo").join("config.toml"),
            "[alias]\nl = \"clippy\"\n",
        )
        .unwrap();
        fs::write(
            nested.join(".cargo").join("config.toml"),
            "[alias]\nl = \"clippy --all-targets\"\n",
        )
        .unwrap();

        let configs = vec![
            nested.join(".cargo").join("config.toml"),
            dir.path().join(".cargo").join("config.toml"),
        ];
        let merged = merge_alias_tables(&configs).unwrap();

        assert_eq!(merged["l"].tokens, ["clippy", "--all-targets"]);
        assert_eq!(merged["l"].source, Some(configs[0].clone()));
    }

    #[test]
    fn expanded_aliases_keep_their_declaring_config() {
        let dir = TempDir::new("cargo-aliases-provenance");
        let project = dir.path().join("project");
        fs::create_dir_all(project.join(".cargo")).unwrap();
        fs::create_dir_all(dir.path().join(".cargo")).unwrap();
        let external = dir.path().join(".cargo/config.toml");
        let local = project.join(".cargo/config.toml");
        fs::write(&external, "[alias]\nlint = 'clippy'\ncheck_all = 'check'\n").unwrap();
        fs::write(
            &local,
            "[alias]\nproject_lint = 'lint --all-targets'\ncheck_all = 'test --workspace'\n",
        )
        .unwrap();

        let aliases = extract_tasks(&project).unwrap();
        let alias = |name| aliases.iter().find(|alias| alias.name == name).unwrap();
        assert_eq!(alias("lint").source.as_ref(), Some(&external));
        assert_eq!(alias("lint").expansion, ["clippy"]);
        assert_eq!(alias("project_lint").source.as_ref(), Some(&local));
        assert_eq!(alias("project_lint").expansion, ["clippy", "--all-targets"]);
        assert_eq!(alias("check_all").source.as_ref(), Some(&local));
        assert_eq!(alias("check_all").expansion, ["test", "--workspace"]);
    }

    #[test]
    fn external_aliases_do_not_supply_the_builtin_anchor() {
        let dir = TempDir::new("cargo-aliases-builtin-anchor");
        let root = dir.path().join("project");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(dir.path().join(".cargo")).unwrap();
        let external = dir.path().join(".cargo/config.toml");
        let manifest = root.join("Cargo.toml");
        fs::write(&external, "[alias]\nlint = 'clippy'\n").unwrap();
        fs::write(&manifest, "[package]\nname = 'project'\n").unwrap();
        let tree = runner_core::Tree {
            cwd: root.clone(),
            root,
            members: vec![],
        };
        let present = runner_core::Present {
            provider: runner_core::ProviderId::Cargo,
            scope: runner_core::Scope::Root,
            version: None,
            bin_dirs: vec![],
            because: vec![],
        };
        let tasks = tasks(&present, &tree).unwrap().tasks;
        let source = |name| {
            tasks
                .iter()
                .find(|task| task.name == name)
                .unwrap()
                .detail
                .source
                .as_ref()
        };
        assert_eq!(source("lint"), Some(&external));
        assert_eq!(source("build"), Some(&manifest));
        assert_eq!(source("b"), Some(&manifest));
    }

    #[test]
    fn expand_chain_resolves_recursive_aliases() {
        let mut map = HashMap::new();
        map.insert(
            "rr".into(),
            AliasDefinition {
                tokens: vec!["run".into(), "--release".into()],
                source: None,
            },
        );
        map.insert(
            "recursive_example".into(),
            AliasDefinition {
                tokens: vec!["rr".into(), "--example".into(), "recursions".into()],
                source: None,
            },
        );

        let expanded = expand_chain(map["recursive_example"].tokens.clone(), &map);

        assert_eq!(expanded, ["run", "--release", "--example", "recursions"]);
    }

    #[test]
    fn expand_chain_breaks_self_referential_cycles() {
        let mut map = HashMap::new();
        map.insert(
            "loop".into(),
            AliasDefinition {
                tokens: vec!["loop".into(), "--flag".into()],
                source: None,
            },
        );

        let expanded = expand_chain(map["loop"].tokens.clone(), &map);

        // First substitution swaps `loop` for itself; the cycle guard kicks
        // in before infinite append. We tolerate whatever finite stop state
        // it reaches as long as it doesn't loop.
        assert!(expanded.iter().any(|t| t == "--flag"));
    }

    #[test]
    fn extract_tasks_surfaces_builtins_even_without_user_aliases() {
        let dir = TempDir::new("cargo-aliases-builtins-only");
        fs::create_dir_all(dir.path().join(".cargo")).unwrap();
        fs::write(dir.path().join(".cargo").join("config.toml"), "").unwrap();

        let tasks = extract_tasks(dir.path()).unwrap();

        for (name, expansion) in BUILTINS {
            let task = tasks
                .iter()
                .find(|t| t.name == *name)
                .unwrap_or_else(|| panic!("built-in {name} should be surfaced"));
            assert_eq!(task.expansion, vec![(*expansion).to_string()]);
        }
    }

    #[test]
    fn display_command_renders_tokens_space_separated() {
        let alias = ExtractedAlias {
            name: "l".into(),
            expansion: vec![
                "clippy".into(),
                "--all-targets".into(),
                "-D".into(),
                "warnings".into(),
            ],
            source: None,
        };

        assert_eq!(alias.display_command(), "clippy --all-targets -D warnings");
    }

    #[test]
    fn display_command_round_trips_whitespace_tokens() {
        let alias = ExtractedAlias {
            name: "x".into(),
            expansion: vec!["run".into(), "--".into(), "a b".into()],
            source: None,
        };

        let rendered = alias.display_command();
        let reparsed = tokenize(&AliasValue::Str(rendered.clone())).unwrap();
        assert_eq!(reparsed, alias.expansion, "rendered: {rendered}");
    }

    #[test]
    fn a_member_lists_builtins_and_its_own_aliases_but_not_the_roots() {
        let dir = TempDir::new("cargo-aliases-member-scope");
        let root = dir.path();
        let member_dir = root.join("crates").join("core");
        fs::create_dir_all(root.join(".cargo")).unwrap();
        fs::write(
            root.join(".cargo").join("config.toml"),
            "[alias]\nb = \"build\"\nbb = \"build\"\nt = \"test --workspace\"\n",
        )
        .unwrap();
        fs::create_dir_all(member_dir.join(".cargo")).unwrap();
        fs::write(
            member_dir.join("Cargo.toml"),
            "[package]\nname = \"core\"\n",
        )
        .unwrap();
        let member = runner_core::Scope::Member {
            name: "core".into(),
            dir: member_dir.clone(),
        };
        let tree = runner_core::Tree {
            cwd: root.to_path_buf(),
            root: root.to_path_buf(),
            members: vec![member.clone()],
        };
        let present = |scope: runner_core::Scope| runner_core::Present {
            provider: runner_core::ProviderId::Cargo,
            scope,
            version: None,
            bin_dirs: vec![],
            because: vec![],
        };
        let names = |scope: runner_core::Scope| -> Vec<String> {
            tasks(&present(scope), &tree)
                .expect("aliases read")
                .tasks
                .into_iter()
                .map(|task| task.name)
                .collect()
        };

        assert!(
            names(runner_core::Scope::Root)
                .iter()
                .any(|name| name == "bb")
        );
        let without_own = names(member.clone());
        assert!(
            !without_own.iter().any(|name| name == "bb"),
            "{without_own:?}"
        );
        assert!(
            without_own.iter().any(|name| name == "test"),
            "{without_own:?}"
        );
        assert!(
            !without_own.iter().any(|name| name == "t"),
            "{without_own:?}"
        );
        assert!(
            without_own.iter().any(|name| name == "b"),
            "{without_own:?}"
        );

        fs::write(
            member_dir.join(".cargo").join("config.toml"),
            "[alias]\nm = \"bb --release\"\n",
        )
        .unwrap();
        let member_tasks = tasks(&present(member), &tree).expect("aliases read").tasks;
        let own = member_tasks
            .iter()
            .find(|task| task.name == "m")
            .expect("member alias listed");
        assert_eq!(own.alias_of.as_deref(), Some("build --release"));
        assert_eq!(
            own.detail.source.as_deref(),
            Some(member_dir.join(".cargo").join("config.toml").as_path())
        );
        assert!(!member_tasks.iter().any(|task| task.name == "bb"));
        let builtin = member_tasks.iter().find(|task| task.name == "b").unwrap();
        assert_eq!(builtin.alias_of.as_deref(), Some("build"));
        assert_eq!(
            builtin.detail.source.as_deref(),
            Some(root.join(".cargo/config.toml").as_path())
        );
    }
}
