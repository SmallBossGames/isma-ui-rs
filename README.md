# isma-ui-rs

Rust port of the ISMA desktop UI (`isma-ui-javafx` / `isma-ui-avalonia`), built
on [GPUI](https://gpui.dev) and [gpui-kit](https://crates.io/crates/gpui-kit).

## Layout

- `crates/domain` — tool-process layer (compiler CLI, simulation runner,
  LSP), declarative backends, project model I/O, preferences, simulation
  state. 51 unit tests.
- `crates/app` — windows, menus, tabs, text editor, blueprint canvas,
  simulation process bar, settings panel. 51 tests (38 headless gpui-kit
  view/behavior tests + 13 plain).
- `docs/README.md` — documentation hub: architecture, tool resolution,
  backends, build, error handling.
- `docs/parity-checklist.md` — feature-by-feature status against the
  reference apps, with recorded deviations.
- `docs/javafx-reference/` — historical behavioral/UX spec of the replaced
  JavaFX UI.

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
| `ISMA_RUNNER_NATIVE` | `runner_native` | `simulation-runner-native` (optional — the `native` backend's runner) |
| `ISMA_GRIN` | `grin` | GrIn executable (built from `rust/grin` in the main repo) |
| `ISMA_LSP` | `lsp` | ISMA language server |

Backends are declarative: the UI core ships no declarations. `[[backend]]`
TOML entries merge by id across the config layers (the first declaration is
the default); the bundle build writes the `jvm` + `native` pair to
`build/bundle/isma.toml`. See [docs/README.md](docs/README.md#tool-resolution)
for the full resolution and health-check rules.

Layers, last winning: `./isma.toml` (committed base, empty values) and
`./isma.local.toml` (gitignored machine paths), each also looked up in
`<config dir>/isma-ui-rs/`, then `--config PATH`; finally the `config`
crate's environment source, so every key also has an `ISMA_`-prefixed
variable that wins over every file. For an e2e pre-flight check:

```sh
cargo run -- --check-config   # prints each resolved path + runs each `check = true`
                              # backend's compiler `--check`; exits 1 if anything is missing
```

Tools missing from both the environment and the config degrade gracefully:
editor keeps local highlighting, Show asks for the GrIn path, etc. Preferences live in
`~/.config/isma-ui-rs/preferences.json` (XDG) and drive session restore.