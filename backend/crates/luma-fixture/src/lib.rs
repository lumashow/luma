//! The geometry is a port of the fixtures repository's reference builder
//! (`tools/reference_builder/build.py` and `nodes.py`); `fixture-parity`
//! (this crate's `src/bin`) holds the two to the same answers over the
//! library.
//!
//! # Housing space
//!
//! Luma's bundled housings are glTF Y-up meshes whose origin is the fixture's
//! pan/tilt pivot, hung: the clamp at the top (`+Y`), a moving head's beam
//! pointing `-Y` at rest. The spec is authored standing: Y up, base at
//! `y = 0`, beam `+Y`, front `+Z`. A build comes out in housing space through
//! one transform,
//!
//! ```text
//! housing_from_spec = T(-pivot) · Rz(π)
//! ```
//!
//! the turn the spec's own `mount.hang` uses (upside down about Z, so the
//! front stays `+Z` and left and right swap, as they do when a light is hung),
//! and then the pivot moved to the origin.
//!
//! A fixture without
//! a tilt or pan joint — a static bar, a deflector, whose joints move a mirror — is
//! centred on the middle of its box, which is where Luma centres a static
//! housing's dimension box today.
//!
//! Meshes are built with every joint at 0, so a luminaire's beam leaves along
//! `-Y`, the mount normal Luma's kinematics rests on. A manual or fixed tilt's
//! `rest` (often 90: facing front) is on its [`Joint`], not in the meshes;
//! [`Built::rest_angles`] and [`Built::world_matrices`] pose it.
//!
//! In housing space a spec's pan axis `+Y` reads `-Y` and its tilt axis `+X`
//! reads `-X`: the joints carry their axes, so the sense of a positive angle
//! is the fixture's, not a convention a caller has to know.

#![warn(clippy::pedantic)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_lines,
    clippy::missing_errors_doc,
    clippy::module_name_repetitions,
    clippy::cast_lossless,
    clippy::single_match_else,
    // The port keeps the reference builder's arithmetic as written: Python's
    // `==` on floats, `(a + b) / 2`, and `min(max(..))` that tolerates crossed
    // bounds where `clamp` would panic.
    clippy::float_cmp,
    clippy::manual_midpoint,
    clippy::manual_clamp
)]

mod built;
pub mod control;
mod face;
mod head;
pub mod library;
mod light;
mod mesh;
mod mount;
mod nodes;
mod rig;
pub mod spec;

pub use built::{
    bounds_at, Built, Cell, Emitter, EmitterShape, Head, Joint, JointKind, LedPattern, Material,
    Mesh, Node, Source,
};
pub use light::{CellEmitters, EmitterColour, EmitterSet, Mismatch};
pub use rig::BuildError;
pub use spec::{Fixture, MaterialSlot};

#[derive(Debug)]
pub enum Error {
    Parse(serde_json::Error),
    Format(String),
    /// The spec parsed but describes something the builder cannot make
    /// (the reference builder draws its fallback box for these).
    Build(BuildError),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse(e) => write!(f, "not a luma-fixture/0 spec: {e}"),
            Self::Format(v) => write!(f, "format is {v:?}, not \"luma-fixture/0\""),
            Self::Build(BuildError(why)) => write!(f, "cannot build: {why}"),
        }
    }
}

impl std::error::Error for Error {}

pub fn build(f: &Fixture) -> Result<Built, Error> {
    let mut b = rig::Rig::new();
    match f.template {
        spec::Template::Array => mount::build_array(&mut b, f),
        _ => mount::build_luminaire(&mut b, &mount::fixture_chain(f)),
    }
    .and_then(|()| b.room())
    .map_err(Error::Build)?;
    if b.items.is_empty() {
        b.box_("fallback", [0.2; 3], [0.0, 0.1, 0.0], MaterialSlot::Body);
    }
    let built = built::assemble(f, b);
    let finite = built.nodes.iter().all(|n| {
        n.local.is_finite()
            && n.meshes
                .iter()
                .flat_map(|m| m.positions.iter().flatten())
                .all(|x| x.is_finite())
    });
    if !finite {
        return Err(Error::Build(BuildError(
            "a size in the spec is not one a body can have".into(),
        )));
    }
    Ok(built)
}
