use luma_core::Luma;
use luma_core::session::Stored;
use luma_core::workspace::{Mode, Target};
use luma_ui::glass;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::pane::{self, Seam};
use luma_ui::split::SplitFraction;
use std::time::Duration;

use rune::{Drag, El, Phase, Tx};

pub const AGENT_MIN: f32 = 300.0;
pub const CONTENT_MIN: f32 = 480.0;
pub const SEAM_WIDTH: f32 = 4.0;
const STAGE_FLOOR: f32 = 140.0;
const BODY_FLOOR: f32 = 200.0;
/// A score's stage keeps the shape of a wide shot: its height follows its
/// width, and the timeline under it takes the rest.
const SCORE_ASPECT: f32 = 2.0;
const SCORE_STAGE_FLOOR: f32 = 300.0;
const SCORE_BODY_FLOOR: f32 = 240.0;
const EFFECT_WIDTH_KEY: &str = "effect-controls-width";
const EFFECT_MIN: f32 = 240.;
const EFFECT_DEFAULT: f32 = 264.;
const EFFECT_STAGE_MIN: f32 = 216.;
const DECK_WIDTH_KEY: &str = "deck-panel-width";
const DECK_DEFAULT: f32 = 860.0;
const DECK_MIN: f32 = 480.0;
const DECK_MAX: f32 = 2400.0;
const DECK_STAGE_MIN: f32 = 320.0;

pub struct Panes {
    agent: SplitFraction,
    stage: SplitFraction,
    /// The width-to-height ratio the seam was dragged to.
    score_aspect: Option<f32>,
    live_stage: Option<f32>,
    deck: Stored<Option<f32>>,
    effects: Stored<Option<f32>>,
    /// Only the toggle slides the panel; every other change of its width
    /// lands at once.
    slide: Option<Slide>,
}

/// The agent panel on its way from `from` open to what the toggle asked
/// for, `at` open now. The shell moves it a frame at a time rather than
/// leaving it to a spring, so the page beside it is laid out at each width:
/// a spring moves the page's edge while its contents land at their last
/// place, and everything held to the right jumps out and drifts back.
#[derive(Clone, Copy)]
struct Slide {
    from: f32,
    at: f32,
    /// The clock at the slide's first frame.
    since: Option<f64>,
}

impl Default for Panes {
    fn default() -> Self {
        Self {
            agent: agent_split(),
            stage: SplitFraction::new(0.5, STAGE_FLOOR, BODY_FLOOR),
            score_aspect: None,
            live_stage: None,
            deck: Stored::new(DECK_WIDTH_KEY),
            effects: Stored::new(EFFECT_WIDTH_KEY),
            slide: None,
        }
    }
}

fn agent_split() -> SplitFraction {
    SplitFraction::new(0.25, AGENT_MIN, CONTENT_MIN)
}

fn panes(s: &Luma) -> &Panes {
    s.area::<Panes>()
}

fn panes_mut(s: &mut Luma) -> &mut Panes {
    s.area_mut::<Panes>()
}

pub fn load(s: &mut Luma) {
    for (key, pane) in [
        (DECK_WIDTH_KEY, Panel::Deck),
        (EFFECT_WIDTH_KEY, Panel::Effects),
    ] {
        let read = s.library.get_session_item(key);
        s.spawn(read, move |s, stored, _| match stored {
            Ok(stored) => *pane.storage()(s) = Stored::read(key, stored.as_deref()),
            Err(error) => log::warn!("could not read {key}: {error}"),
        });
    }
}

pub fn page_width(window_width: f32) -> f32 {
    window_width - 2.0 * glass::WINDOW_TRIM
}

pub fn agent_width(s: &Luma, window_width: f32) -> Option<f32> {
    agent_open_width(s, window_width).filter(|_| !s.shell.agent_hidden)
}

pub fn agent_open_width(s: &Luma, window_width: f32) -> Option<f32> {
    let room = page_width(window_width) - SEAM_WIDTH;
    let seats = crate::shell::page_has_agent(s) && room >= AGENT_MIN + CONTENT_MIN;
    seats.then(|| panes(s).agent.resolve(room).0)
}

/// After the toggle: slide from where the panel is drawn, which mid-slide
/// is part of the way.
pub fn slide_agent(s: &mut Luma) {
    if luma_core::runtime::Runtime::with(|runtime| runtime.reduced_motion) {
        return;
    }
    let shut = if s.shell.agent_hidden { 1.0 } else { 0.0 };
    let panes = panes_mut(s);
    let at = panes.slide.map_or(shut, |slide| slide.at);
    panes.slide = Some(Slide {
        from: at,
        at,
        since: None,
    });
}

/// How far open the agent panel is drawn, 0 to 1.
pub fn agent_openness(s: &Luma) -> f32 {
    match panes(s).slide {
        Some(slide) => slide.at,
        None if s.shell.agent_hidden => 0.0,
        None => 1.0,
    }
}

/// True while the panel slides: each frame of it lays the row out again.
pub fn frame(s: &mut Luma, clock: f64, tx: &mut Tx) -> bool {
    let lasts = luma_ui::motion::SWEEP_MS as f64 / 1000.0;
    let to = if s.shell.agent_hidden { 0.0 } else { 1.0 };
    let panes = panes_mut(s);
    let Some(slide) = &mut panes.slide else {
        return false;
    };
    let x = ((clock - *slide.since.get_or_insert(clock)) / lasts) as f32;
    slide.at = slide.from + (to - slide.from) * pane::surface_openness(x);
    if x >= 1.0 {
        panes.slide = None;
    } else {
        tx.wake_after(Duration::ZERO);
    }
    true
}

pub fn agent_grip(width: f32, page: f32) -> El {
    pane::resize_handle(
        "agent-seam",
        Seam::Vertical,
        width + SEAM_WIDTH / 2.0,
        glass::glass_hover(),
        move |s: &mut Luma, drag: &Drag, _: &mut Tx| {
            let Some(at) = follow(drag, width + SEAM_WIDTH / 2.0, drag.x, drag.start_x) else {
                return;
            };
            panes_mut(s)
                .agent
                .drag_to(at - SEAM_WIDTH / 2.0, page - SEAM_WIDTH);
        },
        |s: &mut Luma, _: &mut Tx| panes_mut(s).agent.reset(),
    )
    // The closed role vocabulary's nearest thing to a grip whose position
    // along an axis is the value.
    .agent_node(Role::Slider, "Agent width")
}

/// The grip is drawn on the seam, so the pointer's way from where it took
/// hold of the grip (`start`) is how far the seam moves.
/// The handler is the one from the last build, so `at` is the seam as drawn.
fn follow(drag: &Drag, at: f32, now: f32, start: f32) -> Option<f32> {
    (drag.phase != Phase::Down).then(|| at + now - start)
}

pub fn content_height(window_height: f32) -> f32 {
    window_height
        - crate::chrome::HEIGHT
        - crate::status_bar::HEIGHT
        - SEAM_WIDTH
        - pane::HANDLE_WIDTH
}

pub fn stage_height(s: &Luma, live_controls: Option<f32>, stage_width: f32, available: f32) -> f32 {
    let panes = panes(s);
    match live_controls {
        Some(controls) => live_stage_height(panes.live_stage, controls, available),
        None if scoring(s) => score_stage_height(
            panes.score_aspect.unwrap_or(SCORE_ASPECT),
            stage_width,
            available,
        ),
        None => panes.stage.resolve(available).0,
    }
}

fn score_stage_height(aspect: f32, stage_width: f32, available: f32) -> f32 {
    clamp_score_stage(stage_width / aspect, available)
}

fn clamp_score_stage(height: f32, available: f32) -> f32 {
    height.clamp(
        SCORE_STAGE_FLOOR,
        (available - SCORE_BODY_FLOOR).max(SCORE_STAGE_FLOOR),
    )
}

fn scoring(s: &Luma) -> bool {
    s.workspace.mode() == Mode::Arrange
        && matches!(s.workspace.active(), Some(Target::Score { .. }))
}

fn live_stage_height(dragged: Option<f32>, controls: f32, available: f32) -> f32 {
    let rest = available + pane::HANDLE_WIDTH - controls;
    dragged
        .unwrap_or(rest)
        .clamp(STAGE_FLOOR, (available - BODY_FLOOR).max(STAGE_FLOOR))
}

pub fn stage_grip(height: f32, stage_width: f32, live: bool, available: f32) -> El {
    pane::resize_handle(
        "visualizer-seam",
        Seam::Horizontal,
        height + SEAM_WIDTH / 2.0,
        glass::glass_hover(),
        move |s: &mut Luma, drag: &Drag, _: &mut Tx| {
            let Some(at) = follow(drag, height + SEAM_WIDTH / 2.0, drag.y, drag.start_y) else {
                return;
            };
            let offset = at - SEAM_WIDTH / 2.0;
            if live {
                panes_mut(s).live_stage = Some(offset);
            } else if scoring(s) {
                // Kept as a shape, so the stage holds it as the window or
                // a panel beside it resizes.
                let height = clamp_score_stage(offset, available);
                panes_mut(s).score_aspect = Some(stage_width / height);
            } else {
                panes_mut(s).stage.drag_to(offset, available);
            }
        },
        |s: &mut Luma, _: &mut Tx| {
            let panes = panes_mut(s);
            panes.live_stage = None;
            panes.stage.reset();
            panes.score_aspect = None;
        },
    )
    .agent_node(Role::Slider, "Stage height")
}

#[derive(Clone, Copy)]
pub enum Panel {
    Deck,
    Effects,
}

impl Panel {
    fn storage(self) -> fn(&mut Luma) -> &mut Stored<Option<f32>> {
        match self {
            Self::Deck => |s| &mut panes_mut(s).deck,
            Self::Effects => |s| &mut panes_mut(s).effects,
        }
    }

    fn bounds(self, room: f32) -> [f32; 2] {
        match self {
            Self::Deck => [
                DECK_MIN,
                (room - SEAM_WIDTH - DECK_STAGE_MIN).clamp(DECK_MIN, DECK_MAX),
            ],
            Self::Effects => [
                EFFECT_MIN,
                (room - SEAM_WIDTH - EFFECT_STAGE_MIN).max(EFFECT_MIN),
            ],
        }
    }

    pub fn resolve(self, s: &Luma, room: f32) -> f32 {
        let wanted = match self {
            Self::Deck => panes(s).deck.value().unwrap_or(DECK_DEFAULT),
            Self::Effects => panes(s).effects.value().unwrap_or(EFFECT_DEFAULT),
        };
        let [min, max] = self.bounds(room);
        wanted.clamp(min, max)
    }

    pub fn grip(self, width: f32, room: f32) -> El {
        let (key, label, at) = match self {
            Self::Deck => ("deck-seam", "Deck panel width", width + SEAM_WIDTH / 2.),
            Self::Effects => (
                "effect-controls-seam",
                "Inspector width",
                room - width - SEAM_WIDTH / 2.,
            ),
        };
        pane::resize_handle(
            key,
            Seam::Vertical,
            at,
            glass::glass_hover(),
            move |s: &mut Luma, drag: &Drag, _: &mut Tx| {
                let Some(at) = follow(drag, at, drag.x, drag.start_x) else {
                    return;
                };
                let from_edge = match self {
                    Self::Deck => at,
                    Self::Effects => room - at,
                };
                let [min, max] = self.bounds(room);
                let width = (from_edge - SEAM_WIDTH / 2.).round().clamp(min, max);
                s.store_session(self.storage(), Some(width));
            },
            move |s: &mut Luma, _: &mut Tx| s.store_session(self.storage(), None),
        )
        .agent_node(Role::Slider, label)
    }
}

pub fn effects_fit(room: f32) -> bool {
    room >= EFFECT_MIN + SEAM_WIDTH + EFFECT_STAGE_MIN
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resizing_controls_keeps_the_visualizer_visible() {
        for room in [CONTENT_MIN, 800., 1200.] {
            assert!(effects_fit(room));
            let [min, max] = Panel::Effects.bounds(room);
            assert!(min <= max);
            assert!(room - max - SEAM_WIDTH >= EFFECT_STAGE_MIN);
        }
        assert!(!effects_fit(EFFECT_MIN + SEAM_WIDTH));
    }

    #[test]
    fn a_score_stage_keeps_its_shape_and_leaves_the_timeline_room() {
        let available = 1000.;
        let narrow = score_stage_height(SCORE_ASPECT, 800., available);
        let wide = score_stage_height(SCORE_ASPECT, 1100., available);
        assert!(wide > narrow);
        assert!((800. / narrow - 1100. / wide).abs() < 0.001);
        for width in [200., 800., 4000.] {
            let height = score_stage_height(SCORE_ASPECT, width, available);
            assert!(height >= SCORE_STAGE_FLOOR);
            assert!(available - height >= SCORE_BODY_FLOOR);
        }
    }

    #[test]
    fn the_split_keeps_both_floors() {
        let split = agent_split();
        for room in [AGENT_MIN + CONTENT_MIN + 1.0, 1280.0, 1920.0, 3200.0] {
            let (agent, content) = split.resolve(room);
            assert!(agent >= AGENT_MIN - 0.001, "agent {agent} at {room}");
            assert!(
                content >= CONTENT_MIN - 0.001,
                "content {content} at {room}"
            );
        }
    }
}
