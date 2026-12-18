use std::cell::RefCell;
use std::rc::Rc;

use rune::{Align, Effect, El, Side, SpringPair, Transition, Tx, Vec2, col, el};
use rune_kit::headless::Dismiss as Light;

use super::{frosted_card, rim};
use luma_ui_base::{glass, motion, radius, rpx};

/// Dismissal is a property of *being* a float, so it is stated once, here,
/// and every `anchored_*` call site has to say which of the two it is.
///
/// The float owns the dismissing press and the surface underneath never sees
/// it: one gesture with two effects, the second invisible until it has
/// already happened, is what that prevents. A float driven by something other
/// than the pointer (a completion menu that lives as long as its field is
/// focused) takes [`Self::Never`], or it would eat the first click of every
/// gesture aimed anywhere else.
pub enum Dismiss<S> {
    Never,
    /// Close on the first press outside the card, whichever button: a
    /// right-click outside an open menu closes it and opens nothing. Escape
    /// closes it too, topmost float first.
    OnPressOut(Dismissal<S>),
}

pub type Dismissal<S> = Rc<dyn Fn(&mut S, &mut Tx)>;

impl<S: 'static> Dismiss<S> {
    #[must_use]
    pub fn on_press_out(dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        Self::OnPressOut(Rc::new(dismiss))
    }
}

thread_local! {
    static MOUNTED: RefCell<Vec<El>> = const { RefCell::new(Vec::new()) };
}

/// Rune clips an anchored element by its ancestors' clips, so a float built as a child of its trigger
/// would be cut off by any scrolling pane it opened from.
pub fn mount(float: El) {
    MOUNTED.with(|mounted| mounted.borrow_mut().push(float));
}

/// The floats [`mount`]ed since the last call, for the shell to append as the
/// root's last children once per build.
pub fn take_mounted() -> Vec<El> {
    MOUNTED.with(|mounted| std::mem::take(&mut *mounted.borrow_mut()))
}

/// Air between a trigger and the menu it opens: enough that the menu reads as
/// a separate object rather than the control growing out of itself.
const MENU_GAP: f32 = 6.0;

const DRIFT: f32 = 2.0;

/// How small a hover card starts, toward its trigger.
const SWELL: f32 = 0.94;

/// In points, as [`crate::dialog::sigma`] takes it.
const HOVER_BLUR: f32 = 8.0;

/// Which way it opens is not a parameter: Rune flips a float that
/// does not fit to the other side, so the window edge decides and a menu near
/// the bottom stays attached to its control instead of sliding over it.
pub fn anchored_below<S: 'static>(
    id: impl Into<String>,
    trigger: &str,
    dismiss: Dismiss<S>,
    content: El,
) -> El {
    hang(
        id.into(),
        trigger,
        (Side::Bottom, Align::Start, rpx(MENU_GAP)),
        dismiss,
        frosted_card(content),
    )
}

/// Below `trigger`, aligned to its right edge so controls on the right side of
/// a dialog or bar never hang past the card's edge.
pub fn anchored_below_end<S: 'static>(
    id: impl Into<String>,
    trigger: &str,
    dismiss: Dismiss<S>,
    content: El,
) -> El {
    hang(
        id.into(),
        trigger,
        (Side::Bottom, Align::End, rpx(MENU_GAP)),
        dismiss,
        frosted_card(content),
    )
}

/// It aligns to the trigger's right edge and grows left: a control with no room
/// below is docked to the window's bottom, those strips run to the window's
/// right edge, and a left-aligned card there would overflow and be pushed
/// off its trigger.
pub fn anchored_above<S: 'static>(
    id: impl Into<String>,
    trigger: &str,
    dismiss: Dismiss<S>,
    content: El,
) -> El {
    hang(
        id.into(),
        trigger,
        (Side::Top, Align::End, rpx(MENU_GAP)),
        dismiss,
        frosted_card(content),
    )
}

/// Hang `content` to the left of the trigger, bottom edges aligned: a dock on
/// the right edge of a viewport has room neither under it nor to its right.
pub fn anchored_left<S: 'static>(
    id: impl Into<String>,
    trigger: &str,
    dismiss: Dismiss<S>,
    content: El,
) -> El {
    hang(
        id.into(),
        trigger,
        (Side::Left, Align::End, rpx(MENU_GAP)),
        dismiss,
        frosted_card(content),
    )
}

/// Hang `content` to the left of the trigger and level with it, for a card
/// that says more about what the pointer is on. It leaves a column of
/// triggers in view, and comes and goes with the pointer, so nothing
/// dismisses it: mount it only while the pointer is on its trigger.
///
/// Thinner glass than a menu's: it holds a few words, not controls to aim
/// at, so the frost over what it covers is allowed to show. A card this small
/// covers a few rows of small text, which a dialog's blur melts into a flat
/// grey; at [`HOVER_BLUR`] they stay soft shapes, and it reads as glass.
pub fn hover_card(id: impl Into<String>, trigger: &str, content: El) -> El {
    let corner = rpx(radius::CARD);
    let plate = crate::dialog::frosted(
        HOVER_BLUR,
        col()
            .radius(corner)
            .fill(glass::dialog())
            .clip_rounded(corner)
            .child(content)
            .child(rim(corner)),
    );
    let id = id.into();
    let side = Side::Left;
    let resolved = rune::memo::anchor_placement(&id).map_or(side, |(side, _)| side);
    let card = hang::<()>(
        id.clone(),
        trigger,
        (side, Align::Center, rpx(MENU_GAP)),
        Dismiss::Never,
        plate,
    )
    .transition(crate::reduced::transition(swell(resolved)));
    // The shell lands its own changes at once, and so does a float's card:
    // only an element that rides a parent's exit keeps its own under them.
    crate::reduced::entrances(el())
        .key(format!("{id}-host"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .transition(crate::reduced::transition(Transition::identity()))
        .child(card)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Hang `content` at a window-space point: a right-click hands a canvas a
/// point, not a trigger. Same layer, flipping and dismissal as
/// [`anchored_below`], so a menu opened from a canvas is the same object as
/// one opened from a control.
pub fn anchored_at<S: 'static>(
    id: impl Into<String>,
    at: (f32, f32),
    dismiss: Dismiss<S>,
    content: El,
) -> El {
    plates_at(id, at, Corner::TopLeft, dismiss, frosted_card(content))
}

/// The fit is worked out every frame, so a float that grows while it is used must
/// grow toward the room, or it switches sides under the pointer.
pub fn plates_at<S: 'static>(
    id: impl Into<String>,
    (x, y): (f32, f32),
    corner: Corner,
    dismiss: Dismiss<S>,
    plates: El,
) -> El {
    let id = id.into();
    let point = format!("{id}-at");
    let (side, align) = match corner {
        Corner::TopLeft => (Side::Bottom, Align::Start),
        Corner::TopRight => (Side::Bottom, Align::End),
        Corner::BottomLeft => (Side::Top, Align::Start),
        Corner::BottomRight => (Side::Top, Align::End),
    };
    let card = hang(id, &point, (side, align, 0.0), dismiss, plates);
    crate::reduced::entrances(el())
        .key(format!("{point}-root"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .transition(crate::reduced::transition(Transition::identity()))
        .child(el().key(point).absolute(x, y).size(0.0, 0.0).a11y_hidden())
        .child(card)
}

fn hang<S: 'static>(
    id: String,
    trigger: &str,
    (side, align, gap): (Side, Align, f32),
    dismiss: Dismiss<S>,
    card: El,
) -> El {
    let resolved = rune::memo::anchor_placement(&id).map_or(side, |(side, _)| side);
    let card = card
        .key(id.clone())
        .anchored(trigger, side, align, gap)
        .instant_changes()
        .transition(crate::reduced::transition(lift(resolved)));
    match dismiss {
        Dismiss::Never => card,
        Dismiss::OnPressOut(dismiss) => {
            let mut layer = Vec::new();
            let close = dismiss.clone();
            let card =
                Light::outside_only_tx(format!("{id}-scrim"), move |s: &mut S, tx: &mut Tx| {
                    close(s, tx)
                })
                .mount_anchored(card, trigger, &mut layer)
                .on_escape(move |s: &mut S, tx: &mut Tx| dismiss(s, tx));
            // The press-out leaves the wheel alone: a wheel beside an open
            // float still dollies the stage or scrolls the list under it.
            let layer = layer.into_iter().map(El::wheel_passes_below);
            // Full-window, because the scrim inside it fills its parent. No
            // entrance of its own: Rune's default fade would multiply the
            // card's lift, which is the only motion a float has.
            crate::reduced::entrances(el())
                .key(format!("{id}-host"))
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .transition(crate::reduced::transition(Transition::identity()))
                .children(layer)
                .child(card)
        }
    }
}

/// `side` is where the float sits relative to its trigger, so a flipped float
/// still moves toward its trigger.
fn lift(side: Side) -> Transition {
    let toward = match side {
        Side::Bottom => Vec2::new(0.0, -DRIFT),
        Side::Top => Vec2::new(0.0, DRIFT),
        Side::Left => Vec2::new(DRIFT, 0.0),
        Side::Right => Vec2::new(-DRIFT, 0.0),
    };
    Transition {
        insertion: Effect {
            // Fading the whole card blends the sharp scene back through its blur.
            offset: toward,
            ..Effect::IDENTITY
        },
        removal: Effect {
            opacity: 0.0,
            offset: toward,
            ..Effect::IDENTITY
        },
        springs: SpringPair::new(motion::MENU_IN, motion::MENU_OUT),
        ..Transition::identity()
    }
}

/// A hover card has no press to answer, so the eye has nothing to follow it
/// in by: it grows out of its trigger and fades, where a menu only settles.
/// It fades through its blur for those few frames, which a card of a few
/// words can afford and a menu over the stage does not.
fn swell(side: Side) -> Transition {
    let (toward, anchor) = match side {
        Side::Bottom => (Vec2::new(0.0, -DRIFT), Vec2::new(0.5, 0.0)),
        Side::Top => (Vec2::new(0.0, DRIFT), Vec2::new(0.5, 1.0)),
        Side::Left => (Vec2::new(DRIFT, 0.0), Vec2::new(1.0, 0.5)),
        Side::Right => (Vec2::new(-DRIFT, 0.0), Vec2::new(0.0, 0.5)),
    };
    let away = Effect {
        opacity: 0.0,
        scale: SWELL,
        anchor,
        offset: toward,
        ..Effect::IDENTITY
    };
    Transition {
        insertion: away,
        removal: away,
        springs: SpringPair::new(motion::MENU_IN, motion::MENU_OUT),
        ..Transition::identity()
    }
}

/// Its exit is Rune's: render the float only while
/// [`Self::is_open`], and Rune keeps the removed float mounted, inert, while
/// it leaves.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum MenuVisibility {
    #[default]
    Closed,
    Open,
}

impl From<bool> for MenuVisibility {
    fn from(open: bool) -> Self {
        if open { Self::Open } else { Self::Closed }
    }
}

impl MenuVisibility {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }

    pub fn close(&mut self) {
        *self = Self::Closed;
    }

    pub fn toggle(&mut self) {
        *self = Self::from(!self.is_open());
    }
}
