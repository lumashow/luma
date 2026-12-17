//! Hovering is instant: a person sweeps the pointer down the list to look,
//! so a row they already passed must not load again. Each row's frames and
//! its first rendered image are kept while the dialog is open. Only one frame
//! request runs at a time; while nothing is wanted, the rows beside the
//! highlighted one load ahead. The previous image stays up while a new one
//! loads, and "Loading preview…" shows only when a load is slow enough to
//! notice.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use luma_arrange_doc::InsertChoice;
use luma_core::Luma;
use luma_core::keymap::context;
use luma_core::shell::AreaOverlay;
use luma_lib::models::composable_patterns::ComposablePreviewRequest;
use luma_lib::models::selection::Selection;
use luma_lib::models::universe::UniverseState;
use luma_lib::stage_render::{Continuity, Sequence};
use luma_ui::dialog::morph::{self, MorphSize};
use luma_ui::float::{self, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::{self, TextInput};
use luma_ui::{Borders as _, fonts, ladder, rpx};
use rune::{Cx, El, Key, KeyEvent, Pixels, ScrollSpec, SurfaceFit, Tx, col, el, row, text};

const SIZE: MorphSize = MorphSize::new(880., 540.);
const LIST_W: f32 = 360.;
const TITLE_H: f32 = 44.;
const NOTE_H: f32 = 34.;
/// The render is asked for this size, so it fills the box exactly.
const PREVIEW_W: f32 = SIZE.width - LIST_W - 1.;
const PREVIEW_H: f32 = SIZE.height - float::HEADER_HEIGHT - float::FOOTER_HEIGHT - TITLE_H - NOTE_H;
/// Each is the preview box in RGBA, under 1 MB at 1x and about 3.6 MB at 2x.
const IMAGE_CACHE: usize = 16;
const LOADING_HINT: Duration = Duration::from_millis(250);
/// Nearest first.
const AHEAD: [isize; 4] = [1, -1, 2, -2];
const FPS: f32 = 15.;
const SEARCH_KEY: &str = "insert-pattern-search";

/// What the preview is rendered for, and where an insert lands.
pub struct Request {
    pub venue_id: String,
    pub track_id: String,
    pub score_id: Option<String>,
    /// Track seconds.
    pub start: f64,
    pub end: f64,
}

pub trait PickerHost: Send + Sync + 'static {
    /// `None` closes the dialog: what it was opened for is gone.
    fn request(&self, s: &Luma) -> Option<Request>;
    fn choices(&self, s: &Luma, query: &str) -> Vec<InsertChoice>;
    /// The dialog has already closed.
    fn commit(&self, s: &mut Luma, choice: InsertChoice, tx: &mut Tx);
}

pub type PickerHostRef = Arc<dyn PickerHost>;

struct Slot {
    picker: Option<Picker>,
    /// What the search field reads once the event it is handling closed the
    /// dialog.
    spare: TextInput,
}

struct Picker {
    generation: u64,
    host: PickerHostRef,
    search: TextInput,
    query: String,
    rows: Vec<InsertChoice>,
    active: usize,
    sequence: Option<Arc<Sequence>>,
    shown: Option<String>,
    shown_at: Instant,
    /// One at a time.
    fetching: Option<String>,
    fetched: HashMap<String, Arc<Vec<UniverseState>>>,
    failed: HashMap<String, String>,
    frames: Arc<Vec<UniverseState>>,
    since: Instant,
    drawn: Option<usize>,
    drawing: bool,
    /// Its haze and motion history carry over, so a frame of another row has
    /// to be a cut.
    rendered: Option<String>,
    image: Option<Pixels>,
    /// Oldest first.
    firsts: VecDeque<(String, Pixels)>,
    error: Option<String>,
    scene_error: Option<String>,
}

impl Picker {
    fn show(&mut self, id: String) {
        self.frames = self.fetched.get(&id).cloned().unwrap_or_default();
        self.error = self.failed.get(&id).cloned();
        self.since = Instant::now();
        self.shown_at = self.since;
        self.drawn = None;
        if let Some((_, image)) = self.firsts.iter().find(|(first, _)| *first == id) {
            self.image = Some(image.clone());
            self.drawn = Some(0);
        }
        self.shown = Some(id);
    }

    fn remember_first(&mut self, id: String, image: Pixels) {
        self.firsts.retain(|(first, _)| *first != id);
        if self.firsts.len() >= IMAGE_CACHE {
            self.firsts.pop_front();
        }
        self.firsts.push_back((id, image));
    }

    fn slow(&self) -> bool {
        self.shown.is_some()
            && self.frames.is_empty()
            && self.error.is_none()
            && self.scene_error.is_none()
            && self.shown_at.elapsed() >= LOADING_HINT
    }
}

/// Call once from the host area's install: the dialog keeps its state in a
/// slot of its own.
pub fn install(s: &mut Luma) {
    s.insert_area(Slot {
        picker: None,
        spare: TextInput::search(""),
    });
}

fn slot(s: &mut Luma) -> Option<&mut Picker> {
    s.area_mut::<Slot>().picker.as_mut()
}

fn slot_ref(s: &Luma) -> Option<&Picker> {
    s.area::<Slot>().picker.as_ref()
}

fn current(s: &mut Luma, generation: u64) -> Option<&mut Picker> {
    slot(s).filter(|picker| picker.generation == generation)
}

pub fn is_open(s: &Luma) -> bool {
    slot_ref(s).is_some()
}

pub fn open(s: &mut Luma, host: PickerHostRef, tx: &mut Tx) {
    let Some(request) = host.request(s) else {
        return;
    };
    let generation = slot_ref(s).map_or(0, |picker| picker.generation) + 1;
    let rows = host.choices(s, "");
    let now = Instant::now();
    s.area_mut::<Slot>().picker = Some(Picker {
        generation,
        host,
        search: TextInput::search("Search patterns…"),
        query: String::new(),
        rows,
        active: 0,
        sequence: None,
        shown: None,
        shown_at: now,
        fetching: None,
        fetched: HashMap::new(),
        failed: HashMap::new(),
        frames: Arc::default(),
        since: now,
        drawn: None,
        drawing: false,
        rendered: None,
        image: None,
        firsts: VecDeque::new(),
        error: None,
        scene_error: None,
    });
    s.open_overlay(AreaOverlay {
        context: context::PATTERN_INSERT,
        view,
        dismiss: Some(close),
    });
    tx.focus(SEARCH_KEY, false);
    let size = luma_core::preview::pixels(rpx(PREVIEW_W), rpx(PREVIEW_H), tx.scale());
    let installing = luma_core::preview::install(s, &request.venue_id, size);
    s.spawn(installing, move |s, installed, _| {
        let Some(picker) = current(s, generation) else {
            return;
        };
        match installed {
            Ok(sequence) => picker.sequence = Some(sequence),
            Err(error) => {
                log::warn!("Could not light the pattern preview's room: {error}");
                picker.scene_error = Some(error);
            }
        }
    });
    tick(s, generation);
}

pub fn close(s: &mut Luma, _tx: &mut Tx) {
    shut(s);
}

fn shut(s: &mut Luma) {
    if s.area_mut::<Slot>().picker.take().is_some() {
        s.shell.overlay = None;
    }
}

fn commit(s: &mut Luma, index: usize, tx: &mut Tx) {
    let Some(picker) = slot(s) else {
        return;
    };
    let Some(choice) = picker.rows.get(index).copied() else {
        return;
    };
    let host = picker.host.clone();
    close(s, tx);
    host.commit(s, choice, tx);
}

/// The loop's clock: a frame every 1/15 s while the dialog is open.
fn tick(s: &mut Luma, generation: u64) {
    let Some(picker) = current(s, generation) else {
        return;
    };
    let host = picker.host.clone();
    let Some(request) = host.request(s) else {
        shut(s);
        return;
    };
    let Some(picker) = current(s, generation) else {
        return;
    };
    match picker.rows.get(picker.active).copied() {
        None => {
            picker.shown = None;
            picker.frames = Arc::default();
            picker.image = None;
            picker.error = None;
            picker.drawn = None;
        }
        Some(choice) => {
            let id = choice.id();
            if picker.shown.as_ref() != Some(&id) {
                picker.show(id);
            }
            if picker.fetching.is_none() {
                let active = picker.active;
                let wanted = std::iter::once(0)
                    .chain(AHEAD)
                    .filter_map(|offset| picker.rows.get(active.checked_add_signed(offset)?))
                    .find(|choice| {
                        let id = choice.id();
                        !picker.fetched.contains_key(&id) && !picker.failed.contains_key(&id)
                    })
                    .copied();
                if let Some(choice) = wanted {
                    fetch(s, generation, &request, choice);
                }
            }
            draw(s, generation);
        }
    }
    s.after(Duration::from_secs_f32(1. / FPS), move |s, _| {
        tick(s, generation);
    });
}

/// The answer is kept whether or not the row is still highlighted when it
/// arrives.
fn fetch(s: &mut Luma, generation: u64, request: &Request, choice: InsertChoice) {
    let id = choice.id();
    let start = request.start;
    // At most four seconds and sixty samples; the preview never drives DMX.
    let end = request.end.min(start + 4.);
    let count = (((end - start) * f64::from(FPS)).ceil() as usize).clamp(1, 60);
    let pending = s
        .library
        .preview_definition_frames(ComposablePreviewRequest {
            venue_id: request.venue_id.clone(),
            track_id: request.track_id.clone(),
            score_id: request.score_id.clone(),
            graph: choice.graph(),
            targets: vec![Selection::All],
            times: (0..count)
                .map(|i| start + i as f64 * (end - start) / count as f64)
                .collect(),
            clip_start: start,
            clip_end: request.end,
            seed: 0,
        });
    let Some(picker) = current(s, generation) else {
        return;
    };
    picker.fetching = Some(id.clone());
    s.spawn(pending, move |s, result, _| {
        let Some(picker) = current(s, generation) else {
            return;
        };
        picker.fetching = None;
        let shown = picker.shown.as_ref() == Some(&id);
        match result {
            Ok(preview) => {
                let frames = Arc::new(preview.frames);
                if shown {
                    picker.frames = Arc::clone(&frames);
                    picker.since = Instant::now();
                }
                picker.fetched.insert(id, frames);
            }
            Err(error) => {
                let error = error.to_string();
                log::warn!("Could not preview pattern {id}: {error}");
                if shown {
                    picker.error = Some(error.clone());
                }
                picker.failed.insert(id, error);
            }
        }
    });
}

/// One at a time, off the main thread.
fn draw(s: &mut Luma, generation: u64) {
    let tokio = s.library.tokio();
    let Some(picker) = current(s, generation) else {
        return;
    };
    if picker.frames.is_empty() || picker.drawing {
        return;
    }
    let (Some(sequence), Some(id)) = (picker.sequence.clone(), picker.shown.clone()) else {
        return;
    };
    let index = (picker.since.elapsed().as_secs_f32() * FPS) as usize % picker.frames.len();
    if picker.drawn == Some(index) {
        return;
    }
    let cut = index == 0 || picker.drawn.is_none() || picker.rendered.as_ref() != Some(&id);
    let frame = picker.frames[index].clone();
    picker.drawing = true;
    let drawing = async move {
        let (width, height) = sequence.size();
        let rgba = tokio
            .spawn_blocking(move || {
                sequence.frame(
                    Some(&frame),
                    index as f32 / FPS,
                    // The live budget, not the goldens': the preview shares
                    // the GPU with the window, and a 16-subframe cut froze it
                    // for about 300 ms on every new row.
                    if cut { luma_render::LIVE_SUBFRAMES } else { 1 },
                    if cut {
                        Continuity::Cut
                    } else {
                        Continuity::Next
                    },
                )
            })
            .await
            .map_err(|error| error.to_string())??;
        Ok::<_, String>(Pixels::from_rgba(width, height, rgba))
    };
    s.spawn(drawing, move |s, result, _| {
        let Some(picker) = current(s, generation) else {
            return;
        };
        picker.drawing = false;
        picker.rendered = Some(id.clone());
        match result {
            Ok(image) => {
                if index == 0 {
                    picker.remember_first(id.clone(), image.clone());
                }
                if picker.shown.as_ref() == Some(&id) {
                    picker.image = Some(image);
                    picker.drawn = Some(index);
                }
            }
            Err(error) => {
                log::warn!("Could not draw the preview of pattern {id}: {error}");
                // The next tick would fail the same way, so there is nothing
                // left to draw until another row is highlighted.
                if picker.shown.as_ref() == Some(&id) {
                    picker.frames = Arc::default();
                    picker.error = Some(error);
                }
            }
        }
    });
}

fn set_active(s: &mut Luma, index: usize, tx: &mut Tx) {
    let Some(picker) = slot(s) else {
        return;
    };
    if let Some(choice) = picker.rows.get(index) {
        picker.active = index;
        tx.scroll_into_view(row_key(choice));
    }
}

fn key(s: &mut Luma, event: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(picker) = slot(s) else {
        return false;
    };
    let (active, len) = (picker.active, picker.rows.len());
    match event.key {
        Key::Up => set_active(s, active.saturating_sub(1), tx),
        Key::Down if len > 0 => set_active(s, (active + 1).min(len - 1), tx),
        Key::Down => {}
        Key::Enter => commit(s, active, tx),
        _ => return false,
    }
    true
}

fn edited(s: &mut Luma, event: text_input::Event, _tx: &mut Tx) {
    if event != text_input::Event::Edited {
        return;
    }
    let Some(picker) = slot(s) else {
        return;
    };
    let query = picker.search.text().trim().to_owned();
    if query == picker.query {
        return;
    }
    let host = picker.host.clone();
    let rows = host.choices(s, &query);
    if let Some(picker) = slot(s) {
        picker.query = query;
        picker.rows = rows;
        picker.active = 0;
    }
}

fn row_key(choice: &InsertChoice) -> String {
    format!("insert-{}", choice.id())
}

fn view(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let Some(picker) = slot_ref(s) else {
        return el();
    };
    let body = col()
        .w_full()
        .h_full()
        .child(header())
        .child(
            row()
                .grow(1.)
                .min_h(0.)
                .child(list(picker))
                .child(preview(picker)),
        )
        .child(footer());
    morph::fixed_card("Insert pattern dialog", SIZE, body)
}

fn header() -> El {
    let title = "Insert pattern";
    float::header_band()
        .child(
            text(title)
                .font(fonts::sans(rpx(16.), fonts::REGULAR))
                .color(ladder::foreground())
                .agent_node(Role::Text, title),
        )
        .child(el().grow(1.).min_w(0.))
        .child(
            float::btn("Cancel", "close-pattern-picker")
                .focusable(true)
                .on_press_tx(close),
        )
}

fn list(picker: &Picker) -> El {
    let rows = if picker.rows.is_empty() {
        let message = "No matching presets";
        float::list().child(float::empty_row(message).agent_node(Role::Text, message))
    } else {
        float::list()
            .grow(1.)
            .min_h(0.)
            .key("insert-menu-list")
            .scroll(ScrollSpec::default())
            .children(
                picker
                    .rows
                    .iter()
                    .enumerate()
                    .map(|(index, choice)| choice_row(choice, index, index == picker.active)),
            )
    };
    let search = picker
        .search
        .view(|s: &mut Luma| {
            let slot = s.area_mut::<Slot>();
            match slot.picker.as_mut() {
                Some(picker) => &mut picker.search,
                None => &mut slot.spare,
            }
        })
        .key(SEARCH_KEY)
        .on_key(key)
        .on_event(edited)
        .build();
    col()
        .w(rpx(LIST_W))
        .h_full()
        .min_h(0.)
        .border_r(1., ladder::trim())
        .child(
            el().padding(rpx(10.))
                .child(search)
                .agent_node(Role::Input, "Search patterns…"),
        )
        .child(float::viewport().child(rows))
}

fn choice_row(choice: &InsertChoice, index: usize, active: bool) -> El {
    let name = choice.name();
    let origin = choice.origin();
    float::menu_row(RowState::of(false, active), row_key(choice))
        .h(rpx(36.))
        .w_full()
        .px(rpx(10.))
        .on_hover(move |s: &mut Luma| {
            if let Some(picker) = slot(s) {
                picker.active = index;
            }
        })
        .child(
            text(name)
                .grow(1.)
                .min_w(0.)
                .truncate()
                .font(fonts::sans(rpx(12.5), fonts::REGULAR))
                .color(ladder::foreground()),
        )
        .child(
            text(origin)
                .font(fonts::sans(rpx(11.), fonts::REGULAR))
                .color(ladder::muted_foreground()),
        )
        .on_press_tx(move |s: &mut Luma, tx: &mut Tx| commit(s, index, tx))
        .agent_node(Role::Row, name)
}

fn preview(picker: &Picker) -> El {
    let title = picker
        .rows
        .get(picker.active)
        .map_or("Preview", |choice| choice.name());
    let mut band = row()
        .h(rpx(TITLE_H))
        .px(rpx(12.))
        .items_center()
        .justify_between()
        .child(
            text(title)
                .font(fonts::sans(rpx(16.), fonts::REGULAR))
                .color(ladder::foreground())
                .agent_node(Role::Text, title),
        );
    if picker.slow() {
        let note = "Loading preview…";
        band = band.child(
            text(note)
                .font(fonts::sans(rpx(11.), fonts::REGULAR))
                .color(ladder::muted_foreground())
                .agent_node(Role::Text, note),
        );
    }
    let failed = picker.scene_error.is_some() || picker.error.is_some();
    let note = "Uses visualizer settings";
    col()
        .grow(1.)
        .min_w(0.)
        .h_full()
        .child(band)
        .child(
            el().grow(1.)
                .min_h(0.)
                .w_full()
                .child(image(picker.image.as_ref(), failed)),
        )
        .child(
            row().h(rpx(NOTE_H)).px(rpx(12.)).items_center().child(
                text(note)
                    .font(fonts::sans(rpx(11.), fonts::REGULAR))
                    .color(ladder::muted_foreground())
                    .agent_node(Role::Text, note),
            ),
        )
}

fn image(shown: Option<&Pixels>, failed: bool) -> El {
    match (shown, failed) {
        (_, true) => centered("No preview"),
        (Some(pixels), false) => el()
            .w_full()
            .h_full()
            .pixels_fit(pixels, SurfaceFit::Fill)
            .agent_node(Role::Card, "Pattern preview"),
        (None, false) => centered("Lighting the room…"),
    }
}

fn centered(message: &'static str) -> El {
    el().w_full()
        .h_full()
        .items_center()
        .justify_center()
        .px(rpx(24.))
        .child(
            text(message)
                .font(fonts::sans(rpx(12.), fonts::REGULAR))
                .color(ladder::foreground_alpha(0.45))
                .agent_node(Role::Text, message),
        )
}

fn footer() -> El {
    float::footer_band()
        .child(float::key_hint_pair(
            IconName::ArrowUp,
            IconName::ArrowDown,
            "Navigate",
        ))
        .child(float::key_hint(IconName::Return, "Insert"))
        .child(float::key_hint_text("esc", "Cancel"))
}
