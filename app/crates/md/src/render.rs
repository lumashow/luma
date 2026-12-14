//! Adapted from zeron (MIT, © 2026 Wing) — crates/ui/src/markdown/render.rs
//!
//! Syntax highlighting arrives as color-only spans on the identical mono
//! font, so layout never changes (mugen's "highlight is pure paint").

use std::cell::RefCell;
use std::ops::Range;
use std::time::Duration;

use luma_ui_base::button::{Enabled, icon_button};
use luma_ui_base::color::ColorExt;
use luma_ui_base::icons::IconName;
use luma_ui_base::radius;
use rune::{
    Align, Color, El, Link, LinkHandler, Span, TextStyle, Tx, col, el, memo, rich, row, text,
};

use crate::parser::{Block, BlockTree, InlineRun, TableAlign};
use crate::theme::{Theme, card_bg, glass_generation, hairline, ink};
use crate::{HighlightSpan, HighlightedCode, Highlighter};

/// zeron mdBlockGap.
pub const MD_BLOCK_GAP: f32 = 12.0;
/// zeron: 15px / 24px.
pub const MD_TEXT_SIZE: f32 = 15.0;
pub const MD_LINE_HEIGHT: f32 = 24.0;
pub const CODE_TEXT_SIZE: f32 = 13.0;
pub const CODE_LINE_HEIGHT: f32 = 20.0;
pub const CODE_PADDING_X: f32 = 12.0;
pub const CODE_PADDING_Y: f32 = 10.0;
/// Always present, and a declared height — a header that came and went with
/// the info string would make a block's height depend on its fence, and would
/// leave a block that named no language with no way to copy it.
pub const CODE_HEADER_HEIGHT: f32 = 28.0;

/// Callers that fold a code block into a height they declare — the chat's
/// tool card, whose fold is tweened — need the same number the element will
/// produce, and two spellings of it would drift.
#[must_use]
pub fn code_block_height(code: &str) -> f32 {
    /// The rule under the header is not counted: a declared height includes its border, so the rule sits
    /// inside [`CODE_HEADER_HEIGHT`].
    const HAIRLINE: f32 = 1.0;
    2.0 * HAIRLINE + CODE_HEADER_HEIGHT + 2.0 * CODE_PADDING_Y + code_lines(code) * CODE_LINE_HEIGHT
}

fn code_lines(code: &str) -> f32 {
    code.split('\n').count() as f32
}

/// Comet: 1.2s.
pub const COPIED_FOR: Duration = Duration::from_millis(1200);

thread_local! {
    /// One at a time: a click lands on one button, and the check is only an
    /// acknowledgement. The due time is on `Tx::clock`, not the wall clock,
    /// so a headless run's virtual clock turns the check back too.
    static COPIED: RefCell<Option<(String, f64)>> = const { RefCell::new(None) };
}

/// The host's `poll` passes its clock and returns this, so the button turns
/// back.
pub fn poll_copied(clock: f64) -> bool {
    COPIED.with_borrow_mut(|copied| {
        let due = copied.as_ref().is_some_and(|(_, until)| clock >= *until);
        if due {
            *copied = None;
        }
        due
    })
}

fn copied(id: &str) -> bool {
    COPIED.with_borrow(|copied| copied.as_ref().is_some_and(|(key, _)| key == id))
}

fn copied_under(prefix: &str) -> bool {
    COPIED.with_borrow(|copied| {
        copied
            .as_ref()
            .is_some_and(|(key, _)| key.starts_with(prefix))
    })
}

// A port of mugen-markdown 0.6.2's `TableBlock` under zeron's resolved md
// theme. The design is frameless ("flat hairline"): 1px horizontal rules under
// the header and between rows are the only chrome — no outer box, no header
// fill, no corner radius (theme: headerBackground transparent, radius 0).
/// zeron `table.cellPadding`.
pub const TABLE_CELL_PADDING: f32 = 12.0;
/// zeron `table.gap`.
pub const TABLE_DIVIDER: f32 = 1.0;
/// zeron `table.headerWeight`.
pub const TABLE_HEADER_WEIGHT: f32 = 700.0;
/// Floor for a column's max-content share, so a short column ("1k") beside a
/// prose column keeps a readable width (mugen `MIN_COLUMN_CONTENT`).
pub const TABLE_MIN_COLUMN_CONTENT: f32 = 48.0;
/// Padding included (zeron `table.minColumnWidth`). Naturally narrower
/// columns keep their content width; wider ones wrap down to this floor, then
/// the table scrolls.
pub const TABLE_MIN_COLUMN_WIDTH: f32 = 96.0;
/// zeron md theme `table.borderColor`: rgba(255,255,255,0.1).
pub fn table_hairline() -> Color {
    hairline(0.10)
}

/// Seconds. A judgement: Rune fades each
/// word over one fixed duration on `1 − (1 − p)^3`, starting words 5.5–20 ms
/// apart.
pub const REVEAL_FADE: f32 = 0.2;

#[derive(Clone, Debug)]
pub struct RenderOptions {
    /// Must be unique among the rows of one view build.
    pub row_key: String,
    /// Seconds.
    pub reveal: Option<f32>,
}

impl RenderOptions {
    pub fn settled(row_key: impl Into<String>) -> Self {
        Self {
            row_key: row_key.into(),
            reveal: None,
        }
    }

    pub fn streaming(row_key: impl Into<String>) -> Self {
        Self {
            row_key: row_key.into(),
            reveal: Some(REVEAL_FADE),
        }
    }
}

pub type CodeHighlight<'a> = Option<&'a HighlightedCode>;

/// Each top-level block is memoized on its content, so a streamed append
/// rebuilds only the blocks the incremental parser touched: the per-commit
/// cost stays O(tail block), flat in the reply's length.
pub fn render_tree(
    tree: &BlockTree,
    opts: &RenderOptions,
    theme: &Theme,
    highlighter: &dyn Highlighter,
) -> El {
    col()
        .w_full()
        .gap(MD_BLOCK_GAP)
        .children(tree.blocks.iter().enumerate().map(|(ix, top)| {
            let version = (
                &top.block,
                opts.reveal.map(f32::to_bits),
                glass_generation(),
                copied_under(&format!("{}-copy{ix}-", opts.row_key)),
            );
            memo(format!("{}:b{ix}", opts.row_key), version, || {
                let document = match &top.block {
                    Block::CodeBlock { language, code } => {
                        highlighter.highlight(language.as_deref(), code)
                    }
                    _ => None,
                };
                render_block(&top.block, ix, ix, opts, theme, document.as_deref())
            })
        }))
}

pub fn render_block(
    block: &Block,
    top_ix: usize,
    ix: usize,
    opts: &RenderOptions,
    theme: &Theme,
    highlight: CodeHighlight,
) -> El {
    match block {
        Block::Paragraph { runs } => {
            text_element(runs, MD_TEXT_SIZE, MD_LINE_HEIGHT, 400.0, opts, theme)
        }
        Block::Heading { level, runs } => {
            let (size, line) = heading_metrics(*level);
            text_element(runs, size, line, 600.0, opts, theme)
        }
        Block::CodeBlock { language, code } => render_code_block(
            language.as_deref(),
            code,
            top_ix,
            ix,
            opts,
            theme,
            highlight,
        ),
        Block::BlockQuote { children } => {
            col()
                .border_sides([0.0, 0.0, 0.0, 2.0], theme.accent.opacity(0.6))
                .border_layout()
                .fill(theme.accent.opacity(0.05))
                .corners([0.0, radius::CONTROL, radius::CONTROL, 0.0])
                .pl(12.0)
                .pr(10.0)
                .py(6.0)
                .gap(8.0)
                .children(children.iter().enumerate().map(|(ci, child)| {
                    render_block(child, top_ix, ix * 100 + ci, opts, theme, None)
                }))
        }
        Block::List {
            ordered_start,
            items,
        } => {
            col()
                .gap(4.0)
                .children(items.iter().enumerate().map(|(item_ix, item)| {
                    // Neutral markers, as comet draws them — hue is for meaning,
                    // and a bullet means nothing. A real 5px disc, because the
                    // glyph "•" reads too small at 14px.
                    let marker = match ordered_start {
                        Some(start) => text(format!("{}.", start + item_ix as u64))
                            .font(body(MD_TEXT_SIZE, MD_LINE_HEIGHT, 400.0, theme))
                            .color(theme.text_faint)
                            .min_w(18.0),
                        None => el().min_w(18.0).h(MD_LINE_HEIGHT).items_center().child(
                            el().ml(1.0)
                                .size(5.0, 5.0)
                                .radius(2.5)
                                .fill(theme.text_faint),
                        ),
                    };
                    row().gap(8.0).child(marker).child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(4.0)
                            .children(item.iter().enumerate().map(|(ci, child)| {
                                render_block(
                                    child,
                                    top_ix,
                                    ix * 100 + item_ix * 10 + ci,
                                    opts,
                                    theme,
                                    None,
                                )
                            })),
                    )
                }))
        }
        Block::Table {
            header,
            rows,
            align,
        } => render_table(header, rows, align, opts, theme),
        Block::Rule => el().h(1.0).w_full().fill(theme.border),
    }
}

/// zeron: h2 ≈ 16px semibold; headings step down quickly toward body size.
fn heading_metrics(level: u8) -> (f32, f32) {
    match level {
        1 => (19.0, 27.0),
        2 => (16.0, 24.0),
        3 => (15.0, 22.0),
        _ => (14.0, 22.0),
    }
}

fn body(size: f32, line_height: f32, weight: f32, theme: &Theme) -> TextStyle {
    TextStyle::new(size, weight)
        .family(theme.font_sans)
        .lh(line_height)
}

pub struct TableColumns {
    /// Padding included.
    pub naturals: Vec<f32>,
    /// Padding included.
    pub minimums: Vec<f32>,
    /// The width below which the table stops shrinking and scrolls.
    pub min_table_width: f32,
}

/// A port of mugen `tableColumns`. `content_widths` are per-column
/// max-content widths without padding; the source adds `2 * cellPadding`.
pub fn table_columns(content_widths: &[f32]) -> TableColumns {
    let naturals: Vec<f32> = content_widths
        .iter()
        .map(|w| w.max(TABLE_MIN_COLUMN_CONTENT) + 2.0 * TABLE_CELL_PADDING)
        .collect();
    let minimums: Vec<f32> = naturals
        .iter()
        .map(|n| n.min(TABLE_MIN_COLUMN_WIDTH))
        .collect();
    let min_table_width = minimums.iter().sum();
    TableColumns {
        naturals,
        minimums,
        min_table_width,
    }
}

/// Each cell flexes by its max-content width from a zero basis, with a
/// minimum of `min(max-content, 96px)`, so widths are content-proportional
/// with a readable per-column floor.
///
/// Rune's `scroll_x` lays its one child out at `width: max-content` and adds
/// `min-width: 100%` only when the child sets no min-width of its own. The
/// rows' max-content is the sum of the column floors, so leaving the
/// min-width unset gives `max(floors, viewport)`: the columns fill a wide
/// viewport and scroll past a narrow one.
fn render_table(
    header: &[Vec<InlineRun>],
    rows: &[Vec<Vec<InlineRun>>],
    align: &[TableAlign],
    opts: &RenderOptions,
    theme: &Theme,
) -> El {
    let all: Vec<&[Vec<InlineRun>]> = std::iter::once(header)
        .filter(|h| !h.is_empty())
        .chain(rows.iter().map(Vec::as_slice))
        .collect();
    let cols = all.iter().map(|r| r.len()).max().unwrap_or(0);
    if cols == 0 {
        return el();
    }
    let has_header = !header.is_empty();

    let mut flats: Vec<Vec<Option<(Flat, f32)>>> = Vec::with_capacity(all.len());
    let mut content = vec![0.0f32; cols];
    for (r, row_runs) in all.iter().enumerate() {
        let weight = if has_header && r == 0 {
            TABLE_HEADER_WEIGHT
        } else {
            400.0
        };
        let mut out = Vec::with_capacity(cols);
        for (c, natural) in content.iter_mut().enumerate() {
            let Some(runs) = row_runs.get(c) else {
                out.push(None);
                continue;
            };
            let flat = flatten(runs, theme, weight);
            if !flat.text.is_empty() {
                let style = body(MD_TEXT_SIZE, MD_LINE_HEIGHT, weight, theme);
                let (_, width) = rune::text::content_widths(&flat.text, &flat.spans, style);
                *natural = natural.max(width);
            }
            out.push(Some((flat, weight)));
        }
        flats.push(out);
    }
    let geo = table_columns(&content);

    let divider = table_hairline();
    let mut inner = col().w_full();
    for (r, cells) in flats.into_iter().enumerate() {
        if r > 0 {
            inner = inner.child(el().h(TABLE_DIVIDER).w_full().fill(divider));
        }
        let mut row_el = row().w_full();
        for (c, cell_flat) in cells.into_iter().enumerate() {
            let mut cell = col()
                .w(0.0)
                .grow(geo.naturals[c])
                .shrink_by(geo.naturals[c])
                .min_w(geo.minimums[c])
                .padding(TABLE_CELL_PADDING);
            if let Some((flat, weight)) = cell_flat {
                let text_align = match align.get(c).copied().unwrap_or_default() {
                    TableAlign::Left => Align::Start,
                    TableAlign::Center => Align::Center,
                    TableAlign::Right => Align::End,
                };
                cell = cell.child(
                    flat_text_element(flat, MD_TEXT_SIZE, MD_LINE_HEIGHT, weight, opts, theme)
                        .align(text_align),
                );
            }
            row_el = row_el.child(cell);
        }
        inner = inner.child(row_el);
    }
    el().w_full().scroll_x().child(inner)
}

pub struct Flat {
    pub text: String,
    pub spans: Vec<Span>,
    pub links: Vec<(Range<usize>, String)>,
    pub strikes: Vec<Range<usize>>,
}

pub fn inline_code_text(theme: &Theme) -> Color {
    theme.code_text
}
pub fn inline_code_wash(theme: &Theme) -> Color {
    theme.code_wash
}
/// The wash extends this far past the glyphs (paint only).
pub const INLINE_CODE_PAD_X: f32 = 2.0;

/// Strong runs never drop below semibold; a table header's 700 stays 700.
fn flatten(runs: &[InlineRun], theme: &Theme, base_weight: f32) -> Flat {
    let mut text = String::new();
    let mut spans: Vec<Span> = Vec::with_capacity(runs.len());
    let mut links: Vec<(Range<usize>, String)> = Vec::new();
    let mut strikes: Vec<Range<usize>> = Vec::new();
    for run in runs {
        if run.text.is_empty() {
            continue;
        }
        let start = text.len();
        text.push_str(&run.text);
        let end = text.len();
        let mut span = Span::new(start, end);
        let mut styled = false;
        if run.style.code {
            span = span
                .mono()
                .color(inline_code_text(theme))
                .bg(inline_code_wash(theme), INLINE_CODE_PAD_X);
            styled = true;
        }
        if run.style.bold && base_weight < 600.0 {
            span = span.weight(600.0);
            styled = true;
        }
        if run.style.italic {
            span = span.italic();
            styled = true;
        }
        // Links stay monochrome — foreground with an underline (zeron's md
        // theme underlines in the text color; indigo is reserved for primary
        // actions).
        if let Some(url) = &run.style.link {
            span = span.underline(theme.text_muted);
            styled = true;
            // A still-streaming link keeps link styling — so the URL's
            // completion changes nothing visually — but is not clickable
            // until the real destination exists.
            if url != crate::mend::PENDING_LINK_URL {
                match links.last_mut() {
                    Some((range, last)) if range.end == start && last == url => range.end = end,
                    _ => links.push((start..end, url.clone())),
                }
            }
        }
        if run.style.strikethrough {
            match strikes.last_mut() {
                Some(range) if range.end == start => range.end = end,
                _ => strikes.push(start..end),
            }
        }
        if styled {
            spans.push(span);
        }
    }
    Flat {
        text,
        spans,
        links,
        strikes,
    }
}

pub fn selection_wash(theme: &Theme) -> Color {
    theme.accent.opacity(0.35)
}

fn text_element(
    runs: &[InlineRun],
    size: f32,
    line_height: f32,
    weight: f32,
    opts: &RenderOptions,
    theme: &Theme,
) -> El {
    flat_text_element(
        flatten(runs, theme, weight),
        size,
        line_height,
        weight,
        opts,
        theme,
    )
}

fn flat_text_element(
    flat: Flat,
    size: f32,
    line_height: f32,
    weight: f32,
    opts: &RenderOptions,
    theme: &Theme,
) -> El {
    let Flat {
        text,
        spans,
        links,
        strikes,
    } = flat;
    let mut e = rich(text, spans)
        .font(body(size, line_height, weight, theme))
        .color(theme.text)
        .selectable(true)
        .selection_color(selection_wash(theme));
    if !links.is_empty() {
        for (range, url) in links {
            e = e.link(Link::new(range, url.clone()).href(url));
        }
        e = e.on_link_handler(LinkHandler::any(|url, tx| {
            let _ = tx.open_url(url);
        }));
    }
    for range in strikes {
        e = e.strike(range.start, range.end, Some(theme.text_muted));
    }
    if let Some(fade) = opts.reveal {
        e = e.reveal(fade);
    }
    e
}

/// Header band + scrollable highlighted code body, without an outer card border.
pub fn render_code_content(
    language: Option<&str>,
    code: &str,
    top_ix: usize,
    ix: usize,
    opts: &RenderOptions,
    theme: &Theme,
    highlight: CodeHighlight,
) -> El {
    let mut spans = Vec::new();
    if let Some(highlight) = highlight {
        let mut offset = 0;
        for (line, line_spans) in code.split('\n').zip(&highlight.lines) {
            spans.extend(syntax_spans(line_spans, offset));
            offset += line.len() + 1;
        }
    }
    let mut body = rich(code, spans)
        .font(
            TextStyle::new(CODE_TEXT_SIZE, 400.0)
                .family(theme.font_mono)
                .lh(CODE_LINE_HEIGHT),
        )
        .nowrap()
        .color(theme.code_text)
        .h(code_lines(code) * CODE_LINE_HEIGHT)
        .selectable(true)
        .selection_color(selection_wash(theme));
    if let Some(fade) = opts.reveal {
        body = body.reveal(fade);
    }
    col()
        .w_full()
        .min_w(0.0)
        .child(code_header(language, code, top_ix, ix, opts, theme))
        .child(
            el().w_full()
                .min_w(0.0)
                .scroll_x()
                .child(el().px(CODE_PADDING_X).py(CODE_PADDING_Y).child(body)),
        )
}

/// One text element holds every line, so a drag
/// selects across them and copies them joined by newlines. Adapted from
/// Comet, MIT, (c) 2026 Wing.
fn render_code_block(
    language: Option<&str>,
    code: &str,
    top_ix: usize,
    ix: usize,
    opts: &RenderOptions,
    theme: &Theme,
    highlight: CodeHighlight,
) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .radius(radius::PANEL)
        .fill(card_bg())
        .border(1.0, theme.border)
        .border_layout()
        .clip_rounded(radius::PANEL)
        .child(render_code_content(
            language, code, top_ix, ix, opts, theme, highlight,
        ))
}

fn syntax_spans(line: &[HighlightSpan], offset: usize) -> impl Iterator<Item = Span> + '_ {
    line.iter()
        .map(move |s| Span::new(offset + s.range.start, offset + s.range.end).color(s.color))
}

fn code_header(
    language: Option<&str>,
    code: &str,
    top_ix: usize,
    ix: usize,
    opts: &RenderOptions,
    theme: &Theme,
) -> El {
    row()
        .h(CODE_HEADER_HEIGHT)
        .items_center()
        .justify_between()
        .px(CODE_PADDING_X)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
        .border_layout()
        .fill(ink(0.02))
        .child(
            text(language.unwrap_or_default().to_ascii_lowercase())
                .font(luma_ui_base::fonts::sans(11.0, 400.0).family(theme.font_sans))
                .color(theme.text_muted),
        )
        .child(copy_button(code, top_ix, ix, opts))
}

/// Adapted from Comet, MIT, (c) 2026 Wing.
fn copy_button(code: &str, top_ix: usize, ix: usize, opts: &RenderOptions) -> El {
    let id = format!("{}-copy{top_ix}-{ix}", opts.row_key);
    let icon = if copied(&id) {
        IconName::Check
    } else {
        IconName::Copy
    };
    let payload = code.to_string();
    icon_button(icon, Enabled::Yes)
        .map(|e| {
            e.key("copy").on_press_tx_any(move |tx: &mut Tx| {
                tx.copy(payload.clone());
                let until = tx.clock() + COPIED_FOR.as_secs_f64();
                COPIED.with_borrow_mut(|copied| *copied = Some((id.clone(), until)));
                tx.wake_after(COPIED_FOR);
            })
        })
        .el()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::InlineStyle;

    fn run(text: &str, style: InlineStyle) -> InlineRun {
        InlineRun {
            text: text.into(),
            style,
        }
    }

    #[test]
    fn flatten_merges_inline_code_and_links() {
        let theme = Theme::dark();
        let code = InlineStyle {
            code: true,
            ..Default::default()
        };
        let flat = flatten(
            &[
                run("use ", InlineStyle::default()),
                run("foo", code.clone()),
                run(" and ", InlineStyle::default()),
                run("bar", code),
            ],
            &theme,
            400.0,
        );
        assert_eq!(flat.text, "use foo and bar");
        let ranges: Vec<_> = flat.spans.iter().map(|s| s.start..s.end).collect();
        assert_eq!(ranges, vec![4..7, 12..15]);
        assert!(
            flat.spans
                .iter()
                .all(|s| s.mono && s.color == Some(theme.code_text))
        );
    }

    #[test]
    fn flatten_runs_maps_links_and_styles() {
        let theme = Theme::dark();
        let link = InlineStyle {
            link: Some("https://x.dev".into()),
            ..Default::default()
        };
        let flat = flatten(
            &[
                run("go ", InlineStyle::default()),
                run(
                    "bold",
                    InlineStyle {
                        bold: true,
                        ..link.clone()
                    },
                ),
                run(" tail", link),
                run(
                    " now",
                    InlineStyle {
                        bold: true,
                        ..Default::default()
                    },
                ),
            ],
            &theme,
            400.0,
        );
        assert_eq!(flat.text, "go bold tail now");
        assert_eq!(flat.links, vec![(3..12, "https://x.dev".to_string())]);
        assert!(flat.spans.iter().all(|s| s.color.is_none()));
        assert_eq!(flat.spans.last().unwrap().weight, Some(600.0));
    }

    #[test]
    fn a_header_stays_at_700_under_strong() {
        let theme = Theme::dark();
        let flat = flatten(
            &[run(
                "Strong",
                InlineStyle {
                    bold: true,
                    ..Default::default()
                },
            )],
            &theme,
            TABLE_HEADER_WEIGHT,
        );
        assert!(flat.spans.is_empty(), "strong adds nothing to a 700 base");
    }

    #[test]
    fn table_columns_floor_and_padding() {
        let geo = table_columns(&[10.0, 200.0]);
        assert_eq!(geo.naturals, vec![72.0, 224.0]);
        assert_eq!(geo.minimums, vec![72.0, 96.0]);
        assert_eq!(geo.min_table_width, 168.0);
    }

    #[test]
    fn table_columns_are_content_proportional_not_equal() {
        let geo = table_columns(&[300.0, 60.0, 60.0]);
        assert!(geo.naturals[0] > 3.0 * geo.naturals[1] * 0.9);
        assert_eq!(geo.naturals[1], geo.naturals[2]);
    }
}
