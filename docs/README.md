# ISMA UI — Documentation

Desktop UI for the ISMA mathematical modeling environment, built in Rust on
[GPUI](https://gpui.dev) + [gpui-kit](https://crates.io/crates/gpui-kit).

## Purpose

ISMA UI is the desktop client of the environment: multi-project editing with
LISMA syntax highlighting (via the `isma-lsp` language server), a statechart
(blueprint) editor, the simulation execution pipeline, and GrIn result charts.
It launches the compiler CLI, the simulation runner CLI, the language server,
and GrIn as separate processes (direct CLI integration, no server; see
[the main repo's AGENTS.md](../../../AGENTS.md) → Out-of-Process Architecture).

This repository is the standalone cargo workspace
[SmallBossGames/isma-ui-rs](https://github.com/SmallBossGames/isma-ui-rs) —
a git submodule at `rust/isma-ui` in the main ISMA repo, deliberately kept
out of the root Gradle build. Contributor guidelines live in
[`AGENTS.md`](../AGENTS.md); feature status against the reference apps is
tracked in [parity-checklist.md](parity-checklist.md). The documents under
[javafx-reference/](javafx-reference/README.md) describe the previous JavaFX
implementation and are kept as the historical behavioral/UX parity spec for
this port.

## Docs index

| Document | Content |
| --- | --- |
| [parity-checklist.md](parity-checklist.md) | Feature-by-feature status vs. the JavaFX/Avalonia reference apps, with recorded deviations |
| [javafx-reference/](javafx-reference/README.md) | Historical spec of the replaced JavaFX UI: architecture, domain layer, external services, UI components, build & deployment, UX reference, blueprint editor, use cases |

## Module Structure

```
rust/isma-ui/
├── Cargo.toml                  workspace: crates/domain + crates/app
├── isma.toml                   base tool-path config (committed, empty values)
├── crates/
│   ├── domain/                 isma-domain — pure core, zero UI dependencies
│   │   ├── external/           tool-process layer (Rust port of Kotlin external-services)
│   │   │   ├── backends.rs         declarative BackendSpec/BackendRegistry ([[backend]] config entries)
│   │   │   ├── launcher.rs         CliLauncher: tool path resolution + launch
│   │   │   ├── compiler.rs         LismaCompilerCli (compile/--validate via stdin)
│   │   │   ├── runner.rs           SimulationRunnerCli (run + --list-methods)
│   │   │   ├── lsp.rs              LSP client
│   │   │   ├── lsp_manager.rs      LSP process manager
│   │   │   ├── lsp_transport.rs    LSP stdio transport (JSON-RPC 2.0)
│   │   │   ├── active.rs           ActiveSimulation: binary result stream → result file, TIME progress
│   │   │   ├── facade.rs           SimulationServerFacade (compile/validate/run/monitor/cancel/download)
│   │   │   ├── dtos.rs             CompileResult, ValidationResult, RunSimulationParams, CachedSimulationResult, CompilationOutcome
│   │   │   └── errors.rs           ToolError = Io(io::Error) | Cli(CliToolError)
│   │   ├── project.rs          project model I/O (.im2 text, .iscm2 blueprints)
│   │   ├── models.rs           domain models
│   │   ├── blueprint.rs        statechart blueprint model (JSON canvas entities)
│   │   ├── preferences.rs      user preferences (~/.config/isma-ui-rs/preferences.json)
│   │   ├── simulation_parameters.rs
│   │   ├── exchange.rs         ISMA binary exchange format
│   │   ├── lisma_text.rs
│   │   └── test_support.rs     test-only helpers (temp dirs, fake CLIs)
│   └── app/                    isma-app — gpui-kit UI, binary `isma-ui`
│       ├── main.rs / lib.rs    entry point, run(), session restore
│       ├── shell.rs            main window + all commands; run worker threads
│       ├── state.rs            AppState
│       ├── actions.rs          action/command definitions
│       ├── editor.rs           text editor (LSP highlighting)
│       ├── blueprint_canvas.rs blueprint canvas
│       ├── settings_panel.rs   settings sections + backend select
│       ├── variables_dialog.rs error_dialog.rs
│       ├── config.rs           config layers + env overrides, --check-config
│       └── test_support.rs     shared UI test fixtures
└── docs/
    ├── README.md               this document
    ├── parity-checklist.md     feature status vs. the reference apps
    └── javafx-reference/       historical JavaFX behavioral/UX spec
```

All CLI process details live in `crates/domain/src/external/` — the business
logic never spawns processes; the domain crate is pure models + DTOs.

## Architecture & Data Flow

```mermaid
flowchart LR
    subgraph app["📦 crates/app — isma-app (binary isma-ui)"]
        Shell["ShellView / AppState"]
    end
    subgraph domain["📦 crates/domain — isma-domain"]
        Facade["SimulationServerFacade<br/>external/facade.rs"]
        Launcher["CliLauncher<br/>external/launcher.rs"]
        Models["project / blueprint /<br/>preferences / models"]
    end
    CC["lisma-compiler-cli"]
    RUN["simulation-runner-cli"]
    LSP["isma-lsp"]
    GRIN["grin"]

    Shell --> Facade
    Shell --> Models
    Facade --> Launcher
    Launcher -->|"LISMA source on stdin"| CC
    Launcher -->|".class + simulation parameters"| RUN
    Shell <-->|"LSP over stdio"| LSP
    Shell -->|"launch process"| GRIN

    classDef ui fill:#f3e5f5,stroke:#7b1fa2,stroke-width:2px
    classDef domain fill:#fff3e0,stroke:#f57c00,stroke-width:2px
    classDef external fill:#e8f5e9,stroke:#388e3c,stroke-width:2px
    class Shell ui
    class Facade,Launcher,Models domain
    class CC,RUN,LSP,GRIN external
```

Verify/Run flow (`crates/app/src/shell.rs`): the shell spawns a `std::thread`
with an `mpsc` channel; the worker calls `SimulationServerFacade`
(compile → run → monitor → download); a detached `cx.spawn` polls `try_recv`
every `RUN_POLL_INTERVAL` (16 ms) and applies events via `dispatch_run_event`
→ mutates `AppState` → `cx.notify()`.

```mermaid
sequenceDiagram
    participant UI as ShellView (app)
    participant F as SimulationServerFacade
    participant C as lisma-compiler-cli
    participant R as simulation-runner-cli

    UI->>F: compile_model(source, &BackendSpec)
    F->>C: LISMA source on stdin (+ the spec's compiler args)
    C-->>F: artifact bytes, or row:col:message diagnostics
    UI->>F: run_simulation(params)
    F->>R: artifact path + simulation parameters
    R-->>F: binary result stream on stdout
    Note over UI: worker thread → mpsc → 16 ms poll →<br/>dispatch_run_event → AppState → cx.notify()
```

The facade is built with `SimulationServerFacade::from_registry(&BackendRegistry, resolve)`;
model IDs are local artifact paths under the work dir; validation and the
integration-method listing run on the default backend.

## Tool Resolution

The UI resolves each external tool through config layers; the environment
source sits on top, so every key also has an `ISMA_`-prefixed variable that
wins over every file (generic `tool_env_var(key)`: `ISMA_` + the key
uppercased).

| Config key | Env var | Tool |
| --- | --- | --- |
| `compiler` | `ISMA_COMPILER` | `lisma-compiler-cli` |
| `runner` | `ISMA_RUNNER` | `simulation-runner-cli` |
| `runner_native` | `ISMA_RUNNER_NATIVE` | `simulation-runner-native` (the `native` backend's runner; optional) |
| `grin` | `ISMA_GRIN` | GrIn executable (built from `rust/grin` in the main repo) |
| `lsp` | `ISMA_LSP` | `isma-lsp` language server |

Layers, last winning: `./isma.toml` (committed base, empty values) and
`./isma.local.toml` (gitignored machine paths), each also looked up in the
user config dir (`$XDG_CONFIG_HOME/isma-ui-rs`), then `--config PATH`;
finally the `config` crate's environment source, so every key also has an
`ISMA_`-prefixed variable that wins over every file.

Backends are declarative: the UI core knows no concrete backend and
ships no declarations — only `BackendSpec`s merged from config.
`[[backend]]` TOML entries merge across layers by id (replace or append),
and the default backend is the first declaration. A `BackendSpec` names its
`id`, `display_name`, `compiler_tool`, extra `compiler_args`,
`artifact_extension`, `runner_tool`, and whether to opt in to the health
check with `check` (bool, default false). The bundle build writes
the `jvm` chain (explicit `--target jvm`) and the native chain
(`--target native`) to `build/bundle/isma.toml` — the base config
layer, since the launcher runs from the bundle directory; a bare dev
checkout needs its own declarations, or nothing can run.
A declaration names its compiler tool (plus extra compiler arguments) and
its runner tool as ordinary tool keys — resolved like every key, the
`ISMA_`-prefixed env winning (`compiler_mylang` → `ISMA_COMPILER_MYLING`).
A declaration can opt in to the pre-flight health check with `check = true`
(the bundle's `native` entry carries it): `--check-config` then runs that
backend's compiler tool with `--check` prepended to its compiler args, and
the compiler CLI self-reports its toolchain health — it compiles its
embedded probe model, verifies the artifact kind by magic bytes, and for
native loads the artifact and checks `isma_abi_version() == 1`; the UI holds
no backend-specific check knowledge and no probe of its own.
The `simulation_backend` config value (and the
stored preference) selects the active backend by id; an unknown id warns and
falls back to the first declaration. The settings panel
lists the registry's backends by label (`selected_backend() ->
Option<BackendSpec>`).

Pre-flight check — prints each resolved path, runs the health check of
every backend declaring `check = true`, and exits 1 if anything is missing:

```bash
cargo run -- --check-config
```

Tools missing from both the environment and the config degrade gracefully:
the editor keeps local highlighting, Show asks for the GrIn path, etc.
Preferences live in `~/.config/isma-ui-rs/preferences.json` (XDG) and drive
session restore.

## Project Files

| Extension | Meaning |
| --- | --- |
| `.im2` | text LISMA project (opened in the text editor, shared LSP if configured) |
| `.iscm2` | statechart blueprint (JSON canvas entities, opened in the blueprint canvas) |
| `.im` | rejected on open (legacy 2016 format) |

## Build & Run

Requires Rust ≥ 1.85 (edition 2024).

```bash
cargo build --release        # → target/release/isma-ui
cargo test --workspace       # 51 domain unit tests + 51 app tests (headless; no real tool binaries needed)
cargo run -- --check-config  # tool-path pre-flight + backend health checks
```

The bundle scripts ([`.ci-cd/build-bundle.sh`](../../../.ci-cd/build-bundle.sh)
/ `.ci-cd/build-bundle.ps1`, main repo) build the UI with
`cargo build --release` and copy the binary to
`build/bundle/isma-ui-app/bin/isma-ui`; the generated `run-ui.sh` /
`run-ui.bat` wire the tool paths via the env vars above and run from the
bundle directory, so the generated `build/bundle/isma.toml` (the backend
declarations) resolves first as the base config layer.

## Error Handling

| Failure | Type | Behavior |
| --- | --- | --- |
| CLI tool exits outside its documented contract, or fails to launch | `CliToolError` (`tool_name`, `exit_code`, `stderr`) | surfaced as `ToolError::Cli` |
| IO failure in the tool-process layer | `io::Error` | wrapped as `ToolError::Io` |
| Compiler diagnostics | `CompilationOutcome::Failed(errors)` | in-contract failure: `CompilationError { row, column, message }`, row/col `-1` = no source position |
| Tool path unresolved | — | graceful degradation (local highlighting, GrIn path prompt) |

## JavaFX Reference Documentation (historical)

The documents under [javafx-reference/](javafx-reference/README.md) describe
the JavaFX implementation (`isma-ui-javafx`) that this port targeted for
parity; [parity-checklist.md](parity-checklist.md)
records per-feature status and deviations. They remain the authoritative
behavioral/UX spec of the original UI — they are historical reference
material, not a description of the current Rust architecture.

| Document | Description |
| --- | --- |
| [Architecture](javafx-reference/01-architecture.md) | Design principles, module structure, dependency graph, startup flow |
| [Domain Layer](javafx-reference/02-domain-layer.md) | Domain models, interfaces, result streaming |
| [External Services](javafx-reference/03-external-services.md) | CLI process layer, compiler/runner adapters, facade, LSP client |
| [UI Components](javafx-reference/ui-components/README.md) | App module structure, DI, services, views, editors |
| [Build & Deployment](javafx-reference/04-build-and-deployment.md) | Gradle config, modules, dependencies, startup |
| [UX Reference](javafx-reference/05-ux-reference.md) | Complete user experience specification: windows, menus, dialogs, transitions, features |
| [Blueprint Editor](javafx-reference/blueprint-editor/README.md) | MVVM architecture, algorithms, UX spec |
| [Use Cases](javafx-reference/use-cases/README.md) | End-to-end user flows |