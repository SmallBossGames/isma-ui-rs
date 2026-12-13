# isma-ui-rs

Rust port of the ISMA desktop UI (`isma-ui-javafx` / `isma-ui-avalonia`), built
on [GPUI](https://gpui.dev) and [gpui-kit](https://crates.io/crates/gpui-kit).

## Layout

- `crates/domain` — tool-process layer (compiler CLI, simulation runner, LSP,
  GrIn), project model I/O, preferences, simulation state. 33 unit tests.
- `crates/app` — windows, menus, tabs, text editor, blueprint canvas,
  simulation process bar, settings panel. 19 headless view/behavior tests.
- `docs/parity-checklist.md` — feature-by-feature status against the
  reference apps, with recorded deviations.

## Build and run

```sh
cargo build --release
cargo test --workspace
```

Tool binaries are resolved from the environment, exactly like the reference
apps (the isma bundle's `run-ui.sh` sets all four):

| Variable | Tool |
|---|---|
| `ISMA_COMPILER_CLI` | `lisma-compiler-cli` |
| `ISMA_RUNNER_CLI` | `simulation-runner-cli` |
| `ISMA_GRIN_SCRIPT` | GrIn executable (built from `grin-rs`) |
| `ISMA_LSP_SCRIPT` | ISMA language server |

Missing variables degrade gracefully: editor keeps local highlighting, Show
asks for the GrIn path, etc. Preferences live in
`~/.config/isma-ui-rs/preferences.json` (XDG) and drive session restore.