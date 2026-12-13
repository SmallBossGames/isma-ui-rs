//! The main window shell: menu bar, toolbar, editor tabs with the settings
//! panel beside them, the error list and the simulation process bar.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme,
    button::Button,
    collapsible::Collapsible,
    h_flex,
    label::Label,
    menu::AppMenuBar,
    popover::Popover,
    progress::Progress,
    scroll::ScrollableElement,
    tab::{Tab, TabBar},
    toolbar::Toolbar,
    v_flex,
};
use gpui_kit::{
    AnyWindowHandle, App, Bounds, ClickEvent, Context, Entity, IntoElement, Pixels, WeakEntity,
    Window, div, prelude::*, px,
};
use isma_domain::{
    blueprint::{BlueprintModel, to_lisma_text},
    external::{
        dtos::{CompilationError, RunSimulationParams},
        facade::SimulationServerFacade,
        launcher::CliLauncher,
    },
    lisma_text::LismaTextModel,
    models::ErrorInfo,
    preferences::Preferences,
    project::detect_kind,
    simulation_parameters::SimulationParameters,
};

use crate::{
    actions::*,
    prefs,
    settings_panel::SettingsPanel,
    state::{AppState, Project, Task, TaskStatus},
};

/// Events from the background simulation thread into the UI task.
enum RunEvent {
    CompileErrors(Vec<ErrorInfo>),
    Failed(String),
    Started(u64),
    Progress(f32),
    Finished(Result<(PathBuf, Vec<String>, String), String>),
}

/// Toolbar commands; the toolbar and the menu dispatch the same actions.
#[derive(Clone, Copy)]
enum Command {
    NewText,
    NewBlueprint,
    Open,
    Save,
    SaveAll,
    Cut,
    Copy,
    Paste,
    Verify,
    StoreSettings,
    LoadSettings,
}

pub struct ShellView {
    state: Entity<AppState>,
    menu_bar: Entity<AppMenuBar>,
    settings: Entity<SettingsPanel>,
    facade: Option<Arc<SimulationServerFacade>>,
    error_list_open: bool,
    #[allow(dead_code)]
    window: AnyWindowHandle,
    /// Last window geometry seen during render; persisted on exit.
    last_bounds: Option<Bounds<Pixels>>,
    last_maximized: bool,
}

impl ShellView {
    pub fn new(methods: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.new(|_| AppState::new(methods));
        let facade = CliLauncher::compiler()
            .and_then(|compiler| {
                CliLauncher::runner()
                    .map(|runner| Arc::new(SimulationServerFacade::new(compiler, runner)))
            })
            .ok();
        let settings = cx.new(|cx| SettingsPanel::new(state.clone(), window, cx));
        let shell = Self {
            state,
            menu_bar: AppMenuBar::new(cx),
            settings,
            facade,
            error_list_open: false,
            window: window.window_handle(),
            last_bounds: Some(window.bounds()),
            last_maximized: window.is_maximized(),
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
        self.state.update(cx, |state, cx| {
            state.push_text("New model".into(), None, String::new(), cx);
        });
        cx.notify();
    }

    fn new_blueprint(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.push_blueprint("New statechart".into(), None, BlueprintModel::empty(), cx);
        });
        cx.notify();
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        let _task = cx.spawn(async move |shell, cx| {
            let receiver = cx.update(|app| {
                app.prompt_for_paths(gpui_kit::PathPromptOptions {
                    multiple: true,
                    directories: false,
                    files: true,
                    prompt: None,
                })
            });
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths,
                _ => return,
            };
            let _ = shell.update(cx, |shell, cx| shell.ingest_paths(&paths, cx));
        });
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
    fn ingest_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        for path in paths {
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| path.to_string_lossy().to_string());
            let path = path.clone();
            self.state.update(cx, |state, cx| match detect_kind(&path) {
                Some(isma_domain::project::ProjectKind::Blueprint) => {
                    match BlueprintModel::from_json(&text) {
                        Ok(model) => state.push_blueprint(name, Some(path), model, cx),
                        Err(_) => state.push_text(name, Some(path), text, cx),
                    }
                }
                Some(isma_domain::project::ProjectKind::Legacy) => {
                    state.status_text = "Legacy .im files are no longer supported.".to_string();
                }
                _ => state.push_text(name, Some(path), text, cx),
            });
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
        let _task = cx.spawn(async move |shell, cx| {
            let receiver = cx.update(|app| {
                app.prompt_for_paths(gpui_kit::PathPromptOptions {
                    multiple: false,
                    directories: false,
                    files: true,
                    prompt: None,
                })
            });
            let path = match receiver.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                _ => None,
            };
            let Some(path) = path else { return };
            state.update(cx, |state, cx| {
                state.sync_editors(cx);
                if let Some(project) = state.active_mut() {
                    project.path = Some(path.clone());
                    write_project(project, &path);
                    state.status_text = format!("Saved {}", path.display());
                }
            });
            let _ = shell.update(cx, |_, cx| cx.notify());
        });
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

    /// Writes session state (open paths, window geometry) to preferences.
    /// Runs on exit and on window close so the next launch can restore it.
    fn persist_session(&self, cx: &App) {
        let paths: Vec<String> = self
            .state
            .read(cx)
            .projects
            .iter()
            .filter_map(|project| project.path.clone())
            .map(|path| path.to_string_lossy().to_string())
            .collect();
        let preferences_path = prefs::preferences_path();
        let mut preferences = Preferences::load(&preferences_path);
        preferences
            .default_files_preferences_model
            .last_opened_project_path = paths;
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
        let _task = cx.spawn(async move |shell, cx| {
            let outcome = loop {
                if let Ok(outcome) = rx.try_recv() {
                    break outcome;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
            };
            state.update(cx, |state, _| match outcome {
                Ok(result) => {
                    state.errors = result
                        .errors
                        .iter()
                        .map(|error| to_error_info(error, &model))
                        .collect();
                    state.status_text = if result.errors.is_empty() {
                        "Model verified".to_string()
                    } else {
                        format!("{} errors", result.errors.len())
                    };
                }
                Err(error) => {
                    state.errors.clear();
                    state.status_text = error.to_string();
                }
            });
            let _ = shell.update(cx, |_, cx| cx.notify());
        });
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
        let state = self.state.clone();
        let task_id = self.state.update(cx, |state, _| {
            state.is_running = true;
            state.status_text = "Compiling...".to_string();
            state.tasks.len() + 1
        });
        let (event_tx, event_rx) = std::sync::mpsc::channel::<RunEvent>();
        std::thread::spawn(move || {
            let compiled = match facade.compile_model(&model.full_text) {
                Ok(result) if result.errors.is_empty() => result,
                Ok(result) => {
                    let _ = event_tx.send(RunEvent::CompileErrors(
                        result
                            .errors
                            .iter()
                            .map(|error| to_error_info(error, &model))
                            .collect(),
                    ));
                    return;
                }
                Err(error) => {
                    let _ = event_tx.send(RunEvent::Failed(error.to_string()));
                    return;
                }
            };
            let params = run_params(&parameters, compiled.model_id);
            let simulation_id = match facade.run_simulation(&params) {
                Ok(id) => id,
                Err(error) => {
                    let _ = event_tx.send(RunEvent::Failed(error.to_string()));
                    return;
                }
            };
            let _ = event_tx.send(RunEvent::Started(simulation_id));
            let span = params.end_time - params.start_time;
            let progress_tx = event_tx.clone();
            facade.monitor_simulation(simulation_id, move |progress| {
                let normalized = if span > 0.0 {
                    ((progress.current_time - params.start_time) / span).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let _ = progress_tx.send(RunEvent::Progress(normalized as f32));
            });
            let started = Instant::now();
            let details = format!(
                "Cauchy: {}..{} step {}\nMethod: {} accuracy {} stable {}\nTime: {} ms",
                crate::settings_panel::format_number(parameters.cauchy_initials.start_time),
                crate::settings_panel::format_number(parameters.cauchy_initials.end_time),
                crate::settings_panel::format_number(parameters.cauchy_initials.initial_step),
                parameters.integration_method_parameters.selected_method,
                crate::settings_panel::format_number(
                    parameters.integration_method_parameters.accuracy
                ),
                parameters.integration_method_parameters.is_stable_in_use,
                started.elapsed().as_millis(),
            );
            let result = facade
                .download_result_to_cache(simulation_id)
                .map(|cached| (cached.file, cached.column_names, details))
                .map_err(|error| error.to_string());
            let _ = event_tx.send(RunEvent::Finished(result));
        });
        let _task = cx.spawn(async move |shell, cx| {
            loop {
                let mut done = false;
                while let Ok(event) = event_rx.try_recv() {
                    match event {
                        RunEvent::CompileErrors(errors) => {
                            state.update(cx, |state, _| {
                                state.errors = errors;
                                state.is_running = false;
                                state.status_text = "Compilation failed".to_string();
                            });
                            done = true;
                        }
                        RunEvent::Failed(message) => {
                            state.update(cx, |state, _| {
                                state.is_running = false;
                                state.status_text = message;
                            });
                            done = true;
                        }
                        RunEvent::Started(simulation_id) => {
                            state.update(cx, |state, _| {
                                state.tasks.push(Task {
                                    id: task_id,
                                    name: format!("Task #{task_id}"),
                                    progress: 0.0,
                                    simulation_id: Some(simulation_id),
                                    status: TaskStatus::InProgress,
                                });
                                state.status_text = "Running...".to_string();
                            });
                        }
                        RunEvent::Progress(progress) => {
                            state.update(cx, |state, _| {
                                if let Some(task) =
                                    state.tasks.iter_mut().find(|task| task.id == task_id)
                                {
                                    task.progress = progress;
                                }
                            });
                        }
                        RunEvent::Finished(result) => {
                            state.update(cx, |state, _| {
                                finish_task(state, task_id, result);
                                state.is_running = false;
                            });
                            done = true;
                        }
                    }
                }
                if done {
                    break;
                }
                let _ = shell.update(cx, |_, cx| cx.notify());
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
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

    fn remove_task(&mut self, task_id: usize, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, _| state.tasks.retain(|task| task.id != task_id));
        cx.notify();
    }

    fn completed_result(&self, task_id: usize, cx: &App) -> Option<(PathBuf, Vec<String>)> {
        self.state.read(cx).tasks.iter().find_map(|task| {
            (task.id == task_id)
                .then(|| match &task.status {
                    TaskStatus::Completed {
                        file, column_names, ..
                    } => (file.clone(), column_names.clone()),
                    _ => (PathBuf::new(), Vec::new()),
                })
                .filter(|(file, _)| !file.as_os_str().is_empty())
        })
    }

    fn export_task(&mut self, task_id: usize, cx: &mut Context<Self>) {
        let Some((file, column_names)) = self.completed_result(task_id, cx) else {
            return;
        };
        let _task = cx.spawn(async move |shell, cx| {
            let receiver = cx.update(|app| {
                app.prompt_for_paths(gpui_kit::PathPromptOptions {
                    multiple: false,
                    directories: false,
                    files: true,
                    prompt: None,
                })
            });
            let path = match receiver.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                _ => None,
            };
            let Some(path) = path else { return };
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
        });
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
        let grin = match CliLauncher::grin() {
            Ok(grin) => grin,
            Err(_) => {
                self.set_status(
                    format!(
                        "GrIn is not configured. Set {} to enable chart display.",
                        isma_domain::external::launcher::GRIN_ENV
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
        match grin.command(&args).spawn() {
            Ok(child) => {
                let _ = child;
                self.set_status("GrIn launched".into(), cx);
            }
            Err(error) => self.set_status(format!("GrIn launch failed: {error}"), cx),
        }
    }

    fn store_settings(&mut self, cx: &mut Context<Self>) {
        let parameters = self.state.read(cx).parameters.clone();
        let _task = cx.spawn(async move |_shell, cx| {
            let receiver = cx.update(|app| {
                app.prompt_for_paths(gpui_kit::PathPromptOptions {
                    multiple: false,
                    directories: false,
                    files: true,
                    prompt: None,
                })
            });
            let path = match receiver.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                _ => None,
            };
            let Some(path) = path else { return };
            if let Ok(text) = serde_json::to_string_pretty(&parameters) {
                let _ = std::fs::write(&path, text);
            }
        });
    }

    fn load_settings(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let _task = cx.spawn(async move |shell, cx| {
            let receiver = cx.update(|app| {
                app.prompt_for_paths(gpui_kit::PathPromptOptions {
                    multiple: false,
                    directories: false,
                    files: true,
                    prompt: None,
                })
            });
            let path = match receiver.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                _ => None,
            };
            let Some(path) = path else { return };
            let Ok(text) = std::fs::read_to_string(path) else {
                return;
            };
            let Ok(parameters) = serde_json::from_str::<SimulationParameters>(&text) else {
                return;
            };
            state.update(cx, |state, _| {
                state.parameters = parameters;
                state.settings_dirty = true;
                state.status_text = "Settings loaded".to_string();
            });
            let _ = shell.update(cx, |_, cx| cx.notify());
        });
    }

    // Helpers.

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
                    Command::Cut | Command::Copy | Command::Paste => {}
                    Command::Verify => this.verify(cx),
                    Command::StoreSettings => this.store_settings(cx),
                    Command::LoadSettings => this.load_settings(cx),
                });
            })
    }

    fn render_tool_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        Toolbar::new("tool-bar")
            .child(self.tool_button(
                "new-text",
                IconName::CirclePlus,
                "New Text",
                Command::NewText,
                cx,
            ))
            .child(self.tool_button(
                "new-blueprint",
                IconName::SquarePlus,
                "New Statechart",
                Command::NewBlueprint,
                cx,
            ))
            .child(self.tool_button("open", IconName::FolderOpen, "Open", Command::Open, cx))
            .child(self.tool_button("save", IconName::Save, "Save", Command::Save, cx))
            .child(self.tool_button(
                "save-all",
                IconName::Files,
                "Save All",
                Command::SaveAll,
                cx,
            ))
            .child(self.tool_button("cut", IconName::Scissors, "Cut", Command::Cut, cx))
            .child(self.tool_button("copy", IconName::Copy, "Copy", Command::Copy, cx))
            .child(self.tool_button("paste", IconName::Clipboard, "Paste", Command::Paste, cx))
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
                "Store Settings",
                Command::StoreSettings,
                cx,
            ))
            .child(self.tool_button(
                "load-settings",
                IconName::FolderOpen,
                "Load Settings",
                Command::LoadSettings,
                cx,
            ))
            .into_any_element()
    }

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
                        .map(|editor| editor.into_any_element())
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

    fn render_error_list(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let shell: WeakEntity<ShellView> = cx.entity().downgrade();
        let errors: Vec<ErrorInfo> = self.state.read(cx).errors.clone();
        Collapsible::new()
            .open(self.error_list_open)
            .child(
                Button::new("error-list-header")
                    .label("Error list")
                    .outline()
                    .compact()
                    .aria_expanded(self.error_list_open)
                    .on_click(move |_: &ClickEvent, _, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.error_list_open = !shell.error_list_open;
                            cx.notify();
                        });
                    }),
            )
            .content(
                v_flex()
                    .max_h(px(200.0))
                    .overflow_y_scrollbar()
                    .px_2()
                    .pb_2()
                    .when(errors.is_empty(), |this| {
                        this.child(Label::new("No errors").text_color(cx.theme().muted_foreground))
                    })
                    .children(errors.into_iter().map(|error| {
                        h_flex()
                            .gap_2()
                            .text_sm()
                            .child(Label::new(error.row.to_string()).w_10())
                            .child(Label::new(error.position.to_string()).w_12())
                            .child(Label::new(error.fragment_name.clone()).w_40())
                            .child(Label::new(error.message.clone()).flex_1())
                            .into_any_element()
                    })),
            )
            .into_any_element()
    }

    fn render_process_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let shell: WeakEntity<ShellView> = cx.entity().downgrade();
        let status = self.state.read(cx).status_text.clone();
        let progress = self
            .state
            .read(cx)
            .tasks
            .iter()
            .find_map(|task| match &task.status {
                TaskStatus::InProgress => Some(task.progress),
                _ => None,
            });
        h_flex()
            .items_center()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .px_2()
            .py_1()
            .child(
                Button::new("run")
                    .icon(IconName::Play)
                    .tooltip("Run")
                    .on_click(move |_: &ClickEvent, _, cx| {
                        let _ = shell.update(cx, |shell, cx| shell.run(cx));
                    }),
            )
            .child(Label::new(status).text_color(cx.theme().muted_foreground))
            .when_some(progress, |this, progress| {
                this.child(Progress::new("run-progress").value(progress).flex_1())
            })
            .child({
                let tasks_state = self.state.clone();
                let popover_shell: WeakEntity<ShellView> = cx.entity().downgrade();
                Popover::new("tasks-popover")
                    .trigger(
                        Button::new("tasks")
                            .icon(IconName::Inbox)
                            .tooltip("Tasks")
                            .outline()
                            .compact(),
                    )
                    .content(move |_, _, cx| {
                        let tasks = tasks_state.read(cx);
                        v_flex()
                            .gap_1()
                            .w(px(360.0))
                            .when(tasks.tasks.is_empty(), |this| {
                                this.child(
                                    Label::new("No tasks")
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground),
                                )
                            })
                            .children(
                                tasks
                                    .tasks
                                    .iter()
                                    .map(|task| task_row(task, &popover_shell, cx)),
                            )
                    })
            })
            .into_any_element()
    }
}

/// One row of the tasks popover: status-specific controls and details.
fn task_row(task: &Task, popover_shell: &WeakEntity<ShellView>, cx: &App) -> impl IntoElement {
    let id = task.id;
    let action_button =
        |label: &'static str, id_prefix: &'static str, popover_shell: &WeakEntity<ShellView>| {
            let shell = popover_shell.clone();
            Button::new((id_prefix, id))
                .label(label)
                .outline()
                .compact()
                .on_click(move |_: &ClickEvent, window, cx| {
                    let _ = shell.update(cx, |shell, cx| match id_prefix {
                        "abort-task" => shell.abort_task(id, cx),
                        "show-task" => shell.show_task(id, window, cx),
                        "export-task" => shell.export_task(id, cx),
                        _ => shell.remove_task(id, cx),
                    });
                })
        };
    let mut row = v_flex()
        .gap_1()
        .child(Label::new(task.name.clone()).text_sm());
    match &task.status {
        TaskStatus::InProgress => {
            row = row.child(
                h_flex()
                    .gap_2()
                    .child(
                        Progress::new(("task-progress", id))
                            .value(task.progress)
                            .flex_1(),
                    )
                    .child(action_button("Abort", "abort-task", popover_shell)),
            );
        }
        TaskStatus::Completed { details, .. } => {
            row = row
                .child(
                    Label::new(details.clone())
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(action_button("Show", "show-task", popover_shell))
                        .child(action_button("Export", "export-task", popover_shell))
                        .child(action_button("Remove", "remove-task", popover_shell)),
                );
        }
        TaskStatus::Failed(message) => {
            row = row
                .child(Label::new(message.clone()).text_sm())
                .child(action_button("Remove", "remove-task", popover_shell));
        }
    }
    row
}

fn run_params(parameters: &SimulationParameters, model_id: String) -> RunSimulationParams {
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

fn to_error_info(error: &CompilationError, model: &LismaTextModel) -> ErrorInfo {
    ErrorInfo {
        row: error.row,
        position: error.column,
        fragment_name: model.fragment_name_by_line(error.row).to_string(),
        message: error.message.clone(),
    }
}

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
    "Cannot resolve external tools. Set ISMA_COMPILER_CLI and ISMA_RUNNER_CLI."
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
        // Settings loaded externally: rebuild the panel so its inputs show the
        // new parameters (setting a value needs a window, which only render has).
        if self.state.read(cx).settings_dirty {
            self.state
                .update(cx, |state, _| state.settings_dirty = false);
            let state = self.state.clone();
            self.settings = cx.new(|cx| SettingsPanel::new(state, window, cx));
        }
        v_flex()
            .size_full()
            .child(div().w_full().h(px(30.0)).child(self.menu_bar.clone()))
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
                            .w(px(260.0))
                            .border_l_1()
                            .border_color(cx.theme().border)
                            .child(self.settings.clone()),
                    ),
            )
            .child(self.render_error_list(cx))
            .child(self.render_process_bar(cx))
            .into_any_element()
    }
}
#[cfg(test)]
mod tests {
    use gpui_kit::{IntoElement, TestAppContext, point, px, size};

    use super::ShellView;

    #[gpui_kit::test]
    fn shell_renders_a_frame(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (shell, context) =
            cx.add_window_view(|window, cx| ShellView::new(Vec::new(), window, cx));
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
        let (shell, cx) = cx.add_window_view(|window, cx| ShellView::new(Vec::new(), window, cx));
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            shell.update(cx, |shell, cx| shell.new_text(cx));
            window.draw(cx).clear(cx);
        });
        let projects = shell.read_with(cx, |shell, cx| shell.state.read(cx).projects.len());
        assert_eq!(projects, 1);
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
        let (shell, cx) = cx.add_window_view(|window, cx| ShellView::new(Vec::new(), window, cx));
        shell.update(cx, |shell, cx| {
            shell.restore_session(std::slice::from_ref(&path), cx)
        });
        let projects = shell.read_with(cx, |shell, cx| shell.state.read(cx).projects.len());
        assert_eq!(projects, 1);
        std::fs::remove_file(&path).ok();
    }
}
