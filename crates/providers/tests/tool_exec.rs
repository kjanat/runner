//! Explicit package execution stays separate from task and local command execution.

use std::ffi::OsString;
use std::sync::atomic::{AtomicUsize, Ordering};

use runner_core::{
    Choice, Declared, Evidence, Layer, Op, Policy, Present, Project, ProviderId, Reach, Refusal,
    Scope, Tree, Trust, Unsafe, Weight, plan_with,
};
use runner_providers::REGISTRY;

struct Fixture(Tree);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "runner-tool-exec-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        Self(Tree {
            cwd: root.clone(),
            root,
            members: vec![],
        })
    }

    fn present(&self, provider: ProviderId, variant: Option<&str>) -> Present {
        Present {
            provider,
            scope: Scope::Root,
            version: None,
            bin_dirs: vec![self.0.root.join("node_modules/.bin")],
            because: vec![Evidence {
                provider: Some(provider),
                signal: None,
                at: self.0.root.clone(),
                scope: Scope::Root,
                weight: Weight::Configured,
                declared: variant.map(|variant| Declared::Variant(variant.to_owned())),
            }],
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0.root);
    }
}

#[test]
fn package_execution_uses_each_providers_package_runner() {
    let fixture = Fixture::new();
    let args = [
        "--help",
        "--no-download",
        "--pm",
        "bun",
        "with spaces",
        "--",
    ]
    .map(str::to_owned);
    for (id, variant, name, prefix) in [
        (ProviderId::Npm, None, "@scope/tool@2", vec!["npx"]),
        (ProviderId::Node, None, "@scope/tool@2", vec!["npx"]),
        (ProviderId::Bun, None, "@scope/tool@2", vec!["bun", "x"]),
        (ProviderId::Pnpm, None, "@scope/tool@2", vec!["pnpm", "dlx"]),
        (
            ProviderId::Yarn,
            Some("berry"),
            "@scope/tool@2",
            vec!["yarn", "dlx"],
        ),
        (ProviderId::Uv, None, "ruff@0.12.0", vec!["uvx"]),
        (
            ProviderId::Deno,
            None,
            "jsr:@std/http/file-server",
            vec!["deno", "x"],
        ),
        (
            ProviderId::Go,
            None,
            "golang.org/x/tools/cmd/godoc@latest",
            vec!["go", "run"],
        ),
    ] {
        let present = fixture.present(id, variant);
        let project = Project {
            present: vec![present.clone()],
            ..Project::default()
        };
        let made = plan_with(
            &fixture.0,
            &project,
            &Policy::default(),
            &present,
            &Op::ExecTool { name, args: &args },
            &REGISTRY,
        )
        .unwrap();
        let expected: Vec<OsString> = prefix
            .into_iter()
            .chain([name])
            .chain(args.iter().map(String::as_str))
            .map(OsString::from)
            .collect();
        assert_eq!(made.argv, expected, "{id:?}");
        assert_eq!(made.provider, Some(id));
        assert_eq!(made.reach, Reach::Network);
        assert_eq!(made.trust, Trust::Host);
        assert_eq!(made.path_prepend, Vec::<std::path::PathBuf>::new());
        assert_eq!(made.cwd, fixture.0.cwd);
        assert_eq!(made.scope, Scope::Root);
    }
}

#[test]
fn package_execution_uses_the_selected_bun_runtime() {
    let fixture = Fixture::new();
    let present = fixture.present(ProviderId::Bun, None);
    let policy = Policy {
        runtime: Some(Choice {
            id: ProviderId::Bun,
            from: Layer::Cli,
        }),
        ..Policy::default()
    };
    let made = plan_with(
        &fixture.0,
        &Project::default(),
        &policy,
        &present,
        &Op::ExecTool {
            name: "eslint@9",
            args: &["--version".into()],
        },
        &REGISTRY,
    )
    .unwrap();
    assert_eq!(
        made.argv,
        ["bun", "x", "--bun", "eslint@9", "--version"].map(OsString::from)
    );
    assert_eq!(made.decided_by, [Layer::Cli]);
}

#[test]
fn a_package_runner_keeps_the_invocation_scope_and_ignores_task_environment() {
    let mut fixture = Fixture::new();
    let member = Scope::Member {
        name: "site".into(),
        dir: fixture.0.root.join("site"),
    };
    std::fs::create_dir_all(fixture.0.root.join("site/src")).unwrap();
    fixture.0.cwd = fixture.0.root.join("site/src");
    fixture.0.members.push(member.clone());
    let present = fixture.present(ProviderId::Npm, None);
    let mut policy = Policy::default();
    policy.env.project.insert("PROJECT".into(), "yes".into());
    policy
        .env
        .task
        .entry("tool".into())
        .or_default()
        .insert("TASK_ONLY".into(), "no".into());
    let made = plan_with(
        &fixture.0,
        &Project::default(),
        &policy,
        &present,
        &Op::ExecTool {
            name: "tool",
            args: &[],
        },
        &REGISTRY,
    )
    .unwrap();
    assert_eq!(made.scope, member);
    assert_eq!(made.cwd, fixture.0.cwd);
    assert_eq!(made.env, [("PROJECT".into(), "yes".into())]);
}

#[test]
fn yarn_classic_and_unsupported_managers_never_run_a_package_as_a_task() {
    let fixture = Fixture::new();
    for (id, variant) in [
        (ProviderId::Yarn, None),
        (ProviderId::Yarn, Some("classic")),
        (ProviderId::Cargo, None),
        (ProviderId::Poetry, None),
        (ProviderId::Mise, None),
    ] {
        let present = fixture.present(id, variant);
        let project = Project {
            present: vec![present.clone(), fixture.present(ProviderId::Npm, None)],
            ..Project::default()
        };
        assert_eq!(
            plan_with(
                &fixture.0,
                &project,
                &Policy::default(),
                &present,
                &Op::ExecTool {
                    name: "tool",
                    args: &[],
                },
                &REGISTRY,
            ),
            Err(Refusal::NoCapability {
                provider: id,
                op: "exec-tool",
                chosen_by: None,
            }),
            "{id:?} {variant:?}",
        );
    }
}

#[test]
fn package_names_cannot_be_package_runner_flags_or_local_node_files() {
    let fixture = Fixture::new();
    for (id, variant) in [
        (ProviderId::Npm, None),
        (ProviderId::Node, None),
        (ProviderId::Bun, None),
        (ProviderId::Pnpm, None),
        (ProviderId::Yarn, Some("berry")),
        (ProviderId::Uv, None),
        (ProviderId::Deno, None),
    ] {
        let present = fixture.present(id, variant);
        for name in [
            "",
            "--help",
            "-p",
            "./tool",
            "../tool",
            "/bin/echo",
            "C:\\tool",
        ] {
            assert_eq!(
                plan_with(
                    &fixture.0,
                    &Project::default(),
                    &Policy::default(),
                    &present,
                    &Op::ExecTool { name, args: &[] },
                    &REGISTRY,
                ),
                Err(Refusal::Unsafe(Unsafe::NameShape {
                    name: name.to_owned(),
                    provider: id,
                })),
                "{id:?} {name}",
            );
        }
    }
}

#[test]
fn go_package_execution_preserves_local_path_reach() {
    let fixture = Fixture::new();
    let present = fixture.present(ProviderId::Go, None);
    for name in ["./cmd/tool", ".", ".."] {
        let made = plan_with(
            &fixture.0,
            &Project::default(),
            &Policy::default(),
            &present,
            &Op::ExecTool { name, args: &[] },
            &REGISTRY,
        )
        .unwrap();
        assert_eq!(made.argv, ["go", "run", name].map(OsString::from));
        assert_eq!(made.reach, Reach::Local, "{name}");
    }
}
