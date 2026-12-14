//! A sheet is not a dialog, and the difference is the whole point. An inspector is
//! read *while* working the thing it inspects, so the timeline underneath has
//! to keep taking clicks, keys and wheel the whole time the sheet is up: no
//! scrim, no trap, and only the sheet's own box takes the pointer. A sheet
//! whose subject changes does not close and reopen, it draws something else;
//! a dialog's identity is its card, which is why "click another clip" would
//! bounce through an exit and an entrance if this were a dialog.
//!
//! Openness is how many points of the sheet are on screen, from the owner's
//! pane tween, so reversal mid-slide and the reduced-motion policy are the
//! pane's, decided once.

use rune::{El, Tx, TxHandler, col, el};

use luma_ui_base::node::{AgentNode as _, Role};
use luma_ui_base::radius;
use luma_ui_base::{Borders as _, glass};

/// Wide enough for a labelled control per row, narrow enough that the region
/// behind it is still worth looking at.
pub const WIDTH: f32 = 320.0;

pub const PAD: f32 = 16.0;

/// A full-bleed control inside a sheet: the width, less both gutters and the
/// rim the gutters sit inside.
pub const CONTENT_WIDTH: f32 = WIDTH - 2.0 * PAD - 1.0;

pub struct Sheet {
    pub label: String,
    /// What the content is laid out at for the whole slide, so text is
    /// revealed rather than re-wrapped forty times.
    pub width: f32,
    pub revealed: f32,
    /// False for a sheet on its way out: a user who clears the selection and
    /// immediately clicks where the sheet was must land on the timeline.
    pub interactive: bool,
}

impl Sheet {
    #[must_use]
    pub fn render(self, body: El) -> El {
        // The free edge round, the meeting edges sharp: the sheet is flush to
        // its region's right, top and bottom.
        let card = crate::dialog::frosted(
            crate::dialog::CARD_BLUR,
            col()
                .w_full()
                .h_full()
                .corners([radius::MODAL, 0.0, 0.0, radius::MODAL])
                .clip_corners([radius::MODAL, 0.0, 0.0, radius::MODAL])
                .fill(glass::overlay())
                .border_l(1.0, glass::hairline(0.10))
                .child(body),
        );
        // The sheet's box is the only thing it takes off the region behind
        // it: a click on a control in it must not also reach the timeline,
        // which would clear the selection and close the sheet on every edit.
        let card = if self.interactive {
            card.on_background_press_handler(TxHandler::any(Tx::live_only))
        } else {
            card.inert()
        };
        // The slide is a clip, not a transform: a right-anchored window onto a
        // full-width card, so the card's own rounded edge rides in with it.
        el().pin(None, Some(0.0), Some(0.0), Some(0.0))
            .w(self.revealed)
            .clip_soft(0.0)
            .child(
                el().pin(None, Some(0.0), Some(0.0), Some(0.0))
                    .w(self.width)
                    .child(card),
            )
            .agent_node(Role::Card, self.label)
    }
}
