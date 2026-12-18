//! A mode of a GDTF file as a [`FixtureDefinition`].
//!
//! [`luma_gdtf`] reads the file into the build and control a native fixture
//! has, and the library's lowering ([`super::library`]) does the rest, so an
//! imported head is posed, lit and sent by the same code as a native one.
//!
//! GDTF gives every mode its own geometry, and a definition has one build, so a
//! definition here is one mode of one file.

use glam::Vec3;
use luma_gdtf::{Beam, FixtureType, Note};

use crate::fixtures::library::{lower_profile, Profile};
use crate::models::fixtures::FixtureDefinition;

/// What an imported mode has that a definition has no field for.
#[derive(Debug, Clone, PartialEq)]
pub struct Import {
    /// Where the fixture is mounted, in housing space. The build's bounds do
    /// not reach it ([`luma_gdtf::MovingHead::base_plate`]).
    pub base_plate: Vec3,
    /// The file's optics whole: a definition's lens is the beam angle alone,
    /// and takes the field to be twice that.
    pub beam: Beam,
    /// What in the mode Luma does not act on, to show whoever patches it.
    pub notes: Vec<Note>,
}

/// `mode` of `file`, with the id `<key>/<mode>`.
///
/// `key` names the file's bytes, such as their hash, and holds no `/`. The
/// file's own `FixtureTypeID` will not do: revisions of a fixture share it.
///
/// # Errors
/// The file has no such mode or two of them, or Luma cannot drive it.
pub fn definition(file: &FixtureType, key: &str, mode: &str) -> Result<FixtureDefinition, String> {
    let mut named = file.modes.iter().filter(|m| m.name == mode);
    let found = match (named.next(), named.next()) {
        (Some(found), None) => found,
        (None, _) => return Err(format!("{}: no mode {mode:?}", file.name)),
        (Some(_), Some(_)) => {
            return Err(format!("{}: two modes are named {mode:?}", file.name));
        }
    };
    let head = found
        .head
        .clone()
        .map_err(|why| format!("{} {mode:?}: {why}", file.name))?;
    #[allow(clippy::cast_possible_truncation)]
    let [beam, lumens] = [head.beam.beam_angle, head.beam.lumens].map(|v| v as f32);
    let profile = Profile {
        id: format!("{key}/{mode}"),
        manufacturer: file.manufacturer.clone(),
        model: file.name.clone(),
        category: Some(
            if !head.built.joints.is_empty() {
                "moving_head"
            } else if head.built.cells.len() > 1 {
                "multi_head_array"
            } else {
                "static"
            }
            .into(),
        ),
        control: head.control,
        lumens: (lumens > 0.0).then_some(lumens * head.built.sources.len() as f32),
        beam: Some([beam; 2]),
        import: Some(Import {
            base_plate: head.base_plate,
            beam: head.beam,
            notes: head.notes,
        }),
    };
    lower_profile(profile, head.built)
}

#[cfg(test)]
mod tests;
