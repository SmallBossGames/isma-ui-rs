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

Tool binaries resolve per tool through the `config` crate's layers, the Rust
counterpart of the Avalonia reference's `appsettings.json` +
`appsettings.Local.json` pair, with the environment on top:

| Variable | Config key | Tool |
|---|---|---|
| `ISMA_COMPILER` | `compiler` | `lisma-compiler-cli` |
| `ISMA_RUNNER` | `runner` | `simulation-runner-cli` |
| `ISMA_GRIN` | `grin` | GrIn executable (built from `grin-rs`) |
| `ISMA_LSP` | `lsp` | ISMA language server |

Layers, last winning: `./isma.toml` (committed base, empty values) and
`./isma.local.toml` (gitignored machine paths), each also looked up in
`<config dir>/isma-ui-rs/`, then `--config PATH`; finally the `config`
crate's environment source, so every key also has an `ISMA_`-prefixed
variable that wins over every file. For an e2e pre-flight check:

```sh
cargo run -- --check-config   # prints each resolved path; exits 1 if missing
```

Tools missing from both the environment and the config degrade gracefully:
editor keeps local highlighting, Show asks for the GrIn path, etc. Preferences live in
`~/.config/isma-ui-rs/preferences.json` (XDG) and drive session restore.