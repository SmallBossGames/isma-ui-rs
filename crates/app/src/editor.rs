//! The project text editor: a line buffer with a caret, Lisma-style token
//! coloring and keyboard editing. The reference editor is an LSP-backed
//! control; this view covers the editing surface (insert, delete, caret
//! movement) plus the token colors the reference paints.

use std::{ops::Range, sync::Arc};

use gpui_kit::component::{
    ActiveTheme, Theme, h_flex, label::Label, scroll::ScrollableElement, v_flex,
};
use gpui_kit::{
    AnyElement, Context, FocusHandle, Font, FontStyle, FontWeight, Hsla, InteractiveText,
    IntoElement, KeyDownEvent, Pixels, Render, ScrollHandle, SharedString, StyledText, TextRun,
    WeakEntity, Window, font, hsla, prelude::*, px,
};
use isma_domain::external::lsp::{LspClient, Token};

/// Keywords of the Lisma language: the ANTLR lexer terminals (`Lisma.g4`,
/// which also drives the LSP server's semantic tokens) united with the
/// client-side word list of the Avalonia reference's `LISMA.xshd`, so the
/// local fallback paints at least what either reference paints.
const KEYWORDS: &[&str] = &[
    "break",
    "const",
    "continue",
    "else",
    "for",
    "from",
    "function",
    "if",
    "init",
    "input",
    "loop",
    "macro",
    "output",
    "parameter",
    "pde",
    "return",
    "set",
    "state",
    "true",
    "false",
    "transition",
    "variable",
    "while",
];

/// The style a span paints with.
#[derive(Copy, Clone, PartialEq)]
struct SpanStyle {
    color: Hsla,
    bold: bool,
    italic: bool,
}

/// One colored span of a line, in byte offsets.
struct Span {
    range: Range<usize>,
    style: SpanStyle,
}

/// Caret bar width.
const CARET_WIDTH: Pixels = px(2.0);
/// Line-number gutter width.
const GUTTER_WIDTH: Pixels = px(40.0);
/// Row height as a multiple of the font size.
const LINE_HEIGHT_FACTOR: f32 = 1.5;
/// Monospace advance fallback when measurement fails.
const CHAR_ADV_FALLBACK: Pixels = px(9.0);

/// Layout shared by every rendered editor line; the fonts are resolved once
/// per render, so no line re-derives them.
struct LineLayout<'a> {
    line_h: Pixels,
    char_adv: Pixels,
    /// Monospace font for default token text.
    plain: Font,
    /// Bold variant for keywords.
    bold: Font,
    /// Italic variant for comments.
    italic: Font,
    /// Font family of the line-number gutter.
    gutter: SharedString,
    theme: &'a Theme,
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
    string: Hsla,
    state: Hsla,
    /// Default text color for tokens outside the legend.
    default: Hsla,
}

impl SyntaxPalette {
    fn from_theme(theme: &Theme) -> Self {
        // `gpui::hsla` takes hue, saturation and lightness in 0..1. Light
        // values follow the reference hues (`LISMA.xshd`: string `#2E8B57`,
        // state name `#FF4500`); dark mode lifts lightness so nothing sinks
        // into the background.
        if theme.is_dark() {
            Self {
                keyword: hsla(33.0 / 360.0, 0.95, 0.6, 1.0),
                number: hsla(210.0 / 360.0, 0.9, 0.65, 1.0),
                comment: theme.colors.muted_foreground,
                string: hsla(146.0 / 360.0, 0.45, 0.55, 1.0),
                state: hsla(16.0 / 360.0, 0.9, 0.6, 1.0),
                default: theme.colors.foreground,
            }
        } else {
            Self {
                keyword: hsla(30.0 / 360.0, 0.95, 0.38, 1.0),
                number: hsla(225.0 / 360.0, 0.85, 0.42, 1.0),
                comment: theme.colors.muted_foreground,
                string: hsla(146.0 / 360.0, 0.5, 0.36, 1.0),
                state: hsla(16.0 / 360.0, 1.0, 0.5, 1.0),
                default: theme.colors.foreground,
            }
        }
    }
}

pub struct TextView {
    lines: Vec<String>,
    caret: (usize, usize),
    focus_handle: FocusHandle,
    /// Scroll state of the line container; [`Self::goto`] scrolls the
    /// target row into view through it.
    scroll_handle: ScrollHandle,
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
            scroll_handle: ScrollHandle::default(),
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
        // gpui cancels a Task the moment it is dropped, so the future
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
    fn server_spans(&self, index: usize, line: &str, palette: &SyntaxPalette) -> Option<Vec<Span>> {
        if self.server_tokens.is_empty() {
            return None;
        }
        let mut spans: Vec<Span> = self
            .server_tokens
            .iter()
            .filter(|token| token.line as usize == index)
            .map(|token| {
                let start = Self::byte_at(line, token.start_char.max(0) as usize);
                let end = Self::byte_at(line, (token.start_char + token.length).max(0) as usize);
                Span {
                    range: start..end,
                    style: Self::style_for(&token.token_type, palette),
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
    fn style_for(token_type: &str, palette: &SyntaxPalette) -> SpanStyle {
        if token_type.contains("comment") {
            SpanStyle {
                color: palette.comment,
                bold: false,
                italic: true,
            }
        } else if token_type.contains("number") || token_type.contains("literal") {
            SpanStyle {
                color: palette.number,
                bold: false,
                italic: false,
            }
        } else if token_type.contains("keyword") || token_type.contains("storage") {
            SpanStyle {
                color: palette.keyword,
                bold: true,
                italic: false,
            }
        } else {
            SpanStyle {
                color: palette.default,
                bold: false,
                italic: false,
            }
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
        // The column clamps against the clamped line, not the pre-clamp
        // caret row: a jump past the end lands on the last character of
        // the last line, not at column 0.
        let column = self
            .caret
            .1
            .min(self.lines.get(line).map_or(0, |line| line.chars().count()));
        self.caret = (line, column);
    }

    /// Moves the caret to `(line, column)`, clamped into the buffer.
    fn set_caret(&mut self, line: usize, column: usize) {
        self.caret = (line, column);
        self.clamp_caret();
    }

    /// After an edit: refresh server highlighting and repaint.
    fn finish_edit(&mut self, cx: &mut Context<Self>) {
        self.request_tokens(cx);
        cx.notify();
    }

    pub fn insert_char(&mut self, ch: char, cx: &mut Context<Self>) {
        let (line, column) = self.caret;
        let byte = Self::byte_at(&self.lines[line], column);
        self.lines[line].insert(byte, ch);
        self.caret = (line, column + 1);
        self.finish_edit(cx);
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
        self.finish_edit(cx);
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
        self.finish_edit(cx);
    }

    pub fn enter(&mut self, cx: &mut Context<Self>) {
        let (line, column) = self.caret;
        let byte = Self::byte_at(&self.lines[line], column);
        let tail = self.lines[line].split_off(byte);
        self.lines.insert(line + 1, tail);
        self.caret = (line + 1, 0);
        self.finish_edit(cx);
    }

    fn move_caret(&mut self, line: isize, column: isize) {
        let last = self.lines.len().saturating_sub(1) as isize;
        let line = (self.caret.0 as isize + line).clamp(0, last) as usize;
        let target = (self.caret.1 as isize + column).max(0) as usize;
        self.set_caret(line, target);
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
            "home" => self.set_caret(self.caret.0, 0),
            "end" => {
                let column = self.line().chars().count();
                self.set_caret(self.caret.0, column);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Tokenizes one line into colored spans (byte offsets): the client-side
    /// rule set of the Avalonia reference's `LISMA.xshd` — keywords, line and
    /// block comments, strings, numbers and the state name after `state`.
    #[cfg(test)]
    fn spans(line: &str, theme: &Theme) -> Vec<Span> {
        Self::spans_with(line, theme, false).0
    }

    /// Tokenizes the whole document; the block-comment state each line ends
    /// with carries over to the next.
    fn spans_doc(lines: &[String], theme: &Theme) -> Vec<Vec<Span>> {
        let mut in_block = false;
        lines
            .iter()
            .map(|line| {
                let (spans, ends_open) = Self::spans_with(line, theme, in_block);
                in_block = ends_open;
                spans
            })
            .collect()
    }

    /// End index (in `chars`) of the string opening at `index`: one past the
    /// closing quote, or the line end when the string never closes. The
    /// closing quote belongs to the string.
    fn scan_string(chars: &[(usize, char)], index: usize) -> usize {
        let closing = chars[index + 1..]
            .iter()
            .position(|(_, next)| *next == '"')
            .map(|offset| index + 2 + offset);
        closing.unwrap_or(chars.len())
    }

    /// End index (in `chars`) of the number opening at `index`.
    fn scan_number(chars: &[(usize, char)], index: usize) -> usize {
        let mut end = index + 1;
        while end < chars.len() && (chars[end].1.is_ascii_alphanumeric() || chars[end].1 == '.') {
            end += 1;
        }
        end
    }

    /// End index (in `chars`) of the word opening at `index`.
    fn scan_word(chars: &[(usize, char)], index: usize) -> usize {
        let mut end = index + 1;
        while end < chars.len() && (chars[end].1.is_alphanumeric() || chars[end].1 == '_') {
            end += 1;
        }
        end
    }

    /// One-line tokenizer; `in_block` is true while a block comment opened on
    /// an earlier line is still open. Returns the spans plus whether the line
    /// leaves a block comment open at its end.
    fn spans_with(line: &str, theme: &Theme, mut in_block: bool) -> (Vec<Span>, bool) {
        let palette = SyntaxPalette::from_theme(theme);
        let chars: Vec<(usize, char)> = line.char_indices().collect();
        let end_byte = |end: usize| match chars.get(end) {
            Some((byte, _)) => *byte,
            None => line.len(),
        };
        let mut spans = Vec::new();
        let mut index = 0;
        let mut after_state = false;
        // Byte of the `/*` that opened the running block comment (0 on a
        // continuation line).
        let mut block_start = 0;
        while index < chars.len() {
            let (byte, ch) = chars[index];
            if in_block {
                // Inside `/* ... */`: the line is comment until the
                // terminator, then normal tokenizing resumes.
                let close = (index..chars.len().saturating_sub(1))
                    .find(|&i| chars[i].1 == '*' && chars[i + 1].1 == '/');
                match close {
                    Some(i) => {
                        spans.push(Span {
                            range: block_start..end_byte(i + 2),
                            style: SpanStyle {
                                color: palette.comment,
                                bold: false,
                                italic: true,
                            },
                        });
                        in_block = false;
                        index = i + 2;
                    }
                    None => {
                        spans.push(Span {
                            range: block_start..line.len(),
                            style: SpanStyle {
                                color: palette.comment,
                                bold: false,
                                italic: true,
                            },
                        });
                        break;
                    }
                }
                continue;
            }
            if ch == '/' && chars.get(index + 1).is_some_and(|(_, next)| *next == '/') {
                spans.push(Span {
                    range: byte..line.len(),
                    style: SpanStyle {
                        color: palette.comment,
                        bold: false,
                        italic: true,
                    },
                });
                break;
            }
            if ch == '/' && chars.get(index + 1).is_some_and(|(_, next)| *next == '*') {
                // The opener plus the rest of the line belong to the block;
                // the in-block branch below emits the span.
                block_start = byte;
                in_block = true;
                continue;
            }
            if ch == '"' {
                let end = Self::scan_string(&chars, index);
                spans.push(Span {
                    range: byte..end_byte(end),
                    style: SpanStyle {
                        color: palette.string,
                        bold: false,
                        italic: false,
                    },
                });
                index = end;
                continue;
            }
            if ch.is_ascii_digit()
                || (ch == '.'
                    && chars
                        .get(index + 1)
                        .is_some_and(|(_, next)| next.is_ascii_digit()))
            {
                let end = Self::scan_number(&chars, index);
                spans.push(Span {
                    range: byte..end_byte(end),
                    style: SpanStyle {
                        color: palette.number,
                        bold: false,
                        italic: false,
                    },
                });
                after_state = false;
                index = end;
                continue;
            }
            if ch.is_alphabetic() || ch == '_' {
                let end = Self::scan_word(&chars, index);
                let word: String = chars[index..end].iter().map(|(_, ch)| *ch).collect();
                if KEYWORDS.contains(&word.as_str()) {
                    spans.push(Span {
                        range: byte..end_byte(end),
                        style: SpanStyle {
                            color: palette.keyword,
                            bold: true,
                            italic: false,
                        },
                    });
                    after_state = word == "state";
                } else if after_state {
                    // The identifier naming a state (`state Main ...`).
                    spans.push(Span {
                        range: byte..end_byte(end),
                        style: SpanStyle {
                            color: palette.state,
                            bold: false,
                            italic: false,
                        },
                    });
                    after_state = false;
                }
                index = end;
                continue;
            }
            index += 1;
        }
        (spans, in_block)
    }

    /// Moves the caret to the clicked position; the editor keeps focus so the
    /// bar stays visible while clicking around.
    fn place_caret(&mut self, row: usize, column: usize, cx: &mut Context<Self>) {
        self.set_caret(row, column);
        cx.notify();
    }

    /// Moves the caret to a 1-based `row` and 0-based `column`, focuses the
    /// editor and scrolls the row into view — the problems panel's
    /// click-to-jump entry point. Out-of-range positions clamp into the
    /// buffer; a row the container has not laid out yet scrolls once its
    /// bounds exist.
    pub fn goto(&mut self, row: usize, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        self.set_caret(row.saturating_sub(1), column);
        self.scroll_handle.scroll_to_item(self.caret.0);
        cx.notify();
    }

    /// The caret as `(0-based line, 0-based column)`.
    #[cfg(test)]
    pub fn caret(&self) -> (usize, usize) {
        self.caret
    }

    /// Per-byte merge of the server's semantic tokens over the local
    /// tokenizer: the server's lexer is authoritative where it answers, the
    /// local rule set fills every byte the server stays silent on (strings,
    /// state names), so neither reference's coverage is lost.
    fn merge_spans(line: &str, local: &[Span], server: &[Span], theme: &Theme) -> Vec<Span> {
        if line.is_empty() {
            return Vec::new();
        }
        let mut styles = vec![
            SpanStyle {
                color: theme.colors.foreground,
                bold: false,
                italic: false,
            };
            line.len()
        ];
        for span in local.iter().chain(server.iter()) {
            for slot in styles[span.range.clone()].iter_mut() {
                *slot = span.style;
            }
        }
        let mut out: Vec<Span> = Vec::new();
        let mut start = 0;
        let mut current = styles[0];
        for (byte, style) in styles.iter().enumerate().skip(1) {
            if *style != current {
                out.push(Span {
                    range: start..byte,
                    style: current,
                });
                start = byte;
                current = *style;
            }
        }
        out.push(Span {
            range: start..line.len(),
            style: current,
        });
        out
    }

    /// Styled runs covering `line`: one run per token span plus default runs
    /// for the gaps, so every byte carries the monospace font.
    fn runs_for_line(line: &str, spans: &[Span], layout: &LineLayout<'_>) -> Vec<TextRun> {
        let mut runs = Vec::new();
        let mut cursor = 0;
        let mut push = |len: usize, font: Font, color: Hsla| {
            if len > 0 {
                runs.push(TextRun {
                    len,
                    font,
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                });
            }
        };
        for span in spans {
            push(
                span.range.start - cursor,
                layout.plain.clone(),
                layout.theme.colors.foreground,
            );
            let font = if span.style.bold {
                layout.bold.clone()
            } else if span.style.italic {
                layout.italic.clone()
            } else {
                layout.plain.clone()
            };
            push(span.range.end - span.range.start, font, span.style.color);
            cursor = span.range.end;
        }
        push(
            line.len() - cursor,
            layout.plain.clone(),
            layout.theme.colors.foreground,
        );
        runs
    }

    /// One editor line: gutter plus an `InteractiveText` whose clickable
    /// character ranges turn mouse clicks into caret placements (including
    /// the position past the last character), and the caret bar overlaid at
    /// the caret column without shifting the text.
    fn render_line(
        &self,
        index: usize,
        line: &str,
        spans: &[Span],
        show_caret: bool,
        layout: &LineLayout<'_>,
        weak: &WeakEntity<Self>,
    ) -> AnyElement {
        let theme = layout.theme;
        let caret_on = show_caret && self.caret.0 == index;
        let char_count = line.chars().count();
        // One range per character plus one for the position past the end, so
        // a click anywhere on the line — text included — places the caret.
        let ranges: Vec<Range<usize>> = (0..=char_count).map(|column| column..column + 1).collect();
        let click = weak.clone();
        let text = InteractiveText::new(
            ("editor-line", index),
            StyledText::new(line.to_string()).with_runs(Self::runs_for_line(line, spans, layout)),
        )
        .on_click(ranges, move |column: usize, window, cx| {
            let _ = click.update(cx, |view, cx| {
                view.focus_handle.focus(window, cx);
                view.place_caret(index, column, cx);
            });
        });
        let mut content = h_flex()
            .flex_1()
            .relative()
            .h(layout.line_h)
            .items_center()
            .child(text);
        if caret_on {
            let left = self.caret.1 as f32 * layout.char_adv;
            content = content.child(
                h_flex()
                    .absolute()
                    .left(left)
                    .top_0()
                    .bottom_0()
                    .w(CARET_WIDTH)
                    .bg(theme.colors.caret),
            );
        }

        h_flex()
            .w_full()
            .h(layout.line_h)
            .items_center()
            .child(
                Label::new((index + 1).to_string())
                    .w(GUTTER_WIDTH)
                    .pr_2()
                    .text_right()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .font_family(layout.gutter.clone()),
            )
            .child(content)
            .into_any_element()
    }
}

impl Render for TextView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        // The caret is part of the editing surface: only the focused editor
        // shows it, like the reference's CodeArea.
        let show_caret = self.focus_handle.is_focused(window);
        // Fixed row height: on an empty line the caret bar is the only
        // content, and without an explicit height the row (and the caret)
        // collapses to zero.
        let font_px = window.text_style().font_size.to_pixels(window.rem_size());
        let line_h = font_px * LINE_HEIGHT_FACTOR;
        // Monospace advance of one character: places the caret bar without
        // shifting the text. The fonts are resolved once here, not per line.
        let text_system = cx.text_system();
        let plain = font(theme.mono_font_family.clone());
        let char_adv = text_system
            .advance(text_system.resolve_font(&plain), font_px, '0')
            .map(|size| size.width)
            .unwrap_or(CHAR_ADV_FALLBACK);
        let bold = {
            let mut bold = plain.clone();
            bold.weight = FontWeight::BOLD;
            bold
        };
        let italic = {
            let mut italic = plain.clone();
            italic.style = FontStyle::Italic;
            italic
        };
        let gutter = theme.mono_font_family.clone();
        let weak: WeakEntity<Self> = cx.entity().downgrade();
        let weak_click = weak.clone();
        let weak_key = weak.clone();
        let layout = LineLayout {
            line_h,
            char_adv,
            plain,
            bold,
            italic,
            gutter,
            theme,
        };
        let palette = SyntaxPalette::from_theme(theme);
        let local_spans = TextView::spans_doc(&self.lines, theme);
        v_flex()
            .id("text-editor")
            .flex_1()
            .min_h_0()
            .px_2()
            .py_1()
            .track_scroll(&self.scroll_handle)
            .track_focus(&self.focus_handle)
            .key_context("editor")
            .on_click(move |_, window, cx| {
                let _ = weak_click.update(cx, |view, cx| view.focus_handle.focus(window, cx));
            })
            .on_key_down(move |event: &KeyDownEvent, _window, cx| {
                let _ = weak_key.update(cx, |view, cx| view.handle_key(event, cx));
            })
            .children(self.lines.iter().enumerate().map(|(index, line)| {
                let server = self.server_spans(index, line, &palette);
                let spans = TextView::merge_spans(
                    line,
                    &local_spans[index],
                    server.as_deref().unwrap_or(&[]),
                    theme,
                );
                self.render_line(index, line, &spans, show_caret, &layout, &weak)
            }))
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

    /// The problems panel's click-to-jump target: `goto` places the caret at
    /// the 1-based row and 0-based column and clamps out-of-range positions
    /// into the buffer.
    #[gpui_kit::test]
    fn goto_places_and_clamps_the_caret(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
        });
        let (view, cx) = cx.add_window_view(|_window, cx| TextView::new("one\ntwo\nthree", cx));
        view.update_in(cx, |view, window, cx| view.goto(2, 1, window, cx));
        assert_eq!(view.read_with(cx, |view, _| view.caret()), (1, 1));
        // Past the end: the row clamps to the last line, the column to its
        // last character position.
        view.update_in(cx, |view, window, cx| view.goto(99, 99, window, cx));
        assert_eq!(view.read_with(cx, |view, _| view.caret()), (2, 5));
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
            let spans = TextView::spans("state x = 1", theme);
            assert!(
                spans
                    .iter()
                    .any(|span| span.style.color == palette.keyword && span.style.bold)
            );
            // The chrome token `accent` is a pastel background color: using
            // it as text color made keywords invisible on the light theme.
            assert!(
                !spans
                    .iter()
                    .any(|span| span.style.color == theme.colors.accent)
            );
        });
    }

    #[gpui_kit::test]
    fn local_tokenizer_colors_the_sample_like_the_reference(cx: &mut TestAppContext) {
        let editor = editor(cx, "");
        editor.read_with(cx, |_, cx| {
            let theme = cx.theme();
            let palette = SyntaxPalette::from_theme(theme);
            let spans = TextView::spans("const b = 7;", theme);
            assert!(spans.iter().any(|span| span.range == (0..5)
                && span.style.color == palette.keyword
                && span.style.bold));
            assert!(
                spans
                    .iter()
                    .any(|span| span.range == (10..11) && span.style.color == palette.number)
            );
            // Numbers used to paint with `button_warning`, a pastel button
            // background: near-invisible as text on the light theme.
            assert!(
                !spans
                    .iter()
                    .any(|span| span.style.color == theme.colors.button_warning)
            );
            let comment = TextView::spans("// line comment", theme);
            assert_eq!(comment.len(), 1);
            assert_eq!(comment[0].style.color, palette.comment);
            assert!(comment[0].style.italic);
            // Strings paint with the reference's string color (Avalonia's
            // `LISMA.xshd` `#2E8B57`), identifiers that follow `state` with
            // the state color; anything else stays default text.
            let spans = TextView::spans("\"hello world\" Main", theme);
            assert_eq!(spans.len(), 1);
            assert_eq!(spans[0].style.color, palette.string);
            let spans = TextView::spans("state Main", theme);
            assert_eq!(spans.len(), 2);
            assert_eq!(spans[0].style.color, palette.keyword);
            assert_eq!(spans[1].style.color, palette.state);
        });
    }

    #[gpui_kit::test]
    fn block_comments_span_lines(cx: &mut TestAppContext) {
        let editor = editor(cx, "");
        editor.read_with(cx, |_, cx| {
            let theme = cx.theme();
            let palette = SyntaxPalette::from_theme(theme);
            let lines: Vec<String> = ["/* block", "   comment */ state = 1;"]
                .iter()
                .map(|line| line.to_string())
                .collect();
            let spans = TextView::spans_doc(&lines, theme);
            // The opening line is entirely comment.
            assert_eq!(spans[0].len(), 1);
            assert_eq!(spans[0][0].range, 0..lines[0].len());
            assert_eq!(spans[0][0].style.color, palette.comment);
            // The continuation stays comment through `*/`, then tokenizes.
            assert_eq!(spans[1].len(), 3);
            assert_eq!(spans[1][0].style.color, palette.comment);
            assert_eq!(spans[1][1].style.color, palette.keyword);
            assert_eq!(spans[1][2].style.color, palette.number);
        });
    }

    /// The server's tokens paint over the local rule set, and bytes the
    /// server stays silent on keep their local color.
    #[gpui_kit::test]
    fn server_tokens_paint_over_local_spans(cx: &mut TestAppContext) {
        let editor = editor(cx, "");
        editor.read_with(cx, |_, cx| {
            let theme = cx.theme();
            let palette = SyntaxPalette::from_theme(theme);
            let line = "\"abc\" state";
            let local = TextView::spans(line, theme);
            let server = vec![Span {
                range: 0..1,
                style: SpanStyle {
                    color: palette.keyword,
                    bold: true,
                    italic: false,
                },
            }];
            let merged = TextView::merge_spans(line, &local, &server, theme);
            // The server's claim on byte 0 wins over the string span.
            assert_eq!(merged[0].range, 0..1);
            assert_eq!(merged[0].style.color, palette.keyword);
            // The rest of the string keeps the local string color.
            assert!(
                merged
                    .iter()
                    .any(|span| span.range == (1..5) && span.style.color == palette.string)
            );
            // Bytes the server never mentions keep their local keyword color.
            assert!(merged.iter().any(|span| span.range == (6..11)
                && span.style.color == palette.keyword
                && span.style.bold));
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

    /// Clicking a character probe or the tail strip moves the caret there
    /// (clamped into the line); the probes call the same entry point.
    #[gpui_kit::test]
    fn clicks_place_the_caret_and_clamp(cx: &mut TestAppContext) {
        let editor = editor(cx, "ab\ncd");
        editor.update(cx, |editor, cx| {
            editor.place_caret(1, 2, cx);
            assert_eq!(editor.caret, (1, 2));
            editor.place_caret(0, 99, cx);
            assert_eq!(editor.caret, (0, 2));
            editor.place_caret(9, 0, cx);
            assert_eq!(editor.caret, (1, 0));
        });
    }

    /// An empty document focused renders without collapsing: the caret bar is
    /// the only content of its line and the row keeps a fixed height.
    #[gpui_kit::test]
    fn empty_document_focused_renders_a_frame(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::actions::bind(cx);
            crate::actions::set_menus(cx);
        });
        let (view, context) = cx.add_window_view(|_window, cx| TextView::new("", cx));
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
                    .server_spans(0, editor.lines[0].as_str(), &palette)
                    .unwrap(),
                editor
                    .server_spans(1, editor.lines[1].as_str(), &palette)
                    .unwrap(),
                editor
                    .server_spans(2, editor.lines[2].as_str(), &palette)
                    .unwrap(),
                palette,
            )
        });
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].range, 0..3);
        assert_eq!(first[0].style.color, palette.keyword);
        assert!(first[0].style.bold);
        assert_eq!(first[1].range, 8..9);
        assert_eq!(first[1].style.color, palette.number);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].range, 0..5);
        assert_eq!(second[0].style.color, palette.keyword);
        // A line without tokens still paints from the (empty) server answer
        // instead of falling back to the local tokenizer mid-document.
        assert!(middle.is_empty());
    }
}
