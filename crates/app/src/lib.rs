//! ISMA UI — Rust rewrite of the ISMA desktop application (references:
//! `isma-ui-javafx`, `isma-ui-avalonia`) built with GPUI and gpui-kit.

mod actions;
mod blueprint_canvas;
mod config;
mod error_dialog;
mod highlighter;
mod problems_panel;
mod settings_panel;
mod shell;
mod state;
#[cfg(test)]
mod test_support;
mod variables_dialog;

use std::{borrow::Cow, time::Duration};

use gpui_kit::{
    App, AppContext, Bounds, Pixels, Result, SharedString, Size, TitlebarOptions, WindowBounds,
    WindowOptions, px, size,
};
use isma_domain::{external::facade::SimulationServerFacade, preferences::Preferences};
use shell::ShellView;

/// Fallback window geometry; stored window preferences (bounds, maximized)
/// take precedence when present.
const WINDOW_SIZE: Size<Pixels> = size(px(1280.0), px(800.0));
const WINDOW_MIN_SIZE: Size<Pixels> = size(px(960.0), px(600.0));

/// Work-dir entries older than this are pruned at startup: the work dir is
/// a per-run cache, and entries from earlier sessions are unreachable from
/// the UI yet used to fill tmpfs /tmp until runs started failing mid-stream.
const WORK_DIR_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// Starts the ISMA UI application: initializes gpui-kit, registers commands,
/// opens the main window and runs the event loop until it closes.
pub fn run() {
    let cli = config::CliArgs::parse();
    let local = config::LocalConfig::load(cli.config.as_deref());
    if cli.check_config {
        std::process::exit(config::print_report(&local));
    }
    isma_domain::external::launcher::prune_work_dir(WORK_DIR_RETENTION);
    gpui_kit::application()
        .with_assets(AppAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            // Dialogs and other compound components need the component root
            // state installed on every window.
            gpui_kit::component::init(cx);
            // Bindings first: `set_menus` bakes shortcuts into the menu items.
            actions::bind(cx);
            actions::set_menus(cx);
            let methods = load_methods(&local);
            let preferences = Preferences::load(&config::preferences_path());
            let session: Vec<std::path::PathBuf> = preferences
                .default_files_preferences_model
                .last_opened_project_path
                .iter()
                .map(std::path::PathBuf::from)
                .collect();
            // The effective simulation backend: an explicit config/env id
            // wins (the "env always wins" contract), else the settings
            // panel's stored choice, else the first declaration. An id no
            // declaration carries warns and falls back; no declarations at
            // all yields `None` (runs report the missing backend).
            let registry = local.backends();
            let configured = local
                .simulation_backend()
                .or_else(|| preferences.simulation_backend.clone());
            let backend = match configured {
                Some(id) => match registry.get(&id) {
                    Some(spec) => Some(spec.clone()),
                    None => {
                        eprintln!(
                            "ignoring unknown simulation_backend '{id}'; using the first declaration"
                        );
                        registry.default_spec().cloned()
                    }
                },
                None => registry.default_spec().cloned(),
            };
            // Files passed on the command line open on top of the session
            // restore, like an editor invoked with paths. `CliArgs::parse`
            // owns the flag-vs-file rule: a `--`-prefixed argument is a flag.
            let cli_files = cli.files;
            let opening = gpui_kit::open_window(window_options(cx, &preferences), cx, {
                move |window, cx| {
                    let shell = cx.new(move |cx| {
                        ShellView::new(methods.clone(), local.clone(), backend, window, cx)
                    });
                    shell.update(cx, |shell, cx| {
                        shell.restore_session(&session, cx);
                        if !cli_files.is_empty() {
                            shell.ingest_paths(&cli_files, cx);
                        }
                    });
                    shell
                }
            });
            opening.detach();
        });
}

/// `with_assets` replaces the asset source instead of appending, so the
/// extra icons and the default component bundle have to be one source: the
/// lucide sources below fill the gaps in the default embedded bundle
/// (106 icons), everything else falls through to `gpui_kit::assets::Assets`.
struct AppAssets;

const EXTRA_ICONS: &[(&str, &[u8])] = &[
    (
        "icons/bookmark.svg",
        include_bytes!("../assets/icons/bookmark.svg"),
    ),
    (
        "icons/circle-plus.svg",
        include_bytes!("../assets/icons/circle-plus.svg"),
    ),
    (
        "icons/clipboard.svg",
        include_bytes!("../assets/icons/clipboard.svg"),
    ),
    (
        "icons/files.svg",
        include_bytes!("../assets/icons/files.svg"),
    ),
    ("icons/save.svg", include_bytes!("../assets/icons/save.svg")),
    (
        "icons/scissors.svg",
        include_bytes!("../assets/icons/scissors.svg"),
    ),
    (
        "icons/square-plus.svg",
        include_bytes!("../assets/icons/square-plus.svg"),
    ),
    ("icons/x.svg", include_bytes!("../assets/icons/x.svg")),
];

impl gpui_kit::AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = EXTRA_ICONS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        gpui_kit::AssetSource::load(&gpui_kit::assets::Assets, path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::AssetSource::list(&gpui_kit::assets::Assets, path)
    }
}

fn window_options(cx: &App, preferences: &Preferences) -> WindowOptions {
    let stored = &preferences.window_preferences;
    let origin_bounds = if stored.width > 0.0 && stored.height > 0.0 {
        Bounds::new(
            gpui_kit::Point::new(px(stored.x.max(0.0) as f32), px(stored.y.max(0.0) as f32)),
            size(px(stored.width as f32), px(stored.height as f32)),
        )
    } else {
        Bounds::centered(None, WINDOW_SIZE, cx)
    };
    let window_bounds = if stored.is_maximized {
        WindowBounds::Maximized(origin_bounds)
    } else {
        WindowBounds::Windowed(origin_bounds)
    };
    WindowOptions {
        window_bounds: Some(window_bounds),
        window_min_size: Some(WINDOW_MIN_SIZE),
        titlebar: Some(TitlebarOptions {
            title: Some(SharedString::from("ISMA")),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// The integration methods bundled with the default backend's runner; empty
/// when its tools are not configured, in which case commands surface the
/// missing configuration. All registered runners share the method set by
/// contract.
fn load_methods(local: &config::LocalConfig) -> Vec<String> {
    let registry = local.backends();
    SimulationServerFacade::from_registry(&registry, |key| local.tool(key).ok())
        .get_simulation_methods()
        .unwrap_or_default()
}
