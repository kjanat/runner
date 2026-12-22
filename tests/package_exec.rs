//! Explicit package execution never enters the ordinary task/command cascade.
#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new(pm: &str) -> Self {
        let fixture = Self(tempfile::tempdir().unwrap());
        std::fs::create_dir(fixture.path().join(".git")).unwrap();
        for (program, version) in [
            ("npm", "11.0.0"),
            ("npx", "11.0.0"),
            ("bun", "1.3.14"),
            ("pnpm", "10.0.0"),
            ("yarn", "4.9.2"),
            ("node", "v24.0.0"),
            ("deno", "2.4.0"),
        ] {
            fixture.executable(&format!("bin/{program}"), program, version);
        }
        fixture.executable("stage-bin", "staged-package", "1.0.0");
        let version = match pm {
            "bun" => "1.3.14",
            "pnpm" => "10.0.0",
            "yarn" => "4.9.2",
            _ => "11.0.0",
        };
        fixture.file(
            "package.json",
            &serde_json::json!({
                "name": "package-exec-fixture",
                "private": true,
                "packageManager": format!("{pm}@{version}"),
                "scripts": {"x": "echo task-x"},
            })
            .to_string(),
        );
        fixture
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn file(&self, name: &str, contents: &str) {
        let path = self.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn executable(&self, path: &str, name: &str, version: &str) {
        self.file(
            path,
            &format!(
                r#"#!/bin/sh
if [ "$1" = --version ]; then printf '%s\n' '{version}'; exit 0; fi
if [ "$1" = install ] && [ -n "$PACKAGE_EXEC_STAGE_BIN" ] &&
   {{ [ '{name}' = npm ] || [ '{name}' = bun ] || [ '{name}' = pnpm ]; }}; then
  [ "$PWD" != "${{PACKAGE_EXEC_LOG%/*}}" ] || exit 98
  IFS= read -r request < package.json || :
  data=${{request#*'"dependencies":{{"'}}
  package=${{data%%'"'*}}
  data=${{data#*'":"'}}
  tag=${{data%%'"'*}}
  case "$tag" in latest|1) version=1.0.0 ;; 2) version=2.0.0 ;; *) version="$tag" ;; esac
  bins='"tool":"bin/tool","widget":"bin/tool","local-tool":"bin/tool"'
  case "$package@$tag" in missing-package@*|local-tool@3.0.0) bins='"other":"bin/tool"' ;; esac
  modules=node_modules
  if [ '{name}' = pnpm ] && [ -f .npmrc ]; then
    while IFS= read -r setting; do
      case "$setting" in modules-dir=*) modules=${{setting#*=}} ;; esac
    done < .npmrc
    for arg in "$@"; do
      case "$arg" in --config.modules-dir=*) modules=${{arg#*=}} ;; esac
    done
  fi
  /bin/mkdir -p "$modules/$package/bin"
  printf '{{"name":"%s","version":"%s","bin":{{%s}}}}' "$package" "$version" "$bins" > "$modules/$package/package.json"
  /bin/cp "$PACKAGE_EXEC_STAGE_BIN" "$modules/$package/bin/tool"
  printf '%s\n%s\n' '{name}' "$package@$tag" > "$PACKAGE_EXEC_LOG.stage"
  printf '%s\n%s\n' "$npm_config_registry" "$RUNNER_FIXTURE_PROJECT" > "$PACKAGE_EXEC_LOG.stage-env"
  if [ -f pnpm-workspace.yaml ]; then /bin/cp pnpm-workspace.yaml "$PACKAGE_EXEC_LOG.stage-policy"; fi
  /bin/cp package.json "$PACKAGE_EXEC_LOG.stage-manifest"
  exit 0
fi
if [ '{name}' = staged-package ]; then printf '%s' "$PWD" > "$PACKAGE_EXEC_LOG.cwd"; fi
printf '%s\0' '{name}' "$@" >> "$PACKAGE_EXEC_LOG"
if [ -n "$PACKAGE_EXEC_TASK_ENV" ]; then
  printf 'child:%s\n' "$PACKAGE_EXEC_TASK_ENV"
else
  printf 'child:unset\n'
fi
if [ -n "$PACKAGE_EXEC_EXIT" ]; then exit "$PACKAGE_EXEC_EXIT"; fi
"#,
            ),
        );
        std::fs::set_permissions(
            self.path().join(path),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }

    fn command(&self, alias: bool, args: &[&str]) -> Command {
        let _ = std::fs::remove_file(self.path().join("executed"));
        let _ = std::fs::remove_file(self.path().join("executed.stage"));
        let _ = std::fs::remove_file(self.path().join("executed.stage-env"));
        let binary = if alias {
            env!("CARGO_BIN_EXE_run")
        } else {
            env!("CARGO_BIN_EXE_runner")
        };
        let mut command = support::command(binary);
        command
            .env_clear()
            .env("PATH", self.path().join("bin"))
            .env("HOME", self.path())
            .env("PACKAGE_EXEC_LOG", self.path().join("executed"))
            .env("PACKAGE_EXEC_STAGE_BIN", self.path().join("stage-bin"))
            .current_dir(self.path())
            .stdin(Stdio::null())
            .args(args);
        command
    }

    fn run(&self, alias: bool, args: &[&str]) -> Output {
        self.command(alias, args).output().unwrap()
    }

    fn audit(&self) -> Vec<String> {
        let bytes = std::fs::read(self.path().join("executed")).expect("a child was executed");
        bytes
            .strip_suffix(&[0])
            .expect("audit is NUL-terminated")
            .split(|byte| *byte == 0)
            .map(|value| String::from_utf8(value.to_vec()).unwrap())
            .collect()
    }

    fn assert_stage(&self, manager: &str, spec: &str) {
        assert_eq!(
            std::fs::read_to_string(self.path().join("executed.stage")).unwrap(),
            format!("{manager}\n{spec}\n")
        );
    }

    fn assert_not_executed(&self) {
        assert!(!self.path().join("executed").exists(), "a child executed");
        assert!(
            !self.path().join("executed.stage").exists(),
            "an installer executed"
        );
    }
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "status: {}; stdout: {}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn x_fetches_with_the_selected_manager_and_runs_its_declared_binary() {
    for pm in ["npm", "bun", "pnpm"] {
        let fixture = Fixture::new(pm);
        for alias in [false, true] {
            let output = fixture.run(
                alias,
                &["x", "@scope/tool@1.2.3", "--flag", "two words", ""],
            );
            assert_success(&output);
            fixture.assert_stage(pm, "@scope/tool@1.2.3");
            assert_eq!(
                fixture.audit(),
                ["staged-package", "--flag", "two words", ""]
            );
        }
    }
    let fixture = Fixture::new("yarn");
    assert_success(&fixture.run(false, &["x", "tool", "--flag"]));
    assert_eq!(fixture.audit(), ["yarn", "dlx", "tool", "--flag"]);
}

#[test]
fn x_defaults_to_an_available_executor_outside_a_project() {
    let fixture = Fixture::new("npm");
    std::fs::remove_file(fixture.path().join("package.json")).unwrap();
    for alias in [false, true] {
        assert_success(&fixture.run(alias, &["x", "tool"]));
        fixture.assert_stage("npm", "tool@latest");
        assert_eq!(fixture.audit(), ["staged-package"]);
    }
}

#[test]
fn package_selectors_work_before_and_after_x_and_keep_the_binary_separate() {
    let package = "@scope/toolkit@2.3.4";
    for pm in ["npm", "bun", "pnpm", "yarn"] {
        let fixture = Fixture::new(pm);
        for alias in [false, true] {
            for args in [
                vec!["--package", package, "x", "widget", "--check"],
                vec!["x", "--package", package, "widget", "--check"],
            ] {
                assert_success(&fixture.run(alias, &args));
                if pm == "yarn" {
                    assert_eq!(
                        fixture.audit(),
                        ["yarn", "dlx", "--package", package, "widget", "--check"]
                    );
                } else {
                    fixture.assert_stage(pm, package);
                    assert_eq!(fixture.audit(), ["staged-package", "--check"]);
                }
            }
        }
    }
}

#[test]
fn x_honors_a_runtime_override_for_packages_and_selected_binaries() {
    let fixture = Fixture::new("npm");
    for alias in [false, true] {
        assert_success(&fixture.run(alias, &["x", "--runtime", "bun", "tool@1", "--check"]));
        fixture.assert_stage("bun", "tool@1");
        assert_eq!(fixture.audit(), ["staged-package", "--check"]);
        assert_success(&fixture.run(
            alias,
            &[
                "--runtime",
                "bun",
                "--package",
                "toolkit@1",
                "x",
                "widget",
                "--check",
            ],
        ));
        fixture.assert_stage("bun", "toolkit@1");
        assert_eq!(fixture.audit(), ["staged-package", "--check"]);
    }
}

#[test]
fn global_flags_before_the_package_are_parsed_and_later_flags_are_forwarded() {
    let fixture = Fixture::new("npm");
    for alias in [false, true] {
        for args in [
            vec!["--pm", "bun", "x", "tool"],
            vec!["x", "--pm", "bun", "tool"],
        ] {
            assert_success(&fixture.run(alias, &args));
            fixture.assert_stage("bun", "tool@latest");
            assert_eq!(fixture.audit(), ["staged-package"]);
        }
        let args = [
            "x",
            "tool",
            "--pm",
            "bun",
            "--no-download",
            "--package",
            "other",
            "-p",
            "--help",
        ];
        assert_success(&fixture.run(alias, &args));
        fixture.assert_stage("npm", "tool@latest");
        let mut expected = vec!["staged-package"];
        expected.extend(&args[2..]);
        assert_eq!(fixture.audit(), expected);
    }
}

#[test]
fn explicit_download_denial_and_noninteractive_ask_never_launch_a_package() {
    for (layer, setting) in [
        ("flag", "--no-download"),
        ("flag", "--download=ask"),
        ("env", "false"),
        ("env", "ask"),
        ("config", "download = false\n"),
        ("config", "download = 'ask'\n"),
    ] {
        for alias in [false, true] {
            let fixture = Fixture::new("npm");
            let mut args = vec!["x"];
            if layer == "flag" {
                args.push(setting);
            }
            args.push("uninstalled-tool");
            if layer == "config" {
                fixture.file("runner.toml", setting);
            }
            let mut command = fixture.command(alias, &args);
            if layer == "env" {
                command.env("RUNNER_DOWNLOAD", setting);
            }
            let output = command.output().unwrap();
            assert!(!output.status.success(), "{layer}/{setting}, alias={alias}");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("refused"),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            fixture.assert_not_executed();
        }
    }
}

#[test]
fn a_package_dry_run_prints_the_plan_without_launching_it() {
    let fixture = Fixture::new("npm");
    for alias in [false, true] {
        let output = fixture.run(alias, &["x", "--dry-run", "@scope/tool@1", "two words"]);
        assert_success(&output);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("npx")
                && stderr.contains("@scope/tool@1")
                && stderr.contains("two words"),
            "{stderr}"
        );
        fixture.assert_not_executed();
    }
}

#[test]
fn x_bypasses_tasks_files_host_commands_and_task_specific_settings() {
    let fixture = Fixture::new("npm");
    fixture.file("package.json", r#"{"name":"fixture","packageManager":"npm@11.0.0","scripts":{"tool":"echo task-tool","x":"echo task-x"}}"#);
    fixture.executable("tool", "local-file", "1.0.0");
    fixture.executable("bin/tool", "host-command", "1.0.0");
    fixture.executable("node_modules/.bin/tool", "unrelated-bin", "1.0.0");
    fixture.file(
        "runner.toml",
        r#"
source = "make"
[env]
PACKAGE_EXEC_TASK_ENV = "project"
[tasks.tool]
source = "just"
pm = "bun"
runtime.javascript = "deno"
[tasks.tool.output.task]
stdout = false
[tasks.tool.env]
PACKAGE_EXEC_TASK_ENV = "task-only"
[tasks."root:package.json#tool"]
pm = "bun"
[tasks.x]
source = "just"
pm = "bun"
"#,
    );
    for alias in [false, true] {
        let output = fixture.run(alias, &["x", "tool", "--flag"]);
        assert_success(&output);
        fixture.assert_stage("npm", "tool@latest");
        assert_eq!(fixture.audit(), ["staged-package", "--flag"]);
        assert_eq!(output.stdout, b"child:project\n");
    }
}

#[test]
fn an_installed_package_runs_its_own_binary_without_downloads() {
    let fixture = Fixture::new("npm");
    fixture.file(
        "node_modules/local-tool/package.json",
        r#"{"name":"local-tool","version":"1.0.0","bin":{"local-tool":"bin/tool"}}"#,
    );
    fixture.executable(
        "node_modules/local-tool/bin/tool",
        "installed-package",
        "1.0.0",
    );
    fixture.executable("bin/local-tool", "unrelated-host", "1.0.0");
    for alias in [false, true] {
        assert_success(&fixture.run(alias, &["x", "--no-download", "local-tool", "two words"]));
        assert_eq!(fixture.audit(), ["installed-package", "two words"]);
        assert_success(&fixture.run(alias, &["x", "local-tool@2"]));
        fixture.assert_stage("npm", "local-tool@2");
        assert_eq!(fixture.audit(), ["staged-package"]);
    }
}

#[test]
fn selected_package_versions_use_only_the_matching_installed_binary() {
    let fixture = Fixture::new("npm");
    fixture.file(
        "node_modules/local-tool/package.json",
        r#"{"name":"local-tool","version":"1.0.0","bin":{"widget":"bin/widget"}}"#,
    );
    fixture.executable(
        "node_modules/local-tool/bin/widget",
        "installed-package",
        "1.0.0",
    );
    std::fs::create_dir_all(fixture.path().join("node_modules/.bin")).unwrap();
    std::os::unix::fs::symlink(
        "../local-tool/bin/widget",
        fixture.path().join("node_modules/.bin/widget"),
    )
    .unwrap();
    for alias in [false, true] {
        for policy in [vec![], vec!["--no-download"]] {
            let mut args = vec!["x"];
            args.extend(policy);
            args.extend(["--package", "local-tool@1.0.0", "widget", "--flag"]);
            assert_success(&fixture.run(alias, &args));
            assert_eq!(fixture.audit(), ["installed-package", "--flag"]);
        }

        assert_success(&fixture.run(
            alias,
            &["x", "--package", "local-tool@2.0.0", "widget", "--flag"],
        ));
        fixture.assert_stage("npm", "local-tool@2.0.0");
        assert_eq!(fixture.audit(), ["staged-package", "--flag"]);
        let denied = fixture.run(
            alias,
            &[
                "x",
                "--no-download",
                "--package",
                "local-tool@2.0.0",
                "widget",
            ],
        );
        assert!(!denied.status.success());
        fixture.assert_not_executed();
    }
}

#[test]
fn selected_upgrade_ignores_an_old_shim_and_requires_its_own_binary() {
    let fixture = Fixture::new("pnpm");
    fixture.file(
        "node_modules/local-tool/package.json",
        r#"{"name":"local-tool","version":"1.0.0","bin":{"widget":"bin/widget"}}"#,
    );
    fixture.executable("node_modules/local-tool/bin/widget", "old-package", "1.0.0");
    fixture.executable("node_modules/.bin/widget", "old-shim", "1.0.0");
    assert_success(&fixture.run(false, &["x", "--package", "local-tool@2.0.0", "widget"]));
    fixture.assert_stage("pnpm", "local-tool@2.0.0");
    assert_eq!(fixture.audit(), ["staged-package"]);
    assert_eq!(
        std::fs::read_to_string(fixture.path().join("executed.cwd")).unwrap(),
        fixture.path().canonicalize().unwrap().to_string_lossy()
    );

    let missing = fixture.run(false, &["x", "--package", "local-tool@3.0.0", "widget"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("declares no `widget`"));
    assert!(!fixture.path().join("executed").exists());
}

#[test]
fn a_selected_package_cannot_borrow_another_packages_binary() {
    let fixture = Fixture::new("npm");
    fixture.file(
        "node_modules/other-package/package.json",
        r#"{"name":"other-package","version":"1.0.0","bin":{"widget":"bin/widget"}}"#,
    );
    fixture.executable(
        "node_modules/other-package/bin/widget",
        "other-package",
        "1.0.0",
    );
    std::fs::create_dir_all(fixture.path().join("node_modules/.bin")).unwrap();
    std::os::unix::fs::symlink(
        "../other-package/bin/widget",
        fixture.path().join("node_modules/.bin/widget"),
    )
    .unwrap();
    for alias in [false, true] {
        let output = fixture.run(alias, &["x", "--package", "missing-package", "widget"]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("declares no `widget`"));
        fixture.assert_stage("npm", "missing-package@latest");
        assert!(!fixture.path().join("executed").exists());
    }
}

#[test]
fn isolated_installer_inherits_project_and_package_manager_environment() {
    let fixture = Fixture::new("npm");
    fixture.file(
        "runner.toml",
        r#"
[env]
RUNNER_FIXTURE_PROJECT = "preserved"
npm_config_registry = "https://project.example.invalid/"
[tools.npm.env]
npm_config_registry = "https://npm.example.invalid/"
"#,
    );
    for args in [&["x", "tool"][..], &["x", "--runtime", "node", "tool"][..]] {
        assert_success(&fixture.run(false, args));
        fixture.assert_stage("npm", "tool@latest");
        assert_eq!(
            std::fs::read_to_string(fixture.path().join("executed.stage-env")).unwrap(),
            "https://npm.example.invalid/\npreserved\n"
        );
    }
}

#[test]
fn staged_pnpm_keeps_project_build_policy_without_its_workspace() {
    let fixture = Fixture::new("pnpm");
    fixture.file(
        "package.json",
        r#"{"name":"fixture","packageManager":"pnpm@10.0.0","pnpm":{"onlyBuiltDependencies":["tool"],"overrides":{"tool":"0.0.0"}}}"#,
    );
    fixture.file(
        "pnpm-workspace.yaml",
        "packages: [members/*]\nallowBuilds:\n  tool: true\n  other: false\nignoreScripts: \
         true\nminimumReleaseAge: 1440\n",
    );
    assert_success(&fixture.run(false, &["x", "tool"]));
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.path().join("executed.stage-manifest")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["pnpm"]["onlyBuiltDependencies"],
        serde_json::json!(["tool"])
    );
    assert!(manifest["pnpm"].get("overrides").is_none());
    let policy = std::fs::read_to_string(fixture.path().join("executed.stage-policy")).unwrap();
    let nodes = yaml_rust2::YamlLoader::load_from_str(&policy).unwrap();
    let policy = &nodes[0];
    assert_eq!(policy["allowBuilds"]["tool"].as_bool(), Some(true));
    assert_eq!(policy["allowBuilds"]["other"].as_bool(), Some(false));
    assert_eq!(policy["ignoreScripts"].as_bool(), Some(true));
    assert_eq!(policy["minimumReleaseAge"].as_i64(), Some(1440));
    let packages = policy["packages"].as_vec().unwrap();
    assert_eq!(packages.len(), 1);
    assert_eq!(packages[0].as_str(), Some("."));
}

#[test]
fn staged_bun_keeps_project_build_approvals() {
    let fixture = Fixture::new("bun");
    fixture.file(
        "package.json",
        r#"{"name":"fixture","packageManager":"bun@1.3.14","trustedDependencies":["tool"],"scripts":{"postinstall":"exit 97"}}"#,
    );
    assert_success(&fixture.run(false, &["x", "tool"]));
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.path().join("executed.stage-manifest")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["trustedDependencies"], serde_json::json!(["tool"]));
    assert!(manifest.get("scripts").is_none());
}

#[test]
fn staged_pnpm_overrides_the_project_modules_directory() {
    let fixture = Fixture::new("pnpm");
    fixture.file(".npmrc", "modules-dir=custom_modules\n");
    assert_success(&fixture.run(false, &["x", "tool"]));
    fixture.assert_stage("pnpm", "tool@latest");
    assert_eq!(fixture.audit(), ["staged-package"]);
}

#[test]
fn package_exit_status_is_preserved() {
    let fixture = Fixture::new("npm");
    for alias in [false, true] {
        let output = fixture
            .command(alias, &["x", "tool"])
            .env("PACKAGE_EXEC_EXIT", "27")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(27));
        fixture.assert_stage("npm", "tool@latest");
        assert_eq!(fixture.audit(), ["staged-package"]);
    }
}

#[test]
fn x_help_is_local_until_a_package_has_been_named() {
    let fixture = Fixture::new("npm");
    for alias in [false, true] {
        let help = fixture.run(alias, &["x", "--help"]);
        assert_success(&help);
        let stdout = String::from_utf8_lossy(&help.stdout);
        let usage = if alias {
            "Usage: run x"
        } else {
            "Usage: runner x"
        };
        assert!(
            stdout.contains(usage)
                && stdout.contains("<PACKAGE_OR_BIN>")
                && stdout.contains("--package"),
            "{stdout}"
        );
        fixture.assert_not_executed();
        assert_success(&fixture.run(alias, &["x", "tool", "--help"]));
        fixture.assert_stage("npm", "tool@latest");
        assert_eq!(fixture.audit(), ["staged-package", "--help"]);
    }
}

#[test]
fn explicit_run_and_double_dash_keep_x_as_a_literal_task() {
    let fixture = Fixture::new("npm");
    for (alias, args) in [
        (false, vec!["run", "x", "child-arg"]),
        (true, vec!["--", "x", "child-arg"]),
    ] {
        assert_success(&fixture.run(alias, &args));
        assert_eq!(fixture.audit(), ["npm", "run", "x", "--", "child-arg"]);
    }
}

#[test]
fn run_x_rejects_leading_chain_modes() {
    let fixture = Fixture::new("npm");
    for mode in ["-s", "--sequential", "-p", "--parallel"] {
        let output = fixture.run(true, &[mode, "x", "tool"]);
        assert!(!output.status.success(), "{mode}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("cannot be combined with chain flags"),
            "{mode}: {stderr}"
        );
        fixture.assert_not_executed();
    }
}
