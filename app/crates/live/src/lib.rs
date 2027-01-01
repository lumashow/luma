//! The backend owns everything live (the follow session, the Perform set,
//! the control bank, the input hub), so this page only reads and asks. It
//! polls while its body is open: decks, values and the last input heard
//! change many times a second and are nobody's event.

mod add;
mod backend;
mod body;
mod deck_strip;
mod decks;
mod grid;
mod inspector;
mod light_strip;
mod pattern_sheet;
mod surface;
mod ticker;

use std::collections::HashMap;

use luma_core::keymap::Action;
use luma_core::workspace::{Mode, Target};
use luma_core::{Area, Event, Luma};
use luma_ui::text_input::TextInput;
use rune::{Cx, El, Tx, col, row, text};

use body::Perform;
pub use body::source_name;
use surface::View;

pub const AREA: Area = Area::new("live")
    .install(install)
    .on_action(on_action)
    .on_event(on_event)
    .on_frame(backend::on_frame);

pub struct Live {
    bodies: HashMap<Target, Perform>,
    live_page: Option<Target>,
    /// Leaves asked of the backend and not yet answered, and the page that
    /// came back meanwhile: it starts again once they are.
    leaving: u32,
    returning: Option<Target>,
    draft: Option<Draft>,
    spare: TextInput,
    /// Bumped to paint what moves between polls.
    frames: rune::LiveRev,
    frame_time: ticker::FrameTime,
}

pub struct Draft {
    pub target: Target,
    pub of: Named,
    pub field: TextInput,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Named {
    Page(String),
    Pattern(String),
    /// A fader, list or group cell's label, by cell id.
    Label(String),
    /// A controller's name, by its id.
    Controller(String),
}

fn install(s: &mut Luma) {
    s.insert_area(Live {
        bodies: HashMap::new(),
        live_page: None,
        leaving: 0,
        returning: None,
        draft: None,
        spare: TextInput::search(""),
        frames: rune::LiveRev::new(),
        frame_time: ticker::FrameTime::default(),
    });
    s.live.follow = Some(|s| front(s)?.follow.as_ref());
    s.agent.perform = Some(|s, target| Some(live(s).bodies.get(target)?.agent_context()));
}

fn live(s: &Luma) -> &Live {
    s.area::<Live>()
}

fn live_mut(s: &mut Luma) -> &mut Live {
    s.area_mut::<Live>()
}

pub(crate) fn body<'a>(s: &'a Luma, target: &Target) -> Option<&'a Perform> {
    live(s).bodies.get(target)
}

pub(crate) fn body_mut<'a>(s: &'a mut Luma, target: &Target) -> Option<&'a mut Perform> {
    live_mut(s).bodies.get_mut(target)
}

fn front(s: &Luma) -> Option<&Perform> {
    let slot = s.workspace.of_mode(Mode::Live)?;
    body(s, &slot.target)
}

fn shown(s: &Luma) -> Option<(&Target, &Perform)> {
    if s.workspace.mode() != Mode::Live {
        return None;
    }
    let target = s.workspace.active()?;
    Some((target, body(s, target)?))
}

fn on_event(s: &mut Luma, event: &Event, tx: &mut Tx) {
    match event {
        Event::Open {
            target: target @ Target::Perform { .. },
            ..
        } => backend::open(s, target.clone()),
        Event::Closed(target) => {
            if let Some(state) = live_mut(s).bodies.remove(target) {
                backend::close(s, &state);
            }
        }
        Event::FollowSource(source) => {
            if let Some((target, _)) = shown(s) {
                let target = target.clone();
                backend::follow_source(s, &target, source.clone());
            }
        }
        Event::EditLiveLayout => {
            s.workspace.set_mode(Mode::Live);
            if let Some(target @ Target::Perform { .. }) = s.workspace.active().cloned() {
                backend::edit_surface(s, &target, surface::Edit::View(View::Setup), tx);
            }
        }
        Event::PlayVirtual(track_id) => backend::play_virtual(s, track_id),
        Event::FixturesPicked(chosen) => {
            if let Some((target, _)) = shown(s) {
                let target = target.clone();
                pattern_sheet::fixtures_picked(s, &target, chosen, tx);
            }
        }
        Event::Quitting => {
            let targets: Vec<Target> = live(s).bodies.keys().cloned().collect();
            for target in &targets {
                pattern_sheet::flush(s, target, tx);
            }
            backend::flush_owed_colors(s);
        }
        // A download of `drafts` alone is a subagent's scratch copy.
        Event::ReplicaChanged(tables) if tables.iter().all(|table| table == "drafts") => {}
        Event::DocumentsChanged | Event::ReplicaChanged(_) => {
            for state in live_mut(s).bodies.values_mut() {
                state.stale = true;
            }
            reload_stale(s);
        }
        Event::VenueFocused(Some(_)) => reload_stale(s),
        Event::GpuLost => backend::gpu_lost(s),
        _ => {}
    }
}

/// A parked venue's bodies stay marked until it comes back.
fn reload_stale(s: &mut Luma) {
    let held: Vec<Target> = s
        .workspace
        .iter()
        .map(|slot| slot.target.clone())
        .filter(|target| body(s, target).is_some_and(|state| state.stale))
        .collect();
    for target in held {
        if let Some(state) = body_mut(s, &target) {
            state.stale = false;
        }
        backend::reload_set(s, &target);
    }
}

fn on_action(s: &mut Luma, action: Action, tx: &mut Tx) -> bool {
    match action {
        Action::DismissOverlay if s.shell.overlay.is_none() => {
            let Some((target, _)) = shown(s) else {
                return false;
            };
            let target = target.clone();
            pattern_sheet::dismiss_menu(s, &target) || pattern_sheet::close(s, &target, tx)
        }
        _ => false,
    }
}

pub fn view(s: &Luma, cx: &mut Cx<Luma>) -> El {
    let Some((target, state)) = shown(s) else {
        return col()
            .key(luma_core::keymap::context::PERFORM)
            .w_full()
            .h_full();
    };
    if state.pattern_sheet.is_some() {
        return col()
            .key(luma_core::keymap::context::CLIP_GRAPH)
            .w_full()
            .h_full()
            .child(pattern_sheet::page(s, state, target, cx));
    }
    let setup = state.surface.view == View::Setup;
    let main = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .px(CONTROLS_INSET)
        .pb(CONTROLS_INSET)
        .child(grid::surface(s, state, target, cx));
    let mut page = row().grow(1.0).min_h(0.0).child(main);
    if setup {
        page = page.child(inspector::panel(s, state, target));
    }
    col()
        .key(luma_core::keymap::context::PERFORM)
        .focusable(true)
        .w_full()
        .h_full()
        .child(page)
}

const CONTROLS_INSET: f32 = 14.;
/// The least the controls take while arranged: the inspector's height.
const SETUP_HEIGHT: f32 = 460.;

pub fn controls_height(s: &Luma) -> Option<f32> {
    let (_, state) = shown(s)?;
    if state.pattern_sheet.is_some() {
        return None;
    }
    let page = state.page()?;
    let rows = f32::from(page.rows.max(1));
    let grid = grid::TABS + rows * (grid::CELL + grid::GAP) - grid::GAP + CONTROLS_INSET;
    // Arranged, the inspector beside the grid needs its own room.
    Some(if state.surface.view == View::Setup {
        grid.max(SETUP_HEIGHT)
    } else {
        grid
    })
}

pub fn deck_panel(s: &Luma, cx: &mut Cx<Luma>) -> Option<El> {
    let (target, state) = shown(s)?;
    Some(decks::panel(s, state, target, cx))
}

fn reading() -> El {
    text("Reading the Perform set…")
        .font(luma_ui::fonts::sans(12., luma_ui::fonts::REGULAR))
        .color(luma_ui::ladder::foreground_alpha(0.45))
}
