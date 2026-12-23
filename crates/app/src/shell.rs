//! The main window shell: menu bar, toolbar, editor tabs with the settings
//! panel beside them, the problems panel and the simulation process bar.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Editor, InputState},
    label::Label,
    menu::AppMenuBar,
    popover::Popover,
    progress::Progress,
    scroll::ScrollableElement,
    separator::Separator,
    spinner::Spinner,
    status_bar::StatusBar,
    tab::{Tab, TabBar},
    theme::ColorTokens,
    toolbar::Toolbar,
    v_flex,
};
use gpui_kit::{
    App, AsyncApp, Bounds, ClickEvent, Context, Entity, FontWeight, IntoElement, Pixels,
    WeakEntity, Window,
    base::input::{Position, RopeExt},
    div,
    prelude::*,
    px, relative,
};
use isma_domain::{
    blueprint::{BlueprintModel, to_lisma_text},
    external::{
        backends::BackendSpec,
        dtos::{CompilationError, RunSimulationParams},
        facade::SimulationServerFacade,
    },
    lisma_text::LismaTextModel,
    models::ErrorInfo,
    preferences::Preferences,
    project::detect_kind,
    simulation_parameters::SimulationParameters,
};

use crate::{
    actions::*,
    highlighter::set_highlight_theme,
    problems_panel::{self, ProblemRow, problem_matches},
    settings_panel::SettingsPanel,
    state::{AppState, LiveStats, Project, Task, TaskStatus},
};

/// Events from the background simulation thread into the UI task.
enum RunEvent {
    /// Compile diagnostics plus the exact source text they describe: the
    /// problems panel stores both on the project so the rows can be
    /// matched against the buffer and flagged stale after an edit.
    CompileErrors(Vec<ErrorInfo>, String),
    Failed(String),
    Started {
        simulation_id: u64,
        /// Run context snapshot (backend, method, range, model path) shown
        /// in the full-error dialog.
        context: String,
    },
    Progress(RunProgress),
    Finished(Result<(PathBuf, Vec<String>, String), String>),
}

/// A coalesced progress snapshot of a running simulation: the normalized
/// position plus the live stats the status bar and task row display.
struct RunProgress {
    /// Normalized 0..1 position within the time span.
    normalized: f32,
    current_time: f64,
    end_time: f64,
    rows: u64,
}

/// Toolbar commands; the toolbar and the menu dispatch the same actions.
#[derive(Clone, Copy)]
enum Command {
    NewText,
    NewBlueprint,
    Open,
    Save,
    SaveAll,
    Verify,
    StoreSettings,
    LoadSettings,
}

/// How often the run and verify loops poll for background events: 16 ms is
/// one 60 Hz frame, frequent enough to feel live, cheap enough to idle.
const RUN_POLL_INTERVAL: Duration = Duration::from_millis(16);

/// Structural layout: the fixed menu bar height, the settings panel width,
/// and the tasks popover's scrollable ceiling.
const MENU_BAR_HEIGHT: Pixels = px(30.0);
const SETTINGS_PANEL_WIDTH: Pixels = px(260.0);
const TASKS_POPOVER_MAX_HEIGHT: Pixels = px(420.0);

pub struct ShellView {
    state: Entity<AppState>,
    menu_bar: Entity<AppMenuBar>,
    settings: Entity<SettingsPanel>,
    facade: Option<Arc<SimulationServerFacade>>,
    /// Whether the problems panel's list is expanded (the header always
    /// shows).
    problems_open: bool,
    /// The problems panel's filter text; rows match on message, context
    /// and position.
    problems_filter: Entity<InputState>,
    /// Last window geometry seen during render; persisted on exit.
    last_bounds: Option<Bounds<Pixels>>,
    last_maximized: bool,
    /// Machine-local tool paths for the GrIn launch and the simulation facade.
    local_config: crate::config::LocalConfig,
    /// The GrIn chart process, kept so app exit can stop it like the
    /// reference's shutdown hook.
    grin_child: Option<std::process::Child>,
    /// Retains the quit hook that stops GrIn; dropping the subscription
    /// would cancel it.
    _grin_quit_hook: gpui_kit::Subscription,
}

impl ShellView {
    pub fn new(
        methods: Vec<String>,
        local_config: crate::config::LocalConfig,
        backend: Option<BackendSpec>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // The engine editors subscribe to window focus and activation, so
        // they can only be created inside a window; hand the state the
        // handle of the one being opened.
        let window_handle = window.window_handle();
        let state = cx.new(|_| AppState::new(methods, local_config.clone(), Some(window_handle)));
        // The facade exists when a backend is declared and its tools
        // resolve; every backend's tools then resolve lazily through the
        // config layers, and an unconfigured tool degrades to a config
        // error at use. No declaration at all means no facade (runs report
        // the missing backend).
        let registry = local_config.backends();
        let facade = registry.default_spec().and_then(|default| {
            (local_config.tool(&default.compiler_tool).is_ok()
                && local_config.tool(&default.runner_tool).is_ok())
            .then(|| {
                Arc::new(SimulationServerFacade::from_registry(&registry, |key| {
                    local_config.tool(key).ok()
                }))
            })
        });
        let settings = cx.new(|cx| {
            SettingsPanel::new(
                state.clone(),
                backend,
                registry.specs().to_vec(),
                window,
                cx,
            )
        });
        // The reference's shutdown hook stops GrIn when the JVM exits
        // (`GrinProcessLauncher.kt` registers a hook calling `stop()`); the
        // subscription is retained so dropping it cannot cancel the hook.
        let grin_quit_hook = cx.on_app_quit(|this, _| {
            if let Some(mut child) = this.grin_child.take() {
                let _ = child.kill();
            }
            std::future::ready(())
        });
        let shell = Self {
            state,
            menu_bar: AppMenuBar::new(cx),
            settings,
            facade,
            problems_open: false,
            problems_filter: {
                let window_ref = &mut *window;
                cx.new(move |cx| InputState::new(window_ref, cx).placeholder("Filter problems"))
            },
            last_bounds: Some(window.bounds()),
            last_maximized: window.is_maximized(),
            local_config,
            grin_child: None,
            _grin_quit_hook: grin_quit_hook,
        };
        let this = cx.entity();
        bind_action::<NewText>(cx, &this, |this, cx| this.new_text(cx));
        bind_action::<NewBlueprint>(cx, &this, |this, cx| this.new_blueprint(cx));
        bind_action::<Open>(cx, &this, |this, cx| this.open(cx));
        bind_action::<Save>(cx, &this, |this, cx| this.save(cx));
        bind_action::<SaveAs>(cx, &this, |this, cx| this.save_as(cx));
        bind_action::<SaveAll>(cx, &this, |this, cx| this.save_all(cx));
        bind_action::<Close>(cx, &this, |this, cx| this.close(cx));
        bind_action::<CloseAll>(cx, &this, |this, cx| this.close_all(cx));
        bind_action::<Exit>(cx, &this, |this, cx| this.exit(cx));
        bind_action::<Verify>(cx, &this, |this, cx| this.verify(cx));
        bind_action::<StoreSettings>(cx, &this, |this, cx| this.store_settings(cx));
        bind_action::<LoadSettings>(cx, &this, |this, cx| this.load_settings(cx));
        let weak = this.downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            let _ = weak.update(cx, |shell, cx| {
                shell.persist_session(cx);
                shell.state.update(cx, |state, _| state.stop_lsp());
            });
            true
        });
        shell
    }

    // Commands. The menu, the toolbar and the key bindings all dispatch the
    // same actions into these methods.

    fn new_text(&mut self, cx: &mut Context<Self>) {
        self.open_text_project("New model".into(), None, String::new(), cx);
    }

    fn new_blueprint(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.push_blueprint("New statechart".into(), None, BlueprintModel::empty(), cx);
        });
        cx.notify();
    }

    /// Pushes a text project and guarantees a live editor. The engine editor
    /// can only be created inside the window, and a menu click or key
    /// binding dispatches *inside* a window update — where the nested
    /// `window.update` of the creation fails — so when the push-time
    /// creation hits that, the editor is created on the next tick (once the
    /// window update has returned), attached, and the shell redraws.
    fn open_text_project(
        &mut self,
        name: String,
        path: Option<PathBuf>,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let id = self.state.update(cx, |state, cx| {
            state.push_text(name, path.clone(), text.clone(), cx)
        });
        let editorless = self
            .state
            .read(cx)
            .projects
            .iter()
            .any(|project| project.id == id && project.editor.is_none());
        if editorless {
            self.attach_text_editor_later(id, path.as_ref(), &text, cx);
        }
        cx.notify();
    }

    /// The deferred half of [`Self::open_text_project`]: retries the editor
    /// creation once the dispatching window update has returned, then
    /// notifies the shell so the editor appears without waiting for input.
    fn attach_text_editor_later(
        &mut self,
        id: usize,
        path: Option<&PathBuf>,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let state = self.state.clone();
        let text = text.to_string();
        let path = path.cloned();
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let Some((editor, gutter)) = state.update(cx, |state, cx| {
                state.spawn_text_editor(path.as_ref(), &text, cx)
            }) else {
                // No window, or it went away: the tab stays text-only.
                return;
            };
            state.update(cx, |state, _| state.attach_text_editor(id, editor, gutter));
            if let Some(shell) = this.upgrade() {
                let _ = shell.update(cx, |_, cx| cx.notify());
            }
        });
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |shell, cx| {
            let options = gpui_kit::PathPromptOptions {
                multiple: true,
                directories: false,
                files: true,
                prompt: Some("Open statechart or text file".into()),
            };
            let Some(paths) = prompt_paths(&shell, options, cx).await else {
                return;
            };
            let _ = shell.update(cx, |shell, cx| shell.ingest_paths(&paths, cx));
        })
        .detach();
    }

    /// Reopens the projects of the previous session (preferences file).
    pub fn restore_session(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        self.ingest_paths(paths, cx);
    }

    /// Reads each path into a project tab; the shape follows the file kind
    /// (`.iscm2` statecharts, `.im2`/`.txt` text, legacy `.im` rejected).
    pub fn ingest_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        for path in paths {
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| path.to_string_lossy().to_string());
            let path = path.clone();
            match detect_kind(&path) {
                Some(isma_domain::project::ProjectKind::Blueprint) => {
                    match BlueprintModel::from_json(&text) {
                        Ok(model) => {
                            self.state.update(cx, |state, cx| {
                                state.push_blueprint(name, Some(path), model, cx)
                            });
                        }
                        Err(_) => self.open_text_project(name, Some(path), text, cx),
                    }
                }
                Some(isma_domain::project::ProjectKind::Legacy) => {
                    self.state.update(cx, |state, _| {
                        state.status_text = "Legacy .im files are no longer supported.".to_string()
                    });
                }
                _ => self.open_text_project(name, Some(path), text, cx),
            }
        }
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let target = self
            .state
            .read(cx)
            .active()
            .and_then(|project| project.path.clone());
        match target {
            Some(path) => {
                let wrote = self.state.update(cx, |state, cx| {
                    state.sync_editors(cx);
                    let Some(project) = state.active_mut() else {
                        return false;
                    };
                    write_project(project, &path);
                    project.path = Some(path.clone());
                    true
                });
                if wrote {
                    self.set_status(format!("Saved {}", path.display()), cx);
                }
            }
            None => self.save_as(cx),
        }
    }

    fn save_as(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        cx.spawn(async move |shell, cx| {
            let options = gpui_kit::PathPromptOptions {
                multiple: false,
                directories: false,
                files: true,
                prompt: Some("Save statechart as".into()),
            };
            let Some(mut paths) = prompt_paths(&shell, options, cx).await else {
                return;
            };
            let Some(path) = paths.pop() else { return };
            state.update(cx, |state, cx| {
                state.sync_editors(cx);
                if let Some(project) = state.active_mut() {
                    project.path = Some(path.clone());
                    write_project(project, &path);
                    state.status_text = format!("Saved {}", path.display());
                }
            });
            let _ = shell.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn save_all(&mut self, cx: &mut Context<Self>) {
        let saved = self.state.update(cx, |state, cx| {
            state.sync_editors(cx);
            let mut saved = 0;
            for project in state.projects.iter_mut() {
                if let Some(path) = project.path.clone() {
                    write_project(project, &path);
                    saved += 1;
                }
            }
            if saved > 0 {
                state.status_text = format!("Saved {saved} models");
            }
            saved
        });
        if saved > 0 {
            cx.notify();
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.state.read(cx).active {
            self.state.update(cx, |state, _| state.remove(index));
            cx.notify();
        }
    }

    fn close_all(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _| {
            state.projects.clear();
            state.active = None;
        });
        cx.notify();
    }

    fn exit(&mut self, cx: &mut Context<Self>) {
        self.persist_session(cx);
        cx.quit();
    }

    /// Writes session state (open paths, window geometry, the simulation
    /// backend) to preferences. Runs on exit and on window close so the next
    /// launch can restore it.
    fn persist_session(&self, cx: &App) {
        let paths: Vec<String> = self
            .state
            .read(cx)
            .projects
            .iter()
            .filter_map(|project| project.path.clone())
            .map(|path| path.to_string_lossy().to_string())
            .collect();
        let preferences_path = crate::config::preferences_path();
        let mut preferences = Preferences::load(&preferences_path);
        preferences
            .default_files_preferences_model
            .last_opened_project_path = paths;
        preferences.simulation_backend = self
            .settings
            .read(cx)
            .selected_backend(cx)
            .map(|spec| spec.id);
        if let Some(bounds) = self.last_bounds {
            preferences.window_preferences = isma_domain::preferences::WindowPreferences {
                height: f64::from(bounds.size.height),
                width: f64::from(bounds.size.width),
                is_maximized: self.last_maximized,
                x: f64::from(bounds.origin.x),
                y: f64::from(bounds.origin.y),
            };
        }
        let _ = preferences.save(&preferences_path);
    }

    fn verify(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.active_lisma_model(cx) else {
            self.set_status("No model to verify".into(), cx);
            return;
        };
        let Some(facade) = self.facade.clone() else {
            self.set_status(tool_configuration_message().into(), cx);
            return;
        };
        let state = self.state.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let thread_model = model.clone();
        std::thread::spawn(move || {
            let _ = tx.send(facade.validate_model(&thread_model.full_text));
        });
        cx.spawn(async move |shell, cx| {
            let outcome = loop {
                if let Ok(outcome) = rx.try_recv() {
                    break outcome;
                }
                cx.background_executor().timer(RUN_POLL_INTERVAL).await;
            };
            state.update(cx, |state, cx| {
                match outcome {
                    Ok(result) => {
                        let errors: Vec<ErrorInfo> = result
                            .errors
                            .iter()
                            .map(|error| to_error_info(error, &model))
                            .collect();
                        // The diagnostics land on the project whose source was
                        // verified, together with the text they describe.
                        if let Some(project) = state.active_mut() {
                            project.diagnostics = errors;
                            project.diagnostics_source = Some(model.full_text.clone());
                        }
                        state.status_text = if result.errors.is_empty() {
                            "Model verified".to_string()
                        } else {
                            format!("{} errors", result.errors.len())
                        };
                    }
                    Err(error) => {
                        if let Some(project) = state.active_mut() {
                            project.diagnostics.clear();
                            project.diagnostics_source = None;
                        }
                        state.status_text = error.to_string();
                    }
                }
                // The squiggles and gutter markers follow the panel's rows.
                state.sync_editor_diagnostics(cx);
            });
            let _ = shell.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.active_lisma_model(cx) else {
            self.set_status("No model to run".into(), cx);
            return;
        };
        let Some(facade) = self.facade.clone() else {
            self.set_status(tool_configuration_message().into(), cx);
            return;
        };
        if self.state.read(cx).is_running {
            return;
        }
        let parameters = {
            let mut parameters = self.state.read(cx).parameters.clone();
            if let Some(method) = self.settings.read(cx).selected_method(cx) {
                parameters.integration_method_parameters.selected_method = method;
            }
            parameters
        };
        // The backend is a property of this run: the panel's select decides
        // the compile target and the runner tool (switching recompiles).
        let Some(backend) = self.settings.read(cx).selected_backend(cx) else {
            self.set_status(
                "No simulation backend declared. Add a [[backend]] entry to the config.".into(),
                cx,
            );
            return;
        };
        let state = self.state.clone();
        // The task exists from the click: the compile phase is observable
        // in the tasks popover and the status bar like the simulation
        // phase, and the elapsed clock starts with the run.
        let (start_time, end_time) = (
            parameters.cauchy_initials.start_time,
            parameters.cauchy_initials.end_time,
        );
        let task_id = self.state.update(cx, |state, _| {
            state.is_running = true;
            state.status_text = "Compiling...".to_string();
            let task_id = state.tasks.len() + 1;
            state.tasks.push(Task {
                id: task_id,
                progress: 0.0,
                simulation_id: None,
                status: TaskStatus::InProgress,
                details_open: false,
                live: Some(LiveStats {
                    current_time: start_time,
                    end_time,
                    rows: 0,
                    started: Instant::now(),
                }),
                context: None,
            });
            task_id
        });
        let (event_tx, event_rx) = std::sync::mpsc::channel::<RunEvent>();
        std::thread::spawn(move || {
            run_thread(facade, model, parameters, backend, event_tx);
        });
        cx.spawn(async move |shell, cx| {
            loop {
                let mut done = false;
                while let Ok(event) = event_rx.try_recv() {
                    let mut finished = false;
                    // Compile failures project onto the editor as squiggles
                    // and gutter markers, like the panel's rows.
                    let compile_errors = matches!(event, RunEvent::CompileErrors(..));
                    state.update(cx, |state, cx| {
                        finished = dispatch_run_event(state, task_id, event);
                        if compile_errors {
                            state.sync_editor_diagnostics(cx);
                        }
                    });
                    done |= finished;
                }
                if done {
                    // The final state change (progress cleared, status
                    // updated) needs its own notification: the loop's
                    // periodic notify never runs again after the break.
                    let _ = shell.update(cx, |_, cx| cx.notify());
                    break;
                }
                let _ = shell.update(cx, |_, cx| cx.notify());
                cx.background_executor().timer(RUN_POLL_INTERVAL).await;
            }
        })
        .detach();
    }

    /// Expands or collapses a completed task's statistics block.
    fn toggle_task_details(&mut self, task_id: usize, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _| {
            if let Some(task) = state.tasks.iter_mut().find(|task| task.id == task_id) {
                task.details_open = !task.details_open;
            }
        });
    }

    /// Cancels the runner process of an in-progress task; the monitor thread
    /// then finishes the task as failed.
    fn abort_task(&mut self, task_id: usize, cx: &mut Context<Self>) {
        let Some(simulation_id) = self
            .state
            .read(cx)
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .and_then(|task| task.simulation_id)
        else {
            return;
        };
        let Some(facade) = self.facade.clone() else {
            return;
        };
        facade.cancel_simulation(simulation_id);
        self.set_status("Cancelling...".into(), cx);
    }

    /// Opens the full-error dialog of a failed task: the complete failure
    /// text (tool, exit code, the runner's stderr) plus the run context.
    fn show_error(&mut self, task_id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let failed = self
            .state
            .read(cx)
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .and_then(|task| match &task.status {
                TaskStatus::Failed(message) => Some((message.clone(), task.context.clone())),
                _ => None,
            });
        let Some((message, context)) = failed else {
            return;
        };
        crate::error_dialog::open(window, task_id, message, context, cx);
    }

    fn remove_task(&mut self, task_id: usize, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, _| state.tasks.retain(|task| task.id != task_id));
        cx.notify();
    }

    fn completed_result(&self, task_id: usize, cx: &App) -> Option<(PathBuf, Vec<String>)> {
        self.state.read(cx).tasks.iter().find_map(|task| {
            if task.id != task_id {
                return None;
            }
            match &task.status {
                TaskStatus::Completed {
                    file, column_names, ..
                } if !file.as_os_str().is_empty() => Some((file.clone(), column_names.clone())),
                _ => None,
            }
        })
    }

    fn export_task(&mut self, task_id: usize, cx: &mut Context<Self>) {
        let Some((file, column_names)) = self.completed_result(task_id, cx) else {
            return;
        };
        cx.spawn(async move |shell, cx| {
            let options = gpui_kit::PathPromptOptions {
                multiple: false,
                directories: false,
                files: true,
                prompt: Some("Export task results".into()),
            };
            let Some(mut paths) = prompt_paths(&shell, options, cx).await else {
                return;
            };
            let Some(path) = paths.pop() else { return };
            let written = export_csv(&file, &column_names, &path);
            let _ = shell.update(cx, |shell, cx| {
                shell.set_status(
                    match written {
                        Ok(()) => format!("Exported {}", path.display()),
                        Err(error) => format!("Export failed: {error}"),
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    /// Opens the select-variables dialog for a finished result; the dialog
    /// calls [`ShellView::launch_grin`] once the user confirms.
    fn show_task(&mut self, task_id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((file, column_names)) = self.completed_result(task_id, cx) else {
            return;
        };
        crate::variables_dialog::open(window, &cx.entity().downgrade(), file, column_names, cx);
    }

    /// Hands the finished result to GrIn for chart display with the columns
    /// picked in the select-variables dialog. Missing or broken GrIn
    /// configuration is non-fatal: it only updates the status.
    pub fn launch_grin(
        &mut self,
        file: PathBuf,
        x_axis: String,
        y_axes: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let grin = match self.local_config.grin() {
            Ok(grin) => grin,
            Err(_) => {
                self.set_status(
                    format!(
                        "GrIn is not configured. Set {} or the grin key of isma.local.toml to enable chart display.",
                        isma_domain::external::launcher::tool_env_var("grin")
                    ),
                    cx,
                );
                return;
            }
        };
        if !grin.path().exists() {
            self.set_status(
                format!("GrIn script not found at: {}", grin.path().display()),
                cx,
            );
            return;
        }
        let args = [
            "--result-file".to_string(),
            file.to_string_lossy().to_string(),
            "--x-axis".to_string(),
            x_axis,
            "--charts".to_string(),
            y_axes.join(","),
        ];
        // The reference merges stderr into stdout (`redirectErrorStream(true)`)
        // and never reads the pipe; discarding both streams keeps the child's
        // output off the user's terminal without an unread pipe that could
        // stall the child once its buffer fills.
        let mut command = grin.command(&args);
        command.stdout(Stdio::null()).stderr(Stdio::null());
        match command.spawn() {
            Ok(child) => {
                self.grin_child = Some(child);
                self.set_status("GrIn launched".into(), cx);
            }
            Err(error) => self.set_status(format!("GrIn launch failed: {error}"), cx),
        }
    }

    fn store_settings(&mut self, cx: &mut Context<Self>) {
        let parameters = self.state.read(cx).parameters.clone();
        cx.spawn(async move |shell, cx| {
            let options = gpui_kit::PathPromptOptions {
                multiple: false,
                directories: false,
                files: true,
                prompt: Some("Save settings file".into()),
            };
            let Some(mut paths) = prompt_paths(&shell, options, cx).await else {
                return;
            };
            let Some(path) = paths.pop() else { return };
            let stored = match serde_json::to_string_pretty(&parameters) {
                Ok(text) => std::fs::write(&path, text).map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            let _ = shell.update(cx, |shell, cx| {
                shell.set_status(
                    match stored {
                        Ok(()) => format!("Stored settings {}", path.display()),
                        Err(error) => format!("Could not store settings: {error}"),
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    fn load_settings(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        cx.spawn(async move |shell, cx| {
            let options = gpui_kit::PathPromptOptions {
                multiple: false,
                directories: false,
                files: true,
                prompt: Some("Open settings file".into()),
            };
            let Some(mut paths) = prompt_paths(&shell, options, cx).await else {
                return;
            };
            let Some(path) = paths.pop() else { return };
            let text = match std::fs::read_to_string(path) {
                Ok(text) => text,
                Err(error) => {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.set_status(format!("Could not read settings: {error}"), cx)
                    });
                    return;
                }
            };
            let parameters = match serde_json::from_str::<SimulationParameters>(&text) {
                Ok(parameters) => parameters,
                Err(error) => {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.set_status(format!("Could not parse settings: {error}"), cx)
                    });
                    return;
                }
            };
            state.update(cx, |state, _| {
                state.parameters = parameters;
                state.settings_dirty = true;
                state.status_text = "Settings loaded".to_string();
            });
            let _ = shell.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    // Helpers. The rule: free functions for pure data transforms; ShellView
    // methods when they need `self.facade`, `cx.spawn` or `cx.notify`.

    /// The active project as LISMA source with code regions, for compiler
    /// diagnostics; text projects have no regions (fragment "Main").
    fn active_lisma_model(&self, cx: &App) -> Option<LismaTextModel> {
        let state = self.state.clone();
        state.read_with(cx, |state, _| match state.active() {
            Some(project) => match &project.body {
                crate::state::ProjectBody::Text(text) => Some(LismaTextModel {
                    full_text: text.clone(),
                    regions: Vec::new(),
                }),
                crate::state::ProjectBody::Blueprint(model) => Some(to_lisma_text(model)),
            },
            None => None,
        })
    }

    fn set_status(&mut self, status: String, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _| state.status_text = status);
        cx.notify();
    }

    fn tool_button(
        &self,
        id: &str,
        icon: IconName,
        tooltip: &str,
        command: Command,
        cx: &mut Context<Self>,
    ) -> Button {
        let shell: WeakEntity<ShellView> = cx.entity().downgrade();
        Button::new(id.to_string())
            .icon(icon)
            .tooltip(tooltip)
            .outline()
            .compact()
            .on_click(move |_: &ClickEvent, _, cx| {
                let _ = shell.update(cx, |this, cx| match command {
                    Command::NewText => this.new_text(cx),
                    Command::NewBlueprint => this.new_blueprint(cx),
                    Command::Open => this.open(cx),
                    Command::Save => this.save(cx),
                    Command::SaveAll => this.save_all(cx),
                    Command::Verify => this.verify(cx),
                    Command::StoreSettings => this.store_settings(cx),
                    Command::LoadSettings => this.load_settings(cx),
                });
            })
    }

    /// The toolbar; every button dispatches the same action as its menu item.
    fn render_tool_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        Toolbar::new("tool-bar")
            .child(self.tool_button(
                "new-text",
                IconName::CirclePlus,
                "New text",
                Command::NewText,
                cx,
            ))
            .child(self.tool_button(
                "new-blueprint",
                IconName::SquarePlus,
                "New statechart",
                Command::NewBlueprint,
                cx,
            ))
            .child(self.tool_button("open", IconName::FolderOpen, "Open…", Command::Open, cx))
            .child(self.tool_button("save", IconName::Save, "Save", Command::Save, cx))
            .child(self.tool_button(
                "save-all",
                IconName::Files,
                "Save all",
                Command::SaveAll,
                cx,
            ))
            .child(self.tool_button(
                "verify",
                IconName::CircleCheck,
                "Verify",
                Command::Verify,
                cx,
            ))
            .child(self.tool_button(
                "store-settings",
                IconName::Bookmark,
                "Store settings…",
                Command::StoreSettings,
                cx,
            ))
            .child(self.tool_button(
                "load-settings",
                IconName::FolderOpen,
                "Load settings…",
                Command::LoadSettings,
                cx,
            ))
            .into_any_element()
    }

    /// Editor tabs with close buttons; the selected tab follows the active project.
    fn render_tabs(&self, cx: &mut App) -> impl IntoElement {
        let state = self.state.clone();
        let tab_bar_state = state.clone();
        TabBar::new("tab-bar")
            .selected_index(state.read(cx).active.unwrap_or(0))
            .on_click(move |index, _, cx| {
                tab_bar_state.update(cx, |state, cx| {
                    state.select(*index);
                    cx.notify();
                });
            })
            .children(state.read(cx).projects.iter().map(|project| {
                let tab_state = state.clone();
                let id = project.id;
                Tab::new().label(project.name.clone()).suffix(
                    Button::new(("close-tab", id))
                        .icon(IconName::X)
                        .compact()
                        .outline()
                        .on_click(move |_: &ClickEvent, _, cx| {
                            tab_state.update(cx, |state, cx| {
                                if let Some(index) = state.projects.iter().position(|p| p.id == id)
                                {
                                    state.remove(index);
                                    cx.notify();
                                }
                            });
                        }),
                )
            }))
            .into_any_element()
    }

    /// The active project's canvas or editor, or a placeholder while none is open.
    fn render_main_area(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.state.read(cx).active().and_then(|project| {
            project
                .canvas
                .clone()
                .map(|canvas| canvas.into_any_element())
                .or_else(|| {
                    project
                        .editor
                        .clone()
                        // The engine input defaults a multi-line editor to
                        // content height; ask for the full frame so it fills
                        // the main area instead of a thin strip at the top.
                        .map(|editor| Editor::new(&editor).h(relative(1.0)).into_any_element())
                })
        });
        match view {
            Some(view) => div().flex_1().min_h_0().child(view).into_any_element(),
            None => div()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .child(Label::new("No model open").text_color(cx.theme().muted_foreground))
                .into_any_element(),
        }
    }

    /// Whether the problems panel's list is expanded.
    pub(crate) fn toggle_problems(&mut self) {
        self.problems_open = !self.problems_open;
    }

    /// Moves the active text project's editor caret to a diagnostic's
    /// position and focuses it — the problems panel's click-to-jump target.
    /// Blueprint projects have no text editor, so the jump is a no-op there.
    pub(crate) fn jump_to_problem(
        &mut self,
        row: i32,
        column: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = self
            .state
            .read(cx)
            .active()
            .and_then(|project| project.editor.clone());
        if let Some(editor) = editor {
            editor.update(cx, move |editor, cx| {
                editor.focus(window, cx);
                // The caret lands on the diagnostic's position, clamped into
                // the buffer, and the view scrolls it into view.
                let line = (row.max(1) as usize)
                    .saturating_sub(1)
                    .min(editor.text().lines_len().saturating_sub(1));
                let position = Position::new(line as u32, column.max(0) as u32);
                let offset = editor.text().position_to_offset(&position);
                editor.set_selected_range(offset..offset, cx);
            });
        }
        cx.notify();
    }

    /// The problems panel's view of the active project's diagnostics: the
    /// filtered rows, the total count behind the badge, and whether the
    /// recorded source no longer matches the project's current text (the
    /// rows would then describe a buffer that no longer exists).
    fn problems_view(&self, cx: &App) -> (Vec<ProblemRow>, usize, bool) {
        let filter = self
            .problems_filter
            .read_with(cx, |input, _| input.value().to_string());
        self.state.read_with(cx, |state, cx| {
            let Some(project) = state.active() else {
                return (Vec::new(), 0, false);
            };
            let total = project.diagnostics.len();
            let stale = match (&project.diagnostics_source, &project.editor) {
                (Some(recorded), Some(editor)) => editor.read(cx).text().to_string() != *recorded,
                _ => false,
            };
            if stale || total == 0 {
                return (Vec::new(), total, stale);
            }
            let text = project
                .editor
                .as_ref()
                .map(|editor| editor.read(cx).text().to_string())
                .unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            let rows = project
                .diagnostics
                .iter()
                .map(|error| problem_row_for(error, &lines))
                .filter(|row| problem_matches(row, &filter))
                .collect();
            (rows, total, false)
        })
    }

    /// The problems panel docked between the editor area and the process
    /// bar: the active project's compiler diagnostics, click-to-jump.
    fn render_problems_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let (rows, total, stale) = self.problems_view(cx);
        problems_panel::render(
            rows,
            total,
            stale,
            self.problems_filter.clone(),
            self.problems_open,
            cx.entity().downgrade(),
            cx,
        )
    }

    /// The bottom status bar: the run command, the live runner state, and
    /// the tasks popover with a badge counting in-flight simulations.
    fn render_process_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let shell: WeakEntity<ShellView> = cx.entity().downgrade();
        let state = self.state.read(cx);
        let status_text = state.status_text.clone();
        let tasks_open = state.tasks_open;
        let (running, _, failed) = tasks_by_status(&state.tasks);
        let tasks_state = self.state.clone();
        let run_shell = shell.clone();
        let popover_shell: WeakEntity<ShellView> = cx.entity().downgrade();

        StatusBar::new()
            .left(
                Button::new("run")
                    .icon(IconName::Play)
                    .tooltip("Run simulation")
                    .on_click(move |_: &ClickEvent, _, cx| {
                        let _ = run_shell.update(cx, |shell, cx| shell.run(cx));
                    }),
            )
            .left(run_state_cluster(
                &running,
                &failed,
                &status_text,
                &shell,
                cx,
            ))
            .right(
                Popover::new("tasks-popover")
                    .trigger({
                        let mut tasks_button = Button::new("tasks")
                            .icon(IconName::Inbox)
                            .tooltip("Simulation tasks")
                            .outline()
                            .compact();
                        if !running.is_empty() {
                            tasks_button = tasks_button.label(running.len().to_string());
                        }
                        tasks_button
                    })
                    .open(tasks_open)
                    .on_open_change(move |open, _, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.state.update(cx, |state, _| state.tasks_open = *open);
                        });
                    })
                    .content(move |_, _, cx| {
                        let tasks = tasks_state.read(cx).tasks.clone();
                        let colors = cx.theme().semantic_tokens().colors;
                        render_tasks_popover(tasks, popover_shell.clone(), colors)
                    }),
            )
            .into_any_element()
    }
}

/// The background run body: compile, start the simulation, report progress,
/// then download the cached result. Every outcome — errors included —
/// reaches the UI as a [`RunEvent`]; this function never touches the state.
fn run_thread(
    facade: Arc<SimulationServerFacade>,
    model: LismaTextModel,
    parameters: SimulationParameters,
    backend: BackendSpec,
    event_tx: std::sync::mpsc::Sender<RunEvent>,
) {
    // The wall clock of the whole task: compile, launch and simulation. The
    // statistics block reports it (it used to be captured after the monitor
    // returned, so it always read ~0 ms).
    let run_started = Instant::now();
    let compiled = match facade.compile_model(&model.full_text, &backend) {
        Ok(result) if result.errors.is_empty() => result,
        Ok(result) => {
            let _ = event_tx.send(RunEvent::CompileErrors(
                result
                    .errors
                    .iter()
                    .map(|error| to_error_info(error, &model))
                    .collect(),
                model.full_text.clone(),
            ));
            return;
        }
        Err(error) => {
            let _ = event_tx.send(RunEvent::Failed(error.to_string()));
            return;
        }
    };
    // The compile phase's share of the wall clock, taken before the run
    // starts so the statistics block can split the total into compile and
    // simulation — the time the simulation itself took to complete.
    let compile_elapsed = run_started.elapsed();
    // The context borrows the model id before `run_params` moves it.
    let context = run_context(&parameters, &backend, &compiled.model_id);
    let params = run_params(&parameters, &backend, compiled.model_id);
    let simulation_id = match facade.run_simulation(&params) {
        Ok(id) => id,
        Err(error) => {
            let _ = event_tx.send(RunEvent::Failed(error.to_string()));
            return;
        }
    };
    let _ = event_tx.send(RunEvent::Started {
        simulation_id,
        context,
    });
    let span = params.end_time - params.start_time;
    let progress_tx = event_tx.clone();
    let mut last_rows = 0u64;
    // The monitor closure is `move`: it moves the reference, not the
    // counter, so the final row count survives the stream for the
    // statistics block.
    let last_rows_ref = &mut last_rows;
    facade.monitor_simulation(simulation_id, move |progress| {
        let normalized = if span > 0.0 {
            ((progress.current_time - params.start_time) / span).clamp(0.0, 1.0)
        } else {
            1.0
        };
        *last_rows_ref = progress.rows_streamed;
        let _ = progress_tx.send(RunEvent::Progress(RunProgress {
            normalized: normalized as f32,
            current_time: progress.current_time,
            end_time: progress.end_time,
            rows: progress.rows_streamed,
        }));
    });
    let details = run_details(
        &parameters,
        &backend,
        run_started,
        compile_elapsed,
        last_rows,
    );
    let result = facade
        .download_result_to_cache(simulation_id)
        .map(|cached| (cached.file, cached.column_names, details))
        .map_err(|error| error.to_string());
    let _ = event_tx.send(RunEvent::Finished(result));
}

/// The completed task's statistics block: the integration setup that ran,
/// the streamed row count and the wall time — split into the compile phase
/// and the simulation itself, so the time the simulation took to complete
/// is explicit. (The old single total was captured after the monitor
/// returned and always read ~0 ms.)
fn run_details(
    parameters: &SimulationParameters,
    backend: &BackendSpec,
    started: Instant,
    compile: Duration,
    rows: u64,
) -> String {
    let total = started.elapsed();
    let simulation = total.saturating_sub(compile);
    format!(
        "Backend: {backend}\nCauchy: {}..{} step {}\nMethod: {} accuracy {} stable {}\nRows: {rows}\nTime: {} ms total (compile {} ms, simulation {} ms)",
        crate::settings_panel::format_number(parameters.cauchy_initials.start_time),
        crate::settings_panel::format_number(parameters.cauchy_initials.end_time),
        crate::settings_panel::format_number(parameters.cauchy_initials.initial_step),
        parameters.integration_method_parameters.selected_method,
        crate::settings_panel::format_number(parameters.integration_method_parameters.accuracy),
        parameters.integration_method_parameters.is_stable_in_use,
        total.as_millis(),
        compile.as_millis(),
        simulation.as_millis(),
    )
}

/// The run context snapshot stored on the task: what ran, on which backend,
/// over which interval — the full-error dialog shows it above the message.
fn run_context(parameters: &SimulationParameters, backend: &BackendSpec, model_id: &str) -> String {
    format!(
        "Backend: {backend}\nMethod: {}\nCauchy: {}..{} step {}\nModel: {model_id}",
        parameters.integration_method_parameters.selected_method,
        crate::settings_panel::format_number(parameters.cauchy_initials.start_time),
        crate::settings_panel::format_number(parameters.cauchy_initials.end_time),
        crate::settings_panel::format_number(parameters.cauchy_initials.initial_step),
    )
}

/// Applies one [`RunEvent`] to the state; returns whether the run has ended
/// (compilation errors, failure or completion), which stops the drain loop.
fn dispatch_run_event(state: &mut AppState, task_id: usize, event: RunEvent) -> bool {
    match event {
        RunEvent::CompileErrors(errors, source) => {
            // Diagnostics belong to the project whose source produced
            // them: store them (and the text they describe) there, so
            // switching tabs never surfaces another model's rows.
            if let Some(project) = state.active_mut() {
                project.diagnostics = errors;
                project.diagnostics_source = Some(source);
            }
            state.is_running = false;
            state.status_text = "Compilation failed".to_string();
            finish_task(state, task_id, Err("Compilation failed".into()));
            true
        }
        RunEvent::Failed(message) => {
            state.is_running = false;
            state.status_text = message.clone();
            finish_task(state, task_id, Err(message));
            true
        }
        RunEvent::Started {
            simulation_id,
            context,
        } => {
            if let Some(task) = state.tasks.iter_mut().find(|task| task.id == task_id) {
                task.simulation_id = Some(simulation_id);
                task.context = Some(context);
            }
            state.status_text = "Running...".to_string();
            false
        }
        RunEvent::Progress(progress) => {
            if let Some(task) = state.tasks.iter_mut().find(|task| task.id == task_id) {
                task.progress = progress.normalized;
                if let Some(live) = task.live.as_mut() {
                    live.current_time = progress.current_time;
                    live.end_time = progress.end_time;
                    live.rows = progress.rows;
                }
            }
            false
        }
        RunEvent::Finished(result) => {
            let status_text = match &result {
                Ok(_) => format!("Task #{task_id} completed"),
                // The failure indicator in the status bar
                // owns the message; nothing stale may remain.
                Err(_) => String::new(),
            };
            finish_task(state, task_id, result);
            state.is_running = false;
            state.status_text = status_text;
            true
        }
    }
}

/// Splits tasks into the three status groups the status bar and the tasks
/// popover render; order within each group follows the input.
fn tasks_by_status(tasks: &[Task]) -> (Vec<&Task>, Vec<&Task>, Vec<&Task>) {
    let in_progress = tasks
        .iter()
        .filter(|task| matches!(task.status, TaskStatus::InProgress))
        .collect();
    let completed = tasks
        .iter()
        .filter(|task| matches!(task.status, TaskStatus::Completed { .. }))
        .collect();
    let failed = tasks
        .iter()
        .filter(|task| matches!(task.status, TaskStatus::Failed(_)))
        .collect();
    (in_progress, completed, failed)
}

/// The runner phase a task is in: compiling until the simulation id
/// arrives, simulating afterwards.
fn task_phase(task: &Task) -> &'static str {
    if task.simulation_id.is_none() {
        "Compiling…"
    } else {
        "Simulating…"
    }
}

/// The title label shared by the task row renderers.
fn task_title(id: usize) -> Label {
    Label::new(format!("Task #{id}"))
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
}

/// Live runner state for the status bar: phase plus progress for a single
/// run, an aggregate spinner for several, the failure count otherwise, and
/// the last plain status message when nothing is in flight.
fn run_state_cluster(
    running: &[&Task],
    failed: &[&Task],
    status_text: &str,
    shell: &WeakEntity<ShellView>,
    cx: &App,
) -> impl IntoElement {
    let open_tasks = shell.clone();
    let mut cluster = h_flex().items_center().gap_2();
    if let Some(task) = running.first() {
        let compiling = task.simulation_id.is_none();
        if running.len() == 1 {
            let phase = task_phase(task);
            cluster.extend(vec![
                Label::new(phase)
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .into_any_element(),
                (if compiling {
                    Spinner::new().into_any_element()
                } else {
                    Progress::new(("run-progress", task.id))
                        // The widget's scale is percent (0..100); task
                        // progress is a 0..1 fraction.
                        .value(task.progress * 100.0)
                        .w_64()
                        .into_any_element()
                }),
            ]);
            if let Some(live) = task.live.as_ref() {
                cluster.extend(vec![
                    Label::new(format_run_stats(live))
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .into_any_element(),
                ]);
            }
        } else {
            cluster.extend(vec![
                Spinner::new().into_any_element(),
                Label::new(format!("{} tasks running", running.len()))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .into_any_element(),
            ]);
        }
    }
    if !failed.is_empty() {
        let count = failed.len();
        if running.is_empty() {
            cluster = cluster.child(
                Button::new("open-failed")
                    .ghost()
                    .compact()
                    .label(format!("{count} failed"))
                    .text_color(cx.theme().semantic_tokens().colors.destructive)
                    .tooltip("Open simulation tasks")
                    .on_click(move |_: &ClickEvent, _, cx| {
                        let _ = open_tasks.update(cx, |shell, cx| {
                            shell.state.update(cx, |state, _| state.tasks_open = true);
                        });
                    }),
            );
        } else {
            cluster = cluster.child(
                Label::new(format!("{count} failed"))
                    .text_sm()
                    .text_color(cx.theme().semantic_tokens().colors.destructive),
            );
        }
    }
    if running.is_empty() && failed.is_empty() && !status_text.is_empty() {
        cluster = cluster.child(
            Label::new(status_text)
                .text_sm()
                .text_color(cx.theme().muted_foreground),
        );
    }
    cluster
}

/// The tasks popover: tasks grouped by status, sections hidden while empty.
/// Owned inputs so the returned element outlives the popover's render call.
fn render_tasks_popover(
    tasks: Vec<Task>,
    shell: WeakEntity<ShellView>,
    colors: ColorTokens,
) -> impl IntoElement {
    let (in_progress, completed, failed) = tasks_by_status(&tasks);
    v_flex()
        .w_96()
        .p_2()
        .gap_1()
        .max_h(TASKS_POPOVER_MAX_HEIGHT)
        .overflow_y_scrollbar()
        .when(
            in_progress.is_empty() && completed.is_empty() && failed.is_empty(),
            |this| {
                this.child(
                    Label::new("No simulation tasks")
                        .text_sm()
                        .text_color(colors.muted_foreground),
                )
            },
        )
        .when(!in_progress.is_empty(), |this| {
            this.child(section_header("In progress", in_progress.len()))
                .children(
                    in_progress
                        .iter()
                        .map(|task| in_progress_row(task, &shell, &colors)),
                )
        })
        .when(!completed.is_empty(), |this| {
            this.child(Separator::horizontal().my_1())
                .child(section_header("Completed", completed.len()))
                .children(
                    completed
                        .iter()
                        .map(|task| completed_row(task, &shell, &colors)),
                )
        })
        .when(!failed.is_empty(), |this| {
            this.child(Separator::horizontal().my_1())
                .child(section_header("Failed", failed.len()))
                .children(failed.iter().map(|task| failed_row(task, &shell, &colors)))
        })
}

/// A tasks-popover section title with its task count.
fn section_header(name: &str, count: usize) -> impl IntoElement {
    Label::new(format!("{name} ({count})"))
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
}

/// One in-progress task row: title, phase, abort button and progress bar.
fn in_progress_row(
    task: &Task,
    shell: &WeakEntity<ShellView>,
    colors: &ColorTokens,
) -> impl IntoElement {
    let id = task.id;
    let abort_shell = shell.clone();
    let phase = task_phase(task);
    let mut row = v_flex()
        .gap_1()
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(task_title(id))
                .child(
                    Label::new(phase)
                        .text_sm()
                        .text_color(colors.muted_foreground),
                )
                .child(div().flex_1())
                .child(
                    Button::new(("abort-task", id))
                        .icon(IconName::X)
                        .tooltip("Abort task")
                        .ghost()
                        .compact()
                        .on_click(move |_: &ClickEvent, _, cx| {
                            let _ = abort_shell.update(cx, |shell, cx| shell.abort_task(id, cx));
                        }),
                ),
        )
        .child(
            // Percent scale, as above; a raw fraction would render a ~0% bar.
            Progress::new(("task-progress", id)).value(task.progress * 100.0),
        );
    if let Some(live) = task.live.as_ref() {
        row = row.child(
            Label::new(format_run_stats(live))
                .text_sm()
                .text_color(colors.muted_foreground),
        );
    }
    row
}

/// One completed task row: title plus details toggle, Show, Export and Remove.
fn completed_row(
    task: &Task,
    shell: &WeakEntity<ShellView>,
    colors: &ColorTokens,
) -> impl IntoElement {
    let id = task.id;
    let details = match &task.status {
        TaskStatus::Completed { details, .. } => details.clone(),
        _ => String::new(),
    };
    let details_open = task.details_open;
    let toggle_shell = shell.clone();
    let show_shell = shell.clone();
    let export_shell = shell.clone();
    let remove_shell = shell.clone();
    let mut row = v_flex().gap_1().child(
        h_flex()
            .items_center()
            .gap_1()
            .child(task_title(id))
            .child(div().flex_1())
            .child(
                Button::new(("toggle-details", id))
                    .icon(if details_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .tooltip(if details_open {
                        "Hide details"
                    } else {
                        "Details"
                    })
                    .ghost()
                    .compact()
                    .on_click(move |_: &ClickEvent, _, cx| {
                        let _ =
                            toggle_shell.update(cx, |shell, cx| shell.toggle_task_details(id, cx));
                    }),
            )
            .child(
                Button::new(("show-task", id))
                    .label("Show…")
                    .ghost()
                    .compact()
                    .on_click(move |_: &ClickEvent, window, cx| {
                        let _ = show_shell.update(cx, |shell, cx| shell.show_task(id, window, cx));
                    }),
            )
            .child(
                Button::new(("export-task", id))
                    .label("Export…")
                    .ghost()
                    .compact()
                    .on_click(move |_: &ClickEvent, _, cx| {
                        let _ = export_shell.update(cx, |shell, cx| shell.export_task(id, cx));
                    }),
            )
            .child(
                Button::new(("remove-task", id))
                    .label("Remove")
                    .ghost()
                    .compact()
                    .text_color(colors.destructive)
                    .on_click(move |_: &ClickEvent, _, cx| {
                        let _ = remove_shell.update(cx, |shell, cx| shell.remove_task(id, cx));
                    }),
            ),
    );
    if details_open {
        row = row.child(
            Label::new(details)
                .text_sm()
                .text_color(colors.muted_foreground)
                .w_full(),
        );
    }
    row
}

/// One failed task row: title, the failure message and Remove.
fn failed_row(
    task: &Task,
    shell: &WeakEntity<ShellView>,
    colors: &ColorTokens,
) -> impl IntoElement {
    let id = task.id;
    let message = match &task.status {
        TaskStatus::Failed(message) => message.clone(),
        _ => String::new(),
    };
    let remove_shell = shell.clone();
    let error_shell = shell.clone();
    h_flex()
        .items_center()
        .gap_2()
        .child(task_title(id))
        .child(
            Label::new(ellipsis(&message, 40))
                .text_sm()
                .text_color(colors.destructive)
                .flex_1()
                .overflow_x_hidden(),
        )
        .child(
            Button::new(("error-details", id))
                .label("Details…")
                .tooltip("Show the full simulation error")
                .ghost()
                .compact()
                .on_click(move |_: &ClickEvent, window, cx| {
                    let _ = error_shell.update(cx, |shell, cx| {
                        shell.show_error(id, window, cx);
                    });
                }),
        )
        .child(
            Button::new(("remove-task", id))
                .label("Remove")
                .ghost()
                .compact()
                .text_color(colors.destructive)
                .on_click(move |_: &ClickEvent, _, cx| {
                    let _ = remove_shell.update(cx, |shell, cx| shell.remove_task(id, cx));
                }),
        )
}

/// The live stats line of an in-progress run: position in model time, rows
/// streamed, throughput and wall elapsed — the numbers that tell whether a
/// run is moving and how fast.
fn format_run_stats(live: &LiveStats) -> String {
    let elapsed = live.started.elapsed().as_secs_f64();
    let mut parts = vec![format!(
        "t {} / {}",
        format_model_time(live.current_time),
        format_model_time(live.end_time),
    )];
    parts.push(format!("{} rows", live.rows));
    if elapsed > 0.05 && live.rows > 0 {
        parts.push(format!("{:.0} rows/s", live.rows as f64 / elapsed));
    }
    parts.push(format!("{:.1} s", elapsed));
    parts.join(" · ")
}

/// Model-time formatting: whole values keep the runner's `x.0` style,
/// fractional values are rounded to 4 decimals (progress times are dense).
fn format_model_time(value: f64) -> String {
    if value.fract() == 0.0 {
        crate::settings_panel::format_number(value)
    } else {
        format!("{value:.4}")
    }
}

/// Single-line truncation with a real ellipsis character.
fn ellipsis(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut cut: String = text.chars().take(max_chars - 1).collect();
        cut.push('…');
        cut
    }
}

/// Maps the UI parameters and the compiled model id onto the runner's launch parameters.
fn run_params(
    parameters: &SimulationParameters,
    backend: &BackendSpec,
    model_id: String,
) -> RunSimulationParams {
    RunSimulationParams {
        start_time: parameters.cauchy_initials.start_time,
        end_time: parameters.cauchy_initials.end_time,
        initial_step: parameters.cauchy_initials.initial_step,
        method_name: parameters
            .integration_method_parameters
            .selected_method
            .clone(),
        accuracy: parameters.integration_method_parameters.accuracy,
        is_accuracy_in_use: parameters.integration_method_parameters.is_accuracy_in_use,
        is_stability_control_in_use: parameters.integration_method_parameters.is_stable_in_use,
        backend: backend.clone(),
        compiled_model_id: model_id,
        event_detection_gamma: parameters
            .event_detection_parameters
            .is_event_detection_in_use
            .then_some(parameters.event_detection_parameters.gamma),
        event_detection_low_border: parameters
            .event_detection_parameters
            .is_event_detection_in_use
            .then_some(parameters.event_detection_parameters.low_border),
    }
}

/// One compiler error as an error-list row, with its fragment resolved from the model.
fn to_error_info(error: &CompilationError, model: &LismaTextModel) -> ErrorInfo {
    ErrorInfo {
        row: error.row,
        position: error.column,
        fragment_name: model.fragment_name_by_line(error.row).to_string(),
        message: error.message.clone(),
    }
}

/// One diagnostic as a problems-panel row: the position, the source line it
/// points at (empty when positionless or the row is out of range) and the
/// message.
fn problem_row_for(error: &ErrorInfo, lines: &[&str]) -> ProblemRow {
    let context = if error.row >= 1 && error.position >= 0 {
        lines
            .get((error.row - 1) as usize)
            .copied()
            .unwrap_or_default()
    } else {
        ""
    };
    ProblemRow {
        row: error.row,
        col: error.position,
        context: context.to_string(),
        message: error.message.clone(),
    }
}

/// Applies a run outcome to its task: completed with file, columns and
/// details, or failed with the message.
fn finish_task(
    state: &mut AppState,
    task_id: usize,
    result: Result<(PathBuf, Vec<String>, String), String>,
) {
    if let Some(task) = state.tasks.iter_mut().find(|task| task.id == task_id) {
        task.status = match result {
            Ok((file, column_names, details)) => {
                task.progress = 1.0;
                TaskStatus::Completed {
                    file,
                    column_names,
                    details,
                }
            }
            Err(message) => TaskStatus::Failed(message),
        };
    }
}

/// Writes the project's saved body to `path`. Write errors are swallowed on
/// purpose: the save status comes from the caller.
fn write_project(project: &Project, path: &std::path::Path) {
    match &project.body {
        crate::state::ProjectBody::Text(text) => {
            let _ = std::fs::write(path, text);
        }
        crate::state::ProjectBody::Blueprint(model) => {
            let _ = std::fs::write(path, model.to_json());
        }
    }
}

/// Writes the cached binary result as CSV: header of column names, then one
/// row per point (`x`, DE values, AE values, `f` values), matching the
/// reference exporter's layout.
fn export_csv(file: &Path, column_names: &[String], target: &Path) -> Result<(), String> {
    use std::io::Write;
    let mut reader = isma_domain::exchange::PointReader::open(file, column_names)
        .map_err(|error| error.to_string())?;
    let mut out = std::fs::File::create(target).map_err(|error| error.to_string())?;
    writeln!(out, "{}", column_names.join(", ")).map_err(|error| error.to_string())?;
    while let Some(point) = reader.next_point().map_err(|error| error.to_string())? {
        let mut row =
            Vec::with_capacity(1 + point.y_for_de.len() + point.rhs_ae.len() + point.rhs_de.len());
        row.push(point.x.to_string());
        row.extend(point.y_for_de.iter().map(|value| value.to_string()));
        row.extend(point.rhs_ae.iter().map(|value| value.to_string()));
        row.extend(point.rhs_de.iter().map(|value| value.to_string()));
        writeln!(out, "{}", row.join(", ")).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn tool_configuration_message() -> &'static str {
    "Cannot resolve external tools. Set ISMA_COMPILER and ISMA_RUNNER, or the matching keys of isma.local.toml."
}

/// Collapses a `prompt_for_paths` receiver outcome into the selected paths
/// plus a user-visible status message. Selecting files yields the paths;
/// cancelling yields neither; a portal or D-Bus failure (or a dropped
/// request) yields a status message so the error reaches the status line
/// instead of vanishing silently.
fn prompt_paths_result<I: std::fmt::Display, E: std::fmt::Display>(
    outcome: Result<Result<Option<Vec<PathBuf>>, I>, E>,
) -> (Option<Vec<PathBuf>>, Option<String>) {
    match outcome {
        Ok(Ok(Some(paths))) => (Some(paths), None),
        Ok(Ok(None)) => (None, None),
        Ok(Err(error)) => (None, Some(format!("File dialog failed: {error}"))),
        Err(error) => (None, Some(format!("File dialog failed: {error}"))),
    }
}

/// How long a portal request may stay unanswered before the status line
/// reports the stall: on some sessions the picker stalls before the portal
/// ever sees it, and silence is not an acceptable outcome.
const PROMPT_STALL_TIMEOUT: Duration = Duration::from_secs(12);

/// The status text for a portal request that never answered.
fn prompt_stalled_message() -> String {
    "File dialog did not respond; check that xdg-desktop-portal is running.".to_string()
}

/// Watches one prompt: if its receiver has not resolved within
/// [`PROMPT_STALL_TIMEOUT`], the stall becomes status text. Detached like the
/// prompt task itself, since a dropped Task cancels the future.
fn watch_prompt_stall(
    shell: &WeakEntity<ShellView>,
    resolved: &Arc<AtomicBool>,
    cx: &mut AsyncApp,
) {
    let shell = shell.clone();
    let resolved = resolved.clone();
    cx.spawn(async move |cx| {
        let timer = cx.update(|app| app.background_executor().timer(PROMPT_STALL_TIMEOUT));
        timer.await;
        if !resolved.load(Ordering::Acquire) {
            let _ = shell.update(cx, |shell, cx| {
                shell.set_status(prompt_stalled_message(), cx)
            });
        }
    })
    .detach();
}

/// Drives one file prompt on the shell's behalf: owns the receiver, the
/// stall watch and the outcome collapse, so a portal failure becomes status
/// text here. Returns the selected paths; `None` covers cancelling and
/// failure alike, leaving each caller only its post-selection work.
async fn prompt_paths(
    shell: &WeakEntity<ShellView>,
    options: gpui_kit::PathPromptOptions,
    cx: &mut AsyncApp,
) -> Option<Vec<PathBuf>> {
    let receiver = cx.update(|app| app.prompt_for_paths(options));
    let resolved = Arc::new(AtomicBool::new(false));
    watch_prompt_stall(shell, &resolved, cx);
    let (paths, failure) = prompt_paths_result(receiver.await);
    resolved.store(true, Ordering::Release);
    if let Some(message) = failure {
        let _ = shell.update(cx, |shell, cx| shell.set_status(message, cx));
    }
    paths
}

/// Routes dispatched actions (menu, key bindings) into the shell. The global
/// App listener outlives frames, unlike the per-frame window dispatch tree.
fn bind_action<A: gpui_kit::Action>(
    cx: &mut Context<ShellView>,
    this: &Entity<ShellView>,
    f: impl Fn(&mut ShellView, &mut Context<ShellView>) + 'static,
) {
    let this = this.clone();
    App::on_action(cx, move |_: &A, app: &mut App| {
        this.update(app, |this, cx| f(this, cx));
    });
}

impl Render for ShellView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_bounds = Some(window.bounds());
        self.last_maximized = window.is_maximized();
        // The highlighter paints with the app palette; refresh it every frame
        // so a system light/dark switch takes effect without a restart (the
        // engine hands the highlighter only its own theme-locked resolver).
        set_highlight_theme(cx.theme());
        // Settings loaded externally: rebuild the panel so its inputs show the
        // new parameters (setting a value needs a window, which only render has).
        if self.state.read(cx).settings_dirty {
            self.state
                .update(cx, |state, _| state.settings_dirty = false);
            // The backend choice lives in the panel: carry it (and the
            // registered list) over so a rebuild does not reset it.
            let backend = self.settings.read(cx).selected_backend(cx);
            let backends = self.settings.read(cx).backends().to_vec();
            let state = self.state.clone();
            self.settings = cx.new(|cx| SettingsPanel::new(state, backend, backends, window, cx));
        }
        v_flex()
            .size_full()
            .child(
                div()
                    .w_full()
                    .h(MENU_BAR_HEIGHT)
                    .child(self.menu_bar.clone()),
            )
            .child(self.render_tool_bar(cx))
            .child(
                h_flex()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(self.render_tabs(cx))
                            .child(self.render_main_area(cx)),
                    )
                    .child(
                        div()
                            .w(SETTINGS_PANEL_WIDTH)
                            .border_l_1()
                            .border_color(cx.theme().border)
                            .child(self.settings.clone()),
                    ),
            )
            .child(self.render_problems_panel(cx))
            .child(self.render_process_bar(cx))
            .into_any_element()
    }
}
#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        time::{Duration, Instant},
    };

    use gpui_kit::{IntoElement, TestAppContext, base::input::RopeExt, point, px, size};

    use super::{
        PROMPT_STALL_TIMEOUT, RunEvent, RunProgress, ShellView, dispatch_run_event, ellipsis,
        format_model_time, format_run_stats, prompt_paths_result, prompt_stalled_message,
        run_details,
    };
    use crate::state::{AppState, LiveStats, Project, Task, TaskStatus};
    use crate::test_support::default_backend;
    use isma_domain::models::ErrorInfo;

    #[test]
    fn ellipsis_truncates_with_a_character() {
        assert_eq!(ellipsis("abc", 5), "abc");
        assert_eq!(ellipsis("abcdef", 4), "abc…");
        assert_eq!(ellipsis("ab", 2), "ab");
    }

    #[gpui_kit::test]
    fn status_bar_renders_every_task_state(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (shell, cx) = cx.add_window_view(|window, cx| {
            ShellView::new(
                Vec::new(),
                Default::default(),
                default_backend(),
                window,
                cx,
            )
        });
        shell.update(cx, |shell, cx| {
            shell.state.update(cx, |state, _| {
                state.tasks = vec![
                    Task {
                        id: 1,
                        progress: 0.5,
                        simulation_id: Some(7),
                        status: TaskStatus::InProgress,
                        details_open: false,
                        live: Some(LiveStats {
                            current_time: 5.0,
                            end_time: 10.0,
                            rows: 42,
                            started: Instant::now(),
                        }),
                        context: None,
                    },
                    Task {
                        id: 2,
                        progress: 1.0,
                        simulation_id: Some(8),
                        status: TaskStatus::Completed {
                            file: PathBuf::from("/tmp/result.csv"),
                            column_names: vec!["time".into()],
                            details: "120 steps".into(),
                        },
                        details_open: false,
                        live: None,
                        context: None,
                    },
                    Task {
                        id: 3,
                        progress: 0.0,
                        simulation_id: None,
                        status: TaskStatus::Failed("runner exited".into()),
                        details_open: false,
                        live: None,
                        context: Some("Backend: jvm\nMethod: euler".into()),
                    },
                ];
                state.tasks_open = true;
            });
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        shell.update(cx, |shell, cx| shell.toggle_task_details(2, cx));
        assert!(shell.read_with(cx, |shell, cx| shell.state.read(cx).tasks[1].details_open));
        shell.update(cx, |shell, cx| shell.toggle_task_details(2, cx));
        assert!(!shell.read_with(cx, |shell, cx| shell.state.read(cx).tasks[1].details_open));
    }

    #[gpui_kit::test]
    fn shell_renders_a_frame(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (shell, context) = cx.add_window_view(|window, cx| {
            ShellView::new(
                Vec::new(),
                Default::default(),
                default_backend(),
                window,
                cx,
            )
        });
        let _ = context.draw(
            point(px(0.0), px(0.0)),
            size(px(1280.0), px(800.0)),
            move |_window, _cx| shell.clone().into_any_element(),
        );
    }

    #[gpui_kit::test]
    fn shell_draws_and_opens_models(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (shell, cx) = cx.add_window_view(|window, cx| {
            ShellView::new(
                Vec::new(),
                Default::default(),
                default_backend(),
                window,
                cx,
            )
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            shell.update(cx, |shell, cx| shell.new_text(cx));
            window.draw(cx).clear(cx);
        });
        let projects = shell.read_with(cx, |shell, cx| shell.state.read(cx).projects.len());
        assert_eq!(projects, 1);
    }

    /// The menu and the key binding dispatch `NewText` through the window's
    /// dispatch tree into the shell's global action listener; the click must
    /// end in a text project that is active and carries a live editor, not
    /// just a tab entry.
    #[gpui_kit::test]
    fn new_text_action_creates_an_editable_text_project(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (shell, cx) = cx.add_window_view(|window, cx| {
            ShellView::new(
                Vec::new(),
                Default::default(),
                default_backend(),
                window,
                cx,
            )
        });
        // The same entry point a menu click or Ctrl+N takes: dispatch the
        // action into the window's dispatch tree; it bubbles to the global
        // listener bound in `ShellView::new`.
        cx.dispatch_action(super::NewText);
        cx.run_until_parked();
        let (count, active, editable) = shell.read_with(cx, |shell, cx| {
            let state = shell.state.read(cx);
            (
                state.projects.len(),
                state.active().map(|project| project.name.clone()),
                state
                    .active()
                    .and_then(|project| project.editor.clone())
                    .map(|editor| editor.read(cx).text().to_string()),
            )
        });
        assert_eq!(count, 1, "New text must create exactly one project");
        assert_eq!(active.as_deref(), Some("New model"));
        assert!(
            editable.is_some(),
            "the new text project must open with a live editor"
        );
        // The attached editor must reach the screen: render a frame and find
        // it in the main area's dispatch tree, not just in the state.
        cx.update(|window, cx| {
            use gpui_kit::test::TestWindowExt;
            window.render_frame(cx);
            let editor = window
                .find_all("input-state")
                .into_iter()
                .find(|snapshot| format!("{:?}", snapshot.path()).contains("editor::Editor"))
                .expect("the new text project must render its editor in the main area");
            assert!(
                editor.bounds().size.height.as_f32() > 0.0,
                "the rendered editor must have a visible height"
            );
        });
    }

    /// The portal outcome seam: selections pass through, cancelling stays
    /// quiet, and portal or dropped-request failures become status text so
    /// a broken file picker is visible instead of silent.
    #[test]
    fn prompt_failures_surface_status_text() {
        let (paths, failure) =
            prompt_paths_result::<std::io::Error, std::io::Error>(Ok(Ok(Some(vec![
                PathBuf::from("/tmp/a.iscm2"),
            ]))));
        assert_eq!(paths, Some(vec![PathBuf::from("/tmp/a.iscm2")]));
        assert_eq!(failure, None);

        // Cancelling the dialog is a user decision: no paths, no message.
        let (paths, failure) = prompt_paths_result::<std::io::Error, std::io::Error>(Ok(Ok(None)));
        assert_eq!(paths, None);
        assert_eq!(failure, None);

        // Portal errors (missing picker, D-Bus failures) reach the status.
        let (paths, failure) = prompt_paths_result::<std::io::Error, std::io::Error>(Ok(Err(
            std::io::Error::other("portal picker missing"),
        )));
        assert_eq!(paths, None);
        assert_eq!(
            failure.as_deref(),
            Some("File dialog failed: portal picker missing")
        );

        // A request dropped before the portal answered (closed channel) is
        // surfaced the same way.
        let (paths, failure) = prompt_paths_result::<std::io::Error, std::io::Error>(Err(
            std::io::Error::other("closed"),
        ));
        assert_eq!(paths, None);
        assert_eq!(failure.as_deref(), Some("File dialog failed: closed"));
    }

    /// File ▸ Open must survive its spawning method: a dropped Task cancels
    /// the future, which is why the picker used to vanish silently.
    #[gpui_kit::test]
    async fn open_dialog_surfaces_selection(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let dir = std::env::temp_dir().join("isma-ui-rs-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("open-dialog.im2");
        std::fs::write(&path, "d0 x' = 1\n").unwrap();
        let (shell, cx) = cx.add_window_view(|window, cx| {
            ShellView::new(
                Vec::new(),
                Default::default(),
                default_backend(),
                window,
                cx,
            )
        });
        shell.update(cx, |shell, cx| shell.open(cx));
        cx.run_until_parked();
        assert!(cx.did_prompt_for_paths());
        let selected = path.clone();
        cx.simulate_path_prompt_response(move |_| Some(vec![selected]));
        cx.run_until_parked();
        let projects = shell.read_with(cx, |shell, cx| shell.state.read(cx).projects.len());
        assert_eq!(projects, 1);
        std::fs::remove_file(&path).ok();
    }

    /// A portal request that never answers reaches the status line instead of
    /// hanging silently forever.
    #[gpui_kit::test]
    async fn stalled_prompt_surfaces_status(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (shell, cx) = cx.add_window_view(|window, cx| {
            ShellView::new(
                Vec::new(),
                Default::default(),
                default_backend(),
                window,
                cx,
            )
        });
        shell.update(cx, |shell, cx| shell.open(cx));
        cx.run_until_parked();
        assert!(cx.did_prompt_for_paths());
        cx.executor()
            .advance_clock(PROMPT_STALL_TIMEOUT + Duration::from_secs(1));
        cx.run_until_parked();
        let status = shell.read_with(cx, |shell, cx| shell.state.read(cx).status_text.clone());
        assert_eq!(status, prompt_stalled_message());
    }

    #[gpui_kit::test]
    fn restore_session_reopens_saved_projects(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join("isma-ui-rs-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("restore.im2");
        std::fs::write(&path, "d0 x' = 1\n").unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (shell, cx) = cx.add_window_view(|window, cx| {
            ShellView::new(
                Vec::new(),
                Default::default(),
                default_backend(),
                window,
                cx,
            )
        });
        shell.update(cx, |shell, cx| {
            shell.restore_session(std::slice::from_ref(&path), cx)
        });
        let projects = shell.read_with(cx, |shell, cx| shell.state.read(cx).projects.len());
        assert_eq!(projects, 1);
        std::fs::remove_file(&path).ok();
    }

    /// The run lifecycle events drive the task's live observability fields:
    /// Started flips the phase and stores the context, Progress refreshes
    /// the stats, and every outcome closes the run.
    #[test]
    fn dispatch_run_event_tracks_live_stats() {
        let mut state = AppState::default();
        state.tasks.push(Task {
            id: 1,
            progress: 0.0,
            simulation_id: None,
            status: TaskStatus::InProgress,
            details_open: false,
            live: Some(LiveStats {
                current_time: 0.0,
                end_time: 10.0,
                rows: 0,
                started: Instant::now(),
            }),
            context: None,
        });
        assert!(!dispatch_run_event(
            &mut state,
            1,
            RunEvent::Started {
                simulation_id: 7,
                context: "Backend: jvm".into(),
            },
        ));
        assert!(!dispatch_run_event(
            &mut state,
            1,
            RunEvent::Progress(RunProgress {
                normalized: 0.5,
                current_time: 5.0,
                end_time: 10.0,
                rows: 42,
            }),
        ));
        let task = &state.tasks[0];
        assert_eq!(task.simulation_id, Some(7));
        assert_eq!(task.context.as_deref(), Some("Backend: jvm"));
        assert_eq!(task.progress, 0.5);
        let live = task.live.as_ref().unwrap();
        assert_eq!(live.current_time, 5.0);
        assert_eq!(live.rows, 42);
        assert!(dispatch_run_event(
            &mut state,
            1,
            RunEvent::Failed("boom".into())
        ));
        assert!(matches!(state.tasks[0].status, TaskStatus::Failed(_)));
    }

    /// The live stats line reads like a status line: position, rows,
    /// throughput, elapsed.
    #[test]
    fn run_stats_format_reads_like_a_status_line() {
        let live = LiveStats {
            current_time: 5.0,
            end_time: 10.0,
            rows: 1234,
            started: Instant::now() - Duration::from_secs(2),
        };
        let stats = format_run_stats(&live);
        assert!(
            stats.starts_with("t 5.0 / 10.0 · 1234 rows · "),
            "stats: {stats}"
        );
        assert!(stats.contains("617 rows/s"), "stats: {stats}");
        assert!(stats.ends_with(" s"), "stats: {stats}");
    }

    #[test]
    fn model_time_formats_whole_and_fractional() {
        assert_eq!(format_model_time(10.0), "10.0");
        assert_eq!(format_model_time(0.0), "0.0");
        assert_eq!(format_model_time(0.5), "0.5000");
    }

    /// The statistics block reports the wall time split into compile and
    /// simulation: the total never reads ~0 (the old bug) and the parts add
    /// up exactly.
    #[test]
    fn run_details_report_the_split_wall_time() {
        let parameters = AppState::default().parameters;
        let details = run_details(
            &parameters,
            &default_backend().expect("the test declaration"),
            Instant::now() - Duration::from_millis(2000),
            Duration::from_millis(200),
            42,
        );
        assert!(details.starts_with("Backend: jvm\nCauchy:"), "{details}");
        assert!(details.contains("Rows: 42\nTime: "), "{details}");
        // "Time: {total} ms total (compile {compile} ms, simulation {sim} ms)"
        let time = details.lines().last().unwrap();
        let rest = time.strip_prefix("Time: ").unwrap();
        let (total, rest) = rest.split_once(" ms total (compile ").unwrap();
        let (compile, rest) = rest.split_once(" ms, simulation ").unwrap();
        let (simulation, suffix) = rest.split_once(" ms)").unwrap();
        assert_eq!(suffix, "", "{time}");
        let total: u128 = total.parse().unwrap();
        let compile: u128 = compile.parse().unwrap();
        let simulation: u128 = simulation.parse().unwrap();
        assert_eq!(compile, 200, "{time}");
        // The clock moved between the two reads: the total is at least the
        // 2 s the fake start is old, and the parts add up exactly.
        assert!(total >= 2000, "{time}");
        assert_eq!(simulation + compile, total, "{time}");
    }

    /// Compile diagnostics land on the project whose source produced them
    /// and nowhere else: switching tabs must not surface another model's
    /// rows, and the recorded source travels with them so the panel can
    /// flag them stale after an edit.
    #[test]
    fn compile_errors_scope_to_the_active_project() {
        let mut state = AppState::default();
        state
            .projects
            .push(Project::new_text(1, "one".into(), None, "first".into()));
        state
            .projects
            .push(Project::new_text(2, "two".into(), None, "second".into()));
        state.active = Some(1);
        let errors = vec![ErrorInfo {
            row: 1,
            position: 0,
            fragment_name: String::new(),
            message: "unknown token".into(),
        }];
        assert!(dispatch_run_event(
            &mut state,
            1,
            RunEvent::CompileErrors(errors.clone(), "second".into()),
        ));
        assert_eq!(state.projects[1].diagnostics, errors);
        assert_eq!(
            state.projects[1].diagnostics_source.as_deref(),
            Some("second")
        );
        assert!(state.projects[0].diagnostics.is_empty());
        assert_eq!(state.projects[0].diagnostics_source, None);
    }

    /// The problems panel's view: rows carry their source context, the
    /// filter narrows them without touching the count, and an edit after
    /// the check marks them stale instead of showing misleading rows.
    #[gpui_kit::test]
    fn problems_view_filters_rows_and_flags_stale_source(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (shell, cx) = cx.add_window_view(|window, cx| {
            ShellView::new(
                Vec::new(),
                Default::default(),
                default_backend(),
                window,
                cx,
            )
        });
        shell.update(cx, |shell, cx| {
            shell.state.update(cx, |state, cx| {
                state.push_text("one".into(), None, "alpha\nbeta".into(), cx);
                let project = state.active_mut().unwrap();
                project.diagnostics = vec![
                    ErrorInfo {
                        row: 2,
                        position: 0,
                        fragment_name: String::new(),
                        message: "unknown token at: '#'".into(),
                    },
                    ErrorInfo {
                        row: 1,
                        position: 2,
                        fragment_name: String::new(),
                        message: "missing semicolon".into(),
                    },
                ];
                project.diagnostics_source = Some("alpha\nbeta".into());
            });
        });
        // Fresh and unfiltered: both rows, in order, each with the source
        // line its position points at.
        let (rows, total, stale) = shell.read_with(cx, |shell, cx| shell.problems_view(cx));
        assert_eq!(total, 2);
        assert!(!stale);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].row, rows[0].col), (2, 0));
        assert_eq!(rows[0].context, "beta");
        assert_eq!(rows[1].context, "alpha");
        // The filter narrows the rows but not the count behind the badge.
        cx.update(|window, cx| {
            shell.update(cx, |shell, cx| {
                shell.problems_filter.update(cx, |input, cx| {
                    input.set_value("semicolon".to_string(), window, cx);
                });
            });
        });
        let (rows, total, stale) = shell.read_with(cx, |shell, cx| shell.problems_view(cx));
        assert_eq!(total, 2);
        assert!(!stale);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].message, "missing semicolon");
        // An edit after the check: the rows describe a buffer that no
        // longer exists, so the panel reports staleness instead.
        cx.update(|window, cx| {
            shell.update(cx, |shell, cx| {
                shell.state.update(cx, |state, cx| {
                    let editor = state.active().unwrap().editor.clone().unwrap();
                    editor.update(cx, |editor, cx| editor.insert("x", window, cx));
                });
            });
        });
        let (rows, total, stale) = shell.read_with(cx, |shell, cx| shell.problems_view(cx));
        assert_eq!(total, 2);
        assert!(stale);
        assert!(rows.is_empty());
    }

    /// The problems panel's click-to-jump: the caret lands on the
    /// diagnostic's position in the active project's editor.
    #[gpui_kit::test]
    fn jump_to_problem_places_the_caret(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (shell, cx) = cx.add_window_view(|window, cx| {
            ShellView::new(
                Vec::new(),
                Default::default(),
                default_backend(),
                window,
                cx,
            )
        });
        shell.update(cx, |shell, cx| {
            shell.state.update(cx, |state, cx| {
                state.push_text("one".into(), None, "alpha\nbeta".into(), cx);
                let project = state.active_mut().unwrap();
                project.diagnostics.push(ErrorInfo {
                    row: 2,
                    position: 1,
                    fragment_name: String::new(),
                    message: "unknown token".into(),
                });
                project.diagnostics_source = Some("alpha\nbeta".into());
            });
        });
        cx.update(|window, cx| {
            shell.update(cx, |shell, cx| {
                shell.jump_to_problem(2, 1, window, cx);
            });
        });
        let caret = shell.read_with(cx, |shell, cx| {
            shell
                .state
                .read(cx)
                .active()
                .and_then(|project| project.editor.clone())
                .map(|editor| {
                    let editor = editor.read(cx);
                    editor.text().offset_to_position(editor.cursor())
                })
        });
        // The caret lands on the diagnostic's position: row 2, column 1 of
        // "alpha\nbeta".
        assert_eq!(
            caret.map(|position| (position.line, position.character)),
            Some((1, 1))
        );
    }

    /// Regression guard for the editor-stretch bug: in the real shell the
    /// editor is nested under `h_flex().items_stretch()` and a
    /// `v_flex().flex_1()`, so this exercises the full height-propagation
    /// chain. The engine editor must fill the main area instead of shrinking
    /// to a content-height strip.
    #[gpui_kit::test]
    fn editor_fills_the_main_area_in_the_real_shell(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt;
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (shell, cx) = cx.add_window_view(|window, cx| {
            ShellView::new(
                Vec::new(),
                Default::default(),
                default_backend(),
                window,
                cx,
            )
        });
        shell.update(cx, |shell, cx| {
            shell.state.update(cx, |state, cx| {
                state.push_text("one".into(), None, "alpha\nbeta\ngamma\ndelta".into(), cx);
            });
        });
        cx.update(|window, cx| {
            window.render_frame(cx);
            let window_height = window.bounds().size.height.as_f32();
            // The settings panel's inputs also register an `input-state`, so a
            // bare `find` is ambiguous; the main-area editor is the match under
            // the multi-line `editor::Editor`.
            let editor = window
                .find_all("input-state")
                .into_iter()
                .find(|snapshot| format!("{:?}", snapshot.path()).contains("editor::Editor"))
                .expect("the main-area editor should render an `input-state`");
            let editor_height = editor.bounds().size.height.as_f32();
            println!(
                "DIAGNOSTIC window_height={} editor_height={} ratio={:.2}",
                window_height,
                editor_height,
                editor_height / window_height
            );
            assert!(
                editor_height > window_height * 0.3,
                "editor is {editor_height}px inside a {window_height}px window; it must \
                 fill the main area, not shrink to content height"
            );
        });
    }
}
