//! Explicit package execution for `runner x` and `run x`.
//!
//! This entry point plans a package operation directly. Project task names,
//! task-specific settings, local files and arbitrary host commands never
//! participate in selecting the requested package.

use std::time::Instant;

use anyhow::{Result, anyhow, bail};
use runner_core::{Op, Reach};

use super::{core, dispatch, local_dep, package_stage, runtime};
use crate::commands;
use crate::provider::Named;
use crate::resolver::ResolutionOverrides;
use crate::types::ProjectContext;

/// Execute a package, allowing a fetch unless an explicit policy says otherwise.
pub(crate) fn run(
    ctx: &ProjectContext,
    overrides: &ResolutionOverrides,
    name: &str,
    args: &[String],
) -> Result<i32> {
    let started = Instant::now();
    let mut overrides = overrides.clone();
    overrides.tasks.clear();
    overrides.env.task.clear();
    overrides.source = None;
    overrides.root_command_hints = false;
    if !overrides.download.explicit {
        overrides.download.value = crate::config::Download::Allow;
    }
    let overrides = &overrides;
    commands::print_warnings(ctx, overrides, None);
    let (plan, prepared) = plan(ctx, overrides, name, args)?;

    if plan.reach == Reach::Network {
        commands::authorize_fetch(overrides, &commands::running(&plan.argv))?;
    }
    commands::print_core_warnings(&plan.warnings, overrides, None);
    let package = overrides.package.as_deref().unwrap_or(name);
    let bin = overrides.package.as_ref().map(|_| name);
    let (plan, _stage) =
        package_stage::materialize(&prepared, overrides, plan, package, bin, args)?;
    let dispatch::Dispatch::Spawn(mut spawn) =
        dispatch::spawn_plan(&ctx.root, overrides, name, args, plan)?
    else {
        unreachable!("a package operation always produces a process");
    };
    if !overrides.executes() {
        crate::render::explain::print_command(overrides, spawn.command_mut());
        return Ok(0);
    }
    let capture = crate::replay::prepare(spawn.command_mut(), overrides, name, name)?;
    let status = if capture.is_some() {
        crate::replay::wait(&mut spawn.spawn()?, capture)?
    } else {
        spawn.status()?
    };
    let code = commands::exit_code(status);
    commands::emit_task_timing(overrides, name, name, started.elapsed(), code);
    Ok(code)
}

/// Resolve the selected package or its installed binary, never a task.
fn plan(
    ctx: &ProjectContext,
    overrides: &ResolutionOverrides,
    name: &str,
    args: &[String],
) -> Result<(runner_core::Plan, core::Prepared)> {
    let mut prepared = prepare(ctx, overrides)?;
    admit_fallback_executor(&mut prepared, name, overrides.package.is_some());
    let decision = prepared.decision_for(None);
    let resolved_pm = overrides
        .pm
        .as_ref()
        .map(|choice| choice.pm)
        .or_else(|| decision.as_ref().map(|decision| decision.pm));
    if let Some(decision) = decision
        .as_ref()
        .filter(|decision| Some(decision.pm) == resolved_pm)
    {
        commands::print_warning_slice(&decision.warnings(&prepared.project), overrides, None);
        commands::print_explain(overrides, &format!("resolved: {}", decision.describe()));
    }
    if !runtime::replaces_exec(resolved_pm) {
        prepared.clear_runtime();
        if let Some(runtime) = runtime::overridden(overrides) {
            runtime::report_unapplied_exec(overrides, runtime, resolved_pm, None);
        }
    }

    let package = overrides.package.as_deref().unwrap_or(name);
    let bin = overrides.package.as_ref().map(|_| name);
    let local = if runtime::replaces_exec(resolved_pm) {
        local_dep::try_tool(ctx, &prepared, package, bin, args)?
    } else {
        None
    };
    if let Some(local) = local {
        commands::print_explain(overrides, &format!("resolved: {}", local.describe));
        Ok((local.plan, prepared))
    } else {
        if let Some(bin) = bin
            && runtime::replaces_exec(resolved_pm)
            && prepared
                .policy
                .runtime
                .as_ref()
                .map(|choice| choice.id)
                .or(resolved_pm)
                .and_then(package_stage::installer_for)
                .is_none()
            && let Some(shadow) = dispatch::project_bin(ctx, bin)
        {
            bail!(
                "{package} is not installed, and `{bin}` at {} belongs to another package; \
                 install {package} to run its `{bin}`",
                shadow.display()
            );
        }
        let chosen = prepared
            .policy
            .runtime
            .as_ref()
            .map(|choice| choice.id)
            .or(resolved_pm);
        let scope = runner_core::plan::scope_at(&prepared.tree, &prepared.tree.cwd);
        let present = chosen
            .and_then(|provider| prepared.project.present_in(provider, &scope))
            .ok_or_else(|| {
                anyhow!(
                    "no package executor was detected for {package:?}; select one with --pm (for \
                     example, `runner x --pm npm {name}`)"
                )
            })?;
        let op = bin.map_or(Op::ExecTool { name, args }, |bin| Op::ExecPackage {
            package,
            bin,
            args,
        });
        let plan = runner_core::plan_with(
            &prepared.tree,
            &prepared.project,
            &prepared.policy,
            present,
            &op,
            &runner_providers::REGISTRY,
        )
        .map_err(|refusal| match refusal {
            runner_core::Refusal::NoCapability { .. } => anyhow!(
                "{} cannot execute packages with `x`; select another package executor with --pm",
                present.provider.label()
            ),
            other => dispatch::refusal_error(ctx, name, &other),
        })?;
        Ok((plan, prepared))
    }
}

/// Resolve invocation settings without ever selecting a task identity.
fn prepare(ctx: &ProjectContext, overrides: &ResolutionOverrides) -> Result<core::Prepared> {
    let tree = core::tree(ctx);
    let mut project = core::project(ctx)?;
    let policy = core::policy(overrides, None);
    project.admit(&tree, &policy, &runner_providers::REGISTRY);
    Ok(core::Prepared {
        tree,
        project,
        policy,
        requested: overrides.host_verbosity_for("x"),
    })
}

/// In a directory without a selected package manager, use a package executor
/// observed on `PATH`. Admit it normally so its installed version selects any
/// variant before deciding whether it can run the package.
fn admit_fallback_executor(prepared: &mut core::Prepared, name: &str, selected_package: bool) {
    if !prepared.policy.pm.0.is_empty()
        || prepared.policy.runtime.is_some()
        || prepared.decision_for(None).is_some()
    {
        return;
    }
    let registry = &runner_providers::REGISTRY;
    let scope = runner_core::plan::scope_at(&prepared.tree, &prepared.tree.cwd);
    let mut candidates: Vec<_> = prepared
        .project
        .probed
        .iter()
        .filter(|present| present.scope == scope || present.scope == runner_core::Scope::Root)
        .filter(|present| {
            registry
                .by_id(present.provider)
                .kind
                .contains(runner_core::Kind::PACKAGE_MANAGER)
        })
        .map(|present| present.provider)
        .collect();
    candidates.sort_by_key(|id| (registry.by_id(*id).caps.probe_priority, *id));
    candidates.dedup();
    for id in candidates {
        let provider = registry.by_id(id);
        let mut project = prepared.project.clone();
        let mut policy = prepared.policy.clone();
        policy.pm.0.insert(
            provider.ecosystem,
            runner_core::Choice {
                id,
                from: runner_core::Layer::Probe,
            },
        );
        project.admit(&prepared.tree, &policy, registry);
        let caps = registry.effective(id, &project, &scope).caps;
        let cap = if selected_package {
            caps.package_exec
        } else {
            caps.tool_exec
        };
        if cap.is_some_and(|cap| cap.accepts.contains(runner_core::NameShape::of(name))) {
            prepared.project = project;
            prepared.policy = policy;
            return;
        }
    }
}
