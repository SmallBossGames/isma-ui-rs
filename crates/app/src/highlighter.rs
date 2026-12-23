//! LISMA syntax highlighting and error gutter for the engine editor.
//!
//! The highlighting has two layers, mirroring the reference editor:
//!
//! * a **local tokenizer** (the client-side rule set of the Avalonia
//!   reference's `LISMA.xshd`: keywords, line and block comments, strings,
//!   numbers and the state name after `state`) painted with the mode-aware
//!   [`SyntaxPalette`];
//! * **isma-lsp semantic tokens**, fetched off the paint path and merged
//!   *over* the local spans: the server's lexer is authoritative where it
//!   answers, the local rule set fills every byte the server stays silent
//!   on, so neither reference's coverage is lost.
//!
//! The fetch is version-stamped exactly like the old `TextView`: a reply
//! only paints while it is the latest request, and any edit invalidates the
//! applied tokens so edited bytes never keep stale colours.
//!
//! [`ErrorGutter`] is the companion `LineDecorationProvider`: it marks the
//! rows carrying compiler diagnostics with the problems panel's severity
//! icon, the gutter-marker half of the IDE-style error UX.

use std::{
    cell::RefCell,
    ops::Range,
    rc::Rc,
    sync::{Arc, Mutex},
};

use gpui_kit::HighlightStyle;
use gpui_kit::{
    App, Context, FontStyle, FontWeight, Hsla, SharedString, Window,
    assets::IconName,
    base::input::{
        Diagnostic, DiagnosticSeverity, EditorState, FoldRange, HighlightStyleResolver, InputEdit,
        InputHighlighter, InputHighlighterFactory, LineDecoration, LineDecorationProvider,
        Position, Rope, RopeExt,
    },
    component::{ActiveTheme, Theme},
    hsla,
};
use isma_domain::{
    external::lsp::{LspClient, Token},
    models::ErrorInfo,
};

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

/// The semantic class of one local span. The palette resolves it to a
/// concrete style at paint time, so a theme switch never needs a retokenize.
#[derive(Copy, Clone, PartialEq, Debug)]
pub(crate) enum SpanKind {
    Keyword,
    Number,
    Comment,
    String,
    State,
}

/// Syntax colors for the editor. The reference paints keywords orange and
/// bold, numbers blue and comments gray italic (`style.css` of the JavaFX
/// app); the theme's semantic chrome tokens (`accent`, `button_warning`,
/// `button_success`) are background-oriented and wash out to near-invisible
/// pastels as text on the light background, so the editor keeps its own
/// mode-aware palette instead.
pub(crate) struct SyntaxPalette {
    pub(crate) keyword: Hsla,
    pub(crate) number: Hsla,
    pub(crate) comment: Hsla,
    pub(crate) string: Hsla,
    pub(crate) state: Hsla,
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
            }
        } else {
            Self {
                keyword: hsla(30.0 / 360.0, 0.95, 0.38, 1.0),
                number: hsla(225.0 / 360.0, 0.85, 0.42, 1.0),
                comment: theme.colors.muted_foreground,
                string: hsla(146.0 / 360.0, 0.5, 0.36, 1.0),
                state: hsla(16.0 / 360.0, 1.0, 0.5, 1.0),
            }
        }
    }
}

/// The style one local span paints with.
pub(crate) fn style_for_kind(kind: SpanKind, palette: &SyntaxPalette) -> HighlightStyle {
    let (color, bold, italic) = match kind {
        SpanKind::Keyword => (palette.keyword, true, false),
        SpanKind::Number => (palette.number, false, false),
        SpanKind::Comment => (palette.comment, false, true),
        SpanKind::String => (palette.string, false, false),
        SpanKind::State => (palette.state, false, false),
    };
    HighlightStyle {
        color: Some(color),
        font_weight: bold.then_some(FontWeight::BOLD),
        font_style: italic.then_some(FontStyle::Italic),
        ..HighlightStyle::default()
    }
}

/// Style of one server token; the legend only carries `keyword`, `comment`
/// and `number`, anything else stays default text.
fn style_for_token(token_type: &str, palette: &SyntaxPalette) -> HighlightStyle {
    if token_type.contains("comment") {
        HighlightStyle {
            color: Some(palette.comment),
            font_style: Some(FontStyle::Italic),
            ..HighlightStyle::default()
        }
    } else if token_type.contains("number") || token_type.contains("literal") {
        HighlightStyle {
            color: Some(palette.number),
            ..HighlightStyle::default()
        }
    } else if token_type.contains("keyword") || token_type.contains("storage") {
        HighlightStyle {
            color: Some(palette.keyword),
            font_weight: Some(FontWeight::BOLD),
            ..HighlightStyle::default()
        }
    } else {
        HighlightStyle::default()
    }
}

// ---------------------------------------------------------------------------
// Theme cell
// ---------------------------------------------------------------------------

thread_local! {
    /// The theme the highlighter paints with, refreshed by the shell on
    /// every frame. The engine hands `styles()` only its own resolver (the
    /// theme-locked semantic styles), so the app palette travels through
    /// this cell instead; the UI is single-threaded, hence a `RefCell`.
    static THEME: RefCell<Theme> = RefCell::new(Theme::default());
}

/// Publishes the current theme to the highlighter; called by the shell on
/// every frame so a system light/dark switch repaints with fresh colors.
pub fn set_highlight_theme(theme: &Theme) {
    THEME.with(|cell| *cell.borrow_mut() = theme.clone());
}

fn current_palette() -> SyntaxPalette {
    THEME.with(|cell| SyntaxPalette::from_theme(&cell.borrow()))
}

// ---------------------------------------------------------------------------
// Local tokenizer
// ---------------------------------------------------------------------------

/// End index (in `chars`) of the string opening at `index`: one past the
/// closing quote, or the line end when the string never closes. The closing
/// quote belongs to the string.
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

/// One-line tokenizer; `in_block` is true while a block comment opened on an
/// earlier line is still open. Returns the spans (byte offsets) plus whether
/// the line leaves a block comment open at its end.
fn tokenize_line(line: &str, mut in_block: bool) -> (Vec<(Range<usize>, SpanKind)>, bool) {
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let end_byte = |end: usize| match chars.get(end) {
        Some((byte, _)) => *byte,
        None => line.len(),
    };
    let mut spans: Vec<(Range<usize>, SpanKind)> = Vec::new();
    let mut index = 0;
    let mut after_state = false;
    // Byte of the `/*` that opened the running block comment (0 on a
    // continuation line).
    let mut block_start = 0;
    while index < chars.len() {
        let (byte, ch) = chars[index];
        if in_block {
            // Inside `/* ... */`: the line is comment until the terminator,
            // then normal tokenizing resumes.
            let close = (index..chars.len().saturating_sub(1))
                .find(|&i| chars[i].1 == '*' && chars[i + 1].1 == '/');
            match close {
                Some(i) => {
                    spans.push((block_start..end_byte(i + 2), SpanKind::Comment));
                    in_block = false;
                    index = i + 2;
                }
                None => {
                    spans.push((block_start..line.len(), SpanKind::Comment));
                    break;
                }
            }
            continue;
        }
        if ch == '/' && chars.get(index + 1).is_some_and(|(_, next)| *next == '/') {
            spans.push((byte..line.len(), SpanKind::Comment));
            break;
        }
        if ch == '/' && chars.get(index + 1).is_some_and(|(_, next)| *next == '*') {
            // The opener plus the rest of the line belong to the block; the
            // in-block branch below emits the span.
            block_start = byte;
            in_block = true;
            continue;
        }
        if ch == '"' {
            let end = scan_string(&chars, index);
            spans.push((byte..end_byte(end), SpanKind::String));
            index = end;
            continue;
        }
        if ch.is_ascii_digit()
            || (ch == '.'
                && chars
                    .get(index + 1)
                    .is_some_and(|(_, next)| next.is_ascii_digit()))
        {
            let end = scan_number(&chars, index);
            spans.push((byte..end_byte(end), SpanKind::Number));
            after_state = false;
            index = end;
            continue;
        }
        if ch.is_alphabetic() || ch == '_' {
            let end = scan_word(&chars, index);
            let word: String = chars[index..end].iter().map(|(_, ch)| *ch).collect();
            if KEYWORDS.contains(&word.as_str()) {
                spans.push((byte..end_byte(end), SpanKind::Keyword));
                after_state = word == "state";
            } else if after_state {
                // The identifier naming a state (`state Main ...`).
                spans.push((byte..end_byte(end), SpanKind::State));
                after_state = false;
            }
            index = end;
            continue;
        }
        index += 1;
    }
    (spans, in_block)
}

/// Tokenizes a whole document; the block-comment state each line ends with
/// carries over to the next.
pub(crate) fn tokenize_doc(text: &str) -> Vec<(Range<usize>, SpanKind)> {
    let mut out = Vec::new();
    let mut in_block = false;
    let mut base = 0;
    for line in text.split('\n') {
        let (spans, ends_open) = tokenize_line(line, in_block);
        in_block = ends_open;
        out.extend(
            spans
                .into_iter()
                .map(|(range, kind)| (base + range.start..base + range.end, kind)),
        );
        base += line.len() + 1;
    }
    out
}

// ---------------------------------------------------------------------------
// Server token mapping
// ---------------------------------------------------------------------------

/// Byte ranges of the server's whole-document tokens, in token order. Lines
/// or characters outside the text are skipped; the caller maps each range
/// to a style through the token type.
fn server_token_spans(text: &str, tokens: &[Token]) -> Vec<(Range<usize>, String)> {
    let rope = Rope::from(text);
    let line_count = rope.lines_len();
    let mut out = Vec::with_capacity(tokens.len());
    for token in tokens {
        let line = token.line;
        if line < 0 || (line as usize) >= line_count {
            continue;
        }
        let line_text = rope.slice_line(line as usize);
        let line_start = rope.line_start_offset(line as usize);
        let start = token.start_char.max(0) as usize;
        let end = (token.start_char + token.length).max(0) as usize;
        let start = line_start + line_text.char_to_byte_idx(start.min(line_text.len_chars()));
        let end = line_start + line_text.char_to_byte_idx(end.min(line_text.len_chars()));
        if start < end {
            out.push((start..end, token.token_type.clone()));
        }
    }
    out.sort_by_key(|(range, _)| range.start);
    out
}

/// Per-byte merge of the server's spans over the local tokenizer: the
/// server's lexer is authoritative where it answers, the local rule set
/// fills every byte the server stays silent on (strings, state names), so
/// neither reference's coverage is lost. Returns ordered, non-overlapping
/// runs that fully cover `range`.
fn compose_styles(
    range: &Range<usize>,
    local: &[(Range<usize>, SpanKind)],
    server: &[(Range<usize>, String)],
    palette: &SyntaxPalette,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if range.is_empty() {
        return Vec::new();
    }
    let mut slots = vec![HighlightStyle::default(); range.end - range.start];
    let mut overlay = |spans: &[(Range<usize>, HighlightStyle)]| {
        for (span, style) in spans {
            let start = span.start.max(range.start);
            let end = span.end.min(range.end);
            if start < end {
                for slot in slots[start - range.start..end - range.start].iter_mut() {
                    *slot = *style;
                }
            }
        }
    };
    let local: Vec<(Range<usize>, HighlightStyle)> = local
        .iter()
        .map(|(span, kind)| (span.clone(), style_for_kind(*kind, palette)))
        .collect();
    overlay(&local);
    let server: Vec<(Range<usize>, HighlightStyle)> = server
        .iter()
        .map(|(span, token_type)| (span.clone(), style_for_token(token_type, palette)))
        .collect();
    overlay(&server);

    let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut start = range.start;
    let mut current = slots[0];
    for (ix, slot) in slots.iter().enumerate().skip(1) {
        if *slot != current {
            out.push((start..range.start + ix, current));
            start = range.start + ix;
            current = *slot;
        }
    }
    out.push((start..range.end, current));
    out
}

// ---------------------------------------------------------------------------
// LSP token cache
// ---------------------------------------------------------------------------

/// The shared state between the highlighter and its in-flight LSP fetches.
#[derive(Default)]
struct LspCache {
    tokens: Vec<Token>,
    /// Whether `tokens` describe the current text; any edit clears it so
    /// edited bytes never keep stale colors while the fetch is in flight.
    applied: bool,
    /// Version of the most recent request; replies from older requests are
    /// dropped so a slow response cannot paint over edited text (the
    /// reference drops them by comparing its highlight version).
    latest_version: u64,
}

impl LspCache {
    /// Stores a reply, but only while it answers the latest request.
    fn accept(&mut self, tokens: Vec<Token>, version: u64) -> bool {
        if version != self.latest_version {
            return false;
        }
        self.tokens = tokens;
        self.applied = true;
        true
    }
}

// ---------------------------------------------------------------------------
// The highlighter
// ---------------------------------------------------------------------------

pub struct LismaHighlighter {
    /// The text of the last [`InputHighlighter::update`]; the tokenizer
    /// output and the server-token mapping are derived from it.
    text: String,
    local: Vec<(Range<usize>, SpanKind)>,
    lsp: Option<Arc<LspClient>>,
    doc_id: Option<String>,
    cache: Arc<Mutex<LspCache>>,
    next_version: u64,
}

impl LismaHighlighter {
    fn new(lsp: Option<Arc<LspClient>>, doc_id: Option<String>) -> Self {
        Self {
            text: String::new(),
            local: Vec::new(),
            lsp,
            doc_id,
            cache: Arc::new(Mutex::new(LspCache::default())),
            next_version: 0,
        }
    }

    /// Fetches the server's tokens for the current text. Highlighting is
    /// best-effort: failures keep the local tokenizer, like the reference.
    fn request_tokens(&mut self, cx: &mut Context<EditorState>) {
        let (Some(client), Some(doc_id)) = (self.lsp.clone(), self.doc_id.clone()) else {
            return;
        };
        self.next_version += 1;
        let version = self.next_version;
        self.cache.lock().unwrap().latest_version = version;
        let text = self.text.clone();
        let cache = self.cache.clone();
        // gpui cancels a Task the moment it is dropped, so the future must
        // be detached to actually run (a bare `let _task =` would be dropped
        // when this method returns and never poll).
        cx.spawn(async move |entity, cx| {
            if let Ok(tokens) = client.semantic_tokens(&doc_id, &text) {
                let fresh = cache.lock().unwrap().accept(tokens, version);
                if fresh {
                    // Repaint so the fresh tokens show.
                    let _ = entity.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
    }
}

impl InputHighlighter for LismaHighlighter {
    fn language(&self) -> SharedString {
        SharedString::from("lisma")
    }

    fn update(
        &mut self,
        _edit: Option<InputEdit>,
        text: &Rope,
        _folding: bool,
        _window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        self.text = text.to_string();
        self.local = tokenize_doc(&self.text);
        // Tokens for the old text must not paint over edited bytes: fall
        // back to the local tokenizer until the fresh reply lands.
        self.cache.lock().unwrap().applied = false;
        self.request_tokens(cx);
    }

    fn styles(
        &self,
        range: &Range<usize>,
        _resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let range = range.start.min(self.text.len())..range.end.min(self.text.len());
        if range.is_empty() {
            return Vec::new();
        }
        let palette = current_palette();
        let server = {
            let cache = self.cache.lock().unwrap();
            if cache.applied {
                server_token_spans(&self.text, &cache.tokens)
            } else {
                Vec::new()
            }
        };
        compose_styles(&range, &self.local, &server, &palette)
    }

    fn fold_ranges(&self, _text: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

/// The highlighter factory for LISMA documents. `lsp`/`doc_id` turn on
/// server-driven highlighting; `None` keeps the local tokenizer only (the
/// blueprint canvas editors have no LSP session).
pub fn lisma_highlighter_factory(
    lsp: Option<Arc<LspClient>>,
    doc_id: Option<String>,
) -> InputHighlighterFactory {
    Rc::new(move |_language: &str| {
        Some(Box::new(LismaHighlighter::new(lsp.clone(), doc_id.clone()))
            as Box<dyn InputHighlighter>)
    })
}

// ---------------------------------------------------------------------------
// Error gutter
// ---------------------------------------------------------------------------

/// Marks the rows carrying compiler diagnostics with the problems panel's
/// severity icon — the gutter half of the IDE-style error UX. The rows are
/// pushed by the shell whenever the active project's diagnostics change.
#[derive(Default)]
pub struct ErrorGutter {
    /// 0-based rows with at least one error diagnostic. The gutter is
    /// shared behind an `Rc` with the editor's decoration pass, so the
    /// shell pushes updates through a `RefCell`.
    rows: RefCell<Vec<i32>>,
}

impl ErrorGutter {
    pub fn set_rows(&self, rows: Vec<i32>) {
        *self.rows.borrow_mut() = rows;
    }
}

impl LineDecorationProvider for ErrorGutter {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let color = cx.theme().semantic_tokens().colors.destructive;
        let marked = self.rows.borrow();
        marked
            .iter()
            .filter(|row| **row >= 0 && rows.contains(&(**row as usize)))
            .map(|row| {
                LineDecoration::new(*row as usize)
                    .with_gutter_icon(IconName::CircleAlert.path(), color)
            })
            .collect()
    }

    fn has_gutter_icons(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// Diagnostics mapping
// ---------------------------------------------------------------------------

/// Maps the active project's compiler diagnostics onto the editor's
/// [`Diagnostic`] set: each positioned error becomes an Error-severity
/// diagnostic spanning the word at its position (a zero-width squiggle
/// would be invisible), positionless or out-of-range errors are skipped —
/// the problems panel still lists them.
pub fn diagnostics_for(text: &Rope, errors: &[ErrorInfo]) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for error in errors {
        if error.row < 1 {
            continue;
        }
        let line = (error.row - 1) as usize;
        if line >= text.lines_len() {
            continue;
        }
        let position = Position::new(line as u32, error.position.max(0) as u32);
        let offset = text.position_to_offset(&position);
        // Expand to the word at the position; a lone character keeps a
        // single-character squiggle, and the very end stays positionless.
        let range = match text.word_range(offset) {
            Some(range) => range,
            None => {
                let end = text
                    .char_at(offset)
                    .map_or(offset, |ch| offset + ch.len_utf8());
                offset..end
            }
        };
        out.push(
            Diagnostic::new(
                text.offset_to_position(range.start)..text.offset_to_position(range.end),
                error.message.clone(),
            )
            .with_severity(DiagnosticSeverity::Error)
            .with_source("isma"),
        );
    }
    out
}

/// The 0-based rows carrying errors — the gutter markers' input.
pub fn error_rows(errors: &[ErrorInfo]) -> Vec<i32> {
    errors
        .iter()
        .filter(|error| error.row >= 1)
        .map(|error| error.row - 1)
        .collect()
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, component::ThemeColor, component::theme::ThemeMode};

    use super::*;

    fn theme() -> Theme {
        // Tests run without the shell's per-frame update; publish one so the
        // palette helpers see a real theme.
        let theme = Theme::default();
        set_highlight_theme(&theme);
        theme
    }

    #[test]
    fn keywords_are_colored_with_the_readable_palette() {
        let theme = theme();
        let palette = SyntaxPalette::from_theme(&theme);
        let spans = tokenize_line("state x = 1", false).0;
        assert!(
            spans
                .iter()
                .any(|(range, kind)| *range == (0..5) && *kind == SpanKind::Keyword)
        );
        let style = style_for_kind(SpanKind::Keyword, &palette);
        assert_eq!(style.color, Some(palette.keyword));
        assert_eq!(style.font_weight, Some(FontWeight::BOLD));
        // The chrome token `accent` is a pastel background color: using it
        // as text color made keywords invisible on the light theme.
        assert_ne!(style.color, Some(theme.colors.accent));
    }

    #[test]
    fn local_tokenizer_colors_the_sample_like_the_reference() {
        let theme = theme();
        let palette = SyntaxPalette::from_theme(&theme);
        let spans = tokenize_line("const b = 7;", false).0;
        assert!(
            spans
                .iter()
                .any(|(range, kind)| *range == (0..5) && *kind == SpanKind::Keyword)
        );
        assert!(
            spans
                .iter()
                .any(|(range, kind)| *range == (10..11) && *kind == SpanKind::Number)
        );
        // Numbers used to paint with `button_warning`, a pastel button
        // background: near-invisible as text on the light theme.
        assert_ne!(
            style_for_kind(SpanKind::Number, &palette).color,
            Some(theme.colors.button_warning)
        );
        let comment = tokenize_line("// line comment", false).0;
        assert_eq!(comment.len(), 1);
        assert_eq!(comment[0].1, SpanKind::Comment);
        assert!(
            style_for_kind(SpanKind::Comment, &palette)
                .font_style
                .is_some()
        );
        // Strings paint with the reference's string color (Avalonia's
        // `LISMA.xshd` `#2E8B57`), identifiers that follow `state` with the
        // state color; anything else stays default text.
        let spans = tokenize_line("\"hello world\" Main", false).0;
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].1, SpanKind::String);
        let spans = tokenize_line("state Main", false).0;
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].1, SpanKind::Keyword);
        assert_eq!(spans[1].1, SpanKind::State);
    }

    #[test]
    fn block_comments_span_lines() {
        let theme = theme();
        let palette = SyntaxPalette::from_theme(&theme);
        let text = "/* block\n   comment */ state = 1;";
        let spans = tokenize_doc(text);
        // The opening line is entirely comment.
        let first_line: Vec<_> = spans.iter().filter(|(range, _)| range.start < 8).collect();
        assert_eq!(first_line.len(), 1);
        assert_eq!(first_line[0].1, SpanKind::Comment);
        assert_eq!(first_line[0].0, 0..8);
        // The continuation stays comment through `*/`, then tokenizes.
        let continuation: Vec<_> = spans.iter().filter(|(range, _)| range.start >= 8).collect();
        assert_eq!(continuation.len(), 3);
        assert_eq!(continuation[0].1, SpanKind::Comment);
        assert_eq!(continuation[1].1, SpanKind::Keyword);
        assert_eq!(continuation[2].1, SpanKind::Number);
        assert_eq!(
            style_for_kind(SpanKind::Comment, &palette).font_style,
            Some(FontStyle::Italic)
        );
    }

    /// The server's tokens paint over the local rule set, and bytes the
    /// server stays silent on keep their local color.
    #[test]
    fn server_tokens_paint_over_local_spans() {
        let theme = theme();
        let palette = SyntaxPalette::from_theme(&theme);
        let line = "\"abc\" state";
        let local = tokenize_line(line, false).0;
        let server = vec![(0..1, "keyword".to_string())];
        let merged = compose_styles(&(0..line.len()), &local, &server, &palette);
        // The server's claim on byte 0 wins over the string span.
        assert_eq!(merged[0].0, 0..1);
        assert_eq!(merged[0].1.color, Some(palette.keyword));
        // The rest of the string keeps the local string color.
        assert!(
            merged
                .iter()
                .any(|(range, style)| *range == (1..5) && style.color == Some(palette.string))
        );
        // Bytes the server never mentions keep their local keyword color.
        assert!(merged.iter().any(|(range, style)| *range == (6..11)
            && style.color == Some(palette.keyword)
            && style.font_weight == Some(FontWeight::BOLD)));
    }

    #[test]
    fn palette_is_readable_on_both_theme_modes() {
        // The palette used to read chrome tokens whose light-theme values
        // are pastel backgrounds: keywords and numbers came out
        // near-invisible. Light syntax colors must stay dark, dark ones
        // light; a unit mistake clamps to white/black and fails.
        let light = SyntaxPalette::from_theme(&theme());
        assert!(light.keyword.l <= 0.5, "keyword washed out");
        assert!(light.number.l <= 0.5, "number washed out");
        let mut dark = Theme::default();
        dark.mode = ThemeMode::Dark;
        dark.colors = Arc::unwrap_or_clone(ThemeColor::dark());
        let dark = SyntaxPalette::from_theme(&dark);
        assert!(dark.keyword.l >= 0.5, "keyword invisible on dark");
        assert!(dark.number.l >= 0.5, "number invisible on dark");
    }

    #[test]
    fn stale_server_tokens_are_discarded() {
        let mut cache = LspCache::default();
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
        cache.latest_version = 2;
        assert!(!cache.accept(old.clone(), 1));
        assert!(!cache.applied);
        assert!(cache.accept(fresh.clone(), 2));
        assert_eq!(cache.tokens, fresh);
        assert!(cache.applied);
    }

    #[test]
    fn server_tokens_map_across_lines() {
        let text = "let x = 1\nstate Main {\n}\n";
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
            // Out of range: skipped, never panics.
            Token {
                line: 99,
                start_char: 0,
                length: 1,
                token_type: "keyword".into(),
            },
        ];
        let spans = server_token_spans(text, &tokens);
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0], (0..3, "keyword".to_string()));
        assert_eq!(spans[1], (8..9, "number".to_string()));
        // Line 1 starts at byte 10: "let x = 1" is nine bytes plus the
        // newline.
        assert_eq!(spans[2], (10..15, "keyword".to_string()));
    }

    /// Diagnostics span the word at their position; positionless and
    /// out-of-range errors are skipped (the panel still lists them).
    #[gpui_kit::test]
    fn diagnostics_expand_to_words_and_skip_positionless(_cx: &mut TestAppContext) {
        let rope = Rope::from("alpha\nbeta gamma");
        let errors = vec![
            ErrorInfo {
                row: 2,
                position: 6,
                fragment_name: String::new(),
                message: "bad".into(),
            },
            ErrorInfo {
                row: -1,
                position: -1,
                fragment_name: String::new(),
                message: "no pos".into(),
            },
            ErrorInfo {
                row: 99,
                position: 0,
                fragment_name: String::new(),
                message: "oob".into(),
            },
        ];
        let diagnostics = diagnostics_for(&rope, &errors);
        assert_eq!(diagnostics.len(), 1);
        let diagnostic = &diagnostics[0];
        assert_eq!(diagnostic.message, "bad");
        assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
        // Row 2, column 6 is inside "gamma": the squiggle spans the word.
        assert_eq!(diagnostic.range.start.line, 1);
        assert_eq!(diagnostic.range.start.character, 5);
        assert_eq!(diagnostic.range.end.character, 10);
    }

    #[test]
    fn error_rows_are_zero_based() {
        let errors = vec![
            ErrorInfo {
                row: 2,
                position: 0,
                fragment_name: String::new(),
                message: "a".into(),
            },
            ErrorInfo {
                row: -1,
                position: -1,
                fragment_name: String::new(),
                message: "b".into(),
            },
        ];
        assert_eq!(error_rows(&errors), vec![1]);
    }
}
