//! `runner run <target>`, resolve a task name to the right tool and execute
//! it. Local commands and installed dependency binaries can run without a
//! task. Fetching a missing command requires an explicit download policy;
//! [`package_exec`] implements the direct `runner x` / `run x` entry point.
//!
//! # Module layout
//!
//! - [`qualify`], reversed-qualifier detection, selection errors, and the
//!   side-effect-free [`qualify::precheck_task`] used by chain mode to bail
//!   before any sibling task runs.
//! - [`dispatch`], turning a task token into a fully-configured
//!   [`std::process::Command`]: warning emission, the resolver chain,
//!   bun-test special case, PM-exec fallback, and per-source `run_cmd`
//!   selection.
//! - [`package_exec`], explicit package execution without task lookup.
//! - [`runtime`], the `--runtime` axis: the per-runtime script / file / exec
//!   builders, which task sources can honour a runtime, and the warnings for
//!   the ones that cannot. Every other module in `commands::run` reads the
//!   override through here.
//!
//! This file owns only the public entry points ([`run`] for inherited
//! stdio, [`dispatch_task_piped`] for the parallel chain executor) and
//! the test module.

use anyhow::Result;

pub(crate) mod core;
pub(crate) mod decision;
mod dispatch;
mod local_dep;
pub(crate) mod package_exec;
mod package_stage;
mod qualify;
mod runtime;

pub(crate) use dispatch::refusal_error;
pub(crate) use qualify::{precheck_task, root_runner};

pub(crate) use runtime::honors as runtime_honors;

use crate::resolver::ResolutionOverrides;
use crate::types::{ProjectContext, Task};

/// The identity `[tasks.<key>]` config is matched against: the task's
/// `scope:source#name` FQN, whose part before the first `#` never comes from
/// the task name.
pub(crate) fn task_output_key(task: &Task) -> String {
    crate::schema::labels::fqn(task)
}

/// Resolve `task` and run it with inherited stdio, returning the exit
/// code. `test` shorthand: when `task == "test"` and no `test` task exists,
/// runs the ecosystem's built-in test runner. PM-exec fallback for
/// unqualified misses runs the target through `npx`/`bun x`/`pnpm exec`/
/// `deno x`/`uvx`, plus `go run` for Go module/path-shaped targets;
/// otherwise spawns the binary directly from `PATH`.
pub(crate) fn run(
    ctx: &ProjectContext,
    overrides: &ResolutionOverrides,
    task: &str,
    args: &[String],
    sink: super::WarningSink<'_>,
) -> Result<i32> {
    let started = std::time::Instant::now();
    let (code, key) = run_with_key(ctx, overrides, task, args, sink)?;
    if overrides.executes() {
        super::emit_task_timing(overrides, &key, task, started.elapsed(), code);
    }
    Ok(code)
}

pub(crate) fn run_with_key(
    ctx: &ProjectContext,
    overrides: &ResolutionOverrides,
    task: &str,
    args: &[String],
    mut sink: super::WarningSink<'_>,
) -> Result<(i32, String)> {
    let mut spawn =
        match dispatch::resolve_dispatch(ctx, overrides, task, args, sink.as_deref_mut(), true)? {
            dispatch::Dispatch::Builtin(name) => {
                return crate::run_builtin(
                    ctx,
                    overrides,
                    &name,
                    args,
                    &mut crate::render::out::Out::stdio(),
                    sink,
                )
                .map(|code| (code, name));
            }
            dispatch::Dispatch::Spawn(spawn) => spawn,
        };
    if !overrides.executes() {
        crate::render::explain::print_command(overrides, spawn.command_mut());
        return Ok((0, spawn.task_key.clone()));
    }
    let key = spawn.task_key.clone();
    let capture = crate::replay::prepare(spawn.command_mut(), overrides, &key, task)?;
    let status = if capture.is_some() {
        crate::replay::wait(&mut spawn.spawn()?, capture)?
    } else {
        spawn.status()?
    };
    Ok((super::exit_code(status), key))
}

/// Spawn a task with piped stdout/stderr and `Stdio::null()` stdin, or name
/// the builtin the token reaches. Used by the parallel chain executor
/// (`chain::exec::run_parallel`), which runs builtins itself.
pub(crate) fn dispatch_task_piped(
    ctx: &ProjectContext,
    overrides: &ResolutionOverrides,
    task: &str,
    args: &[String],
    sink: super::WarningSink<'_>,
) -> Result<PipedDispatch> {
    use std::process::Stdio;

    match dispatch::resolve_dispatch(ctx, overrides, task, args, sink, false)? {
        dispatch::Dispatch::Spawn(mut spawn) => {
            spawn
                .command_mut()
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            spawn.spawn().map(|child| {
                PipedDispatch::Child(child, spawn.task_key.clone(), spawn.stage.take())
            })
        }
        dispatch::Dispatch::Builtin(name) => Ok(PipedDispatch::Builtin(name)),
    }
}

pub(crate) enum PipedDispatch {
    Child(std::process::Child, String, Option<tempfile::TempDir>),
    Builtin(String),
}

#[cfg(test)]
mod tests {
    use super::precheck_task;
    use super::qualify::detect_reversed_qualifier;
    use crate::resolver::{
        OverrideOrigin, PmOverride, ResolutionOverrides, RuntimeOverride, SourceOverride,
        TaskChoice,
    };
    use crate::types::{ProjectContext, Task};
    use runner_core::ProviderId;

    fn context(tasks: Vec<Task>) -> ProjectContext {
        let root = crate::tool::test_support::project_root();
        ProjectContext {
            cwd: root.clone(),
            root,
            tasks,
            workspace: None,
            warnings: Vec::new(),
            project: Ok(runner_core::Project::default()),
        }
    }

    fn task(name: &str, source: ProviderId) -> Task {
        Task {
            name: name.to_string(),
            source,
            run_target: None,
            description: None,
            alias_of: None,
            passthrough_to: None,
            detail: crate::types::TaskDetail::default(),
            member: None,
        }
    }

    /// The source `runner run <name>` selects among `sources` under `overrides`.
    fn winner(sources: &[ProviderId], name: &str, overrides: &ResolutionOverrides) -> ProviderId {
        let mut ctx = context(sources.iter().map(|source| task(name, *source)).collect());
        crate::tool::test_support::seed_context_with(&mut ctx, overrides);
        let tree = super::core::tree(&ctx);
        let policy = super::core::policy(overrides, Some(name));
        let project = super::core::project(&ctx).expect("observed");
        super::core::selected_in(&ctx, &tree, &project, &policy, name)
            .expect("selection")
            .expect("a task")
            .source
    }

    fn pm(pm: ProviderId, origin: OverrideOrigin) -> ResolutionOverrides {
        ResolutionOverrides {
            pm: Some(PmOverride { pm, origin }),
            ..ResolutionOverrides::default()
        }
    }

    fn runtime(runtime: ProviderId) -> ResolutionOverrides {
        ResolutionOverrides {
            runtime: Some(RuntimeOverride {
                runtime,
                origin: OverrideOrigin::CliFlag,
            }),
            ..ResolutionOverrides::default()
        }
    }

    fn sourced(name: &str, source: ProviderId) -> ResolutionOverrides {
        ResolutionOverrides {
            tasks: [(
                name.to_string(),
                TaskChoice {
                    source: Some(source),
                    ..TaskChoice::default()
                },
            )]
            .into(),
            config: Some(std::path::PathBuf::from("/p/runner.toml")),
            ..ResolutionOverrides::default()
        }
    }

    fn chosen_source(source: ProviderId) -> ResolutionOverrides {
        ResolutionOverrides {
            source: Some(SourceOverride {
                source,
                origin: OverrideOrigin::CliFlag,
            }),
            ..ResolutionOverrides::default()
        }
    }

    #[test]
    fn detect_reversed_qualifier_catches_task_colon_source() {
        assert_eq!(
            detect_reversed_qualifier("lint:cargo"),
            Some((ProviderId::Cargo, "lint"))
        );
        assert_eq!(
            detect_reversed_qualifier("foo:bar:cargo"),
            Some((ProviderId::Cargo, "foo:bar"))
        );
    }

    #[test]
    fn detect_reversed_qualifier_ignores_other_shapes() {
        assert!(detect_reversed_qualifier("cargo:lint").is_none());
        assert!(detect_reversed_qualifier("lint").is_none());
        assert!(detect_reversed_qualifier("lint:zoot").is_none());
        assert!(detect_reversed_qualifier("lint:cargo:extra").is_none());
    }

    #[test]
    fn precheck_reversed_qualifier_beats_a_source_choice() {
        let mut ctx = context(vec![]);
        let overrides = chosen_source(ProviderId::Just);
        crate::tool::test_support::seed_context_with(&mut ctx, &overrides);

        let err = precheck_task(&ctx, &overrides, "lint:cargo")
            .expect_err("reversed qualifier should fail precheck");

        assert!(format!("{err:#}").contains("cargo:lint"));
    }

    #[test]
    fn a_real_task_shaped_like_a_reversed_qualifier_still_runs() {
        let mut ctx = context(vec![task("lint:cargo", ProviderId::Just)]);
        crate::tool::test_support::seed_context(&mut ctx);

        precheck_task(&ctx, &ResolutionOverrides::default(), "lint:cargo")
            .expect("the task named lint:cargo is selected");
    }

    #[test]
    fn the_default_order_ranks_turbo_then_package_json_then_the_rest() {
        let none = ResolutionOverrides::default();
        let order = [
            ProviderId::Turbo,
            ProviderId::PackageJson,
            ProviderId::Make,
            ProviderId::Just,
            ProviderId::Task,
            ProviderId::Deno,
            ProviderId::Cargo,
            ProviderId::Bacon,
            ProviderId::Mise,
        ];
        for pair in order.windows(2) {
            assert_eq!(winner(pair, "build", &none), pair[0], "{pair:?}");
            let reversed = [pair[1], pair[0]];
            assert_eq!(winner(&reversed, "build", &none), pair[0], "{pair:?}");
        }
    }

    #[test]
    fn a_forced_package_manager_pulls_its_own_sources_forward() {
        let json_and_deno = [ProviderId::PackageJson, ProviderId::Deno];
        for origin in [OverrideOrigin::CliFlag, OverrideOrigin::EnvVar] {
            assert_eq!(
                winner(&json_and_deno, "check", &pm(ProviderId::Deno, origin)),
                ProviderId::Deno
            );
        }
        assert_eq!(
            winner(
                &[ProviderId::Turbo, ProviderId::Deno],
                "check",
                &pm(ProviderId::Deno, OverrideOrigin::EnvVar)
            ),
            ProviderId::Deno
        );
        assert_eq!(
            winner(
                &[ProviderId::Turbo, ProviderId::PackageJson],
                "check",
                &pm(ProviderId::Bun, OverrideOrigin::CliFlag)
            ),
            ProviderId::PackageJson
        );
        assert_eq!(
            winner(
                &json_and_deno,
                "check",
                &pm(ProviderId::Composer, OverrideOrigin::CliFlag)
            ),
            ProviderId::PackageJson,
            "a package manager dispatching neither source reorders nothing"
        );
    }

    #[test]
    fn a_forced_runtime_pulls_the_sources_it_dispatches_forward() {
        let turbo_and_json = [ProviderId::Turbo, ProviderId::PackageJson];
        assert_eq!(
            winner(&turbo_and_json, "build", &runtime(ProviderId::Bun)),
            ProviderId::PackageJson
        );
        let both = ResolutionOverrides {
            pm: Some(PmOverride {
                pm: ProviderId::Cargo,
                origin: OverrideOrigin::CliFlag,
            }),
            ..runtime(ProviderId::Bun)
        };
        assert_eq!(
            winner(&turbo_and_json, "build", &both),
            ProviderId::PackageJson
        );
    }

    #[test]
    fn a_chosen_source_selects_its_own_task() {
        let overrides = chosen_source(ProviderId::Just);
        assert_eq!(
            winner(&[ProviderId::Turbo, ProviderId::Just], "build", &overrides),
            ProviderId::Just
        );
    }

    #[test]
    fn a_task_table_selects_the_source_for_its_own_name_only() {
        let turbo_and_json = [ProviderId::Turbo, ProviderId::PackageJson];
        assert_eq!(
            winner(
                &turbo_and_json,
                "build",
                &sourced("build", ProviderId::PackageJson)
            ),
            ProviderId::PackageJson
        );
        assert_eq!(
            winner(
                &turbo_and_json,
                "build",
                &sourced("dev", ProviderId::PackageJson)
            ),
            ProviderId::Turbo
        );
        let forced = ResolutionOverrides {
            pm: Some(PmOverride {
                pm: ProviderId::Bun,
                origin: OverrideOrigin::CliFlag,
            }),
            ..sourced("build", ProviderId::Turbo)
        };
        assert_eq!(winner(&turbo_and_json, "build", &forced), ProviderId::Turbo);
    }

    #[test]
    fn a_source_that_lacks_the_task_is_refused() {
        let mut ctx = context(vec![task("build", ProviderId::PackageJson)]);
        let overrides = sourced("build", ProviderId::Just);
        crate::tool::test_support::seed_context_with(&mut ctx, &overrides);
        let error = precheck_task(&ctx, &overrides, "build").expect_err("just defines no build");
        assert!(
            format!("{error:#}").contains("just defines no task named"),
            "{error:#}"
        );
    }
}
