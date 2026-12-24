//! Every other surface in the app reads a venue. This one writes it, and it is
//! the *only* one that writes a position — the patch page owns what exists and
//! how it is addressed, and there is no `set_position` anywhere.
//!
//! # Where the state lives
//!
//! One structure, [`Build`], hung off the [`crate::visualizer::Visualizer`]
//! that is already showing the room. That is deliberate: the builder's every
//! gesture is aimed at the picture — a ghost follows the cursor over it,
//! sockets light up on it, a measurement runs across it — and the picture's
//! camera, scene and pointer already live there. A second owner would need the
//! camera copied to project a socket bead, and two cameras that can disagree
//! is how a widget ends up somewhere the pointer cannot find it.
//!
//! # Why the chrome is elements and not pixels
//!
//! The palette, the readouts, the socket beads and the measurement
//! label are all ordinary elements laid over the viewport, not draws
//! inside it. Two reasons, and they are the same reason twice: the element
//! tree (a screen reader, the inspect socket's `tree`) names elements and
//! never pixels, and a run without the stage's GPU (`LUMA_STAGE_GPU=off`)
//! draws no picture at all — so a builder that expressed "this truss would
//! snap here" only in the picture would leave nothing to read for any of its
//! transitions. The picture carries the *shape* (`luma_render::overlay`); the
//! element layer carries the *claim*.

mod audience;
mod build;
mod chooser;
mod contribute;
mod edit;
mod fixture_library;
pub(crate) mod hand;
mod hierarchy;
mod inspector;
mod layer;
mod page;
mod placing;
pub(crate) mod preview;
mod row;
mod scene;

pub(crate) use audience::{set_people, start as draw_area};
pub(crate) use build::Build;
pub(crate) use edit::{commit_pose, remove_walls, set_param};
pub use hierarchy::elements;
pub(crate) use inspector::selection_controls;
pub(crate) use layer::build_layer;
pub(crate) use page::{Page, controls, on_action, on_event};
pub(crate) use placing::{aim_from_pointer, click_room};
pub(crate) use scene::install;

use page::page_mut;
