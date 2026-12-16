//! Chart variable selection dialog, mirroring the reference
//! `SelectVariablesDialogWindow`: an X-axis picker over the result columns,
//! a multi-select list of Y axes with select-all / unselect-all, and
//! OK / Cancel. On OK the shell hands the result file, the chosen X axis and
//! the chosen Y columns to GrIn; Cancel just closes the dialog.

use std::{collections::HashSet, path::PathBuf};

use gpui_kit::component::{
    IndexPath, WindowExt,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    dialog::DialogFooter,
    h_flex,
    label::Label,
    scroll::ScrollableElement,
    select::{Select, SelectState},
    v_flex,
};
use gpui_kit::{
    App, Entity, FontWeight, IntoElement, ParentElement, Pixels, WeakEntity, Window, prelude::*, px,
};

use crate::shell::ShellView;

/// Column preselected as the X axis when the result file has one.
const DEFAULT_X_AXIS: &str = "TIME";
/// Dialog width.
const DIALOG_WIDTH: Pixels = px(420.0);
/// Maximum height of the Y-axis list.
const Y_LIST_MAX_HEIGHT: Pixels = px(220.0);

/// The user's pick over one result file's columns. The X axis lives in the
/// [`SelectState`] owned by the dialog; this entity tracks the Y selection
/// because the checkbox rows mutate it while the dialog is open.
#[derive(Debug)]
pub struct VariablesSelection {
    columns: Vec<String>,
    y_axes: HashSet<String>,
}

impl VariablesSelection {
    pub fn new(columns: Vec<String>) -> Self {
        Self {
            columns,
            y_axes: HashSet::new(),
        }
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    pub fn y_axes(&self) -> &HashSet<String> {
        &self.y_axes
    }

    pub fn toggle(&mut self, column: &str, selected: bool) {
        if selected {
            self.y_axes.insert(column.to_string());
        } else {
            self.y_axes.remove(column);
        }
    }

    pub fn select_all(&mut self) {
        self.y_axes.extend(self.columns.iter().cloned());
    }

    pub fn clear_all(&mut self) {
        self.y_axes.clear();
    }
}

/// The handles the dialog's closures run on; each closure clones the ones it
/// needs, so the chain of per-purpose clones collapses into one struct.
#[derive(Clone)]
struct DialogHandles {
    selection: Entity<VariablesSelection>,
    x_state: Entity<SelectState<Vec<String>>>,
    shell: WeakEntity<ShellView>,
    file: PathBuf,
}

/// Opens the dialog over `window`. `shell` receives the launch callback once
/// the user confirms; the caller owns `file` and `columns`.
pub fn open(
    window: &mut Window,
    shell: &WeakEntity<ShellView>,
    file: PathBuf,
    columns: Vec<String>,
    cx: &mut App,
) {
    let selection = cx.new(|_| VariablesSelection::new(columns.clone()));
    let default_row = columns
        .iter()
        .position(|column| column == DEFAULT_X_AXIS)
        .unwrap_or_default();
    let x_state =
        cx.new(|cx| SelectState::new(columns, Some(IndexPath::new(default_row)), window, cx));
    let handles = DialogHandles {
        selection: selection.clone(),
        x_state: x_state.clone(),
        shell: shell.clone(),
        file: file.clone(),
    };
    window.open_alert_dialog(cx, move |alert, _, _| {
        alert
            .confirm()
            .title("Select Variables for Chart")
            .width(DIALOG_WIDTH)
            .content({
                let DialogHandles {
                    selection, x_state, ..
                } = handles.clone();
                move |content, _window, cx| {
                    let rows: Vec<_> = selection
                        .read(cx)
                        .columns()
                        .iter()
                        .map(|column| {
                            let selected = selection.read(cx).y_axes().contains(column);
                            let selection = selection.clone();
                            let column = column.clone();
                            Checkbox::new(column.clone())
                                .label(column.clone())
                                .checked(selected)
                                .on_click(move |checked, window, cx| {
                                    selection
                                        .update(cx, |state, _| state.toggle(&column, *checked));
                                    window.refresh();
                                })
                                .into_any_element()
                        })
                        .collect();
                    let select_all = selection.clone();
                    let unselect_all = selection.clone();
                    content
                        .child(Label::new("X-Axis:").font_weight(FontWeight::SEMIBOLD))
                        .child(Select::new(&x_state))
                        .child(
                            Label::new("Y-Axis (multi-select):").font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(
                            v_flex()
                                .max_h(Y_LIST_MAX_HEIGHT)
                                .overflow_y_scrollbar()
                                .children(rows),
                        )
                        .child(
                            v_flex().gap_2().child(
                                h_flex().justify_end().gap_2().children([
                                    Button::new("select-all-variables")
                                        .label("Select All")
                                        .outline()
                                        .on_click(move |_, window, cx| {
                                            select_all.update(cx, |state, _| state.select_all());
                                            window.refresh();
                                        }),
                                    Button::new("unselect-all-variables")
                                        .label("Unselect All")
                                        .outline()
                                        .on_click(move |_, window, cx| {
                                            unselect_all.update(cx, |state, _| state.clear_all());
                                            window.refresh();
                                        }),
                                ]),
                            ),
                        )
                }
            })
            .footer({
                let DialogHandles {
                    selection,
                    x_state,
                    shell,
                    file,
                } = handles.clone();
                DialogFooter::new()
                    .child({
                        Button::new("variables-ok").label("OK").primary().on_click(
                            move |_event, window, cx| {
                                let Some(x_axis) = x_state.read(cx).selected_value().cloned()
                                else {
                                    window.close_dialog(cx);
                                    return;
                                };
                                let y_axes = selection.read(cx).y_axes().iter().cloned().collect();
                                let shell = shell.clone();
                                let file = file.clone();
                                let _ = shell.update(cx, |shell, cx| {
                                    shell.launch_grin(file, x_axis, y_axes, cx);
                                });
                                window.close_dialog(cx);
                            },
                        )
                    })
                    .child({
                        Button::new("variables-cancel").label("Cancel").on_click(
                            move |_event, window, cx| {
                                window.close_dialog(cx);
                            },
                        )
                    })
            })
    });
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use gpui_kit::TestAppContext;

    use super::*;

    #[test]
    fn selection_tracks_toggles_and_bulk_operations() {
        let mut selection = VariablesSelection::new(vec![
            DEFAULT_X_AXIS.to_string(),
            "x".to_string(),
            "y".to_string(),
        ]);
        assert!(selection.y_axes().is_empty());
        selection.toggle("x", true);
        selection.toggle("y", true);
        selection.toggle("x", false);
        assert_eq!(selection.y_axes().len(), 1);
        selection.select_all();
        assert_eq!(selection.y_axes().len(), 3);
        selection.clear_all();
        assert!(selection.y_axes().is_empty());
    }

    #[gpui_kit::test]
    async fn dialog_opens_over_the_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::component::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (shell, _context) = cx.add_window_view(|window, cx| {
            ShellView::new(Vec::new(), Default::default(), window, cx)
        });
        let shell = shell.downgrade();
        let opening = cx.update(|cx| {
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |_window, cx| {
                cx.new(|_cx| gpui_kit::EmptyView)
            })
        });
        let (handle, _root) = opening.await.expect("window opens in tests");
        let columns = vec![DEFAULT_X_AXIS.to_string(), "x".to_string(), "y".to_string()];
        let probe_handle = handle;
        handle
            .update(cx, |_root, window, cx| {
                open(
                    window,
                    &shell,
                    PathBuf::from("/tmp/isma-result.bin"),
                    columns,
                    cx,
                );
            })
            .expect("window alive");
        let active = probe_handle
            .update(cx, |_root, window, cx| window.has_active_dialog(cx))
            .expect("window alive");
        assert!(active);
    }
}
