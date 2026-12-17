//! Rune's `TextEdit` and `text_input` own the editing: keys, word and line
//! motion, selection, clipboard, undo, IME, the caret's blink, and scrolling a
//! long value under the caret.
//!
//! An app binding on a key a person could be typing needs no `!TextInput`
//! guard: keys typed into a focused field stay the
//! field's, and the host sees them only through [`Field::on_key`].

use std::ops::Range;
use std::rc::Rc;

use rune::{CaretStyle, ClipboardContent, Color, El, KeyEvent, Span, TextEdit, Tx, auto_grow, el};

use luma_ui_base::{fonts, ladder, rpx};

/// One wrapped line: whole points so auto-growing fields and anchored pills
/// stay on the pixel grid across line counts.
pub const LINE_HEIGHT: f32 = 22.0;
pub const TEXT_SIZE: f32 = 14.0;

/// Caret blink half-period, the standard textarea cadence. Rune's caret blinks
/// at the platform's rate, which is this where the platform gives none.
pub const CARET_BLINK_MS: u64 = 500;

/// The caret is a 2 pt bar; Rune's default is 1.5.
const CARET_WIDTH: f32 = 2.0;

/// A pause longer than this starts a fresh undo step, so undo rewinds in the
/// bursts the user typed. Rune's own history joins a whole run however long it
/// pauses (Chromium's rule).
const UNDO_COALESCE_S: f64 = 0.7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditKind {
    Insert,
    Delete,
}

/// One enum rather than two booleans: "multi-line" and "what Enter does" are
/// not independent facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Composer,
    /// A composer where Enter starts a line and ⌘Enter or Ctrl+Enter submits,
    /// for words nobody should send by accident.
    Note,
    Search,
}

/// Passed in rather than read from a theme: this
/// crate sits under every palette in the app (the chat's roles and the
/// instrument ladder both reach it), and a field that reached back would
/// invert the dependency.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    pub text: Color,
    pub placeholder: Color,
    pub selection: Color,
    pub caret: Color,
}

impl Default for Style {
    fn default() -> Self {
        let text = ladder::foreground();
        Self {
            text,
            placeholder: ladder::muted_foreground(),
            selection: ladder::accent().alpha(0.24),
            caret: text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Not sent for [`TextInput::set_text`]: the host made that change itself.
    Edited,
    Submitted,
    Cancelled,
    CursorMoved,
    Measured,
    Blurred,
}

type Highlighter = Rc<dyn Fn(&str) -> Vec<(Range<usize>, Color)>>;
type CopyFallback = Rc<dyn Fn() -> Option<String>>;

#[derive(Clone)]
pub struct TextInput {
    mode: Mode,
    secret: bool,
    style: Style,
    text_size: f32,
    max_content_height: f32,
    placeholder: String,
    edit: TextEdit,
    copy_fallback: Option<CopyFallback>,
    highlight: Option<Highlighter>,
    /// The selection an edit left, so the selection report Rune sends right
    /// after an edit is not taken for a caret move.
    edited_at: Option<(usize, usize)>,
    last_edit: Option<(EditKind, f64)>,
    /// In points, 0 before the first layout.
    width: f32,
    layout_epoch: u64,
    /// An Escape the field passed on. Rune blurs a field when nothing else
    /// takes the key; the field keeps the keyboard, so the blur that follows
    /// is undone.
    escaping: Option<f64>,
}

impl Default for TextInput {
    fn default() -> Self {
        Self::search("")
    }
}

impl std::fmt::Debug for TextInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextInput")
            .field("mode", &self.mode)
            .field("secret", &self.secret)
            .field("placeholder", &self.placeholder)
            .field("edit", &self.edit)
            .finish_non_exhaustive()
    }
}

impl TextInput {
    pub fn composer(placeholder: impl Into<String>, max_content_height: f32) -> Self {
        Self::new(Mode::Composer, placeholder, max_content_height)
    }

    pub fn note(placeholder: impl Into<String>, max_content_height: f32) -> Self {
        Self::new(Mode::Note, placeholder, max_content_height)
    }

    /// One row, by construction: a search field that could grow would move the
    /// list under the pointer as the query is typed.
    pub fn search(placeholder: impl Into<String>) -> Self {
        Self::new(Mode::Search, placeholder, LINE_HEIGHT)
    }

    /// Rune's secure field masks every character, keeps nothing on the
    /// clipboard and no undo history, and drops its buffers zeroed. The host
    /// still reads [`Self::text`]; what it does with it is the host's to keep
    /// safe.
    pub fn secret(placeholder: impl Into<String>) -> Self {
        Self {
            secret: true,
            ..Self::new(Mode::Search, placeholder, LINE_HEIGHT)
        }
    }

    fn new(mode: Mode, placeholder: impl Into<String>, max_content_height: f32) -> Self {
        Self {
            mode,
            secret: false,
            style: Style::default(),
            text_size: TEXT_SIZE,
            max_content_height,
            placeholder: placeholder.into(),
            edit: TextEdit::default(),
            copy_fallback: None,
            highlight: None,
            edited_at: None,
            last_edit: None,
            width: 0.0,
            layout_epoch: 0,
            escaping: None,
        }
    }

    /// The composer keeps focus while the reader reads the transcript, so a
    /// bare ⌘C there means "copy what I selected in the thread". The field
    /// cannot know that, and reaching for the markdown crate would point this
    /// crate at one that depends on it, so the field asks outward.
    pub fn set_copy_fallback(&mut self, ask: impl Fn() -> Option<String> + 'static) {
        self.copy_fallback = Some(Rc::new(ask));
    }

    /// Spans are ignored while an IME composition is open, whose underline matters more
    /// than a token colour for those few keystrokes.
    pub fn set_highlight(
        &mut self,
        highlight: impl Fn(&str) -> Vec<(Range<usize>, Color)> + 'static,
    ) {
        self.highlight = Some(Rc::new(highlight));
    }

    pub fn set_style(&mut self, style: Style) {
        self.style = style;
    }

    pub fn set_placeholder(&mut self, placeholder: impl Into<String>) {
        self.placeholder = placeholder.into();
    }

    pub fn set_text_size(&mut self, size: f32) {
        self.text_size = size;
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.edit.text
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.edit.text.is_empty()
    }

    #[must_use]
    pub fn has_newline(&self) -> bool {
        self.edit.text.contains('\n')
    }

    /// Zero while empty: an empty field must not measure as wide as its own
    /// placeholder.
    #[must_use]
    pub fn measured_text_width(&self) -> f32 {
        if self.is_empty() {
            return 0.0;
        }
        rune::text::measure(&self.edit.text, &[], self.text_style(), None).0
    }

    #[must_use]
    pub fn measured_content_height(&self) -> f32 {
        let wrap = (self.mode != Mode::Search && self.width > 0.0).then_some(self.width);
        let height = rune::text::measure(&self.edit.text, &[], self.text_style(), wrap).1;
        height.max(rpx(LINE_HEIGHT))
    }

    #[must_use]
    pub fn measured_width(&self) -> f32 {
        self.width
    }

    /// Strictly increasing. It moves on every layout report and every edit:
    /// Rune runs a handler only after the previous change was laid out, so an
    /// edit that arrives after a host's decision was measured after it too.
    #[must_use]
    pub fn layout_epoch(&self) -> u64 {
        self.layout_epoch
    }

    fn text_style(&self) -> rune::TextStyle {
        fonts::sans(rpx(self.text_size), fonts::REGULAR).lh(rpx(LINE_HEIGHT))
    }

    #[must_use]
    pub fn cursor_offset(&self) -> usize {
        self.edit.focus.min(self.edit.text.len())
    }

    #[must_use]
    pub fn selected_range(&self) -> Range<usize> {
        let (start, end) = self.edit.range();
        start..end
    }

    #[must_use]
    pub fn is_focused(&self) -> bool {
        self.edit.focused
    }

    /// Takes the keyboard once the change is on screen.
    pub fn focus(&mut self) {
        self.edit.focused = true;
    }

    pub fn blur(&mut self) {
        self.edit.focused = false;
    }

    /// Undo does not reach back past it: a draft
    /// load or a clear-on-submit is a new document, not an edit, and one that
    /// could be undone would restore text into a field that has moved on.
    pub fn set_text(&mut self, text: impl Into<String>) {
        self.edit.replace_text(text);
        self.edited_at = None;
        self.last_edit = None;
    }

    fn split_undo(&mut self, event: &KeyEvent, now: f64) {
        let (kind, breaks) = match &event.key {
            rune::Key::Text(typed) if !event.mods.cmd => {
                (EditKind::Insert, typed.starts_with([' ', '\t']))
            }
            rune::Key::Enter => (EditKind::Insert, true),
            rune::Key::Backspace | rune::Key::Delete => (EditKind::Delete, false),
            _ => return,
        };
        let joins = self
            .last_edit
            .is_some_and(|(last, at)| last == kind && now - at < UNDO_COALESCE_S);
        if breaks || !joins {
            self.edit.break_history_group();
        }
        self.last_edit = Some((kind, now));
    }

    pub fn edit(&self) -> &TextEdit {
        &self.edit
    }

    pub fn edit_mut(&mut self) -> &mut TextEdit {
        &mut self.edit
    }

    pub fn view<S: 'static>(
        &self,
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut TextInput + 'static,
    ) -> Field<'_, S> {
        Field {
            input: self,
            lens: Rc::new(lens),
            key: None,
            draft: false,
            on_key: None,
            on_paste: None,
            on_event: None,
        }
    }

    fn spans(&self) -> Vec<Span> {
        let Some(highlight) = &self.highlight else {
            return Vec::new();
        };
        if self.secret || self.edit.is_composing() || self.is_empty() {
            return Vec::new();
        }
        let text = &self.edit.text;
        let mut at = 0;
        let mut spans = Vec::new();
        for (len, color) in run_lengths(text.len(), &highlight(text)) {
            if let Some(color) = color {
                let mut span = Span::new(at, at + len);
                span.color = Some(color);
                spans.push(span);
            }
            at += len;
        }
        spans
    }
}

type Lens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut TextInput>;
type KeyHook<S> = Rc<dyn Fn(&mut S, &KeyEvent, &mut Tx) -> bool>;
type PasteHook<S> = Rc<dyn Fn(&mut S, &ClipboardContent, &mut Tx) -> bool>;
type EventHook<S> = Rc<dyn Fn(&mut S, Event, &mut Tx)>;

pub struct Field<'a, S> {
    input: &'a TextInput,
    lens: Lens<S>,
    key: Option<String>,
    draft: bool,
    on_key: Option<KeyHook<S>>,
    on_paste: Option<PasteHook<S>>,
    on_event: Option<EventHook<S>>,
}

impl<S: 'static> Field<'_, S> {
    pub(crate) fn is_focused(&self) -> bool {
        self.input.is_focused()
    }

    pub(crate) fn lens(&self) -> Lens<S> {
        self.lens.clone()
    }

    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Escape is consumed so the first escape drops the draft and nothing
    /// behind it.
    pub fn draft(mut self, on: bool) -> Self {
        self.draft = on;
        self
    }

    pub fn on_key(mut self, f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.on_key = Some(Rc::new(f));
        self
    }

    /// A composer's paste, before the field's own, with every form the
    /// clipboard held: an image or files carry no text, and the field alone
    /// would drop them. True when the host took it.
    pub fn on_paste(
        mut self,
        f: impl Fn(&mut S, &ClipboardContent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_paste = Some(Rc::new(f));
        self
    }

    pub fn on_event(mut self, f: impl Fn(&mut S, Event, &mut Tx) + 'static) -> Self {
        self.on_event = Some(Rc::new(f));
        self
    }

    pub fn build(self) -> El {
        let input = self.input;
        let key = self.key.unwrap_or_else(|| "input".to_owned());
        let style = input.text_style();
        let ink = if input.is_empty() {
            input.style.placeholder
        } else {
            input.style.text
        };
        let emit = self.on_event.clone();
        let send = move |s: &mut S, event: Event, tx: &mut Tx| {
            if let Some(f) = &emit {
                f(s, event, tx);
            }
        };

        let lens = self.lens.clone();
        let mut field = rune::text_input(&input.edit, style)
            .key(key.clone())
            .color(ink)
            .placeholder(input.placeholder.clone(), input.style.placeholder)
            .caret(input.style.caret, input.style.selection)
            .caret_style(CaretStyle {
                width: CARET_WIDTH,
                ..CaretStyle::DEFAULT
            })
            .w_full()
            .on_edit(rune::edit_access(move |s: &mut S| &mut lens(s).edit));
        if !input.placeholder.is_empty() {
            field = field.label(input.placeholder.clone());
        }

        let spans = input.spans();
        if !spans.is_empty() {
            field = field.spans(spans);
        }

        let (lens, send_change) = (self.lens.clone(), send.clone());
        field = field.on_input_change(move |s: &mut S, tx| {
            let input = lens(s);
            input.edited_at = Some((input.edit.anchor, input.edit.focus));
            input.layout_epoch += 1;
            send_change(s, Event::Edited, tx);
        });

        let (lens, send_move) = (self.lens.clone(), send.clone());
        field = field.on_input_selection(move |s: &mut S, tx| {
            let input = lens(s);
            let at = (input.edit.anchor, input.edit.focus);
            if input.edited_at.take() == Some(at) {
                return;
            }
            send_move(s, Event::CursorMoved, tx);
        });

        let send_submit = send.clone();
        field = field
            .on_submit(move |s: &mut S, tx| send_submit(s, Event::Submitted, tx))
            .return_inserts_newline(input.mode == Mode::Note);

        let (lens, send_key, hook) = (self.lens.clone(), send.clone(), self.on_key.clone());
        let cancels = input.mode != Mode::Search || self.draft;
        field = field.on_input_key(move |s: &mut S, event: &KeyEvent, tx| {
            if let Some(hook) = &hook
                && hook(s, event, tx)
            {
                return true;
            }
            if cancels && event.key == rune::Key::Escape && !lens(s).edit.is_composing() {
                send_key(s, Event::Cancelled, tx);
                return true;
            }
            if event.is_command('c') && !event.mods.shift {
                let input = lens(s);
                if !input.secret
                    && input.selected_range().is_empty()
                    && let Some(text) = input.copy_fallback.as_ref().and_then(|ask| ask())
                {
                    tx.copy(text);
                    return true;
                }
            }
            let now = tx.clock();
            let input = lens(s);
            input.split_undo(event, now);
            input.escaping = (event.key == rune::Key::Escape).then_some(now);
            false
        });

        let (lens, send_measure) = (self.lens.clone(), send.clone());
        field = field.on_layout_tx(move |s: &mut S, rect: [f32; 4], tx| {
            let input = lens(s);
            if input.width == rect[2] {
                return;
            }
            input.width = rect[2];
            input.layout_epoch += 1;
            send_measure(s, Event::Measured, tx);
        });

        match input.mode {
            Mode::Search => {
                field = field.single_line();
                if input.secret {
                    field = field.secure();
                }
                // Rune's one-line field drops a pasted line break, which runs
                // "one\ntwo" together; this one puts a space where each break was.
                let lens = self.lens.clone();
                field = field.on_input_paste(move |s: &mut S, content, _| {
                    let pasted = content.text();
                    if !pasted.contains(['\n', '\r']) {
                        return false;
                    }
                    let flat = pasted.replace("\r\n", " ").replace(['\n', '\r'], " ");
                    lens(s).edit.insert(flat.trim_end_matches(' '));
                    true
                });
                let send_blur = send;
                let (lens, refocus) = (self.lens.clone(), key.clone());
                field = field.on_focus_change(move |s: &mut S, focused, tx| {
                    let escaped = lens(s).escaping.take() == Some(tx.clock());
                    if focused {
                        return;
                    }
                    if escaped {
                        tx.focus(refocus.clone(), false);
                        return;
                    }
                    send_blur(s, Event::Blurred, tx);
                });
                field
            }
            Mode::Composer | Mode::Note => {
                if let Some(hook) = self.on_paste {
                    field =
                        field.on_input_paste(move |s: &mut S, content, tx| hook(s, content, tx));
                }
                let lines = (input.max_content_height / LINE_HEIGHT).round().max(1.0) as usize;
                el().key(format!("{key}-box"))
                    .w_full()
                    .child(auto_grow(field, 1, lines).max_h(rpx(input.max_content_height)))
            }
        }
    }
}

fn run_lengths(len: usize, spans: &[(Range<usize>, Color)]) -> Vec<(usize, Option<Color>)> {
    let mut sorted: Vec<(Range<usize>, Color)> = spans
        .iter()
        .map(|(range, color)| (range.start.min(len)..range.end.min(len), *color))
        .filter(|(range, _)| range.start < range.end)
        .collect();
    sorted.sort_by_key(|(range, _)| range.start);

    let mut runs = Vec::with_capacity(sorted.len() * 2 + 1);
    let mut at = 0;
    for (range, color) in sorted {
        if range.end <= at {
            continue;
        }
        let start = range.start.max(at);
        if start > at {
            runs.push((start - at, None));
        }
        runs.push((range.end - start, Some(color)));
        at = range.end;
    }
    if at < len {
        runs.push((len - at, None));
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_runs_tile_the_text() {
        let red = Color {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let blue = Color {
            r: 0.0,
            g: 0.0,
            b: 1.0,
            a: 1.0,
        };
        let runs = run_lengths(10, &[(2..4, red), (7..9, blue)]);
        assert_eq!(
            runs,
            vec![
                (2, None),
                (2, Some(red)),
                (3, None),
                (2, Some(blue)),
                (1, None)
            ]
        );
        assert_eq!(runs.iter().map(|(len, _)| len).sum::<usize>(), 10);

        assert_eq!(
            run_lengths(4, &[(2..99, red)]),
            vec![(2, None), (2, Some(red))]
        );
        assert_eq!(run_lengths(4, &[(9..12, red)]), vec![(4, None)]);
        assert_eq!(
            run_lengths(6, &[(0..4, red), (2..6, blue)]),
            vec![(4, Some(red)), (2, Some(blue))]
        );
        assert_eq!(run_lengths(5, &[]), vec![(5, None)]);
        assert_eq!(
            run_lengths(0, &[(0..3, red)]),
            Vec::<(usize, Option<Color>)>::new()
        );
    }
}
