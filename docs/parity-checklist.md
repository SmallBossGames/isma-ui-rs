# Feature parity checklist

References: `isma-ui-javafx` (Kotlin/JavaFX, HEAD 2026-12-05) and
`isma-ui-avalonia` (.NET/Avalonia, HEAD 2026-11-29). Where the two disagree
the newer JavaFX wins; deviations are listed under "Scope decisions".
The JavaFX behavioral/UX spec these statuses track lives in
[`javafx-reference/`](javafx-reference/README.md) (this directory).

## Scope decisions

- **Parameter model / settings panel**: JavaFX's 2026-12-05 commit dropped
  parallel/server/port, step limit, result-saving and the stability-in-use
  flag as "options that never reach the runner CLI". Rust ports the
  post-drop model (three settings sections). Avalonia still renders them —
  skipped as dead UI.
- **`ResultSimplifier`** (Avalonia `ISMA.Domain/Conversion`): zero callers in
  either app (class + tests + docs only) — skipped.
- **XSHD fallback highlighting** (Avalonia embedded `LISMA.xshd`): JavaFX has
  no fallback; Rust falls back to a built-in Lisma tokenizer while the LSP
  session is down or unconfigured — deviation, recorded.
- **File dialog transport**: the reference apps use native file dialogs; this
  port goes through gpui's Linux portal path (xdg-desktop-portal). On the
  development machine the portal receiver stalls before the `OpenFile` call
  reaches the bus (evidenced by dbus-monitor), so a 12 s watchdog surfaces a
  status message instead of silence; the dialog itself is blocked upstream
  (diagnosed on gpui-pre 0.3.16 / ashpd 0.13.13; the portal path moved to
  gpui 0.3.0 with the gpui-kit 1.0 bump). Deviation, recorded.
- **Antiparallel transitions** (JavaFX `ARROW_LINE_OFFSET`): every line is
  shifted perpendicular to its direction, so a pair like `Up <-> Down`
  draws as two parallel arrows on opposite sides, each separately
  clickable and each keeping its own predicate; labels sit off the line
  using the reference's text offsets.
- **Transition predicate editor** (JavaFX `EditArrowPopOver`): floating
  popover anchored at the arrow midpoint with the reference's 300 px width,
  10 px padding and 5 px corner radius, plus elevation; live two-way binding
  to alias/predicate; closes on Esc, click-away or re-click; the open edge
  is highlighted in the accent colour.
- **State-body editor** (JavaFX `BlueprintEvent.OpenStateEditor` /
  `OpenLoopEditor` → `IsmaBlueprintEditor.openEditorTab`): implemented —
  double-clicking a state or a loop arrowhead opens (or focuses) a closable
  inner editor tab bound to the state/loop body; single-click rename waits
  out the reference's 200 ms `ClickDisambiguator` delay first.
- **Command-line paths**: files passed as arguments open at startup on top
  of the session restore; the reference has no such entry point — extra,
  recorded.
- **Preferences location**: JavaFX writes `preferences.json` in the working
  directory; Avalonia writes `~/.config/isma/preferences.json` (XDG). Rust
  writes `~/.config/isma-ui-rs/preferences.json` (XDG) so session restore
  works from any launch directory and the port never clobbers the reference
  apps' shared `~/.config/isma` file — deviation, recorded.
- **Docs-only features** (dirty tab asterisk, Find/Replace, "Result
  processing" panel, Ctrl+Q): not implemented in either app's code — skipped.
- **GrIn failure is non-fatal** (log only) and **compiler/runner failures
  surface stderr** in both apps — preserved.
- **Simulation backends** (declarative): neither reference has more than one
  backend. This port makes backends fully declarative — the UI core ships no
  declarations; `[[backend]]` config entries merge by id across the layers
  (the first declaration is the default), the settings panel lists the
  registry's backends by label, and `simulation_backend`
  (`ISMA_SIMULATION_BACKEND`) or the stored preference selects one by id.
  The bundle's base `isma.toml` declares the `jvm` (`--target jvm`) and
  `native` (`--target native`, optional `runner_native` tool key
  `ISMA_RUNNER_NATIVE`, `check = true`) pair. Per-backend artifact caching
  (switching recompiles) and the `--check-config` health check (each
  `check = true` backend's compiler `--check` self-report) — extra,
  recorded.
- **Live run observability**: neither reference shows run progress beyond a
  plain bar. This port renders live stats for the in-flight task — model
  time `t current / end`, streamed rows, rows/s throughput and wall elapsed —
  in the status bar and the tasks popover; the task now exists from the Run
  click (the compile phase is observable too, and the elapsed clock covers
  it), and the completed task's statistics block gains a `Rows` line and a
  wall time split into compile and simulation — the time the simulation took
  to complete is explicit (the old single total was captured after the
  monitor returned and always read ~0 ms) — extra, recorded.
- **Full-error dialog**: failed tasks keep the one-line excerpt but gain a
  "Details…" button opening a scrollable dialog with the complete failure
  text (tool, exit code, the runner's stderr — uncropped in both axes) plus
  the run context (backend, method, range, model path) — extra, recorded.

## Domain layer (`crates/domain`) — done, 51 unit tests

| Feature | Reference | Rust |
|---|---|---|
| LISMA text model, code regions, `FragmentNameByLine` | `LismaTextModel` | `lisma_text.rs` |
| Blueprint model + `.iscm2` JSON (camelCase, dangling refs dropped, unknown keys ignored) | `BlueprintModel`, `BlueprintFileSerializer` | `blueprint.rs` |
| Blueprint→LISMA codegen with `CodeRegion` line ranges (target+predicate grouping, loop pseudo-state pairs) | `LismaCodegen` | `blueprint.rs` |
| `*.params.json` (camelCase keys, Kotlin-style doubles, unknown keys ignored) | `SimulationParametersModel` | `simulation_parameters.rs` |
| Preferences model, tolerant load, indented save | `PreferencesProvider` | `preferences.rs` |
| Project extensions (`.im` legacy error, `.im2`, `.iscm2`, unknown → text) | `FileExtensions`, `ProjectFileService` | `project.rs` |
| Error/compile DTOs, `SimulationPoint`, `MetricData`, progress | domain models/dtos | `models.rs`, `external/dtos.rs` |
| Binary result format (ushort column count + UTF-8 names, big-endian rows, TIME tee + cumulative row count) | `ActiveSimulation` | `external/active.rs` |
| Compiler CLI adapter (source on stdin, exit 0/1 contract, `--validate`) | `LismaCompilerCli` | `external/compiler.rs` |
| Runner CLI adapter (exact argument order, `--list-methods`) | `SimulationRunnerCli` | `external/runner.rs` |
| Facade: per-backend artifact caching, run/monitor/download, cancel, shutdown; per-backend dispatch via each spec's `compiler_args` + `runner_tool` | `CliSimulationFacade` | `external/facade.rs` |
| Backend health check: `--check-config` runs each `check = true` backend's compiler tool with `--check` (the backend self-reports its toolchain health; no UI-side probe) | — (no reference) | `crates/app/src/config.rs` |
| Progress coalescing (≥100 ms or ≥0.5 % of span, final time always; each update carries the cumulative row count) | `CliSimulationFacade` | `external/facade.rs` |
| Cancellation: SIGTERM, 2 s grace, SIGKILL | `CliProcess.terminate` | `external/active.rs` |
| LSP client: initialize/initialized, didOpen/didChange versioning, semantic-token decode, idempotent didClose, shutdown/exit, 10 s timeout | `LspClient` | `external/lsp.rs` |
| LSP process transport: `Content-Length` framing, stderr drain, TERM close | `ProcessLspTransport` | `external/lsp_transport.rs` |
| LSP manager: env resolution, idempotent start, missing-script error | `LspProcessManager` | `external/lsp_manager.rs` |
| Tool path env resolution (config keys `compiler`, `runner`, `runner_native`, `grin`, `lsp`, `simulation_backend` with `ISMA_`-prefixed env overrides) + `<tmp>/isma-ui` work dir | `CliLauncher` | `external/launcher.rs` |

## App layer (`crates/app`) — status

✅ done · ⚠ partial (gaps listed) · verification: 51 app tests (38 headless
gpui-kit view/behavior tests + 13 plain, `cargo test -p isma-app`),
`cargo clippy --all-targets` clean, plus launch smoke checks with screenshots
of the text editor and the canvas.

| Feature | Reference | Status |
|---|---|---|
| Window layout: menu + toolbar row; tabs + settings panel row; error list + process bar row | `MainWindow` | ✅ `shell.rs` |
| Menu bar: File (New text, New Statechart, Open, Save, Save as…, Save all, Close, Close all, Exit), Edit (Cut/Copy/Paste), Simulation (Verify, Run, Store Settings, Load Settings) | `IsmaMenuBarView` | ✅ `actions.rs` |
| Toolbar with tooltips (New model, New statechart, Open, Save, Save all, Cut/Copy/Paste, Verify, Store/Load Settings) | `IsmaToolBarView` | ✅ `shell.rs` |
| Key bindings: Ctrl+N, Ctrl+B, Ctrl+O, Ctrl+S, Ctrl+Shift+S, Ctrl+W, Ctrl+X/C/V, Ctrl+F4, Ctrl+F5 | `MainWindow.axaml` | ✅ `actions.rs` |
| Tab pane: per-tab close button; text vs blueprint editors | `EditorTabPaneView` | ✅ `shell.rs` |
| Settings panel: Initials (Start/End/Step), Integration (Method, Accurate+Accuracy, Stable), Event detection (In use, Gamma, Low border) with enable gates; Backend (JVM/Native select — this port's addition) | `SettingsPanelView` (post-restructure) | ✅ `settings_panel.rs` |
| Error list: collapsed by default; Row / Position / Fragment / Message columns | `ErrorListView` | ✅ `shell.rs` |
| Process bar: Run button + Tasks popover (In progress with live run stats and abort; Completed with Show/Export/Remove + details; Failed with error excerpt + "Details…" full-error dialog) | `SimulationProcessBarView`, `TasksPopOverView` | ✅ `shell.rs` + `error_dialog.rs` |
| Text editor: LSP highlighting (version counter + stale-snapshot guard), no word wrap, line numbers | `IsmaTextEditor`, `ServerDrivenHighlightingTransformer` | ✅ `editor.rs` + `state.rs`: lazily started `LspProcessManager` (from config key `lsp`), per-edit background token requests with a version counter, stale responses dropped, server tokens painted over the local tokenizer fallback; best-effort like the reference. Tests: stale guard + span/color mapping |
| Blueprint canvas: modes (idle/add-transition/remove-state/remove-transition), two-click transitions, loops, drag with threshold and ≥0 clamp, inline rename with cascade, arrowhead popover, Main/init protected | `IsmaBlueprintEditor` | ✅ `blueprint_canvas.rs`: mode toolbar (Add state + three toggles with the reference's button labels), two-click transitions and loops, remove-state/remove-transition with reference cascade, inline rename with cascade + uniqueness, alias/predicate popover on arrow click, drag threshold, Main/init protected. Tests: mode flows, cascade, default names |
| Project lifecycle: open/save/save-as/save-all/close/close-all, session restore from preferences, exit capture | `ProjectService` | ✅ `shell.rs`, `state.rs` |
| Simulation service: verify + run flow, diagnostics mapped to error rows with fragment names | `SimulationService` | ✅ `shell.rs` |
| Results: Show → select variables dialog → GrIn launch; Export → CSV | `SimulationResultService`, `SelectVariablesDialogWindow` | ✅ `shell.rs` + `variables_dialog.rs`: kit `AlertDialog` with X-axis select, Y multi-select checkboxes, select/unselect all, OK/Cancel; OK hands the picked columns to GrIn. Test: dialog opens over the window |
| Store/Load settings via `*.params.json` file pickers | `SimulationParametersService` | ✅ `shell.rs` |
| Window geometry restore on open / save on close | `WindowViewModel` | ✅ `lib.rs`, `shell.rs` (saved on exit and on window close) |
| GrIn launcher: env resolution; unresolved path skips launch with a log | `GrinProcessLauncher` | ✅ `shell.rs` + `external/launcher.rs` |

App-layer verification follows the gpui-kit testing guides: headless view
construction and behavior tests plus a launch smoke check.