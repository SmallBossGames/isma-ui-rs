//! The blueprint (statechart) canvas: states drawn as boxes at their saved
//! canvas positions, transitions drawn as arrows, states draggable to new
//! positions. The reference canvas edits state bodies inline; this view
//! covers layout, arrows and dragging.

use gpui_kit::component::{
    ActiveTheme, Theme,
    button::Button,
    h_flex,
    input::{Input, InputState},
    label::Label,
    scroll::ScrollableElement,
    v_flex,
};
use gpui_kit::{
    Context, Entity, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Render,
    Size, Subscription, WeakEntity, div, prelude::*, px, size, svg,
};
use isma_domain::blueprint::{
    BlueprintLoopTransaction, BlueprintModel, BlueprintState, BlueprintTransaction,
};

/// Canvas interaction mode, mirroring the reference `EditorMode`: idle, the
/// two-click transition builder, and the two removal modes.
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasMode {
    Idle,
    AddTransition(Vec<String>),
    RemoveState,
    RemoveTransition,
}

const BOX_W: f32 = 180.0;
const BOX_H: f32 = 84.0;
/// Canvas margins around the outermost state box.
const MARGIN: f32 = 240.0;

pub struct BlueprintCanvasView {
    model: BlueprintModel,
    weak: WeakEntity<Self>,
    /// State being dragged: name, pointer offset inside the box.
    dragging: Option<(String, f64, f64)>,
    /// Pointer position and state position when the drag started.
    drag_origin: Option<(f64, f64)>,
    drag_from: Option<(f64, f64)>,
    /// Whether the pointer travelled past the click threshold mid-drag.
    drag_moved: bool,
    mode: CanvasMode,
    /// Name the state being inline-renamed currently carries.
    renaming: Option<String>,
    rename_input: Option<Entity<InputState>>,
    /// Open arrow editor: transaction index with its alias/predicate inputs.
    arrow_editor: Option<(usize, Entity<InputState>, Entity<InputState>)>,
    /// Input observers stay registered while the view lives.
    observers: Vec<Subscription>,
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
            mode: CanvasMode::Idle,
            renaming: None,
            rename_input: None,
            arrow_editor: None,
            observers: Vec::new(),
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
            canvas_position_x: 10.0,
            canvas_position_y: 200.0,
            name,
            text: String::new(),
        });
        cx.notify();
    }

    fn toggle_mode(&mut self, next: CanvasMode, cx: &mut Context<Self>) {
        let active = match (&self.mode, &next) {
            (CanvasMode::Idle, _) => false,
            (CanvasMode::AddTransition(_), CanvasMode::AddTransition(_)) => true,
            (current, candidate) => {
                std::mem::discriminant(current) == std::mem::discriminant(candidate)
            }
        };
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
        self.arrow_editor = None;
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

    fn start_rename(&mut self, name: &str, window: &mut gpui_kit::Window, cx: &mut Context<Self>) {
        if !self.is_user_state(name) {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |input, cx| {
            input.set_value(name.to_string(), window, cx);
        });
        let weak = self.weak.clone();
        let input_for_obs = input.clone();
        let subscription = cx.observe(&input.clone(), move |_, _event, cx| {
            let value = input_for_obs.read_with(cx, |input, _| input.value().to_string());
            if value.is_empty() {
                return;
            }
            let weak = weak.clone();
            let _ = weak.update(cx, move |view, cx| {
                if let Some(current) = view.renaming.clone() {
                    if current != value {
                        view.rename_state(&current, &value);
                    }
                    view.renaming = Some(value);
                }
                cx.notify();
            });
        });
        self.observers.push(subscription);
        self.renaming = Some(name.to_string());
        self.rename_input = Some(input);
        cx.notify();
    }

    fn open_arrow_editor(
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
        let weak = self.weak.clone();
        let weak_alias = weak.clone();
        let weak_predicate = weak.clone();
        let alias_for_obs = alias.clone();
        let predicate_for_obs = predicate.clone();
        let alias_subscription = cx.observe(&alias.clone(), move |_, _event, cx| {
            let value = alias_for_obs.read_with(cx, |input, _| input.value().to_string());
            let weak = weak_alias.clone();
            let _ = weak.update(cx, move |view, cx| {
                if let Some((index, _, _)) = view.arrow_editor {
                    view.model.transactions[index].alias = value.clone();
                    cx.notify();
                }
            });
        });
        let predicate_subscription = cx.observe(&predicate.clone(), move |_, _event, cx| {
            let value = predicate_for_obs.read_with(cx, |input, _| input.value().to_string());
            let weak = weak_predicate.clone();
            let _ = weak.update(cx, move |view, cx| {
                if let Some((index, _, _)) = view.arrow_editor {
                    view.model.transactions[index].predicate = value.clone();
                    cx.notify();
                }
            });
        });
        self.observers.push(alias_subscription);
        self.observers.push(predicate_subscription);
        self.arrow_editor = Some((index, alias, predicate));
        cx.notify();
    }

    fn transaction_hit(&self, point: (f64, f64)) -> Option<usize> {
        self.model
            .transactions
            .iter()
            .enumerate()
            .find_map(|(index, transaction)| {
                let (Some(start), Some(end)) = (
                    self.center(&transaction.start_state_name),
                    self.center(&transaction.end_state_name),
                ) else {
                    return None;
                };
                (point_segment_distance(point, start, end) < 8.0).then_some(index)
            })
    }

    fn loop_hit(&self, point: (f64, f64)) -> Option<usize> {
        self.model
            .loop_transactions
            .iter()
            .enumerate()
            .find_map(|(index, loop_tx)| {
                // The loop arc leaves the top of the box; hit-test its area.
                self.center(&loop_tx.state_name).and_then(|(x, y)| {
                    (point_segment_distance(point, (x, y), (x + 30.0, y - 45.0)) < 45.0)
                        .then_some(index)
                })
            })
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

    /// Moves a state to a new canvas position; used by the drag handlers and
    /// by tests.
    fn move_state_inner(&mut self, name: &str, x: f64, y: f64) {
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
        let mut width = 800.0_f32;
        let mut height = 600.0_f32;
        for state in self.states() {
            width = width.max(state.canvas_position_x as f32 + BOX_W + MARGIN);
            height = height.max(state.canvas_position_y as f32 + BOX_H + MARGIN);
        }
        size(px(width), px(height))
    }

    /// SVG markup for the transition arrows, including the arrow head.
    fn arrow_markup(&self, theme: &Theme) -> String {
        let stroke = hex(theme.colors.muted_foreground);
        let mut markup = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}"><defs><marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M 0 0 L 10 5 L 0 10 z" fill="{stroke}"/></marker></defs>"#,
            w = f32::from(self.canvas_size().width),
            h = f32::from(self.canvas_size().height),
        );
        for transaction in &self.model.transactions {
            if let (Some(start), Some(end)) = (
                self.center(&transaction.start_state_name),
                self.center(&transaction.end_state_name),
            ) {
                markup.push_str(&format!(
                    r#"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="{stroke}" stroke-width="1.5" marker-end="url(#arrow)"/>"#,
                    start.0, end.0, start.1, end.1,
                ));
            }
        }
        for loop_transaction in &self.model.loop_transactions {
            if let Some((x, y)) = self.center(&loop_transaction.state_name) {
                // Self loop: a small arc leaving the top of the box.
                markup.push_str(&format!(
                    r#"<path d="M {x} {y} c 40 -60, 90 -60, 60 0" fill="none" stroke="{stroke}" stroke-width="1.5" marker-end="url(#arrow)"/>"#,
                ));
            }
        }
        markup.push_str("</svg>");
        markup
    }

    fn render_box(&self, state: &BlueprintState, theme: &Theme) -> gpui_kit::AnyElement {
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
                            view.dragging = Some((
                                name.clone(),
                                f64::from(event.position.x) - state_position_x(view, &name),
                                f64::from(event.position.y) - state_position_y(view, &name),
                            ));
                            view.drag_origin =
                                Some((f64::from(event.position.x), f64::from(event.position.y)));
                            view.drag_from = Some((
                                state_position_x(view, &name),
                                state_position_y(view, &name),
                            ));
                            view.drag_moved = false;
                            cx.notify();
                        }
                    });
                },
            )
            .into_any_element()
    }
}

fn state_position_x(view: &BlueprintCanvasView, name: &str) -> f64 {
    view.states()
        .find(|state| state.name == name)
        .map(|state| state.canvas_position_x)
        .unwrap_or(0.0)
}

fn state_position_y(view: &BlueprintCanvasView, name: &str) -> f64 {
    view.states()
        .find(|state| state.name == name)
        .map(|state| state.canvas_position_y)
        .unwrap_or(0.0)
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

fn hex(color: gpui_kit::Hsla) -> String {
    let rgb = color.to_rgb();
    format!(
        "#{:02x}{:02x}{:02x}",
        (rgb.r * 255.0).round() as u8,
        (rgb.g * 255.0).round() as u8,
        (rgb.b * 255.0).round() as u8,
    )
}

impl Render for BlueprintCanvasView {
    fn render(
        &mut self,
        _window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let canvas = self.canvas_size();
        let weak = self.weak.clone();
        let weak_up = weak.clone();
        let weak_down = weak.clone();
        let markup = self.arrow_markup(theme);

        let transition_active = matches!(self.mode, CanvasMode::AddTransition(_));
        let remove_state_active = self.mode == CanvasMode::RemoveState;
        let remove_transition_active = self.mode == CanvasMode::RemoveTransition;
        let weak_add = self.weak.clone();
        let weak_transition = self.weak.clone();
        let weak_remove_state = self.weak.clone();
        let weak_remove_transition = self.weak.clone();
        let toolbar = h_flex()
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
            );

        let mut labels = Vec::new();
        for transaction in &self.model.transactions {
            if let (Some(start), Some(end)) = (
                self.center(&transaction.start_state_name),
                self.center(&transaction.end_state_name),
            ) {
                let text = if transaction.predicate.is_empty() {
                    transaction.alias.clone()
                } else {
                    transaction.predicate.clone()
                };
                if !text.is_empty() {
                    labels.push(((start.0 + end.0) / 2.0, (start.1 + end.1) / 2.0, text));
                }
            }
        }

        let arrow_editor_element =
            self.arrow_editor
                .as_ref()
                .and_then(|(index, alias, predicate)| {
                    let transaction = self.model.transactions.get(*index)?;
                    let start = self.center(&transaction.start_state_name)?;
                    let end = self.center(&transaction.end_state_name)?;
                    Some(
                        div()
                            .absolute()
                            .left(px(((start.0 + end.0) / 2.0 - 100.0) as f32))
                            .top(px(((start.1 + end.1) / 2.0 + 8.0) as f32))
                            .child(
                                v_flex()
                                    .gap_1()
                                    .p_2()
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(theme.colors.border)
                                    .bg(theme.colors.background)
                                    .child(Label::new("Alias (optional)").text_sm())
                                    .child(Input::new(alias))
                                    .child(Label::new("Predicate").text_sm())
                                    .child(Input::new(predicate)),
                            )
                            .into_any_element(),
                    )
                });

        v_flex().flex_1().min_h_0().child(toolbar).child(
            div().flex_1().min_h_0().overflow_y_scrollbar().child(
                div()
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
                                svg()
                                    .w(canvas.width)
                                    .h(canvas.height)
                                    .text_color(theme.colors.muted_foreground)
                                    .data(markup.as_bytes()),
                            ),
                    )
                    .children(labels.into_iter().map(|(x, y, text)| {
                        div()
                            .absolute()
                            .left(px((x - 20.0) as f32))
                            .top(px((y - 10.0) as f32))
                            .child(
                                Label::new(text)
                                    .text_sm()
                                    .text_color(theme.colors.muted_foreground),
                            )
                            .into_any_element()
                    }))
                    .children(arrow_editor_element)
                    .children(self.states().map(|state| self.render_box(state, theme)))
                    .on_mouse_down(
                        MouseButton::Left,
                        move |event: &MouseDownEvent, window, cx| {
                            let _ = weak_down.update(cx, |view, cx| {
                                let point =
                                    (f64::from(event.position.x), f64::from(event.position.y));
                                match view.mode.clone() {
                                    CanvasMode::RemoveTransition => {
                                        if let Some(index) = view.transaction_hit(point) {
                                            view.arrow_editor = None;
                                            view.model.transactions.remove(index);
                                        } else if let Some(index) = view.loop_hit(point) {
                                            view.model.loop_transactions.remove(index);
                                        }
                                        cx.notify();
                                    }
                                    CanvasMode::Idle => {
                                        view.stop_rename(cx);
                                        if view.arrow_editor.is_none()
                                            && let Some(index) = view.transaction_hit(point)
                                        {
                                            view.open_arrow_editor(index, window, cx);
                                        }
                                    }
                                    _ => view.stop_rename(cx),
                                }
                            });
                        },
                    )
                    .on_mouse_move(move |event: &MouseMoveEvent, _window, cx| {
                        let _ = weak.update(cx, |view, cx| {
                            let Some((origin, from)) = view.drag_origin.zip(view.drag_from) else {
                                return;
                            };
                            let Some((name, _, _)) = view.dragging.clone() else {
                                return;
                            };
                            if event.pressed_button != Some(MouseButton::Left) {
                                return;
                            }
                            let dx = f64::from(event.position.x) - origin.0;
                            let dy = f64::from(event.position.y) - origin.1;
                            if dx.abs() > 4.0 || dy.abs() > 4.0 {
                                view.drag_moved = true;
                            }
                            let x = from.0 + dx;
                            let y = from.1 + dy;
                            view.move_state_inner(&name, x, y);
                            cx.notify();
                        });
                    })
                    .on_mouse_up(MouseButton::Left, move |_event, window, cx| {
                        let _ = weak_up.update(cx, |view, cx| {
                            let clicked = !view.drag_moved;
                            let dragged = view.dragging.clone();
                            view.dragging = None;
                            view.drag_origin = None;
                            view.drag_from = None;
                            view.drag_moved = false;
                            if clicked
                                && view.mode == CanvasMode::Idle
                                && let Some((name, _, _)) = dragged
                            {
                                view.start_rename(&name, window, cx);
                            }
                            cx.notify();
                        });
                    }),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Entity, TestAppContext};

    use super::*;

    #[gpui_kit::test]
    fn canvas_renders_a_frame(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (view, context) =
            cx.add_window_view(|_window, cx| BlueprintCanvasView::new(BlueprintModel::empty(), cx));
        let _ = context.draw(
            gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(0.0)),
            gpui_kit::size(gpui_kit::px(800.0), gpui_kit::px(600.0)),
            move |_window, _cx| view.clone().into_any_element(),
        );
    }

    fn canvas(cx: &mut TestAppContext, model: BlueprintModel) -> Entity<BlueprintCanvasView> {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        cx.add_window_view(|_window, cx| BlueprintCanvasView::new(model, cx))
            .0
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
        canvas.update(cx, |canvas, _| canvas.move_state_inner("Idle", 300.0, 50.0));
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
        let markup = canvas.read_with(cx, |canvas, cx| canvas.arrow_markup(cx.theme()));
        assert!(markup.contains("<line"));
        assert!(markup.contains("marker-end"));
    }

    #[gpui_kit::test]
    fn add_transition_mode_creates_transaction_then_loop(cx: &mut TestAppContext) {
        let mut model = BlueprintModel::empty();
        model.states.push(BlueprintState {
            canvas_position_x: 0.0,
            canvas_position_y: 0.0,
            name: "A".into(),
            text: String::new(),
        });
        model.states.push(BlueprintState {
            canvas_position_x: 300.0,
            canvas_position_y: 0.0,
            name: "B".into(),
            text: String::new(),
        });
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

    #[gpui_kit::test]
    fn add_state_picks_next_default_name(cx: &mut TestAppContext) {
        let mut model = BlueprintModel::empty();
        model.states.push(BlueprintState {
            canvas_position_x: 0.0,
            canvas_position_y: 0.0,
            name: "State 1".into(),
            text: String::new(),
        });
        let view = canvas(cx, model);
        view.update(cx, |view, cx| {
            view.add_state(cx);
            assert_eq!(view.model().states.last().unwrap().name, "State 2");
        });
    }
}
