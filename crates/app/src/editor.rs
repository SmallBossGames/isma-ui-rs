//! The project text editor: a line buffer with a caret, Lisma-style token
//! coloring and keyboard editing. The reference editor is an LSP-backed
//! control; this view covers the editing surface (insert, delete, caret
//! movement) plus the token colors the reference paints.

use std::{ops::Range, sync::Arc};

use gpui_kit::component::{
    ActiveTheme, Theme, h_flex, label::Label, scroll::ScrollableElement, v_flex,
};
use gpui_kit::{
    Context, FocusHandle, FontWeight, Hsla, IntoElement, KeyDownEvent, Render, WeakEntity, div,
    hsla, prelude::*, px,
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
    bold: bool,
    italic: bool,
}

/// A styled run of characters in a rendered line.
#[derive(Clone)]
struct Segment {
    text: String,
    color: Hsla,
    bold: bool,
    italic: bool,
}

/// One painted piece of a line: a text segment or a caret bar.
enum Part {
    Text(Segment),
    Caret,
}

/// Syntax colors for the editor. The reference paints keywords orange and
/// bold, numbers blue and comments gray italic (`style.css` of the JavaFX
/// app); the theme's semantic chrome tokens (`accent`, `button_warning`,
/// `button_success`) are background-oriented and wash out to near-invisible
/// pastels as text on the light background, so the editor keeps its own
/// mode-aware palette instead.
struct SyntaxPalette {
    keyword: Hsla,
    number: Hsla,
    comment: Hsla,
}

impl SyntaxPalette {
    fn from_theme(theme: &Theme) -> Self {
        // `gpui::hsla` takes hue, saturation and lightness in 0..1.
        if theme.is_dark() {
            Self {
                keyword: hsla(33.0 / 360.0, 0.95, 0.6, 1.0),
                number: hsla(210.0 / 360.0, 0.9, 0.65, 1.0),
                comment: theme.colors.muted_foreground,
            }
        } else {
            Self {
                keyword: hsla(30.0 / 360.0, 0.95, 0.38, 1.0),
                number: hsla(225.0 / 360.0, 0.85, 0.42, 1.0),
                comment: theme.colors.muted_foreground,
            }
        }
    }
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
    /// Version of the most recent token request; replies from older
    /// requests are dropped so a slow response cannot paint over edited
    /// text (the reference drops them by comparing its highlight version).
    latest_version: u64,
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
            latest_version: 0,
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
        self.latest_version = self.next_version;
        let version = self.next_version;
        let text = self.text();
        // gpui-pre cancels a Task the moment it is dropped, so the future
        // must be detached to actually run (a bare `let _task =` would be
        // dropped when this method returns and never poll).
        cx.spawn(async move |view, cx| {
            if let Ok(tokens) = client.semantic_tokens(&doc_id, &text) {
                let _ = view.update(cx, |view, cx| view.apply_tokens(tokens, version, cx));
            }
        })
        .detach();
    }

    fn apply_tokens(&mut self, tokens: Vec<Token>, version: u64, cx: &mut Context<Self>) {
        if version != self.latest_version {
            return;
        }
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
                let (color, bold, italic) = Self::style_for(&token.token_type, theme);
                Span {
                    range: start..end,
                    color,
                    bold,
                    italic,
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

    /// Style of one server token; the legend only carries `keyword`,
    /// `comment` and `number`, anything else stays default text.
    fn style_for(token_type: &str, theme: &Theme) -> (Hsla, bool, bool) {
        let palette = SyntaxPalette::from_theme(theme);
        if token_type.contains("comment") {
            (palette.comment, false, true)
        } else if token_type.contains("number") || token_type.contains("literal") {
            (palette.number, false, false)
        } else if token_type.contains("keyword") || token_type.contains("storage") {
            (palette.keyword, true, false)
        } else {
            (theme.colors.foreground, false, false)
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
        let palette = SyntaxPalette::from_theme(theme);
        let keyword = palette.keyword;
        let number = palette.number;
        let comment = palette.comment;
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
                    bold: false,
                    italic: true,
                });
                break;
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
                    bold: false,
                    italic: false,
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
                        bold: true,
                        italic: false,
                    });
                }
                index = end;
                continue;
            }
            index += 1;
        }
        spans
    }

    /// Painted pieces of one line: the token segments with the caret bar
    /// spliced in at the caret byte offset.
    fn line_parts(
        line: &str,
        spans: &[Span],
        caret_byte: Option<usize>,
        theme: &Theme,
    ) -> Vec<Part> {
        // Expand spans to whole-line segments so gaps keep the default
        // style.
        let foreground = theme.colors.foreground;
        let mut segments: Vec<Segment> = Vec::new();
        let mut cursor = 0;
        for span in spans {
            if span.range.start > cursor {
                segments.push(Segment {
                    text: line[cursor..span.range.start].to_string(),
                    color: foreground,
                    bold: false,
                    italic: false,
                });
            }
            segments.push(Segment {
                text: line[span.range.clone()].to_string(),
                color: span.color,
                bold: span.bold,
                italic: span.italic,
            });
            cursor = span.range.end;
        }
        if cursor < line.len() {
            segments.push(Segment {
                text: line[cursor..].to_string(),
                color: foreground,
                bold: false,
                italic: false,
            });
        }
        if segments.is_empty() {
            segments.push(Segment {
                text: String::new(),
                color: foreground,
                bold: false,
                italic: false,
            });
        }
        Self::splice_caret(&segments, caret_byte)
    }

    /// Splices the caret bar into the segment list at `caret_byte`; the bar
    /// lands at any offset, including 0 and the end of the line. A run of
    /// whitespace immediately before the bar is absorbed into the preceding
    /// segment, so the caret sits flush against the token it follows instead
    /// of after a bare space run (which would otherwise push the bar one
    /// part further right).
    fn splice_caret(segments: &[Segment], caret_byte: Option<usize>) -> Vec<Part> {
        let mut parts: Vec<Part> = Vec::new();
        let mut consumed = 0;
        let mut placed = caret_byte.is_none();
        for segment in segments {
            let length = segment.text.len();
            let split = if placed {
                None
            } else {
                caret_byte
                    .filter(|caret| *caret >= consumed && *caret <= consumed + length)
                    .map(|caret| caret - consumed)
            };
            match split {
                Some(offset) => {
                    if offset > 0 {
                        let head = &segment.text[..offset];
                        // Fold a whitespace-only run into the preceding segment
                        // so the caret lands directly after that token;
                        // otherwise emit it as its own run.
                        if head.chars().all(char::is_whitespace)
                            && matches!(parts.last(), Some(Part::Text(_)))
                        {
                            if let Some(Part::Text(previous)) = parts.last_mut() {
                                previous.text.push_str(head);
                            }
                        } else {
                            parts.push(Part::Text(Segment {
                                text: head.to_string(),
                                ..segment.clone()
                            }));
                        }
                    }
                    parts.push(Part::Caret);
                    if offset < length {
                        parts.push(Part::Text(Segment {
                            text: segment.text[offset..].to_string(),
                            ..segment.clone()
                        }));
                    }
                    placed = true;
                }
                None => parts.push(Part::Text(segment.clone())),
            }
            consumed += length;
        }
        parts
    }

    fn render_line(
        &self,
        index: usize,
        line: &str,
        theme: &Theme,
        show_caret: bool,
    ) -> gpui_kit::AnyElement {
        let spans = self
            .server_spans(index, line, theme)
            .unwrap_or_else(|| Self::spans(line, theme));
        let caret_byte =
            (show_caret && self.caret.0 == index).then(|| Self::byte_at(line, self.caret.1));
        let font = theme.mono_font_family.clone();
        let mut content = h_flex().flex_1();
        for part in Self::line_parts(line, &spans, caret_byte, theme) {
            content = match part {
                Part::Text(segment) => {
                    let mut label = Label::new(segment.text)
                        .text_color(segment.color)
                        .font_family(font.clone());
                    if segment.bold {
                        label = label.font_weight(FontWeight::BOLD);
                    }
                    if segment.italic {
                        label = label.italic();
                    }
                    content.child(label)
                }
                Part::Caret => {
                    content.child(div().w(px(2.0)).self_stretch().bg(theme.colors.caret))
                }
            };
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
                    .font_family(font),
            )
            .child(content)
            .into_any_element()
    }
}

impl Render for TextView {
    fn render(
        &mut self,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        // The caret is part of the editing surface: only the focused editor
        // shows it, like the reference's CodeArea.
        let show_caret = self.focus_handle.is_focused(window);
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
                    .map(|(index, line)| self.render_line(index, line, theme, show_caret)),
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

    /// The sample project from the user report: keywords, numbers, a block
    /// comment, a line comment and a string.
    const SAMPLE: &str = "const a = 1.5;\nx(t0) = 2;\nstate Main (x0) {\n    /* block\n       comment */\n    x' = -a * x;\n}\n// line comment\nconst b = 7;\nif x0 > 0 then \"hello world\" else 42;\n";

    #[gpui_kit::test]
    fn sample_file_renders_a_focused_frame(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (view, context) = cx.add_window_view(|_window, cx| TextView::new(SAMPLE, cx));
        let _ = context.draw(
            gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(0.0)),
            gpui_kit::size(gpui_kit::px(800.0), gpui_kit::px(600.0)),
            move |window, cx| {
                let focus = view.read(cx).focus_handle.clone();
                focus.focus(window, cx);
                view.clone().into_any_element()
            },
        );
    }

    #[gpui_kit::test]
    fn keywords_are_colored_with_the_readable_palette(cx: &mut TestAppContext) {
        let editor = editor(cx, "");
        editor.read_with(cx, |_, cx| {
            let theme = cx.theme();
            let palette = SyntaxPalette::from_theme(theme);
            let spans = TextView::spans("let x = 1", theme);
            assert!(
                spans
                    .iter()
                    .any(|span| span.color == palette.keyword && span.bold)
            );
            // The chrome token `accent` is a pastel background color: using
            // it as text color made keywords invisible on the light theme.
            assert!(!spans.iter().any(|span| span.color == theme.colors.accent));
        });
    }

    #[gpui_kit::test]
    fn local_tokenizer_colors_the_sample_like_the_reference(cx: &mut TestAppContext) {
        let editor = editor(cx, "");
        editor.read_with(cx, |_, cx| {
            let theme = cx.theme();
            let palette = SyntaxPalette::from_theme(theme);
            let spans = TextView::spans("const b = 7;", theme);
            assert!(
                spans
                    .iter()
                    .any(|span| span.range == (0..5) && span.color == palette.keyword && span.bold)
            );
            assert!(
                spans
                    .iter()
                    .any(|span| span.range == (10..11) && span.color == palette.number)
            );
            // Numbers used to paint with `button_warning`, a pastel button
            // background: near-invisible as text on the light theme.
            assert!(
                !spans
                    .iter()
                    .any(|span| span.color == theme.colors.button_warning)
            );
            let comment = TextView::spans("// line comment", theme);
            assert_eq!(comment.len(), 1);
            assert_eq!(comment[0].color, palette.comment);
            assert!(comment[0].italic);
            // The reference leaves strings and identifiers default text.
            assert!(TextView::spans("\"hello world\" Main", theme).is_empty());
        });
    }

    #[gpui_kit::test]
    fn palette_is_readable_on_both_theme_modes(cx: &mut TestAppContext) {
        let editor = editor(cx, "");
        editor.read_with(cx, |_, cx| {
            // The palette used to read chrome tokens whose light-theme
            // values are pastel backgrounds: keywords and numbers came out
            // near-invisible. Light syntax colors must stay dark, dark
            // ones light; a unit mistake clamps to white/black and fails.
            let light = SyntaxPalette::from_theme(cx.theme());
            assert!(light.keyword.l <= 0.5, "keyword washed out");
            assert!(light.number.l <= 0.5, "number washed out");
            let mut dark = cx.theme().clone();
            dark.mode = gpui_kit::component::theme::ThemeMode::Dark;
            dark.colors =
                std::sync::Arc::unwrap_or_clone(gpui_kit::component::theme::ThemeColor::dark());
            let dark = SyntaxPalette::from_theme(&dark);
            assert!(dark.keyword.l >= 0.5, "keyword invisible on dark");
            assert!(dark.number.l >= 0.5, "number invisible on dark");
        });
    }

    #[gpui_kit::test]
    fn caret_lands_at_line_start_mid_token_and_end(cx: &mut TestAppContext) {
        let editor = editor(cx, "");
        editor.read_with(cx, |_, cx| {
            let theme = cx.theme();
            let spans = TextView::spans("let x = 1", theme);
            // A caret at byte 0 used to be dropped entirely.
            let parts = TextView::line_parts("let x = 1", &spans, Some(0), theme);
            assert!(matches!(parts.first(), Some(Part::Caret)));
            let parts = TextView::line_parts("let x = 1", &spans, Some(4), theme);
            assert!(matches!(parts.get(1), Some(Part::Caret)));
            let parts = TextView::line_parts("let x = 1", &spans, Some(9), theme);
            assert!(matches!(parts.last(), Some(Part::Caret)));
            // Exactly one caret per line, and none when unfocused.
            let parts = TextView::line_parts("let x = 1", &spans, Some(5), theme);
            assert_eq!(
                parts
                    .iter()
                    .filter(|part| matches!(part, Part::Caret))
                    .count(),
                1
            );
            let parts = TextView::line_parts("let x = 1", &spans, None, theme);
            assert!(!parts.iter().any(|part| matches!(part, Part::Caret)));
            let parts = TextView::line_parts("", &[], Some(0), theme);
            assert!(matches!(parts.as_slice(), [Part::Caret]));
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
        // A request for version 2 is in flight; a late reply for version 1
        // must not paint over text edited after that request was sent.
        editor.update(cx, |editor, _| editor.latest_version = 2);
        editor.update(cx, |editor, cx| editor.apply_tokens(old.clone(), 1, cx));
        assert!(editor.update(cx, |editor, _| editor.server_tokens.is_empty()));
        editor.update(cx, |editor, cx| editor.apply_tokens(fresh.clone(), 2, cx));
        let applied = editor.update(cx, |editor, _| editor.server_tokens.clone());
        assert_eq!(applied, fresh);
    }

    #[gpui_kit::test]
    fn server_tokens_color_their_spans_across_lines(cx: &mut TestAppContext) {
        let editor = editor(cx, "let x = 1\nstate Main {\n}\n");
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
            Token {
                line: 1,
                start_char: 0,
                length: 5,
                token_type: "keyword".into(),
            },
        ];
        editor.update(cx, |editor, _| editor.latest_version = 1);
        editor.update(cx, |editor, cx| editor.apply_tokens(tokens, 1, cx));
        let (first, second, middle, palette) = editor.update(cx, |editor, cx| {
            let theme = cx.theme();
            let palette = SyntaxPalette::from_theme(theme);
            (
                editor
                    .server_spans(0, editor.lines[0].as_str(), theme)
                    .unwrap(),
                editor
                    .server_spans(1, editor.lines[1].as_str(), theme)
                    .unwrap(),
                editor
                    .server_spans(2, editor.lines[2].as_str(), theme)
                    .unwrap(),
                palette,
            )
        });
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].range, 0..3);
        assert_eq!(first[0].color, palette.keyword);
        assert!(first[0].bold);
        assert_eq!(first[1].range, 8..9);
        assert_eq!(first[1].color, palette.number);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].range, 0..5);
        assert_eq!(second[0].color, palette.keyword);
        // A line without tokens still paints from the (empty) server answer
        // instead of falling back to the local tokenizer mid-document.
        assert!(middle.is_empty());
    }
}
