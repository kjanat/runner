//! Fetch a Node package without asking a package-manager exec command to
//! resolve a binary on the caller's PATH.
use anyhow::{Context as _, Result, bail, ensure};
use runner_core::{BinRuns, Plan, ProviderId, Reach};
use tempfile::TempDir;

use super::{core::Prepared, local_dep};
use crate::resolver::{ResolutionOverrides, ScriptPolicy};

pub(super) fn manager(plan: &Plan) -> Option<&'static str> {
    if plan.reach != Reach::Network {
        return None;
    }
    installer_for(plan.provider?)
}

pub(super) const fn installer_for(provider: ProviderId) -> Option<&'static str> {
    match provider {
        ProviderId::Npm | ProviderId::Node => Some("npm"),
        ProviderId::Bun => Some("bun"),
        ProviderId::Pnpm => Some("pnpm"),
        _ => None,
    }
}

use std::path::{Path, PathBuf};

pub(super) fn materialize(
    prepared: &Prepared,
    overrides: &ResolutionOverrides,
    plan: Plan,
    spec: &str,
    bin: Option<&str>,
    args: &[String],
) -> Result<(Plan, Option<TempDir>)> {
    let Some(manager) = manager(&plan) else {
        return Ok((plan, None));
    };
    let (name, version) = registry_spec(spec)?;
    if !overrides.executes() {
        // No lookup, temp directory or installer is started in a preview.
        crate::commands::print_explain(
            overrides,
            &format!(
                "would install {spec} with {manager} in isolation and run its declared binary"
            ),
        );
        return Ok((plan, None));
    }

    let stage = tempfile::tempdir().context("create isolated package directory")?;
    let dir = stage.path();
    configure_stage(prepared, dir, manager, name, version.unwrap_or("latest"))?;
    install(dir, manager, spec, overrides.script_policy)?;
    let path = declared_binary(&prepared.tree, dir, spec, name, version, bin)?;
    let dep = |_: &str| Ok(None);
    let mut runnable = runner_core::dependency_plan(&prepared.cascade(&dep, None), &path, args)
        .map_err(|refusal| anyhow::anyhow!("{refusal:?}"))?;
    // Dependencies of the fetched CLI must also see their own shims first.
    runnable
        .path_prepend
        .insert(0, stage.path().join("node_modules/.bin"));
    Ok((runnable, Some(stage)))
}

fn registry_spec(spec: &str) -> Result<(&str, Option<&str>)> {
    let (name, version) = local_dep::package_spec(spec);
    let body = name.strip_prefix('@').unwrap_or(name);
    ensure!(
        body.matches('/').count() == usize::from(name.starts_with('@'))
            && body.split('/').all(|part| !part.starts_with('.')
                && !part.starts_with('-')
                && !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-~".contains(&c))),
        "invalid registry package name: {name:?}"
    );
    let requested = version.unwrap_or("latest");
    ensure!(
        !requested.trim().is_empty()
            && requested
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-_+~^*<>=| ".contains(&c)),
        "invalid registry version or tag: {requested:?}"
    );
    Ok((name, version))
}

fn configure_stage(
    prepared: &Prepared,
    dir: &Path,
    manager: &str,
    name: &str,
    requested: &str,
) -> Result<()> {
    let mut package_json = serde_json::json!({
        "name": "runner-package-stage", "private": true, "dependencies": {name: requested}
    });
    let project_dirs = || {
        prepared
            .tree
            .cwd
            .ancestors()
            .take_while(|dir| dir.starts_with(&prepared.tree.root))
    };
    // Keep the project's manager version for shims such as Corepack, without
    // inheriting its scripts, dependencies, lockfile, or workspace.
    if let Some(selection) = project_dirs()
        .filter_map(|dir| std::fs::read(dir.join("package.json")).ok())
        .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .find_map(|manifest| manifest["packageManager"].as_str().map(str::to_owned))
        .filter(|selection| {
            selection
                .split_once('@')
                .is_some_and(|(name, _)| name == manager)
        })
    {
        package_json["packageManager"] = selection.into();
    }
    std::fs::write(dir.join("package.json"), package_json.to_string())?;
    if let Some(config) = project_dirs()
        .map(|dir| dir.join(".npmrc"))
        .find(|path| path.is_file())
    {
        std::fs::copy(config, dir.join(".npmrc"))?;
    }
    Ok(())
}

fn install(dir: &Path, manager: &str, spec: &str, scripts: ScriptPolicy) -> Result<()> {
    let program = runner_core::probe_with(manager, &[])
        .with_context(|| format!("{manager} was not found on PATH"))?;
    let mut install = std::process::Command::new(program);
    install.current_dir(dir).arg("install");
    match manager {
        "npm" => {
            install.args([
                "--global=false",
                "--no-package-lock",
                "--no-audit",
                "--no-fund",
            ]);
        }
        "bun" => {
            install.arg("--no-save");
        }
        "pnpm" => {
            install.args(["--ignore-workspace", "--lockfile=false"]);
        }
        _ => unreachable!(),
    }
    match scripts {
        ScriptPolicy::Deny => {
            install.arg("--ignore-scripts");
        }
        ScriptPolicy::Allow if manager != "bun" => {
            install.arg("--ignore-scripts=false");
        }
        _ => {}
    }
    let output = install
        .output()
        .with_context(|| format!("could not start {manager} for {spec}"))?;
    if !output.status.success() {
        bail!(
            "{manager} could not install {spec} ({}): {}",
            output.status,
            String::from_utf8_lossy(if output.stderr.is_empty() {
                &output.stdout
            } else {
                &output.stderr
            })
            .trim()
        );
    }
    Ok(())
}

fn declared_binary(
    tree: &runner_core::Tree,
    dir: &Path,
    spec: &str,
    name: &str,
    version: Option<&str>,
    bin: Option<&str>,
) -> Result<PathBuf> {
    let isolated_root = dir.canonicalize()?;
    let package_dir = dir
        .join("node_modules")
        .join(name)
        .canonicalize()
        .with_context(|| format!("isolated installation did not contain {spec}"))?;
    let manifest_path = package_dir.join("package.json").canonicalize()?;
    ensure!(
        package_dir.starts_with(&isolated_root) && manifest_path.starts_with(&package_dir),
        "installed package must be inside the isolated directory"
    );
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(manifest_path)
            .with_context(|| format!("isolated installation did not contain {spec}"))?,
    )?;
    ensure!(
        manifest["name"].as_str() == Some(name),
        "installed package does not match {spec}"
    );
    if let Some(exact) =
        version.and_then(|v| semver::Version::parse(v.strip_prefix('v').unwrap_or(v)).ok())
    {
        let actual = manifest["version"]
            .as_str()
            .and_then(|v| semver::Version::parse(v).ok());
        ensure!(
            actual.as_ref() == Some(&exact),
            "installed version does not match {spec}"
        );
    }
    let installed = runner_providers::node::packages::node_modules(tree, dir, name)
        .map_err(|warning| anyhow::anyhow!(warning.message))?
        .context("the isolated installation did not produce the requested package")?;
    let selected = match bin {
        Some(bin) => local_dep::named_bin(spec, bin, &installed)?,
        None => local_dep::default_bin(spec, &installed)?,
    };
    let BinRuns::File(path) = &selected.runs else {
        bail!("{spec} did not declare a file for its binary");
    };
    let path = path
        .canonicalize()
        .with_context(|| format!("{spec} has no binary file at {}", path.display()))?;
    ensure!(
        path.starts_with(&package_dir) && path.is_file(),
        "{spec} binary must be a file inside the installed package"
    );
    Ok(path)
}
