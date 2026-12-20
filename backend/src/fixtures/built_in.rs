//! The fixtures that are not files: a kind of fixture whose instances differ
//! in their settings or their route and not in a profile, so there is one
//! definition of it, written here.
//!
//! - The laser projector ([`LASER_PROJECTOR_PATH`]): every projector is a box
//!   with an aperture and a scanner, told apart by its settings
//!   (`crate::laser::Settings`).
//! - The Hue light ([`HUE_LIGHT_PATH`]): the bridge knows what each of its
//!   lamps is and mixes its colour, told apart by its route.
//!
//! None has a channel: its [`Drive`](crate::models::fixtures::Drive) says
//! what plays it.
//!
//! - The hazer ([`HAZER_PATH`]): the stage's simulated haze comes out of
//!   it (`luma-render`'s `haze_sim`), thrown the way it faces.

use std::sync::Arc;

use once_cell::sync::Lazy;

use crate::models::fixtures::{
    Bulb, Dimensions, FixtureDefinition, Lens, Mode, Patch, PatchedFixture, Physical, HAZER,
    HAZER_MODE, HAZER_PATH, HUE_LIGHT, HUE_LIGHT_MODE, HUE_LIGHT_PATH, LASER_PROJECTOR,
    LASER_PROJECTOR_PATH,
};

struct BuiltIn {
    path: &'static str,
    manufacturer: &'static str,
    model: &'static str,
    /// Its type, which is what gives it its drive.
    kind: &'static str,
    mode: &'static str,
    /// Width, height and depth of its body, millimetres.
    size_mm: [f32; 3],
    /// The light a lamp gives, for the stage: lumens out of it, and the
    /// angle of the half-brightness core of its beam in degrees. `None` for
    /// a fixture whose light the stage draws another way.
    lamp: Option<(f32, f32)>,
}

const ALL: [BuiltIn; 3] = [
    BuiltIn {
        path: LASER_PROJECTOR_PATH,
        manufacturer: "Generic",
        model: "Laser Projector",
        kind: LASER_PROJECTOR,
        mode: "ILDA",
        size_mm: [300., 160., 320.],
        lamp: None,
    },
    // An A19 lamp: 800 lumens, thrown about as wide as the stage draws a
    // beam, since a bare lamp lights the room around it.
    BuiltIn {
        path: HUE_LIGHT_PATH,
        manufacturer: "Philips",
        model: "Hue Light",
        kind: HUE_LIGHT,
        mode: HUE_LIGHT_MODE,
        size_mm: [60., 110., 60.],
        lamp: Some((800., 80.)),
    },
    // A touring hazer's body.
    BuiltIn {
        path: HAZER_PATH,
        manufacturer: "Generic",
        model: "Hazer",
        kind: HAZER,
        mode: HAZER_MODE,
        size_mm: [250., 250., 470.],
        lamp: None,
    },
];

/// The path of every built-in fixture, in the order a catalogue lists them.
pub const PATHS: [&str; 3] = [ALL[0].path, ALL[1].path, ALL[2].path];

pub(super) fn definition(fixture_path: &str) -> Option<Arc<FixtureDefinition>> {
    static DEFINITIONS: Lazy<[Arc<FixtureDefinition>; 3]> =
        Lazy::new(|| ALL.map(|built_in| Arc::new(built_in.definition())));
    let at = ALL.iter().position(|b| b.path == fixture_path)?;
    Some(DEFINITIONS[at].clone())
}

/// A patched built-in as Luma defines it now: its one mode, and no
/// channels. A built-in is code, not a file the row names, so a row written
/// under an earlier definition (a hazer once patched as a `2ch` DMX
/// machine) reads as today's rather than leaving its venue unreadable.
pub(crate) fn settle(fixture: &mut PatchedFixture) {
    if let Some(built_in) = ALL.iter().find(|b| b.path == fixture.fixture_path) {
        fixture.mode_name = built_in.mode.into();
        fixture.num_channels = 0;
        if fixture.patch != Patch::Unpatched {
            fixture.patch = Patch::NotDmx;
        }
    }
}

impl BuiltIn {
    fn definition(&self) -> FixtureDefinition {
        let [width, height, depth] = self.size_mm;
        FixtureDefinition {
            manufacturer: self.manufacturer.into(),
            model: self.model.into(),
            type_: self.kind.into(),
            channels: Vec::new(),
            modes: vec![Mode {
                name: self.mode.into(),
                channels: Vec::new(),
                heads: Vec::new(),
            }],
            physical: Some(Physical {
                dimensions: Some(Dimensions {
                    weight: 0.,
                    width,
                    height,
                    depth,
                }),
                layout: None,
                bulb: self.lamp.map(|(lumens, _)| Bulb {
                    type_: None,
                    lumens: None,
                    output_lumens: Some(lumens),
                    colour_temperature: None,
                }),
                lens: self.lamp.map(|(_, beam)| Lens {
                    name: None,
                    degrees_min: Some(beam),
                    degrees_max: Some(beam),
                }),
                focus: None,
                technical: None,
            }),
            library: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::fixtures::Drive;

    /// A built-in has no channels, so nothing but its drive can say what
    /// plays it: each has one that is not DMX, and a mode to be patched in.
    #[test]
    fn a_built_in_is_driven_by_something_other_than_dmx() {
        for path in PATHS {
            let definition = definition(path).expect(path);
            assert_ne!(definition.drive(), Drive::Dmx, "{path}");
            assert!(definition.channels.is_empty(), "{path}");
            assert_eq!(definition.modes.len(), 1, "{path}");
        }
        assert_eq!(
            definition(LASER_PROJECTOR_PATH).unwrap().drive(),
            Drive::Laser
        );
        assert_eq!(definition(HUE_LIGHT_PATH).unwrap().drive(), Drive::Hue);
        assert_eq!(definition(HAZER_PATH).unwrap().drive(), Drive::Haze);
        assert!(definition("builtin:nothing").is_none());
    }
}
