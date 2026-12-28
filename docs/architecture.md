# runner core design

runner observes a directory, decides which tools are present and what they
can do, and turns one request into one command it can explain.

Every type, trait and rule in this document is derived from that sentence.
Anything that cannot be derived from it does not belong in the core.

## 1. Vocabulary

| Word       | Meaning                                                                                                      |
| ---------- | ------------------------------------------------------------------------------------------------------------ |
| Tree       | The directory runner was invoked for, its ancestors up to the project root, and its workspace members.       |
| Provider   | One tool runner knows about: a package manager, a task source, a runtime, or a tool manager. One value each. |
| Signal     | Something a provider tells the core to look for: a file, a manifest field, a lockfile, an env var.           |
| Evidence   | A signal that was found, with where it was found, which scope it belongs to, and how strong it is.           |
| Scope      | The workspace member a piece of evidence or a task belongs to, or the root.                                  |
| Present    | A provider with enough evidence to count as part of the project, plus its resolved version and bin dirs.     |
| Capability | Something a present provider can do, with the parameters the core needs to drive it.                         |
| Op         | What the user asked for: install, run a task, exec a name, run a file, test, clean, health.                  |
| Policy     | The override chain, resolved per task: CLI, env, `[tasks.<name>]`, `runner.toml`, manifest, lockfile, probe. |
| Plan       | One command, the provider that owns it, its trust and reach, and the evidence and policy that produced it.   |
| Scheme     | An ecosystem's version grammar and comparison rules.                                                         |

## 2. Pipeline

```text
observe(tree)            -> Result<Vec<Evidence>, io::Error>
resolve(evidence, policy) -> Result<Project { present, tasks, warnings, unread }, io::Error>
plan(project, op, policy) -> Result<Plan, Refusal>
execute(plan)             -> ExitStatus
explain(plan | project)   -> Report
```

Each subcommand is one of these stages exposed. A failed read-only observation
query is an error with its provider and scope, never an empty evidence list. A
task source whose tasks cannot be read is recorded in `Project.unread` with its
provider, scope and message; `list` reports it, and the run cascade refuses at
the task rung instead of passing the name to later rungs. A tool manager's
executable-directory query that fails leaves that provider without directories
and adds a warning.

Make discovery reads GNU make's expanded database, including `eval` and
included-file targets. A final makefile raises an intentional parse error;
the query accepts the database only when that marker is reached. This exits
before make's remake and goal phases, so neither generated include recipes
nor recursive `+` recipes run. Merely using `-q` or `-n` would not provide
that boundary. Make still evaluates parse-time `shell` and `file` functions,
so this observation can have effects specified by the Makefile. Without GNU
make, discovery falls back to literal source targets; query failures add a
warning alongside that fallback.

| Subcommand                    | Stops after | Notes                                               |
| ----------------------------- | ----------- | --------------------------------------------------- |
| `info`, `list`, `completions` | resolve     | Render the project.                                 |
| `doctor`                      | resolve     | Render the project plus every provider's health op. |
| `why`, any `--dry-run`        | plan        | Render the plan without executing it.               |
| `run`, `install`, `clean`     | execute     | Render the plan's arrow, then spawn.                |
| `config`, `schema`, `lsp`     | none        | Read the config types directly.                     |

Directory cleanup uses `CleanPlan { targets, because }`. Its targets come from
the effective clean capabilities of the root's providers and the invoking
member's providers. The executor removes those directories. Health capabilities declare a list of read-only argv templates and
output parsers; doctor plans each check with host trust and reports query errors.

Explanation is the plan rendered. No subcommand rebuilds a decision by a
second code path.

## 3. Articles

Each article is a rule the whole tree obeys and names the test that enforces
it.

1. **Providers declare, the core decides.** A provider never reads policy. The
   core never branches on a provider id. Enforced by
   `crates/core/tests/provider_ids.rs`, which fails on any `ProviderId::`
   path in `crates/core/src` outside a test module.
2. **One resolver, every ecosystem, one override chain.** `resolve` takes an
   ecosystem argument. There is no second resolver. Enforced by a test that
   resolves each ecosystem through the same function with the same six
   layers and checks the winning layer is reported identically.
3. **Evidence before action.** A plan carries the evidence that produced it.
   A plan with an empty `because` is a bug. Enforced by a debug assertion in
   `execute` and a test over every op for every provider.
4. **Local before network.** Rungs of the run cascade are sorted by `Reach`.
   A rung that can fetch never precedes a rung that cannot. Enforced by a
   test that asserts the cascade table is sorted.
5. **Every setting declared once.** A CLI flag and its `RUNNER_*` variable
   come from one clap argument; the variable's name is derived from the
   command tree. A config key, its schema entry, its completion and its hover
   text come from one field of the config types. Enforced by the variable-name
   test over the clap tree, the schema drift guard, and the test that every
   schema key parses.
6. **Observation is read only.** Reading a file and asking a tool a read-only
   question are both observation. Asking a tool to change anything is
   execution and only a plan does that. Enforced by review, and by
   `observe` taking `&Tree` with no access to `Policy` or `Op`.
7. **Scope is a first class fact.** Every evidence and every task carries its
   scope. A filter that drops tasks by path is a bug. Enforced by a monorepo
   fixture that asserts root tasks are visible from a member and member
   tasks are visible from the root with their scope attached.
8. **Host tools come from the host.** A plan with `Trust::Host` never has
   project bin dirs on its `PATH`. Enforced by a test that commits a fake
   `node_modules/.bin/mise` and asserts the install plan does not resolve to
   it.
9. **No shell.** A plan is an argv. runner never renders a command line for a
   shell to parse. Tools that take a script body receive it as one argument.
   Provider-template tests enforce direct tool invocation. Explicit user shell
   commands retain their supplied arguments.

## 4. Core types

### 4.1 Identity

```rust
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProviderId {
    Npm,
    Yarn,
    Pnpm,
    Bun,
    Deno,
    Cargo,
    Go,
    Uv,
    Poetry,
    Pipenv,
    Bundler,
    Composer,
    Turbo,
    Nx,
    Make,
    Just,
    Task,
    Mise,
    Bacon,
    Volta,
    PackageJson,
    Pyproject, // …
}

pub enum Ecosystem {
    Node,
    Deno,
    Python,
    Rust,
    Go,
    Ruby,
    Php,
    Any,
}

bitflags! { pub struct Kind: u8 {
    const PACKAGE_MANAGER = 1; const TASK_SOURCE = 2; const RUNTIME = 4; const TOOL_MANAGER = 8;
} }
```

`ProviderId` is an index into the registry and carries no behaviour. Deno is
`PACKAGE_MANAGER | TASK_SOURCE | RUNTIME`. Mise is
`TASK_SOURCE | TOOL_MANAGER`. Kinds are a set because the tools are.

`Ecosystem::Any` is for task runners that do not belong to a language
(`make`, `just`, `mise`).

### 4.2 Signals and evidence

```rust
pub enum Signal {
    File(&'static str),         // present in the scope directory
    FileCaseless(&'static str), // present in the scope directory under any ASCII case
    FileUpwards(&'static str),  // present in the scope directory or an ancestor
    FileContent {
        name: &'static str,
        parse: fn(&str) -> Option<Declared>, // the file's text; None names nothing
    },
    Lockfile(&'static str), // a File that also pins the provider
    ManifestField {
        files: &'static [&'static str], // tried in order; JSON, JSON5, YAML or TOML by extension
        path: &'static str,
        parse: fn(&Field) -> Option<Declared>, // the value at `path` and the whole manifest
    },
    EnvVar(&'static str), // set in runner's own environment
    Probe(&'static str),  // executable on PATH, checked last
    Ask(fn(&Path) -> io::Result<Vec<Evidence>>), // a read-only subprocess, see article 6
}

pub enum Weight {
    Declared,
    Locked,
    Configured,
    Present,
    Probed,
}

pub struct Evidence {
    pub provider: Option<ProviderId>, // None for a discovered file or binary
    pub signal: Option<SignalId>,     // None when no provider signal owns the evidence
    pub at: PathBuf,
    pub scope: Scope,
    pub weight: Weight,
    pub declared: Option<Declared>, // a version constraint or a named alternative
}
```

Evidence is compared by weight, then by the declaration's own rank: a field
that names the provider (`packageManager`) outranks one that constrains it
(`devEngines.packageManager`), which outranks a variant derived from either.
A `packageManager` value that names no known manager voids
`devEngines.packageManager` in the same manifest, so the manifest declares
nothing and the lockfile or `PATH` decides. A signal's index in its
provider's table orders nothing across providers.
Among lockfiles of one ecosystem in one scope, one the repository tracks
demotes the untracked others to `Configured`; the client answers the tracked
question, since only it knows the repository.

```rust
pub enum Scope {
    Root,
    Member { name: String, dir: PathBuf },
}
```

`Weight` is ordered. `Declared` (a manifest says so) beats `Locked` (a
lockfile says so) beats `Configured` (a tool config exists) beats `Present`
(a directory such as `.venv` exists) beats `Probed` (it is on `PATH`). The
resolver sorts on weight within an ecosystem after policy has had its say.

`Signal::FileContent` reads a plain-text declaration such as `.nvmrc` or a
`.tool-versions` line into `Declared::Version`, so a runtime's expected
version is evidence like any manifest field.

`Signal::Ask` exists for tools that own their own truth, such as
`mise tasks --json`. It receives a directory and nothing else. It cannot see
policy or the op, so it cannot be turned into execution.

### 4.3 Provider

```rust
pub struct Provider {
    pub id: ProviderId,
    pub label: &'static str,
    pub aliases: &'static [&'static str],
    pub ecosystem: Ecosystem,
    pub kind: Kind,
    pub program: &'static str, // the executable name, probed with PATHEXT on Windows
    pub signals: &'static [Signal],
    pub caps: Capabilities,
    pub tasks: Option<fn(&Present, &Tree) -> Result<Extracted, Warning>>, /* tasks plus partial-read warnings */
    pub version: Option<fn(&Path, &Present) -> Result<String>>, /* queried from the scope directory */
    pub hooks: Hooks,
}

pub struct Hooks {
    pub before_plan:
        Option<fn(&Tree, &Present, &Op, &Policy, &mut Vec<Warning>) -> Result<(), Refusal>>,
    pub after_observe: Option<fn(&Tree, &[Evidence]) -> Result<Vec<Evidence>, io::Error>>,
}
```

A provider is a value in a `static REGISTRY: &[Provider]`. Most fields are
data. The three function pointers are the only places provider code runs,
and each has a narrow reason:

- `tasks` when the task format is the tool's own (justfile parsing, `mise
  tasks --json`, `[[bin]]` in `Cargo.toml`, `cmd/<name>` in Go).
- `version` when `<program> --version` output needs a tool-specific parse.
  It resolves `<program>` from the host `PATH` and never from a project bin
  dir. It runs in the present's scope directory, so a directory-aware shim
  answers for that project, and it runs for a manager the `PATH` fallback
  admitted as much as for one the project named.
- `hooks.before_plan` for a warning or refusal the core cannot know, such as
  bun and pnpm refusing to re-enable dependency build scripts without a
  manifest allowlist, `node --run` refusing a Node older than 22 or naming the
  lifecycle scripts it skips, make refusing words after a goal, and mise
  refusing a task run without the flags its usage spec requires. For a task
  that forwards to another runner's same-named task, the core also runs the
  forwarded provider's hook, so a `package.json` script `make build` meets
  make's refusal.
- `hooks.after_observe` for evidence derived from other evidence, such as
  yarn classic versus berry from the `packageManager` field, Go inside a
  checkout it can stamp, or Deno materializing `node_modules`.

A provider that needs a fourth function is telling you the core is missing a
capability parameter. Add the parameter.

### 4.4 Capabilities

```rust
pub struct Capabilities {
    pub install: Option<InstallCap>,
    pub run_task: Option<RunTaskCap>,
    pub run_default: Option<Template>,
    pub package_exec: Option<ExecCap>,
    pub exec: Option<ExecCap>,
    pub tool_exec: Option<ExecCap>, // explicit package execution (`x`)
    pub run_file: Option<RunFileCap>,
    pub test: Option<TestCap>,
    pub commands: &'static [NativeCommandCap],
    pub bins: Option<BinsCap>,
    pub writes: &'static [&'static str], // install dirs this provider materialises
    pub packages: Option<PackagesCap>,
    pub shims: Option<ShimsCap>,
    pub clean: Option<CleanCap>,
    pub workspaces: Option<WorkspaceCap>,
    pub health: &'static [HealthCap],
    pub usage: Option<UsageCap>,
    pub operations: &'static [&'static str],
    pub quiet: QuietSupport,
    pub variants: &'static [(&'static str, Self)],
    pub file_fallback: bool,
    pub file_interpreters: &'static [&'static str],
    pub task_priority: u8,
    pub task_table: TaskTable, // None | Key("scripts") | Name
    pub probe_priority: u8,    // order among package managers probed on PATH
}
```

Each capability holds an argv template and the parameters policy can turn on.
Observation hooks can derive `Declared::Variant` evidence; planning selects the
matching capability table without branching on provider identity. Yarn uses this
for Classic and Berry; with neither observed, its base table denies scripts
through both the Classic flag and the Berry variable. Go uses it to add
`-buildvcs=true` inside a checkout, Deno to write `node_modules` only when it
materializes one; `writes` lives in the table for that reason. `file_fallback` declares a
default interpreter for a supported file when no project runtime takes it. This
does not add the runtime to `Project.present`: the resulting plan carries the
discovered file as evidence. `file_interpreters` identifies shebangs an
explicitly chosen runtime can replace. `RunFileCap.unsupported` records
recognized file types a runtime cannot execute; `UnsupportedFile` records the
provider, path, reason, runtime-choice origin and compatible runtime providers.
The core derives alternatives from effective capabilities in the file's scope.
Clients offer the alternatives their own interfaces support. Observation hooks
preserve read and parse errors. A missing optional file contributes no
evidence. `task_priority` orders otherwise unranked task sources. Provider
defaults rank candidates; they do not remove later cascade rungs. When a task
source has no present package manager to run it, resolution takes the first
supporting one on `PATH` in `probe_priority` order. A provider is shaped for the op before its
`before_plan` hook runs, so a hook can only refuse an op the provider could
take. A test runner whose discovery finds nothing refuses as `NoTests`, and
the next present runner in candidate order is planned instead. A chosen
runtime keeps its refusal. An explicitly chosen package manager keeps its
refusal over the other runners of its ecosystem, and is `Invalid` when it has
no evidence in scope; runners of other ecosystems are still planned. When
no runner finds tests the first `NoTests` stops the cascade; only a project
without a test runner falls through.

```rust
pub struct InstallCap {
    pub argv: Template,                                            // ["install"]
    pub frozen: Frozen, /* Flag("--frozen-lockfile") | Subcommand("ci") | Env("UV_FROZEN","1") | Unsupported */
    pub scripts: ScriptSupport, /* deny: Flag("--ignore-scripts"), allow: Flag("--no-ignore-scripts") | Env(..) | FlagAndEnv(..) | Default | Unsupported */
    pub locked_only_with: &'static [(&'static str, &'static str)], /* config/lockfile pairs; empty is unconditional */
    pub lockfiles: Option<Lockfiles>, /* Named(&["npm-shrinkwrap.json"]) | Ask(fn(&Path) -> io::Result<Vec<PathBuf>>) */
}

pub struct RunTaskCap {
    pub argv: Template,                 // ["run", Task, Sep("--"), Args]
    pub sources: &'static [ProviderId], // task sources this provider can dispatch
}

pub struct ExecCap {
    pub program: Option<&'static str>, // npx is not npm, uvx is not uv
    pub argv: Template,                // ["exec", Name, Args] or ["x", Name, Args]
    pub reach: Reach, // Network for npx, bun x, uvx, deno x; Local for `yarn run` shapes
    pub accepts: NameShape, // Bare | PathLike | Versioned, so `go run` only takes module paths
}

pub struct RunFileCap {
    pub unsupported: &'static [(&'static str, &'static str)], // extension and refusal reason
    pub program: Option<&'static str>,
    pub extensions: &'static [&'static str],
    pub argv: Template,
}

pub struct TestCap {
    pub program: Option<&'static str>, // npm's test runner is `node --test`
    pub argv: Template,                // ["test", Args]
    pub discovery: Discovery, /* Tool (the runner finds its own files) | Files { patterns } | Detect(fn(&[&Path])) */
}

pub struct NativeCommandCap {
    pub name: &'static str, // exact command accepted after project tasks and dependencies
    pub argv: Template,     // ["fmt", "--no-script", Args]; always local
}

pub struct BinsCap {
    pub dirs: BinDirs,
} // Static(&["node_modules/.bin"]) | Ask(fn(&Path) -> io::Result<Vec<PathBuf>>)
pub struct CleanCap {
    pub dirs: &'static [&'static str],
    pub framework_dirs: &'static [&'static str],
    pub dir_suffixes: &'static [&'static str],
}
pub struct WorkspaceCap {
    pub members: fn(&Tree) -> Result<Vec<Scope>>,
}
pub struct HealthCap {
    pub argv: Template,
    pub parse: fn(&[u8]) -> Health,
}
pub struct UsageCap {
    pub spec: fn(&Tree, &Present, &Task) -> Result<Option<UsageSpec>, Warning>,
} // UsageSpec { signature, args, flags }: completion, `why` and required-flag checks
pub struct PackagesCap {
    pub installed: fn(&Tree, &Path, &str) -> Result<Option<Installed>, Warning>,
} // Installed { at, bins: [InstalledBin { name, runs: File(PathBuf) | Exec }], default_bin }
pub struct ShimsCap {
    pub dirs: fn() -> Vec<PathBuf>, // where the manager's shims live on this host
    pub resolve: fn(&str, &Path) -> Shim, // Resolved(PathBuf) | NotProvisioned | Unknown
}

pub struct QuietSupport {
    pub levels: [Option<Template>; 4],
    pub limitation: &'static str, // why the ladder stops where it does, for the Clamp
}
```

The `Template` type is what keeps the ordering quirks out of provider
functions:

```rust
pub enum Piece {
    Lit(&'static str),
    Task,
    Name,
    Args,
    Sep(&'static str),
    Quiet,
    Frozen,
    Scripts,
    File,
    Files, // what Discovery::Files found
    Op,    // the tool-manager operation
}
pub struct Template(pub &'static [Piece]);
```

mise wants `--quiet` before `run`, cargo wants `-q` after the subcommand,
npm wants `--silent` anywhere. Each is a different position of `Quiet` in
the template. The core renders the template, drops `Sep` when `Args` is
empty, and drops any parameter piece policy did not turn on.

`Discovery::Files` is what `node --test` needs and `bun test` does not.
`Discovery::Detect` is what Python needs, where the runner is itself a
finding: pytest, nose2, ward, Django, tox, nox, unittest, in that order,
each with its own evidence. It looks in the invocation directory, then the
provider's scope, and settles on `unittest` only after both.

### 4.5 Ops and policy

```rust
pub enum Op<'a> {
    Install { operations: &'a [String] },
    Run { task: &'a Task, args: &'a [String] },
    Exec { name: &'a str, args: &'a [String] },
    RunFile { file: &'a Path, args: &'a [String] },
    Test { args: &'a [String] },
    Command { name: &'a str, args: &'a [String] },
    Clean,
    Health { check: usize },
}

pub enum Layer {
    Cli,
    Env,
    ConfigFile(PathBuf),
    Manifest(PathBuf),
    Lockfile(PathBuf),
    Probe,
}

pub struct Policy {
    pub pm: PerEcosystem<Choice>, // `--pm`, `RUNNER_PM`, `[tasks.<name>].pm`
    pub source: Option<Choice>,   // `--source`, `RUNNER_SOURCE`, task/project `source`
    pub runtime: Option<Choice>,  // `--runtime`, `RUNNER_RUNTIME`, `[runtime].javascript`
    pub frozen: bool,             // `[install].frozen`
    pub scripts: ScriptPolicy,    // `[install].scripts`
    pub download: Download,       // Ask | Allow | Refuse: `--download`, top-level `download`
    pub verbosity: Verbosity,     // `[output.tool].quiet` and the quiet preset
    pub env: EnvLayers,           // project, per tool, per task
    pub trust: TrustPolicy,       // see section 6
}

pub struct Choice {
    pub id: ProviderId,
    pub from: Layer,
}
```

Policy is built per task from the resolved settings and handed to `resolve`
and `plan`. `observe` never sees it.

Settings come from two places. The clap tree defines every flag, and each flag
reads a variable derived from its position: `RUNNER_<FLAG>` for a global flag,
`RUNNER_<COMMAND>_<FLAG>` for a command's own, with a `--no-` form or an alias
sharing its setting's variable. The `runner.toml` types define every config
key: top-level `download`, `[runtime]`, `[chain]`, `[install]`, `[output]`,
`[env]`, `[tools.<name>].env` and `[tasks.<name>]`. A setting resolves from the
first layer that sets it: CLI, env, the task's table, the project table,
evidence, default. An explicit `false` is a value. The `-q` preset expands
into ordinary output settings at its own layer, and an individual output flag
on that layer overrides it.

### 4.6 Plan

```rust
pub struct Plan {
    pub provider: Option<ProviderId>, // None for a file on disk or a binary on a search path
    pub found: Option<PathBuf>,       // what the path, file, dep, bins or host rung found
    pub argv: Vec<OsString>,          // program first, never a shell string
    pub cwd: PathBuf,
    pub env: Vec<(OsString, OsString)>,
    pub env_remove: Vec<OsString>,
    pub path_prepend: Vec<PathBuf>, // empty when trust is Host
    pub warnings: Vec<Warning>,
    pub trust: Trust,
    pub reach: Reach,
    pub clamps: Vec<Clamp>, // requested vs granted, for verbosity and scripts
    pub because: Vec<Evidence>,
    pub decided_by: Vec<Layer>,
    pub scope: Scope,
}

pub enum Trust {
    Host,
    Project,
}
pub enum Reach {
    Local,
    Network,
}

pub enum Refusal {
    Invalid(String),
    Observation {
        kind: std::io::ErrorKind,
        message: String,
    },
    UnsupportedFile {
        provider: ProviderId,
        file: PathBuf,
        reason: &'static str,
        chosen_by: Option<Layer>,
        alternatives: Vec<ProviderId>,
    },
    NotFound {
        name: String,
        tried: Vec<Rung>,
    },
    Declined {
        name: String,
        rung: Rung,
    },
    NoCapability {
        provider: ProviderId,
        op: &'static str,
    },
    NoTask {
        name: String,
        source: Option<ProviderId>, // the source the address named
        scope: Option<String>,      // the scope the address named
    },
    Ambiguous {
        name: String,
        candidates: Vec<(ProviderId, Scope)>,
    },
    NoTests {
        provider: ProviderId,
        dir: PathBuf,
        patterns: Vec<String>,
    },
    NoSourceTask {
        source: ProviderId, // the source policy chose
        name: String,
    },
    NoLockfile {
        provider: ProviderId,
        dir: PathBuf,
        lockfiles: Vec<String>, // the `Signal::Lockfile` names, then `InstallCap::lockfiles`
    },
    Unsafe(Unsafe),
}
```

`select` keeps only tasks of the source `policy.source` chose and refuses as
`NoSourceTask` when another source alone defines the name; a name no task
carries still falls through to the later rungs. A task's `[tasks.<key>].env`
answers to `name`, `source:name`, `member:name` for a member task and the
`scope:source#name` FQN, least specific first, the spellings the verbosity
and stream settings use.

A frozen install refuses as `NoLockfile` when none of the provider's
`Signal::Lockfile` names exists in its scope, nor any path its
`InstallCap::lockfiles` adds (`npm-shrinkwrap.json`, the file the nearest
Deno config between the scope and the tree root names with `"lock"`), before
the manager is spawned.
`locked_only_with` is the exception for a provider whose lockfile is opt-in:
its frozen form is dropped, and nothing is refused, when no config/lockfile
pair exists. When the manifest and a lockfile in one scope name different
managers, the manifest's declaration wins and `Project.disagreements` records
both, which the package-manager decision reports as a warning. The plan's scope is the task's
scope for a task, the file's scope for a file, the invocation scope for an
exec, a test, a dependency's binary or a project bin the cascade found, and
the provider's own scope for an install; a runtime inherited from the root
still runs a member's file with the member's bin dirs, and a binary hoisted
to the root still runs with the invoking member's bin dirs first.

A `Plan` is complete. `execute` adds nothing and decides nothing. That is
what makes `why`, `--dry-run`, `doctor` and the arrow line agree, because
they all print the same struct. Command construction, synchronous execution and
parallel spawning share the evidence guard. Provider planning asserts that its templates
invoke tools directly. Explicit user shell commands preserve their argv. Configured execution
also checks that the command's argv still equals the plan. The CLI run path requires
a plan for subprocesses. `Dispatch::Builtin` executes in-process and explain renders
that action. A parallel chain runs its builtins after spawning every other item,
into buffers it replays through the same output as a task; `install` is refused
there. Task bodies are left
to their owning tools, including `deno task`; runner does not evaluate shell strings.

`Trust` is set by the op. Toolchain installs and health checks are `Host`.
Everything the project asked for is `Project`. See section 6.

### 4.7 The run cascade

```rust
pub struct Rung {
    pub name: &'static str,
    pub needs: Need,
    pub reach: Reach,
}

pub static CASCADE: &[Rung] = &[
    Rung {
        name: "builtin",
        needs: Need::BareVerb,
        reach: Reach::Local,
    },
    Rung {
        name: "path",
        needs: Need::ExplicitPath,
        reach: Reach::Local,
    },
    Rung {
        name: "task",
        needs: Need::Task,
        reach: Reach::Local,
    },
    Rung {
        name: "file",
        needs: Need::RelativeFile,
        reach: Reach::Local,
    },
    Rung {
        name: "dep",
        needs: Need::InstalledDep,
        reach: Reach::Local,
    },
    Rung {
        name: "test",
        needs: Need::Cap(Cap::Test),
        reach: Reach::Local,
    },
    Rung {
        name: "command",
        needs: Need::Cap(Cap::Command),
        reach: Reach::Local,
    },
    Rung {
        name: "bins",
        needs: Need::ProjectBins,
        reach: Reach::Local,
    },
    Rung {
        name: "host",
        needs: Need::HostPath,
        reach: Reach::Local,
    },
    Rung {
        name: "local-exec",
        needs: Need::Cap(Cap::Exec),
        reach: Reach::Local,
    },
    Rung {
        name: "manager",
        needs: Need::ToolManagerExec,
        reach: Reach::Network,
    },
    Rung {
        name: "exec",
        needs: Need::Cap(Cap::Exec),
        reach: Reach::Network,
    },
];
```

The command rung uses a provider's declared native command, such as Bun's
`check`, `fmt`, or `lint`. A chosen runtime supplies its own commands; otherwise
the selected package manager does, following the same scope and evidence order
as project tasks. It runs before host executables so a host `fmt` does not steal
Bun's formatter. Source-constrained requests never use this fallback.

The manager rung runs only a tool manager the project configures. An
activated shell or a binary on `PATH` is evidence of the tool, not of the
project asking for it.

The table is data so article 4 can be a test. The prompt lives in
`plan`, keyed on `reach` and `policy.download`, and it is the same prompt for
every network rung. Exec capabilities are tried only in the rung matching
their declared reach; a local exec capability precedes fetching tool managers.
Explicit `x` plans an `Op::ExecTool` (or `ExecPackage` for `--package`)
directly, bypassing the task cascade and task-specific settings. Its
`tool_exec` capability may differ from `exec`: pnpm uses `dlx`, and Yarn Berry
uses `dlx` rather than a local command runner. Both `x` and `install` authorize
their downloads unless a layer explicitly supplies another policy. Explanation
stops before execution and never prompts. Under `download = false` it reports
the refusal the run would hit, and under `ask` it notes that the run asks first.

### 4.8 Versions

```rust
pub trait Scheme {
    type Version: Ord;
    type Constraint;
    fn version(s: &str) -> Result<Self::Version, ParseError>;
    fn constraint(s: &str) -> Result<Self::Constraint, ParseError>;
    fn satisfies(v: &Self::Version, c: &Self::Constraint) -> bool;
}

pub enum Check {
    Satisfied,
    Violated { declared: String, found: String },
    Unknown { reason: String },
}

pub fn check<S: Scheme>(declared: &str, found: &str) -> Check;
```

Schemes are per ecosystem: `NodeSemver` (npm ranges), `CargoSemver`
(caret default, comma AND), `GoModule` (`v` prefix, `+incompatible`,
pseudo-versions), `Pep440`, `RubyGems` (`~>`, letter segments),
`ComposerSemver` (stability flags, branch aliases). A tool manager declares
its own for its tool table, since `node = "lts"` in `mise.toml` is none of
the above.

The scheme is a type parameter, so a Go version against a PEP 440 constraint
does not compile. `Unknown` is a real answer and `doctor` reports it as
"cannot evaluate" with the reason.

### 4.9 Tasks

```rust
pub struct Task {
    pub name: String,
    pub source: ProviderId,
    pub scope: Scope,
    pub target: Option<String>, // `go run ./cmd/name`, `cargo run --bin name`
    pub description: Option<String>,
    pub alias_of: Option<String>,
    pub forwards_to: Option<ProviderId>, // `"build": "just build"`
    pub detail: TaskDetail,              // depends, env, tools, usage, sources, outputs, timeout
}
```

`scope` replaces the current path filter. A task from the root seen from a
member is still a task, with `Scope::Root`. Precedence is computed from
scope by the core, once, and rendered by `list` and `why` from the same
field.

## 5. Provider anatomy

pnpm is pure data:

```rust
Provider {
    id: Pnpm, label: "pnpm", aliases: &[], ecosystem: Node, kind: PACKAGE_MANAGER, program: "pnpm",
    signals: &[Lockfile("pnpm-lock.yaml"), ManifestField { files: node::MANIFESTS, path: "packageManager", parse: node::package_manager },
               ManifestField { files: node::MANIFESTS, path: "devEngines.packageManager", parse: node::dev_engines }, Probe("pnpm")],
    caps: Capabilities {
        writes: &["node_modules"],
        install: Some(InstallCap { argv: t!["install"], frozen: Frozen::Flag("--frozen-lockfile"),
                                   scripts: ScriptSupport { deny: Flag("--ignore-scripts"), allow: Warn("needs onlyBuiltDependencies") }, .. }),
        run_task: Some(RunTaskCap { argv: t!["run", Task, Sep("--"), Args], sources: &[PackageJson] }),
        exec: Some(ExecCap { argv: t!["exec", Name, Args], reach: Network, accepts: Bare | Versioned }),
        run_file: None,
        test: Some(TestCap { program: Some("node"), argv: t![FileFlags, "--test", Args, Files], discovery: Files(&["test.{js,ts,…}", "*.test.{js,ts,…}"]),
                             file_flags: Some(node::strip_types) }),
        bins: Some(BinsCap { dirs: Static(&["node_modules/.bin"]) }),
        clean: Some(CleanCap { dirs: &["node_modules"] }),
        workspaces: Some(WorkspaceCap { members: node::workspace_members }),
        quiet: QuietSupport { levels: [None, Some(t!["--silent"]), None, None], stream: None },
        ..Capabilities::NONE
    },
    tasks: None, version: None, hooks: Hooks::NONE,
}
```

mise carries the functions the core cannot express as data:

```rust
Provider {
    id: Mise, label: "mise", aliases: &["rtx"], ecosystem: Any, kind: TASK_SOURCE | TOOL_MANAGER, program: "mise",
    signals: &[FileUpwards("mise.toml"), FileUpwards(".mise.toml"), FileUpwards("mise.local.toml"),
               FileUpwards(".config/mise/config.toml"), EnvVar("MISE_SHELL"), Ask(mise::tasks_json)],
    caps: Capabilities {
        run_task: Some(RunTaskCap { argv: t![Quiet, "run", Task, Sep("--"), Args], sources: &[Mise] }),
        exec: Some(ExecCap { argv: t!["exec", Sep("--"), Name, Args], reach: Network, accepts: Bare }),
        bins: Some(BinsCap { dirs: Ask(mise::bin_paths) }),
        health: &[HealthCap { argv: t!["tasks", "validate", "--json"], parse: mise::health }],
        usage: Some(UsageCap { spec: mise::usage }),
        operations: &["install", "bootstrap"],
        install: Some(InstallCap { argv: t![Op], frozen: Frozen::Flag("--locked"), locked_only_with: &[("mise.toml", "mise.lock")], .. }),
        quiet: QuietSupport { levels: [None, Some(t!["--quiet"]), None, None], stream: None },
        ..Capabilities::NONE
    },
    tasks: Some(mise::tasks), version: None, hooks: Hooks { before_plan: Some(mise::before_plan), .. },
}
```

Five functions, each answering a question only mise can answer. Nothing in
`crates/core/src` names mise.

## 6. Security and variability

### 6.1 Trust boundaries

Two parties can put bytes in front of runner, and they are not the same
party.

| Input                              | Controlled by | Trust   |
| ---------------------------------- | ------------- | ------- |
| CLI flags, `RUNNER_*` env          | user          | full    |
| `~/.config/runner/runner.toml`     | user          | full    |
| `runner.toml` in the repository    | repository    | project |
| manifests, lockfiles, tool configs | repository    | project |
| `node_modules/.bin`, `.venv/bin`   | repository    | project |
| tool manager bin dirs              | tool manager  | project |

Rules that follow:

1. **Host trust for host ops.** `Trust::Host` plans get the user's `PATH`
   only. The toolchain install, health checks and any subprocess used in
   observation run as `Host`. A committed `node_modules/.bin/mise` cannot
   become the mise that installs the toolchain.
2. **Env layers from project trust cannot replace the loader.** `[env]` in a
   repository `runner.toml` may add variables. It may not set `PATH`,
   `BASH_ENV`, `ENV`, `LD_PRELOAD`, `LD_LIBRARY_PATH`, `LD_AUDIT`,
   `DYLD_*`, `NODE_OPTIONS`, `BUN_OPTIONS`, `npm_config_node_options`,
   `npm_config_script_shell`, `PYTHONSTARTUP`, `PYTHONPATH`, `PYTHONHOME`,
   `PYTHONUSERBASE`, `RUBYOPT`, `RUBYLIB`, `PERL5OPT`, `PERL5LIB`,
   `PERLLIB`, `PERL5DB`, `GOFLAGS`, `RUSTC`, `RUSTC_WRAPPER`,
   `RUSTC_WORKSPACE_WRAPPER`, `CARGO_BUILD_RUSTC`,
   `CARGO_BUILD_RUSTC_WRAPPER`, `CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER`,
   `CARGO_TARGET_<triple>_RUNNER`, `CARGO_TARGET_<triple>_LINKER`,
   `GIT_CONFIG*`, `GIT_SSH`, `GIT_SSH_COMMAND`, `GIT_EXEC_PATH`,
   `GIT_ASKPASS`, `SSH_ASKPASS`, `GIT_PROXY_COMMAND`, `GIT_TEMPLATE_DIR`,
   `BASH_FUNC_*`, `MAKEFILES`, `npm_config_userconfig`,
   `npm_config_globalconfig`, `YARN_RC_FILENAME`, `YARN_YARN_PATH`,
   `GCONV_PATH`, `JAVA_TOOL_OPTIONS`, `JDK_JAVA_OPTIONS`, `_JAVA_OPTIONS`
   or any variable a tool documents as a code-loading hook. The core holds
   the denylist. A user-trust config may set anything.
3. **Network is a flag, and the flag has a policy.** Every rung and every
   capability declares `Reach`. `Reach::Network` plans consult
   `policy.download`: `Ask` prompts on a terminal and refuses without one,
   `Allow` proceeds, `Refuse` refuses. Unset, it is `Refuse`, so a missing
   task cannot implicitly fetch an identically named package. `--download`,
   `RUNNER_DOWNLOAD=1` or `download = true` opts in; an explicit `Ask` retains
   terminal confirmation. The explicit `x` and `install` commands authorize
   their downloads unless a layer supplies a different policy.
4. **Lifecycle scripts are a declared parameter.** `ScriptPolicy` maps to
   each provider's `ScriptSupport`. When a provider cannot honour the
   request the plan records a `Clamp` and the arrow says so.
5. **Tool manager trust is the tool manager's.** runner never runs
   `mise trust`. An untrusted config is evidence with a warning and
   `doctor` relays the tool's own message.
6. **Deno permissions are the project's.** A task gets what `deno.json`
   or the task declares. A local file runs with `--allow-read`,
   `--allow-write`, `--allow-net`, `--allow-env`, `--allow-run` and
   `--allow-sys`, the access node and bun give it. runner never adds `-A`,
   `--allow-import` or `--allow-ffi`.
7. **Symlinks do not escape.** Scope assignment canonicalises paths before
   comparing them to the root, so a task file symlinked in from outside is
   `Scope::Root` only when it really resolves under the root. A workspace
   member or a clean target that resolves outside the root is dropped.
8. **Names are validated by shape.** `ExecCap::accepts` says whether a
   provider takes bare names, path-like names or versioned names. A name
   with a path separator never reaches `npx`, and a bare name never reaches
   `go run`.
9. **Explanations print names, never values.** `why` and `doctor` render
   env layer keys and where they came from. Values stay out of every
   report.

### 6.2 What varies per ecosystem

The table is the checklist for a new provider. If a row has no matching
capability parameter, the core is missing one.

| Axis           | Node                                | Deno              | Python                                   | Rust                 | Go                 | Ruby                    | PHP             |
| -------------- | ----------------------------------- | ----------------- | ---------------------------------------- | -------------------- | ------------------ | ----------------------- | --------------- |
| Manifest       | `package.json`                      | `deno.json(c)`    | `pyproject.toml`                         | `Cargo.toml`         | `go.mod`           | `Gemfile`               | `composer.json` |
| PM declaration | `packageManager`, `devEngines`      | n/a               | `[tool.uv]`, `[tool.poetry]`             | n/a                  | n/a                | n/a                     | n/a             |
| Lockfile       | four, one per PM                    | `deno.lock`       | `uv.lock`, `poetry.lock`, `Pipfile.lock` | `Cargo.lock`         | `go.sum`           | `Gemfile.lock`          | `composer.lock` |
| Workspace      | `workspaces`, `pnpm-workspace.yaml` | `workspace`       | `[tool.uv.workspace]`                    | `[workspace]`        | `go.work`          | n/a                     | n/a             |
| Frozen install | flag, or `npm ci`                   | `--frozen`        | `--frozen`, `--no-update`, `--deploy`    | `--locked`           | n/a                | `BUNDLE_FROZEN=true`    | n/a             |
| Script policy  | flag or env, PM specific            | `--allow-scripts` | n/a                                      | n/a                  | n/a                | n/a                     | `--no-scripts`  |
| Exec primitive | `npx`, `bun x`, `pnpm exec`         | `deno x`          | `uvx`, `poetry run`                      | `cargo run --bin`    | `go run mod@ver`   | `bundle exec`           | `composer exec` |
| Exec reach     | network                             | network           | network for `uvx`                        | local                | network for `@ver` | local                   | local           |
| Run file       | `node`, `bun`, `tsx`                | `deno run`        | `python`                                 | n/a                  | `go run file.go`   | `ruby`                  | `php`           |
| Built-in test  | `node --test` with discovery        | `deno test`       | detect: pytest, nose2, …                 | `cargo test`         | `go test ./...`    | `bundle exec rake test` | n/a             |
| Task source    | `scripts`                           | `tasks`           | `[project.scripts]`                      | `[alias]`, `[[bin]]` | `cmd/<name>`       | n/a                     | `scripts`       |
| Bin dirs       | `node_modules/.bin`                 | n/a               | `.venv/bin`, `Scripts/`                  | `target/…`           | `$GOBIN`           | `bin/` via bundler      | `vendor/bin`    |
| Version scheme | npm semver                          | npm semver        | PEP 440                                  | cargo semver         | go module          | rubygems                | composer        |
| Runtime split  | node, bun, deno                     | itself            | interpreter per venv                     | n/a                  | n/a                | n/a                     | n/a             |
| Quiet ladder   | `--silent`, `--loglevel`            | `-q`              | `-q`, `-qq`                              | `-q`                 | n/a                | `--quiet`               | `-q`, `-qq`     |
| Windows shim   | `.cmd`                              | `.exe`            | `.exe` in `Scripts/`                     | `.exe`               | `.exe`             | `.bat`                  | `.bat`          |

Tool managers add one more axis each: mise, volta, asdf and proto declare
tools, expose bin dirs, and may or may not be activated in the shell that
ran runner. That is the `BinsCap::Ask` case plus `EnvVar` signals, and
`ShimsCap` for the shims a manager puts on `PATH` in front of a tool it may
not have provisioned.

## 7. Core services

Provided once, used by every provider through the types above. A provider
never reimplements any of these.

- **Tree walk and scope.** Ancestor search, workspace member expansion,
  canonicalised containment.
- **Probe.** `PATH` and `PATHEXT` search with memoisation, plus extra dirs
  from `BinsCap` for resolution as well as spawning.
- **Template rendering.** Argv from `Template` plus policy.
- **Env layering.** Project, tool, task, in that order, filtered by trust.
- **Verbosity clamping.** Requested level to the strongest template the
  provider declares, recorded as a `Clamp`.
- **Reach gate.** The prompt and the download policy.
- **Labels, completion, schema, config validation.** All from the registry,
  the clap tree and the config types.
- **Rendering.** The arrow line, `why`, `doctor`, `--dry-run`, JSON, all
  from `Plan` and `Project`.
- **Warnings.** One sink, one ordering, one place that decides what a quiet
  preset hides.
- **Config init.** `runner config init` writes the schema pragma and every
  default the schema declares, live. The schema is the documentation.

## 8. Commands as stages

```rust
fn run(args) -> ExitStatus {
    let tree = Tree::open(args.dir)?;
    let policy = Policy::from(&args, &config::load(&tree)?);
    let evidence = observe(&tree)?;
    let project = resolve(&tree, evidence, &policy);
    let plan = plan(&project, &Op::from(&args), &policy)?;
    if args.dry_run { return render::explain(&plan); }
    render::arrow(&plan);
    execute(plan)
}
```

Every other subcommand is this function with a different stopping point.
`doctor` runs `Op::Health` for every present provider with a `HealthCap`
and appends the results to the project render.

## 9. Repository layout

The current tree is one crate with modules named after the tools they wrap.
Nothing in it stops `cmd/` from naming a tool, and nothing stops a tool
module from reading policy. Article 1 is enforceable by the compiler when
the crate boundary is the boundary.

```text
Cargo.toml                    workspace
crates/
  core/                       runner-run-core      types, pipeline, services
  schemes/                    runner-run-schemes   version grammars, one module per ecosystem
  providers/                  runner-run-providers one file per provider, the registry
  cli/                        runner-run           the `runner` and `run` binaries, rendering, lsp, schema output
tests/                        integration tests over the binaries
fixtures/                     test projects, one directory per scenario
schemas/                      generated JSON schemas, committed
docs/
  architecture.md
  host-quiet-support-matrix.md
  notes/                      design notes and issue write-ups now at the root
packaging/
  npm/  aur/  man/  action/
action.yml  install.sh  install.ps1   fixed by GitHub and by documented URLs
site/
```

Dependency direction is the design:

```text
schemes  <-  core  <-  providers  <-  cli
```

`core` has no dependency on `providers`, so it cannot name a tool. `providers`
depends on `core` for the types and nothing else, so a provider cannot read
policy. `cli` sees everything and owns nothing but presentation and
argument parsing.

Inside each crate, one file per noun from section 4:

```text
crates/core/src/
  lib.rs
  tree.rs        scope.rs       signal.rs      evidence.rs
  provider.rs    capability.rs  template.rs    registry.rs
  op.rs          policy.rs      plan.rs
  observe.rs     resolve.rs     cascade.rs     execute.rs
  probe.rs       env.rs         verbosity.rs   reach.rs
  task.rs        health.rs      warning.rs     scheme.rs

crates/providers/src/
  lib.rs         registry.rs
  node/          npm.rs pnpm.rs yarn.rs bun.rs manifest.rs workspace.rs
  deno.rs        cargo.rs       go.rs
  python/        uv.rs poetry.rs pipenv.rs pyproject.rs venv.rs
  bundler.rs     composer.rs
  runners/       turbo.rs nx.rs make.rs just.rs task.rs bacon.rs
  managers/      mise.rs volta.rs

crates/cli/src/
  main.rs        bin/run.rs     args.rs
  commands/      run.rs install.rs clean.rs list.rs info.rs why.rs doctor.rs config.rs schema.rs completions.rs man.rs lsp/
  render/        arrow.rs explain.rs json.rs doctor.rs list.rs
  invocation.rs  the RUNNER_* variables derived from the clap tree
  config/        load.rs values.rs
```

`registry.rs` in `core` holds the `Provider` type and lookup by id, label
or alias. `registry.rs` in `providers` holds the static array. The split is
what lets `core` be tested with a fake registry.

Features stay on the `cli` crate: `lsp`, `schema`, `run`. `core` and
`providers` build without any.

Files that move without changing: `tests/` stays where Cargo expects it and
runs against the `cli` crate. `tests/fixtures/` becomes `fixtures/` so the
docker tests and the unit tests share one path. `og-plan.md`,
`proposal.md`, `TODO.md` and the issue write-ups move to `docs/notes/`. The
packaging files move together so a release touches one directory.

## 10. Migration

The current tests are the oracle for what must keep working, after an audit
that sorts each test into spec, pinned accident, or vacuous. Pinned
accidents are rewritten to the intended behaviour before the core exists,
and the resulting failures are the list of behaviour changes the rewrite
makes on purpose.

Steps, each a pull request with the suite green at the end:

1. The workspace split from section 9 with no behaviour change: the current
   crate becomes `crates/cli`, root files move, `fixtures/` and
   `docs/notes/` appear. Empty `core`, `schemes` and `providers` crates.
2. `core` gets the types in section 4. `providers` gets a registry that
   wraps the existing `tool::*` functions. Drift test: every current enum
   variant has a registry entry with matching label.
3. `install` on the core. It has the most branch sites today.
4. `run` on the core: task dispatch, exec, run file, test, the cascade
   table, the reach gate.
5. One resolver per ecosystem, the Python one deleted.
6. Labels, schema, completion and config validation from the registry. The
   per-setting parse functions deleted.
7. `observe` replaces `detect.rs`. `why` and `doctor` render from evidence.
8. Delete every `tool::*` free function the registry no longer calls. At
   this point `cli` contains no tool name.

## 11. Settled questions

- `ProviderId` is one enum. Kinds are a set on each provider.
- Provider data is Rust statics, so the templates type-check.
- Polyglot `run test` plans the present runners in candidate order: policy
  choices first, then by scope and ecosystem. A runner that finds no tests
  yields to the next.
- `Scope` has two variants. A directory that declares a workspace is the root
  when invoked inside it and a member when invoked from an outer workspace.
- The Node scheme ships. Other ecosystems check no versions.
- `providers` is one crate, and the registry is a single array.
