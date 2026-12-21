//! The full simulation-error dialog: a failed run's complete failure text —
//! tool name, exit code and the runner's stderr, untruncated — plus the run
//! context, opened on demand from a failed task. The tasks popover shows
//! only a one-line excerpt (`ellipsis`); this dialog is the whole story,
//! scrollable in both directions so nothing is cropped.

use gpui_kit::component::{
    ActiveTheme, WindowExt,
    button::{Button, ButtonVariants},
    dialog::DialogFooter,
    label::Label,
    scroll::ScrollableElement,
    separator::Separator,
    v_flex,
};
use gpui_kit::{App, FontWeight, ParentElement, Pixels, Window, prelude::*, px};

/// Dialog width.
const DIALOG_WIDTH: Pixels = px(640.0);
/// Maximum height of the error-text block; longer text scrolls instead of
/// being cropped.
const MESSAGE_MAX_HEIGHT: Pixels = px(360.0);

/// Opens the dialog over `window`: the full failure `message` plus the run
/// `context` snapshot (backend, method, range, model path) when known.
pub fn open(
    window: &mut Window,
    task_id: usize,
    message: String,
    context: Option<String>,
    cx: &mut App,
) {
    // One label per line: gpui labels render single-line, and the container
    // scrolls in both directions, so long stderr lines stay fully readable.
    let lines: Vec<String> = message.split('\n').map(str::to_string).collect();
    window.open_dialog(cx, move |dialog, _window, _cx| {
        // The builder is `Fn` (the dialog can re-render): each inner closure
        // clones what it moves in, as the variables dialog does.
        let context = context.clone();
        let lines = lines.clone();
        dialog
            .title(format!("Simulation error — Task #{task_id}"))
            .width(DIALOG_WIDTH)
            .content(move |content, _window, cx| {
                let mut content = content;
                if let Some(context) = context.as_deref() {
                    content = content
                        .child(Label::new("Run context").font_weight(FontWeight::SEMIBOLD))
                        .child(
                            v_flex().children(
                                context
                                    .lines()
                                    .map(|line| {
                                        Label::new(line.to_string())
                                            .text_sm()
                                            .text_color(cx.theme().muted_foreground)
                                    })
                                    .collect::<Vec<_>>(),
                            ),
                        );
                }
                content
                    .child(Separator::horizontal().my_1())
                    .child(Label::new("Error").font_weight(FontWeight::SEMIBOLD))
                    .child(
                        v_flex()
                            .max_h(MESSAGE_MAX_HEIGHT)
                            // Both axes: long stderr lines scroll
                            // horizontally instead of being cropped.
                            .overflow_scrollbar()
                            .children(
                                lines
                                    .iter()
                                    .map(|line| Label::new(line.clone()).text_sm())
                                    .collect::<Vec<_>>(),
                            ),
                    )
            })
            .footer(
                DialogFooter::new().child(
                    Button::new("error-close")
                        .label("Close")
                        .primary()
                        .on_click(move |_event, window, cx| {
                            window.close_dialog(cx);
                        }),
                ),
            )
    });
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::WindowExt;
    use gpui_kit::{AppContext, TestAppContext};

    use super::open;
    use crate::shell::ShellView;
    use isma_domain::external::dtos::SimulationBackend;

    /// The dialog opens over any window and registers as the active dialog:
    /// the headless smoke proves the wiring (title, context, message lines
    /// and footer build without panicking).
    #[gpui_kit::test]
    async fn error_dialog_opens_with_the_full_message(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::component::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (_shell, _context) = cx.add_window_view(|window, cx| {
            ShellView::new(
                Vec::new(),
                Default::default(),
                SimulationBackend::Jvm,
                window,
                cx,
            )
        });
        let opening = cx.update(|cx| {
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |_window, cx| {
                cx.new(|_cx| gpui_kit::EmptyView)
            })
        });
        let (handle, _root) = opening.await.expect("window opens in tests");
        let message = "simulation-runner-cli exited with code 1: simulation-runner: model failed\n\tat step 42"
            .to_string();
        handle
            .update(cx, |_root, window, cx| {
                open(
                    window,
                    3,
                    message,
                    Some("Backend: jvm\nMethod: euler".to_string()),
                    cx,
                );
            })
            .expect("window alive");
        let active = handle
            .update(cx, |_root, window, cx| window.has_active_dialog(cx))
            .expect("window alive");
        assert!(active);
    }
}
