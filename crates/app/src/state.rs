//! Shared application state: open projects, simulation parameters, the
//! per-project problems and task tracking. One owner for the shell's views;
//! commands mutate it through [`AppState`].

use std::{path::PathBuf, sync::Arc, time::Instant};

use gpui_kit::{App, AppContext, Entity};
use isma_domain::{
    blueprint::BlueprintModel,
    external::{lsp::LspClient, lsp_manager::LspProcessManager},
    models::ErrorInfo,
    simulation_parameters::SimulationParameters,
};

use crate::{blueprint_canvas::BlueprintCanvasView, editor::TextView};

/// One open project: a tab in the editor pane.
pub struct Project {
    pub id: usize,
    pub name: String,
    pub path: Option<PathBuf>,
    pub body: ProjectBody,
    /// Live editor buffer; the saved text in [`ProjectBody`] mirrors it on
    /// save so persistence keeps working without the entity.
    pub editor: Option<Entity<TextView>>,
    /// Live statechart canvas; the saved model in [`ProjectBody`] mirrors it
    /// on save.
    pub canvas: Option<Entity<BlueprintCanvasView>>,
    /// Compiler diagnostics of this project's last Verify or Run, scoped to
    /// the project so they never surface on another tab.
    pub diagnostics: Vec<ErrorInfo>,
    /// The source text the diagnostics were computed from. The problems
    /// panel shows them only while the project's current source still
    /// matches: after an edit the recorded rows no longer describe the
    /// buffer, so the panel reports staleness instead of misleading rows.
    pub diagnostics_source: Option<String>,
}

pub enum ProjectBody {
    Text(String),
    Blueprint(BlueprintModel),
}

impl Project {
    pub fn new_text(id: usize, name: String, path: Option<PathBuf>, text: String) -> Self {
        Self {
            id,
            name,
            path,
            body: ProjectBody::Text(text),
            editor: None,
            canvas: None,
            diagnostics: Vec::new(),
            diagnostics_source: None,
        }
    }

    pub fn new_blueprint(
        id: usize,
        name: String,
        path: Option<PathBuf>,
        model: BlueprintModel,
    ) -> Self {
        Self {
            id,
            name,
            path,
            body: ProjectBody::Blueprint(model),
            editor: None,
            canvas: None,
            diagnostics: Vec::new(),
            diagnostics_source: None,
        }
    }
}

/// Live observability stats of an in-progress run, refreshed by progress
/// events: where the simulation is in model time, how much it has streamed,
/// and when the run started (wall clock, for the elapsed display).
#[derive(Clone)]
pub struct LiveStats {
    pub current_time: f64,
    pub end_time: f64,
    pub rows: u64,
    pub started: Instant,
}

/// One tracked simulation task: the reference's tasks popover entries.
#[derive(Clone)]
pub struct Task {
    pub id: usize,
    pub progress: f32,
    /// Runner simulation id, set once the run starts; `None` while compiling.
    pub simulation_id: Option<u64>,
    pub status: TaskStatus,
    /// Whether the completed task's statistics block is expanded.
    pub details_open: bool,
    /// Live run stats, present from task creation (the compile phase counts
    /// too) until the run ends.
    pub live: Option<LiveStats>,
    /// Run context snapshot (backend, method, range, model path) for the
    /// full-error dialog; set once the simulation starts.
    pub context: Option<String>,
}

#[derive(Clone)]
pub enum TaskStatus {
    InProgress,
    Completed {
        file: PathBuf,
        column_names: Vec<String>,
        details: String,
    },
    Failed(String),
}

#[derive(Default)]
pub struct AppState {
    pub projects: Vec<Project>,
    pub active: Option<usize>,
    pub parameters: SimulationParameters,
    /// Integration method names from the runner's `--list-methods`.
    pub methods: Vec<String>,
    pub tasks: Vec<Task>,
    /// Controlled open state of the tasks popover (the status bar can open
    /// it from the failure indicator).
    pub tasks_open: bool,
    pub is_running: bool,
    pub status_text: String,
    /// Set when parameters change outside the settings panel (settings
    /// load); the shell rebuilds the panel on the next frame, since setting
    /// an input value needs a window.
    pub settings_dirty: bool,
    /// Lazily started LSP session for server-driven editor highlighting.
    lsp: Option<Arc<LspClient>>,
    lsp_manager: Option<LspProcessManager>,
    /// Machine-local tool paths; the LSP session resolves through these.
    local_config: crate::config::LocalConfig,
    next_id: usize,
}

impl AppState {
    pub fn new(methods: Vec<String>, local_config: crate::config::LocalConfig) -> Self {
        let mut parameters = SimulationParameters::default();
        // The references start on the first method the runner offers; an
        // empty selection would leave the settings select on its placeholder.
        if parameters
            .integration_method_parameters
            .selected_method
            .is_empty()
            && let Some(first) = methods.first()
        {
            parameters.integration_method_parameters.selected_method = first.clone();
        }
        Self {
            methods,
            parameters,
            local_config,
            ..Default::default()
        }
    }

    fn next_id(&mut self) -> usize {
        self.next_id += 1;
        self.next_id
    }

    pub fn push_text(&mut self, name: String, path: Option<PathBuf>, text: String, cx: &mut App) {
        let id = self.next_id();
        let editor = cx.new(|cx| TextView::new(&text, cx));
        let mut project = Project::new_text(id, name, path, text);
        if let (Some(client), Some(path)) = (self.lsp_client(), project.path.clone()) {
            editor.update(cx, |editor, cx| {
                editor.attach_lsp(client, path.to_string_lossy().into_owned(), cx);
            });
        }
        project.editor = Some(editor);
        self.projects.push(project);
        self.active = Some(self.projects.len() - 1);
    }

    /// The shared LSP session, started on first use; `None` when the
    /// configured script is missing or fails to start (highlighting then
    /// stays local, like the reference's best-effort path).
    fn lsp_client(&mut self) -> Option<Arc<LspClient>> {
        if self.lsp.is_none()
            && let Ok(launcher) = self.local_config.lsp()
        {
            let manager = LspProcessManager::new(launcher);
            if let Ok(transport) = manager.start() {
                self.lsp_manager = Some(manager);
                self.lsp = Some(Arc::new(LspClient::new(transport)));
            }
        }
        self.lsp.clone()
    }

    /// Stops the LSP session; called when the window closes.
    pub fn stop_lsp(&mut self) {
        if let Some(manager) = self.lsp_manager.take() {
            manager.stop();
        }
        self.lsp = None;
    }

    /// Blueprint tabs open the statechart canvas.
    pub fn push_blueprint(
        &mut self,
        name: String,
        path: Option<PathBuf>,
        model: BlueprintModel,
        cx: &mut App,
    ) {
        let id = self.next_id();
        let mut project = Project::new_blueprint(id, name, path, model.clone());
        project.canvas = Some(cx.new(|cx| BlueprintCanvasView::new(model, cx)));
        self.projects.push(project);
        self.active = Some(self.projects.len() - 1);
    }

    /// Pulls live editor and canvas state into the saved slots before
    /// writing.
    pub fn sync_editors(&mut self, cx: &App) {
        for project in &mut self.projects {
            let text = project.editor.as_ref().map(|editor| editor.read(cx).text());
            if let (Some(text), ProjectBody::Text(slot)) = (text, &mut project.body) {
                *slot = text;
            }
            if let Some(canvas) = &project.canvas {
                let model = canvas.read(cx).model().clone();
                if let ProjectBody::Blueprint(slot) = &mut project.body {
                    *slot = model;
                }
            }
        }
    }

    pub fn active(&self) -> Option<&Project> {
        self.active.and_then(|index| self.projects.get(index))
    }

    pub fn active_mut(&mut self) -> Option<&mut Project> {
        self.active.and_then(|index| self.projects.get_mut(index))
    }

    pub fn select(&mut self, index: usize) {
        if index < self.projects.len() {
            self.active = Some(index);
        }
    }

    pub fn remove(&mut self, index: usize) {
        if index >= self.projects.len() {
            return;
        }
        self.projects.remove(index);
        self.active = match self.projects.is_empty() {
            true => None,
            false => Some(index.min(self.projects.len() - 1)),
        };
    }
}
