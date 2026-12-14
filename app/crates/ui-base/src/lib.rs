//! Comet (https://github.com/zeronsh/comet) is the reference for native
//! buttons: rounded controls, normal-case labels and subtle hover washes.
//! Do not restore the removed square uppercase button tier.
//!
//! [`ladder`] is the single source of truth for surface colour. A hardcoded
//! `rgb(0x…)` anywhere above this crate is a bug.

pub mod border;
pub mod button;
pub mod chip;
pub mod color;
pub mod fonts;
pub mod glass;
pub mod haptics;
pub mod icons;
pub mod image;
pub mod ladder;
pub mod mark;
pub mod motion;
pub mod node;
pub mod notice;
pub mod paint;
pub mod pane;
pub mod progress;
pub mod radius;
pub mod rem_scale;
pub mod roll_text;
pub mod runtime;
pub mod split;
pub mod text;

/// One spelling, imported by both the binding side and the field side, because
/// a name spelled differently in the two places is a binding that silently
/// never fires.
pub const TEXT_INPUT: &str = "TextInput";

/// Crate-level because a chip and the field beside it share a baseline
/// or the row reads as two rows.
pub const CONTROL_HEIGHT: f32 = 24.;

pub const BASE_REM: f32 = 16.;

/// Controls that may sit on the clip graph canvas, which zooms through
/// [`rem_scaled`], size themselves with this, not with a bare number.
pub fn rpx(n: f32) -> f32 {
    n * rem_scale::rem() / BASE_REM
}

/// Painted code multiplies its point
/// constants by this.
pub fn rem_scale() -> f32 {
    rem_scale::rem() / BASE_REM
}

pub use border::Borders;
pub use button::{Control, Enabled, button, icon_button, icon_toggle, toggle_ink, toggle_paint};
pub use motion::instant_paint;
pub use rem_scale::rem_scaled;
pub use text::{caption, plate};
