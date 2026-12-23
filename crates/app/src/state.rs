//! Shared application state: open projects, simulation parameters, the
//! per-project problems and task tracking. One owner for the shell's views;
//! commands mutate it through [`AppState`].

use std::{path::PathBuf, rc::Rc, sync::Arc, time::Instant};

use gpui_kit::base::input::EditorState;
use gpui_kit::{AnyWindowHandle, App, AppContext, Context, Entity};
use isma_domain::{
    blueprint::BlueprintModel,
    external::{lsp::LspClient, lsp_manager::LspProcessManager},
    models::ErrorInfo,
    simulation_parameters::SimulationParameters,
};

use crate::{
    blueprint_canvas::BlueprintCanvasView,
    highlighter::{ErrorGutter, diagnostics_for, error_rows, lisma_highlighter_factory},
};

/// One open project: a tab in the editor pane.
pub struct Project {
    pub id: usize,
    pub name: String,
    pub path: Option<PathBuf>,
    pub body: ProjectBody,
    /// Live editor buffer; the saved text in [`ProjectBody`] mirrors it on
    /// save so persistence keeps working without the entity.
    pub editor: Option<Entity<EditorState>>,
    /// The error-gutter provider marking diagnostic rows in the editor;
    /// kept here so the shell can update it when diagnostics change.
    pub gutter: Option<Rc<ErrorGutter>>,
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
            gutter: None,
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
            gutter: None,
            canvas: None,
            diagnostics: Vec::new(),
            diagnostics_source: None,
        }
    }
}

/// Creates the engine editor for a text project: the LISMA highlighter
/// factory (carrying the shared LSP session when there is one), the error
/// gutter collection and the initial text. `None` when the window handle
/// is gone or busy: a nested `window.update` fails while an action
/// dispatch runs inside one.
fn create_editor(
    lsp: Option<Arc<LspClient>>,
    doc_id: Option<String>,
    text: &str,
    gutter: Rc<ErrorGutter>,
    window: &AnyWindowHandle,
    cx: &mut App,
) -> Option<Entity<EditorState>> {
    window
        .clone()
        .update(cx, |_root, window, cx| {
            cx.new(|cx| {
                let mut state = EditorState::new(window, cx);
                state.set_highlighter_factory(lisma_highlighter_factory(lsp, doc_id), cx);
                state.set_highlighter("lisma", cx);
                state.create_line_decorations_collection(gutter, cx);
                state.set_value(text, window, cx);
                state
            })
        })
        .ok()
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
    /// The window hosting the engine editors: every text project's
    /// [`EditorState`] subscribes to window focus and activation, so it can
    /// only be created inside a window.
    window: Option<AnyWindowHandle>,
    next_id: usize,
}

impl AppState {
    pub fn new(
        methods: Vec<String>,
        local_config: crate::config::LocalConfig,
        window: Option<AnyWindowHandle>,
    ) -> Self {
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
            window,
            ..Default::default()
        }
    }

    fn next_id(&mut self) -> usize {
        self.next_id += 1;
        self.next_id
    }

    /// Pushes a text project and selects it; returns its id. The editor is
    /// created immediately when the window is free — otherwise the project
    /// lands editor-less and [`Self::spawn_text_editor`] retries on a later
    /// tick: the menu and key-binding dispatch runs inside a window update,
    /// where the nested `window.update` of the creation fails.
    pub fn push_text(
        &mut self,
        name: String,
        path: Option<PathBuf>,
        text: String,
        cx: &mut App,
    ) -> usize {
        let id = self.next_id();
        let (editor, gutter) = self.spawn_text_editor(path.as_ref(), &text, cx).unzip();
        let mut project = Project::new_text(id, name, path, text);
        project.gutter = gutter;
        project.editor = editor;
        self.projects.push(project);
        self.active = Some(self.projects.len() - 1);
        id
    }

    /// Creates the engine editor for a text project: the LISMA highlighter
    /// factory (carrying the shared LSP session when there is one), the
    /// error-gutter collection and the initial text. The LSP session starts
    /// lazily and is shared; without it (or for path-less projects)
    /// highlighting stays local, like the reference's best-effort path.
    ///
    /// `None` when there is no window handle or the window is busy — a
    /// nested `window.update` fails while an action dispatch runs inside
    /// one — in which case callers retry via [`Self::attach_text_editor`].
    pub fn spawn_text_editor(
        &mut self,
        path: Option<&PathBuf>,
        text: &str,
        cx: &mut App,
    ) -> Option<(Entity<EditorState>, Rc<ErrorGutter>)> {
        let lsp = self.lsp_client();
        let doc_id = path.map(|path| path.to_string_lossy().into_owned());
        let gutter = Rc::new(ErrorGutter::default());
        let window = self.window.as_ref()?;
        let editor = create_editor(lsp, doc_id, text, gutter.clone(), window, cx)?;
        Some((editor, gutter))
    }

    /// Attaches an editor created after the push (the window was busy at
    /// push time): the tab becomes editable and the gutter starts marking
    /// diagnostic rows.
    pub fn attach_text_editor(
        &mut self,
        id: usize,
        editor: Entity<EditorState>,
        gutter: Rc<ErrorGutter>,
    ) {
        if let Some(project) = self.projects.iter_mut().find(|project| project.id == id) {
            project.editor = Some(editor);
            project.gutter = Some(gutter);
        }
    }

    /// Projects the active project's compiler diagnostics onto its editor:
    /// red squiggles and gutter markers. Called right after Verify or Run
    /// updates the diagnostics. Rows whose recorded source no longer matches
    /// the buffer are skipped, mirroring the panel's staleness rule.
    pub fn sync_editor_diagnostics(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.active() else {
            return;
        };
        let Some(editor) = project.editor.clone() else {
            return;
        };
        let gutter = project.gutter.clone();
        let source = project.diagnostics_source.clone();
        let errors = project.diagnostics.clone();
        let live = editor.read(cx).text().to_string();
        let fresh = source.as_deref() == Some(live.as_str());
        editor.update(cx, |editor, cx| {
            // Compute first: `diagnostics_mut` borrows the editor mutably.
            let diagnostics = if fresh {
                diagnostics_for(editor.text(), &errors)
            } else {
                Vec::new()
            };
            if let Some(set) = editor.diagnostics_mut() {
                set.clear();
                set.extend(diagnostics);
            }
            cx.notify();
        });
        if let Some(gutter) = gutter {
            gutter.set_rows(if fresh {
                error_rows(&errors)
            } else {
                Vec::new()
            });
        }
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
            let text = project
                .editor
                .as_ref()
                .map(|editor| editor.read(cx).text().to_string());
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
