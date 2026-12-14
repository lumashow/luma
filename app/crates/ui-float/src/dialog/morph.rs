//! Rune owns the flight (layout springs, presence, retargeting on reversal);
//! the dialog owns only which route it is on.
//!
//! Each route's content is laid out at its own route size for the whole
//! flight, centred in the card, so responsive children never reflow while the
//! card grows; the card clips them.

use std::hash::{Hash, Hasher};

use rune::{Effect, El, Transition, Tx, Vec2, el, row};

use luma_ui_base::glass;
use luma_ui_base::motion;
use luma_ui_base::node::{AgentNode as _, Role};
use luma_ui_base::radius;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MorphSize {
    pub width: f32,
    pub height: f32,
}

impl MorphSize {
    #[must_use]
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }

    fn normalized(self) -> Self {
        Self {
            width: self.width.max(1.0),
            height: self.height.max(1.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerRole {
    Outgoing,
    Incoming,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayerPose {
    pub x: f32,
    pub opacity: f32,
    pub blur: f32,
    pub scale: f32,
}

impl LayerPose {
    pub const REST: Self = Self {
        x: 0.0,
        opacity: 1.0,
        blur: 0.0,
        scale: 1.0,
    };

    fn effect(self) -> Effect {
        Effect {
            opacity: self.opacity,
            offset: Vec2::new(self.x, 0.0),
            blur: self.blur,
            scale: self.scale,
            ..Effect::IDENTITY
        }
    }
}

/// Rune interpolates between a layer's absent pose and rest, so a custom
/// evaluator is read at its ends: incoming at 0, outgoing at 1.
pub type TransitionEvaluator = fn(LayerRole, f32) -> LayerPose;

#[derive(Clone, Copy)]
pub enum MorphTransition {
    Forward,
    Back,
    Scale,
    CrossFade,
    Custom(TransitionEvaluator),
}

impl std::fmt::Debug for MorphTransition {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forward => formatter.write_str("Forward"),
            Self::Back => formatter.write_str("Back"),
            Self::Scale => formatter.write_str("Scale"),
            Self::CrossFade => formatter.write_str("CrossFade"),
            Self::Custom(_) => formatter.write_str("Custom(..)"),
        }
    }
}

impl MorphTransition {
    #[must_use]
    pub fn pose(self, role: LayerRole, progress: f32) -> LayerPose {
        let progress = progress.clamp(0.0, 1.0);
        match self {
            Self::Forward | Self::Back => {
                // Slide and fade only: a blur would send both pages through an
                // offscreen target and a gaussian pass on every frame.
                let sign = if matches!(self, Self::Forward) {
                    1.0
                } else {
                    -1.0
                };
                match role {
                    LayerRole::Outgoing => LayerPose {
                        x: -sign * 16.0 * progress,
                        opacity: 1.0 - progress,
                        ..LayerPose::REST
                    },
                    LayerRole::Incoming => LayerPose {
                        x: sign * 16.0 * (1.0 - progress),
                        opacity: progress,
                        ..LayerPose::REST
                    },
                }
            }
            Self::Scale => match role {
                LayerRole::Outgoing => LayerPose {
                    opacity: 1.0 - progress,
                    scale: 1.0 + 0.04 * progress,
                    ..LayerPose::REST
                },
                LayerRole::Incoming => LayerPose {
                    opacity: progress,
                    scale: 0.96 + 0.04 * progress,
                    ..LayerPose::REST
                },
            },
            Self::CrossFade => LayerPose {
                opacity: match role {
                    LayerRole::Outgoing => 1.0 - progress,
                    LayerRole::Incoming => progress,
                },
                ..LayerPose::REST
            },
            Self::Custom(evaluate) => evaluate(role, progress),
        }
    }

    fn springs(effect: Effect) -> Transition {
        crate::reduced::transition(Transition {
            insertion: effect,
            removal: effect,
            springs: rune::SpringPair::new(motion::SURFACE, motion::SURFACE),
            ..Transition::identity()
        })
    }

    fn incoming(self) -> Transition {
        Self::springs(self.pose(LayerRole::Incoming, 0.0).effect())
    }

    fn outgoing(self) -> Transition {
        Self::springs(self.pose(LayerRole::Outgoing, 1.0).effect())
    }
}

/// The dialogs that use this have two levels, so the route alone gives the
/// direction.
#[must_use]
pub fn direction(child: bool) -> MorphTransition {
    if child {
        MorphTransition::Forward
    } else {
        MorphTransition::Back
    }
}

#[derive(Clone, Debug)]
pub struct RouteDescriptor<K> {
    pub key: K,
    pub size: MorphSize,
    pub transition: MorphTransition,
}

impl<K> RouteDescriptor<K> {
    #[must_use]
    pub fn exact(key: K, width: f32, height: f32) -> Self {
        Self {
            key,
            size: MorphSize::new(width, height),
            transition: MorphTransition::Forward,
        }
    }

    #[must_use]
    pub fn with_transition(mut self, transition: MorphTransition) -> Self {
        self.transition = transition;
        self
    }

    fn normalized(mut self) -> Self {
        self.size = self.size.normalized();
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteRequest {
    Unchanged,
    Transitioning,
}

#[derive(Clone, Debug)]
enum Flight<K> {
    Requested { from: RouteDescriptor<K> },
    LandsAt { due: f64, from: RouteDescriptor<K> },
}

#[derive(Clone, Debug)]
pub struct MorphDialog<K> {
    route: RouteDescriptor<K>,
    /// Until the change lands the arriving route is inert, so a second
    /// press cannot land on a page still arriving; the leaving route stays
    /// laid out beside it, inert too. Only an owner that calls [`MorphDialog::tick`] has a
    /// clock for either; without one the new route takes input at once and
    /// the old one leaves as a Rune exit.
    flight: Option<Flight<K>>,
    focus_after_commit: Option<K>,
    presses_in_flight: bool,
}

/// A route change commits once `SURFACE`'s duration has passed.
const FLIGHT_SECONDS: f64 = motion::SWEEP_MS as f64 / 1000.0;

impl<K: Clone + Eq + Hash> MorphDialog<K> {
    #[must_use]
    pub fn new(route: RouteDescriptor<K>) -> Self {
        Self {
            route: route.normalized(),
            flight: None,
            focus_after_commit: None,
            presses_in_flight: false,
        }
    }

    /// The arriving route takes presses before it lands. Keys still wait for
    /// focus, which the owner moves in at [`Self::take_focus_after_commit`]. For
    /// a dialog whose content attaches its click handlers in
    /// `ContentMode::PaintOnly` too and gates only its key handler (the
    /// subagents dialog's Back).
    #[must_use]
    pub fn presses_in_flight(mut self) -> Self {
        self.presses_in_flight = true;
        self
    }

    #[must_use]
    pub fn target_key(&self) -> &K {
        &self.route.key
    }

    /// Asking again for the route the card is on, or flying to, changes
    /// nothing, so a caller may request on every build.
    pub fn request(&mut self, route: RouteDescriptor<K>) -> RouteRequest {
        let route = route.normalized();
        if route.key == self.route.key && route.size == self.route.size {
            return RouteRequest::Unchanged;
        }
        let from = std::mem::replace(&mut self.route, route);
        self.flight = Some(Flight::Requested { from });
        RouteRequest::Transitioning
    }

    /// Call from the owner's poll, which Rune runs at the frame clock before
    /// the view a request caused is built. `true` when the view must rebuild:
    /// on the poll a flight starts, and on the one it lands, which is when
    /// [`Self::take_focus_after_commit`] has the route.
    pub fn tick(&mut self, now: f64, reduced_motion: bool, tx: &mut Tx) -> bool {
        match self.flight.take() {
            Some(Flight::Requested { from }) if !reduced_motion => {
                let due = now + FLIGHT_SECONDS;
                self.flight = Some(Flight::LandsAt { due, from });
                tx.wake_at(due);
                true
            }
            Some(Flight::LandsAt { due, from }) if now < due && !reduced_motion => {
                self.flight = Some(Flight::LandsAt { due, from });
                false
            }
            Some(flight) => {
                // Reduce Motion turned on mid-flight: the card snaps to
                // its place, where Rune keeps a spring that is already
                // running.
                if reduced_motion && matches!(flight, Flight::LandsAt { .. }) {
                    tx.settle();
                }
                self.focus_after_commit = Some(self.route.key.clone());
                true
            }
            None => false,
        }
    }

    /// The route a flight just landed on, once: focus moves into the new
    /// route here, not when it was requested, because the arriving route's
    /// controls take no input until it lands.
    pub fn take_focus_after_commit(&mut self) -> Option<K> {
        self.focus_after_commit.take()
    }

    fn leaving(&self) -> Option<&RouteDescriptor<K>> {
        match &self.flight {
            Some(Flight::LandsAt { from, .. }) => Some(from),
            _ => None,
        }
    }
}

/// Keyed by route and size: a route that changes size flies like a route
/// change, each size laid out at its own width.
fn layer<K: Hash>(label: &str, route: &RouteDescriptor<K>, content: El) -> El {
    let MorphSize { width, height } = route.size;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (&route.key, width.to_bits(), height.to_bits()).hash(&mut hasher);
    row()
        .key(format!("{label}/morph/{:016x}", hasher.finish()))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        // Rune springs a child's place relative to its parent, so the route
        // box rides the card's spring to stay centred in the card as it is
        // now. Only the card and its route layers animate; a route's own
        // content changes at once.
        .child(
            el().size(width, height)
                .child(el().w_full().h_full().instant_changes().child(content)),
        )
}

/// A fixed-size dialog is a morph with one route ([`fixed_card`]) and a
/// multi-route dialog is the same card, so "what does a dialog card look like"
/// has one answer: the fill, the rim and the radius are written here and
/// nowhere else. Routes supply content; they do not describe the box around it.
pub fn card<K: Clone + Eq + Hash>(
    dialog: &MorphDialog<K>,
    label: impl Into<String>,
    mut content: impl FnMut(&K) -> El,
) -> El {
    let label = label.into();
    let route = &dialog.route;
    let MorphSize { width, height } = route.size;
    let leaving = dialog.leaving().map(|from| {
        let pose = route.transition.pose(LayerRole::Outgoing, 1.0);
        layer(&label, from, content(&from.key))
            .inert()
            .opacity(pose.opacity)
            .opacity_motion(motion::SURFACE)
            .offset(pose.x, 0.0)
            .offset_motion(motion::SURFACE)
            .scale(pose.scale)
            .motion(motion::SURFACE)
    });
    // A dialog that opens on its route has no flight: only the card's own
    // entrance plays.
    let arriving =
        layer(&label, route, content(&route.key)).transition(if dialog.flight.is_some() {
            route.transition.incoming()
        } else {
            Transition::identity()
        });
    let arriving = if leaving.is_some() && !dialog.presses_in_flight {
        arriving.inert()
    } else {
        arriving
    };
    el().key(format!("{label}/morph"))
        .w(width)
        .h(height)
        .radius(radius::MODAL)
        .clip_rounded(radius::MODAL)
        .fill(glass::dialog())
        .motion(crate::reduced::spring(motion::SURFACE))
        .child_exit(route.transition.outgoing())
        .children(leaving)
        .child(arriving)
        .child(crate::float::rim(radius::MODAL))
        .agent_node(Role::Card, label)
}

pub fn fixed_card(label: impl Into<String>, size: MorphSize, body: El) -> El {
    let dialog = MorphDialog::new(RouteDescriptor {
        key: (),
        size,
        transition: MorphTransition::CrossFade,
    });
    let mut body = Some(body);
    card(&dialog, label, move |()| body.take().unwrap_or_else(el))
}

/// A tabbed pane inside a [`fixed_card`] that slides and fades its content with
/// the shared snappy [`motion::TAB_SLIDE`] spring whenever `key` changes.
pub fn pane<K: Hash>(id: &str, key: &K, transition: MorphTransition, content: El) -> El {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    let incoming = transition.pose(LayerRole::Incoming, 0.0).effect();
    let outgoing = transition.pose(LayerRole::Outgoing, 1.0).effect();
    let spring = motion::TAB_SLIDE;
    let both = crate::reduced::transition(Transition {
        insertion: incoming,
        removal: outgoing,
        springs: rune::SpringPair::new(spring, spring),
        ..Transition::identity()
    });
    let slot = el()
        .key(format!("{id}/pane/{:016x}", hasher.finish()))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .child(el().w_full().h_full().instant_changes().child(content))
        .transition(both);
    el().key(format!("{id}/pane-host"))
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .clip_rounded(0.0)
        .animated_changes()
        .child_exit(both)
        .child(slot)
}
