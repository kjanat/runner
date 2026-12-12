//! `runner list`, display available tasks from all detected sources.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::IsTerminal;
use std::sync::Arc;

use anyhow::Result;
use colored::Colorize;
use runner_core::ProviderId;

use crate::provider::Named;
use crate::render::list::write_tasks_grouped;
use crate::render::out::Out;
use crate::resolver::ResolutionOverrides;
use crate::schema::Project;
use crate::types::{ProjectContext, Task};

/// Write tasks to `out`.
///
/// In `raw` mode, prints deduplicated task names one per line (for piping
/// into scripts or shell completions). Otherwise prints a human-readable
/// table grouped by source file.
///
/// # Errors
///
/// Returns an error when `--json` serialization fails, or when `out` fails
/// to take the output.
pub(crate) fn list(
    ctx: &ProjectContext,
    overrides: &ResolutionOverrides,
    raw: bool,
    json: bool,
    only: &[ProviderId],
    out: &mut Out<'_>,
    sink: super::WarningSink<'_>,
) -> Result<()> {
    if json {
        let view = Project::build_with_schema(ctx, overrides, false).into_list_view(only);
        crate::render::json::write(out.stdout(), &view)?;
        return Ok(());
    }

    super::print_warnings(ctx, overrides, sink);

    let filtered: Vec<&Task> = ctx
        .tasks
        .iter()
        .filter(|t| only.is_empty() || only.contains(&t.source))
        .collect();

    if raw {
        let mut seen = HashSet::new();
        for task in &filtered {
            let name = ctx.spelling(task);
            if seen.insert(name.to_string()) {
                writeln!(out.stdout(), "{name}")?;
            }
        }
    } else if filtered.is_empty() {
        writeln!(out.stdout(), "{}", "No tasks found.".dimmed())?;
    } else {
        // `runner list` is an explicit request for the task list,
        // always full detail, never collapse. The height-adaptive
        // compact path is reserved for the bare `runner` / `runner
        // info` glance view (see `print_tasks_grouped`).
        write_tasks_grouped(out, &filtered, ctx.current_member().map(Arc::as_ref))?;
        if let Some(report) = format_conflicts(ctx, overrides, out.is_terminal()) {
            out.stdout().write_all(report.as_bytes())?;
        }
    }
    Ok(())
}

/// Print duplicate-name conflicts beneath the task list so a shadowed
/// task, one the bare-name lookup silently will *not* run (e.g. `cargo
/// run` losing to `just run`), doesn't go unnoticed. Resolution uses the
/// same precedence as `runner run`, so the named winner is what actually
/// executes. Task-specific source pins are settled choices, so they are
/// omitted. The notice follows the warnings output setting.
pub(super) fn print_conflicts(ctx: &ProjectContext, overrides: &ResolutionOverrides) {
    if let Some(report) = format_conflicts(ctx, overrides, std::io::stdout().is_terminal()) {
        print!("{report}");
    }
}

/// Render the duplicate-name conflict footer, or `None` when there are
/// none. Leading blank line + trailing newline so callers can append it
/// verbatim after the task list.
fn format_conflicts(
    ctx: &ProjectContext,
    overrides: &ResolutionOverrides,
    stdout_is_terminal: bool,
) -> Option<String> {
    use std::collections::BTreeMap;

    if !overrides.shows_warnings() {
        return None;
    }

    // Grouped per bare-name scope: the tasks a bare name reaches from here
    // (the root's and the current member's) share one group, every other
    // member is its own group, since those stay reachable as `member:name`.
    let observed = crate::commands::run::decision::Observed::observe(ctx, overrides).ok();
    let mut by_name: BTreeMap<(&str, &str), Vec<&Task>> = BTreeMap::new();
    for task in &ctx.tasks {
        let scope = if ctx.is_local(task) { "" } else { task.scope() };
        by_name
            .entry((scope, task.name.as_str()))
            .or_default()
            .push(task);
    }

    let conflicts: Vec<(String, &'static str, Vec<&'static str>)> = by_name
        .into_values()
        .filter_map(|group| {
            let nearest = group.iter().map(|task| ctx.scope_rank(task)).min()?;
            let group: Vec<&Task> = group
                .into_iter()
                .filter(|task| ctx.scope_rank(task) == nearest)
                .collect();
            if group.iter().map(|t| t.source).collect::<HashSet<_>>().len() < 2 {
                return None;
            }
            let (winner, task_source_pinned) = observed.as_ref()?.winner(ctx, &group)?;
            if task_source_pinned {
                return None;
            }
            let mut shadowed: Vec<&'static str> = group
                .iter()
                .filter(|t| t.source != winner.source)
                .map(|t| t.source.label())
                .collect();
            shadowed.sort_unstable();
            shadowed.dedup();
            Some((
                ctx.spelling(winner).into_owned(),
                winner.source.label(),
                shadowed,
            ))
        })
        .collect();

    if conflicts.is_empty() {
        return None;
    }

    let count = conflicts.len();
    let header = format!(
        "{count} name conflict{}; `runner run <name>` picks one source:",
        if count == 1 { "" } else { "s" }
    );
    let mut out = String::from("\n");
    let _ = writeln!(
        out,
        "  {}",
        if stdout_is_terminal {
            header.yellow().bold().to_string()
        } else {
            header
        }
    );
    for (name, winner, shadowed) in conflicts {
        let line = format!("{name}: runs {winner}, shadows {}", shadowed.join(", "));
        let _ = writeln!(
            out,
            "    {}",
            if stdout_is_terminal {
                line.dimmed().to_string()
            } else {
                line
            }
        );
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::format_conflicts;
    use crate::resolver::ResolutionOverrides;
    use crate::types::{ProjectContext, Task};
    use runner_core::ProviderId;

    #[test]
    fn only_keeps_the_named_sources() {
        let ctx = ctx_with_tasks(vec![
            task("build", ProviderId::Just),
            task("lint", ProviderId::Make),
            task("test", ProviderId::Cargo),
        ]);
        let mut stdout = Vec::new();
        super::list(
            &ctx,
            &ResolutionOverrides::default(),
            true,
            false,
            &[ProviderId::Just, ProviderId::Cargo],
            &mut crate::render::out::Out::Captured(&mut stdout, &mut Vec::new()),
            None,
        )
        .expect("lists");
        assert_eq!(String::from_utf8(stdout).unwrap(), "build\ntest\n");
    }

    fn task(name: &str, source: ProviderId) -> Task {
        Task {
            name: name.into(),
            source,
            run_target: None,
            description: None,
            alias_of: None,
            passthrough_to: None,
            detail: crate::types::TaskDetail::default(),
            member: None,
        }
    }

    fn ctx_with_tasks(tasks: Vec<Task>) -> ProjectContext {
        let root = crate::tool::test_support::project_root();
        let mut ctx = ProjectContext {
            cwd: root.clone(),
            root,
            tasks,
            workspace: None,
            warnings: Vec::new(),
            project: Ok(runner_core::Project::default()),
        };
        crate::tool::test_support::seed_context(&mut ctx);
        ctx
    }

    #[test]
    fn format_conflicts_flags_cross_source_shadowing() {
        let ctx = ctx_with_tasks(vec![
            task("run", ProviderId::Just),
            task("run", ProviderId::Cargo),
            task("build", ProviderId::Just), // single source → not a conflict
        ]);

        let report = format_conflicts(&ctx, &ResolutionOverrides::default(), false)
            .expect("`run` is defined by two sources");

        assert!(report.contains("1 name conflict"), "got: {report}");
        assert!(report.contains("run: runs"), "got: {report}");
        assert!(report.contains("shadows cargo"), "got: {report}");
        assert!(
            !report.contains("build:"),
            "single-source task is not a conflict"
        );
    }

    #[test]
    fn format_conflicts_names_the_winner_a_source_choice_selects() {
        let dir = crate::tool::test_support::TempDir::new("list-runner-conflict");
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"echo pkg"}}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("package-lock.json"), "{}").unwrap();
        std::fs::write(dir.path().join("justfile"), "build:\n\techo just\n").unwrap();
        let ctx = crate::detect::detect(dir.path(), &ResolutionOverrides::default());
        let overrides = ResolutionOverrides {
            source: Some(crate::resolver::SourceOverride {
                source: ProviderId::Just,
                origin: crate::resolver::OverrideOrigin::CliFlag,
            }),
            ..ResolutionOverrides::default()
        };
        let report = format_conflicts(&ctx, &overrides, false).expect("build is defined twice");
        assert!(
            report.contains("build: runs just, shadows package.json"),
            "{report}"
        );
    }

    #[test]
    fn format_conflicts_omits_a_collision_resolved_by_a_qualified_source_pin() {
        let ctx = ctx_with_tasks(vec![
            task("build", ProviderId::Just),
            task("build", ProviderId::Cargo),
            task("test", ProviderId::Just),
            task("test", ProviderId::Cargo),
        ]);
        let overrides = ResolutionOverrides {
            config: Some(ctx.root.join("runner.toml")),
            tasks: [(
                "just:build".into(),
                crate::resolver::TaskChoice {
                    source: Some(ProviderId::Cargo),
                    ..Default::default()
                },
            )]
            .into(),
            ..ResolutionOverrides::default()
        };

        let report = format_conflicts(&ctx, &overrides, false).expect("test is still a collision");
        assert!(report.contains("1 name conflict"), "{report}");
        assert!(
            report.contains("test: runs just, shadows cargo"),
            "{report}"
        );
        assert!(!report.contains("build:"), "{report}");
    }

    #[test]
    fn format_conflicts_returns_none_without_collisions() {
        let ctx = ctx_with_tasks(vec![
            task("build", ProviderId::Just),
            task("test", ProviderId::Cargo),
        ]);
        assert!(format_conflicts(&ctx, &ResolutionOverrides::default(), false).is_none());
    }
}
