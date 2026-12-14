//! Comet puts this under the row the turn is writing into, so the indicator
//! sits exactly where the reply will land and scrolls with it. There is
//! therefore **one** working affordance in the panel.
//!
//! The spinner is comet's gradient matrix. The pulse runs on the renderer's
//! clock; the timer beside it is redrawn once a second by the chat's tick.

use std::time::Instant;

use luma_ui::motion;
use luma_ui::node::{AgentNode as _, Role as NodeRole};
use rune::{El, col, el, row, text};

use crate::theme::{self, Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Working {
    Sending,
    Thinking,
}

#[derive(Clone, Copy, Debug)]
pub struct Trailer {
    pub state: Working,
    pub since: Instant,
    /// Which word the rotation starts on, so two threads working at once do
    /// not chant in unison.
    pub seed: u64,
}

/// Twenty words is enough that a long turn does not visibly loop, and the point
/// of them is to say "still working, not stuck" without claiming to know what
/// the model is doing.
pub const FLAVOUR_WORDS: [&str; 20] = [
    "Thinking",
    "Pondering",
    "Scheming",
    "Brewing",
    "Weaving",
    "Tinkering",
    "Musing",
    "Composing",
    "Sifting",
    "Untangling",
    "Distilling",
    "Sketching",
    "Plotting",
    "Riffing",
    "Combobulating",
    "Percolating",
    "Marinating",
    "Noodling",
    "Puzzling",
    "Conjuring",
];

pub const FLAVOUR_ROTATE_SECS: u64 = 7;

#[must_use]
pub fn flavour_word(seed: u64, elapsed_secs: u64) -> &'static str {
    let step = elapsed_secs / FLAVOUR_ROTATE_SECS;
    let count = FLAVOUR_WORDS.len() as u64;
    FLAVOUR_WORDS[(seed.wrapping_add(step) % count) as usize]
}

/// FNV-1a, because the only property wanted is that two thread ids rarely
/// start on the same word.
#[must_use]
pub fn flavour_seed(thread_id: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in thread_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[must_use]
pub fn elapsed(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

/// Square, so the wave has a diagonal to travel.
const MATRIX_SIDE: usize = 3;

/// The one place the chat paints a hue: the indicator's whole job is to be the
/// thing that moves and is not the surface.
const ROW_TINTS: [u32; MATRIX_SIDE] = [0x00B6_D3EF, 0x00ED_B185, 0x00F8_88A0];

const CELL: f32 = 2.5;

pub fn spinner() -> El {
    let center = (MATRIX_SIDE as f32 - 1.0) / 2.0;
    let max = MATRIX_SIDE as f32 - 1.0 + center;
    let mut grid = col().gap(CELL / 2.0);
    for line in 0..MATRIX_SIDE {
        let tint = luma_ui::color::rgb(ROW_TINTS[line]);
        let mut cells = row().gap(CELL / 2.0);
        for column in 0..MATRIX_SIDE {
            let distance = MATRIX_SIDE as f32 - 1.0 - line as f32 + (column as f32 - center).abs();
            let phase = distance / (max + 1.0);
            cells = cells.child(el().size(CELL, CELL).radius(CELL / 2.0).fill(tint).cycle(
                motion::gspin(motion::GRADIENT_SPIN, -phase, motion::GSPIN_DIM),
            ));
        }
        grid = grid.child(cells);
    }
    grid
}

/// The name the automation tree reports is the *state*, never the flavour
/// word: a driver waiting for a turn to finish has to name the condition, and a
/// name that rotated every seven seconds would make that impossible to write.
impl Working {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Working::Sending => "Sending",
            Working::Thinking => "Working",
        }
    }
}

/// The same gap a tool group and a text block keep, so the indicator reads as
/// its own block.
const TRAILER_GAP: f32 = theme::GAP_TOOL;

/// A prose line, so its middle sits where the next line of the reply will.
const TRAILER_LINE: f32 = luma_md::render::MD_LINE_HEIGHT;

/// Declared, so its words and timer rewriting within it never change the
/// row's height.
const TRAILER_HEIGHT: f32 = TRAILER_GAP + TRAILER_LINE;

pub fn trailer(trailer: &Trailer, id: &str, theme: &Theme) -> El {
    let secs = trailer.since.elapsed().as_secs();
    let (word, timer) = match trailer.state {
        Working::Sending => ("Sending".to_string(), None),
        Working::Thinking => (
            format!("{}…", flavour_word(trailer.seed, secs)),
            Some(elapsed(secs)),
        ),
    };
    let style = luma_ui::fonts::sans(12.0, luma_ui::fonts::REGULAR).lh(TRAILER_LINE);
    let mut line = row()
        .key(format!("{id}/working"))
        .h(TRAILER_HEIGHT)
        .items_center()
        .gap(theme::SPACE_SM)
        .pt(TRAILER_GAP)
        .child(spinner())
        .child(
            el().w(112.0)
                .child(text(word).font(style.clone()).color(theme.text_muted)),
        );
    if let Some(timer) = timer {
        line = line.child(text(timer).font(style).color(theme.text_faint));
    }
    line.agent_node(NodeRole::Text, trailer.state.label())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_word_holds_for_its_rotation_and_then_moves_on() {
        let seed = flavour_seed("thread-1");
        assert_eq!(
            flavour_word(seed, 0),
            flavour_word(seed, FLAVOUR_ROTATE_SECS - 1)
        );
        assert_ne!(
            flavour_word(seed, 0),
            flavour_word(seed, FLAVOUR_ROTATE_SECS)
        );
        let long = FLAVOUR_ROTATE_SECS * FLAVOUR_WORDS.len() as u64;
        assert_eq!(flavour_word(seed, 0), flavour_word(seed, long));
    }

    #[test]
    fn the_seed_separates_threads() {
        assert_ne!(flavour_seed("a"), flavour_seed("b"));
    }

    #[test]
    fn the_reported_state_is_stable_while_the_word_turns() {
        assert_eq!(Working::Thinking.label(), "Working");
        assert_eq!(Working::Sending.label(), "Sending");
    }

    #[test]
    fn the_timer_grows_a_minutes_place() {
        assert_eq!(elapsed(0), "0s");
        assert_eq!(elapsed(59), "59s");
        assert_eq!(elapsed(60), "1m 0s");
        assert_eq!(elapsed(3661), "61m 1s");
    }
}
