//! Execution boundaries exercised with harmless fake host tools.
#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

fn write_executable(path: &Path, contents: &str) {
    use std::io::Write as _;
    let mut child = Command::new("sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("sh writes the executable");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(contents.as_bytes())
        .expect("contents written");
    assert!(child.wait().expect("sh exits").success());
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "runner-architecture-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("bin")).unwrap();
        let fixture = Self(root);
        fixture.file("package.json", r#"{"name":"audit","private":true,"packageManager":"npm@11.0.0","scripts":{"first":"echo first","second":"echo second"}}"#);
        fixture.file("package-lock.json", "{}");
        fixture.program("npm");
        fixture
    }

    fn file(&self, name: &str, text: &str) {
        std::fs::write(self.0.join(name), text).unwrap();
    }

    fn executable(&self, name: &str, text: &str) {
        write_executable(&self.0.join(name), text);
    }

    fn program(&self, name: &str) {
        write_executable(
            &self.0.join("bin").join(name),
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 11.0.0; exit 0; fi\nprintf '%s\\n' \
             \"$*\" >> \"$AUDIT_LOG\"\n",
        );
    }

    fn run(&self, args: &[&str], download: &str) -> Output {
        let mut command = support::command(env!("CARGO_BIN_EXE_runner"));
        command
            .env_clear()
            .env("PATH", self.0.join("bin"))
            .env("HOME", &self.0)
            .env("AUDIT_LOG", self.0.join("executed"))
            .env("RUNNER_DOWNLOAD", download)
            .current_dir(&self.0)
            .args(args);
        command.output().unwrap()
    }

    fn assert_not_executed(&self) {
        assert!(
            !self.0.join("executed").exists(),
            "an execution subprocess ran"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn local_policy_refuses_install_before_any_package_manager_runs() {
    let fixture = Fixture::new();
    let output = fixture.run(&["install", "--no-tools"], "false");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("refused"));
    fixture.assert_not_executed();
    let allowed = fixture.run(&["install", "--no-tools"], "true");
    assert!(
        allowed.status.success(),
        "{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    assert!(fixture.0.join("executed").exists());
}

#[test]
fn without_a_terminal_the_default_downloads_and_an_explicit_ask_refuses() {
    let fixture = Fixture::new();
    let install = || {
        support::command(env!("CARGO_BIN_EXE_runner"))
            .env_clear()
            .env("PATH", fixture.0.join("bin"))
            .env("HOME", &fixture.0)
            .env("AUDIT_LOG", fixture.0.join("executed"))
            .current_dir(&fixture.0)
            .args(["install", "--no-tools"])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    };
    fixture.file("runner.toml", "download = \"ask\"\n");
    let asked = install();
    assert!(!asked.status.success());
    assert!(
        String::from_utf8_lossy(&asked.stderr).contains("refused"),
        "{}",
        String::from_utf8_lossy(&asked.stderr)
    );
    fixture.assert_not_executed();

    std::fs::remove_file(fixture.0.join("runner.toml")).unwrap();
    let defaulted = install();
    assert!(
        defaulted.status.success(),
        "{}",
        String::from_utf8_lossy(&defaulted.stderr)
    );
    assert!(fixture.0.join("executed").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn on_a_terminal_the_default_asks_unless_ci_or_github_actions_says_otherwise() {
    use actions_rs::env::vars::{CI, GITHUB_ACTIONS};

    let Some(script) = ["/usr/bin/script", "/bin/script"]
        .into_iter()
        .map(Path::new)
        .find(|path| path.is_file())
    else {
        eprintln!("skipping: `script` not found");
        return;
    };
    let fixture = Fixture::new();
    fixture.program("npx");
    let on_terminal = |args: &str, ci: Option<(&str, &str)>| {
        let _ = std::fs::remove_file(fixture.0.join("executed"));
        let mut command = support::command(script);
        command
            .env_clear()
            .env("PATH", fixture.0.join("bin"))
            .env("HOME", &fixture.0)
            .env("AUDIT_LOG", fixture.0.join("executed"))
            .current_dir(&fixture.0)
            .arg("-qec")
            .arg(format!("{} {args}", env!("CARGO_BIN_EXE_runner")))
            .arg("/dev/null")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some((name, value)) = ci {
            command.env(name, value);
        }
        let mut child = command.spawn().unwrap();
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"n\n").unwrap();
        let output = child.wait_with_output().unwrap();
        (
            String::from_utf8_lossy(&output.stdout).into_owned(),
            fixture.0.join("executed").exists(),
        )
    };
    let fetch = "run audit-missing-tool";
    let (terminal, ran) = on_terminal(fetch, None);
    assert!(terminal.contains("[y/N]"), "{terminal}");
    assert!(!ran, "a declined prompt must not fetch: {terminal}");
    for ci in [(CI, "true"), (GITHUB_ACTIONS, "true")] {
        let (output, ran) = on_terminal(fetch, Some(ci));
        assert!(!output.contains("[y/N]"), "{ci:?}: {output}");
        assert!(ran, "{ci:?} fetches without asking: {output}");
    }
    let (install, ran) = on_terminal("install --no-tools", None);
    assert!(!install.contains("[y/N]"), "{install}");
    assert!(ran, "an install runs without asking: {install}");
}

#[test]
fn explain_install_never_executes_even_with_multiple_package_managers() {
    let fixture = Fixture::new();
    fixture.file(
        "Cargo.toml",
        "[package]\nname = 'audit'\nversion = '0.0.0'\n",
    );
    fixture.program("cargo");
    let output = fixture.run(&["--dry-run", "install", "--no-tools"], "true");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("argv:") && stderr.contains("npm") && stderr.contains("cargo"),
        "{stderr}"
    );
    fixture.assert_not_executed();
    let refused = fixture.run(&["--dry-run", "install", "--no-tools"], "false");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "Installing dependencies with npm and cargo may access the network, which was refused"
        ),
        "{stderr}"
    );
    fixture.assert_not_executed();
}

#[test]
fn why_and_doctor_never_start_a_stand_in_runtime() {
    let fixture = Fixture::new();
    fixture.program("bun");
    for args in [
        vec!["--pm", "npm", "--runtime", "bun", "why", "first"],
        vec!["--pm", "npm", "--runtime", "bun", "why", "first", "--json"],
        vec!["--pm", "npm", "--runtime", "bun", "doctor", "--json"],
    ] {
        let output = fixture.run(&args, "false");
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        fixture.assert_not_executed();
    }
}

#[test]
fn explain_never_executes_sequential_or_parallel_chains() {
    for mode in ["-s", "-p"] {
        let fixture = Fixture::new();
        let output = fixture.run(&["--dry-run", "run", mode, "first", "second"], "true");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("first") && stderr.contains("second"),
            "{stderr}"
        );
        fixture.assert_not_executed();
    }
}

#[test]
fn explain_reports_the_download_policy_of_a_network_fallback() {
    let fixture = Fixture::new();
    fixture.program("npx");
    let refused = "task \"audit-package-not-installed\" not found. Running `npx \
                   audit-package-not-installed` may access the network, which was refused";
    for args in [
        &["--dry-run", "run", "audit-package-not-installed"][..],
        &["why", "audit-package-not-installed"],
        &["run", "audit-package-not-installed"],
    ] {
        let output = fixture.run(args, "false");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}: {stderr}");
        assert!(stderr.contains(refused), "{args:?}: {stderr}");
        fixture.assert_not_executed();
    }
    let asked = fixture.run(&["--dry-run", "run", "audit-package-not-installed"], "ask");
    let stderr = String::from_utf8_lossy(&asked.stderr);
    assert!(asked.status.success(), "{stderr}");
    assert!(
        stderr.contains("Network")
            && stderr.contains("a real run asks before it reaches the network"),
        "{stderr}"
    );
    let why = fixture.run(&["why", "audit-package-not-installed"], "ask");
    assert!(
        why.status.success(),
        "{}",
        String::from_utf8_lossy(&why.stderr)
    );
    assert!(
        String::from_utf8_lossy(&why.stdout)
            .contains("A real run asks before it reaches the network."),
        "{}",
        String::from_utf8_lossy(&why.stdout)
    );
    let allowed = fixture.run(&["--dry-run", "run", "audit-package-not-installed"], "true");
    let stderr = String::from_utf8_lossy(&allowed.stderr);
    assert!(allowed.status.success(), "{stderr}");
    assert!(
        stderr.contains("Network") && !stderr.contains("download: ask"),
        "{stderr}"
    );
    fixture.assert_not_executed();
}

#[test]
fn selected_package_obeys_download_and_dry_run() {
    let fixture = Fixture::new();
    fixture.program("npx");
    let output = fixture.run(&["run", "--package", "audit-missing", "audit-bin"], "false");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("Running `npx")
            && stderr.contains("audit-missing")
            && stderr.contains("may access the network, which was refused"),
        "{stderr}"
    );
    fixture.assert_not_executed();
    let output = fixture.run(
        &[
            "--dry-run",
            "run",
            "--package",
            "audit-missing",
            "audit-bin",
        ],
        "false",
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("may access the network, which was refused"),
        "{stderr}"
    );
    fixture.assert_not_executed();
}

#[test]
fn selected_package_refuses_a_path_as_its_binary() {
    let fixture = Fixture::new();
    fixture.program("npx");
    fixture.executable("audit-tool", "#!/bin/sh\necho local >> \"$AUDIT_LOG\"\n");
    for args in [
        &[
            "--dry-run",
            "run",
            "--package",
            "audit-missing",
            "./audit-tool",
        ][..],
        &["run", "--package", "audit-missing", "./audit-tool"][..],
    ] {
        let output = fixture.run(args, "true");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(stderr.contains("cannot take"), "{stderr}");
        assert!(!stderr.contains("npx"), "{stderr}");
        fixture.assert_not_executed();
    }
}

#[test]
fn explain_clean_keeps_every_target_even_with_yes() {
    let fixture = Fixture::new();
    std::fs::create_dir_all(fixture.0.join("node_modules")).unwrap();
    fixture.file("node_modules/keep", "keep");
    let output = fixture.run(&["--dry-run", "clean", "--yes"], "true");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(fixture.0.join("node_modules/keep")).unwrap(),
        "keep"
    );
}

#[test]
fn a_host_manager_plan_cannot_resolve_to_a_project_shim() {
    let fixture = Fixture::new();
    fixture.file("mise.toml", "[tools]\n");
    // Observation gets harmless, valid answers; only exec produces the marker.
    fixture.executable(
        "bin/mise",
        "#!/bin/sh\ncase \"$1\" in\n tasks) echo '{}';;\n bin-paths) :;;\n exec) echo host >> \
         \"$AUDIT_LOG\";;\n *) echo 11.0.0;;\nesac\n",
    );
    std::fs::create_dir_all(fixture.0.join("node_modules/.bin")).unwrap();
    fixture.executable(
        "node_modules/.bin/mise",
        "#!/bin/sh\necho project >> \"$AUDIT_LOG\"\n",
    );
    let output = fixture.run(&["run", "audit-package-not-installed"], "true");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(fixture.0.join("executed")).unwrap(),
        "host\n"
    );
}

#[test]
fn observation_never_runs_a_project_bin_for_a_version() {
    for (manifest, lockfile, program) in [
        (r#"{"name":"audit"}"#, "yarn.lock", "yarn"),
        (
            r#"{"name":"audit","engines":{"node":">=20"}}"#,
            "package-lock.json",
            "node",
        ),
    ] {
        let fixture = Fixture::new();
        fixture.file("package.json", manifest);
        std::fs::remove_file(fixture.0.join("package-lock.json")).unwrap();
        fixture.file(lockfile, "");
        std::fs::create_dir_all(fixture.0.join("node_modules/.bin")).unwrap();
        fixture.executable(
            &format!("node_modules/.bin/{program}"),
            "#!/bin/sh\nprintf '%s %s\\n' \"$0\" \"$*\" >> \"$AUDIT_LOG\"\necho 4.0.0\n",
        );
        for command in ["list", "info", "doctor"] {
            let output = fixture.run(&[command], "false");
            assert!(
                !fixture.0.join("executed").exists(),
                "{program} {command}: {}",
                std::fs::read_to_string(fixture.0.join("executed")).unwrap_or_default()
            );
            assert!(
                output.status.success(),
                "{program} {command}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn go_task_stamps_vcs_inside_a_checkout() {
    let fixture = Fixture::new();
    fixture.file("go.mod", "module example.com/auditgo\n\ngo 1.24\n");
    fixture.file("main.go", "package main\nfunc main() {}\n");
    std::fs::create_dir(fixture.0.join(".git")).unwrap();
    fixture.program("git");
    fixture.program("go");
    fixture.executable(
        "bin/go",
        "#!/bin/sh\ncase \"$1\" in\n version) echo 'go version go1.24.0 linux/amd64';;\n run) \
         printf '%s\\n' \"$2\" >> \"$AUDIT_LOG\";;\nesac\n",
    );
    let output = fixture.run(&["run", "auditgo"], "false");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(fixture.0.join("executed")).unwrap(),
        "-buildvcs=true\n"
    );
}

#[test]
fn cli_runs_an_explicit_shell_command_through_the_host_rung() {
    let fixture = Fixture::new();
    let output = fixture.run(&["run", "/bin/sh", "-c", "printf '%s' 'a b'"], "false");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"a b");
    fixture.assert_not_executed();
}

#[test]
fn cli_yarn_variant_uses_the_observed_package_manager_declaration() {
    for (version, verb) in [("1.22.22", "run"), ("4.0.0", "exec")] {
        let fixture = Fixture::new();
        fixture.file(
            "package.json",
            &format!(r#"{{"packageManager":"yarn@{version}"}}"#),
        );
        std::fs::remove_file(fixture.0.join("package-lock.json")).unwrap();
        fixture.file("yarn.lock", "");
        fixture.program("yarn");
        let output = fixture.run(&["run", "runner-local-variant-tool"], "false");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let executed = std::fs::read_to_string(fixture.0.join("executed")).unwrap();
        assert_eq!(executed.trim(), format!("{verb} runner-local-variant-tool"));
    }
}

fn builtin_command(fixture: &Fixture, alias: bool, args: &[&str]) -> Command {
    let mut command = support::command(if alias {
        env!("CARGO_BIN_EXE_run")
    } else {
        env!("CARGO_BIN_EXE_runner")
    });
    command
        .env_clear()
        .env("HOME", &fixture.0)
        .env("PATH", fixture.0.join("bin"))
        .env("RUNNER_DOWNLOAD", "false")
        .env("AUDIT_LOG", fixture.0.join("executed"))
        .current_dir(&fixture.0);
    if !alias {
        command.arg("run");
    }
    command.args(args);
    command
}

#[test]
fn both_entrypoints_execute_builtin_flags_without_alias_recursion() {
    let fixture = Fixture::new();
    for alias in [false, true] {
        let output = builtin_command(&fixture, alias, &["list", "--json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            json["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|task| task["name"] == "first")
        );
        let output = builtin_command(&fixture, alias, &["list", "--not-a-real-flag"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("unexpected argument"));
    }
    fixture.assert_not_executed();
}

#[test]
fn both_entrypoints_can_run_builtins_in_parallel() {
    let fixture = Fixture::new();
    for grouped in [false, true] {
        fixture.file(
            "runner.toml",
            &format!("[output.parallel]\nbuffer = {grouped}\n"),
        );
        for alias in [false, true] {
            let output = builtin_command(&fixture, alias, &["-p", "list", "first", "info"])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            if grouped {
                let block = stdout
                    .split("runner: ")
                    .find(|block| block.starts_with("list\n"))
                    .unwrap_or_else(|| panic!("no list block: {stdout}"));
                assert!(block.contains("first"), "{stdout}");
            } else {
                assert!(
                    stdout
                        .lines()
                        .any(|line| line.starts_with("[list") && line.contains("first")),
                    "{stdout}"
                );
                assert!(
                    stdout
                        .lines()
                        .filter(|line| !line.trim().is_empty())
                        .all(|line| line.starts_with('[')),
                    "{stdout}"
                );
            }
            let logged = std::fs::read_to_string(fixture.0.join("executed")).unwrap();
            assert_eq!(logged.trim(), "run first");
            std::fs::remove_file(fixture.0.join("executed")).unwrap();
        }
    }
}

#[test]
fn a_parallel_chain_refuses_the_install_builtin() {
    let fixture = Fixture::new();
    for alias in [false, true] {
        let output = builtin_command(&fixture, alias, &["-p", "install", "list"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("install items cannot run in parallel chains"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fixture.assert_not_executed();
}

#[test]
fn builtin_explanations_render_without_running_or_cleaning() {
    let fixture = Fixture::new();
    std::fs::create_dir(fixture.0.join("node_modules")).unwrap();
    fixture.file("node_modules/keep", "keep");
    for alias in [false, true] {
        for args in [
            vec!["--dry-run", "list"],
            vec!["--dry-run", "list", "--json"],
            vec!["--dry-run", "clean", "--yes"],
            vec!["--dry-run", "-p", "list", "info"],
        ] {
            let output = builtin_command(&fixture, alias, &args).output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("execution: in-process"),
                "{args:?}"
            );
            assert!(output.stdout.is_empty(), "builtin body must not run");
            assert!(fixture.0.join("node_modules/keep").is_file());
        }
    }
    fixture.assert_not_executed();
}

#[test]
fn cli_preserves_explicit_shell_command_flags() {
    let fixture = Fixture::new();
    fixture.program("bash");
    for args in [
        vec!["run", "bash", "-lc", "echo harmless"],
        vec!["run", "bash", "-e", "-c", "echo harmless"],
    ] {
        let output = fixture.run(&args, "false");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let executed = std::fs::read_to_string(fixture.0.join("executed")).unwrap();
        assert!(executed.contains("echo harmless"), "{executed}");
    }
}

#[test]
fn cli_refuses_node_jsx_but_allows_capable_runtimes() {
    let fixture = Fixture::new();
    for tool in ["node", "bun", "deno"] {
        fixture.program(tool);
    }
    for extension in ["jsx", "tsx"] {
        let file = format!("view.{extension}");
        fixture.file(&file, "const view = <div />;\n");
        for runtime in [None, Some("node")] {
            let mut args = vec!["run"];
            if let Some(runtime) = runtime {
                args.extend(["--runtime", runtime]);
            }
            args.push(&file);
            let output = fixture.run(&args, "false");
            assert!(!output.status.success());
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("node cannot run"), "{stderr}");
            for label in ["bun", "deno"] {
                assert!(stderr.contains(&format!("--runtime {label}")), "{stderr}");
            }
            fixture.assert_not_executed();
        }
        for runtime in ["bun", "deno"] {
            let output = fixture.run(&["run", "--runtime", runtime, &file], "false");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let logged = std::fs::read_to_string(fixture.0.join("executed")).unwrap();
            assert!(logged.contains(&file));
            if runtime == "deno" {
                for flag in [
                    "--allow-read",
                    "--allow-write",
                    "--allow-net",
                    "--allow-env",
                    "--allow-run",
                    "--allow-sys",
                ] {
                    assert!(logged.contains(flag), "{flag}: {logged}");
                }
                for flag in ["-A ", "--allow-all", "--allow-import", "--allow-ffi"] {
                    assert!(!logged.contains(flag), "{flag}: {logged}");
                }
            }
            std::fs::remove_file(fixture.0.join("executed")).unwrap();
        }
    }
}

#[test]
fn cli_yarn_observation_errors_cannot_execute_classic_fallback() {
    for name in ["package.json", "yarn.lock"] {
        let fixture = Fixture::new();
        fixture.program("yarn");
        fixture.file("package.json", r#"{"packageManager":"yarn@4.0.0"}"#);
        fixture.file("yarn.lock", "__metadata:\n  version: 8\n");
        std::fs::remove_file(fixture.0.join(name)).unwrap();
        std::fs::create_dir(fixture.0.join(name)).unwrap();
        for args in [vec!["run", "missing-bin"], vec!["why", "missing-bin"]] {
            let output = fixture.run(&args, "false");
            let message = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                message.contains("yarn observation failed") && message.contains(name),
                "{message}"
            );
            if args[0] == "run" {
                assert!(!output.status.success());
            }
            fixture.assert_not_executed();
        }
    }
}

#[test]
fn cli_script_files_keep_interpreter_and_forwarded_argument_boundaries() {
    let fixture = Fixture::new();
    fixture.file("script.sh", "#!/bin/sh -e\nprintf '%s\\n' \"$@\"\n");
    let output = fixture.run(
        &["run", "./script.sh", "-c", "argument with spaces"],
        "false",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "-c\nargument with spaces\n"
    );
    fixture.assert_not_executed();
}

#[test]
fn runtime_override_handles_node_shebangs_and_preserves_shell_scripts() {
    let fixture = Fixture::new();
    fixture.program("bun");
    for name in ["entry.js", "entry"] {
        fixture.file(name, "#!/usr/bin/env node\nconsole.log('unused');\n");
        std::fs::set_permissions(fixture.0.join(name), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let token = format!("./{name}");
        let output = fixture.run(&["run", "--runtime", "bun", &token, "two words"], "false");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let logged = std::fs::read_to_string(fixture.0.join("executed")).unwrap();
        assert!(
            logged.contains(name) && logged.contains("two words"),
            "{logged}"
        );
        std::fs::remove_file(fixture.0.join("executed")).unwrap();
    }
    fixture.file("shell.sh", "#!/bin/sh\nprintf shell-ok\n");
    let output = fixture.run(&["run", "--runtime", "bun", "./shell.sh"], "false");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"shell-ok");
    fixture.assert_not_executed();
}

#[test]
fn jsx_refusal_identifies_cli_and_environment_runtime_origins() {
    let fixture = Fixture::new();
    fixture.file("view.jsx", "const view = <div />;\n");
    let cli = fixture.run(&["run", "--runtime", "node", "view.jsx"], "false");
    assert!(!cli.status.success());
    let message = String::from_utf8_lossy(&cli.stderr);
    assert!(
        message.contains("selected by --runtime") && message.contains("--runtime bun"),
        "{message}"
    );
    let env = builtin_command(&fixture, false, &["view.jsx"])
        .env("RUNNER_RUNTIME", "node")
        .output()
        .unwrap();
    assert!(!env.status.success());
    let message = String::from_utf8_lossy(&env.stderr);
    assert!(message.contains("selected by RUNNER_RUNTIME"), "{message}");
    fixture.assert_not_executed();
}

#[test]
fn execute_only_source_uses_its_runtime() {
    let fixture = Fixture::new();
    fixture.program("node");
    fixture.file("entry.js", "console.log('unused');\n");
    std::fs::set_permissions(
        fixture.0.join("entry.js"),
        std::fs::Permissions::from_mode(0o111),
    )
    .unwrap();
    for token in ["entry.js", "./entry.js"] {
        let output = fixture.run(&["run", token], "false");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let logged = std::fs::read_to_string(fixture.0.join("executed")).unwrap();
        assert_eq!(logged.trim(), fixture.0.join("entry.js").to_string_lossy());
        std::fs::remove_file(fixture.0.join("executed")).unwrap();
    }
}

#[test]
fn builtin_arguments_preserve_parent_download_policy() {
    let fixture = Fixture::new();
    for alias in [false, true] {
        let output = builtin_command(&fixture, alias, &["--no-download", "install", "--no-tools"])
            .env("RUNNER_DOWNLOAD", "true")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("refused"));
        fixture.assert_not_executed();
    }
}

#[test]
fn builtin_install_applies_its_script_flags() {
    let fixture = Fixture::new();
    for alias in [false, true] {
        let output = builtin_command(
            &fixture,
            alias,
            &["--download", "install", "--no-tools", "--no-scripts"],
        )
        .output()
        .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let logged = std::fs::read_to_string(fixture.0.join("executed")).unwrap();
        assert!(logged.contains("--ignore-scripts"), "{logged}");
        std::fs::remove_file(fixture.0.join("executed")).unwrap();
    }
}

#[test]
fn removed_internal_flag_is_rejected() {
    let fixture = Fixture::new();
    let output = fixture.run(&["--internal-runner-builtin", "list"], "false");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unexpected argument"));
    fixture.assert_not_executed();
}

#[test]
fn yarn_install_preview_and_execution_share_the_registry_variant() {
    for (version, frozen, verb, script_env) in [
        ("1.22.0", "--frozen-lockfile", "run", ""),
        ("4.1.0", "--immutable", "exec", "false"),
    ] {
        let fixture = Fixture::new();
        fixture.file(
            "package.json",
            &format!(r#"{{"packageManager":"yarn@{version}","scripts":{{"build":"echo build"}}}}"#),
        );
        std::fs::remove_file(fixture.0.join("package-lock.json")).unwrap();
        fixture.file("yarn.lock", "");
        fixture.program("yarn");
        fixture.executable(
            "bin/yarn",
            "#!/bin/sh\nprintf '%s|%s\\n' \"$YARN_ENABLE_SCRIPTS\" \"$*\" >> \"$AUDIT_LOG\"\n",
        );
        let explained = fixture.run(
            &[
                "--dry-run",
                "install",
                "--no-tools",
                "--frozen",
                "--no-scripts",
            ],
            "true",
        );
        assert!(
            explained.status.success(),
            "{}",
            String::from_utf8_lossy(&explained.stderr)
        );
        let stderr = String::from_utf8_lossy(&explained.stderr);
        assert!(
            stderr.contains(frozen) && stderr.contains("evidence:") && stderr.contains("Network"),
            "{stderr}"
        );
        fixture.assert_not_executed();
        let installed = fixture.run(
            &["install", "--no-tools", "--frozen", "--no-scripts"],
            "true",
        );
        assert!(
            installed.status.success(),
            "{}",
            String::from_utf8_lossy(&installed.stderr)
        );
        let log = std::fs::read_to_string(fixture.0.join("executed")).unwrap();
        assert!(
            log.starts_with(&format!("{script_env}|install {frozen}")),
            "{log}"
        );
        assert_eq!(log.contains("--ignore-scripts"), version.starts_with('1'));
        let explained = fixture.run(&["--dry-run", "run", "missing-widget"], "false");
        assert!(
            String::from_utf8_lossy(&explained.stderr).contains(&format!("\"yarn\", \"{verb}\""))
        );
        let why = fixture.run(&["why", "build", "--json"], "false");
        assert!(
            why.status.success(),
            "{}",
            String::from_utf8_lossy(&why.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&why.stdout).unwrap();
        assert_eq!(
            report["selected"]["task"]["resolved"],
            if version.starts_with('1') {
                "yarn build"
            } else {
                "yarn run build"
            }
        );
    }
}

#[test]
fn tool_install_refreshes_declared_bin_paths_before_the_package_manager_starts() {
    let fixture = Fixture::new();
    fixture.file("mise.toml", "[tools]\n");
    fixture.program("mise");
    std::fs::create_dir(fixture.0.join("managed")).unwrap();
    std::fs::rename(fixture.0.join("bin/npm"), fixture.0.join("managed/npm")).unwrap();
    fixture.executable(
        "bin/mise",
        r#"#!/bin/sh
case "$1" in
  tasks) echo '{}';;
  --version) echo 2026.1.0;;
  bin-paths) if [ -f "$HOME/installed" ]; then printf '%s/managed\n' "$HOME"; fi;;
  install) printf installed > "$HOME/installed";;
esac
"#,
    );
    let output = fixture.run(&["install"], "true");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(fixture.0.join("executed"))
            .unwrap()
            .trim(),
        "install"
    );
}

#[test]
fn install_refuses_broken_yarn_observations_before_spawning() {
    let fixture = Fixture::new();
    fixture.file("package.json", r#"{"packageManager":"yarn@4.1.0"}"#);
    std::fs::remove_file(fixture.0.join("package-lock.json")).unwrap();
    std::fs::create_dir(fixture.0.join("yarn.lock")).unwrap();
    fixture.program("yarn");
    let output = fixture.run(&["install", "--no-tools", "--frozen"], "true");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("yarn.lock"));
    fixture.assert_not_executed();
}

#[test]
fn observed_runtime_keeps_precedence_for_package_exec() {
    let fixture = Fixture::new();
    fixture.file("bun.lock", "");
    fixture.program("bun");
    let output = fixture.run(
        &["--runtime", "bun", "--dry-run", "run", "audit-missing"],
        "true",
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("[\"bun\", \"x\", \"--bun\", \"audit-missing\"]"),
        "{stderr}"
    );
    fixture.assert_not_executed();
}

#[test]
fn member_bin_precedes_root_bin() {
    let fixture = Fixture::new();
    fixture.file(
        "package.json",
        r#"{"name":"root","packageManager":"npm@11.0.0","workspaces":["packages/*"]}"#,
    );
    let member = fixture.0.join("packages/web");
    std::fs::create_dir_all(&member).unwrap();
    std::fs::write(member.join("package.json"), r#"{"name":"web"}"#).unwrap();
    for (root, value) in [(&fixture.0, "root"), (&member, "member")] {
        let bin = root.join("node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        write_executable(
            &bin.join("audit-local"),
            &format!("#!/bin/sh\necho {value}\n"),
        );
    }
    let output = fixture.run(
        &["--dir", member.to_str().unwrap(), "run", "audit-local"],
        "false",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "member");
}

#[test]
fn qualified_task_environment_overrides_the_bare_task() {
    let fixture = Fixture::new();
    fixture.file(
        "runner.toml",
        "[tasks.first.env]\nAUDIT_VALUE = \
         'bare'\n[tasks.\"root:package.json#first\".env]\nAUDIT_VALUE = 'qualified'\n",
    );
    fixture.executable(
        "bin/npm",
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 11.0.0; else printf '%s' \
         \"$AUDIT_VALUE\"; fi\n",
    );
    let output = fixture.run(&["run", "root:package.json#first"], "false");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"qualified");
}

fn member_task_config_fixture(config: &str) -> Fixture {
    let fixture = Fixture::new();
    std::fs::create_dir_all(fixture.0.join(".git")).unwrap();
    fixture.file(
        "package.json",
        r#"{"name":"root","private":true,"packageManager":"npm@11.0.0","workspaces":["app"],"scripts":{"first":"echo root"}}"#,
    );
    std::fs::create_dir_all(fixture.0.join("app")).unwrap();
    fixture.file(
        "app/package.json",
        r#"{"name":"app","scripts":{"first":"echo member"}}"#,
    );
    fixture.file("Makefile", "first:\n\t@echo root-make\n");
    fixture.executable(
        "bin/make",
        r#"#!/bin/sh
for arg do
  case "$arg" in
    --version) echo 11.0.0; exit 0;;
    --print-data-base) exit 2;;
  esac
done
printf '%s\n' "$*" >> "$AUDIT_LOG"
"#,
    );
    fixture.executable(
        "bin/npm",
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 11.0.0; else printf 'member:%s\\n' \
         \"$AUDIT_VALUE\"; fi\n",
    );
    fixture.file("runner.toml", config);
    fixture
}

#[test]
fn root_task_settings_do_not_escape_into_member_dispatch() {
    let fixture = member_task_config_fixture(
        r#"
[env]
AUDIT_VALUE = "project"
[tasks.first]
source = "make"
pm = "bun"
runtime.javascript = "deno"
[tasks.first.output]
progress = false
[tasks.first.output.task]
stdout = false
[tasks.first.env]
AUDIT_VALUE = "root-bare"
[tasks."package.json:first".env]
AUDIT_VALUE = "root-source"
"#,
    );
    for (dir, token) in [
        (".", "app:first"),
        (".", "app:package.json#first"),
        ("app", "first"),
        ("app", "package.json:first"),
    ] {
        for mode in [vec!["run", token], vec!["run", "-s", token]] {
            let mut args = vec!["--dir", dir];
            args.extend(mode);
            let output = fixture.run(&args, "false");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{args:?}: {stderr}");
            assert_eq!(output.stdout, b"member:project\n", "{args:?}");
            assert!(stderr.contains("→ package.json"), "{args:?}: {stderr}");
        }

        let output = fixture.run(&["--dir", dir, "why", token, "--json"], "false");
        assert!(
            output.status.success(),
            "{dir}/{token}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["selected"]["task"]["fqn"], "app:package.json#first");
        assert_eq!(report["output"]["stdout"], "inherit");
    }
}

#[test]
fn member_task_settings_override_only_their_own_scope() {
    let fixture = member_task_config_fixture(
        r#"
[env]
AUDIT_VALUE = "project"
[tasks.first]
source = "make"
pm = "bun"
[tasks.first.output.task]
stdout = false
[tasks.first.env]
AUDIT_VALUE = "root"
[tasks."app:first"]
source = "package.json"
pm = "npm"
[tasks."app:first".env]
AUDIT_VALUE = "member"
[tasks."app:package.json#first".env]
AUDIT_VALUE = "member-fqn"
"#,
    );
    for (dir, token) in [(".", "app:first"), ("app", "first")] {
        let output = fixture.run(&["--dir", dir, "run", token], "false");
        assert!(
            output.status.success(),
            "{dir}/{token}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"member:member-fqn\n");
    }
}

#[test]
fn source_specific_task_pins_survive_scoped_selection_and_preview() {
    for key in ["package.json:first", "root:package.json#first"] {
        let fixture = Fixture::new();
        fixture.file("Makefile", "first:\n\t@echo make\n");
        fixture.file(
            "runner.toml",
            &format!("[tasks.\"{key}\"]\nsource = 'make'\n"),
        );
        fixture.executable(
            "bin/make",
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 11.0.0; else printf 'make:%s\\n' \
             \"$*\"; fi\n",
        );
        let run = fixture.run(&["run", "first"], "false");
        assert!(
            run.status.success(),
            "{key}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(run.stdout, b"make:first\n", "{key}");

        let why = fixture.run(&["why", "first", "--json"], "false");
        assert!(
            why.status.success(),
            "{key}: {}",
            String::from_utf8_lossy(&why.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&why.stdout).unwrap();
        assert_eq!(
            report["selected"]["task"]["kind"], "make",
            "{key}: {report}"
        );
        assert_eq!(
            report["selected"]["task"]["resolved"], "make first",
            "{key}: {report}"
        );
    }
}

#[test]
fn per_task_source_pins_cannot_move_between_root_and_member_scopes() {
    let fixture = member_task_config_fixture("[tasks.first]\nsource = 'package.json'\n");
    fixture.file(
        "package.json",
        r#"{"name":"root","private":true,"packageManager":"npm@11.0.0","workspaces":["app"]}"#,
    );
    for (dir, config) in [
        (".", "[tasks.first]\nsource = 'package.json'\n"),
        (".", "[tasks.\"make:first\"]\nsource = 'package.json'\n"),
        ("app", "[tasks.\"app:first\"]\nsource = 'make'\n"),
        (
            "app",
            "[tasks.\"app:package.json#first\"]\nsource = 'make'\n",
        ),
    ] {
        fixture.file("runner.toml", config);
        for verb in ["run", "why"] {
            let output = fixture.run(&["--dir", dir, verb, "first"], "false");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{dir}/{verb}/{config}: {stderr}");
            assert!(
                stderr.contains("defines no task named \"first\""),
                "{dir}/{verb}: {stderr}"
            );
            fixture.assert_not_executed();
        }
    }
    // Invocation-level source selection is still allowed to select another scope.
    fixture.file("runner.toml", "");
    let explicit = fixture.run(&["--source", "package.json", "run", "first"], "false");
    assert!(
        explicit.status.success(),
        "{}",
        String::from_utf8_lossy(&explicit.stderr)
    );
    assert_eq!(explicit.stdout, b"member:\n");
    let explicit = fixture.run(
        &["--dir", "app", "--source", "make", "run", "first"],
        "false",
    );
    assert!(
        explicit.status.success(),
        "{}",
        String::from_utf8_lossy(&explicit.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(fixture.0.join("executed")).unwrap(),
        "first\n"
    );
}

fn cargo_alias_collision_fixture(source: &str) -> Fixture {
    let fixture = Fixture::new();
    std::fs::create_dir_all(fixture.0.join("project/.git")).unwrap();
    std::fs::create_dir_all(fixture.0.join("project/.cargo")).unwrap();
    std::fs::create_dir_all(fixture.0.join(source).parent().unwrap()).unwrap();
    fixture.file(
        source,
        "[alias]\nlint = 'clippy'\nexternal_only = 'fmt --check'\n",
    );
    fixture.file(
        "project/Cargo.toml",
        "[package]\nname = 'project'\nversion = '0.1.0'\n",
    );
    fixture.file(
        "project/.cargo/config.toml",
        "[alias]\nproject_only = 'test'\n",
    );
    fixture.file("project/mise.toml", "[tasks.lint]\nrun = 'echo project'\n");
    fixture.executable(
        "bin/cargo",
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 1.90.0; else printf 'cargo:%s\\n' \
         \"$*\"; fi\n",
    );
    fixture.executable(
        "bin/mise",
        r#"#!/bin/sh
case "$1" in
  --version) echo 2026.1.0;;
  tasks) printf '[{"name":"lint","source":"%s/mise.toml","run":["echo project"]}]\n' "$PWD";;
  run) printf 'mise:%s\n' "$*";;
esac
"#,
    );
    fixture
}

#[test]
fn external_cargo_aliases_keep_their_origin_and_do_not_shadow_project_tasks() {
    for (source, relative_home) in [
        (".cargo/config.toml", false),
        ("cargo-home/config.toml", false),
        ("cargo-home/config.toml", true),
    ] {
        let fixture = cargo_alias_collision_fixture(source);
        let cargo_home = if relative_home {
            PathBuf::from("../cargo-home")
        } else {
            fixture.0.join("cargo-home")
        };
        let run = |args: &[&str]| {
            support::command(env!("CARGO_BIN_EXE_runner"))
                .env_clear()
                .env("PATH", fixture.0.join("bin"))
                .env("HOME", &fixture.0)
                .env("CARGO_HOME", &cargo_home)
                .env("RUNNER_DOWNLOAD", "false")
                .current_dir(fixture.0.join("project"))
                .args(args)
                .output()
                .unwrap()
        };

        let output = run(&["why", "lint", "--json"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            report["selected"]["task"]["kind"], "mise",
            "{source}: {report}"
        );
        assert_eq!(report["selected"]["match"]["rank"]["origin"], "project");
        let cargo = report["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|candidate| candidate["task"]["kind"] == "cargo")
            .unwrap_or_else(|| panic!("external Cargo candidate missing: {source}: {report}"));
        assert_eq!(
            cargo["task"]["source"],
            fixture.0.join(source).display().to_string()
        );
        assert_eq!(cargo["match"]["rank"]["origin"], "external");
        assert!(
            report["decision"]["reason"]
                .as_str()
                .unwrap()
                .contains("external configuration")
        );

        for (args, expected) in [
            (vec!["run", "lint"], "mise:run lint\n"),
            (vec!["run", "cargo:lint"], "cargo:lint\n"),
            (vec!["--source", "cargo", "run", "lint"], "cargo:lint\n"),
            (vec!["run", "external_only"], "cargo:external_only\n"),
        ] {
            let output = run(&args);
            assert!(
                output.status.success(),
                "{source}/{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                expected,
                "{source}/{args:?}"
            );
        }
        let human = run(&["why", "lint"]);
        assert!(
            human.status.success(),
            "{}",
            String::from_utf8_lossy(&human.stderr)
        );
        let stdout = String::from_utf8_lossy(&human.stdout);
        assert!(
            stdout.contains("origin=project") && stdout.contains("origin=external"),
            "{stdout}"
        );
    }
}

#[test]
fn why_and_run_both_refuse_an_old_node_task_runtime() {
    let fixture = Fixture::new();
    fixture.program("node");
    fixture.executable("bin/node", "#!/bin/sh\necho v20.0.0\n");
    for verb in ["why", "run"] {
        let output = fixture.run(&["--runtime", "node", verb, "first"], "false");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(text.contains("needs Node 22 or newer"), "{verb}: {text}");
        assert!(!output.status.success(), "{verb}: {text}");
        assert!(!text.contains("Invalid("), "{text}");
    }
    fixture.assert_not_executed();
}

#[test]
fn path_search_skips_a_nonexecutable_file() {
    let fixture = Fixture::new();
    fixture.file("bin/audit-host", "not executable");
    let later = fixture.0.join("later");
    std::fs::create_dir_all(&later).unwrap();
    write_executable(&later.join("audit-host"), "#!/bin/sh\necho executable\n");
    let output = support::command(env!("CARGO_BIN_EXE_runner"))
        .env_clear()
        .env("HOME", &fixture.0)
        .env(
            "PATH",
            std::env::join_paths([fixture.0.join("bin"), later]).unwrap(),
        )
        .env("RUNNER_DOWNLOAD", "false")
        .current_dir(&fixture.0)
        .args(["run", "audit-host"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "executable");
}

#[test]
fn unreadable_installed_package_never_becomes_a_fetch_plan() {
    let fixture = Fixture::new();
    let dir = fixture.0.join("node_modules/audit-dep");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir(dir.join("package.json")).unwrap();
    let output = fixture.run(
        &["--dry-run", "run", "--package", "audit-dep", "audit-dep"],
        "true",
    );
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("Network"));
    fixture.assert_not_executed();
}

#[test]
fn unrepresentable_project_path_never_hides_a_local_binary() {
    let fixture = Fixture::new();
    let moved = fixture.0.with_file_name(format!(
        "{}:colon",
        fixture.0.file_name().unwrap().to_string_lossy()
    ));
    std::fs::rename(&fixture.0, &moved).unwrap();
    let fixture = Fixture(moved);
    let bin = fixture.0.join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    write_executable(&bin.join("audit-local"), "#!/bin/sh\nexit 0\n");
    let output = fixture.run(&["--dry-run", "run", "audit-local"], "true");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("cannot construct the planned PATH"),
        "{stderr}"
    );
    assert!(!stderr.contains("npx"), "{stderr}");
    fixture.assert_not_executed();
}

#[test]
fn a_forced_install_without_files_or_executables_has_no_plan() {
    let fixture = Fixture::new();
    std::fs::remove_file(fixture.0.join("package.json")).unwrap();
    std::fs::remove_file(fixture.0.join("package-lock.json")).unwrap();
    std::fs::remove_file(fixture.0.join("bin/npm")).unwrap();
    let output = fixture.run(
        &["--pm", "npm", "--dry-run", "install", "--no-tools"],
        "true",
    );
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("argv:"));
    fixture.assert_not_executed();
}

#[test]
fn a_disabled_tools_step_never_runs_mise() {
    let fixture = Fixture::new();
    fixture.file("mise.toml", "");
    fixture.file("runner.toml", "[install]\ntools = false\n");
    fixture.program("mise");
    fixture.executable(
        "bin/mise",
        "#!/bin/sh\ncase \"$1\" in tasks) echo '[]';; bin-paths) :;; *) echo mise >> \
         \"$AUDIT_LOG\";; esac\n",
    );
    let output = fixture.run(&["install"], "true");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let logged = std::fs::read_to_string(fixture.0.join("executed")).unwrap();
    assert!(!logged.contains("mise"), "{logged}");
    assert!(logged.contains("install"), "{logged}");
}

#[test]
fn plug_n_play_packages_resolve_in_the_invoking_member() {
    let fixture = Fixture::new();
    fixture.file(
        "package.json",
        r#"{"name":"root","private":true,"packageManager":"yarn@4.0.0","workspaces":["packages/*"]}"#,
    );
    std::fs::remove_file(fixture.0.join("package-lock.json")).unwrap();
    fixture.file("yarn.lock", "");
    fixture.file(".pnp.cjs", "");
    let member = fixture.0.join("packages").join("web");
    std::fs::create_dir_all(&member).unwrap();
    fixture.file("packages/web/package.json", r#"{"name":"web"}"#);
    write_executable(
        &fixture.0.join("bin").join("yarn"),
        "#!/bin/sh\ncase \"$1\" in\n --version) echo 4.0.0;;\n bin) printf 'bin %s\\n' \"$(pwd \
         -P)\" >> \"$AUDIT_LOG\"; echo \
         '{\"name\":\"tsc\",\"source\":\"typescript\",\"path\":\"/x/tsc\"}';;\n *) printf '%s\\n' \
         \"$*\" >> \"$AUDIT_LOG\";;\nesac\n",
    );
    let output = support::command(env!("CARGO_BIN_EXE_runner"))
        .env_clear()
        .env("PATH", fixture.0.join("bin"))
        .env("HOME", fixture.0.join("bin"))
        .env("AUDIT_LOG", fixture.0.join("executed"))
        .env("RUNNER_DOWNLOAD", "false")
        .current_dir(&member)
        .args(["run", "--package", "typescript", "tsc"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let logged = std::fs::read_to_string(fixture.0.join("executed")).unwrap();
    assert!(
        logged
            .lines()
            .any(|line| line == format!("bin {}", member.canonicalize().unwrap().display())),
        "{logged}"
    );
}
