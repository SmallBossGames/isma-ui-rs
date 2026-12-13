//! The settings panel: three collapsible sections over the simulation
//! parameters. Matches the reference's post-cleanup panel — Cauchy Initials,
//! Integration (Method, Accurate, Accuracy, Stable) and Event Detection
//! (In use, Gamma, Low border) — with the reference's enable gates.

use gpui_kit::component::{
    IndexPath,
    button::Button,
    checkbox::Checkbox,
    collapsible::Collapsible,
    h_flex,
    input::{InputState, NumberInput},
    label::Label,
    scroll::ScrollableElement,
    searchable_list::SearchableVec,
    select::{Select, SelectState},
    v_flex,
};
use gpui_kit::{App, Context, Div, Entity, IntoElement, Window, div, prelude::*};
use isma_domain::simulation_parameters::SimulationParameters;

use crate::state::AppState;

/// The six numeric fields, one per editable parameter.
struct Fields {
    start: Entity<InputState>,
    end: Entity<InputState>,
    step: Entity<InputState>,
    accuracy: Entity<InputState>,
    gamma: Entity<InputState>,
    low_border: Entity<InputState>,
}

pub struct SettingsPanel {
    state: Entity<AppState>,
    methods: Entity<SelectState<SearchableVec<String>>>,
    fields: Fields,
    open_sections: [bool; 3],
    /// Input observers stay registered while the panel lives.
    observers: Vec<gpui_kit::Subscription>,
}

impl SettingsPanel {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let methods = {
            let parameters = state.read(cx).parameters.clone();
            let names = state.read(cx).methods.clone();
            let selected = names
                .iter()
                .position(|name| *name == parameters.integration_method_parameters.selected_method)
                .map(IndexPath::new);
            cx.new(|cx| SelectState::new(SearchableVec::new(names), selected, window, cx))
        };
        let mut panel = Self {
            state: state.clone(),
            methods,
            fields: Fields {
                start: cx.new(|cx| InputState::new(window, cx)),
                end: cx.new(|cx| InputState::new(window, cx)),
                step: cx.new(|cx| InputState::new(window, cx)),
                accuracy: cx.new(|cx| InputState::new(window, cx)),
                gamma: cx.new(|cx| InputState::new(window, cx)),
                low_border: cx.new(|cx| InputState::new(window, cx)),
            },
            open_sections: [true; 3],
            observers: Vec::new(),
        };
        let parameters = state.read(cx).parameters.clone();
        panel.fields.start = make_field(window, cx, parameters.cauchy_initials.start_time);
        panel.fields.end = make_field(window, cx, parameters.cauchy_initials.end_time);
        panel.fields.step = make_field(window, cx, parameters.cauchy_initials.initial_step);
        panel.fields.accuracy = make_field(
            window,
            cx,
            parameters.integration_method_parameters.accuracy,
        );
        panel.fields.gamma = make_field(window, cx, parameters.event_detection_parameters.gamma);
        panel.fields.low_border =
            make_field(window, cx, parameters.event_detection_parameters.low_border);
        panel.observe_fields(cx);
        panel.refresh_gates(cx);
        panel
    }

    /// Mirrors the reference's enable gates onto the inputs: Cauchy fields
    /// follow `in_use`, Accuracy follows `accurate_in_use`, Gamma and Low
    /// border follow the event-detection gate.
    fn refresh_gates(&mut self, cx: &mut Context<Self>) {
        let parameters = self.state.read(cx).parameters.clone();
        let event = parameters
            .event_detection_parameters
            .is_event_detection_in_use;
        let gates: [(&Entity<InputState>, bool); 3] = [
            (
                &self.fields.accuracy,
                parameters.integration_method_parameters.is_accuracy_in_use,
            ),
            (&self.fields.gamma, event),
            (&self.fields.low_border, event),
        ];
        for (field, enabled) in gates {
            let field = field.clone();
            field.update(cx, |field, cx| field.set_disabled(!enabled, cx));
        }
    }

    /// The method chosen in the select; read on dispatch, so the select
    /// needs no change callback.
    pub fn selected_method(&self, cx: &App) -> Option<String> {
        self.methods
            .read_with(cx, |methods, _| methods.selected_value().cloned())
    }

    /// User edits flow into the shared parameters.
    fn observe_fields(&mut self, cx: &mut Context<Self>) {
        let fields: [(Entity<InputState>, Apply); 6] = [
            (self.fields.start.clone(), |p, v| {
                p.cauchy_initials.start_time = v
            }),
            (self.fields.end.clone(), |p, v| {
                p.cauchy_initials.end_time = v
            }),
            (self.fields.step.clone(), |p, v| {
                p.cauchy_initials.initial_step = v
            }),
            (self.fields.accuracy.clone(), |p, v| {
                p.integration_method_parameters.accuracy = v
            }),
            (self.fields.gamma.clone(), |p, v| {
                p.event_detection_parameters.gamma = v
            }),
            (self.fields.low_border.clone(), |p, v| {
                p.event_detection_parameters.low_border = v
            }),
        ];
        for (field, apply) in fields {
            let state = self.state.clone();
            let subscription = cx.observe(&field.clone(), move |_, _event, cx| {
                let value = field.read_with(cx, |field, _| field.value());
                let Ok(parsed) = value.parse::<f64>() else {
                    return;
                };
                state.update(cx, |state, _| apply(&mut state.parameters, parsed));
                cx.notify();
            });
            self.observers.push(subscription);
        }
    }
}

/// Applies one parsed field value to the shared parameters.
type Apply = fn(&mut SimulationParameters, f64);

/// A fresh input state holding `value`. Inputs carry their own editing
/// state, so external changes rebuild them; the reference loads settings
/// once per session, so this is rare.
fn make_field(
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
    value: f64,
) -> Entity<InputState> {
    let text = format_number(value);
    let window_ref = &mut *window;
    cx.new(move |cx| {
        let mut field = InputState::new(window_ref, cx);
        field.set_value(text, window_ref, cx);
        field
    })
}

/// Reference-style double formatting: shortest round-trip with a decimal
/// point, so `10` stores as `10.0`.
pub fn format_number(value: f64) -> String {
    let text = value.to_string();
    if text.contains('.') || text.contains('e') || text.contains('E') {
        text
    } else {
        format!("{text}.0")
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let parameters = self.state.read(cx).parameters.clone();
        let state = self.state.clone();
        let panel = cx.entity().downgrade();
        v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .child(self.section(cx, 0, "Cauchy Initials", |this| {
                v_flex()
                    .gap_1()
                    .child(parameter_row("Start", this.number(&this.fields.start)))
                    .child(parameter_row("End", this.number(&this.fields.end)))
                    .child(parameter_row("Step", this.number(&this.fields.step)))
            }))
            .child(self.section(cx, 1, "Integration", |this| {
                v_flex()
                    .gap_1()
                    .child(parameter_row("Method", Select::new(&this.methods).flex_1()))
                    .child(checkbox_row(
                        "Accurate",
                        parameters.integration_method_parameters.is_accuracy_in_use,
                        state.clone(),
                        panel.clone(),
                        |p, value| p.integration_method_parameters.is_accuracy_in_use = value,
                    ))
                    .child(parameter_row(
                        "Accuracy",
                        NumberInput::new(&this.fields.accuracy).flex_1(),
                    ))
                    .child(checkbox_row(
                        "Stable",
                        parameters.integration_method_parameters.is_stable_in_use,
                        state.clone(),
                        panel.clone(),
                        |p, value| p.integration_method_parameters.is_stable_in_use = value,
                    ))
            }))
            .child(self.section(cx, 2, "Event Detection", |this| {
                v_flex()
                    .gap_1()
                    .child(checkbox_row(
                        "In use",
                        parameters
                            .event_detection_parameters
                            .is_event_detection_in_use,
                        state.clone(),
                        panel.clone(),
                        |p, value| p.event_detection_parameters.is_event_detection_in_use = value,
                    ))
                    .child(parameter_row(
                        "Gamma",
                        NumberInput::new(&this.fields.gamma).flex_1(),
                    ))
                    .child(parameter_row(
                        "Low border",
                        NumberInput::new(&this.fields.low_border).flex_1(),
                    ))
            }))
            .into_any_element()
    }
}

impl SettingsPanel {
    fn number(&self, field: &Entity<InputState>) -> impl IntoElement {
        NumberInput::new(field).flex_1()
    }

    fn section(
        &mut self,
        cx: &mut Context<Self>,
        index: usize,
        title: &str,
        body: impl FnOnce(&mut SettingsPanel) -> Div,
    ) -> impl IntoElement {
        let open = self.open_sections[index];
        let panel = cx.entity();
        Collapsible::new()
            .open(open)
            .child(
                Button::new(format!("settings-section-{index}"))
                    .label(title.to_string())
                    .outline()
                    .compact()
                    .aria_expanded(open)
                    .on_click(move |_, _, cx| {
                        panel.update(cx, |panel, cx| {
                            panel.open_sections[index] = !panel.open_sections[index];
                            cx.notify();
                        });
                    }),
            )
            .content(div().px_2().pb_2().child(body(self)))
    }
}

fn parameter_row(label: &str, control: impl IntoElement) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_2()
        .child(Label::new(label.to_string()).w_24())
        .child(control)
        .into_any_element()
}

fn checkbox_row(
    label: &str,
    checked: bool,
    state: Entity<AppState>,
    panel: gpui_kit::WeakEntity<SettingsPanel>,
    write: fn(&mut SimulationParameters, bool),
) -> impl IntoElement {
    parameter_row(
        label,
        Checkbox::new(format!("settings-{label}"))
            .checked(checked)
            .on_click(move |checked, _, cx| {
                state.update(cx, |state, _| write(&mut state.parameters, *checked));
                let _ = panel.update(cx, |panel, cx| {
                    panel.refresh_gates(cx);
                    cx.notify();
                });
            })
            .flex_1(),
    )
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext, TestAppContext};

    use super::*;
    use crate::state::AppState;

    #[gpui_kit::test]
    fn settings_panel_renders_a_frame(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let state = cx.new(|_| AppState::new(Vec::new(), Default::default()));
        let (panel, context) =
            cx.add_window_view(move |window, cx| SettingsPanel::new(state.clone(), window, cx));
        let _ = context.draw(
            gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(0.0)),
            gpui_kit::size(gpui_kit::px(400.0), gpui_kit::px(800.0)),
            move |_window, _cx| panel.clone().into_any_element(),
        );
    }
}
