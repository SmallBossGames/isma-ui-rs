//! The problems panel: the bottom dock listing the active project's compiler
//! diagnostics, VS Code's Problems view. Each row carries the severity icon,
//! the `row:col` position, the offending source line and the message;
//! clicking a row jumps the editor caret to the position. The header holds
//! the collapse toggle, the count badge and the filter; the body switches
//! between the rows, the empty state and the stale-source state.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    label::Label,
    scroll::ScrollableElement,
    theme::ColorTokens,
    v_flex,
};
use gpui_kit::{
    App, ClickEvent, CursorStyle, Entity, IntoElement, Pixels, WeakEntity, div, prelude::*, px,
};

use crate::shell::ShellView;

/// Header strip height; the default filter input is 32px tall, so the strip
/// leaves vertical margin around it instead of clipping it flush to the edges.
const HEADER_HEIGHT: Pixels = px(40.0);
/// List height while the panel is open; the rows scroll inside it.
const LIST_HEIGHT: Pixels = px(160.0);
/// Filter field width.
const FILTER_WIDTH: Pixels = px(220.0);

/// One problems-panel row: the diagnostic's 1-based row and 0-based column
/// (both negative for positionless diagnostics), the source line it points
/// at (empty when there is none) and the message.
pub struct ProblemRow {
    pub row: i32,
    pub col: i32,
    pub context: String,
    pub message: String,
}

impl ProblemRow {
    /// Whether the diagnostic carries a source position to jump to.
    fn positioned(&self) -> bool {
        self.row >= 1 && self.col >= 0
    }

    /// The `row:col` label; positionless diagnostics read as an em dash.
    fn position(&self) -> String {
        if self.positioned() {
            format!("{}:{}", self.row, self.col)
        } else {
            "—".to_string()
        }
    }
}

/// Whether `row` matches the filter text: a case-insensitive substring of
/// the message, the source context or the `row:col` position. An empty
/// filter matches everything.
pub fn problem_matches(row: &ProblemRow, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    let filter = filter.to_lowercase();
    row.message.to_lowercase().contains(&filter)
        || row.context.to_lowercase().contains(&filter)
        // The em dash of a positionless row is a display placeholder, not
        // a position: it never matches a filter.
        || (row.positioned() && row.position().to_lowercase().contains(&filter))
}

/// Renders the panel: the header row (toggle, title, count badge, filter)
/// and, while open, the list of `rows` or the empty/stale state. `total` is
/// the unfiltered diagnostic count behind the badge; `stale` marks
/// diagnostics whose source no longer matches the project's current text.
/// Owned inputs, like the tasks popover: the returned element outlives this
/// call.
pub fn render(
    rows: Vec<ProblemRow>,
    total: usize,
    stale: bool,
    filter: Entity<InputState>,
    open: bool,
    shell: WeakEntity<ShellView>,
    cx: &mut App,
) -> impl IntoElement {
    let colors = cx.theme().semantic_tokens().colors;
    let mono = cx.theme().mono_font_family.clone();
    let border = cx.theme().border;

    let toggle_shell = shell.clone();
    let toggle = Button::new("problems-toggle")
        .ghost()
        .compact()
        .icon(if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        })
        .aria_expanded(open)
        .tooltip(if open {
            "Hide problems"
        } else {
            "Show problems"
        })
        .on_click(move |_: &ClickEvent, _, cx| {
            let _ = toggle_shell.update(cx, |shell, cx| {
                shell.toggle_problems();
                cx.notify();
            });
        });

    let header = h_flex()
        .h(HEADER_HEIGHT)
        .items_center()
        .gap_2()
        .px_2()
        .child(toggle)
        .child(
            div()
                .text_color(colors.destructive)
                .child(IconName::CircleAlert),
        )
        .child(Label::new("Problems"))
        .when(total > 0, |this| {
            this.child(
                Label::new(total.to_string())
                    .text_xs()
                    .text_color(colors.destructive_foreground)
                    .bg(colors.destructive)
                    .rounded(px(4.0))
                    .px_1p5(),
            )
        })
        .child(div().flex_1())
        // White-on-white reads as floating text; a muted fill supplies the
        // background contrast that defines the input as a field.
        .child(Input::new(&filter).w(FILTER_WIDTH).bg(colors.muted));

    let body = if stale {
        empty_state(
            "Source edited since the last check — verify again to refresh.",
            &colors,
        )
    } else if total == 0 {
        empty_state("No problems detected.", &colors)
    } else if rows.is_empty() {
        empty_state("No problems match the filter.", &colors)
    } else {
        v_flex()
            .h(LIST_HEIGHT)
            .overflow_y_scrollbar()
            .children(
                rows.into_iter()
                    .enumerate()
                    .map(|(index, row)| problem_row(row, index, &shell, &colors, &mono))
                    .collect::<Vec<_>>(),
            )
            .into_any_element()
    };

    v_flex()
        .w_full()
        .border_t_1()
        .border_color(border)
        .child(header)
        .when(open, |this| this.child(body))
        .into_any_element()
}

/// One problems row: severity icon, position, source context, message. The
/// whole row jumps the editor when the diagnostic carries a position; the
/// row's element id keeps gpui's hover state per row.
fn problem_row(
    row: ProblemRow,
    index: usize,
    shell: &WeakEntity<ShellView>,
    colors: &ColorTokens,
    mono: &gpui_kit::SharedString,
) -> gpui_kit::AnyElement {
    let shell = shell.clone();
    let target = (row.row, row.col);
    let position = row.position();
    let context = row.context.clone();
    let message = row.message.clone();
    let positioned = row.positioned();

    let row_element = h_flex()
        .items_center()
        .gap_2()
        .px_2()
        .text_sm()
        .child(
            div()
                .text_color(colors.destructive)
                .child(IconName::CircleAlert),
        )
        .child(
            Label::new(position)
                .w_16()
                .text_right()
                .font_family(mono.clone())
                .text_color(colors.muted_foreground),
        )
        .child(
            Label::new(context)
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(mono.clone())
                .text_color(colors.muted_foreground),
        )
        .child(Label::new(message).flex_1().min_w_0().truncate());

    if positioned {
        // `.id` wraps the div into gpui's stateful form, which is what
        // carries the click listener.
        row_element
            .cursor(CursorStyle::PointingHand)
            .id(format!("problem-row-{index}"))
            .on_click(move |_: &ClickEvent, window, cx| {
                let _ = shell.update(cx, |shell, cx| {
                    shell.jump_to_problem(target.0, target.1, window, cx);
                });
            })
            .into_any_element()
    } else {
        row_element.into_any_element()
    }
}

/// The centered muted state line the panel body falls back to.
fn empty_state(text: &str, colors: &ColorTokens) -> gpui_kit::AnyElement {
    div()
        .h(LIST_HEIGHT)
        .items_center()
        .justify_center()
        .child(Label::new(text.to_string()).text_color(colors.muted_foreground))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(row: i32, col: i32, context: &str, message: &str) -> ProblemRow {
        ProblemRow {
            row,
            col,
            context: context.to_string(),
            message: message.to_string(),
        }
    }

    /// The filter is a case-insensitive substring of the message, the source
    /// context or the position; empty matches everything.
    #[test]
    fn filter_matches_message_context_and_position() {
        let subject = row(3, 7, "state Main (x0) {", "unknown token at: '#'");
        assert!(problem_matches(&subject, ""));
        assert!(problem_matches(&subject, "UNKNOWN"));
        assert!(problem_matches(&subject, "state main"));
        assert!(problem_matches(&subject, "3:7"));
        assert!(!problem_matches(&subject, "nope"));
        // Positionless diagnostics keep matching on message and context.
        let bare = row(-1, -1, "", "semantic error");
        assert!(problem_matches(&bare, "semantic"));
        assert!(!problem_matches(&bare, "—"));
    }

    /// Positionless diagnostics (row or column negative) render an em dash
    /// position and are not jump targets.
    #[test]
    fn positionless_rows_read_as_an_em_dash() {
        assert_eq!(row(3, 7, "", "").position(), "3:7");
        assert_eq!(row(-1, -1, "", "").position(), "—");
        assert!(!row(-1, -1, "", "").positioned());
        assert!(row(1, 0, "", "").positioned());
    }
}
