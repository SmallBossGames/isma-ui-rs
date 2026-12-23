//! The blueprint (statechart) canvas: states drawn as boxes at their saved
//! canvas positions, transitions drawn as arrows, states draggable to new
//! positions. Double-clicking a state (or a loop arrow) opens a text editor
//! tab bound to its body, like the reference `IsmaBlueprintEditor`.
//!
//! Vocabulary: a *box* is the visual (the painted state rectangle), a
//! *state* the model entity.

use gpui_kit::component::{
    ActiveTheme, Theme,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Editor, Input, InputState},
    label::Label,
    scroll::ScrollableElement,
    v_flex,
};
use gpui_kit::{
    Context, Entity, Focusable, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Render, Size, Subscription, TestSupportExt, WeakEntity,
    assets::IconName, base::ElementExt, base::input::EditorState, div, prelude::*, px, relative,
    size,
};
use isma_domain::blueprint::{
    BlueprintLoopTransaction, BlueprintModel, BlueprintState, BlueprintTransaction,
};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::highlighter::lisma_highlighter_factory;

/// Canvas interaction mode, mirroring the reference `EditorMode`: idle, the
/// two-click transition builder, and the two removal modes.
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasMode {
    Idle,
    AddTransition(Vec<String>),
    RemoveState,
    RemoveTransition,
}

/// Reference `DEFAULT_STATE_WIDTH` / `DEFAULT_STATE_HEIGHT`.
const BOX_W: f32 = 110.0;
const BOX_H: f32 = 65.0;
/// Canvas margins around the outermost state box.
const MARGIN: f32 = 240.0;
/// Reference `ClickDisambiguator.clickDelay`: a single click only starts the
/// rename after this delay, so a second click can turn it into "open editor".
const SINGLE_CLICK_DELAY: Duration = Duration::from_millis(200);

/// Perpendicular shift of every transition line (reference
/// `ARROW_LINE_OFFSET`), so antiparallel transitions separate to opposite
/// sides instead of stacking on one segment.
const ARROW_LINE_OFFSET: f64 = 10.0;
/// Predicate label shift from the line midpoint (reference
/// `ARROW_TEXT_X_OFFSET` / `ARROW_TEXT_Y_OFFSET`).
const ARROW_LABEL_X_OFFSET: f64 = 75.0;
const ARROW_LABEL_Y_OFFSET: f64 = 50.0;

/// Hit radius around a drawn transition line.
const TRANSITION_HIT_RADIUS: f64 = 8.0;
/// Width of every painted line: transition edges and loop arcs.
const LINE_WIDTH: Pixels = px(1.5);
/// Arrowhead length and half-width.
const ARROW_HEAD_LENGTH: f64 = 10.0;
const ARROW_HEAD_HALF_WIDTH: f64 = 4.5;
/// Pointer travel past this distance mid-drag marks it a drag, not a click.
const DRAG_SLOP: f64 = 4.0;
/// Smallest canvas size; it grows with the state positions.
const MIN_CANVAS_WIDTH: f32 = 800.0;
const MIN_CANVAS_HEIGHT: f32 = 600.0;
/// Transition editor popover: width, drop below the line midpoint, padding,
/// and corner radius.
const TRANSITION_EDITOR_WIDTH: f32 = 300.0;
const TRANSITION_EDITOR_DROP: f32 = 10.0;
const TRANSITION_EDITOR_PADDING: Pixels = px(10.0);
const TRANSITION_EDITOR_RADIUS: Pixels = px(5.0);
/// Transition label shift from its anchor.
const LABEL_X_SHIFT: f64 = -20.0;
const LABEL_Y_SHIFT: f64 = -10.0;
/// Where a newly added state spawns.
const NEW_STATE_X: f64 = 10.0;
const NEW_STATE_Y: f64 = 200.0;

/// One painted transition edge: trimmed endpoints plus the selected flag.
struct TransitionEdge {
    from: (f64, f64),
    to: (f64, f64),
    selected: bool,
}

/// Loop-arc shape: the arc leaves the top-edge centre of the box, bulges
/// right and up by `LOOP_ARC_RISE`, and ends `LOOP_ARC_END_DX` to the right.
/// Painting and hit testing share one [`LoopArc`], so the hit region covers
/// the drawn arc.
const LOOP_ARC_CP1_DX: f64 = 60.0;
const LOOP_ARC_CP2_DX: f64 = 40.0;
const LOOP_ARC_RISE: f64 = 60.0;
const LOOP_ARC_END_DX: f64 = 90.0;
/// Hit radius around the arc's sampled curve.
const LOOP_ARC_HIT_RADIUS: f64 = 45.0;
/// Segments the arc is sampled into for the hit test.
const LOOP_ARC_HIT_SAMPLES: usize = 12;

/// One painted loop arc: the cubic bezier leaving the box's top edge.
struct LoopArc {
    start: (f64, f64),
    cp1: (f64, f64),
    cp2: (f64, f64),
    end: (f64, f64),
}

/// Body editor opened by a double click, bound to its target's text.
#[derive(Debug, Clone)]
enum EditorTarget {
    State(String),
    Loop(usize),
}

struct CanvasEditorTab {
    key: String,
    title: String,
    editor: Entity<EditorState>,
}

pub struct BlueprintCanvasView {
    model: BlueprintModel,
    weak: WeakEntity<Self>,
    /// State being dragged: its name.
    dragging: Option<String>,
    /// Pointer position and state position when the drag started.
    drag_origin: Option<(f64, f64)>,
    drag_from: Option<(f64, f64)>,
    /// Whether the pointer travelled past the click threshold mid-drag.
    drag_moved: bool,
    /// Window-space origin of the canvas space, refreshed at every prepaint;
    /// mouse events arrive in window coordinates.
    canvas_origin: Rc<Cell<Option<Point<Pixels>>>>,
    mode: CanvasMode,
    /// Name the state being inline-renamed currently carries.
    renaming: Option<String>,
    rename_input: Option<Entity<InputState>>,
    /// Open transition editor: transaction index with its alias/predicate inputs.
    transition_editor: Option<(usize, Entity<InputState>, Entity<InputState>)>,
    /// Input observers stay registered while the view lives.
    observers: Vec<Subscription>,
    /// Observers of the open transition editor; dropped when it closes so stale
    /// ones cannot write into a different transaction.
    transition_editor_subs: Vec<Subscription>,
    /// Observer of the inline rename input, replaced on every rename.
    rename_sub: Option<Subscription>,
    /// Set when a rename input just appeared; the next render focuses it.
    rename_focus_pending: bool,
    /// State whose single click is waiting out the disambiguation delay.
    pending_single: Option<(String, Entity<InputState>)>,
    /// Inner editor tabs (reference `openEditorTab`); `active_tab == 0` is
    /// the diagram itself.
    editor_tabs: Vec<CanvasEditorTab>,
    active_tab: usize,
}

impl BlueprintCanvasView {
    pub fn new(model: BlueprintModel, cx: &mut Context<Self>) -> Self {
        Self {
            model,
            weak: cx.entity().downgrade(),
            dragging: None,
            drag_origin: None,
            drag_from: None,
            drag_moved: false,
            canvas_origin: Rc::new(Cell::new(None)),
            mode: CanvasMode::Idle,
            renaming: None,
            rename_input: None,
            rename_focus_pending: false,
            transition_editor: None,
            observers: Vec::new(),
            transition_editor_subs: Vec::new(),
            rename_sub: None,
            pending_single: None,
            editor_tabs: Vec::new(),
            active_tab: 0,
        }
    }

    pub fn model(&self) -> &BlueprintModel {
        &self.model
    }

    fn is_user_state(&self, name: &str) -> bool {
        self.model.states.iter().any(|state| state.name == name)
    }

    /// Next free default name ("State 1", "State 2", ...), like the
    /// reference's name monitor.
    fn next_default_name(&self) -> String {
        let mut counter = 1;
        while self
            .states()
            .any(|state| state.name == format!("State {counter}"))
        {
            counter += 1;
        }
        format!("State {counter}")
    }

    pub fn add_state(&mut self, cx: &mut Context<Self>) {
        self.mode = CanvasMode::Idle;
        let name = self.next_default_name();
        self.model.states.push(BlueprintState {
            canvas_position_x: NEW_STATE_X,
            canvas_position_y: NEW_STATE_Y,
            name,
            text: String::new(),
        });
        cx.notify();
    }

    /// Toggles a mode on; clicking the active mode's button again returns to
    /// idle, which re-arms the transition builder with an empty selection.
    fn toggle_mode(&mut self, next: CanvasMode, cx: &mut Context<Self>) {
        let active = std::mem::discriminant(&self.mode) == std::mem::discriminant(&next);
        self.mode = if active { CanvasMode::Idle } else { next };
        cx.notify();
    }

    /// State clicks routed through the active mode; idle clicks keep the
    /// drag/rename behaviour handled in the view.
    fn handle_state_click(&mut self, name: &str, cx: &mut Context<Self>) {
        match self.mode.clone() {
            CanvasMode::AddTransition(mut selected) => {
                if !self.is_user_state(name) {
                    return;
                }
                selected.push(name.to_string());
                if selected.len() < 2 {
                    self.mode = CanvasMode::AddTransition(selected);
                    cx.notify();
                    return;
                }
                let (start, end) = (selected[0].clone(), selected[1].clone());
                if start == end {
                    self.add_loop(&start);
                } else {
                    self.add_transaction(&start, &end);
                }
                self.mode = CanvasMode::Idle;
                cx.notify();
            }
            CanvasMode::RemoveState => {
                if self.is_user_state(name) {
                    self.remove_state(name);
                    cx.notify();
                }
            }
            CanvasMode::RemoveTransition | CanvasMode::Idle => {}
        }
    }

    fn add_transaction(&mut self, start: &str, end: &str) {
        let exists = self
            .model
            .transactions
            .iter()
            .any(|t| t.start_state_name == start && t.end_state_name == end);
        if exists {
            return;
        }
        self.model.transactions.push(BlueprintTransaction {
            start_state_name: start.to_string(),
            end_state_name: end.to_string(),
            predicate: String::new(),
            alias: String::new(),
        });
    }

    fn add_loop(&mut self, state: &str) {
        let exists = self
            .model
            .loop_transactions
            .iter()
            .any(|loop_tx| loop_tx.state_name == state);
        if exists {
            return;
        }
        self.model.loop_transactions.push(BlueprintLoopTransaction {
            state_name: state.to_string(),
            predicate: String::new(),
            alias: String::new(),
            text: String::new(),
        });
    }

    /// Removes a user state together with every reference to it. Main and
    /// init are not in `states`, so they cannot be removed.
    fn remove_state(&mut self, name: &str) {
        self.model.states.retain(|state| state.name != name);
        self.model
            .transactions
            .retain(|t| t.start_state_name != name && t.end_state_name != name);
        self.model
            .loop_transactions
            .retain(|loop_tx| loop_tx.state_name != name);
        self.transition_editor = None;
        self.transition_editor_subs.clear();
    }

    /// Renames a user state and cascades the new name into every reference,
    /// rejecting empty or duplicate names like the reference's monitor.
    fn rename_state(&mut self, old: &str, new: &str) {
        if new.is_empty()
            || new == old
            || self.is_user_state(new)
            || new == self.model.main.name
            || new == self.model.init.name
        {
            return;
        }
        if let Some(state) = self.model.states.iter_mut().find(|s| s.name == old) {
            state.name = new.to_string();
        }
        for transaction in &mut self.model.transactions {
            if transaction.start_state_name == old {
                transaction.start_state_name = new.to_string();
            }
            if transaction.end_state_name == old {
                transaction.end_state_name = new.to_string();
            }
        }
        for loop_tx in &mut self.model.loop_transactions {
            if loop_tx.state_name == old {
                loop_tx.state_name = new.to_string();
            }
        }
    }

    fn stop_rename(&mut self, cx: &mut Context<Self>) {
        if self.renaming.take().is_some() {
            self.rename_input = None;
            cx.notify();
        }
    }

    /// Arms a single click and starts the rename after the reference's
    /// disambiguation delay; a second click cancels it by opening the editor.
    fn arm_single_click(
        &mut self,
        name: String,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_user_state(&name) {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |input, cx| input.set_value(name.clone(), window, cx));
        self.pending_single = Some((name.clone(), input));
        cx.spawn(async move |view, cx| {
            let timer = cx.update(|app| app.background_executor().timer(SINGLE_CLICK_DELAY));
            timer.await;
            let _ = view.update(cx, |view, cx| {
                // On a mismatch a newer arm replaced this one; it survives
                // untouched for its own timer to resolve.
                if view
                    .pending_single
                    .as_ref()
                    .is_some_and(|(pending_name, _)| *pending_name == name)
                    && let Some((_, input)) = view.pending_single.take()
                {
                    view.begin_rename(name, input, cx);
                }
            });
        })
        .detach();
    }

    fn begin_rename(&mut self, name: String, input: Entity<InputState>, cx: &mut Context<Self>) {
        let input_for_obs = input.clone();
        // The observer runs with this view already leased (gpui invokes
        // observers through `Context<Self>`), so it must work on the view it
        // is handed instead of leasing the same entity again.
        let subscription = cx.observe(&input.clone(), move |view, _event, cx| {
            let value = input_for_obs.read_with(cx, |input, _| input.value().to_string());
            if value.is_empty() {
                return;
            }
            if let Some(current) = view.renaming.clone() {
                if current != value {
                    view.rename_state(&current, &value);
                }
                view.renaming = Some(value);
            }
            cx.notify();
        });
        self.rename_sub = Some(subscription);
        self.renaming = Some(name);
        self.rename_input = Some(input);
        self.rename_focus_pending = true;
        cx.notify();
    }

    /// Opens (or focuses) an inner editor tab bound to `text`, mirroring the
    /// reference's `openEditorTab`; `active_tab == 0` is the diagram itself.
    /// The editor is built from the caller's window: it subscribes to that
    /// window for focus and activation, and a nested window update is
    /// rejected while an event dispatches, so the window must come from the
    /// event handler rather than a handle lookup.
    fn open_editor_tab(
        &mut self,
        key: String,
        title: String,
        text: String,
        target: EditorTarget,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.editor_tabs.iter().position(|tab| tab.key == key) {
            self.active_tab = index + 1;
            cx.notify();
            return;
        }
        // The canvas editors have no LSP session: local tokenizer only,
        // like before the migration.
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx);
            state.set_highlighter_factory(lisma_highlighter_factory(None, None), cx);
            state.set_highlighter("lisma", cx);
            state.set_value(text, window, cx);
            state
        });
        self.observe_editor(&editor, target, cx);
        self.editor_tabs
            .push(CanvasEditorTab { key, title, editor });
        self.active_tab = self.editor_tabs.len();
        cx.notify();
    }

    /// Double click on a state: focus or open its body editor tab, mirroring
    /// `IsmaBlueprintViewModel.handleStateDoubleClick` -> `openStateEditorTab`.
    fn open_state_editor_tab(
        &mut self,
        name: &str,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = self
            .states()
            .find(|state| state.name == name)
            .map(|state| state.text.clone())
        else {
            return;
        };
        self.open_editor_tab(
            format!("state:{name}"),
            name.to_string(),
            text,
            EditorTarget::State(name.to_string()),
            window,
            cx,
        );
    }

    /// Double click on a loop arrowhead: the "<state> (loop)" editor tab.
    fn open_loop_editor_tab(
        &mut self,
        index: usize,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(loop_tx) = self.model.loop_transactions.get(index) else {
            return;
        };
        let title = format!("{} (loop)", loop_tx.state_name);
        self.open_editor_tab(
            format!("loop:{index}"),
            title,
            loop_tx.text.clone(),
            EditorTarget::Loop(index),
            window,
            cx,
        );
    }

    fn close_editor_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.editor_tabs.len() {
            return;
        }
        self.editor_tabs.remove(index);
        self.active_tab = self.active_tab.min(self.editor_tabs.len());
        cx.notify();
    }

    /// Writes editor edits back to the model, like the reference's
    /// bidirectional text binding.
    fn observe_editor(
        &mut self,
        editor: &Entity<EditorState>,
        target: EditorTarget,
        cx: &mut Context<Self>,
    ) {
        let editor_for_obs = editor.clone();
        let subscription = cx.observe(editor, move |view, _event, cx| {
            let text = editor_for_obs.read_with(cx, |editor, _| editor.text().to_string());
            let changed = match &target {
                EditorTarget::State(name) => view
                    .model
                    .states
                    .iter_mut()
                    .find(|state| state.name == *name)
                    .is_some_and(|state| {
                        if state.text == text {
                            false
                        } else {
                            state.text = text.clone();
                            true
                        }
                    }),
                EditorTarget::Loop(index) => view
                    .model
                    .loop_transactions
                    .get_mut(*index)
                    .is_some_and(|loop_tx| {
                        if loop_tx.text == text {
                            false
                        } else {
                            loop_tx.text = text.clone();
                            true
                        }
                    }),
            };
            if changed {
                cx.notify();
            }
        });
        self.observers.push(subscription);
    }

    fn open_transition_editor(
        &mut self,
        index: usize,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(transaction) = self.model.transactions.get(index) else {
            return;
        };
        let alias = cx.new(|cx| InputState::new(window, cx));
        let predicate = cx.new(|cx| InputState::new(window, cx));
        let (alias_value, predicate_value) =
            (transaction.alias.clone(), transaction.predicate.clone());
        alias.update(cx, |input, cx| input.set_value(alias_value, window, cx));
        predicate.update(cx, |input, cx| input.set_value(predicate_value, window, cx));
        // The popover is an editor, so opening it parks the caret in the
        // first field; Escape then dismisses it while typing.
        alias.update(cx, |input, cx| input.focus_handle(cx).focus(window, cx));
        let target_index = index;
        let alias_for_obs = alias.clone();
        let predicate_for_obs = predicate.clone();
        // As in `start_rename`: observers arrive with this view already
        // leased. Each writes only while its own transaction is open, and
        // dies with the editor instead of piling up.
        let alias_subscription = cx.observe(&alias, move |view, _event, cx| {
            if view.transition_editor_open_index() == Some(target_index) {
                let value = alias_for_obs.read_with(cx, |input, _| input.value().to_string());
                view.model.transactions[target_index].alias = value;
                cx.notify();
            }
        });
        let predicate_subscription = cx.observe(&predicate, move |view, _event, cx| {
            if view.transition_editor_open_index() == Some(target_index) {
                let value = predicate_for_obs.read_with(cx, |input, _| input.value().to_string());
                view.model.transactions[target_index].predicate = value;
                cx.notify();
            }
        });
        self.transition_editor_subs.clear();
        self.transition_editor_subs.push(alias_subscription);
        self.transition_editor_subs.push(predicate_subscription);
        self.transition_editor = Some((index, alias, predicate));
        cx.notify();
    }

    fn close_transition_editor(&mut self, cx: &mut Context<Self>) {
        if self.transition_editor.take().is_some() {
            self.transition_editor_subs.clear();
            cx.notify();
        }
    }

    /// Index of the transition whose editor popover is open, if any.
    fn transition_editor_open_index(&self) -> Option<usize> {
        self.transition_editor.as_ref().map(|(index, _, _)| *index)
    }

    /// True when the point falls inside a state box: boxes sit over the
    /// arrow layer and take priority for clicks.
    fn point_in_state(&self, point: (f64, f64)) -> bool {
        self.states().any(|state| {
            let Some((center_x, center_y)) = self.center(&state.name) else {
                return false;
            };
            (point.0 - center_x).abs() <= BOX_W as f64 / 2.0
                && (point.1 - center_y).abs() <= BOX_H as f64 / 2.0
        })
    }

    /// Endpoints of every drawn transaction edge.
    #[cfg(test)]
    fn edge_segments(&self) -> Vec<((f64, f64), (f64, f64))> {
        (0..self.model.transactions.len())
            .filter_map(|index| self.transition_segment(index))
            .collect()
    }

    /// The drawn segment of transition `index`: the centre line shifted
    /// perpendicular by [`arrow_offset`], trimmed to the state boxes.
    fn transition_segment(&self, index: usize) -> Option<((f64, f64), (f64, f64))> {
        let transaction = self.model.transactions.get(index)?;
        let start = self.center(&transaction.start_state_name)?;
        let end = self.center(&transaction.end_state_name)?;
        let (ox, oy) = arrow_offset(end.0 - start.0, end.1 - start.1);
        let from = (start.0 + ox, start.1 + oy);
        let dir = (end.0 - start.0, end.1 - start.1);
        let t_exit = box_exit_t(start, from, dir);
        let t_entry = box_entry_t(end, from, dir);
        if t_exit >= t_entry {
            // Boxes overlap or the line misses them: keep the raw segment.
            return Some((from, (end.0 + ox, end.1 + oy)));
        }
        Some((
            (from.0 + t_exit * dir.0, from.1 + t_exit * dir.1),
            (from.0 + t_entry * dir.0, from.1 + t_entry * dir.1),
        ))
    }

    fn transition_hit(&self, point: (f64, f64)) -> Option<usize> {
        (0..self.model.transactions.len()).find_map(|index| {
            let (from, to) = self.transition_segment(index)?;
            (point_segment_distance(point, from, to) < TRANSITION_HIT_RADIUS).then_some(index)
        })
    }

    fn loop_hit(&self, point: (f64, f64)) -> Option<usize> {
        self.model
            .loop_transactions
            .iter()
            .enumerate()
            .find_map(|(index, loop_tx)| {
                // The loop arc leaves the top edge of the box; hit-test the
                // drawn arc itself.
                let arc = loop_arc(self.center(&loop_tx.state_name)?);
                arc_hit(&arc, point, LOOP_ARC_HIT_RADIUS).then_some(index)
            })
    }

    /// Mouse events carry window coordinates while the canvas paints in its
    /// own space; convert with the origin captured at the last prepaint.
    fn canvas_point(&self, position: Point<Pixels>) -> Option<(f64, f64)> {
        let origin = self.canvas_origin.get()?;
        Some((
            f64::from(position.x) - f64::from(origin.x),
            f64::from(position.y) - f64::from(origin.y),
        ))
    }

    /// Ends an in-flight drag — or clears any drag state left behind by a
    /// release the canvas never saw — without the click behaviour of a
    /// release inside the canvas. The only place drag state is cleared.
    fn finish_drag(&mut self, cx: &mut Context<Self>) {
        self.dragging = None;
        self.drag_origin = None;
        self.drag_from = None;
        self.drag_moved = false;
        cx.notify();
    }

    /// Main, init and user states, in draw order.
    fn states(&self) -> impl Iterator<Item = &BlueprintState> {
        std::iter::once(&self.model.main)
            .chain(std::iter::once(&self.model.init))
            .chain(self.model.states.iter())
    }

    fn center(&self, name: &str) -> Option<(f64, f64)> {
        self.states().find(|state| state.name == name).map(|state| {
            (
                state.canvas_position_x + BOX_W as f64 / 2.0,
                state.canvas_position_y + BOX_H as f64 / 2.0,
            )
        })
    }

    /// Canvas position of state `name`, when the model still carries it.
    fn state_position(&self, name: &str) -> Option<(f64, f64)> {
        self.states()
            .find(|state| state.name == name)
            .map(|state| (state.canvas_position_x, state.canvas_position_y))
    }

    /// Moves a state to a new canvas position; used by the drag handlers and
    /// by tests.
    fn move_state(&mut self, name: &str, x: f64, y: f64) {
        let (x, y) = (x.max(0.0), y.max(0.0));
        if self.model.main.name == name {
            self.model.main.canvas_position_x = x;
            self.model.main.canvas_position_y = y;
        } else if self.model.init.name == name {
            self.model.init.canvas_position_x = x;
            self.model.init.canvas_position_y = y;
        } else if let Some(state) = self
            .model
            .states
            .iter_mut()
            .find(|state| state.name == name)
        {
            state.canvas_position_x = x;
            state.canvas_position_y = y;
        }
    }

    fn canvas_size(&self) -> Size<Pixels> {
        let mut width = MIN_CANVAS_WIDTH;
        let mut height = MIN_CANVAS_HEIGHT;
        for state in self.states() {
            width = width.max(state.canvas_position_x as f32 + BOX_W + MARGIN);
            height = height.max(state.canvas_position_y as f32 + BOX_H + MARGIN);
        }
        size(px(width), px(height))
    }

    /// One chip in the inner tab strip: the diagram or an open body editor.
    fn tab_chip(
        &self,
        title: &str,
        index: usize,
        closable: bool,
        theme: &Theme,
    ) -> gpui_kit::AnyElement {
        let weak = self.weak.clone();
        let weak_close = self.weak.clone();
        let active = self.active_tab == index;
        let select = div()
            .px_2()
            .py_1()
            .cursor(gpui_kit::CursorStyle::PointingHand)
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let _ = weak.update(cx, |view, cx| {
                    view.active_tab = index;
                    cx.notify();
                });
            })
            .child(Label::new(title.to_string()).text_sm());
        let chip = div()
            .id(("tab-chip", index))
            .flex()
            .items_center()
            .when(active, |el| el.bg(theme.colors.muted).rounded(px(4.0)))
            .child(select);
        if closable {
            chip.child(
                div()
                    .id(("tab-close", index))
                    .px_1()
                    .cursor(gpui_kit::CursorStyle::PointingHand)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak_close.update(cx, |view, cx| {
                            view.close_editor_tab(index - 1, cx);
                        });
                    })
                    .child(Label::new("×").text_sm()),
            )
            .into_any_element()
        } else {
            chip.into_any_element()
        }
    }

    fn render_box(
        &self,
        state: &BlueprintState,
        index: usize,
        theme: &Theme,
    ) -> gpui_kit::AnyElement {
        let weak = self.weak.clone();
        let name = state.name.clone();
        let renaming_here = self.renaming.as_deref() == Some(state.name.as_str());
        let name_element: gpui_kit::AnyElement = match (&renaming_here, &self.rename_input) {
            (true, Some(input)) => Input::new(input).into_any_element(),
            _ => Label::new(state.name.clone())
                .text_sm()
                .font_family("monospace")
                .into_any_element(),
        };
        div()
            .absolute()
            .left(px(state.canvas_position_x as f32))
            .top(px(state.canvas_position_y as f32))
            .w(px(BOX_W))
            .h(px(BOX_H))
            .id(("state-box", index))
            .rounded(px(6.0))
            .bg(theme.colors.background)
            .border_1()
            .border_color(theme.colors.border)
            .px_2()
            .py_1()
            .overflow_hidden()
            .cursor(gpui_kit::CursorStyle::PointingHand)
            .child(name_element)
            .child(
                Label::new(state.text.clone())
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .font_family("monospace")
                    .truncate(),
            )
            .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, _window, cx| {
                    let _ = weak.update(cx, |view, cx| {
                        // While a rename field is open the box must not
                        // start drags or re-arm clicks: the field itself
                        // handles the interaction.
                        if view.renaming.is_some() {
                            return;
                        }
                        match view.mode.clone() {
                            CanvasMode::AddTransition(_)
                            | CanvasMode::RemoveState
                            | CanvasMode::RemoveTransition => {
                                view.handle_state_click(&name, cx);
                                return;
                            }
                            CanvasMode::Idle => {}
                        }
                        if event.button == MouseButton::Left {
                            // Skip states missing from the model instead
                            // of fabricating a position for them.
                            let Some(position) = view.state_position(&name) else {
                                return;
                            };
                            view.dragging = Some(name.clone());
                            view.drag_origin =
                                Some((f64::from(event.position.x), f64::from(event.position.y)));
                            view.drag_from = Some(position);
                            view.drag_moved = false;
                            cx.notify();
                        }
                    });
                },
            )
            .into_any_element()
    }

    /// Canvas mouse-down: removes the hit transition in removal mode, and in
    /// idle mode cancels the rename, opens the loop tab on a double click,
    /// or toggles the transition editor on the hit edge.
    fn on_canvas_pointer_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(point) = self.canvas_point(event.position) else {
            return;
        };
        match self.mode.clone() {
            CanvasMode::RemoveTransition => {
                if let Some(index) = self.transition_hit(point) {
                    self.transition_editor = None;
                    self.model.transactions.remove(index);
                } else if let Some(index) = self.loop_hit(point) {
                    self.model.loop_transactions.remove(index);
                }
                cx.notify();
            }
            CanvasMode::Idle => {
                self.stop_rename(cx);
                if event.click_count >= 2
                    && let Some(index) = self.loop_hit(point)
                {
                    self.pending_single = None;
                    self.open_loop_editor_tab(index, window, cx);
                    return;
                }
                if !self.point_in_state(point) {
                    match self.transition_hit(point) {
                        Some(index) if self.transition_editor_open_index() == Some(index) => {
                            self.close_transition_editor(cx);
                        }
                        Some(index) => {
                            self.open_transition_editor(index, window, cx);
                        }
                        None => self.close_transition_editor(cx),
                    }
                }
            }
            _ => self.stop_rename(cx),
        }
    }

    /// Canvas mouse-move: drags the grabbed state, past the slop threshold.
    fn on_canvas_pointer_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((origin, from)) = self.drag_origin.zip(self.drag_from) else {
            return;
        };
        let Some(name) = self.dragging.clone() else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let dx = f64::from(event.position.x) - origin.0;
        let dy = f64::from(event.position.y) - origin.1;
        if dx.abs() > DRAG_SLOP || dy.abs() > DRAG_SLOP {
            self.drag_moved = true;
        }
        // Snap to whole pixels: fractional positions
        // invalidate the layout cache on every pointer
        // event.
        let x = (from.0 + dx).round();
        let y = (from.1 + dy).round();
        self.move_state(&name, x, y);
        cx.notify();
    }

    /// Canvas mouse-up: a release without travel is a click, which opens the
    /// state editor on the second click and arms the rename on the first.
    fn on_canvas_pointer_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        let clicked = !self.drag_moved;
        let dragged = self.dragging.take();
        if clicked
            && self.mode == CanvasMode::Idle
            && self.renaming.is_none()
            && let Some(name) = dragged
        {
            if event.click_count >= 2 {
                self.pending_single = None;
                self.open_state_editor_tab(&name, window, cx);
            } else {
                self.arm_single_click(name, window, cx);
            }
        }
        self.finish_drag(cx);
    }

    /// Anchor positions and text of every transition label: the line midpoint
    /// shifted perpendicular, like the reference's label anchor.
    fn transaction_label_positions(&self) -> Vec<((f64, f64), String)> {
        self.model
            .transactions
            .iter()
            .filter_map(|transaction| {
                let text = if transaction.predicate.is_empty() {
                    transaction.alias.clone()
                } else {
                    transaction.predicate.clone()
                };
                if text.is_empty() {
                    return None;
                }
                let start = self.center(&transaction.start_state_name)?;
                let end = self.center(&transaction.end_state_name)?;
                let (perp_x, perp_y) = perp_unit(end.0 - start.0, end.1 - start.1);
                Some((
                    (
                        (start.0 + end.0) / 2.0 + ARROW_LABEL_X_OFFSET * perp_x,
                        (start.1 + end.1) / 2.0 + ARROW_LABEL_Y_OFFSET * perp_y,
                    ),
                    text,
                ))
            })
            .collect()
    }

    fn render_toolbar(&self, theme: &Theme) -> gpui_kit::AnyElement {
        let transition_active = matches!(self.mode, CanvasMode::AddTransition(_));
        let remove_state_active = self.mode == CanvasMode::RemoveState;
        let remove_transition_active = self.mode == CanvasMode::RemoveTransition;
        let weak_add = self.weak.clone();
        let weak_transition = self.weak.clone();
        let weak_remove_state = self.weak.clone();
        let weak_remove_transition = self.weak.clone();
        h_flex()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(
                Button::new("add-state")
                    .label("Add state")
                    .outline()
                    .on_click(move |_, _window, cx| {
                        let _ = weak_add.update(cx, |view, cx| view.add_state(cx));
                    }),
            )
            .child(
                Button::new("toggle-transition")
                    .label(if transition_active {
                        "Stop adding transaction"
                    } else {
                        "New transition"
                    })
                    .outline()
                    .on_click(move |_, _window, cx| {
                        let _ = weak_transition.update(cx, |view, cx| {
                            view.toggle_mode(CanvasMode::AddTransition(Vec::new()), cx)
                        });
                    }),
            )
            .child(
                Button::new("toggle-remove-state")
                    .label(if remove_state_active {
                        "Stop remove state"
                    } else {
                        "Remove state"
                    })
                    .outline()
                    .on_click(move |_, _window, cx| {
                        let _ = weak_remove_state
                            .update(cx, |view, cx| view.toggle_mode(CanvasMode::RemoveState, cx));
                    }),
            )
            .child(
                Button::new("toggle-remove-transition")
                    .label(if remove_transition_active {
                        "Stop remove transition"
                    } else {
                        "Remove transition"
                    })
                    .outline()
                    .on_click(move |_, _window, cx| {
                        let _ = weak_remove_transition.update(cx, |view, cx| {
                            view.toggle_mode(CanvasMode::RemoveTransition, cx)
                        });
                    }),
            )
            .into_any_element()
    }

    /// Floating transition editor anchored at the arrow midpoint, like the
    /// reference's `EditArrowPopOver`, plus elevation so it reads as an
    /// overlay.
    fn render_transition_editor(&self, theme: &Theme) -> gpui_kit::AnyElement {
        let Some(index) = self.transition_editor_open_index() else {
            return div().into_any_element();
        };
        let Some(transaction) = self.model.transactions.get(index) else {
            return div().into_any_element();
        };
        let Some((from, to)) = self.transition_segment(index) else {
            return div().into_any_element();
        };
        let Some((alias, predicate)) = self
            .transition_editor
            .as_ref()
            .map(|(_, alias, predicate)| (alias.clone(), predicate.clone()))
        else {
            return div().into_any_element();
        };
        let weak = self.weak.clone();
        let weak_close = weak.clone();
        div()
            .absolute()
            .left(px(
                ((from.0 + to.0) / 2.0 - f64::from(TRANSITION_EDITOR_WIDTH) / 2.0) as f32,
            ))
            .top(px(
                ((from.1 + to.1) / 2.0 + f64::from(TRANSITION_EDITOR_DROP)) as f32,
            ))
            .w(px(TRANSITION_EDITOR_WIDTH))
            .p(TRANSITION_EDITOR_PADDING)
            .rounded(TRANSITION_EDITOR_RADIUS)
            .shadow_md()
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.background)
            .on_mouse_down(MouseButton::Left, move |_event, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(move |event: &gpui_kit::KeyDownEvent, _window, cx| {
                let _ = weak.update(cx, |view, cx| {
                    if event.keystroke.key == "escape" {
                        view.close_transition_editor(cx);
                    }
                });
            })
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                Label::new(format!(
                                    "{} → {}",
                                    transaction.start_state_name, transaction.end_state_name
                                ))
                                .text_sm()
                                .text_color(theme.colors.muted_foreground),
                            )
                            .child(
                                Button::new("transition-editor-close")
                                    .ghost()
                                    .icon(IconName::X)
                                    .tooltip("Close (Esc)")
                                    .on_click(move |_event, _window, cx| {
                                        let _ = weak_close.update(cx, |view, cx| {
                                            view.close_transition_editor(cx)
                                        });
                                    }),
                            ),
                    )
                    .child(Label::new("Alias (optional)").text_sm())
                    .child(Input::new(&alias))
                    .child(Label::new("Predicate").text_sm())
                    .child(Input::new(&predicate)),
            )
            .into_any_element()
    }

    fn render_tab_strip(&self, theme: &Theme) -> gpui_kit::AnyElement {
        h_flex()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(self.tab_chip("Diagram", 0, false, theme))
            .children(
                self.editor_tabs
                    .iter()
                    .enumerate()
                    .map(|(index, tab)| self.tab_chip(&tab.title, index + 1, true, theme)),
            )
            .into_any_element()
    }

    /// The diagram itself: the sized canvas with the painted edges and loop
    /// arcs, the transition labels, the state boxes, and the open transition
    /// editor.
    fn render_diagram_canvas(&self, theme: &Theme) -> gpui_kit::AnyElement {
        let canvas = self.canvas_size();
        let stroke = theme.colors.muted_foreground;
        let accent = theme.colors.accent;
        let selected_index = self.transition_editor_open_index();
        let edges: Vec<TransitionEdge> = (0..self.model.transactions.len())
            .filter_map(|index| {
                let (from, to) = self.transition_segment(index)?;
                Some(TransitionEdge {
                    from,
                    to,
                    selected: selected_index == Some(index),
                })
            })
            .collect();
        let arcs: Vec<LoopArc> = self
            .model
            .loop_transactions
            .iter()
            .filter_map(|loop_tx| self.center(&loop_tx.state_name).map(loop_arc))
            .collect();
        let labels = self.transaction_label_positions();
        let canvas_origin = Rc::clone(&self.canvas_origin);
        let weak_down = self.weak.clone();
        let weak_move = self.weak.clone();
        let weak_up = self.weak.clone();
        let weak_up_out = self.weak.clone();
        div()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .child(
                div()
                    .id("blueprint-canvas")
                    .test_support()
                    .on_prepaint(move |bounds, _window, _cx| {
                        canvas_origin.set(Some(bounds.origin));
                    })
                    .relative()
                    .w(canvas.width)
                    .h(canvas.height)
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .w(canvas.width)
                            .h(canvas.height)
                            .child(
                                gpui_kit::canvas(
                                    |_bounds, _window, _cx| (),
                                    move |bounds, (), window, _cx| {
                                        let origin = (
                                            f32::from(bounds.origin.x),
                                            f32::from(bounds.origin.y),
                                        );
                                        paint_transitions(window, &edges, origin, stroke, accent);
                                        paint_loop_arcs(window, &arcs, origin, stroke);
                                    },
                                )
                                .w(canvas.width)
                                .h(canvas.height),
                            ),
                    )
                    .children(labels.into_iter().map(|((x, y), text)| {
                        div()
                            .absolute()
                            .left(px((x + LABEL_X_SHIFT) as f32))
                            .top(px((y + LABEL_Y_SHIFT) as f32))
                            .child(
                                Label::new(text)
                                    .text_sm()
                                    .text_color(theme.colors.muted_foreground),
                            )
                            .into_any_element()
                    }))
                    .children(
                        self.states()
                            .enumerate()
                            .map(|(index, state)| self.render_box(state, index, theme)),
                    )
                    .child(self.render_transition_editor(theme))
                    .on_mouse_down(
                        MouseButton::Left,
                        move |event: &MouseDownEvent, window, cx| {
                            let _ = weak_down.update(cx, |view, cx| {
                                view.on_canvas_pointer_down(event, window, cx);
                            });
                        },
                    )
                    .on_mouse_move(move |event: &MouseMoveEvent, _window, cx| {
                        let _ = weak_move.update(cx, |view, cx| {
                            view.on_canvas_pointer_move(event, cx);
                        });
                    })
                    .on_mouse_up(
                        MouseButton::Left,
                        move |event: &MouseUpEvent, window, cx| {
                            let _ = weak_up.update(cx, |view, cx| {
                                view.on_canvas_pointer_up(event, window, cx);
                            });
                        },
                    )
                    .on_mouse_up_out(MouseButton::Left, move |_event, _window, cx| {
                        let _ = weak_up_out.update(cx, |view, cx| view.finish_drag(cx));
                    }),
            )
            .into_any_element()
    }

    /// The active inner editor tab, or the diagram canvas when none is open.
    fn render_content(&self, theme: &Theme) -> gpui_kit::AnyElement {
        match self
            .active_tab
            .checked_sub(1)
            .and_then(|index| self.editor_tabs.get(index))
        {
            Some(tab) => div()
                .flex_1()
                .min_h_0()
                // Full-frame height: the engine input otherwise sizes a
                // multi-line editor to its content.
                .child(Editor::new(&tab.editor).h(relative(1.0)))
                .into_any_element(),
            None => self.render_diagram_canvas(theme),
        }
    }
}

/// Unit vector perpendicular to direction `(dx, dy)`; antiparallel
/// directions land on opposite sides of the centre line.
fn perp_unit(dx: f64, dy: f64) -> (f64, f64) {
    // sin/cos of `atan2(dx, dy) + π/2` reduce to the unit perpendicular
    // `(dy, -dx) / L`, which keeps the per-frame paint free of trig.
    let len = (dx * dx + dy * dy).sqrt().max(f64::EPSILON);
    (dy / len, -dx / len)
}

/// Perpendicular line shift for direction `(dx, dy)`, mirroring the
/// reference `calculateArrowGeometry`: antiparallel directions land on
/// opposite sides of the centre line.
fn arrow_offset(dx: f64, dy: f64) -> (f64, f64) {
    let (perp_x, perp_y) = perp_unit(dx, dy);
    (ARROW_LINE_OFFSET * perp_x, ARROW_LINE_OFFSET * perp_y)
}

/// Parameter along `from + t*dir` where the ray leaves the box centred at
/// `center` (the ray starts inside it).
fn box_exit_t(center: (f64, f64), from: (f64, f64), dir: (f64, f64)) -> f64 {
    let mut t = f64::INFINITY;
    for (c, p, d, h) in [
        (center.0, from.0, dir.0, BOX_W as f64 / 2.0),
        (center.1, from.1, dir.1, BOX_H as f64 / 2.0),
    ] {
        if d.abs() > f64::EPSILON {
            let (lo, hi) = ((c - h - p) / d, (c + h - p) / d);
            t = t.min(hi.max(lo));
        }
    }
    t
}

/// Parameter along `from + t*dir` where the segment first enters the box
/// centred at `center` (clamped to the segment itself).
fn box_entry_t(center: (f64, f64), from: (f64, f64), dir: (f64, f64)) -> f64 {
    let mut t: f64 = 0.0;
    for (c, p, d, h) in [
        (center.0, from.0, dir.0, BOX_W as f64 / 2.0),
        (center.1, from.1, dir.1, BOX_H as f64 / 2.0),
    ] {
        if d.abs() > f64::EPSILON {
            let (lo, hi) = ((c - h - p) / d, (c + h - p) / d);
            t = t.max(lo.min(hi));
        }
    }
    t
}

/// Distance from `point` to the segment `a`..`b`, for arrow hit tests.
fn point_segment_distance(point: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (px, py) = point;
    let (ax, ay) = a;
    let (bx, by) = b;
    let dx = bx - ax;
    let dy = by - ay;
    let length = dx * dx + dy * dy;
    let t = if length == 0.0 {
        0.0
    } else {
        (((px - ax) * dx + (py - ay) * dy) / length).clamp(0.0, 1.0)
    };
    let closest = (ax + t * dx, ay + t * dy);
    ((px - closest.0) * (px - closest.0) + (py - closest.1) * (py - closest.1)).sqrt()
}

/// The loop arc drawn for a state centred at `center`: it leaves the top
/// edge of the box and bulges up and to the right.
fn loop_arc(center: (f64, f64)) -> LoopArc {
    let top = center.1 - BOX_H as f64 / 2.0;
    LoopArc {
        start: (center.0, top),
        cp1: (center.0 + LOOP_ARC_CP1_DX, top),
        cp2: (center.0 + LOOP_ARC_CP2_DX, top - LOOP_ARC_RISE),
        end: (center.0 + LOOP_ARC_END_DX, top - LOOP_ARC_RISE),
    }
}

/// Point on the cubic bezier `start -> cp1 -> cp2 -> end` at parameter `t`.
fn bezier_point(arc: &LoopArc, t: f64) -> (f64, f64) {
    let u = 1.0 - t;
    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    (
        a * arc.start.0 + b * arc.cp1.0 + c * arc.cp2.0 + d * arc.end.0,
        a * arc.start.1 + b * arc.cp1.1 + c * arc.cp2.1 + d * arc.end.1,
    )
}

/// True when `point` falls within `radius` of `arc`, which is sampled into a
/// polyline so the hit region covers the whole drawn arc.
fn arc_hit(arc: &LoopArc, point: (f64, f64), radius: f64) -> bool {
    let polyline: Vec<(f64, f64)> = (0..=LOOP_ARC_HIT_SAMPLES)
        .map(|i| bezier_point(arc, i as f64 / LOOP_ARC_HIT_SAMPLES as f64))
        .collect();
    polyline
        .windows(2)
        .any(|pair| point_segment_distance(point, pair[0], pair[1]) < radius)
}

/// Filled triangle at `to`, oriented along `from` -> `to`.
fn paint_arrow_head(
    window: &mut gpui_kit::Window,
    from: (f64, f64),
    to: (f64, f64),
    color: gpui_kit::Hsla,
    origin: (f32, f32),
) {
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    let len = (dx * dx + dy * dy).sqrt().max(f64::EPSILON);
    let ux = dx / len;
    let uy = dy / len;
    let base = (to.0 - ux * ARROW_HEAD_LENGTH, to.1 - uy * ARROW_HEAD_LENGTH);
    let side = (-uy * ARROW_HEAD_HALF_WIDTH, ux * ARROW_HEAD_HALF_WIDTH);
    let mut head = gpui_kit::PathBuilder::fill();
    head.add_polygon(
        &[
            gpui_kit::point(px(to.0 as f32 + origin.0), px(to.1 as f32 + origin.1)),
            gpui_kit::point(
                px((base.0 + side.0) as f32 + origin.0),
                px((base.1 + side.1) as f32 + origin.1),
            ),
            gpui_kit::point(
                px((base.0 - side.0) as f32 + origin.0),
                px((base.1 - side.1) as f32 + origin.1),
            ),
        ],
        true,
    );
    if let Ok(head) = head.build() {
        window.paint_path(head, color);
    }
}

/// Paints every transition edge with its arrowhead.
fn paint_transitions(
    window: &mut gpui_kit::Window,
    edges: &[TransitionEdge],
    origin: (f32, f32),
    stroke: gpui_kit::Hsla,
    accent: gpui_kit::Hsla,
) {
    for edge in edges {
        let color = if edge.selected { accent } else { stroke };
        let mut line = gpui_kit::PathBuilder::stroke(LINE_WIDTH);
        line.move_to(gpui_kit::point(
            px(edge.from.0 as f32 + origin.0),
            px(edge.from.1 as f32 + origin.1),
        ));
        line.line_to(gpui_kit::point(
            px(edge.to.0 as f32 + origin.0),
            px(edge.to.1 as f32 + origin.1),
        ));
        if let Ok(line) = line.build() {
            window.paint_path(line, color);
        }
        paint_arrow_head(window, edge.from, edge.to, color, origin);
    }
}

/// Paints every loop arc with its arrowhead.
fn paint_loop_arcs(
    window: &mut gpui_kit::Window,
    arcs: &[LoopArc],
    origin: (f32, f32),
    stroke: gpui_kit::Hsla,
) {
    for arc in arcs {
        let mut path = gpui_kit::PathBuilder::stroke(LINE_WIDTH);
        path.move_to(gpui_kit::point(
            px(arc.start.0 as f32 + origin.0),
            px(arc.start.1 as f32 + origin.1),
        ));
        path.cubic_bezier_to(
            gpui_kit::point(
                px(arc.cp1.0 as f32 + origin.0),
                px(arc.cp1.1 as f32 + origin.1),
            ),
            gpui_kit::point(
                px(arc.cp2.0 as f32 + origin.0),
                px(arc.cp2.1 as f32 + origin.1),
            ),
            gpui_kit::point(
                px(arc.end.0 as f32 + origin.0),
                px(arc.end.1 as f32 + origin.1),
            ),
        );
        if let Ok(path) = path.build() {
            window.paint_path(path, stroke);
        }
        paint_arrow_head(window, arc.end, arc.cp1, stroke, origin);
    }
}

impl Render for BlueprintCanvasView {
    fn render(
        &mut self,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if self.rename_focus_pending {
            self.rename_focus_pending = false;
            if let Some(input) = self.rename_input.clone() {
                // Focus after the current dispatch so the field owns the
                // keyboard as soon as it appears; the reference's inline
                // rename starts with the field focused.
                window.defer(cx, move |window, cx| {
                    input.update(cx, |input, cx| input.focus(window, cx));
                });
            }
        }
        let theme = cx.theme();
        // Fill the main-area wrapper explicitly: `flex_1` only grows along the
        // wrapper's main axis, so the canvas would otherwise collapse to content
        // height and the inner editor would have no definite height to fill.
        v_flex()
            .size_full()
            .child(self.render_toolbar(theme))
            .child(self.render_tab_strip(theme))
            .child(self.render_content(theme))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        Entity, Focusable, InputEvent, Modifiers, TestAppContext, point, px,
        test::{TestEventExt, TestWindowExt},
    };
    use std::time::Duration;

    use super::*;

    fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
    }

    /// Two user states: A at (0, 0) and B at (300, 0).
    fn two_state_model() -> BlueprintModel {
        let mut model = BlueprintModel::empty();
        for (name, x) in [("A", 0.0), ("B", 300.0)] {
            model.states.push(BlueprintState {
                canvas_position_x: x,
                canvas_position_y: 0.0,
                name: name.into(),
                text: String::new(),
            });
        }
        model
    }

    #[gpui_kit::test]
    fn canvas_renders_a_frame(cx: &mut TestAppContext) {
        init(cx);
        let (view, context) =
            cx.add_window_view(|_window, cx| BlueprintCanvasView::new(BlueprintModel::empty(), cx));
        let _ = context.draw(
            gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(0.0)),
            gpui_kit::size(gpui_kit::px(800.0), gpui_kit::px(600.0)),
            move |_window, _cx| view.clone().into_any_element(),
        );
    }

    fn canvas(cx: &mut TestAppContext, model: BlueprintModel) -> Entity<BlueprintCanvasView> {
        init(cx);
        cx.add_window_view(|_window, cx| BlueprintCanvasView::new(model, cx))
            .0
    }

    /// Minimal host reproducing the app's editor container: a fixed sibling
    /// above a `flex_1` wrapper that holds the engine editor. Guards the
    /// full-frame height the editor needs, since the engine input otherwise
    /// shrinks a multi-line editor to its content.
    struct EditorStretchHarness {
        editor: Entity<EditorState>,
    }

    impl Render for EditorStretchHarness {
        fn render(&mut self, _: &mut gpui_kit::Window, _: &mut Context<Self>) -> impl IntoElement {
            v_flex().size_full().child(div().h(px(100.0))).child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(Editor::new(&self.editor).h(relative(1.0))),
            )
        }
    }

    #[gpui_kit::test]
    fn editor_stretches_to_fill_its_container(cx: &mut TestAppContext) {
        init(cx);
        let window_height = 600.0;
        let handle = cx.open_window(size(px(800.0), px(window_height)), |window, cx| {
            let editor = cx.new(|cx| {
                let mut state = EditorState::new(window, cx);
                state.set_value("let x = 1;\nlet y = 2;", window, cx);
                state
            });
            EditorStretchHarness { editor }
        });
        let _ = cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let editor_height = window.find("input-state").bounds().size.height.as_f32();
            // The wrapper takes the window height minus the 100px sibling
            // (~500px) and the editor fills it. A content-sized editor would
            // be a few dozen pixels, so this separates "fills" from "shrunk".
            assert!(
                editor_height > window_height - 150.0,
                "editor stretched to {editor_height}px; expected it to fill ~{}px",
                window_height - 100.0
            );
        });
    }

    /// Minimal host reproducing the shell's main-area wrapper: the canvas is
    /// nested in the same `div().flex_1()` wrapper `render_main_area` uses,
    /// under a definite-height column. A content-sized canvas root collapses
    /// here exactly as it did in the shell, shrinking the inner editor to a
    /// thin strip; the canvas root must fill the wrapper instead.
    struct CanvasStretchHarness {
        canvas: Entity<BlueprintCanvasView>,
    }

    impl Render for CanvasStretchHarness {
        fn render(&mut self, _: &mut gpui_kit::Window, _: &mut Context<Self>) -> impl IntoElement {
            v_flex()
                .size_full()
                .child(div().flex_1().min_h_0().child(self.canvas.clone()))
        }
    }

    /// Regression guard for the blueprint editor-stretch bug: in the real shell
    /// the canvas sits under the `div().flex_1()` main-area wrapper, so a
    /// `flex_1` canvas root collapses to content height and the inner state
    /// editor shrinks to a ~2-row strip. The canvas root must fill the wrapper
    /// so the editor fills the main area, mirroring the text-project path.
    #[gpui_kit::test]
    fn blueprint_editor_fills_the_main_area_under_the_canvas_wrapper(cx: &mut TestAppContext) {
        init(cx);
        let mut model = BlueprintModel::empty();
        model.states.push(BlueprintState {
            canvas_position_x: 200.0,
            canvas_position_y: 200.0,
            name: "A".into(),
            text: String::new(),
        });
        let window_height = 600.0;
        let handle = cx.open_window(size(px(800.0), px(window_height)), |_window, cx| {
            let canvas = cx.new(|cx| BlueprintCanvasView::new(model, cx));
            CanvasStretchHarness { canvas }
        });
        let _ = cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            // State A sits at (200, 200); double-click its centre to open the
            // body editor tab, exactly like the user gesture.
            let origin = window.find("blueprint-canvas").bounds().origin;
            let centre = point(
                px(f32::from(origin.x) + 255.0),
                px(f32::from(origin.y) + 232.0),
            );
            let modifiers = Modifiers::default();
            for click_count in 1..=2 {
                window.dispatch_event(
                    gpui_kit::MouseDownEvent {
                        button: MouseButton::Left,
                        position: centre,
                        modifiers,
                        click_count,
                        first_mouse: false,
                    }
                    .to_platform_input(),
                    cx,
                );
                window.dispatch_event(
                    gpui_kit::MouseUpEvent {
                        button: MouseButton::Left,
                        position: centre,
                        modifiers,
                        click_count,
                    }
                    .to_platform_input(),
                    cx,
                );
            }
            window.render_frame(cx);
            // The state editor is the engine `editor::Editor`; its input-state
            // must fill the main area, not shrink to a content-height strip.
            let editor = window
                .find_all("input-state")
                .into_iter()
                .find(|snapshot| format!("{:?}", snapshot.path()).contains("editor::Editor"))
                .expect("the state editor should render an `input-state`");
            let editor_height = editor.bounds().size.height.as_f32();
            println!(
                "DIAGNOSTIC window_height={} editor_height={}",
                window_height, editor_height
            );
            assert!(
                editor_height > window_height * 0.3,
                "blueprint editor is {editor_height}px inside a {window_height}px window; \
                 the canvas must fill the main-area wrapper so the editor fills"
            );
        });
    }

    #[gpui_kit::test]
    fn moves_states_to_new_positions(cx: &mut TestAppContext) {
        let mut model = BlueprintModel::empty();
        model.states.push(BlueprintState {
            canvas_position_x: 100.0,
            canvas_position_y: 100.0,
            name: "Idle".into(),
            text: String::new(),
        });
        let canvas = canvas(cx, model);
        canvas.update(cx, |canvas, _| canvas.move_state("Idle", 300.0, 50.0));
        let position = canvas.read_with(cx, |canvas, _| {
            canvas
                .model()
                .states
                .iter()
                .find(|state| state.name == "Idle")
                .map(|state| (state.canvas_position_x, state.canvas_position_y))
        });
        assert_eq!(position, Some((300.0, 50.0)));
    }

    #[gpui_kit::test]
    fn arrows_cover_every_transaction(cx: &mut TestAppContext) {
        let mut model = BlueprintModel::empty();
        model.states.push(BlueprintState {
            canvas_position_x: 200.0,
            canvas_position_y: 200.0,
            name: "Idle".into(),
            text: String::new(),
        });
        model
            .transactions
            .push(isma_domain::blueprint::BlueprintTransaction {
                start_state_name: "Main".into(),
                end_state_name: "Idle".into(),
                predicate: "go".into(),
                alias: String::new(),
            });
        let canvas = canvas(cx, model);
        canvas.read_with(cx, |canvas, _| {
            let segments = canvas.edge_segments();
            assert_eq!(segments.len(), 1);
            // The drawn line sits one perpendicular offset away from the
            // centre line, not on it.
            let start = canvas.center("Main").unwrap();
            let end = canvas.center("Idle").unwrap();
            let centre = ((start.0 + end.0) / 2.0, (start.1 + end.1) / 2.0);
            let distance = point_segment_distance(centre, segments[0].0, segments[0].1);
            assert!((distance - ARROW_LINE_OFFSET).abs() < 0.01);
        });
    }

    /// Antiparallel transitions draw on opposite sides and stay
    /// separately clickable: the Bouncing Ball pair `Up <-> Down`.
    #[gpui_kit::test]
    fn antiparallel_transitions_draw_separate_clickable_edges(cx: &mut TestAppContext) {
        init(cx);
        let mut model = two_state_model();
        model.transactions.push(BlueprintTransaction {
            start_state_name: "A".into(),
            end_state_name: "B".into(),
            predicate: "p1".into(),
            alias: String::new(),
        });
        model.transactions.push(BlueprintTransaction {
            start_state_name: "B".into(),
            end_state_name: "A".into(),
            predicate: "p2".into(),
            alias: String::new(),
        });
        let handle = cx.add_window(|_window, cx| BlueprintCanvasView::new(model, cx));
        let view = handle.root(cx).unwrap();
        let (segments, hits, centre_hit) = view.read_with(cx, |view, _| {
            let segments = view.edge_segments();
            let hits = {
                let probe = |index: usize| {
                    let (from, to) = segments[index];
                    let mid = ((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
                    view.transition_hit(mid)
                };
                (probe(0), probe(1))
            };
            let start = view.center("A").unwrap();
            let end = view.center("B").unwrap();
            (
                segments,
                hits,
                view.transition_hit(((start.0 + end.0) / 2.0, (start.1 + end.1) / 2.0)),
            )
        });
        assert_eq!(segments.len(), 2);
        assert_ne!(segments[0], segments[1]);
        // Each side hits only its own transition; the old shared centre
        // line hits neither.
        assert_eq!(hits, (Some(0), Some(1)));
        assert_eq!(centre_hit, None);
    }

    #[gpui_kit::test]
    fn add_transition_mode_creates_transaction_then_loop(cx: &mut TestAppContext) {
        let model = two_state_model();
        let view = canvas(cx, model);
        view.update(cx, |view, cx| {
            view.toggle_mode(CanvasMode::AddTransition(Vec::new()), cx);
            view.handle_state_click("A", cx);
            view.handle_state_click("B", cx);
            assert_eq!(view.model().transactions.len(), 1);
            assert_eq!(view.model().transactions[0].start_state_name, "A");
            assert_eq!(view.model().transactions[0].end_state_name, "B");
            assert_eq!(view.mode, CanvasMode::Idle);
            view.toggle_mode(CanvasMode::AddTransition(Vec::new()), cx);
            view.handle_state_click("A", cx);
            view.handle_state_click("A", cx);
            assert_eq!(view.model().loop_transactions.len(), 1);
        });
    }

    #[gpui_kit::test]
    fn remove_state_mode_cascades_references(cx: &mut TestAppContext) {
        let mut model = BlueprintModel::empty();
        model.states.push(BlueprintState {
            canvas_position_x: 0.0,
            canvas_position_y: 0.0,
            name: "A".into(),
            text: String::new(),
        });
        model.transactions.push(BlueprintTransaction {
            start_state_name: "A".into(),
            end_state_name: "Main".into(),
            predicate: String::new(),
            alias: String::new(),
        });
        model.loop_transactions.push(BlueprintLoopTransaction {
            state_name: "A".into(),
            predicate: String::new(),
            alias: String::new(),
            text: String::new(),
        });
        let view = canvas(cx, model);
        view.update(cx, |view, cx| {
            view.toggle_mode(CanvasMode::RemoveState, cx);
            view.handle_state_click("A", cx);
            assert!(view.model().states.is_empty());
            assert!(view.model().transactions.is_empty());
            assert!(view.model().loop_transactions.is_empty());
        });
    }

    #[gpui_kit::test]
    fn rename_cascades_into_references(cx: &mut TestAppContext) {
        let mut model = BlueprintModel::empty();
        model.states.push(BlueprintState {
            canvas_position_x: 0.0,
            canvas_position_y: 0.0,
            name: "A".into(),
            text: String::new(),
        });
        model.transactions.push(BlueprintTransaction {
            start_state_name: "A".into(),
            end_state_name: "Main".into(),
            predicate: String::new(),
            alias: String::new(),
        });
        let view = canvas(cx, model);
        view.update(cx, |view, _cx| {
            view.rename_state("A", "Z");
            assert_eq!(view.model().states[0].name, "Z");
            assert_eq!(view.model().transactions[0].start_state_name, "Z");
            view.rename_state("Z", "Main");
            assert_eq!(view.model().states[0].name, "Z");
        });
    }

    /// A state click starts the inline rename, and typing into the rename
    /// input must not re-enter the view: gpui runs `cx.observe` callbacks
    /// with the observing entity already leased.
    #[gpui_kit::test]
    fn rename_click_then_typing_cascades_without_reentrant_update(cx: &mut TestAppContext) {
        init(cx);
        let mut model = BlueprintModel::empty();
        model.states.push(BlueprintState {
            canvas_position_x: 200.0,
            canvas_position_y: 200.0,
            name: "A".into(),
            text: String::new(),
        });
        model.transactions.push(BlueprintTransaction {
            start_state_name: "A".into(),
            end_state_name: "Main".into(),
            predicate: String::new(),
            alias: String::new(),
        });
        let handle = cx.add_window(|_window, cx| BlueprintCanvasView::new(model, cx));
        let view = handle.root(cx).unwrap();
        let _ = cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let origin = window.find("blueprint-canvas").bounds().origin;
            let center = point(
                px(f32::from(origin.x) + 290.0),
                px(f32::from(origin.y) + 242.0),
            );
            window.pointer_down(center, MouseButton::Left, cx);
            window.pointer_up(center, MouseButton::Left, cx);
        });
        // The rename waits out the disambiguation delay like the reference.
        cx.executor()
            .advance_clock(SINGLE_CLICK_DELAY + Duration::from_millis(50));
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.renaming.is_some()));
        let input = view.read_with(cx, |view, _| view.rename_input.clone());
        // The first frame shows the field; the deferred focus lands after it.
        let _ = cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx));
        cx.run_until_parked();
        let focused = cx
            .update_window(handle.into(), |_, window, cx| {
                input
                    .as_ref()
                    .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
            })
            .unwrap();
        assert!(
            focused,
            "the rename field must own the keyboard when it appears"
        );
        let _ = cx.update_window(handle.into(), |_, window, cx| {
            if let Some(input) = input {
                input.update(cx, |input, cx| input.set_value("Z", window, cx));
            }
            window.render_frame(cx);
        });
        let names = view.read_with(cx, |view, _| {
            (
                view.model().states[0].name.clone(),
                view.model().transactions[0].start_state_name.clone(),
            )
        });
        assert_eq!(names, ("Z".to_string(), "Z".to_string()));
    }

    /// Clicking the drawn arrow opens its editor: mouse events arrive in
    /// window coordinates, so the hit test needs the canvas-space origin.
    #[gpui_kit::test]
    fn arrow_click_at_drawn_position_opens_editor(cx: &mut TestAppContext) {
        init(cx);
        let mut model = two_state_model();
        model.transactions.push(BlueprintTransaction {
            start_state_name: "A".into(),
            end_state_name: "B".into(),
            predicate: "p".into(),
            alias: String::new(),
        });
        let handle = cx.add_window(|_window, cx| BlueprintCanvasView::new(model, cx));
        let view = handle.root(cx).unwrap();
        let origin = cx
            .update_window(handle.into(), |_, window, cx| {
                window.render_frame(cx);
                window.find("blueprint-canvas").bounds().origin
            })
            .unwrap();
        let mid = view.read_with(cx, |view, _| {
            let (from, to) = view.edge_segments()[0];
            point(
                px(f32::from(origin.x) + ((from.0 + to.0) / 2.0) as f32),
                px(f32::from(origin.y) + ((from.1 + to.1) / 2.0) as f32),
            )
        });
        let _ = cx.update_window(handle.into(), |_, window, cx| {
            window.pointer_down(mid, MouseButton::Left, cx);
            window.pointer_up(mid, MouseButton::Left, cx);
        });
        let editor = view.read_with(cx, |view, _| {
            view.transition_editor.as_ref().map(|(i, _, _)| *i)
        });
        assert_eq!(editor, Some(0));
        // The popover carries a visible close button; clicking it dismisses
        // the editor without touching the model.
        let _ = cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let bounds = window.find("transition-editor-close").bounds();
            let center = point(
                px(f32::from(bounds.origin.x) + bounds.size.width.as_f32() / 2.0),
                px(f32::from(bounds.origin.y) + bounds.size.height.as_f32() / 2.0),
            );
            window.pointer_down(center, MouseButton::Left, cx);
            window.pointer_up(center, MouseButton::Left, cx);
        });
        let editor = view.read_with(cx, |view, _| {
            view.transition_editor.as_ref().map(|(i, _, _)| *i)
        });
        assert_eq!(editor, None);
    }

    /// In removal mode a click on the drawn arrow removes the transaction.
    #[gpui_kit::test]
    fn remove_transition_click_at_drawn_position_removes_transaction(cx: &mut TestAppContext) {
        init(cx);
        let mut model = two_state_model();
        model.transactions.push(BlueprintTransaction {
            start_state_name: "A".into(),
            end_state_name: "B".into(),
            predicate: "p".into(),
            alias: String::new(),
        });
        let handle = cx.add_window(|_window, cx| {
            let mut view = BlueprintCanvasView::new(model, cx);
            view.mode = CanvasMode::RemoveTransition;
            view
        });
        let view = handle.root(cx).unwrap();
        let origin = cx
            .update_window(handle.into(), |_, window, cx| {
                window.render_frame(cx);
                window.find("blueprint-canvas").bounds().origin
            })
            .unwrap();
        let mid = view.read_with(cx, |view, _| {
            let (from, to) = view.edge_segments()[0];
            point(
                px(f32::from(origin.x) + ((from.0 + to.0) / 2.0) as f32),
                px(f32::from(origin.y) + ((from.1 + to.1) / 2.0) as f32),
            )
        });
        let _ = cx.update_window(handle.into(), |_, window, cx| {
            window.pointer_down(mid, MouseButton::Left, cx);
            window.pointer_up(mid, MouseButton::Left, cx);
        });
        assert!(view.read_with(cx, |view, _| view.model().transactions.is_empty()));
    }

    /// Dragging moves the state; a release outside the canvas ends the drag
    /// so a later empty-canvas click cannot rename a stale state.
    #[gpui_kit::test]
    fn drag_moves_state_and_release_outside_clears_drag(cx: &mut TestAppContext) {
        init(cx);
        let mut model = BlueprintModel::empty();
        model.states.push(BlueprintState {
            canvas_position_x: 200.0,
            canvas_position_y: 200.0,
            name: "A".into(),
            text: String::new(),
        });
        let handle = cx.add_window(|_window, cx| BlueprintCanvasView::new(model, cx));
        let view = handle.root(cx).unwrap();
        let _ = cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let origin = window.find("blueprint-canvas").bounds().origin;
            let inside = point(
                px(f32::from(origin.x) + 290.0),
                px(f32::from(origin.y) + 242.0),
            );
            let moved = point(
                px(f32::from(origin.x) + 340.0),
                px(f32::from(origin.y) + 292.0),
            );
            window.pointer_down(inside, MouseButton::Left, cx);
            window.pointer_move(moved, Some(MouseButton::Left), cx);
            window.pointer_up(moved, MouseButton::Left, cx);
            // Press again and release over the toolbar, outside the canvas.
            window.pointer_down(moved, MouseButton::Left, cx);
            let outside = point(
                px(f32::from(origin.x) + 340.0),
                px(f32::from(origin.y) - 10.0),
            );
            window.pointer_move(outside, Some(MouseButton::Left), cx);
            window.pointer_up(outside, MouseButton::Left, cx);
            // An empty-canvas click must not pick up the released drag.
            let empty = point(
                px(f32::from(origin.x) + 5.0),
                px(f32::from(origin.y) + 400.0),
            );
            window.pointer_down(empty, MouseButton::Left, cx);
            window.pointer_up(empty, MouseButton::Left, cx);
        });
        let position = view.read_with(cx, |view, _| {
            view.model()
                .states
                .iter()
                .find(|state| state.name == "A")
                .map(|state| (state.canvas_position_x, state.canvas_position_y))
        });
        assert_eq!(position, Some((250.0, 250.0)));
        assert!(view.read_with(cx, |view, _| view.dragging.is_none()));
        assert!(view.read_with(cx, |view, _| view.renaming.is_none()));
    }

    /// Double click opens the body editor tab bound to the state, edits write
    /// back, and closing the tab returns to the diagram.
    #[gpui_kit::test]
    fn double_click_opens_state_editor_tab_and_writes_back(cx: &mut TestAppContext) {
        init(cx);
        let mut model = BlueprintModel::empty();
        model.states.push(BlueprintState {
            canvas_position_x: 200.0,
            canvas_position_y: 200.0,
            name: "A".into(),
            text: String::new(),
        });
        let handle = cx.add_window(|_window, cx| BlueprintCanvasView::new(model, cx));
        let view = handle.root(cx).unwrap();
        let _ = cx.update_window(handle.clone().into(), |_, window, cx| {
            window.render_frame(cx);
            // State A sits at (200, 200); click its centre twice.
            let origin = window.find("blueprint-canvas").bounds().origin;
            let centre = point(
                px(f32::from(origin.x) + 255.0),
                px(f32::from(origin.y) + 232.0),
            );
            let modifiers = Modifiers::default();
            for click_count in 1..=2 {
                window.dispatch_event(
                    gpui_kit::MouseDownEvent {
                        button: MouseButton::Left,
                        position: centre,
                        modifiers,
                        click_count,
                        first_mouse: false,
                    }
                    .to_platform_input(),
                    cx,
                );
                window.dispatch_event(
                    gpui_kit::MouseUpEvent {
                        button: MouseButton::Left,
                        position: centre,
                        modifiers,
                        click_count,
                    }
                    .to_platform_input(),
                    cx,
                );
            }
            window.render_frame(cx);
        });
        let (tabs, active, renaming) = view.read_with(cx, |view, _| {
            (
                view.editor_tabs.len(),
                view.active_tab,
                view.renaming.is_some(),
            )
        });
        assert_eq!((tabs, active, renaming), (1, 1, false));
        let editor = view.read_with(cx, |view, _| view.editor_tabs[0].editor.clone());
        let _ = cx.update_window(handle.into(), |_, window, cx| {
            editor.update(cx, |editor, cx| editor.insert("x", window, cx));
        });
        let text = view.read_with(cx, |view, _| view.model().states[0].text.clone());
        assert_eq!(text, "x");
        // The close chip is wired through `close_editor_tab`; exercise it
        // directly because the test helper only clicks leaf element ids.
        view.update(cx, |view, cx| view.close_editor_tab(0, cx));
        assert!(view.read_with(cx, |view, _| view.editor_tabs.is_empty()));
        assert_eq!(view.read_with(cx, |view, _| view.active_tab), 0);
    }

    /// Double click on a loop arrowhead opens the "<state> (loop)" tab.
    #[gpui_kit::test]
    fn double_click_on_loop_arrow_opens_loop_tab(cx: &mut TestAppContext) {
        init(cx);
        let mut model = BlueprintModel::empty();
        model.states.push(BlueprintState {
            canvas_position_x: 200.0,
            canvas_position_y: 200.0,
            name: "A".into(),
            text: "body".into(),
        });
        model.loop_transactions.push(BlueprintLoopTransaction {
            state_name: "A".into(),
            predicate: String::new(),
            alias: String::new(),
            text: "loop body".into(),
        });
        let handle = cx.add_window(|_window, cx| BlueprintCanvasView::new(model, cx));
        let view = handle.root(cx).unwrap();
        let _ = cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let origin = window.find("blueprint-canvas").bounds().origin;
            // Loop arc for the state at (200, 200): top edge y=167.5.
            let centre = point(
                px(f32::from(origin.x) + 270.0),
                px(f32::from(origin.y) + 180.0),
            );
            let modifiers = Modifiers::default();
            for click_count in 1..=2 {
                window.dispatch_event(
                    gpui_kit::MouseDownEvent {
                        button: MouseButton::Left,
                        position: centre,
                        modifiers,
                        click_count,
                        first_mouse: false,
                    }
                    .to_platform_input(),
                    cx,
                );
                window.dispatch_event(
                    gpui_kit::MouseUpEvent {
                        button: MouseButton::Left,
                        position: centre,
                        modifiers,
                        click_count,
                    }
                    .to_platform_input(),
                    cx,
                );
            }
            window.render_frame(cx);
        });
        let titles = view.read_with(cx, |view, _| {
            view.editor_tabs
                .iter()
                .map(|tab| tab.title.clone())
                .collect::<Vec<_>>()
        });
        assert_eq!(titles, vec!["A (loop)".to_string()]);
    }
}
