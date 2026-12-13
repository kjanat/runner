//! One command and everything that produced it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::capability::{
    Discovery, ExecCap, Frozen, InstallCap, NameShape, RunTaskCap, ScriptMechanism,
};
use crate::cascade::{CASCADE, Cap, Need, Rung};
use crate::env::project_may_set;
use crate::evidence::{Evidence, Present, Weight};
use crate::op::Op;
use crate::policy::{Choice, Layer, Policy, ScriptPolicy, TrustPolicy};
use crate::probe::probe_with;
use crate::provider::{Ecosystem, Kind, ProviderId};
use crate::reach::Reach;
use crate::registry::{Provider, Registry};
use crate::resolve::Project;
use crate::scope::Scope;
use crate::task::Task;
use crate::template::{Request, ScriptRequest, Template};
use crate::tree::Tree;
use crate::verbosity::Verbosity;

/// Whose `PATH` a plan runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Trust {
    /// The user's `PATH` only.
    Host,
    /// Project bin dirs first.
    Project,
}

/// A request the provider could not honour in full.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clamp {
    /// What was asked for.
    pub requested: String,
    /// What the plan does instead.
    pub granted: String,
    /// The provider's reason.
    pub reason: &'static str,
}

/// One command, complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The provider that owns the command. `None` for a file on disk or a
    /// binary a search path holds.
    pub provider: Option<ProviderId>,
    /// The file or binary a rung found, when no provider owns the command.
    pub found: Option<PathBuf>,
    /// Program first.
    pub argv: Vec<OsString>,
    /// Working directory.
    pub cwd: PathBuf,
    /// Environment added to the inherited one.
    pub env: Vec<(OsString, OsString)>,
    /// Inherited variables removed from the child.
    pub env_remove: Vec<OsString>,
    /// Directories put before `PATH`. Empty when trust is `Host`.
    pub path_prepend: Vec<PathBuf>,
    /// Whose `PATH`.
    pub trust: Trust,
    /// Whether the command can fetch.
    pub reach: Reach,
    /// Requests the provider clamped.
    pub clamps: Vec<Clamp>,
    /// Provider findings from planning.
    pub warnings: Vec<crate::Warning>,
    /// The evidence that produced the plan.
    pub because: Vec<Evidence>,
    /// The layers that decided it.
    pub decided_by: Vec<Layer>,
    /// The scope it runs in.
    pub scope: Scope,
    /// The runtime that takes another's place for this command.
    pub stand_in: Option<StandIn>,
}

/// A runtime answering to another runtime's program name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StandIn {
    /// The runtime that runs.
    pub runtime: ProviderId,
    /// The runtime whose program name it answers to.
    pub replaces: ProviderId,
}

impl Plan {
    /// The program, when the argv has one.
    #[must_use]
    pub fn program(&self) -> Option<&Path> {
        self.argv.first().map(Path::new)
    }
}

/// Why no plan was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// An observation or input could not be interpreted safely.
    Invalid(String),
    /// Observation failed with an operating-system error.
    Observation {
        /// The original I/O error kind.
        kind: std::io::ErrorKind,
        /// The contextual error message.
        message: String,
    },
    /// A runtime recognises a file type but cannot execute it.
    UnsupportedFile {
        /// The selected runtime.
        provider: ProviderId,
        /// The source file.
        file: PathBuf,
        /// The provider's capability limitation.
        reason: &'static str,
        /// The origin of the runtime choice.
        chosen_by: Option<Layer>,
        /// Runtime providers accepting this file under the observed capabilities.
        alternatives: Vec<ProviderId>,
    },
    /// Nothing on the cascade took the name.
    NotFound {
        /// The name.
        name: String,
        /// The rungs tried, in order.
        tried: Vec<Rung>,
    },
    /// A name has close known matches, but no exact local match.
    Suggestions {
        /// The requested name.
        name: String,
        /// Corrections to offer without executing them.
        candidates: Vec<String>,
        /// The rungs visited before offering corrections.
        tried: Vec<Rung>,
    },
    /// A task addressed by source or scope does not exist there.
    NoTask {
        /// The task name.
        name: String,
        /// The source the address named.
        source: Option<ProviderId>,
        /// The scope the address named, as spelled.
        scope: Option<String>,
    },
    /// A network rung was refused by policy or the user.
    Declined {
        /// The name.
        name: String,
        /// The rung that would have fetched.
        rung: Rung,
        /// The command that would have run.
        argv: Vec<OsString>,
    },
    /// The provider has no capability for the op.
    NoCapability {
        /// The provider.
        provider: ProviderId,
        /// The op.
        op: &'static str,
        /// The layer that chose the provider, when one did.
        chosen_by: Option<Layer>,
    },
    /// No present provider can take the op.
    NoProvider {
        /// The op.
        op: &'static str,
    },
    /// More than one provider could take the request.
    Ambiguous {
        /// The task name.
        name: String,
        /// Every candidate and its scope.
        candidates: Vec<(ProviderId, Scope)>,
    },
    /// The selected test runner found nothing to run.
    NoTests {
        /// The provider whose runner looked.
        provider: ProviderId,
        /// The directory it looked under.
        dir: PathBuf,
        /// The file patterns it looked for.
        patterns: Vec<String>,
    },
    /// The chosen source defines no task by this name.
    NoSourceTask {
        /// The chosen source.
        source: ProviderId,
        /// The task name.
        name: String,
    },
    /// A frozen install was asked of a provider whose lockfile is absent.
    NoLockfile {
        /// The provider.
        provider: ProviderId,
        /// The directory the lockfile would be in.
        dir: PathBuf,
        /// The lockfile names the provider recognises.
        lockfiles: Vec<String>,
    },
    /// The request would cross a trust boundary.
    Unsafe(Unsafe),
}

impl From<std::io::Error> for Refusal {
    fn from(error: std::io::Error) -> Self {
        Self::Observation {
            kind: error.kind(),
            message: error.to_string(),
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::Observation { message, .. } => f.write_str(message),
            Self::UnsupportedFile { file, reason, .. } => {
                write!(f, "cannot run {}: {reason}", file.display())
            }
            Self::NotFound { name, tried } => write!(
                f,
                "{name} was not found; tried {}",
                tried
                    .iter()
                    .map(|rung| rung.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Suggestions {
                name, candidates, ..
            } => write!(
                f,
                "unknown task or command {name:?}; did you mean {}?",
                candidates
                    .iter()
                    .map(|candidate| format!("`{candidate}`"))
                    .collect::<Vec<_>>()
                    .join(" or ")
            ),
            Self::NoTask { name, scope, .. } => match scope {
                Some(scope) => write!(f, "task {name} not found in {scope}"),
                None => write!(f, "task {name} not found in the named source"),
            },
            Self::Declined { name, rung, .. } => {
                write!(
                    f,
                    "download policy refused {name} at the {} rung",
                    rung.name
                )
            }
            Self::NoCapability { op, .. } => write!(f, "the selected provider cannot {op}"),
            Self::NoProvider { op } => write!(f, "no observed provider can {op}"),
            Self::Ambiguous { name, candidates } => write!(
                f,
                "ambiguous task {name}; qualify its source and scope ({})",
                candidates
                    .iter()
                    .map(|(_, scope)| scope.label())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::NoTests { dir, patterns, .. } => write!(
                f,
                "no test files found under {}: expected one of {}",
                dir.display(),
                patterns.join(", ")
            ),
            Self::NoSourceTask { name, .. } => {
                write!(f, "the chosen source defines no task named {name}")
            }
            Self::NoLockfile { dir, lockfiles, .. } => write!(
                f,
                "no lockfile under {}: a frozen install needs one of {}; install without --frozen \
                 to create it",
                dir.display(),
                lockfiles.join(", ")
            ),
            Self::Unsafe(Unsafe::LoaderHook { name }) => write!(
                f,
                "project configuration may not set loader variable {name}"
            ),
            Self::Unsafe(Unsafe::NameShape { name, .. }) => {
                write!(f, "the selected provider cannot execute the name {name}")
            }
            Self::Unsafe(Unsafe::EscapesRoot { path }) => {
                write!(f, "{} resolves outside the project root", path.display())
            }
        }
    }
}

impl std::error::Error for Refusal {}

/// A trust boundary a request would cross.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unsafe {
    /// A project-trust env layer sets a loader hook.
    LoaderHook {
        /// The variable.
        name: String,
    },
    /// A name of the wrong shape for the exec primitive.
    NameShape {
        /// The name.
        name: String,
        /// The provider.
        provider: ProviderId,
    },
    /// A path that resolves outside the root.
    EscapesRoot {
        /// The path.
        path: PathBuf,
    },
}

/// Directories test discovery never descends into.
pub const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "dist",
    "build",
    "out",
    "coverage",
    "target",
    "vendor",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
];

impl NameShape {
    /// The shape of `name`. A scoped package name counts as bare.
    #[must_use]
    pub fn of(name: &str) -> Self {
        if name.starts_with("jsr:") || name.starts_with("npm:") {
            return Self::REGISTRY;
        }
        if name.contains('#') || has_scheme(name) {
            return Self::REMOTE;
        }
        let rest = name
            .strip_prefix('@')
            .and_then(|scoped| scoped.split_once('/'))
            .map_or(name, |(_, rest)| rest);
        if rest.contains(['/', '\\']) || rest.starts_with('.') {
            Self::PATH_LIKE
        } else if rest.contains('@') {
            Self::VERSIONED
        } else {
            Self::BARE
        }
    }
}

fn has_scheme(name: &str) -> bool {
    name.split_once(':').is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme.starts_with(|first: char| first.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|part| part.is_ascii_alphanumeric() || matches!(part, '+' | '-' | '.'))
    })
}

/// Turn one request into one command, choosing the provider.
///
/// The provider is the policy's runtime choice when it can do the op, then
/// the policy's package-manager choice, then each present provider that can,
/// in the project's own order.
///
/// # Errors
///
/// `NoCapability` when no present provider can do the op, `Unsafe` when the
/// request crosses a trust boundary.
pub fn plan(
    tree: &Tree,
    project: &Project,
    policy: &Policy,
    op: &Op<'_>,
    registry: &Registry,
) -> Result<Plan, Refusal> {
    let runtime_takes = |choice: &Choice| match op {
        Op::Run { task, .. } => registry
            .by_id(choice.id)
            .caps
            .run_task
            .is_some_and(|cap| cap.sources.contains(&task.source)),
        Op::Test { .. } | Op::Exec { .. } | Op::ExecTool { .. } => true,
        Op::Command { name, .. } => registry
            .by_id(choice.id)
            .caps
            .commands
            .iter()
            .any(|command| command.name == *name),
        _ => false,
    };
    if let Some(choice) = &policy.runtime
        && runtime_takes(choice)
    {
        if project.present_in(choice.id, &op_scope(tree, op)).is_none() {
            return Err(Refusal::Invalid(format!(
                "no evidence for runtime {}",
                registry.by_id(choice.id).label
            )));
        }
        refuse_both_chosen(policy, choice, op, registry)?;
    }
    if let Op::Run { task, .. } = op {
        refuse_unfit_managers(project, policy, task, op, registry)?;
    }
    let mut held = absent_test_managers(tree, project, policy, op, registry);
    let mut last = None;
    for present in candidates(tree, project, policy, op, registry) {
        let ecosystem = registry.by_id(present.provider).ecosystem;
        if held.iter().any(|(blocked, _)| *blocked == ecosystem) {
            continue;
        }
        let chosen = chosen_test_pm(policy, op, present.provider);
        let outcome = plan_with(tree, project, policy, present, op, registry)
            .map_err(|refusal| chosen_by(refusal, chosen));
        match outcome {
            Ok(made) => return Ok(under_runtime(made, policy, registry)),
            Err(refusal @ Refusal::Unsafe(_)) => return Err(refusal),
            Err(refusal) if chosen.is_some() => held.push((ecosystem, refusal)),
            Err(refusal)
                if matches!(op, Op::Test { .. })
                    && policy
                        .runtime
                        .as_ref()
                        .is_some_and(|choice| choice.id == present.provider) =>
            {
                return Err(refusal);
            }
            Err(refusal @ (Refusal::NoTests { .. } | Refusal::NoCapability { .. }))
                if !matches!(last, Some(Refusal::NoTests { .. })) =>
            {
                last = Some(refusal);
            }
            Err(Refusal::NoTests { .. } | Refusal::NoCapability { .. }) => {}
            Err(refusal) => return Err(refusal),
        }
    }
    if let Some((_, refusal)) = held.into_iter().next() {
        return Err(refusal);
    }
    Err(last.unwrap_or_else(|| Refusal::NoProvider { op: op.name() }))
}

/// Refuse a package manager chosen for `task` that cannot dispatch its source.
/// A `[tasks.<name>]` choice binds whenever a manager dispatches the source;
/// `--pm` and `RUNNER_PM` bind only when several do.
fn refuse_unfit_managers(
    project: &Project,
    policy: &Policy,
    task: &Task,
    op: &Op<'_>,
    registry: &Registry,
) -> Result<(), Refusal> {
    let dispatches = |provider: &Provider| {
        provider
            .caps
            .run_task
            .is_some_and(|cap| cap.sources.contains(&task.source))
    };
    let managers = registry
        .of_kind(Kind::PACKAGE_MANAGER)
        .filter(|provider| dispatches(provider))
        .count();
    for choice in policy.pm.0.values() {
        let provider = registry.by_id(choice.id);
        if dispatches(provider) && project.present_in(choice.id, &task.scope).is_none() {
            return Err(Refusal::Invalid(format!(
                "no evidence for package manager {}",
                provider.label
            )));
        }
        let binds = match &choice.from {
            Layer::ConfigFile(_) => managers > 0,
            Layer::Cli | Layer::Env => managers > 1,
            Layer::Manifest(_) | Layer::Lockfile(_) | Layer::Probe => false,
        };
        if binds && !dispatches(provider) {
            return Err(Refusal::NoCapability {
                provider: choice.id,
                op: op.name(),
                chosen_by: Some(choice.from.clone()),
            });
        }
    }
    Ok(())
}

/// Each explicitly chosen test manager with no evidence in scope, by the
/// ecosystem whose other runners it holds back.
fn absent_test_managers(
    tree: &Tree,
    project: &Project,
    policy: &Policy,
    op: &Op<'_>,
    registry: &Registry,
) -> Vec<(Ecosystem, Refusal)> {
    policy
        .pm
        .0
        .values()
        .filter(|choice| {
            chosen_test_pm(policy, op, choice.id).is_some()
                && project.present_in(choice.id, &op_scope(tree, op)).is_none()
        })
        .map(|choice| {
            let provider = registry.by_id(choice.id);
            (
                provider.ecosystem,
                Refusal::Invalid(format!(
                    "no evidence for package manager {}",
                    provider.label
                )),
            )
        })
        .collect()
}

fn chosen_test_pm<'a>(policy: &'a Policy, op: &Op<'_>, id: ProviderId) -> Option<&'a Choice> {
    policy
        .pm
        .0
        .values()
        .find(|choice| choice.id == id && choice.from.is_explicit())
        .filter(|_| matches!(op, Op::Test { .. }))
}

fn chosen_by(refusal: Refusal, chosen: Option<&Choice>) -> Refusal {
    match (refusal, chosen) {
        (
            Refusal::NoCapability {
                provider,
                op,
                chosen_by: None,
            },
            Some(choice),
        ) => Refusal::NoCapability {
            provider,
            op,
            chosen_by: Some(choice.from.clone()),
        },
        (refusal, _) => refusal,
    }
}

/// Whether `pm` runs its tasks on `runtime`, itself or with `runtime` standing
/// in for the runtime `pm` runs on.
fn runs_under(pm: ProviderId, runtime: ProviderId, registry: &Registry) -> bool {
    let runs_on = registry.by_id(pm).caps.runs_on;
    runs_on == Some(runtime)
        || registry
            .by_id(runtime)
            .caps
            .stands_in
            .is_some_and(|stand_in| runs_on == Some(stand_in.replaces))
}

/// The chosen package managers that run on the chosen runtime.
fn on_runtime<'p>(policy: &'p Policy, registry: &Registry) -> impl Iterator<Item = &'p Choice> {
    let registry = *registry;
    policy.pm.0.values().filter(move |pm| {
        policy
            .runtime
            .as_ref()
            .is_some_and(|runtime| runs_under(pm.id, runtime.id, &registry))
    })
}

/// `made` with the chosen runtime standing in for the runtime its package
/// manager runs on.
fn under_runtime(mut made: Plan, policy: &Policy, registry: &Registry) -> Plan {
    if let (Some(provider), Some(runtime)) = (made.provider, &policy.runtime)
        && let Some(runs_on) = registry.by_id(provider).caps.runs_on
        && runs_on != runtime.id
        && let Some(stand_in) = registry.by_id(runtime.id).caps.stands_in
        && stand_in.replaces == runs_on
    {
        made.stand_in = Some(StandIn {
            runtime: runtime.id,
            replaces: runs_on,
        });
        if !made.decided_by.contains(&runtime.from) {
            made.decided_by.push(runtime.from.clone());
        }
    }
    made
}

/// Refuse a JavaScript package-manager choice beside a runtime choice that
/// takes `op` itself and the package manager does not run on.
fn refuse_both_chosen(
    policy: &Policy,
    runtime: &Choice,
    op: &Op<'_>,
    registry: &Registry,
) -> Result<(), Refusal> {
    let Some((pm, runs_on)) = policy.pm.0.values().find_map(|pm| {
        let runs_on = registry.by_id(pm.id).caps.runs_on?;
        (pm.id != runtime.id && !runs_under(pm.id, runtime.id, registry)).then_some((pm, runs_on))
    }) else {
        return Ok(());
    };
    let runtime = registry.by_id(runtime.id).label;
    Err(Refusal::Invalid(format!(
        "runner cannot run {} under package manager {} on runtime {runtime}: {runtime} does not \
         stand in for {}",
        match op {
            Op::Run { .. } => "the task",
            Op::Test { .. } => "the tests",
            _ => "the command",
        },
        registry.by_id(pm.id).label,
        registry.by_id(runs_on).label,
    )))
}

/// The scope `op` runs in: a task's own, a file's, or the invocation's.
fn op_scope(tree: &Tree, op: &Op<'_>) -> Scope {
    match op {
        Op::Run { task, .. } => task.scope.clone(),
        Op::RunFile { file, .. } => scope_at(tree, file),
        _ => scope_at(tree, &tree.cwd),
    }
}

/// The deepest workspace scope containing the resolved path.
#[must_use]
pub fn scope_at(tree: &Tree, path: &Path) -> Scope {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    tree.members
        .iter()
        .filter(|scope| matches!(scope, Scope::Member { dir, .. } if path.starts_with(dir.canonicalize().unwrap_or_else(|_| dir.clone()))))
        .max_by_key(|scope| scope_dir(tree, scope).components().count())
        .cloned()
        .unwrap_or(Scope::Root)
}

/// The present providers that may take `op`, policy choices first.
fn candidates<'a>(
    tree: &Tree,
    project: &'a Project,
    policy: &Policy,
    op: &Op<'_>,
    registry: &Registry,
) -> Vec<&'a Present> {
    let scope = op_scope(tree, op);
    let mut ordered: Vec<&Present> = Vec::new();
    let mut push = |present: &'a Present| {
        if !ordered.iter().any(|seen| std::ptr::eq(*seen, present)) {
            ordered.push(present);
        }
    };
    let by_choice = |choice: &Choice| project.present_in(choice.id, &scope);
    // Native commands belong to the runtime itself, even when a package
    // manager invokes the project's scripts under that runtime.
    if matches!(op, Op::Command { .. })
        && let Some(present) = policy.runtime.as_ref().and_then(by_choice)
    {
        push(present);
    }
    for present in on_runtime(policy, registry).filter_map(by_choice) {
        push(present);
    }
    if let Some(present) = policy.runtime.as_ref().and_then(by_choice) {
        push(present);
    }
    for choice in policy.pm.0.values() {
        if let Some(present) = by_choice(choice) {
            push(present);
        }
    }
    if let Op::Run { task, .. } = op
        && let Some(present) = project.for_source(task.source, &scope, policy, registry)
    {
        push(present);
    }
    for observed in &project.present {
        let Some(present) = project.present_in(observed.provider, &scope) else {
            continue;
        };
        let provider = registry.by_id(present.provider);
        let manager = provider.kind.contains(Kind::TOOL_MANAGER);
        if (provider.kind == Kind::RUNTIME
            && !matches!(op, Op::RunFile { .. } | Op::Command { .. }))
            || (manager && matches!(op, Op::Exec { .. } | Op::ExecTool { .. }))
        {
            continue;
        }
        push(present);
    }
    if matches!(op, Op::Command { .. }) {
        ordered.retain(|present| command_provider(project, policy, present, &scope, registry));
    }
    ordered
}

/// A native command comes from the chosen runtime or package manager. In
/// the absence of an override, use the same dispatcher as project tasks;
/// a second lockfile must not turn an unrelated name into another manager's
/// native command.
fn command_provider(
    project: &Project,
    policy: &Policy,
    present: &Present,
    scope: &Scope,
    registry: &Registry,
) -> bool {
    let provider = registry.by_id(present.provider).for_present(present);
    let shares_source = |other: &Provider| {
        provider
            .caps
            .run_task
            .zip(other.caps.run_task)
            .is_some_and(|(ours, theirs)| {
                ours.sources
                    .iter()
                    .any(|source| theirs.sources.contains(source))
            })
    };
    if let Some(runtime) = &policy.runtime
        && let selected = registry.by_id(runtime.id)
        && (selected.ecosystem == provider.ecosystem || shares_source(selected))
    {
        return present.provider == runtime.id;
    }
    if let Some(chosen) = policy.pm.get(provider.ecosystem) {
        return present.provider == chosen.id;
    }
    if let Some(chosen) = policy
        .pm
        .0
        .values()
        .find(|choice| shares_source(registry.by_id(choice.id)))
    {
        return present.provider == chosen.id;
    }
    if provider.kind.contains(Kind::PACKAGE_MANAGER)
        && let Some(cap) = provider.caps.run_task
    {
        return cap.sources.iter().any(|source| {
            project
                .for_source(*source, scope, policy, registry)
                .is_some_and(|chosen| std::ptr::eq(chosen, present))
        });
    }
    true
}

fn optional_file(path: &Path) -> std::io::Result<bool> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(std::io::Error::new(
            error.kind(),
            format!("{}: {error}", path.display()),
        )),
    }
}

fn assert_provider_template(program: &str, template: Template) {
    let shell = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    let shell = shell.trim_end_matches(".exe");
    for piece in template.0 {
        let crate::Piece::Lit(flag) = piece else {
            continue;
        };
        let flag = flag.to_ascii_lowercase();
        let command_string = match shell {
            "sh" | "bash" | "zsh" | "dash" | "ksh" | "mksh" | "ash" | "fish" => {
                flag.starts_with('-') && !flag.starts_with("--") && flag.contains('c')
            }
            "cmd" => flag == "/c" || flag == "/k",
            "powershell" | "pwsh" => flag.strip_prefix('-').is_some_and(|flag| {
                !flag.is_empty()
                    && ("command".starts_with(flag) || "encodedcommand".starts_with(flag))
            }),
            _ => false,
        };
        debug_assert!(
            !command_string,
            "provider templates must not construct shell commands"
        );
    }
}

/// One op's program, argv template and the terms the command runs under.
struct Shape {
    program: Option<&'static str>,
    template: Template,
    reach: Reach,
    trust: Trust,
    cwd: PathBuf,
}

/// The values a render fills the template with, owned so the caller can
/// borrow the discovered files back into the request.
struct Fill<'a> {
    request: Request<'a>,
    files: Vec<PathBuf>,
}

/// Everything shaping an op reads.
struct Shaping<'c, 'a> {
    tree: &'c Tree,
    policy: &'c Policy,
    provider: &'c Provider,
    project: &'c Project,
    registry: &'c Registry,
    present: &'c Present,
    chosen_as_runtime: bool,
    op: Op<'a>,
}

impl<'a> Shaping<'_, 'a> {
    const fn refuse(&self) -> Refusal {
        Refusal::NoCapability {
            provider: self.provider.id,
            op: self.op.name(),
            chosen_by: None,
        }
    }

    /// Whether the op runs as the project or as the user.
    const fn trust(&self) -> Trust {
        if self.provider.kind.contains(Kind::TOOL_MANAGER) {
            Trust::Host
        } else {
            Trust::Project
        }
    }

    fn shape(&self, fill: &mut Fill<'a>) -> Result<Shape, Refusal> {
        match self.op {
            Op::Run { task, args } => self.run(fill, task, args),
            Op::RunDefault { args } => {
                fill.request.args = args;
                Ok(Shape {
                    program: self.provider.program,
                    template: self
                        .provider
                        .caps
                        .run_default
                        .ok_or_else(|| self.refuse())?,
                    reach: Reach::Local,
                    trust: Trust::Project,
                    cwd: scope_dir(self.tree, &self.present.scope),
                })
            }
            Op::Exec { name, args } => self.exec(fill, name, args),
            Op::ExecTool { name, args } => self.exec_tool(fill, name, args),
            Op::ExecPackage { package, bin, args } => {
                let cap = self
                    .provider
                    .caps
                    .package_exec
                    .ok_or_else(|| self.refuse())?;
                if !cap.accepts.contains(NameShape::of(bin)) {
                    return Err(Refusal::Unsafe(Unsafe::NameShape {
                        name: bin.to_owned(),
                        provider: self.provider.id,
                    }));
                }
                fill.request.package = Some(package);
                fill.request.name = Some(bin);
                fill.request.args = args;
                let template = self
                    .provider
                    .caps
                    .as_runtime
                    .and_then(|cap| cap.package_exec)
                    .filter(|_| self.chosen_as_runtime)
                    .unwrap_or(cap.argv);
                Ok(Shape {
                    program: cap.program.or(self.provider.program),
                    template,
                    reach: cap.reach,
                    trust: self.trust(),
                    cwd: self.tree.cwd.clone(),
                })
            }
            Op::RunFile { file, args } => self.run_file(fill, file, args),
            Op::Test { args } => self.test(fill, args),
            Op::Command { name, args } => {
                let cap = self
                    .provider
                    .caps
                    .commands
                    .iter()
                    .find(|command| command.name == name)
                    .ok_or_else(|| self.refuse())?;
                fill.request.name = Some(name);
                fill.request.args = args;
                Ok(Shape {
                    program: self.provider.program,
                    template: cap.argv,
                    reach: Reach::Local,
                    trust: Trust::Project,
                    cwd: self.tree.cwd.clone(),
                })
            }
            Op::Install { operations } => self.install(fill, operations),
            Op::Health { check } => self.health(check),
            Op::Clean => Err(self.refuse()),
        }
    }

    fn run(
        &self,
        fill: &mut Fill<'a>,
        task: &'a Task,
        args: &'a [String],
    ) -> Result<Shape, Refusal> {
        let template = run_task_template(self.provider, task.source, self.chosen_as_runtime)
            .ok_or_else(|| self.refuse())?;
        fill.request.task = Some(task.target.as_deref().unwrap_or(task.name.as_str()));
        fill.request.args = args;
        Ok(Shape {
            program: self.provider.program,
            template,
            reach: Reach::Local,
            trust: Trust::Project,
            cwd: scope_dir(self.tree, &task.scope),
        })
    }

    fn exec(
        &self,
        fill: &mut Fill<'a>,
        name: &'a str,
        args: &'a [String],
    ) -> Result<Shape, Refusal> {
        let cap = self.provider.caps.exec.ok_or_else(|| self.refuse())?;
        if !cap.accepts.contains(NameShape::of(name)) {
            return Err(Refusal::Unsafe(Unsafe::NameShape {
                name: name.to_owned(),
                provider: self.provider.id,
            }));
        }
        fill.request.name = Some(name);
        fill.request.args = args;
        Ok(Shape {
            program: cap.program.or(self.provider.program),
            template: self
                .provider
                .caps
                .as_runtime
                .and_then(|runtime| runtime.exec)
                .filter(|_| self.chosen_as_runtime)
                .unwrap_or(cap.argv),
            reach: exec_reach(&cap, name),
            trust: self.trust(),
            cwd: self.tree.cwd.clone(),
        })
    }

    fn exec_tool(
        &self,
        fill: &mut Fill<'a>,
        name: &'a str,
        args: &'a [String],
    ) -> Result<Shape, Refusal> {
        let cap = self.provider.caps.tool_exec.ok_or_else(|| self.refuse())?;
        if name.is_empty() || name.starts_with('-') || !cap.accepts.contains(NameShape::of(name)) {
            return Err(Refusal::Unsafe(Unsafe::NameShape {
                name: name.to_owned(),
                provider: self.provider.id,
            }));
        }
        fill.request.name = Some(name);
        fill.request.args = args;
        Ok(Shape {
            program: cap.program.or(self.provider.program),
            template: self
                .provider
                .caps
                .as_runtime
                .and_then(|runtime| runtime.tool_exec)
                .filter(|_| self.chosen_as_runtime)
                .unwrap_or(cap.argv),
            reach: exec_reach(&cap, name),
            trust: Trust::Host,
            cwd: self.tree.cwd.clone(),
        })
    }

    fn run_file(
        &self,
        fill: &mut Fill<'a>,
        source: &'a Path,
        args: &'a [String],
    ) -> Result<Shape, Refusal> {
        let cap = self.provider.caps.run_file.ok_or_else(|| self.refuse())?;
        if let Some(reason) = cap.refusal(source) {
            return Err(Refusal::UnsupportedFile {
                provider: self.provider.id,
                file: source.to_owned(),
                reason,
                alternatives: self.registry.file_runtimes(
                    source,
                    self.project,
                    &scope_at(self.tree, source),
                ),
                chosen_by: self
                    .policy
                    .runtime
                    .as_ref()
                    .filter(|choice| choice.id == self.provider.id)
                    .map(|choice| choice.from.clone()),
            });
        }
        let runs = cap.supports(source);
        let interpreted = self.chosen_as_runtime
            && read_shebang(source).is_some_and(|s| {
                Path::new(&s.program)
                    .file_name()
                    .and_then(|p| p.to_str())
                    .is_some_and(|name| self.provider.caps.file_interpreters.contains(&name))
            });
        if !runs && !interpreted {
            return Err(self.refuse());
        }
        fill.request.file = Some(source);
        fill.request.args = args;
        Ok(Shape {
            program: cap.program.or(self.provider.program),
            template: cap.argv,
            reach: Reach::Local,
            trust: Trust::Project,
            cwd: self.tree.cwd.clone(),
        })
    }

    fn test(&self, fill: &mut Fill<'a>, args: &'a [String]) -> Result<Shape, Refusal> {
        let cap = self.provider.caps.test.ok_or_else(|| self.refuse())?;
        let template = match cap.discovery {
            Discovery::Tool => cap.argv,
            Discovery::Files(patterns) => {
                if !args.iter().any(|arg| !arg.starts_with('-')) {
                    fill.files = discover(&self.tree.cwd, patterns);
                    if fill.files.is_empty() {
                        return Err(Refusal::NoTests {
                            provider: self.provider.id,
                            dir: self.tree.cwd.clone(),
                            patterns: patterns.iter().map(|p| (*p).to_owned()).collect(),
                        });
                    }
                }
                if let Some(flags) = cap.file_flags {
                    let named: Vec<PathBuf> = fill
                        .files
                        .iter()
                        .cloned()
                        .chain(
                            args.iter()
                                .filter(|arg| !arg.starts_with('-'))
                                .map(PathBuf::from),
                        )
                        .collect();
                    fill.request.file_flags = flags(&named);
                }
                cap.argv
            }
            Discovery::Detect(detect) => {
                let scope = scope_dir(self.tree, &self.present.scope);
                let mut dirs: Vec<&Path> = vec![&self.tree.cwd];
                if scope != self.tree.cwd {
                    dirs.push(&scope);
                }
                detect(&dirs)?.ok_or_else(|| self.refuse())?
            }
        };
        fill.request.args = args;
        Ok(Shape {
            program: cap.program.or(self.provider.program),
            template,
            reach: Reach::Local,
            trust: Trust::Project,
            cwd: self.tree.cwd.clone(),
        })
    }

    fn install(&self, fill: &mut Fill<'a>, operations: &'a [String]) -> Result<Shape, Refusal> {
        let cap = self.provider.caps.install.ok_or_else(|| self.refuse())?;
        fill.request.op = operations.first().map(String::as_str);
        let dir = scope_dir(self.tree, &self.present.scope);
        let mut locked = cap.locked_only_with.is_empty();
        if self.policy.frozen {
            for (config, lock) in cap.locked_only_with {
                if optional_file(&dir.join(config))? && optional_file(&dir.join(lock))? {
                    locked = true;
                    break;
                }
            }
            if locked && !matches!(cap.frozen, Frozen::Unsupported) {
                self.require_lockfile(cap, &dir)?;
            }
        }
        fill.request.frozen = (self.policy.frozen && locked).then_some(cap.frozen);
        fill.request.scripts = Some((
            cap.scripts,
            match self.policy.scripts {
                ScriptPolicy::Default => ScriptRequest::Default,
                ScriptPolicy::Deny => ScriptRequest::Deny,
                ScriptPolicy::Allow => ScriptRequest::Allow,
            },
        ));
        Ok(Shape {
            program: self.provider.program,
            template: cap.argv,
            reach: Reach::Network,
            trust: self.trust(),
            cwd: scope_dir(self.tree, &self.present.scope),
        })
    }

    fn require_lockfile(&self, cap: InstallCap, dir: &Path) -> Result<(), Refusal> {
        let mut paths: Vec<PathBuf> = self
            .provider
            .signals
            .iter()
            .filter_map(|signal| match signal {
                crate::Signal::Lockfile(name) => Some(dir.join(name)),
                _ => None,
            })
            .collect();
        if paths.is_empty() {
            return Ok(());
        }
        if let Some(also) = cap.lockfiles {
            paths.extend(also.paths(dir, &self.tree.root)?);
        }
        for path in &paths {
            if optional_file(path)? {
                return Ok(());
            }
        }
        let lockfiles = paths
            .iter()
            .map(|path| path.strip_prefix(dir).unwrap_or(path).display().to_string())
            .collect();
        Err(Refusal::NoLockfile {
            provider: self.provider.id,
            dir: dir.to_path_buf(),
            lockfiles,
        })
    }

    fn health(&self, check: usize) -> Result<Shape, Refusal> {
        let cap = self
            .provider
            .caps
            .health
            .get(check)
            .ok_or_else(|| self.refuse())?;
        Ok(Shape {
            program: self.provider.program,
            template: cap.argv,
            reach: Reach::Local,
            trust: Trust::Host,
            cwd: scope_dir(self.tree, &self.present.scope),
        })
    }
}

/// The clamps `policy` needs from `provider` for `op`.
fn clamps(policy: &Policy, provider: &Provider, op: &Op<'_>) -> Vec<Clamp> {
    let quiet = provider.caps.quiet;
    let mut clamps = Vec::new();
    if policy.verbosity != Verbosity::Normal && policy.verbosity.index() > quiet.strongest() {
        clamps.push(Clamp {
            requested: policy.verbosity.label().to_owned(),
            granted: Verbosity::ALL[quiet.strongest()].label().to_owned(),
            reason: quiet.limitation,
        });
    }
    let Some(cap) = provider
        .caps
        .install
        .filter(|_| matches!(op, Op::Install { .. }))
    else {
        return clamps;
    };
    let mechanism = match policy.scripts {
        ScriptPolicy::Default => return clamps,
        ScriptPolicy::Deny => ("deny", cap.scripts.deny),
        ScriptPolicy::Allow => ("allow", cap.scripts.allow),
    };
    let reason = match mechanism.1 {
        ScriptMechanism::Unsupported => "provider cannot enforce this script policy",
        ScriptMechanism::Warn(reason) => reason,
        _ => return clamps,
    };
    clamps.push(Clamp {
        requested: format!("scripts={}", mechanism.0),
        granted: "provider script defaults".into(),
        reason,
    });
    clamps
}

/// The `[tasks.<key>]` env keys a task answers to, least specific first:
/// `name`, `source:name`, `member:name` for a member task, and the
/// `scope:source#name` FQN. A runner's default invocation answers to the
/// runner's own names.
fn task_env_keys(op: &Op<'_>, provider: &Provider, registry: &Registry) -> Vec<String> {
    let spellings = |provider: &Provider| -> Vec<String> {
        provider
            .aliases
            .iter()
            .copied()
            .chain([provider.label])
            .map(str::to_owned)
            .collect()
    };
    match op {
        Op::Run { task, .. } => {
            let labels = spellings(registry.by_id(task.source));
            let scope = task.scope.label();
            let mut keys = vec![task.name.clone()];
            keys.extend(labels.iter().map(|label| format!("{label}:{}", task.name)));
            if matches!(task.scope, Scope::Member { .. }) {
                keys.push(format!("{scope}:{}", task.name));
            }
            keys.extend(
                labels
                    .iter()
                    .map(|label| format!("{scope}:{label}#{}", task.name)),
            );
            keys
        }
        Op::RunDefault { .. } => spellings(provider),
        _ => Vec::new(),
    }
}

/// Turn one request into one command through `present`.
///
/// # Errors
///
/// `NoCapability` when the provider lacks the capability, `NoTests` when a
/// test runner finds nothing to run, `Unsafe` when the
/// name has a shape the exec primitive does not take or an env layer sets a
/// loader hook.
pub fn plan_with(
    tree: &Tree,
    project: &Project,
    policy: &Policy,
    present: &Present,
    op: &Op<'_>,
    registry: &Registry,
) -> Result<Plan, Refusal> {
    let provider = registry.by_id(present.provider).for_present(present);
    let mut warnings = Vec::new();
    let quiet = provider.caps.quiet;
    let clamps = clamps(policy, &provider, op);
    let mut fill = Fill {
        request: Request {
            quiet: quiet.at(policy.verbosity.index()),
            ..Request::default()
        },
        files: Vec::new(),
    };
    let shaping = Shaping {
        tree,
        policy,
        provider: &provider,
        project,
        registry,
        present,
        chosen_as_runtime: policy
            .runtime
            .as_ref()
            .is_some_and(|choice| choice.id == provider.id),
        op: *op,
    };
    let shape = shaping.shape(&mut fill)?;
    if let Some(hook) = provider.hooks.before_plan {
        hook(tree, present, op, policy, &mut warnings)?;
    }
    if let Op::Run { task, .. } = op
        && let Some(forwarded) = task.forwards_to.filter(|id| *id != provider.id)
        && let Some(hook) = registry.by_id(forwarded).hooks.before_plan
        && let Some(forwarded) = project.present_in(forwarded, &task.scope)
    {
        hook(tree, forwarded, op, policy, &mut warnings)?;
    }
    let Fill { mut request, files } = fill;
    request.files = &files;
    let program = shape.program.ok_or_else(|| shaping.refuse())?;
    assert_provider_template(program, shape.template);
    let rendered = shape.template.render(&request);
    let mut argv = Vec::with_capacity(rendered.args.len() + 1);
    argv.push(OsString::from(program));
    argv.extend(rendered.args);
    let mut env = env_layers(
        policy,
        Some(provider.id),
        &task_env_keys(op, &provider, registry),
    )?;
    for (key, value) in rendered.env {
        env.retain(|(seen, _)| *seen != key);
        env.push((key, value));
    }
    let scope = match op {
        Op::Run { task, .. } => task.scope.clone(),
        Op::RunFile { file, .. } => scope_at(tree, file),
        Op::Exec { .. }
        | Op::ExecTool { .. }
        | Op::ExecPackage { .. }
        | Op::Test { .. }
        | Op::Command { .. } => scope_at(tree, &tree.cwd),
        Op::Install { .. } | Op::RunDefault { .. } | Op::Health { .. } | Op::Clean => {
            present.scope.clone()
        }
    };
    let path_prepend = match shape.trust {
        Trust::Host => Vec::new(),
        Trust::Project => bin_dirs(tree, project, &scope, registry),
    };
    Ok(Plan {
        provider: Some(provider.id),
        found: None,
        argv,
        cwd: shape.cwd,
        env,
        env_remove: Vec::new(),
        path_prepend,
        trust: shape.trust,
        reach: shape.reach,
        clamps,
        warnings,
        because: present.because.clone(),
        decided_by: decided_by(policy, present),
        scope,
        stand_in: None,
    })
}

/// A plan for a file or binary a rung found, with no provider behind it.
///
/// # Errors
/// Refuses forbidden project environment variables.
pub fn plan_found(
    tree: &Tree,
    project: &Project,
    policy: &Policy,
    found: PathBuf,
    registry: &Registry,
    args: &[String],
) -> Result<Plan, Refusal> {
    let mut words = Vec::with_capacity(args.len() + 1);
    words.push(OsString::from(&found));
    words.extend(args.iter().map(OsString::from));
    plan_argv(tree, project, policy, found, registry, words)
}

/// A plan for a binary a rung found on a search path, which runs in the
/// scope it was invoked from.
///
/// # Errors
/// Refuses forbidden project environment variables.
pub fn plan_bin(
    tree: &Tree,
    project: &Project,
    policy: &Policy,
    found: PathBuf,
    registry: &Registry,
    args: &[String],
) -> Result<Plan, Refusal> {
    let mut words = Vec::with_capacity(args.len() + 1);
    words.push(OsString::from(&found));
    words.extend(args.iter().map(OsString::from));
    let scope = scope_at(tree, &tree.cwd);
    plan_argv_in(tree, project, policy, found, scope, registry, words)
}

/// A plan for an argv a rung built around a file it found.
///
/// # Errors
/// Refuses forbidden project environment variables.
pub fn plan_argv(
    tree: &Tree,
    project: &Project,
    policy: &Policy,
    found: PathBuf,
    registry: &Registry,
    argv: Vec<OsString>,
) -> Result<Plan, Refusal> {
    let anchor = if found.starts_with(&tree.root) {
        found.as_path()
    } else {
        tree.cwd.as_path()
    };
    let scope = scope_at(tree, anchor);
    plan_argv_in(tree, project, policy, found, scope, registry, argv)
}

fn plan_argv_in(
    tree: &Tree,
    project: &Project,
    policy: &Policy,
    found: PathBuf,
    scope: Scope,
    registry: &Registry,
    argv: Vec<OsString>,
) -> Result<Plan, Refusal> {
    let evidence = Evidence {
        provider: None,
        signal: None,
        at: found.clone(),
        scope: scope.clone(),
        weight: Weight::Present,
        declared: None,
    };
    Ok(Plan {
        provider: None,
        found: Some(found),
        argv,
        cwd: tree.cwd.clone(),
        env: env_layers(policy, None, &[])?,
        env_remove: Vec::new(),
        path_prepend: bin_dirs(tree, project, &scope, registry),
        trust: Trust::Project,
        reach: Reach::Local,
        clamps: Vec::new(),
        warnings: Vec::new(),
        because: vec![evidence],
        decided_by: Vec::new(),
        scope,
        stand_in: None,
    })
}

/// The run-task template `provider` uses for `source`, the runtime form when
/// policy named the provider as the runtime.
fn run_task_template(
    provider: &Provider,
    source: ProviderId,
    as_runtime: bool,
) -> Option<Template> {
    let RunTaskCap { argv, sources } = provider.caps.run_task?;
    if !sources.contains(&source) {
        return None;
    }
    Some(
        provider
            .caps
            .as_runtime
            .and_then(|runtime| runtime.run_task)
            .filter(|_| as_runtime)
            .unwrap_or(argv),
    )
}

/// The directory a scope lives in.
#[must_use]
pub fn scope_dir(tree: &Tree, scope: &Scope) -> PathBuf {
    match scope {
        Scope::Root => tree.root.clone(),
        Scope::Member { dir, .. } => dir.clone(),
    }
}

/// Every present provider's bin dirs, the plan's own scope first.
fn bin_dirs(tree: &Tree, project: &Project, scope: &Scope, registry: &Registry) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let ordered = project
        .present
        .iter()
        .filter(|present| present.scope == *scope)
        .chain(
            project
                .present
                .iter()
                .filter(|present| present.scope == Scope::Root && *scope != Scope::Root),
        );
    if *scope != Scope::Root {
        for present in project
            .present
            .iter()
            .filter(|p| p.scope == *scope || p.scope == Scope::Root)
        {
            let provider = registry.effective(present.provider, project, scope);
            if let Some(crate::BinDirs::Static(bins)) = provider.caps.bins.map(|cap| cap.dirs) {
                for bin in bins {
                    let dir = scope_dir(tree, scope).join(bin);
                    if !dirs.contains(&dir) {
                        dirs.push(dir);
                    }
                }
            }
        }
    }
    for present in ordered {
        for dir in &present.bin_dirs {
            if !dirs.contains(dir) {
                dirs.push(dir.clone());
            }
        }
    }
    dirs
}

/// The project, tool and task env layers, narrowest last, filtered by trust.
fn env_layers(
    policy: &Policy,
    provider: Option<ProviderId>,
    task_keys: &[String],
) -> Result<Vec<(OsString, OsString)>, Refusal> {
    let layers = [
        Some(&policy.env.project),
        provider.and_then(|provider| policy.env.tool.get(&provider)),
    ];
    let mut out: Vec<(OsString, OsString)> = Vec::new();
    for table in layers
        .into_iter()
        .flatten()
        .chain(task_keys.iter().filter_map(|key| policy.env.task.get(key)))
    {
        for (key, value) in table {
            if policy.trust == TrustPolicy::Project && !project_may_set(key) {
                return Err(Refusal::Unsafe(Unsafe::LoaderHook { name: key.clone() }));
            }
            out.retain(|(seen, _)| seen != key.as_str());
            out.push((OsString::from(key), OsString::from(value)));
        }
    }
    Ok(out)
}

/// The layers that chose `present`: a policy choice, else its strongest evidence.
#[must_use]
pub fn decided_by(policy: &Policy, present: &Present) -> Vec<Layer> {
    let choice = policy
        .runtime
        .iter()
        .chain(policy.pm.0.values())
        .chain(policy.source.iter())
        .find(|choice| choice.id == present.provider)
        .map(|choice| choice.from.clone());
    if let Some(layer) = choice {
        return vec![layer];
    }
    present
        .because
        .first()
        .map(|evidence| match evidence.weight {
            Weight::Locked => Layer::Lockfile(evidence.at.clone()),
            Weight::Probed => Layer::Probe,
            Weight::Declared | Weight::Configured | Weight::Present => {
                Layer::Manifest(evidence.at.clone())
            }
        })
        .into_iter()
        .collect()
}

/// Every file under `root` matching one of `patterns`, sorted, relative to
/// `root`. A pattern is a file name, or `*` followed by a suffix.
#[must_use]
pub fn discover(root: &Path, patterns: &[&str]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    walk(root, root, patterns, &mut found);
    found.sort();
    found
}

fn walk(root: &Path, dir: &Path, patterns: &[&str], found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if path.is_dir() {
            if !SKIPPED_DIRS.contains(&name) {
                walk(root, &path, patterns, found);
            }
        } else if patterns.iter().any(|pattern| matches(pattern, name)) {
            found.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
        }
    }
}

fn matches(pattern: &str, name: &str) -> bool {
    pattern.strip_prefix('*').map_or_else(
        || pattern == name,
        |suffix| name.len() > suffix.len() && name.ends_with(suffix),
    )
}

/// The ecosystem an op belongs to, when it names one.
#[must_use]
pub fn ecosystem_of(op: &Op<'_>, registry: &Registry) -> Option<Ecosystem> {
    match op {
        Op::Run { task, .. } => Some(registry.by_id(task.source).ecosystem),
        _ => None,
    }
}

/// What the cascade found for a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dispatch {
    /// One of runner's own verbs.
    Builtin(String),
    /// A command to run.
    Plan(Box<Plan>),
}

/// How an installed dependency's binary runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepBin {
    /// The file the dependency declares.
    File(PathBuf),
    /// A binary only the installing provider's exec primitive can reach.
    Exec {
        /// The provider that installed the dependency.
        provider: ProviderId,
        /// The binary's name.
        bin: String,
    },
}

/// The binary an installed dependency declares.
pub type DepFn<'a> = dyn Fn(&str) -> Result<Option<DepBin>, Refusal> + 'a;

/// Asks the user whether a plan may fetch.
pub type ConfirmFn<'a> = dyn Fn(&Plan) -> bool + 'a;

/// Everything the cascade consults besides the token.
pub struct Cascade<'a> {
    /// The tree the token was typed in.
    pub tree: &'a Tree,
    /// The resolved project.
    pub project: &'a Project,
    /// The override chain.
    pub policy: &'a Policy,
    /// The provider table.
    pub registry: &'a Registry,
    /// runner's own verbs, which the first rung takes.
    pub builtins: &'a [&'static str],
    /// The binary an installed dependency declares, when one does.
    pub dep: Option<&'a DepFn<'a>>,
    /// Asks the user about a rung that can fetch. `None` means nothing can
    /// be asked, so the fetch proceeds.
    pub confirm: Option<&'a ConfirmFn<'a>>,
}

/// Walk the cascade for `token` and return the first plan a rung yields.
///
/// # Errors
///
/// `NotFound` when no rung took the token, `Declined` when a fetching rung
/// was refused, `Ambiguous` when several members define the name, plus the
/// refusals [`plan_with`] makes.
pub fn dispatch(
    cascade: &Cascade<'_>,
    token: &str,
    args: &[String],
) -> Result<(Rung, Dispatch), Refusal> {
    dispatch_from(cascade, CASCADE[0].name, token, args)
}

/// Walk the cascade from the rung named `first`.
///
/// Every earlier rung still counts as tried, since the caller is the one
/// that tried it.
///
/// # Errors
///
/// The refusals [`dispatch`] makes.
pub fn dispatch_from(
    cascade: &Cascade<'_>,
    first: &str,
    token: &str,
    args: &[String],
) -> Result<(Rung, Dispatch), Refusal> {
    dispatch_from_with_hints(cascade, first, token, args, &[])
}

/// Walk the cascade with additional command or flag spellings for diagnostics.
/// Exact local matches win; close spellings refuse speculative exec fallbacks.
///
/// # Errors
/// The refusals [`dispatch`] makes, including [`Refusal::Suggestions`].
pub fn dispatch_with_hints(
    cascade: &Cascade<'_>,
    token: &str,
    args: &[String],
    hints: &[&str],
) -> Result<(Rung, Dispatch), Refusal> {
    dispatch_from_with_hints(cascade, CASCADE[0].name, token, args, hints)
}

/// Check spelling before a chain starts, preserving exact local matches.
/// This only plans local rungs; it never authorizes or executes a plan.
///
/// # Errors
/// Returns a suggestion refusal when no earlier rung resolves the token.
pub fn precheck_with_hints(
    cascade: &Cascade<'_>,
    token: &str,
    hints: &[&str],
) -> Result<(), Refusal> {
    let candidates = crate::suggest::corrections(cascade, token, hints);
    if candidates.is_empty() {
        return Ok(());
    }
    let mut tried = Vec::new();
    for rung in CASCADE {
        tried.push(*rung);
        if matches!(rung.needs, Need::Cap(Cap::Exec) | Need::ToolManagerExec) {
            return Err(Refusal::Suggestions {
                name: token.to_owned(),
                candidates,
                tried,
            });
        }
        // A local match or a different planning error belongs to normal dispatch.
        if !matches!(rung_dispatch(cascade, *rung, token, &[]), Ok(None)) {
            return Ok(());
        }
    }
    Ok(())
}

fn dispatch_from_with_hints(
    cascade: &Cascade<'_>,
    first: &str,
    token: &str,
    args: &[String],
    hints: &[&str],
) -> Result<(Rung, Dispatch), Refusal> {
    let mut tried = Vec::new();
    let mut reached = false;
    for rung in CASCADE {
        tried.push(*rung);
        reached = reached || rung.name == first;
        if !reached {
            continue;
        }
        if matches!(rung.needs, Need::Cap(Cap::Exec) | Need::ToolManagerExec) {
            let candidates = crate::suggest::corrections(cascade, token, hints);
            if !candidates.is_empty() {
                return Err(Refusal::Suggestions {
                    name: token.to_owned(),
                    candidates,
                    tried,
                });
            }
        }
        let Some(found) = rung_dispatch(cascade, *rung, token, args)? else {
            continue;
        };
        if let Dispatch::Plan(made) = &found {
            gate(cascade, *rung, token, made)?;
        }
        return Ok((*rung, found));
    }
    Err(Refusal::NotFound {
        name: token.to_owned(),
        tried,
    })
}

/// What one rung makes of `token`.
fn rung_dispatch(
    cascade: &Cascade<'_>,
    rung: Rung,
    token: &str,
    args: &[String],
) -> Result<Option<Dispatch>, Refusal> {
    let found = |path: PathBuf| {
        plan_bin(
            cascade.tree,
            cascade.project,
            cascade.policy,
            path,
            cascade.registry,
            args,
        )
        .map(dispatched)
    };

    let chosen = cascade.policy.source.as_ref();
    Ok(match rung.needs {
        Need::InstalledDep | Need::Cap(Cap::Test | Cap::Command) | Need::ProjectBins
            if chosen.is_some() =>
        {
            None
        }
        Need::ToolManagerExec | Need::Cap(Cap::Exec) if let Some(choice) = chosen => {
            return Err(Refusal::NoSourceTask {
                source: choice.id,
                name: token.to_owned(),
            });
        }
        Need::BareVerb => builtin(cascade, token).map(Dispatch::Builtin),
        Need::ExplicitPath => {
            if !has_local_prefix(token) {
                return Ok(None);
            }
            let path = resolve_path(&cascade.tree.cwd, token);
            if path.is_dir() {
                return Ok(None);
            }
            Some(dispatched(file_plan(cascade, &path, args)?))
        }
        Need::Task => {
            let Some(task) = select(cascade, token)? else {
                unread_source(cascade)?;
                return Ok(None);
            };
            Some(dispatched(plan(
                cascade.tree,
                cascade.project,
                cascade.policy,
                &Op::Run { task, args },
                cascade.registry,
            )?))
        }
        Need::RelativeFile => {
            let path = resolve_path(&cascade.tree.cwd, token);
            if !path.is_file() {
                return Ok(None);
            }
            Some(dispatched(file_plan(cascade, &path, args)?))
        }
        Need::InstalledDep => match cascade.dep.map(|ask| ask(token)).transpose()?.flatten() {
            Some(DepBin::File(path)) => Some(dispatched(dependency_plan(cascade, &path, args)?)),
            Some(DepBin::Exec { provider, bin }) => {
                let scope = scope_at(cascade.tree, &cascade.tree.cwd);
                let present = cascade
                    .project
                    .present_in(provider, &scope)
                    .ok_or_else(|| {
                        Refusal::Invalid(format!(
                            "{token} is installed through {}, which was not observed",
                            cascade.registry.by_id(provider).label
                        ))
                    })?;
                Some(dispatched(plan_with(
                    cascade.tree,
                    cascade.project,
                    cascade.policy,
                    present,
                    &Op::Exec { name: &bin, args },
                    cascade.registry,
                )?))
            }
            None => None,
        },
        Need::Cap(Cap::Test) => test_rung(cascade, token, args)?,
        Need::Cap(Cap::Command) => command_rung(cascade, token, args)?,
        Need::ProjectBins => probe_in_dirs(
            &bin_dirs(
                cascade.tree,
                cascade.project,
                &scope_at(cascade.tree, &cascade.tree.cwd),
                cascade.registry,
            ),
            token,
        )
        .map(found)
        .transpose()?,
        Need::HostPath => host_rung(cascade, token, args, found)?,
        Need::ToolManagerExec | Need::Cap(Cap::Exec) => {
            exec_plan(cascade, rung, token, args)?.map(dispatched)
        }
    })
}

/// The plan for an installed dependency's binary at `path`, which runs where
/// it was invoked from, whatever directory hoisting installed it in.
///
/// # Errors
///
/// The refusals of [`file_plan`].
pub fn dependency_plan(
    cascade: &Cascade<'_>,
    path: &Path,
    args: &[String],
) -> Result<Plan, Refusal> {
    let mut made = file_plan(cascade, path, args)?;
    let scope = scope_at(cascade.tree, &cascade.tree.cwd);
    if made.trust == Trust::Project {
        made.path_prepend = bin_dirs(cascade.tree, cascade.project, &scope, cascade.registry);
    }
    made.scope = scope;
    Ok(made)
}

/// Refuse to look past the task rung while a visible task source is unreadable.
fn unread_source(cascade: &Cascade<'_>) -> Result<(), Refusal> {
    let scope = scope_at(cascade.tree, &cascade.tree.cwd);
    let Some(unread) = cascade.project.unread.iter().find(|unread| {
        (unread.scope == Scope::Root || unread.scope == scope)
            && cascade
                .policy
                .source
                .as_ref()
                .is_none_or(|choice| unread.provider == choice.id)
    }) else {
        return Ok(());
    };
    Err(Refusal::Invalid(format!(
        "{} tasks in {} could not be read: {}",
        cascade.registry.by_id(unread.provider).label,
        unread.scope.label(),
        unread.message
    )))
}

/// The built-in test runner, when `test` names no task. When no runner finds
/// tests the cascade stops; only a project without a runner falls through.
fn test_rung(
    cascade: &Cascade<'_>,
    token: &str,
    args: &[String],
) -> Result<Option<Dispatch>, Refusal> {
    if token != "test" || select(cascade, token)?.is_some() {
        return Ok(None);
    }
    match plan(
        cascade.tree,
        cascade.project,
        cascade.policy,
        &Op::Test { args },
        cascade.registry,
    ) {
        Ok(made) => Ok(Some(dispatched(made))),
        Err(
            Refusal::NoCapability {
                chosen_by: None, ..
            }
            | Refusal::NoProvider { .. },
        ) => Ok(None),
        Err(refusal) => Err(refusal),
    }
}

/// A native command runs locally before similarly named host executables,
/// after project tasks and installed dependencies have had their turn.
fn command_rung(
    cascade: &Cascade<'_>,
    token: &str,
    args: &[String],
) -> Result<Option<Dispatch>, Refusal> {
    match plan(
        cascade.tree,
        cascade.project,
        cascade.policy,
        &Op::Command { name: token, args },
        cascade.registry,
    ) {
        Ok(made) => Ok(Some(dispatched(made))),
        Err(Refusal::NoCapability { .. } | Refusal::NoProvider { .. }) => Ok(None),
        Err(refusal) => Err(refusal),
    }
}

/// A present runner's default invocation, else the name on the host `PATH`.
fn host_rung(
    cascade: &Cascade<'_>,
    token: &str,
    args: &[String],
    found: impl FnOnce(PathBuf) -> Result<Dispatch, Refusal>,
) -> Result<Option<Dispatch>, Refusal> {
    let scope = scope_at(cascade.tree, &cascade.tree.cwd);
    let root = cascade.project.present.iter().find(|p| {
        if !cascade
            .project
            .present_in(p.provider, &scope)
            .is_some_and(|chosen| std::ptr::eq(chosen, *p))
        {
            return false;
        }
        let provider = cascade.registry.by_id(p.provider).for_present(p);
        provider.program == Some(token) && provider.caps.run_default.is_some()
    });
    let Some(present) = root else {
        let Some(choice) = &cascade.policy.source else {
            return probe_with(token, &[]).map(found).transpose();
        };
        let own = cascade
            .project
            .present_in(choice.id, &scope)
            .is_some_and(|chosen| {
                cascade
                    .registry
                    .by_id(chosen.provider)
                    .for_present(chosen)
                    .program
                    == Some(token)
            });
        if !own {
            return Err(Refusal::NoSourceTask {
                source: choice.id,
                name: token.to_owned(),
            });
        }
        let dirs = bin_dirs(cascade.tree, cascade.project, &scope, cascade.registry);
        return probe_with(token, &dirs).map(found).transpose();
    };
    if let Some(choice) = &cascade.policy.source
        && choice.id != present.provider
    {
        return Err(Refusal::NoSourceTask {
            source: choice.id,
            name: token.to_owned(),
        });
    }
    plan_with(
        cascade.tree,
        cascade.project,
        cascade.policy,
        present,
        &Op::RunDefault { args },
        cascade.registry,
    )
    .map(|made| Some(dispatched(made)))
}

/// A plan as the cascade returns it.
fn dispatched(made: Plan) -> Dispatch {
    Dispatch::Plan(Box::new(made))
}

/// The builtin verb `token` names. Explicit qualifiers bypass this rung.
fn builtin(cascade: &Cascade<'_>, token: &str) -> Option<String> {
    cascade.builtins.contains(&token).then(|| token.to_owned())
}

/// Refuse a fetching plan the policy or the user does not want.
fn gate(cascade: &Cascade<'_>, rung: Rung, name: &str, made: &Plan) -> Result<(), Refusal> {
    if crate::reach::permitted(made.reach, cascade.policy.download, || {
        cascade.confirm.is_none_or(|ask| ask(made))
    }) {
        return Ok(());
    }
    Err(Refusal::Declined {
        name: name.to_owned(),
        rung,
        argv: made.argv.clone(),
    })
}

/// The task `token` selects: the first of its [`ranked_tasks`].
///
/// # Errors
///
/// `Ambiguous` when several workspace members define the name and no nearer
/// scope does, and every refusal of [`ranked_tasks`].
pub fn select<'a>(cascade: &'a Cascade<'_>, token: &str) -> Result<Option<&'a Task>, Refusal> {
    let ranked = ranked_tasks(cascade, token)?;
    let mut members: Vec<&Scope> = Vec::new();
    for scope in ranked.iter().map(|(task, _)| &task.scope) {
        if matches!(scope, Scope::Member { .. }) && !members.contains(&scope) {
            members.push(scope);
        }
    }
    if members.len() > 1 {
        return Err(Refusal::Ambiguous {
            name: ranked[0].0.name.clone(),
            candidates: ranked
                .iter()
                .map(|(task, _)| (task.source, task.scope.clone()))
                .collect(),
        });
    }
    Ok(ranked.first().map(|(task, _)| *task))
}

/// The tasks `token` addresses in the nearest scope that defines it, each
/// with its [`TaskRank`], lowest rank first.
///
/// # Errors
///
/// `NoTask` when the token names a source or scope that defines no such
/// task, `NoSourceTask` when the chosen source defines none of them, and
/// `Invalid` when the token names a source other than the chosen one.
pub fn ranked_tasks<'a>(
    cascade: &'a Cascade<'_>,
    token: &str,
) -> Result<Vec<(&'a Task, TaskRank)>, Refusal> {
    let (mut scope, mut source, mut name) = task_address(cascade, token);
    if !cascade.project.tasks.iter().any(|t| {
        t.name == name
            && source.is_none_or(|s| s == t.source)
            && scope.is_none_or(|s| scope_matches(cascade.tree, &t.scope, s))
    }) && cascade.project.tasks.iter().any(|t| t.name == token)
    {
        scope = None;
        source = None;
        name = token;
    }
    if let (Some(named), Some(choice)) = (source, &cascade.policy.source)
        && named != choice.id
    {
        return Err(Refusal::Invalid(format!(
            "{token} names source {}, but the chosen source is {}",
            cascade.registry.by_id(named).label,
            cascade.registry.by_id(choice.id).label
        )));
    }

    let mut found: Vec<&Task> = cascade
        .project
        .tasks
        .iter()
        .filter(|task| {
            task.name == name
                && source.is_none_or(|source| task.source == source)
                && scope.is_none_or(|scope| scope_matches(cascade.tree, &task.scope, scope))
        })
        .collect();
    if let Some(choice) = &cascade.policy.source
        && !found.is_empty()
    {
        found.retain(|task| task.source == choice.id);
        if found.is_empty() {
            return Err(Refusal::NoSourceTask {
                source: choice.id,
                name: name.to_owned(),
            });
        }
    }
    let current = scope_at(cascade.tree, &cascade.tree.cwd);
    let Some(nearest) = found
        .iter()
        .map(|task| scope_rank(&current, &task.scope))
        .min()
    else {
        return if source.is_some() || scope.is_some() {
            Err(Refusal::NoTask {
                name: name.to_owned(),
                source,
                scope: scope.map(str::to_owned),
            })
        } else {
            Ok(Vec::new())
        };
    };
    let mut ranked: Vec<(&Task, TaskRank)> = found
        .into_iter()
        .filter(|task| scope_rank(&current, &task.scope) == nearest)
        .map(|task| {
            (
                task,
                task_rank(cascade.policy, cascade.project, cascade.registry, task),
            )
        })
        .collect();
    ranked.sort_by_key(|(_, rank)| *rank);
    Ok(ranked)
}

/// The key same-named tasks in one scope are ordered by, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskRank {
    /// 0 for sources a chosen package manager or runtime dispatches, 1 for the rest.
    pub tier: usize,
    /// Whether a package manager (rather than a runtime) dispatches it.
    pub by_package_manager: bool,
    /// The source's position in the dispatching provider's sources.
    pub dispatch_order: usize,
    /// The source's own task priority.
    pub priority: u8,
    /// The source.
    pub source: ProviderId,
    /// Whether the task is an alias.
    pub alias: bool,
}

/// Whether `spelling` addresses `scope`: `root` the root, and a member by its
/// name or its path under the root, else by its directory name when no
/// member has that name or path.
fn scope_matches(tree: &Tree, scope: &Scope, spelling: &str) -> bool {
    let named = |scope: &Scope| match scope {
        Scope::Root => false,
        Scope::Member { name, dir } => {
            name == spelling
                || dir
                    .strip_prefix(&tree.root)
                    .is_ok_and(|path| path == Path::new(spelling))
        }
    };
    match scope {
        Scope::Root => spelling == "root",
        Scope::Member { dir, .. } => {
            if tree.members.iter().any(named) {
                named(scope)
            } else {
                dir.file_name().is_some_and(|name| name == spelling)
            }
        }
    }
}

fn task_address<'a>(
    cascade: &Cascade<'_>,
    token: &'a str,
) -> (Option<&'a str>, Option<ProviderId>, &'a str) {
    let source = |label| {
        cascade
            .registry
            .by_label(label)
            .filter(|p| p.kind.contains(Kind::TASK_SOURCE))
            .map(|p| p.id)
    };
    if let Some((prefix, name)) = token.split_once('#') {
        let (scope, label) = prefix
            .split_once(':')
            .map_or((None, prefix), |(s, l)| (Some(s), l));
        if let Some(id) = source(label) {
            return (scope, Some(id), name);
        }
    }
    if let Some((prefix, rest)) = token.split_once(':') {
        if let Some(id) = source(prefix) {
            return (None, Some(id), rest);
        }
        if prefix == "root"
            || cascade
                .tree
                .members
                .iter()
                .any(|s| scope_matches(cascade.tree, s, prefix))
        {
            if let Some((label, name)) = rest.split_once(':')
                && let Some(id) = source(label)
            {
                return (Some(prefix), Some(id), name);
            }
            return (Some(prefix), None, rest);
        }
    }
    (None, None, token)
}

/// How far a scope is from the invocation directory: the deepest member
/// holding it, then the root, then every other member.
fn scope_rank(current: &Scope, scope: &Scope) -> u8 {
    match scope {
        Scope::Root => 1,
        member if member == current => 0,
        Scope::Member { .. } => 2,
    }
}

/// The order same-named tasks are tried: the sources the chosen runtime
/// dispatches, then those a chosen package manager dispatches, each in that
/// provider's order, then registry order, with aliases last.
fn task_rank(policy: &Policy, project: &Project, registry: &Registry, task: &Task) -> TaskRank {
    let position = |choice: &Choice| {
        registry
            .effective(choice.id, project, &task.scope)
            .caps
            .run_task?
            .sources
            .iter()
            .position(|source| *source == task.source)
    };
    let explicit = |choice: &&Choice| choice.from != Layer::Probe;
    let dispatched = policy
        .runtime
        .iter()
        .filter(explicit)
        .find_map(position)
        .map(|at| (false, at))
        .or_else(|| {
            policy
                .pm
                .0
                .values()
                .filter(explicit)
                .filter_map(position)
                .min()
                .map(|at| (true, at))
        });
    let tier = usize::from(dispatched.is_none());
    let (by_package_manager, dispatch_order) = dispatched.unwrap_or((true, usize::MAX));
    TaskRank {
        tier,
        by_package_manager,
        dispatch_order,
        priority: registry
            .effective(task.source, project, &task.scope)
            .caps
            .task_priority,
        source: task.source,
        alias: task.alias_of.is_some(),
    }
}

/// The exec plan for `rung`: a tool manager's primitive, or any other present
/// provider's.
fn exec_plan(
    cascade: &Cascade<'_>,
    rung: Rung,
    name: &str,
    args: &[String],
) -> Result<Option<Plan>, Refusal> {
    let manager = rung.needs == Need::ToolManagerExec;
    let op = Op::Exec { name, args };
    let scope = scope_at(cascade.tree, &cascade.tree.cwd);
    if let Some(choice) = &cascade.policy.runtime {
        if cascade.project.present_in(choice.id, &scope).is_none() {
            return Err(Refusal::Invalid(format!(
                "no evidence for runtime {}",
                cascade.registry.by_id(choice.id).label
            )));
        }
        if !manager {
            refuse_both_chosen(cascade.policy, choice, &op, cascade.registry)?;
        }
    }

    let forced = if manager {
        Vec::new()
    } else {
        invocation_managers(cascade, &scope, &op)?
    };
    let ordered = if !forced.is_empty() {
        cascade
            .policy
            .runtime
            .as_ref()
            .filter(|_| {
                on_runtime(cascade.policy, cascade.registry)
                    .next()
                    .is_none()
            })
            .and_then(|choice| cascade.project.present_in(choice.id, &scope))
            .into_iter()
            .chain(forced)
            .collect()
    } else if manager {
        cascade
            .project
            .present
            .iter()
            .filter(|present| {
                present
                    .because
                    .first()
                    .is_some_and(|evidence| evidence.weight < Weight::Present)
            })
            .collect()
    } else {
        candidates(
            cascade.tree,
            cascade.project,
            cascade.policy,
            &op,
            cascade.registry,
        )
    };
    for present in ordered {
        if !cascade
            .project
            .present_in(present.provider, &scope)
            .is_some_and(|chosen| std::ptr::eq(chosen, present))
        {
            continue;
        }
        let provider = cascade
            .registry
            .by_id(present.provider)
            .for_present(present);
        if provider.kind == Kind::RUNTIME
            && cascade
                .policy
                .runtime
                .as_ref()
                .is_none_or(|choice| choice.id != provider.id)
        {
            continue;
        }
        if provider.kind.contains(Kind::TOOL_MANAGER) != manager {
            continue;
        }
        if provider
            .caps
            .exec
            .is_none_or(|cap| exec_reach(&cap, name) != rung.reach)
        {
            continue;
        }
        match plan_with(
            cascade.tree,
            cascade.project,
            cascade.policy,
            present,
            &op,
            cascade.registry,
        ) {
            Ok(made) => return Ok(Some(under_runtime(made, cascade.policy, cascade.registry))),
            Err(Refusal::Unsafe(Unsafe::NameShape { .. }) | Refusal::NoCapability { .. }) => {}
            Err(refusal) => return Err(refusal),
        }
    }
    Ok(None)
}

fn exec_reach(cap: &ExecCap, name: &str) -> Reach {
    if has_local_prefix(name) || name == "." || name == ".." {
        Reach::Local
    } else {
        cap.reach
    }
}

/// The package managers the user chose for `scope`.
///
/// # Errors
///
/// `Invalid` when one of them is absent from `scope`, `NoCapability` when
/// none of them has an exec primitive.
fn invocation_managers<'a>(
    cascade: &Cascade<'a>,
    scope: &Scope,
    op: &Op<'_>,
) -> Result<Vec<&'a Present>, Refusal> {
    let forced = cascade
        .policy
        .pm
        .0
        .values()
        .filter(|choice| choice.from.is_explicit())
        .map(|choice| {
            cascade
                .project
                .present_in(choice.id, scope)
                .map(|present| (present, &choice.from))
                .ok_or_else(|| {
                    Refusal::Invalid(format!(
                        "no evidence for package manager {}",
                        cascade.registry.by_id(choice.id).label
                    ))
                })
        })
        .collect::<Result<Vec<(&Present, &Layer)>, Refusal>>()?;
    match forced.first() {
        Some((first, layer))
            if forced.iter().all(|(present, _)| {
                cascade
                    .registry
                    .by_id(present.provider)
                    .for_present(present)
                    .caps
                    .exec
                    .is_none()
            }) =>
        {
            Err(Refusal::NoCapability {
                provider: first.provider,
                op: op.name(),
                chosen_by: Some((*layer).clone()),
            })
        }
        _ => Ok(forced.into_iter().map(|(present, _)| present).collect()),
    }
}

/// The path `token` names, relative to `base`, with a leading `~` expanded
/// and `.` components dropped.
#[must_use]
pub fn resolve_path(base: &Path, token: &str) -> PathBuf {
    let expanded = token
        .strip_prefix('~')
        .filter(|rest| rest.is_empty() || rest.starts_with(['/', '\\']))
        .zip(std::env::home_dir())
        .map_or_else(
            || PathBuf::from(token),
            |(rest, home)| home.join(rest.trim_start_matches(['/', '\\'])),
        );
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        base.join(expanded)
    };
    joined
        .components()
        .filter(|part| !matches!(part, std::path::Component::CurDir))
        .collect()
}

/// Whether `token` names a path the user spelled out.
#[must_use]
pub fn has_local_prefix(token: &str) -> bool {
    token.starts_with("./")
        || token.starts_with("../")
        || token.starts_with(".\\")
        || token.starts_with("..\\")
        || (token.starts_with('/') && !token.starts_with("//"))
        || token.starts_with('\\')
        || token.starts_with('~')
        || windows_drive_abs(token)
}

/// Whether `token` starts with a Windows drive root.
const fn windows_drive_abs(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

/// The first executable named `name` in `dirs` alone.
fn probe_in_dirs(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    if dirs.is_empty() {
        return None;
    }
    crate::probe::probe_in_dirs(
        name,
        dirs.iter().cloned(),
        std::env::var_os("PATHEXT").as_deref(),
    )
}

/// The interpreter and arguments in a file's shebang.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shebang {
    /// Interpreter program.
    pub program: String,
    /// Arguments, respecting the kernel's single argument and `env -S` splitting.
    pub args: Vec<String>,
}

/// Read only the bounded shebang header of a source file.
#[must_use]
pub fn read_shebang(path: &Path) -> Option<Shebang> {
    use std::io::Read as _;
    let mut head = [0; 512];
    let read = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
    let text = std::str::from_utf8(&head[..read]).ok()?;
    parse_shebang(text.lines().next()?)
}

fn parse_shebang(line: &str) -> Option<Shebang> {
    let body = line.strip_prefix("#!")?.trim();
    if body.is_empty() {
        return None;
    }
    let (interpreter, rest) = match body.split_once(char::is_whitespace) {
        Some((interp, rest)) => (interp, rest.trim()),
        None => (body, ""),
    };

    if is_env(interpreter) {
        // `env -S` / `--split-string` re-splits its single kernel argument with
        // env's own quote-aware parser, so quoted args (`-S deno run
        // --allow-read="a b"`) stay one token. Plain `env` (no `-S`) does NOT
        // split: the kernel's single argument is the program name, so
        // `#!/usr/bin/env python3 -O` resolves to the (bogus) program
        // `"python3 -O"` exactly as the kernel would run it; `-S` is what adds
        // the splitting.
        let split_form = rest
            .strip_prefix("--split-string=")
            .or_else(|| rest.strip_prefix("--split-string"))
            .or_else(|| rest.strip_prefix("-S"))
            .map(str::trim);
        let words = split_form.map_or_else(|| single_arg(rest), split_env_string);
        let mut parts = words.into_iter();
        let program = parts.next()?;
        let args = parts.collect();
        return Some(Shebang { program, args });
    }

    // Direct interpreter: the kernel passes the whole remainder as one argument.
    Some(Shebang {
        program: interpreter.to_string(),
        args: single_arg(rest),
    })
}

/// The interpreter's single argument as the kernel passes it: the entire
/// remainder kept intact (internal spaces and all), or no argument at all when
/// the remainder is empty. Used by plain `env` and direct-interpreter shebangs,
/// neither of which the kernel whitespace-splits.
fn single_arg(rest: &str) -> Vec<String> {
    if rest.is_empty() {
        Vec::new()
    } else {
        vec![rest.to_owned()]
    }
}

/// Split an `env -S` / `--split-string` argument the way GNU `env`'s
/// split-string parser does for the cases shebangs actually use: ASCII
/// whitespace separates words, while single quotes, double quotes, and a
/// backslash keep a run, embedded spaces and all, as one word. This
/// preserves quoted arguments (`--allow-read="a b"`) that `split_whitespace`
/// would tear in two. The exotic `\t`/`\n`/`\c` escape sequences env also
/// understands are vanishingly rare in shebangs and intentionally unmodeled.
fn split_env_string(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_ascii_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            '\'' => {
                started = true;
                for quoted in chars.by_ref() {
                    if quoted == '\'' {
                        break;
                    }
                    current.push(quoted);
                }
            }
            '"' => {
                started = true;
                while let Some(quoted) = chars.next() {
                    match quoted {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some(esc @ ('"' | '\\' | '$' | '`')) => current.push(esc),
                            Some(other) => {
                                current.push('\\');
                                current.push(other);
                            }
                            None => current.push('\\'),
                        },
                        _ => current.push(quoted),
                    }
                }
            }
            '\\' => {
                started = true;
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            }
            _ => {
                started = true;
                current.push(c);
            }
        }
    }
    if started {
        words.push(current);
    }
    words
}

/// Whether `interpreter` is the `env` launcher (by file name).
fn is_env(interpreter: &str) -> bool {
    Path::new(interpreter)
        .file_name()
        .is_some_and(|name| name == "env")
}

/// Whether the kernel can spawn `path` by itself.
#[must_use]
pub fn is_directly_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["exe", "com", "bat", "cmd"]
                    .iter()
                    .any(|known| ext.eq_ignore_ascii_case(known))
            })
    }
}

/// The plan for a file on disk: the kernel's, its `#!` line's, or the runtime
/// that takes its extension.
///
/// # Errors
///
/// `NotFound` when the path is not a file, `NoCapability` when no present
/// runtime runs its extension.
pub fn file_plan(cascade: &Cascade<'_>, path: &Path, args: &[String]) -> Result<Plan, Refusal> {
    let mut made = file_plan_inner(cascade, path, args)?;
    made.found = Some(path.to_path_buf());
    if !made.because.iter().any(|e| e.at == path) {
        made.because.push(Evidence {
            provider: None,
            signal: None,
            at: path.to_path_buf(),
            scope: made.scope.clone(),
            weight: Weight::Present,
            declared: None,
        });
    }
    Ok(made)
}

fn file_plan_inner(cascade: &Cascade<'_>, path: &Path, args: &[String]) -> Result<Plan, Refusal> {
    if !path.is_file() {
        return Err(Refusal::NotFound {
            name: path.display().to_string(),
            tried: Vec::new(),
        });
    }
    let shebang = read_shebang(path);
    let scope = scope_at(cascade.tree, path);
    if let Some(choice) = &cascade.policy.runtime {
        let present = cascade.project.present_in(choice.id, &scope);
        let provider = cascade
            .registry
            .effective(choice.id, cascade.project, &scope);
        let refused = provider.caps.run_file.and_then(|cap| cap.refusal(path));
        let extension_matches = provider
            .caps
            .run_file
            .is_some_and(|cap| cap.supports(path) || cap.refusal(path).is_some());
        let interpreter_matches = shebang.as_ref().is_some_and(|s| {
            Path::new(&s.program)
                .file_name()
                .and_then(|p| p.to_str())
                .is_some_and(|p| provider.caps.file_interpreters.contains(&p))
        });
        if extension_matches || interpreter_matches {
            let Some(present) = present else {
                if let Some(reason) = refused {
                    return Err(Refusal::UnsupportedFile {
                        provider: provider.id,
                        file: path.to_owned(),
                        reason,
                        chosen_by: Some(choice.from.clone()),
                        alternatives: cascade
                            .registry
                            .file_runtimes(path, cascade.project, &scope),
                    });
                }
                return Err(Refusal::Invalid(format!(
                    "no evidence for runtime {}",
                    provider.label
                )));
            };
            return plan_with(
                cascade.tree,
                cascade.project,
                cascade.policy,
                present,
                &Op::RunFile { file: path, args },
                cascade.registry,
            );
        }
    }
    let routed = runs_file(cascade, path);
    if is_directly_executable(path) && (shebang.is_some() || !routed) {
        return plan_found(
            cascade.tree,
            cascade.project,
            cascade.policy,
            path.to_path_buf(),
            cascade.registry,
            args,
        );
    }
    if let Some(shebang) = shebang {
        let words = crate::script::shebang_argv(&shebang, path, &cascade.tree.cwd, args);
        return plan_argv(
            cascade.tree,
            cascade.project,
            cascade.policy,
            path.to_path_buf(),
            cascade.registry,
            words,
        );
    }
    runtime_file_plan(cascade, path, args)
}

fn runtime_file_plan(cascade: &Cascade<'_>, path: &Path, args: &[String]) -> Result<Plan, Refusal> {
    let op = Op::RunFile { file: path, args };
    match plan(
        cascade.tree,
        cascade.project,
        cascade.policy,
        &op,
        cascade.registry,
    ) {
        Ok(made) => Ok(made),
        Err(refusal @ (Refusal::NoCapability { .. } | Refusal::NoProvider { .. })) => {
            let scope = scope_at(cascade.tree, path);
            for provider in cascade.registry.iter().filter(|p| p.caps.file_fallback) {
                if cascade.project.present_in(provider.id, &scope).is_some() {
                    continue;
                }
                let present = Present {
                    provider: provider.id,
                    scope: scope.clone(),
                    version: None,
                    bin_dirs: vec![],
                    because: fallback_evidence(cascade.tree, provider, path, &scope)?,
                };
                match plan_with(
                    cascade.tree,
                    cascade.project,
                    cascade.policy,
                    &present,
                    &op,
                    cascade.registry,
                ) {
                    Ok(mut made) => {
                        made.found = Some(path.to_path_buf());
                        return Ok(made);
                    }
                    Err(Refusal::NoCapability { .. }) => {}
                    Err(error) => return Err(error),
                }
            }
            Err(refusal)
        }
        Err(error) => Err(error),
    }
}

/// The evidence a fallback runtime plans on: the file itself, then whatever
/// its probes find on the host and whatever its observation hook derives
/// from that, so a variant the host decides reaches the plan.
fn fallback_evidence(
    tree: &Tree,
    provider: &Provider,
    path: &Path,
    scope: &Scope,
) -> Result<Vec<Evidence>, Refusal> {
    let mut because = vec![Evidence {
        provider: None,
        signal: None,
        at: path.to_path_buf(),
        scope: scope.clone(),
        weight: Weight::Present,
        declared: None,
    }];
    for (index, signal) in provider.signals.iter().enumerate() {
        if let crate::Signal::Probe(name) = signal
            && let Some(at) = probe_with(name, &[])
        {
            because.push(Evidence {
                provider: Some(provider.id),
                signal: Some(crate::SignalId(index)),
                at,
                scope: scope.clone(),
                weight: Weight::Probed,
                declared: None,
            });
        }
    }
    if let Some(hook) = provider.hooks.after_observe {
        let derived = hook(tree, &because)?;
        because.extend(derived);
    }
    Ok(because)
}

/// Whether an effective provider capability routes this file.
fn runs_file(cascade: &Cascade<'_>, path: &Path) -> bool {
    let scope = scope_at(cascade.tree, path);
    cascade.registry.iter().any(|provider| {
        let effective = cascade
            .registry
            .effective(provider.id, cascade.project, &scope);
        (effective.caps.file_fallback || cascade.project.present_in(provider.id, &scope).is_some())
            && effective
                .caps
                .run_file
                .is_some_and(|cap| cap.supports(path) || cap.refusal(path).is_some())
    })
}
#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;

    use super::{
        Cascade, Dispatch, NameShape, Plan, Refusal, Shebang, Trust, Unsafe, discover, dispatch,
        plan, read_shebang, resolve_path,
    };
    use crate::capability::{
        BinDirs, BinsCap, Capabilities, Discovery, ExecCap, QuietSupport, RunFileCap, RunTaskCap,
        RuntimeCap, TestCap,
    };
    use crate::cascade::{CASCADE, Rung};
    use crate::env::{EnvLayers, EnvTable};
    use crate::evidence::{Evidence, Present, Weight};
    use crate::op::Op;
    use crate::policy::{Choice, Download, Layer, Policy};
    use crate::probe::tests::TempDir;
    use crate::provider::{Ecosystem, Hooks, Kind, ProviderId};
    use crate::reach::Reach;
    use crate::registry::{Provider, Registry};
    use crate::resolve::Project;
    use crate::scope::Scope;
    use crate::signal::{Signal, SignalId};
    use crate::t;
    use crate::task::{Task, TaskDetail};
    use crate::tree::Tree;
    use crate::verbosity::Verbosity;

    static FAKES: &[Provider] = &[
        Provider {
            id: ProviderId::Npm,
            label: "npm",
            aliases: &[],
            ecosystem: Ecosystem::Node,
            kind: Kind::PACKAGE_MANAGER,
            program: Some("npm"),
            signals: &[Signal::Probe("npm")],
            caps: Capabilities {
                run_task: Some(RunTaskCap {
                    argv: t![Quiet, "run", Task, Sep("--"), Args],
                    sources: &[ProviderId::PackageJson],
                }),
                exec: Some(ExecCap {
                    program: Some("npx"),
                    argv: t![Name, Args],
                    reach: Reach::Network,
                    accepts: NameShape::BARE.union(NameShape::VERSIONED),
                }),
                package_exec: Some(ExecCap {
                    program: Some("npx"),
                    argv: t!["--package", Package, "--", Name, Args],
                    reach: Reach::Network,
                    accepts: NameShape::BARE,
                }),
                test: Some(TestCap {
                    program: Some("node"),
                    argv: t!["--test", Args, Files],
                    discovery: Discovery::Files(&["test.js", "*.test.js"]),
                    file_flags: None,
                }),
                bins: Some(BinsCap {
                    dirs: BinDirs::Static(&["node_modules/.bin"]),
                }),
                quiet: QuietSupport::flag(t!["--silent"]),
                ..Capabilities::NONE
            },
            tasks: None,
            version: None,
            hooks: Hooks::NONE,
        },
        Provider {
            id: ProviderId::Bun,
            label: "bun",
            aliases: &[],
            ecosystem: Ecosystem::Node,
            kind: Kind::PACKAGE_MANAGER.union(Kind::RUNTIME),
            program: Some("bun"),
            signals: &[Signal::Probe("bun")],
            caps: Capabilities {
                run_task: Some(RunTaskCap {
                    argv: t!["run", Task, Args],
                    sources: &[ProviderId::PackageJson],
                }),
                exec: Some(ExecCap {
                    program: None,
                    argv: t!["x", Name, Args],
                    reach: Reach::Network,
                    accepts: NameShape::BARE,
                }),
                run_file: Some(RunFileCap {
                    unsupported: &[],
                    program: None,
                    extensions: &["ts", "js"],
                    argv: t![File, Args],
                }),
                as_runtime: Some(RuntimeCap {
                    package_exec: None,
                    tool_exec: None,
                    run_task: Some(t!["--bun", "run", Task, Args]),
                    exec: Some(t!["x", "--bun", Name, Args]),
                }),
                quiet: QuietSupport::unsupported("none"),
                ..Capabilities::NONE
            },
            tasks: None,
            version: None,
            hooks: Hooks::NONE,
        },
        Provider {
            id: ProviderId::Go,
            label: "go",
            aliases: &[],
            ecosystem: Ecosystem::Go,
            kind: Kind::PACKAGE_MANAGER,
            program: Some("go"),
            signals: &[Signal::Probe("go")],
            caps: Capabilities {
                exec: Some(ExecCap {
                    program: None,
                    argv: t!["run", Name, Args],
                    reach: Reach::Network,
                    accepts: NameShape::PATH_LIKE.union(NameShape::VERSIONED),
                }),
                test: Some(TestCap {
                    program: None,
                    argv: t!["test", "./...", Args],
                    discovery: Discovery::Tool,
                    file_flags: None,
                }),
                ..Capabilities::NONE
            },
            tasks: None,
            version: None,
            hooks: Hooks::NONE,
        },
        Provider {
            id: ProviderId::PackageJson,
            label: "package.json",
            aliases: &[],
            ecosystem: Ecosystem::Node,
            kind: Kind::TASK_SOURCE,
            program: None,
            signals: &[Signal::File("package.json")],
            caps: Capabilities::NONE,
            tasks: None,
            version: None,
            hooks: Hooks::NONE,
        },
    ];

    fn tree() -> Tree {
        Tree {
            cwd: PathBuf::from("/p"),
            root: PathBuf::from("/p"),
            members: Vec::new(),
        }
    }

    fn alternative_registry(changed: bool) -> Registry {
        const ACCEPT: Capabilities = Capabilities {
            run_file: Some(RunFileCap {
                extensions: &["widget"],
                unsupported: &[],
                program: None,
                argv: t![File, Args],
            }),
            ..Capabilities::NONE
        };
        static PROVIDERS: &[Provider] = &[
            Provider {
                id: ProviderId::Node,
                label: "node",
                kind: Kind::RUNTIME,
                caps: Capabilities {
                    run_file: Some(RunFileCap {
                        extensions: &[],
                        unsupported: &[("widget", "needs a widget loader")],
                        program: None,
                        argv: t![File],
                    }),
                    ..Capabilities::NONE
                },
                ..FAKES[0]
            },
            Provider {
                id: ProviderId::Bun,
                label: "bun",
                kind: Kind::RUNTIME,
                caps: Capabilities {
                    variants: &[("no-widgets", Capabilities::NONE)],
                    ..ACCEPT
                },
                ..FAKES[0]
            },
            Provider {
                id: ProviderId::Deno,
                label: "deno",
                kind: Kind::RUNTIME,
                caps: Capabilities::NONE,
                ..FAKES[0]
            },
            Provider {
                id: ProviderId::Python,
                label: "python",
                kind: Kind::RUNTIME,
                caps: ACCEPT,
                ..FAKES[0]
            },
        ];
        static CHANGED: &[Provider] = &[
            PROVIDERS[0],
            Provider {
                caps: Capabilities::NONE,
                ..PROVIDERS[1]
            },
            Provider {
                caps: ACCEPT,
                ..PROVIDERS[2]
            },
            PROVIDERS[3],
        ];
        if changed {
            Registry(CHANGED)
        } else {
            Registry(PROVIDERS)
        }
    }

    #[test]
    fn refusal_alternatives_follow_capabilities_and_observed_variants() {
        let registry = alternative_registry(false);
        let mut project = Project {
            present: vec![present(ProviderId::Node, Weight::Declared)],
            ..Project::default()
        };
        let file = PathBuf::from("/p/demo.WIDGET");
        let refusal = |registry: &Registry, project: &Project| {
            let error = super::plan_with(
                &tree(),
                project,
                &Policy::default(),
                &project.present[0],
                &Op::RunFile {
                    file: &file,
                    args: &[],
                },
                registry,
            )
            .unwrap_err();
            let Refusal::UnsupportedFile {
                alternatives,
                reason,
                ..
            } = error
            else {
                panic!("expected file refusal")
            };
            assert_eq!(reason, "needs a widget loader");
            alternatives
        };
        assert_eq!(
            refusal(&registry, &project),
            [ProviderId::Bun, ProviderId::Python]
        );
        assert_eq!(
            refusal(&alternative_registry(true), &project),
            [ProviderId::Deno, ProviderId::Python]
        );
        let mut bun = present(ProviderId::Bun, Weight::Declared);
        bun.because[0].declared = Some(crate::Declared::Variant("no-widgets".into()));
        project.present.push(bun.clone());
        assert_eq!(refusal(&registry, &project), [ProviderId::Python]);
        let member = Scope::Member {
            name: "web".into(),
            dir: "/p/web".into(),
        };
        assert_eq!(
            registry.file_runtimes(&file, &project, &member),
            [ProviderId::Python]
        );
        bun.scope = member.clone();
        bun.because.clear();
        project.present.push(bun);
        assert_eq!(
            registry.file_runtimes(&file, &project, &member),
            [ProviderId::Bun, ProviderId::Python]
        );
        let scoped_tree = Tree {
            members: vec![member],
            ..tree()
        };
        let error = super::plan_with(
            &scoped_tree,
            &project,
            &Policy::default(),
            &project.present[0],
            &Op::RunFile {
                file: std::path::Path::new("/p/web/demo.widget"),
                args: &[],
            },
            &registry,
        )
        .unwrap_err();
        assert!(
            matches!(error, Refusal::UnsupportedFile { alternatives, .. }
            if alternatives == [ProviderId::Bun, ProviderId::Python])
        );
    }

    #[test]
    fn member_variants_control_file_plans_and_bin_directories() {
        const MEMBER: Capabilities = Capabilities {
            run_file: Some(RunFileCap {
                extensions: &["widget"],
                unsupported: &[],
                program: Some("member-runtime"),
                argv: t![File],
            }),
            bins: Some(BinsCap {
                dirs: BinDirs::Static(&["member-bin"]),
            }),
            ..Capabilities::NONE
        };
        static PROVIDERS: &[Provider] = &[Provider {
            id: ProviderId::Node,
            label: "node",
            program: Some("base-runtime"),
            kind: Kind::RUNTIME,
            caps: Capabilities {
                variants: &[("member", MEMBER), ("disabled", Capabilities::NONE)],
                file_fallback: true,
                run_file: Some(RunFileCap {
                    extensions: &["widget"],
                    unsupported: &[],
                    program: None,
                    argv: t![File],
                }),
                bins: Some(BinsCap {
                    dirs: BinDirs::Static(&["base-bin"]),
                }),
                ..Capabilities::NONE
            },
            ..FAKES[0]
        }];
        let dir = TempDir::new("member-capabilities");
        let member_dir = dir.path().join("web");
        fs::create_dir(&member_dir).unwrap();
        let file = member_dir.join("demo.widget");
        fs::write(&file, "widget").unwrap();
        let scope = Scope::Member {
            name: "web".into(),
            dir: member_dir.clone(),
        };
        let tree = Tree {
            root: dir.path().to_owned(),
            cwd: member_dir.clone(),
            members: vec![scope.clone()],
        };
        let mut member = present(ProviderId::Node, Weight::Declared);
        member.scope = scope.clone();
        member.because[0].scope = scope;
        member.because[0].declared = Some(crate::Declared::Variant("member".into()));
        let mut project = Project {
            present: vec![present(ProviderId::Node, Weight::Declared), member],
            ..Project::default()
        };
        project.refresh_bins(&tree, &Registry(PROVIDERS));
        assert_eq!(project.present[1].bin_dirs, [member_dir.join("member-bin")]);
        for runtime in [
            None,
            Some(Choice {
                id: ProviderId::Node,
                from: Layer::Cli,
            }),
        ] {
            let policy = Policy {
                runtime,
                ..Policy::default()
            };
            let cascade = Cascade {
                tree: &tree,
                project: &project,
                policy: &policy,
                registry: &Registry(PROVIDERS),
                builtins: &[],
                dep: None,
                confirm: None,
            };
            let plan = super::file_plan(&cascade, &file, &[]).unwrap();
            assert_eq!(plan.argv[0], "member-runtime");
        }
        project.present[1].because[0].declared = Some(crate::Declared::Variant("disabled".into()));
        let policy = Policy::default();
        let cascade = Cascade {
            tree: &tree,
            project: &project,
            policy: &policy,
            registry: &Registry(PROVIDERS),
            builtins: &[],
            dep: None,
            confirm: None,
        };
        assert!(matches!(
            super::file_plan(&cascade, &file, &[]),
            Err(Refusal::NoCapability { .. })
        ));
    }

    #[test]
    fn file_capability_exclusions_and_missing_executables_remove_alternatives() {
        static PROVIDERS: &[Provider] = &[
            Provider {
                kind: Kind::RUNTIME,
                program: None,
                caps: Capabilities {
                    run_file: Some(RunFileCap {
                        extensions: &["ts"],
                        unsupported: &[],
                        program: None,
                        argv: t![File],
                    }),
                    ..Capabilities::NONE
                },
                ..FAKES[0]
            },
            Provider {
                id: ProviderId::Bun,
                kind: Kind::RUNTIME,
                caps: Capabilities {
                    run_file: Some(RunFileCap {
                        extensions: &["ts"],
                        unsupported: &[("ts", "unavailable")],
                        program: None,
                        argv: t![File],
                    }),
                    ..Capabilities::NONE
                },
                ..FAKES[0]
            },
        ];
        assert_eq!(
            Registry(PROVIDERS).file_runtimes(
                std::path::Path::new("x.ts"),
                &Project::default(),
                &Scope::Root
            ),
            []
        );
    }

    #[test]
    fn task_ranking_uses_the_effective_runtime_sources() {
        static PROVIDERS: &[Provider] = &[
            Provider {
                caps: Capabilities {
                    variants: &[("source-free", Capabilities::NONE)],
                    ..FAKES[0].caps
                },
                ..FAKES[0]
            },
            FAKES[1],
            FAKES[2],
            FAKES[3],
        ];
        let mut provider = present(ProviderId::Npm, Weight::Declared);
        provider.because[0].declared = Some(crate::Declared::Variant("source-free".into()));
        let project = Project {
            present: vec![provider],
            ..Project::default()
        };
        let policy = Policy {
            runtime: Some(Choice {
                id: ProviderId::Npm,
                from: Layer::Cli,
            }),
            ..Policy::default()
        };
        let task = task("build");
        assert_eq!(
            super::task_rank(&policy, &project, &Registry(PROVIDERS), &task).tier,
            super::task_rank(&Policy::default(), &project, &Registry(PROVIDERS), &task).tier
        );
        assert!(
            super::task_rank(&policy, &Project::default(), &Registry(PROVIDERS), &task).tier
                < super::task_rank(&policy, &project, &Registry(PROVIDERS), &task).tier
        );
    }

    #[test]
    fn environment_layers_are_resolved_in_the_plan() {
        let mut policy = Policy::default();
        policy.env.project = [
            ("SHARED".into(), "project".into()),
            ("ONLY_PROJECT".into(), "yes".into()),
        ]
        .into();
        policy.env.tool.insert(
            ProviderId::Npm,
            [
                ("SHARED".into(), "tool".into()),
                ("ONLY_TOOL".into(), "yes".into()),
            ]
            .into(),
        );
        policy
            .env
            .task
            .insert("build".into(), [("SHARED".into(), "task".into())].into());
        for (provider, name, expected, tool_value) in [
            (ProviderId::Npm, "build", "task", true),
            (ProviderId::Npm, "test", "tool", true),
            (ProviderId::Bun, "test", "project", false),
        ] {
            let plan = super::plan_with(
                &tree(),
                &Project::default(),
                &policy,
                &present(provider, Weight::Present),
                &Op::Run {
                    task: &task(name),
                    args: &[],
                },
                &Registry(FAKES),
            )
            .unwrap();
            let value = |key: &str| {
                plan.env
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.to_str().unwrap())
            };
            assert_eq!(value("SHARED"), Some(expected));
            assert_eq!(value("ONLY_PROJECT"), Some("yes"));
            assert_eq!(value("ONLY_TOOL"), tool_value.then_some("yes"));
        }
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "provider templates must not construct shell commands")]
    fn provider_shell_wrapper_violates_the_template_invariant() {
        static SHELL: &[Provider] = &[Provider {
            program: Some("sh"),
            caps: Capabilities {
                run_task: Some(RunTaskCap {
                    argv: t!["-c", Task, Args],
                    sources: &[ProviderId::PackageJson],
                }),
                ..Capabilities::NONE
            },
            ..FAKES[0]
        }];
        let _ = super::plan_with(
            &tree(),
            &Project::default(),
            &Policy::default(),
            &present(ProviderId::Npm, Weight::Present),
            &Op::Run {
                task: &task("hello"),
                args: &[],
            },
            &Registry(SHELL),
        );
    }

    #[test]
    fn a_provider_can_run_a_shell_script_without_constructing_a_command_string() {
        static PROVIDERS: &[Provider] = &[
            Provider {
                program: Some("sh"),
                caps: Capabilities {
                    run_task: Some(RunTaskCap {
                        argv: t![Task, Args],
                        sources: &[ProviderId::PackageJson],
                    }),
                    ..Capabilities::NONE
                },
                ..FAKES[0]
            },
            Provider {
                id: ProviderId::PackageJson,
                label: "package.json",
                ..FAKES[0]
            },
        ];
        let plan = super::plan_with(
            &tree(),
            &Project::default(),
            &Policy::default(),
            &present(ProviderId::Npm, Weight::Present),
            &Op::Run {
                task: &task("./script.sh"),
                args: &["-c".into(), "user argument".into()],
            },
            &Registry(PROVIDERS),
        )
        .unwrap();
        assert_eq!(plan.argv, ["sh", "./script.sh", "-c", "user argument"]);
    }

    fn present(provider: ProviderId, weight: Weight) -> Present {
        Present {
            provider,
            scope: Scope::Root,
            version: None,
            bin_dirs: vec![PathBuf::from("/p/node_modules/.bin")],
            because: vec![Evidence {
                provider: Some(provider),
                signal: Some(SignalId(0)),
                at: PathBuf::from("/p/lock"),
                scope: Scope::Root,
                weight,
                declared: None,
            }],
        }
    }

    fn task(name: &str) -> Task {
        Task {
            name: name.to_owned(),
            source: ProviderId::PackageJson,
            scope: Scope::Root,
            target: None,
            description: None,
            alias_of: None,
            forwards_to: None,
            detail: TaskDetail::default(),
        }
    }

    fn words(plan: &Plan) -> Vec<String> {
        plan.argv
            .iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn name_shapes_follow_the_exec_primitives() {
        assert_eq!(NameShape::of("eslint"), NameShape::BARE);
        assert_eq!(NameShape::of("@scope/pkg"), NameShape::BARE);
        assert_eq!(NameShape::of("eslint@9"), NameShape::VERSIONED);
        assert_eq!(NameShape::of("@scope/pkg@1"), NameShape::VERSIONED);
        assert_eq!(NameShape::of("user/repo#ref"), NameShape::REMOTE);
        assert_eq!(NameShape::of("github:owner/repo"), NameShape::REMOTE);
        assert_eq!(NameShape::of("git+ssh://host/repo"), NameShape::REMOTE);
        assert_eq!(NameShape::of("C:\\tools\\x"), NameShape::PATH_LIKE);
        assert_eq!(NameShape::of("C:/tools/x"), NameShape::PATH_LIKE);
        assert_eq!(NameShape::of("./cmd/foo"), NameShape::PATH_LIKE);
        assert_eq!(
            NameShape::of("golang.org/x/tools/cmd/godoc@latest"),
            NameShape::PATH_LIKE
        );
    }

    #[test]
    fn monorepo_task_names_are_not_local_paths() {
        assert!(super::has_local_prefix("/usr/bin/x"));
        assert!(super::has_local_prefix("./x"));
        assert!(!super::has_local_prefix("//:format"));
        assert!(!super::has_local_prefix("//scripts/probe:test"));
    }

    #[test]
    fn a_task_runs_through_the_provider_that_dispatches_its_source() {
        let registry = Registry(FAKES);
        let project = Project {
            present: vec![present(ProviderId::Npm, Weight::Locked)],
            tasks: vec![task("build")],
            ..Project::default()
        };
        let args = ["--watch".to_owned()];
        let policy = Policy {
            verbosity: Verbosity::Quiet,
            ..Policy::default()
        };
        let made = plan(
            &tree(),
            &project,
            &policy,
            &Op::Run {
                task: &project.tasks[0],
                args: &args,
            },
            &registry,
        )
        .expect("npm runs package.json scripts");
        assert_eq!(
            words(&made),
            ["npm", "--silent", "run", "build", "--", "--watch"]
        );
        assert_eq!(made.provider, Some(ProviderId::Npm));
        assert_eq!(made.trust, Trust::Project);
        assert_eq!(made.path_prepend, [PathBuf::from("/p/node_modules/.bin")]);
        assert_eq!(made.decided_by, [Layer::Lockfile(PathBuf::from("/p/lock"))]);
        assert_eq!(made.clamps, []);
        assert_eq!(made.because.len(), 1);
    }

    #[test]
    fn the_runtime_choice_takes_its_own_form_and_records_a_clamp() {
        let registry = Registry(FAKES);
        let project = Project {
            present: vec![
                present(ProviderId::Npm, Weight::Locked),
                present(ProviderId::Bun, Weight::Probed),
            ],
            tasks: vec![task("build")],
            ..Project::default()
        };
        let policy = Policy {
            runtime: Some(Choice {
                id: ProviderId::Bun,
                from: Layer::Cli,
            }),
            verbosity: Verbosity::Silent,
            ..Policy::default()
        };
        let run = plan(
            &tree(),
            &project,
            &policy,
            &Op::Run {
                task: &project.tasks[0],
                args: &[],
            },
            &registry,
        )
        .expect("bun as the runtime");
        assert_eq!(words(&run), ["bun", "--bun", "run", "build"]);
        assert_eq!(run.decided_by, [Layer::Cli]);
        assert_eq!(run.clamps.len(), 1);
        assert_eq!(run.clamps[0].requested, "silent");
        assert_eq!(run.clamps[0].granted, "normal");
        let exec = plan(
            &tree(),
            &project,
            &policy,
            &Op::Exec {
                name: "eslint",
                args: &[],
            },
            &registry,
        )
        .expect("bun as the exec runtime");
        assert_eq!(words(&exec), ["bun", "x", "--bun", "eslint"]);
        assert_eq!(exec.reach, Reach::Network);
    }

    #[test]
    fn a_name_of_the_wrong_shape_never_reaches_the_primitive() {
        let registry = Registry(FAKES);
        let project = Project {
            present: vec![present(ProviderId::Npm, Weight::Locked)],
            tasks: Vec::new(),
            ..Project::default()
        };
        let refusal = plan(
            &tree(),
            &project,
            &Policy::default(),
            &Op::Exec {
                name: "user/repo#ref",
                args: &[],
            },
            &registry,
        )
        .expect_err("npx never sees a path");
        assert_eq!(
            refusal,
            Refusal::Unsafe(Unsafe::NameShape {
                name: "user/repo#ref".to_owned(),
                provider: ProviderId::Npm,
            })
        );
        let go = Project {
            present: vec![present(ProviderId::Go, Weight::Locked)],
            tasks: Vec::new(),
            ..Project::default()
        };
        let made = plan(
            &tree(),
            &go,
            &Policy::default(),
            &Op::Exec {
                name: "golang.org/x/tools/cmd/godoc@latest",
                args: &[],
            },
            &registry,
        )
        .expect("go run takes a path");
        assert_eq!(
            words(&made),
            ["go", "run", "golang.org/x/tools/cmd/godoc@latest"]
        );
        assert_eq!(made.reach, Reach::Network);
        for spec in ["user/repo#ref", "github:owner/repo"] {
            let refusal = plan(
                &tree(),
                &go,
                &Policy::default(),
                &Op::Exec {
                    name: spec,
                    args: &[],
                },
                &registry,
            )
            .expect_err("go run never sees a git spec");
            assert_eq!(
                refusal,
                Refusal::Unsafe(Unsafe::NameShape {
                    name: spec.to_owned(),
                    provider: ProviderId::Go,
                })
            );
        }
    }

    #[test]
    fn a_selected_package_takes_only_a_bare_binary_name() {
        let registry = Registry(FAKES);
        let project = Project {
            present: vec![present(ProviderId::Npm, Weight::Locked)],
            tasks: Vec::new(),
            ..Project::default()
        };
        for bin in ["./tool", "../x/tool", "/usr/bin/true", "bin/tool", "C:\\x"] {
            let refusal = plan(
                &tree(),
                &project,
                &Policy::default(),
                &Op::ExecPackage {
                    package: "typescript",
                    bin,
                    args: &[],
                },
                &registry,
            )
            .expect_err("npx --package never sees a path");
            assert_eq!(
                refusal,
                Refusal::Unsafe(Unsafe::NameShape {
                    name: bin.to_owned(),
                    provider: ProviderId::Npm,
                })
            );
        }
        for bin in ["tsc", "@scope/bin"] {
            let made = plan(
                &tree(),
                &project,
                &Policy::default(),
                &Op::ExecPackage {
                    package: "typescript",
                    bin,
                    args: &[],
                },
                &registry,
            )
            .expect("a bare binary name");
            assert_eq!(words(&made), ["npx", "--package", "typescript", "--", bin]);
        }
    }

    #[test]
    fn go_run_of_a_filesystem_path_stays_local() {
        let registry = Registry(FAKES);
        let go = Project {
            present: vec![present(ProviderId::Go, Weight::Locked)],
            tasks: Vec::new(),
            ..Project::default()
        };
        for name in ["./cmd/tool", ".", ".."] {
            let made = plan(
                &tree(),
                &go,
                &Policy::default(),
                &Op::Exec { name, args: &[] },
                &registry,
            )
            .expect("go run takes a path");
            assert_eq!(made.reach, Reach::Local, "{name}");
        }
    }

    #[test]
    fn a_test_runner_is_handed_the_files_it_asked_for() {
        let dir = TempDir::new("discover");
        fs::create_dir_all(dir.path().join("src/node_modules/x")).expect("dirs");
        fs::write(dir.path().join("src/a.test.js"), "").expect("file");
        fs::write(dir.path().join("test.js"), "").expect("file");
        fs::write(dir.path().join("src/node_modules/x/b.test.js"), "").expect("file");
        fs::write(dir.path().join("src/atest.js"), "").expect("file");
        let found = discover(dir.path(), &["test.js", "*.test.js"]);
        assert_eq!(
            found,
            [PathBuf::from("src/a.test.js"), PathBuf::from("test.js")]
        );
        let registry = Registry(FAKES);
        let project = Project {
            present: vec![present(ProviderId::Npm, Weight::Locked)],
            tasks: Vec::new(),
            ..Project::default()
        };
        let tree = Tree {
            cwd: dir.path().to_path_buf(),
            root: dir.path().to_path_buf(),
            members: Vec::new(),
        };
        let made = plan(
            &tree,
            &project,
            &Policy::default(),
            &Op::Test { args: &[] },
            &registry,
        )
        .expect("node --test over the files");
        assert_eq!(words(&made), ["node", "--test", "src/a.test.js", "test.js"]);
        let empty = TempDir::new("discover-empty");
        let tree = Tree {
            cwd: empty.path().to_path_buf(),
            root: empty.path().to_path_buf(),
            members: Vec::new(),
        };
        assert_eq!(
            plan(
                &tree,
                &project,
                &Policy::default(),
                &Op::Test { args: &[] },
                &registry
            ),
            Err(Refusal::NoTests {
                provider: ProviderId::Npm,
                dir: empty.path().to_path_buf(),
                patterns: vec!["test.js".to_owned(), "*.test.js".to_owned()],
            })
        );
        let outcome = dispatch(
            &cascade(&tree, &project, &Policy::default(), &registry),
            "test",
            &["--watch".to_owned()],
        );
        assert!(
            matches!(outcome, Err(Refusal::NoTests { .. })),
            "an empty discovery stops the cascade: {outcome:?}"
        );
    }

    #[test]
    fn a_runner_without_tests_yields_to_the_next_ecosystem() {
        let dir = TempDir::new("polyglot-test");
        let registry = Registry(FAKES);
        let project = Project {
            present: vec![
                present(ProviderId::Npm, Weight::Locked),
                present(ProviderId::Go, Weight::Locked),
            ],
            ..Project::default()
        };
        let tree = Tree {
            cwd: dir.path().to_path_buf(),
            root: dir.path().to_path_buf(),
            members: Vec::new(),
        };
        let made = plan(
            &tree,
            &project,
            &Policy::default(),
            &Op::Test { args: &[] },
            &registry,
        )
        .expect("go test runs when node finds no test files");
        assert_eq!(words(&made), ["go", "test", "./..."]);
        fs::write(dir.path().join("test.js"), "").expect("file");
        let made = plan(
            &tree,
            &project,
            &Policy::default(),
            &Op::Test { args: &[] },
            &registry,
        )
        .expect("node --test over the file");
        assert_eq!(words(&made), ["node", "--test", "test.js"]);
    }

    #[test]
    fn a_project_trust_env_layer_cannot_set_a_loader_hook() {
        let registry = Registry(FAKES);
        let project = Project {
            present: vec![present(ProviderId::Npm, Weight::Locked)],
            tasks: vec![task("build")],
            ..Project::default()
        };
        let mut policy = Policy::default();
        policy
            .env
            .project
            .insert("NODE_OPTIONS".to_owned(), "--require x".to_owned());
        let refusal = plan(
            &tree(),
            &project,
            &policy,
            &Op::Run {
                task: &project.tasks[0],
                args: &[],
            },
            &registry,
        )
        .expect_err("loader hooks are refused");
        assert_eq!(
            refusal,
            Refusal::Unsafe(Unsafe::LoaderHook {
                name: "NODE_OPTIONS".to_owned()
            })
        );
        policy.trust = crate::policy::TrustPolicy::Full;
        let made = plan(
            &tree(),
            &project,
            &policy,
            &Op::Run {
                task: &project.tasks[0],
                args: &[],
            },
            &registry,
        )
        .expect("user trust may set anything");
        assert_eq!(made.env.len(), 1);
    }

    #[test]
    fn every_project_trust_env_layer_refuses_bash_env() {
        let registry = Registry(FAKES);
        let project = Project {
            present: vec![present(ProviderId::Npm, Weight::Locked)],
            tasks: vec![task("build")],
            ..Project::default()
        };
        let hook = || EnvTable::from([("BASH_ENV".to_owned(), "hook.sh".to_owned())]);
        for env in [
            EnvLayers {
                project: hook(),
                ..EnvLayers::default()
            },
            EnvLayers {
                tool: BTreeMap::from([(ProviderId::Npm, hook())]),
                ..EnvLayers::default()
            },
            EnvLayers {
                task: BTreeMap::from([("build".to_owned(), hook())]),
                ..EnvLayers::default()
            },
        ] {
            let policy = Policy {
                env,
                ..Policy::default()
            };
            let refusal = plan(
                &tree(),
                &project,
                &policy,
                &Op::Run {
                    task: &project.tasks[0],
                    args: &[],
                },
                &registry,
            )
            .expect_err("BASH_ENV is refused");
            assert_eq!(
                refusal,
                Refusal::Unsafe(Unsafe::LoaderHook {
                    name: "BASH_ENV".to_owned()
                })
            );
        }
    }

    fn cascade<'a>(
        tree: &'a Tree,
        project: &'a Project,
        policy: &'a Policy,
        registry: &'a Registry,
    ) -> Cascade<'a> {
        Cascade {
            tree,
            project,
            policy,
            registry,
            builtins: &["list", "install"],
            dep: None,
            confirm: None,
        }
    }

    fn rung_of(found: &(Rung, Dispatch)) -> &'static str {
        found.0.name
    }

    fn argv(found: &(Rung, Dispatch)) -> Vec<String> {
        match &found.1 {
            Dispatch::Plan(made) => words(made),
            Dispatch::Builtin(name) => vec![name.clone()],
        }
    }

    #[test]
    fn a_builtin_verb_always_precedes_a_same_named_task() {
        let registry = Registry(FAKES);
        let policy = Policy::default();
        let tree = tree();
        let bare = Project {
            present: vec![present(ProviderId::Npm, Weight::Locked)],
            tasks: Vec::new(),
            ..Project::default()
        };
        let found = dispatch(&cascade(&tree, &bare, &policy, &registry), "list", &[])
            .expect("the builtin rung takes it");
        assert_eq!(rung_of(&found), "builtin");
        assert_eq!(found.1, Dispatch::Builtin("list".to_owned()));

        let shadowed = Project {
            present: vec![present(ProviderId::Npm, Weight::Locked)],
            tasks: vec![task("list")],
            ..Project::default()
        };
        let found = dispatch(&cascade(&tree, &shadowed, &policy, &registry), "list", &[])
            .expect("the builtin rung takes it despite the task");
        assert_eq!(rung_of(&found), "builtin");
        assert_eq!(found.1, Dispatch::Builtin("list".to_owned()));
    }

    #[test]
    fn an_exact_member_name_or_path_outranks_a_directory_name() {
        let root = PathBuf::from("/ws");
        let tree = |names: [&str; 2]| Tree {
            cwd: root.clone(),
            root: root.clone(),
            members: ["apps/web", "tools/web"]
                .into_iter()
                .zip(names)
                .map(|(path, name)| Scope::Member {
                    name: name.to_owned(),
                    dir: root.join(path),
                })
                .collect(),
        };
        let addressed = |tree: &Tree, spelling: &str| -> Vec<PathBuf> {
            tree.members
                .iter()
                .filter(|scope| super::scope_matches(tree, scope, spelling))
                .filter_map(|scope| match scope {
                    Scope::Member { dir, .. } => Some(dir.clone()),
                    Scope::Root => None,
                })
                .collect()
        };
        let named = tree(["@acme/web", "web"]);
        assert_eq!(addressed(&named, "web"), [root.join("tools/web")]);
        assert_eq!(addressed(&named, "apps/web"), [root.join("apps/web")]);
        assert_eq!(addressed(&named, "nope").len(), 0);
        let unnamed = tree(["@acme/app-web", "@acme/tool-web"]);
        assert_eq!(
            addressed(&unnamed, "web"),
            [root.join("apps/web"), root.join("tools/web")]
        );
    }

    #[test]
    fn a_miss_lists_every_rung_it_tried_in_order() {
        let registry = Registry(FAKES);
        let policy = Policy::default();
        let tree = Tree {
            cwd: std::env::temp_dir().join("runner-core-no-such-dir"),
            root: std::env::temp_dir().join("runner-core-no-such-dir"),
            members: Vec::new(),
        };
        let project = Project::default();
        let refusal = dispatch(
            &cascade(&tree, &project, &policy, &registry),
            "runner-core-no-such-token",
            &[],
        )
        .expect_err("nothing takes it");
        let Refusal::NotFound { name, tried } = refusal else {
            panic!("a miss is not found");
        };
        assert_eq!(name, "runner-core-no-such-token");
        assert_eq!(
            tried.iter().map(|rung| rung.name).collect::<Vec<_>>(),
            CASCADE.iter().map(|rung| rung.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_reach_gate_refuses_a_fetching_rung_and_asks_before_one() {
        let registry = Registry(FAKES);
        let tree = tree();
        let project = Project {
            present: vec![present(ProviderId::Npm, Weight::Locked)],
            tasks: Vec::new(),
            ..Project::default()
        };
        let local = Policy {
            download: Download::Refuse,
            ..Policy::default()
        };
        let refusal = dispatch(
            &cascade(&tree, &project, &local, &registry),
            "runner-core-no-such-tool",
            &[],
        )
        .expect_err("a local policy refuses the exec rung");
        assert!(matches!(
            refusal,
            Refusal::Declined { ref rung, .. } if rung.name == "exec"
        ));

        let allow = Policy {
            download: Download::Allow,
            ..Policy::default()
        };
        let found = dispatch(
            &cascade(&tree, &project, &allow, &registry),
            "runner-core-no-such-tool",
            &[],
        )
        .expect("allow proceeds");
        assert_eq!(rung_of(&found), "exec");
        assert_eq!(argv(&found), ["npx", "runner-core-no-such-tool"]);

        let asked = std::cell::RefCell::new(Vec::new());
        let refuse = |plan: &Plan| {
            asked.borrow_mut().push(plan.argv.clone());
            false
        };
        let ask = Policy::default();
        let mut with_prompt = cascade(&tree, &project, &ask, &registry);
        with_prompt.confirm = Some(&refuse);
        let refusal = dispatch(&with_prompt, "runner-core-no-such-tool", &[])
            .expect_err("a declined prompt refuses");
        assert!(matches!(
            refusal,
            Refusal::Declined { ref argv, .. } if *argv == ["npx", "runner-core-no-such-tool"]
        ));
        assert_eq!(*asked.borrow(), [["npx", "runner-core-no-such-tool"]]);
    }

    #[test]
    fn a_local_go_package_runs_under_a_refusing_download_policy() {
        let dir = TempDir::new("go-local");
        fs::create_dir_all(dir.path().join("cmd/tool")).expect("dirs");
        let registry = Registry(FAKES);
        let tree = Tree {
            cwd: dir.path().to_path_buf(),
            root: dir.path().to_path_buf(),
            members: Vec::new(),
        };
        let project = Project {
            present: vec![present(ProviderId::Go, Weight::Locked)],
            tasks: Vec::new(),
            ..Project::default()
        };
        let local = Policy {
            download: Download::Refuse,
            ..Policy::default()
        };
        for name in ["./cmd/tool", "."] {
            let found = dispatch(&cascade(&tree, &project, &local, &registry), name, &[])
                .expect("a local package needs no download");
            assert_eq!(rung_of(&found), "local-exec", "{name}");
            assert_eq!(argv(&found), ["go", "run", name]);
        }
    }

    #[test]
    fn a_root_task_is_visible_from_a_member_and_the_member_wins_its_own_name() {
        let registry = Registry(FAKES);
        let policy = Policy::default();
        let member = PathBuf::from("/p/apps/web");
        let tree = Tree {
            cwd: member.clone(),
            root: PathBuf::from("/p"),
            members: vec![Scope::Member {
                name: "web".to_owned(),
                dir: member.clone(),
            }],
        };
        let scoped = |name: &str, scope: Scope| Task {
            scope,
            ..task(name)
        };
        let project = Project {
            present: vec![present(ProviderId::Npm, Weight::Locked)],
            tasks: vec![
                scoped("build", Scope::Root),
                scoped(
                    "build",
                    Scope::Member {
                        name: "web".to_owned(),
                        dir: member.clone(),
                    },
                ),
                scoped("release", Scope::Root),
            ],
            ..Project::default()
        };
        let cascade = cascade(&tree, &project, &policy, &registry);
        let found = dispatch(&cascade, "build", &[]).expect("the member's own task wins");
        let Dispatch::Plan(made) = &found.1 else {
            panic!("a task is a plan");
        };
        assert_eq!(made.scope.label(), "web");
        assert_eq!(made.cwd, member);

        let found = dispatch(&cascade, "release", &[]).expect("a root task is visible");
        let Dispatch::Plan(made) = &found.1 else {
            panic!("a task is a plan");
        };
        assert_eq!(made.scope, Scope::Root);
        assert_eq!(made.cwd, PathBuf::from("/p"));
    }

    #[test]
    fn a_name_two_members_define_is_ambiguous() {
        let registry = Registry(FAKES);
        let policy = Policy::default();
        let tree = tree();
        let member = |name: &str| Scope::Member {
            name: name.to_owned(),
            dir: PathBuf::from("/p").join(name),
        };
        let project = Project {
            present: vec![present(ProviderId::Npm, Weight::Locked)],
            tasks: vec![
                Task {
                    scope: member("web"),
                    ..task("build")
                },
                Task {
                    scope: member("api"),
                    ..task("build")
                },
            ],
            ..Project::default()
        };
        let refusal = dispatch(&cascade(&tree, &project, &policy, &registry), "build", &[])
            .expect_err("two members, no winner");
        let Refusal::Ambiguous { candidates, .. } = refusal else {
            panic!("a tie is ambiguous");
        };
        assert_eq!(candidates.len(), 2);
        assert_eq!(
            crate::suggest::corrections(
                &cascade(&tree, &project, &policy, &registry),
                "biuld",
                &[]
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_nested_member_wins_a_name_its_enclosing_member_shares() {
        let registry = Registry(FAKES);
        let policy = Policy::default();
        let outer = Scope::Member {
            name: "outer".to_owned(),
            dir: PathBuf::from("/p/packages/outer"),
        };
        let inner = Scope::Member {
            name: "inner".to_owned(),
            dir: PathBuf::from("/p/packages/outer/inner"),
        };
        let tree = Tree {
            cwd: PathBuf::from("/p/packages/outer/inner"),
            root: PathBuf::from("/p"),
            members: vec![outer.clone(), inner.clone()],
        };
        let project = Project {
            present: vec![present(ProviderId::Npm, Weight::Locked)],
            tasks: vec![
                Task {
                    scope: outer,
                    ..task("hello")
                },
                Task {
                    scope: inner.clone(),
                    ..task("hello")
                },
            ],
            ..Project::default()
        };
        let cascade = cascade(&tree, &project, &policy, &registry);
        let selected = super::select(&cascade, "hello")
            .expect("the innermost member wins")
            .expect("a task");
        assert_eq!(selected.scope, inner);
    }

    #[cfg(unix)]
    #[test]
    fn a_fallback_runtime_observes_the_host_before_it_plans() {
        fn variant(evidence: &[Evidence]) -> Vec<Evidence> {
            evidence
                .iter()
                .filter(|e| e.provider == Some(ProviderId::Node))
                .map(|e| Evidence {
                    declared: Some(crate::Declared::Variant("alt".into())),
                    ..e.clone()
                })
                .collect()
        }
        const ALT: Capabilities = Capabilities {
            file_fallback: true,
            run_file: Some(RunFileCap {
                extensions: &["widget"],
                unsupported: &[],
                program: Some("alt-runtime"),
                argv: t![File],
            }),
            ..Capabilities::NONE
        };
        static PROVIDERS: &[Provider] = &[Provider {
            id: ProviderId::Node,
            label: "node",
            program: Some("sh"),
            kind: Kind::RUNTIME,
            signals: &[Signal::Probe("sh")],
            caps: Capabilities {
                variants: &[("alt", ALT)],
                file_fallback: true,
                run_file: Some(RunFileCap {
                    extensions: &["widget"],
                    unsupported: &[],
                    program: None,
                    argv: t![File],
                }),
                ..Capabilities::NONE
            },
            hooks: Hooks {
                before_plan: None,
                after_observe: Some(|_, evidence| Ok(variant(evidence))),
            },
            ..FAKES[0]
        }];
        let dir = TempDir::new("fallback-observe");
        let file = dir.path().join("demo.widget");
        fs::write(&file, "").unwrap();
        let tree = Tree {
            root: dir.path().to_owned(),
            cwd: dir.path().to_owned(),
            members: Vec::new(),
        };
        let project = Project::default();
        let policy = Policy::default();
        let cascade = Cascade {
            tree: &tree,
            project: &project,
            policy: &policy,
            registry: &Registry(PROVIDERS),
            builtins: &[],
            dep: None,
            confirm: None,
        };
        let plan = super::file_plan(&cascade, &file, &[]).unwrap();
        assert_eq!(plan.argv[0], "alt-runtime");
        assert_eq!(plan.because[0].at, file);
        assert!(plan.because[0].provider.is_none());
        assert!(
            plan.because
                .iter()
                .any(|e| e.provider == Some(ProviderId::Node) && e.weight == Weight::Probed)
        );
    }

    #[test]
    fn a_local_file_runs_on_the_runtime_that_takes_its_extension() {
        let dir = TempDir::new("file-plan");
        fs::write(dir.path().join("main.ts"), "console.log(1)\n").expect("source");
        let script = dir.path().join("tool.sh");
        fs::write(&script, "#!/usr/bin/env -S bash -e\necho hi\n").expect("script");
        let registry = Registry(FAKES);
        let policy = Policy::default();
        let tree = Tree {
            cwd: dir.path().to_path_buf(),
            root: dir.path().to_path_buf(),
            members: Vec::new(),
        };
        let project = Project {
            present: vec![present(ProviderId::Bun, Weight::Locked)],
            tasks: Vec::new(),
            ..Project::default()
        };
        let cascade = Cascade {
            builtins: &[],
            ..cascade(&tree, &project, &policy, &registry)
        };

        let found = dispatch(&cascade, "./main.ts", &[]).expect("the path rung takes it");
        assert_eq!(rung_of(&found), "path");
        assert_eq!(
            argv(&found),
            ["bun", dir.path().join("main.ts").to_string_lossy().as_ref()]
        );

        let found = dispatch(&cascade, "main.ts", &[]).expect("the file rung takes it");
        assert_eq!(rung_of(&found), "file");

        let found = dispatch(&cascade, "tool.sh", &[]).expect("the shebang names the interpreter");
        assert_eq!(
            argv(&found),
            ["bash", "-e", script.to_string_lossy().as_ref()]
        );
    }

    #[test]
    fn a_shebang_parses_every_env_spelling() {
        let dir = TempDir::new("shebang");
        let cases: [(&str, &str, Option<&str>); 5] = [
            ("#!/bin/sh\n", "/bin/sh", None),
            ("#!/usr/bin/python3 -u\n", "/usr/bin/python3", Some("-u")),
            ("#!/usr/bin/env node\n", "node", None),
            (
                "#!/usr/bin/env -S deno run --quiet\n",
                "deno",
                Some("run --quiet"),
            ),
            ("#!/usr/bin/env -Sbun run\n", "bun", Some("run")),
        ];
        for (index, (line, program, arg)) in cases.into_iter().enumerate() {
            let path = dir.path().join(format!("s{index}"));
            fs::write(&path, line).expect("script");
            assert_eq!(
                read_shebang(&path),
                Some(Shebang {
                    program: program.to_owned(),
                    args: arg
                        .into_iter()
                        .flat_map(str::split_whitespace)
                        .map(ToOwned::to_owned)
                        .collect(),
                }),
                "{line}"
            );
        }
        let plain = dir.path().join("plain");
        fs::write(&plain, "echo hi\n").expect("script");
        assert_eq!(read_shebang(&plain), None);
    }

    #[test]
    fn an_op_no_present_provider_takes_names_no_provider() {
        let refusal = plan(
            &tree(),
            &Project::default(),
            &Policy::default(),
            &Op::Install { operations: &[] },
            &Registry(FAKES),
        )
        .expect_err("nothing is present");
        assert_eq!(refusal, Refusal::NoProvider { op: "install" });
    }

    #[test]
    fn resolve_path_expands_only_the_current_users_tilde() {
        let base = PathBuf::from("/work");
        assert_eq!(resolve_path(&base, "~alice/bin"), base.join("~alice/bin"));
        assert_eq!(resolve_path(&base, "./bin/tool"), base.join("bin/tool"));
        if let Some(home) = std::env::home_dir() {
            assert_eq!(resolve_path(&base, "~"), home);
            assert_eq!(resolve_path(&base, "~/bin"), home.join("bin"));
        }
    }
}
