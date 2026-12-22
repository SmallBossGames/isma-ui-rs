# Repository Guidelines

## Project Overview

Rust port of the ISMA desktop UI, built on GPUI + gpui-kit. Reference apps:
`isma-ui-javafx` (Kotlin) and `isma-ui-avalonia` (.NET); where they disagree
the newer JavaFX wins. Features: open/edit projects (text LISMA and `.iscm2`
statechart blueprints), compile and simulate via external CLI tools, GrIn
result charts, LSP semantic highlighting. Feature parity and recorded
deviations live in `docs/parity-checklist.md` — update it when behavior
changes.

## Architecture & Data Flow

Two-crate workspace: `crates/domain` (`isma-domain`, pure core, zero UI deps)
and `crates/app` (`isma-app`, UI, binary `isma-ui`).

- **Open**: `ShellView::open` → xdg-portal file dialog → `ingest_paths` →
  `detect_kind` (exact extensions `im`/`im2`/`iscm2`; `.im` rejected) →
  `.iscm2` → `BlueprintModel::from_json` → canvas entity; `.im2`/other →
  text editor entity (+ shared LSP if configured).
- **Verify/Run**: `shell.rs` spawns `std::thread` + `std::sync::mpsc`; the
  worker calls `SimulationServerFacade` (compile → run → monitor → download);
  a detached `cx.spawn` polls `try_recv` every `RUN_POLL_INTERVAL` (16 ms) and
  applies events via `dispatch_run_event` → mutates `AppState` → `cx.notify()`.
  Backends are declarative: `[[backend]]` config entries merge by id across
  the layers (the first declaration is the default; the UI ships none — the
  bundle's base `isma.toml` declares `jvm` + `native`). The settings panel's
  Backend select lists the registry's backends; the `simulation_backend` key
  (`ISMA_SIMULATION_BACKEND`) or the stored preference selects one by id.
  The facade compiles with each spec's `compiler_args` and launches its
  `runner_tool`; artifacts are cached per backend (switching recompiles).
- **External tools** (`lisma-compiler-cli`, `simulation-runner-cli`,
  `simulation-runner-native`, GrIn, LSP server) run as `std::process::Command`
  children via `CliLauncher`. No tokio/async anywhere; async UI work is
  gpui's own `cx.spawn`.
- **State**: `ShellView` owns `Entity<AppState>`; mutate via
  `state.update(cx, …)` then `cx.notify()`. `Project.body` slots are only as
  fresh as the last `sync_editors` — sync before save.

## Key Directories

- `crates/domain/src/` — core models & I/O: `project.rs`, `models.rs`,
  `exchange.rs` (binary result reader), `blueprint.rs`, `lisma_text.rs`,
  `simulation_parameters.rs`, `preferences.rs`, `test_support.rs`.
- `crates/domain/src/external/` — `backends.rs` (declarative
  `BackendSpec`/`BackendRegistry`), `facade.rs` (simulation server facade),
  `compiler.rs`/`runner.rs`/`active.rs`/`launcher.rs` (CLI adapters),
  `lsp.rs`/`lsp_manager.rs`/`lsp_transport.rs`, `dtos.rs`,
  `errors.rs`.
- `crates/app/src/` — `main.rs`/`lib.rs` (entry), `shell.rs` (main window +
  all commands), `state.rs`, `actions.rs`, `editor.rs`, `blueprint_canvas.rs`,
  `settings_panel.rs`, `variables_dialog.rs`, `error_dialog.rs`, `config.rs`,
  `test_support.rs`; icons live in `crates/app/assets/icons/`.
- `docs/` — `README.md` (docs hub: architecture, tool resolution, backends,
  build, error handling), `parity-checklist.md` (parity status + deviation
  log), `javafx-reference/` (historical JavaFX behavioral/UX spec).

## Development Commands

```sh
cargo build --release
cargo test --workspace                 # everything; no real tool binaries needed
cargo test -p isma-domain              # domain unit tests
cargo test -p isma-app                 # headless UI tests
cargo clippy --workspace --all-targets # keep at 0 warnings (no CI enforces it)
cargo fmt --all                        # default style, no rustfmt.toml
cargo run -- --check-config            # print resolved tool paths + each `check = true`
                                      # backend's compiler `--check` health check; exit 1 if any missing
cargo run                              # launch the app (binary: isma-ui)
```

No CI, scripts, Makefile, or rust-toolchain file exists. Edition 2024 — use a
recent stable toolchain.

## Code Conventions & Common Patterns

### Error handling
- **No thiserror** (despite being in the lockfile transitively). Hand-written
  enums implementing `Display` + `Error` (+ `source`, + `From`).
- CLI layer has one type: `ToolError::{Io, Cli}`; `CliToolError` carries
  tool name, exit code, stderr. LSP layer is best-effort: plain `io::Result`
  + `LspError`.
- Tool exit-code contract: compiler/runner **exit 1 = diagnostics = an `Ok`
  outcome**; any other non-zero exit is a `CliToolError`.
- UI: errors become user-facing strings in `AppState.status_text` / the error
  list. `write_project` and `Preferences::save` intentionally swallow errors
  (documented in code — keep it that way).
- Config problems warn-and-degrade (`eprintln!`, `ToolConfigError`), never
  panic. Panics only for internal invariants.

### Async & process handling
- **Never block the UI thread.** Blocking CLI work runs on
  `std::thread::spawn` with mpsc events back to the gpui poll loop;
  `facade.monitor_simulation` is blocking by design ("caller owns the thread").
- Always drain child stdout/stderr on threads; **never give GrIn a
  piped-but-unread stdout** (stalls the child).
- gpui cancels a Task the moment it is dropped — detach futures that must
  outlive a frame (`editor.rs` documents the pattern).
- Process cancel = SIGTERM → 2 s grace → kill (`launcher.rs::terminate_child`);
  `spawn_with_retry` handles ETXTBSY.

### gpui-entity pitfalls
- **Entity lease re-entrance panics**: observer/update callbacks run with the
  entity already leased — work on the view you're handed instead of leasing
  the same entity again (`blueprint_canvas.rs`, `settings_panel.rs`).
- `actions::bind()` must run **before** `actions::set_menus()` (`lib.rs`).
- One action per logical command; menu, toolbar, and keybinding all dispatch
  the same action. Bindings use a global `App::on_action` listener because it
  outlives frames.
- LSP token replies are version-guarded — drop stale ones.
- Blueprint canvas drag positions snap to whole pixels; fractional positions
  invalidate the layout cache.

### Data-compatibility invariants
- `simulation_parameters.rs` must stay wire-compatible with the JavaFX model:
  camelCase serde, unknown keys ignored, `Default` = reference startup values;
  Store/Load Settings serialize exactly this type.
- Exchange binary format: big-endian, column 0 = TIME, whole-row reads;
  a truncated partial row ends the stream (EOF parity); result file deleted on
  any failure.
- Progress coalescing in `monitor_simulation`: ≥100 ms or ≥0.5 % of span,
  final time always reported — don't remove the final-report block.
- LSP `initialized`/`shutdown`/`exit` must carry `{}` params (reference
  server throws on null); multi-line semantic tokens reset the delta start.

### Naming & documentation
- One concept per file; every module starts with a `//!` doc naming its
  Kotlin/C# reference origin ("Kotlin `cli/CliLauncher.kt`") — keep these.
- Comments explain *why* and cite parity ("mirrors the reference", "as the
  reference's `decodeToString()`").
- Constants SCREAMING_SNAKE; tool names as `const TOOL_NAME`.
- Config precedence, later wins: `./isma.toml` → `./isma.local.toml` →
  user-dir equivalents → `--config PATH` → env `ISMA_*` (always wins).
  Blank string = unset.

## Important Files

- `crates/app/src/lib.rs` — `run()`: CLI parse, config load, work-dir prune
  (24 h retention), gpui-kit init, action binding, session restore.
- `crates/app/src/shell.rs` — main window, all command methods,
  `run_thread`/`dispatch_run_event`.
- `crates/app/src/config.rs` — config layers, `CliArgs`, `--check-config`
  report.
- `crates/domain/src/external/facade.rs` — compile/run/monitor/cache facade.
- `crates/domain/src/external/launcher.rs` — `CliLauncher`, work dir
  (`<tmp>/isma-ui`), spawn/terminate helpers.
- `crates/domain/src/test_support.rs` — test-only helpers: `temp_dir(tag)`,
  `write_script(tag, name, body)` (executable fake bash CLIs).
- `crates/app/src/test_support.rs` — shared UI test fixtures.
- `isma.toml` — committed base (empty values; doubles as schema/example).
  `isma.local.toml` — gitignored machine paths; do not commit.
- `docs/parity-checklist.md` — deviation log; "## Scope decisions" entries
  are labeled `deviation, recorded` / `skipped` / `extra, recorded`.

## Runtime/Tooling Preferences

- Cargo only; gpui-kit 1.0 from workspace deps. The app's dev-dependency
  enables gpui-kit's `test-support` feature — required for headless tests.
- External tool binaries resolve per tool (config keys `compiler`, `runner`,
  `runner_native`, `grin`, `lsp`; env `ISMA_COMPILER`, `ISMA_RUNNER`,
  `ISMA_RUNNER_NATIVE`, `ISMA_GRIN`, `ISMA_LSP`). Missing tools degrade
  gracefully: editor keeps local highlighting, Show asks for the GrIn path,
  a native run without `runner_native` surfaces the config error. The
  `simulation_backend` key (env `ISMA_SIMULATION_BACKEND`) or the stored
  preference picks the active backend by id (an unknown id warns and falls
  back to the first declaration); backends themselves are `[[backend]]`
  config declarations — the UI core ships none.
- Preferences at `~/.config/isma-ui-rs/preferences.json` (XDG) drive session
  restore; user config dir is deliberately separate from the Avalonia app's.
- Git: branch `master`; commit subjects are single-line, capitalized,
  imperative or past tense, no conventional-commit prefixes.

## Testing & QA

- All tests are inline `#[cfg(test)] mod tests`; there are no `tests/`
  directories. 51 domain unit tests; 51 app tests (38 `#[gpui_kit::test]`
  headless + 13 plain).
- No test needs real tool binaries: external CLIs are faked with bash scripts
  via `test_support::write_script`; the LSP client uses an in-process
  `FakeTransport`. No xvfb/display needed.
- Headless UI pattern: `#[gpui_kit::test] fn name(cx: &mut TestAppContext)` →
  init gpui-kit + `actions::bind` + `actions::set_menus` → `add_window_view` →
  `context.draw(...)` for render smoke; behavior via `update`/`read_with`,
  `TestEventExt`/`TestWindowExt` for simulated input.
- E2E pre-flight with real tools: `cargo run -- --check-config`.
- Before finishing: `cargo test --workspace`, `cargo clippy --workspace
  --all-targets` (0 warnings), `cargo fmt --all -- --check`; update
  `docs/parity-checklist.md` if user-visible behavior changed.