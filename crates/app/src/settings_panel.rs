//! The settings panel: three collapsible sections over the simulation
//! parameters. Matches the reference's post-cleanup panel — Cauchy initials,
//! Integration (Method, Accurate, Accuracy, Stable) and Event detection
//! (In use, Gamma, Low border) — with the reference's enable gates. Unparseable
//! numeric values are marked at the input's trailing lane instead of being
//! silently ignored.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Icon, IndexPath,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    collapsible::Collapsible,
    h_flex,
    input::{InputState, NumberInput},
    label::Label,
    scroll::ScrollableElement,
    searchable_list::SearchableVec,
    select::{Select, SelectState},
    theme::ColorTokens,
    v_flex,
};
use gpui_kit::{
    App, Context, Div, Entity, IntoElement, Subscription, WeakEntity, Window, div, percentage,
    prelude::*,
};
use isma_domain::{external::backends::BackendSpec, simulation_parameters::SimulationParameters};

use crate::state::AppState;

/// Applies one parsed field value to the shared parameters.
type Apply = fn(&mut SimulationParameters, f64);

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
    /// The simulation backend select (the registered backends); the panel
    /// owns the choice — the shell reads it on run and on session persist,
    /// so the select needs no change callback (same as the method select).
    backend: Entity<SelectState<SearchableVec<String>>>,
    /// The registered backends the select lists, in display order.
    backends: Vec<BackendSpec>,
    fields: Fields,
    open_sections: [bool; 4],
    /// Input observers stay registered while the panel lives.
    observers: Vec<Subscription>,
}

impl SettingsPanel {
    pub fn new(
        state: Entity<AppState>,
        backend: Option<BackendSpec>,
        backends: Vec<BackendSpec>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let methods = {
            let parameters = state.read(cx).parameters.clone();
            let names = state.read(cx).methods.clone();
            let selected = names
                .iter()
                .position(|name| *name == parameters.integration_method_parameters.selected_method)
                .map(IndexPath::new);
            cx.new(|cx| SelectState::new(SearchableVec::new(names), selected, window, cx))
        };
        let backend = {
            let names: Vec<String> = backends
                .iter()
                .map(|spec| spec.label().to_string())
                .collect();
            let selected = backend
                .as_ref()
                .and_then(|backend| names.iter().position(|name| *name == backend.label()))
                .map(IndexPath::new);
            cx.new(|cx| SelectState::new(SearchableVec::new(names), selected, window, cx))
        };
        let parameters = state.read(cx).parameters.clone();
        let fields = Fields {
            start: make_field(window, cx, parameters.cauchy_initials.start_time),
            end: make_field(window, cx, parameters.cauchy_initials.end_time),
            step: make_field(window, cx, parameters.cauchy_initials.initial_step),
            accuracy: make_field(
                window,
                cx,
                parameters.integration_method_parameters.accuracy,
            ),
            gamma: make_field(window, cx, parameters.event_detection_parameters.gamma),
            low_border: make_field(window, cx, parameters.event_detection_parameters.low_border),
        };
        let mut panel = Self {
            state: state.clone(),
            methods,
            backend,
            backends,
            fields,
            open_sections: [true; 4],
            observers: Vec::new(),
        };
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

    /// The registered backends the select lists, in display order.
    pub fn backends(&self) -> &[BackendSpec] {
        &self.backends
    }

    /// The method chosen in the select; read on dispatch, so the select
    /// needs no change callback.
    pub fn selected_method(&self, cx: &App) -> Option<String> {
        self.methods
            .read_with(cx, |methods, _| methods.selected_value().cloned())
    }

    /// The backend chosen in the select; read on dispatch (run, session
    /// persist), so the select needs no change callback. `None` when no
    /// backend is declared or nothing is selected.
    pub fn selected_backend(&self, cx: &App) -> Option<BackendSpec> {
        let label = self
            .backend
            .read_with(cx, |select, _| select.selected_value().cloned());
        self.backends
            .iter()
            .find(|spec| Some(spec.label()) == label.as_deref())
            .cloned()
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
            // The observer must never touch this panel: it fires while a
            // field entity updates, and those updates can happen inside a
            // panel update (refresh_gates disabling a gated input), which
            // would re-enter the panel's update lock. Invalid state is
            // therefore derived at render time instead of stored here.
            let subscription = cx.observe(&field.clone(), move |_, _event, cx| {
                let value = field.read_with(cx, |field, _| field.value());
                let Ok(parsed) = value.parse::<f64>() else {
                    return;
                };
                state.update(cx, |state, _| apply(&mut state.parameters, parsed));
            });
            self.observers.push(subscription);
        }
    }
}

/// A fresh input state holding `value`. Fields are created once and mutated
/// in place by the input observers; nothing rebuilds them.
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
        let invalid = self.invalid_fields(cx);
        let colors = cx.theme().semantic_tokens().colors;
        v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .child(self.section(cx, 0, "Cauchy initials", |this| {
                v_flex()
                    .gap_2()
                    .child(parameter_row(
                        "Start",
                        this.number(&this.fields.start, invalid[0], colors),
                    ))
                    .child(parameter_row(
                        "End",
                        this.number(&this.fields.end, invalid[1], colors),
                    ))
                    .child(parameter_row(
                        "Step",
                        this.number(&this.fields.step, invalid[2], colors),
                    ))
            }))
            .child(self.section(cx, 1, "Integration", |this| {
                v_flex()
                    .gap_2()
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
                        this.number(&this.fields.accuracy, invalid[3], colors),
                    ))
                    .child(checkbox_row(
                        "Stable",
                        parameters.integration_method_parameters.is_stable_in_use,
                        state.clone(),
                        panel.clone(),
                        |p, value| p.integration_method_parameters.is_stable_in_use = value,
                    ))
            }))
            .child(self.section(cx, 2, "Event detection", |this| {
                v_flex()
                    .gap_2()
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
                        this.number(&this.fields.gamma, invalid[4], colors),
                    ))
                    .child(parameter_row(
                        "Low border",
                        this.number(&this.fields.low_border, invalid[5], colors),
                    ))
            }))
            .child(self.section(cx, 3, "Backend", |this| {
                v_flex()
                    .gap_2()
                    .child(Select::new(&this.backend).w_full())
                    .child(
                        Label::new(
                            "Each backend compiles and runs the model with its own toolchain; switching backends recompiles the model.",
                        )
                        .text_sm()
                        .text_color(colors.muted_foreground),
                    )
            }))
            .into_any_element()
    }
}

impl SettingsPanel {
    /// Which numeric fields currently hold text that does not parse, in
    /// field order. Derived per render: storing it would require the field
    /// observers to update this panel, and they fire inside field updates
    /// that a panel update can trigger (refresh_gates), re-entering the
    /// panel's update lock.
    fn invalid_fields(&self, cx: &App) -> [bool; 6] {
        [
            &self.fields.start,
            &self.fields.end,
            &self.fields.step,
            &self.fields.accuracy,
            &self.fields.gamma,
            &self.fields.low_border,
        ]
        .map(|field| field.read_with(cx, |field, _| field.value().parse::<f64>().is_err()))
    }

    /// A numeric input; an unparseable text is marked with a trailing alert
    /// icon instead of restyling the input's own border, which owns the focus
    /// ring.
    fn number(
        &self,
        field: &Entity<InputState>,
        invalid: bool,
        colors: ColorTokens,
    ) -> impl IntoElement {
        let input = NumberInput::new(field).flex_1();
        if invalid {
            return input
                .suffix(
                    div()
                        .text_color(colors.destructive)
                        .child(IconName::CircleAlert),
                )
                .into_any_element();
        }
        input.into_any_element()
    }

    /// One collapsible section: a ghost trigger row carrying the title and a
    /// chevron that rotates with the open state, then the body. Built on
    /// `Collapsible` rather than `Accordion` because the latter reserves its
    /// content height through a spring-reveal placeholder that measured far
    /// taller than its child, leaving empty bands between sections.
    fn section(
        &self,
        cx: &mut Context<Self>,
        index: usize,
        title: &str,
        body: impl FnOnce(&Self) -> Div,
    ) -> impl IntoElement {
        let open = self.open_sections[index];
        let panel = cx.entity();
        Collapsible::new()
            .open(open)
            .child(
                Button::new(format!("settings-section-{index}"))
                    .ghost()
                    .w_full()
                    .px_3()
                    .py_2()
                    .aria_expanded(open)
                    .on_click(move |_, _, cx| {
                        panel.update(cx, |panel, cx| {
                            panel.open_sections[index] = !panel.open_sections[index];
                            cx.notify();
                        });
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(Label::new(title.to_string()))
                            .child(
                                Icon::new(IconName::ChevronDown)
                                    .text_color(cx.theme().muted_foreground)
                                    .rotate(percentage(if open { 0.5 } else { 0. })),
                            ),
                    ),
            )
            .content(div().px_3().pb_3().child(body(self)))
    }
}

fn parameter_row(label: &str, control: impl IntoElement) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_2()
        .child(Label::new(label.to_string()).w_20())
        .child(control)
        .into_any_element()
}

fn checkbox_row(
    label: &str,
    checked: bool,
    state: Entity<AppState>,
    panel: WeakEntity<SettingsPanel>,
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
    use crate::test_support::{backends, default_backend};
    use gpui_kit::px;
    use gpui_kit::test::TestWindowExt;

    /// The checkbox handler refreshes the gates inside a panel update; the
    /// field observers that fire (set_disabled notifies on change) must not
    /// update the panel again, or the update lease is re-entered and panics.
    #[gpui_kit::test]
    fn refreshing_gates_from_a_panel_update_does_not_reenter(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let state = cx.new(|_| AppState::new(Vec::new(), Default::default(), None));
        let state_for_view = state.clone();
        let (panel, _context) = cx.add_window_view(move |window, cx| {
            SettingsPanel::new(state_for_view, default_backend(), backends(), window, cx)
        });
        // Flip the gate so the refresh actually changes a disabled input.
        state.update(cx, |state, _| {
            state
                .parameters
                .integration_method_parameters
                .is_accuracy_in_use = true;
        });
        panel.update(cx, |panel, cx| {
            panel.refresh_gates(cx);
            cx.notify();
        });
        let disabled = panel.read_with(cx, |panel, cx| {
            panel
                .fields
                .accuracy
                .read_with(cx, |field, _| field.presentation().is_disabled())
        });
        assert!(!disabled, "the gate opened, the input must be enabled");
    }

    /// Sections must sit flush: everything between two trigger rows is the
    /// first section's content block, and a reserved reveal placeholder (the
    /// old accordion's failure mode) would add far more.
    #[gpui_kit::test]
    fn sections_have_no_empty_band_between_them(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let state = cx.new(|_| AppState::new(Vec::new(), Default::default(), None));
        let handle = cx.add_window(move |window, cx| {
            SettingsPanel::new(state, default_backend(), backends(), window, cx)
        });
        let block = cx
            .update_window(handle.into(), |_, window, cx| {
                window.render_frame(cx);
                let first = window.find("settings-section-0").bounds();
                let second = window.find("settings-section-1").bounds();
                // Everything the first trigger row leaves behind: its
                // section's content block, nothing else.
                second.origin.y - (first.origin.y + first.size.height)
            })
            .unwrap();
        // Three 32px rows, two 8px gaps and the 12px content inset, plus a
        // pixel of slack. A reserved reveal placeholder (the old accordion's
        // failure mode) would add far more.
        assert!(
            block <= px(140.0),
            "empty band inside the first section: {}px",
            block.as_f32()
        );
    }

    #[gpui_kit::test]
    fn settings_panel_renders_a_frame(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let state = cx.new(|_| AppState::new(Vec::new(), Default::default(), None));
        let (panel, context) = cx.add_window_view(move |window, cx| {
            SettingsPanel::new(state.clone(), default_backend(), backends(), window, cx)
        });
        let _ = context.draw(
            gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(0.0)),
            gpui_kit::size(gpui_kit::px(400.0), gpui_kit::px(800.0)),
            move |_window, _cx| panel.clone().into_any_element(),
        );
    }

    /// The backend select starts on the backend the shell resolved (config
    /// layers, stored preference, then the first declaration) and reads back
    /// unchanged.
    #[gpui_kit::test]
    fn backend_select_starts_on_the_resolved_backend(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        for expected in backends() {
            let state = cx.new(|_| AppState::new(Vec::new(), Default::default(), None));
            let all = backends();
            let initial = expected.clone();
            let (panel, _context) = cx.add_window_view(move |window, cx| {
                SettingsPanel::new(state, Some(initial), all, window, cx)
            });
            let selected = panel.read_with(cx, |panel, cx| panel.selected_backend(cx));
            assert_eq!(selected, Some(expected));
        }
    }
}
