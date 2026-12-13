//! The project text editor: a line buffer with a caret, Lisma-style token
//! coloring and keyboard editing. The reference editor is an LSP-backed
//! control; this view covers the editing surface (insert, delete, caret
//! movement) plus the token colors the reference paints.

use std::{ops::Range, sync::Arc};

use gpui_kit::component::{
    ActiveTheme, Theme, h_flex, label::Label, scroll::ScrollableElement, v_flex,
};
use gpui_kit::{
    Context, FocusHandle, Hsla, IntoElement, KeyDownEvent, Render, WeakEntity, div, prelude::*, px,
};
use isma_domain::external::lsp::{LspClient, Token};

/// Words the Lisma lexer treats as keywords; anything else identifier-shaped
/// keeps the default foreground.
const KEYWORDS: &[&str] = &[
    "and",
    "block",
    "boolean",
    "case",
    "class",
    "const",
    "default",
    "def",
    "double",
    "else",
    "enum",
    "event",
    "false",
    "fn",
    "for",
    "fork",
    "fun",
    "if",
    "import",
    "in",
    "initial",
    "int",
    "interface",
    "join",
    "let",
    "match",
    "new",
    "nil",
    "not",
    "or",
    "package",
    "par",
    "private",
    "protected",
    "public",
    "return",
    "seq",
    "state",
    "static",
    "string",
    "struct",
    "super",
    "this",
    "true",
    "transition",
    "val",
    "var",
    "void",
    "when",
    "while",
];

/// One colored span of a line, in byte offsets.
struct Span {
    range: Range<usize>,
    color: Hsla,
}

pub struct TextView {
    lines: Vec<String>,
    caret: (usize, usize),
    focus_handle: FocusHandle,
    /// LSP session for this document; `None` keeps the local tokenizer.
    lsp: Option<Arc<LspClient>>,
    doc_id: Option<String>,
    /// Semantic tokens from the last applied response.
    server_tokens: Vec<Token>,
    /// Version of the applied response; older responses are dropped.
    applied_version: u64,
    next_version: u64,
}

impl TextView {
    pub fn new(text: &str, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        Self {
            lines: text.split('\n').map(str::to_string).collect(),
            caret: (0, 0),
            focus_handle,
            lsp: None,
            doc_id: None,
            server_tokens: Vec::new(),
            applied_version: 0,
            next_version: 0,
        }
    }

    /// Starts server-driven highlighting for this document. Highlighting is
    /// best-effort: failures keep the local tokenizer, like the reference.
    pub fn attach_lsp(&mut self, client: Arc<LspClient>, doc_id: String, cx: &mut Context<Self>) {
        self.lsp = Some(client);
        self.doc_id = Some(doc_id);
        self.request_tokens(cx);
    }

    fn request_tokens(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(doc_id)) = (self.lsp.clone(), self.doc_id.clone()) else {
            return;
        };
        self.next_version += 1;
        let version = self.next_version;
        let text = self.text();
        let _task = cx.spawn(async move |view, cx| {
            if let Ok(tokens) = client.semantic_tokens(&doc_id, &text) {
                let _ = view.update(cx, |view, cx| view.apply_tokens(tokens, version, cx));
            }
        });
    }

    fn apply_tokens(&mut self, tokens: Vec<Token>, version: u64, cx: &mut Context<Self>) {
        if version < self.applied_version {
            return;
        }
        self.applied_version = version;
        self.server_tokens = tokens;
        cx.notify();
    }

    /// Colored spans for `index` from the server tokens, or `None` when the
    /// document has no (yet) applied response.
    fn server_spans(&self, index: usize, line: &str, theme: &Theme) -> Option<Vec<Span>> {
        if self.server_tokens.is_empty() {
            return None;
        }
        let mut spans: Vec<Span> = self
            .server_tokens
            .iter()
            .filter(|token| token.line as usize == index)
            .map(|token| {
                let byte = |column: usize| {
                    line.char_indices()
                        .nth(column)
                        .map(|(byte, _)| byte)
                        .unwrap_or(line.len())
                };
                let start = byte(token.start_char.max(0) as usize);
                let end = byte((token.start_char + token.length).max(0) as usize);
                Span {
                    range: start..end,
                    color: Self::color_for(&token.token_type, theme),
                }
            })
            .filter(|span| span.range.start < span.range.end)
            .collect();
        spans.sort_by_key(|span| span.range.start);
        let mut kept: Vec<Span> = Vec::with_capacity(spans.len());
        let mut cursor = 0;
        for span in spans {
            if span.range.start >= cursor {
                cursor = span.range.end;
                kept.push(span);
            }
        }
        Some(kept)
    }

    fn color_for(token_type: &str, theme: &Theme) -> Hsla {
        if token_type.contains("comment") {
            theme.colors.muted_foreground
        } else if token_type.contains("string") {
            theme.colors.button_success
        } else if token_type.contains("number") || token_type.contains("literal") {
            theme.colors.button_warning
        } else if token_type.contains("keyword") || token_type.contains("storage") {
            theme.colors.accent
        } else {
            theme.colors.foreground
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    fn line(&self) -> &str {
        self.lines
            .get(self.caret.0)
            .map(String::as_str)
            .unwrap_or("")
    }

    /// Byte offset of a character column in `line`.
    fn byte_at(line: &str, column: usize) -> usize {
        line.char_indices()
            .nth(column)
            .map(|(byte, _)| byte)
            .unwrap_or(line.len())
    }

    fn clamp_caret(&mut self) {
        let line = self.caret.0.min(self.lines.len().saturating_sub(1));
        let column = self.caret.1.min(self.line().chars().count());
        self.caret = (line, column);
    }

    pub fn insert_char(&mut self, ch: char, cx: &mut Context<Self>) {
        let (line, column) = self.caret;
        let byte = Self::byte_at(&self.lines[line], column);
        self.lines[line].insert(byte, ch);
        self.caret = (line, column + 1);
        self.request_tokens(cx);
        cx.notify();
    }

    pub fn backspace(&mut self, cx: &mut Context<Self>) {
        let (line, column) = self.caret;
        if column > 0 {
            let byte = Self::byte_at(&self.lines[line], column - 1);
            self.lines[line].remove(byte);
            self.caret = (line, column - 1);
        } else if line > 0 {
            let previous = self.lines.remove(line - 1);
            let column = previous.chars().count();
            let current = std::mem::take(&mut self.lines[line - 1]);
            self.lines[line - 1] = format!("{previous}{current}");
            self.caret = (line - 1, column);
        }
        self.request_tokens(cx);
        cx.notify();
    }

    pub fn delete(&mut self, cx: &mut Context<Self>) {
        let (line, column) = self.caret;
        let char_count = self.lines[line].chars().count();
        if column < char_count {
            let byte = Self::byte_at(&self.lines[line], column);
            self.lines[line].remove(byte);
        } else if line + 1 < self.lines.len() {
            let next = self.lines.remove(line + 1);
            self.lines[line].push_str(&next);
        }
        self.request_tokens(cx);
        cx.notify();
    }

    pub fn enter(&mut self, cx: &mut Context<Self>) {
        let (line, column) = self.caret;
        let byte = Self::byte_at(&self.lines[line], column);
        let tail = self.lines[line].split_off(byte);
        self.lines.insert(line + 1, tail);
        self.caret = (line + 1, 0);
        self.request_tokens(cx);
        cx.notify();
    }

    fn move_caret(&mut self, line: isize, column: isize) {
        let last = self.lines.len().saturating_sub(1) as isize;
        let line = (self.caret.0 as isize + line).clamp(0, last) as usize;
        let target = (self.caret.1 as isize + column).max(0) as usize;
        self.caret = (line, target);
        self.clamp_caret();
    }

    pub fn handle_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if let Some(ch) = event
            .keystroke
            .key_char
            .as_ref()
            .and_then(|ch| ch.chars().next())
        {
            let modifiers = event.keystroke.modifiers;
            if !modifiers.control && !modifiers.alt && !modifiers.platform {
                self.insert_char(ch, cx);
                return;
            }
        }
        match event.keystroke.key.as_str() {
            "backspace" => self.backspace(cx),
            "delete" => self.delete(cx),
            "enter" | "return" => self.enter(cx),
            "left" => self.move_caret(0, -1),
            "right" => self.move_caret(0, 1),
            "up" => self.move_caret(-1, 0),
            "down" => self.move_caret(1, 0),
            "home" => self.caret.1 = 0,
            "end" => self.caret.1 = self.line().chars().count(),
            _ => {}
        }
        cx.notify();
    }

    /// Tokenizes one line into colored spans (byte offsets).
    fn spans(line: &str, theme: &Theme) -> Vec<Span> {
        let keyword = theme.colors.accent;
        let number = theme.colors.button_warning;
        let string = theme.colors.button_success;
        let comment = theme.colors.muted_foreground;
        let chars: Vec<(usize, char)> = line.char_indices().collect();
        let mut spans = Vec::new();
        let mut index = 0;
        while index < chars.len() {
            let (byte, ch) = chars[index];
            let end_byte = |end: usize| match chars.get(end) {
                Some((byte, _)) => *byte,
                None => line.len(),
            };
            if ch == '/' && chars.get(index + 1).is_some_and(|(_, next)| *next == '/') {
                spans.push(Span {
                    range: byte..line.len(),
                    color: comment,
                });
                break;
            }
            if ch == '"' {
                let mut end = index + 1;
                while end < chars.len() && chars[end].1 != '"' {
                    end += 1;
                }
                spans.push(Span {
                    range: byte..end_byte(end + 1),
                    color: string,
                });
                index = end + 1;
                continue;
            }
            if ch.is_ascii_digit()
                || (ch == '.'
                    && chars
                        .get(index + 1)
                        .is_some_and(|(_, next)| next.is_ascii_digit()))
            {
                let mut end = index + 1;
                while end < chars.len()
                    && (chars[end].1.is_ascii_alphanumeric() || chars[end].1 == '.')
                {
                    end += 1;
                }
                spans.push(Span {
                    range: byte..end_byte(end),
                    color: number,
                });
                index = end;
                continue;
            }
            if ch.is_alphabetic() || ch == '_' {
                let mut end = index + 1;
                while end < chars.len() && (chars[end].1.is_alphanumeric() || chars[end].1 == '_') {
                    end += 1;
                }
                let word: String = chars[index..end].iter().map(|(_, ch)| *ch).collect();
                if KEYWORDS.contains(&word.as_str()) {
                    spans.push(Span {
                        range: byte..end_byte(end),
                        color: keyword,
                    });
                } else if word.starts_with(char::is_uppercase) {
                    spans.push(Span {
                        range: byte..end_byte(end),
                        color: string,
                    });
                }
                index = end;
                continue;
            }
            index += 1;
        }
        spans
    }

    fn render_line(&self, index: usize, line: &str, theme: &Theme) -> gpui_kit::AnyElement {
        let foreground = theme.colors.foreground;
        let spans = self
            .server_spans(index, line, theme)
            .unwrap_or_else(|| Self::spans(line, theme));
        // Expand to whole-line segments so gaps keep the default color.
        let mut segments: Vec<(String, Hsla)> = Vec::new();
        let mut cursor = 0;
        for span in &spans {
            if span.range.start > cursor {
                segments.push((line[cursor..span.range.start].to_string(), foreground));
            }
            segments.push((line[span.range.clone()].to_string(), span.color));
            cursor = span.range.end;
        }
        if cursor < line.len() {
            segments.push((line[cursor..].to_string(), foreground));
        }
        if segments.is_empty() {
            segments.push((String::new(), foreground));
        }

        let caret_byte = (self.caret.0 == index).then(|| Self::byte_at(line, self.caret.1));
        let mut content = h_flex().flex_1();
        let mut placed = caret_byte.is_none();
        let mut consumed = 0;
        for (text, color) in segments {
            let length = text.len();
            let split = caret_byte.and_then(|caret| {
                (caret > consumed && caret < consumed + length).then(|| caret - consumed)
            });
            match split {
                Some(offset) => {
                    let head = &text[..offset];
                    let tail = &text[offset..];
                    content = content
                        .child(Label::new(head).text_color(color).font_family("monospace"))
                        .child(div().w(px(2.0)).self_stretch().bg(theme.colors.caret))
                        .child(Label::new(tail).text_color(color).font_family("monospace"));
                    placed = true;
                }
                None => {
                    content =
                        content.child(Label::new(text).text_color(color).font_family("monospace"));
                }
            }
            consumed += length;
        }
        if !placed && caret_byte == Some(consumed) {
            content = content.child(div().w(px(2.0)).self_stretch().bg(theme.colors.caret));
        }

        h_flex()
            .w_full()
            .child(
                Label::new((index + 1).to_string())
                    .w(px(40.0))
                    .pr_2()
                    .text_right()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .font_family("monospace"),
            )
            .child(content)
            .into_any_element()
    }
}

impl Render for TextView {
    fn render(
        &mut self,
        _window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let weak: WeakEntity<Self> = cx.entity().downgrade();
        let weak_click = weak.clone();
        v_flex()
            .id("text-editor")
            .flex_1()
            .min_h_0()
            .px_2()
            .py_1()
            .track_focus(&self.focus_handle)
            .key_context("editor")
            .on_click(move |_, window, cx| {
                let _ = weak_click.update(cx, |view, cx| view.focus_handle.focus(window, cx));
            })
            .on_key_down(move |event: &KeyDownEvent, _window, cx| {
                let _ = weak.update(cx, |view, cx| view.handle_key(event, cx));
            })
            .children(
                self.lines
                    .iter()
                    .enumerate()
                    .map(|(index, line)| self.render_line(index, line, theme)),
            )
            .overflow_y_scrollbar()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Entity, TestAppContext};

    use super::*;

    #[gpui_kit::test]
    fn text_editor_renders_a_frame(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (view, context) = cx.add_window_view(|_window, cx| TextView::new("let x = 1\n", cx));
        let _ = context.draw(
            gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(0.0)),
            gpui_kit::size(gpui_kit::px(800.0), gpui_kit::px(600.0)),
            move |_window, _cx| view.clone().into_any_element(),
        );
    }

    fn editor(cx: &mut TestAppContext, text: &str) -> Entity<TextView> {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        cx.add_window_view(|_window, cx| TextView::new(text, cx)).0
    }

    #[gpui_kit::test]
    fn typing_inserts_and_backspace_removes(cx: &mut TestAppContext) {
        let editor = editor(cx, "ab");
        editor.update(cx, |editor, cx| {
            editor.caret = (0, 1);
            editor.insert_char('x', cx);
            assert_eq!(editor.text(), "axb");
            editor.backspace(cx);
            assert_eq!(editor.text(), "ab");
        });
    }

    #[gpui_kit::test]
    fn enter_splits_line(cx: &mut TestAppContext) {
        let editor = editor(cx, "abcd");
        editor.update(cx, |editor, cx| {
            editor.caret = (0, 2);
            editor.enter(cx);
            assert_eq!(editor.text(), "ab\ncd");
            assert_eq!(editor.caret, (1, 0));
        });
    }

    #[gpui_kit::test]
    fn keywords_are_colored(cx: &mut TestAppContext) {
        let editor = editor(cx, "");
        editor.read_with(cx, |_, cx| {
            let spans = TextView::spans("let x = 1", cx.theme());
            assert!(
                spans
                    .iter()
                    .any(|span| span.color == cx.theme().colors.accent)
            );
        });
    }
}

#[cfg(test)]
mod lsp_tests {
    use gpui_kit::{Entity, TestAppContext};
    use isma_domain::external::lsp::Token;

    use super::*;

    fn editor(cx: &mut TestAppContext, text: &str) -> Entity<TextView> {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
            cx.new(|cx| TextView::new(text, cx))
        })
    }

    #[gpui_kit::test]
    fn stale_server_tokens_are_discarded(cx: &mut TestAppContext) {
        let editor = editor(cx, "let x = 1\n");
        let fresh = vec![Token {
            line: 0,
            start_char: 0,
            length: 3,
            token_type: "keyword".into(),
        }];
        let old = vec![Token {
            line: 0,
            start_char: 4,
            length: 1,
            token_type: "number".into(),
        }];
        editor.update(cx, |editor, cx| editor.apply_tokens(fresh.clone(), 2, cx));
        editor.update(cx, |editor, cx| editor.apply_tokens(old.clone(), 1, cx));
        let applied = editor.update(cx, |editor, _| editor.server_tokens.clone());
        assert_eq!(applied, fresh);
    }

    #[gpui_kit::test]
    fn server_tokens_color_their_spans(cx: &mut TestAppContext) {
        let editor = editor(cx, "let x = 1\n");
        let tokens = vec![
            Token {
                line: 0,
                start_char: 0,
                length: 3,
                token_type: "keyword".into(),
            },
            Token {
                line: 0,
                start_char: 8,
                length: 1,
                token_type: "number".into(),
            },
        ];
        editor.update(cx, |editor, cx| editor.apply_tokens(tokens, 1, cx));
        let (spans, accent, warning) = editor.update(cx, |editor, cx| {
            let theme = cx.theme();
            let spans = editor.server_spans(0, editor.line(), theme).unwrap();
            (spans, theme.colors.accent, theme.colors.button_warning)
        });
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].range, 0..3);
        assert_eq!(spans[0].color, accent);
        assert_eq!(spans[1].range, 8..9);
        assert_eq!(spans[1].color, warning);
    }
}
