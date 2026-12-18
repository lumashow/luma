//! What a `python` call stores is a typed cell result ([`PythonToolOutput`],
//! the very struct the agent persisted), and a reader wants the code
//! highlighted, the streams told apart and the figures as pictures, not a
//! `figures  [{"width":1100,"path":"agent-figures/…` row.

use std::collections::HashMap;
use std::mem::Discriminant;
use std::rc::Rc;

use luma_core::Luma;
use luma_lib::agent::{ToolPart, ToolState};
use luma_lib::models::agent_execution::{PythonStoredFigure, PythonToolOutput};
use luma_md::render::{RenderOptions, render_code_content};
use luma_md::{Highlighter as _, Syntax};
use rune::{Color, El, Pixels, SurfaceFit, el, text};

use crate::PanelKey;
use crate::chip::{card_frame, first_lines, section};
use crate::theme::{self, Theme};
use crate::transcript::RowCtx;

/// A figure's box is declared from the figure's own aspect against
/// [`FIGURE_WIDTH`], never from the decoded picture, so the card does not
/// resize under a reader when the picture lands.
const FIGURE_HEIGHT_MAX: f32 = 240.0;
const FIGURE_HEIGHT_MIN: f32 = 48.0;

/// [`SurfaceFit::Fit`] absorbs whatever the panel's actual width turns out to
/// be.
const FIGURE_WIDTH: f32 = theme::MAX_CONTENT_WIDTH - 2.0 * theme::SPACE_MD;

/// Longer than [`theme::CHIP_DETAIL_MAX_LINES`], which bounds a JSON dump
/// nobody reads past the first rows: this is what the cell actually printed,
/// the thing the chip was opened for.
const STREAM_MAX_LINES: usize = 24;

/// Deserializing a call's stored output is not something a row rebuild should
/// redo, so a call is read once and re-read only when it moves.
#[derive(Default)]
pub struct Cells {
    read: HashMap<String, Rc<Cell>>,
    /// By figure path.
    pictures: HashMap<String, Picture>,
    /// Whether this device has an attached file, by its address. Absent until
    /// the first look is answered.
    files: HashMap<String, Option<bool>>,
}

enum Picture {
    Loading,
    Ready(Pixels),
    /// Kept for the panel's life: a figure that failed once is not fetched
    /// again on every rebuild.
    Failed,
}

impl Cells {
    /// Look again for what was not on this device: attaching a file here puts
    /// it back under every message that names it.
    pub(crate) fn look_again(&mut self) {
        self.pictures
            .retain(|_, picture| !matches!(picture, Picture::Failed));
        self.files.retain(|_, here| *here != Some(false));
    }

    pub fn read(&mut self, tool: &ToolPart) -> Option<Rc<Cell>> {
        let stamp = Stamp::of(tool);
        if let Some(hit) = self
            .read
            .get(&tool.call_id)
            .filter(|hit| hit.stamp == stamp)
        {
            return Some(Rc::clone(hit));
        }
        let cell = Rc::new(Cell::read(tool, stamp)?);
        self.read.insert(tool.call_id.clone(), Rc::clone(&cell));
        Some(cell)
    }
}

/// A tool part only ever grows its input and then settles with an output, so
/// the state it is in plus how much code has arrived names its content exactly.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    state: Discriminant<ToolState>,
    code_len: usize,
}

impl Stamp {
    fn of(tool: &ToolPart) -> Self {
        Self {
            state: std::mem::discriminant(&tool.state),
            code_len: tool
                .input
                .as_ref()
                .and_then(|input| input.get("code")?.as_str())
                .map_or(0, str::len),
        }
    }
}

/// `code` is there from the moment the call streams; everything else arrives
/// with the result, so a running cell is its code alone.
pub struct Cell {
    stamp: Stamp,
    call_id: String,
    code: String,
    streams: Vec<Stream>,
    figures: Vec<Figure>,
    status: Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Running,
    Ok,
    /// The kernel is fine; the traceback is in the card.
    Raised,
    /// Interrupted, or the worker failed under it.
    Stopped,
}

impl Cell {
    fn read(tool: &ToolPart, stamp: Stamp) -> Option<Self> {
        if tool.tool_name() != "python" {
            return None;
        }
        let code = tool.input.as_ref()?.get("code")?.as_str()?;
        // A stored shape this build cannot read is *not* half-rendered: `None`
        // sends the row back to the JSON it was actually stored as, which is
        // the only honest thing to show for it.
        let output: Option<PythonToolOutput> = match tool.output.as_ref() {
            Some(stored) => Some(serde_json::from_value(stored.clone()).ok()?),
            None => None,
        };

        let mut streams = Vec::new();
        if let Some(error) = &tool.error_text {
            streams.push(Stream::grave("Error", error));
        }
        if let Some(output) = &output {
            if !output.stdout.trim().is_empty() {
                streams.push(Stream::plain("Stdout", &output.stdout));
            }
            if !output.stderr.trim().is_empty() {
                streams.push(Stream::grave("Stderr", &output.stderr));
            }
            if let Some(traceback) = &output.traceback {
                streams.push(Stream::tail("Traceback", traceback));
            }
            if let Some(repr) = &output.repr {
                streams.push(Stream::plain("Value", repr));
            }
            for notice in &output.notices {
                streams.push(Stream::note("Note", notice));
            }
        }

        let status = if tool.error_text.is_some() {
            Status::Stopped
        } else {
            match output.as_ref().map(|output| output.status.as_str()) {
                None => Status::Running,
                Some("ok") => Status::Ok,
                Some("error") => Status::Raised,
                Some(_) => Status::Stopped,
            }
        };
        let figures = output
            .as_ref()
            .map(|output| output.figures.iter().map(Figure::read).collect())
            .unwrap_or_default();

        Some(Self {
            stamp,
            call_id: tool.call_id.clone(),
            code: code.trim_end().to_string(),
            streams,
            figures,
            status,
        })
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.status
    }

    pub fn card(&self, ctx: &RowCtx) -> El {
        let theme = ctx.theme;
        let key = format!("{}/cell-{}", ctx.key.scope(), self.call_id);
        let syntax = Syntax::new(theme);
        let highlight = syntax.highlight(Some("python"), &self.code);
        let opts = RenderOptions::settled(key.clone());
        let mut card = card_frame(theme).child(render_code_content(
            Some("python"),
            &self.code,
            0,
            0,
            &opts,
            theme,
            highlight.as_deref(),
        ));
        for stream in &self.streams {
            card = card.child(crate::chip::card_divider(theme)).child(section(
                stream.heading,
                stream.lines.clone(),
                stream.tone.color(theme),
                Some(format!("{key}-{}", stream.heading)),
                theme,
            ));
        }
        for figure in &self.figures {
            card = card
                .child(crate::chip::card_divider(theme))
                .child(el().w_full().px(12.0).py(10.0).child(figure.element(ctx)));
        }
        card
    }
}

struct Stream {
    heading: &'static str,
    lines: Vec<String>,
    tone: Tone,
}

#[derive(Clone, Copy)]
enum Tone {
    Plain,
    Grave,
    /// What the kernel wants the reader to know: a restart, a dropped figure.
    Note,
}

impl Tone {
    fn color(self, theme: &Theme) -> Color {
        match self {
            Tone::Plain => theme.text.alpha(theme.text.a * 0.88),
            Tone::Grave => theme.danger,
            Tone::Note => theme.warning,
        }
    }
}

impl Stream {
    fn plain(heading: &'static str, text: &str) -> Self {
        Self {
            heading,
            lines: first_lines(split(text), STREAM_MAX_LINES),
            tone: Tone::Plain,
        }
    }

    fn grave(heading: &'static str, text: &str) -> Self {
        Self {
            tone: Tone::Grave,
            ..Self::plain(heading, text)
        }
    }

    fn note(heading: &'static str, text: &str) -> Self {
        Self {
            tone: Tone::Note,
            ..Self::plain(heading, text)
        }
    }

    /// Clipped from the *head*, keeping the tail: a traceback's raising frame
    /// and its error line live at the bottom, so head-first clipping drops
    /// exactly the two lines anybody opened it for.
    fn tail(heading: &'static str, text: &str) -> Self {
        let lines = split(text);
        let dropped = lines.len().saturating_sub(STREAM_MAX_LINES);
        let mut kept: Vec<String> = lines.into_iter().skip(dropped).collect();
        if dropped > 0 {
            kept.insert(0, "…".into());
        }
        Self {
            heading,
            lines: kept,
            tone: Tone::Grave,
        }
    }
}

fn split(text: &str) -> Vec<String> {
    text.trim_end()
        .lines()
        .map(|line| line.trim_end().to_string())
        .collect()
}

struct Figure {
    width: u32,
    height: u32,
    path: String,
}

impl Figure {
    fn read(stored: &PythonStoredFigure) -> Self {
        Self {
            width: stored.width,
            height: stored.height,
            path: stored.path.clone(),
        }
    }

    fn height(&self) -> f32 {
        if self.width == 0 {
            return FIGURE_HEIGHT_MIN;
        }
        (FIGURE_WIDTH * self.height as f32 / self.width as f32)
            .clamp(FIGURE_HEIGHT_MIN, FIGURE_HEIGHT_MAX)
    }

    fn element(&self, ctx: &RowCtx) -> El {
        let frame = el()
            .w_full()
            .h(self.height())
            .center()
            .clip_rounded(luma_ui::radius::ROW);
        match self.picture(ctx) {
            Some(pixels) => {
                frame.child(el().w_full().h_full().pixels_fit(&pixels, SurfaceFit::Fit))
            }
            None => frame.fill(theme::wash(0.04)).child(
                text(format!("figure {}×{}", self.width, self.height))
                    .font(luma_ui::fonts::sans(11.0, luma_ui::fonts::REGULAR))
                    .color(ctx.theme.text_faint),
            ),
        }
    }

    fn picture(&self, ctx: &RowCtx) -> Option<Pixels> {
        picture(ctx.s, ctx.key, ctx.cells, ctx.agent, &self.path)
    }
}

/// Whether this device has the file behind `attachment`. The first ask starts
/// the look, and answers yes until it lands.
pub(crate) fn has_file(
    s: &Luma,
    panel: &PanelKey,
    cells: &std::cell::RefCell<Cells>,
    agent: &crate::Agent,
    attachment: &luma_lib::agent::Attachment,
) -> bool {
    let Some(address) = attachment.address() else {
        return true;
    };
    if let Some(here) = cells.borrow().files.get(&address) {
        return here.unwrap_or(true);
    }
    cells.borrow_mut().files.insert(address.clone(), None);
    let panel = panel.clone();
    s.spawn(agent.has_attached(attachment.clone()), move |s, here, _| {
        if let Some(p) = crate::panel(s, &panel) {
            p.cells.borrow_mut().files.insert(address, Some(here));
            p.bump();
        }
    });
    true
}

/// The figure at `path` (a Python figure, or an image a person attached) once
/// it is read; the first ask starts the read. The answer bumps the panel's
/// `ui_version`, which is what rebuilds the memoized row.
pub(crate) fn picture(
    s: &Luma,
    panel: &PanelKey,
    cells: &std::cell::RefCell<Cells>,
    agent: &crate::Agent,
    path: &str,
) -> Option<Pixels> {
    let mut held = cells.borrow_mut();
    match held.pictures.get(path) {
        Some(Picture::Ready(pixels)) => return Some(pixels.clone()),
        Some(Picture::Loading | Picture::Failed) => return None,
        None => {}
    }
    held.pictures.insert(path.to_owned(), Picture::Loading);
    drop(held);
    let fetch = agent.figure(path.to_owned());
    let decoded = async move {
        let bytes = fetch.await?;
        rune::image::png_rgba_bytes(&bytes).ok_or_else(|| "not a readable PNG".to_string())
    };
    let (panel, path) = (panel.clone(), path.to_owned());
    s.spawn(decoded, move |s, result, _| {
        let Some(p) = crate::panel(s, &panel) else {
            return;
        };
        let picture = match result {
            Ok((width, height, rgba)) => Picture::Ready(Pixels::from_rgba(width, height, rgba)),
            Err(error) => {
                log::warn!("figure {path} was not loaded: {error}");
                Picture::Failed
            }
        };
        p.cells.borrow_mut().pictures.insert(path, picture);
        p.bump();
    });
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn part(name: &str, input: serde_json::Value, output: Option<serde_json::Value>) -> ToolPart {
        ToolPart {
            name: Some(name.to_string()),
            dynamic: false,
            call_id: "call-1".into(),
            state: if output.is_some() {
                ToolState::OutputAvailable
            } else {
                ToolState::InputAvailable
            },
            input: Some(input),
            output,
            error_text: None,
        }
    }

    /// A stored output with everything at rest, so a test names only the field
    /// it is about.
    fn stored(extra: serde_json::Value) -> serde_json::Value {
        let mut base = json!({
            "status": "ok",
            "stdout": "",
            "stderr": "",
            "repr": null,
            "traceback": null,
            "notices": [],
            "figures": [],
            "durationMs": 12,
        });
        let (serde_json::Value::Object(fields), serde_json::Value::Object(extra)) =
            (&mut base, extra)
        else {
            panic!("both are objects");
        };
        fields.extend(extra);
        base
    }

    fn cell(output: serde_json::Value) -> Rc<Cell> {
        Cells::default()
            .read(&part("python", json!({ "code": "1" }), Some(output)))
            .expect("a readable python call")
    }

    #[test]
    fn only_a_python_call_reads_as_a_cell() {
        let mut cells = Cells::default();
        assert!(
            cells
                .read(&part("skill", json!({ "name": "beatgrid" }), None))
                .is_none()
        );
        assert!(
            cells
                .read(&part("python", json!({ "code": "1" }), None))
                .is_some()
        );
    }

    #[test]
    fn an_unreadable_output_is_not_a_cell() {
        let tool = part("python", json!({ "code": "1" }), Some(json!({ "who": 1 })));
        assert!(Cells::default().read(&tool).is_none());
    }

    #[test]
    fn a_running_cell_is_its_code() {
        let cell = Cells::default()
            .read(&part("python", json!({ "code": "a\nb" }), None))
            .unwrap();
        assert_eq!(cell.status(), Status::Running);
        assert!(cell.streams.is_empty());
    }

    #[test]
    fn the_status_reads_every_ending() {
        assert_eq!(cell(stored(json!({}))).status(), Status::Ok);
        assert_eq!(
            cell(stored(json!({ "status": "error" }))).status(),
            Status::Raised
        );
        assert_eq!(
            cell(stored(json!({ "status": "interrupted" }))).status(),
            Status::Stopped
        );
        assert_eq!(
            cell(stored(json!({ "status": "failed" }))).status(),
            Status::Stopped
        );

        let mut tool = part("python", json!({ "code": "1" }), None);
        tool.state = ToolState::OutputError;
        tool.error_text = Some("workspace unavailable".into());
        let cell = Cells::default().read(&tool).unwrap();
        assert_eq!(cell.status(), Status::Stopped);
        assert_eq!(cell.streams[0].heading, "Error");
    }

    /// A card of `stderr` / `repr null` / `traceback null` rows is the
    /// complaint this view exists to answer.
    #[test]
    fn empty_sections_are_omitted() {
        let cell = cell(stored(json!({ "stdout": "hi\n" })));
        let headings: Vec<_> = cell.streams.iter().map(|s| s.heading).collect();
        assert_eq!(headings, vec!["Stdout"]);
        assert_eq!(cell.streams[0].lines, vec!["hi".to_string()]);
    }

    #[test]
    fn a_long_traceback_keeps_its_last_line() {
        let body = (0..STREAM_MAX_LINES * 2)
            .map(|ix| format!("frame {ix}"))
            .collect::<Vec<_>>()
            .join("\n");
        let cell = cell(stored(
            json!({ "traceback": format!("{body}\nValueError: no") }),
        ));
        let lines = &cell.streams[0].lines;
        assert_eq!(lines.len(), STREAM_MAX_LINES + 1);
        assert_eq!(lines[0], "…");
        assert_eq!(lines.last().unwrap(), "ValueError: no");
    }

    #[test]
    fn a_stream_stays_bounded() {
        let huge = cell(stored(json!({ "stdout": "x\n".repeat(10_000) })));
        assert_eq!(huge.streams[0].lines.len(), STREAM_MAX_LINES + 1);
    }

    #[test]
    fn a_figure_box_follows_its_aspect_within_bounds() {
        let boxed = |width: u32, height: u32| {
            Figure {
                width,
                height,
                path: "agent-figures/u/a.png".into(),
            }
            .height()
        };
        assert!((boxed(1200, 280) - FIGURE_WIDTH * 280.0 / 1200.0).abs() < 0.01);
        assert_eq!(boxed(960, 540), FIGURE_HEIGHT_MAX);
        assert_eq!(boxed(4000, 10), FIGURE_HEIGHT_MIN);
    }

    #[test]
    fn a_settled_call_is_read_once() {
        let tool = part(
            "python",
            json!({ "code": "1" }),
            Some(stored(json!({
                "figures": [{ "width": 1, "height": 1, "path": "agent-figures/u/a.png" }],
            }))),
        );
        let mut cells = Cells::default();
        let first = cells.read(&tool).unwrap();
        let second = cells.read(&tool).unwrap();
        assert_eq!(first.figures[0].path, "agent-figures/u/a.png");
        assert!(
            Rc::ptr_eq(&first, &second),
            "a second render must reuse the reading, not redo it"
        );

        let mut grown = tool.clone();
        grown.input = Some(json!({ "code": "1 + 1" }));
        assert!(!Rc::ptr_eq(&first, &cells.read(&grown).unwrap()));
    }
}
