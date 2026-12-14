//! A dialog outlives its state: when the owner stops rendering the [`Host`],
//! Rune keeps the plane mounted while its exit plays, and inert, so a click
//! straight through a dismissal lands on what it was aimed at rather than on
//! the corpse of what was just closed.

pub mod morph;

use std::rc::Rc;

use rune::{Effect, El, Spring, SpringPair, Transition, Tx, el, row};

use luma_ui_base::glass;
pub use luma_ui_base::glass::BACKDROP_BLUR_SUPPORTED;
use luma_ui_base::motion;
use luma_ui_base::node::{AgentNode as _, Role};
use luma_ui_base::radius;

/// Keep cards clear of both viewport edges and the titlebar controls.
pub const VIEWPORT_GUTTER: f32 = 16.0;
/// The shell's band and the chat's header are this tall, and a dialog keeps
/// its card below them.
pub const TITLEBAR_CLEARANCE: f32 = 44.0;
/// The only blur the modal plane paints. The plane behind the card is a plain
/// tint: a blur is how a *surface* says it is translucent, dimming is how a
/// *plane* says it is behind something, and blurring both said neither.
pub const CARD_BLUR: f32 = 44.0;

/// Rune's `backdrop_blur` and `blur` take the sigma in points, so the blur
/// radius carries over unchanged.
#[must_use]
pub const fn sigma(blur_radius: f32) -> f32 {
    blur_radius
}

/// The route decides whether a click on the modal ground may dismiss: venue
/// onboarding stays modal until a venue exists.
pub enum ScrimDismiss<S> {
    Disabled,
    Enabled(DismissHandler<S>),
}

pub type DismissHandler<S> = Rc<dyn Fn(&mut S, &mut Tx)>;

impl<S: 'static> ScrimDismiss<S> {
    pub fn enabled(dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        Self::Enabled(Rc::new(dismiss))
    }
}

pub fn frosted(blur_radius: f32, child: El) -> El {
    if !glass::BACKDROP_BLUR_SUPPORTED {
        return child;
    }
    child.backdrop_blur(sigma(blur_radius))
}

/// A zero radius is a sharp layer, so one transition can interpolate blur to
/// sharp.
pub fn filtered(blur_radius: f32, scale: f32, child: El) -> El {
    el().blur(sigma(blur_radius)).scale(scale).child(child)
}

/// Nothing is painted over what is behind it, so it can fade on glass.
pub fn faded(top: f32, bottom: f32, child: El) -> El {
    child.clip_fade(0.0, top, 0.0, bottom)
}

/// One modal plane per parent: a dialog
/// opened while another is up or still fading out takes over its plane and
/// scrim, and only the cards change. Two hosts in one parent would share it.
const PLANE_KEY: &str = "dialog-plane";

/// Mount the rendered plane at the window root. `key` names the card.
///
/// A struct rather than a parameter list because none of these are the
/// *content*: they are the frame around it, and a call site reading
/// `Host { scrim_dismiss: ScrimDismiss::Disabled, .. }` can see which frame it built.
pub struct Host<S> {
    pub key: String,
    pub viewport: (f32, f32),
    pub label: String,
    pub scrim_dismiss: ScrimDismiss<S>,
}

impl<S: 'static> Host<S> {
    #[must_use]
    pub fn render(self, card: El) -> El {
        let (width, height) = self.viewport;
        let max_width = (width - VIEWPORT_GUTTER * 2.0).max(1.0);
        let max_height = (height - (TITLEBAR_CLEARANCE + VIEWPORT_GUTTER)).max(1.0);
        let card = frosted(
            CARD_BLUR,
            el().key(format!("{}/card", self.key))
                .radius(radius::MODAL)
                .max_w(max_width)
                .max_h(max_height)
                .clip_rounded(radius::MODAL)
                .child(card),
        )
        .role("dialog")
        .agent_node(Role::Card, self.label)
        // The host reports itself focused while the keyboard is inside it, and
        // the modal trap keeps it there for as long as the card is up.
        .agent_focused(true)
        .transition(crate::reduced::transition(Transition {
            insertion: Effect {
                opacity: 0.0,
                scale: 0.98,
                ..Effect::IDENTITY
            },
            // A card leaves alone only when another dialog takes the plane;
            // the old dialog drops at once then.
            // A close drops the plane, which carries the fade.
            removal: Effect::IDENTITY,
            springs: SpringPair::new(motion::DIALOG_IN, Spring::NONE),
            ..Transition::identity()
        }));
        let (card, dismissible) = match self.scrim_dismiss {
            ScrimDismiss::Enabled(dismiss) => (
                card.modal_tx(true, move |s: &mut S, tx: &mut Tx| dismiss(s, tx)),
                true,
            ),
            ScrimDismiss::Disabled => (card.modal_trap(), false),
        };
        let scrim = el()
            .key(format!("{PLANE_KEY}/scrim"))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(glass::scrim(glass::DIALOG_SCRIM_ALPHA))
            .transition(crate::reduced::transition(Transition {
                insertion: Effect::opacity(0.0),
                removal: Effect::opacity(0.0),
                springs: SpringPair::new(motion::FADE_QUICK, motion::SURFACE),
                ..Transition::identity()
            }));
        // The dismissal margin as real columns: naming the leading one gives a
        // driver somewhere to aim that is guaranteed empty, which the scrim's
        // centre (the card) is not.
        let gutter = |side: &str| {
            el().key(format!("{PLANE_KEY}/gutter-{side}"))
                .w(VIEWPORT_GUTTER)
                .h_full()
        };
        let leading = if dismissible {
            gutter("leading").agent_node(Role::Button, "Dismiss dialog")
        } else {
            gutter("leading")
        };
        crate::reduced::entrances(row())
            .key(PLANE_KEY)
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .pt(TITLEBAR_CLEARANCE)
            .pb(VIEWPORT_GUTTER)
            // Rune plays only the removal of the element that leaves, not its
            // children's, and the owner drops the whole plane: the card's and
            // scrim's own fades never run on close, so the plane fades
            // both out over SURFACE.
            .transition(crate::reduced::transition(Transition {
                removal: Effect::opacity(0.0),
                springs: SpringPair::new(motion::DIALOG_IN, motion::SURFACE),
                ..Transition::identity()
            }))
            .child(scrim)
            .child(leading)
            .child(card)
            .child(gutter("trailing"))
    }
}

/// Closing drops it; Rune plays the exit from the last frame it was rendered,
/// so there is no closing phase to keep or reap.
pub struct Popup<T> {
    inner: Option<T>,
}

impl<T> Default for Popup<T> {
    fn default() -> Self {
        Self { inner: None }
    }
}

impl<T> Popup<T> {
    pub fn open(&mut self, value: T) {
        self.inner = Some(value);
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        self.inner.is_some()
    }

    #[must_use]
    pub fn get(&self) -> Option<&T> {
        self.inner.as_ref()
    }

    pub fn get_mut(&mut self) -> Option<&mut T> {
        self.inner.as_mut()
    }

    pub fn close(&mut self) -> bool {
        self.inner.take().is_some()
    }
}
