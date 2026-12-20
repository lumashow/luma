//! Modes a fixture needs an address for each DMX break of, from a file to the
//! definition a patch sends.

use luma_fixture::control::Attr;
use luma_scene::patch::{Address, Block, BlockId, Blocks, Footprint};

use super::models::{glb, grey};
use super::*;

/// A wash beside two pixels of narrower optics that a reference each places,
/// and that draw one model. `channels` are each `(break, offset, geometry,
/// attribute)`.
fn file_of(modes: &[(&str, &[(u32, usize, &str, &str)])]) -> Vec<u8> {
    let modes: String = modes
        .iter()
        .map(|(name, channels)| {
            let channels: String = channels
                .iter()
                .map(|(number, offset, geometry, attribute)| {
                    format!(
                        r#"<DMXChannel DMXBreak="{number}" Offset="{offset}" Geometry="{geometry}"><LogicalChannel Attribute="{attribute}"><ChannelFunction Attribute="{attribute}" Default="0/1"/></LogicalChannel></DMXChannel>"#
                    )
                })
                .collect();
            mode(name, &channels)
        })
        .collect();
    let pixel = |name: &str, x: f32, offset: usize| {
        format!(
            r#"<GeometryReference Name="{name}" Geometry="Pixel" Position="{{1,0,0,{x}}}{{0,1,0,0}}{{0,0,1,0}}{{0,0,0,1}}"><Break DMXBreak="1" DMXOffset="1"/><Break DMXBreak="2" DMXOffset="{offset}"/></GeometryReference>"#
        )
    };
    let xml = format!(
        r#"<GDTF DataVersion="1.2"><FixtureType Name="Plate" Manufacturer="Synthetic">
<Models><Model Name="Box" File="box"/></Models><Geometries><Geometry Name="Base">
<Beam Name="Wash" BeamAngle="60" LuminousFlux="5000"/>{}{}</Geometry>
<Beam Name="Pixel" Model="Box" BeamAngle="10" LuminousFlux="1000"/></Geometries><DMXModes>{modes}</DMXModes></FixtureType></GDTF>"#,
        pixel("Left", -0.2, 301),
        pixel("Right", 0.2, 1),
    );
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in [
        ("description.xml", xml.into_bytes()),
        ("models/gltf/box.glb", glb(&grey(0.5), 1)),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(&bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// Break 1 ends at 400 and break 2 at 301, so the two are past a universe.
const WIDE: &[(u32, usize, &str, &str)] = &[
    (1, 1, "Base", "Dimmer"),
    (1, 400, "Wash", "ColorAdd_R"),
    (2, 1, "Pixel", "ColorAdd_R"),
];

/// `Wide`, of 400 channels and 301; `Plain`, of one; and `Stray`, of one and
/// seven with none in the break between them, which Luma cannot light.
pub(crate) fn wide_file() -> Vec<u8> {
    let plain: &[_] = &[(1, 1, "Base", "Dimmer")];
    let stray: &[_] = &[(1, 1, "Base", "Dimmer"), (3, 7, "Wash", "Pan")];
    file_of(&[("Wide", WIDE), ("Plain", plain), ("Stray", stray)])
}

/// `Shared`, at one address, whose dimmer has a slot of its tilt: nine channels
/// that Luma cannot light and that say nothing certain of their break.
pub(crate) fn shared_slot_file() -> Vec<u8> {
    let channels = CHANNELS.replace(r#"Offset="6,7""#, r#"Offset="4,5""#);
    packed(&mode("Shared", &channels))
}

fn wide() -> FixtureDefinition {
    let mut file = File::read_breaks(&wide_file()).unwrap();
    definition(&mut file, "plate", "Wide").unwrap()
}

fn import(def: &FixtureDefinition) -> &Import {
    def.library.as_ref().unwrap().import.as_ref().unwrap()
}

#[test]
fn a_mode_of_two_breaks_is_one_definition_with_an_address_for_each() {
    let def = wide();
    let breaks = &import(&def).breaks;
    let blocks: Vec<Block> = breaks
        .as_slice()
        .iter()
        .map(|b| Block {
            id: BlockId::new("light", b.patch()),
            channels: b.footprint.try_into().unwrap(),
            address: Address::Unset,
        })
        .collect();
    let blocks: Vec<_> = blocks
        .iter()
        .map(|b| (b.id.dmx_break, b.channels))
        .collect();
    assert_eq!(blocks, [(0, 400), (1, 301)]);
    assert_eq!(def.modes[0].channels.len(), 701);

    // Every red by the beam it lights: which break, and where in it.
    let built = &def.library.as_ref().unwrap().built;
    let mut reds = Vec::new();
    for (cell, head) in def.modes[0].heads.iter().enumerate() {
        for &number in &head.channels {
            let byte = def.channels[number as usize].lowered.as_ref().unwrap();
            assert_eq!(byte.param.attr, Attr::Red);
            let beam = built.nodes[built.heads[cell].node].name.as_str();
            reds.push((beam, breaks.locate(number as usize).unwrap()));
        }
    }
    reds.sort_unstable();
    assert_eq!(
        reds,
        [("Left", (2, 300)), ("Right", (2, 0)), ("Wash", (1, 399))]
    );
    assert!(def.library.as_ref().unwrap().light["Wide"].lights());
}

#[test]
fn every_beam_keeps_its_optics_and_every_reference_its_model() {
    let def = wide();
    let import = import(&def);
    let built = &def.library.as_ref().unwrap().built;
    for (beam, head) in import.drawn.beams.iter().zip(&built.heads) {
        let wash = built.nodes[head.node].name == "Wash";
        assert_eq!(beam.beam_angle, if wash { 60.0 } else { 10.0 });
    }
    assert_eq!(import.drawn.beams.len(), built.heads.len());
    let physical = def.physical.as_ref().unwrap();
    let lens = physical.lens.as_ref().unwrap();
    assert_eq!(
        (lens.degrees_min, lens.degrees_max),
        (Some(10.0), Some(60.0))
    );
    let bulb = physical.bulb.as_ref().unwrap();
    assert_eq!(bulb.output_lumens, Some(7000.0));

    let [a, b] = &import.drawn.models[..] else {
        panic!("{:?}", import.drawn);
    };
    assert!(Arc::ptr_eq(&a.glb, &b.glb));
    let mut on = [a, b].map(|m| built.nodes[m.node].name.as_str());
    on.sort_unstable();
    assert_eq!(on, ["Left", "Right"]);
}

mod optics {
    use luma_render::frame::FixtureCone;
    use luma_scene::definition::{Beam, Definition};
    use luma_scene::luminaire::{profile_solid_angle, LUMENS_PER_UNIT};

    use super::super::models::frame;
    use super::*;

    /// What the stage is given of [`wide`], each beam through `change`.
    fn wide_with(change: impl FnMut(Beam) -> Option<Beam>) -> Definition {
        let mut def = Definition::from(&wide());
        let drawn = def.imported.as_ref().unwrap();
        def.imported = Some(Arc::new(Imported {
            base_plate: drawn.base_plate,
            turned: drawn.turned.clone(),
            models: Vec::new(),
            beams: drawn.beams.iter().copied().filter_map(change).collect(),
        }));
        def
    }

    /// Lumens, and degrees across at half of the peak and where the light ends.
    fn light(cone: &FixtureCone) -> [f32; 3] {
        let across = |cos: f32| 2.0 * cos.acos().to_degrees();
        let solid_angle = profile_solid_angle(cone.cos_beam, cone.cos_field);
        [
            cone.intensity * solid_angle * LUMENS_PER_UNIT,
            across(cone.cos_beam),
            across(cone.cos_field),
        ]
    }

    /// The wash's light and the two pixels'.
    fn lights(def: Definition) -> [[f32; 3]; 3] {
        let built = def.built.clone().unwrap();
        let cones = frame(def, [0.0; 2], 3).fixture_cones;
        assert_eq!(cones.len(), 3);
        ["Wash", "Left", "Right"].map(|name| {
            let is = |head: &luma_fixture::Head| built.nodes[head.node].name == name;
            light(&cones[built.heads.iter().position(is).unwrap()])
        })
    }

    #[test]
    fn beams_that_differ_each_light_by_their_own_optics() {
        let close = |got: [f32; 3], want: [f32; 3]| {
            let near = |(a, b): (&f32, &f32)| (a - b).abs() < 1e-2 * b;
            assert!(got.iter().zip(&want).all(near), "{got:?} for {want:?}");
        };
        // The file leaves every field at 25 degrees, which the wash's beam is
        // already wider than.
        let [wash, left, right] = lights((&wide()).into());
        close(wash, [5000.0, 60.0, 120.0]);
        close(left, [1000.0, 10.0, 25.0]);
        close(right, left);

        // A pixel nobody measured has its share of what its class puts out, and
        // takes nothing from the beam that was measured.
        let [wash, left, right] = lights(wide_with(|mut beam| {
            if beam.beam_angle < 60.0 {
                beam.lumens = 0.0;
            }
            Some(beam)
        }));
        close(wash, [5000.0, 60.0, 120.0]);
        assert!(left[0] > 0.0);
        close(right, left);

        // One beam lit is that beam, not the fixture's light in one beam.
        let alone = frame((&wide()).into(), [0.0; 2], 1).fixture_cones;
        assert_eq!(alone.len(), 1);
        assert!(light(&alone[0])[0] < 5001.0);
    }

    /// Beams alike are the whole fixture's, as of a file that says nothing more of
    /// them than its definition does.
    #[test]
    fn beams_that_are_alike_light_as_the_definition_says() {
        let alike = wide_with(|mut beam| {
            (beam.beam_angle, beam.field_angle) = (10.0, 11.0);
            beam.lumens = 1000.0;
            Some(beam)
        });
        let cones = |def| format!("{:?}", frame(def, [0.0; 2], 3).fixture_cones);
        assert_eq!(cones(alike), cones(wide_with(|_| None)));
    }
}

/// A caller with one address has the definitions it always had, and the same
/// ones whichever way the file is read.
#[test]
fn only_a_caller_that_patches_every_break_is_given_a_mode_of_several() {
    let plain: &[_] = &[(1, 1, "Base", "Dimmer")];
    let stray: &[_] = &[(1, 1, "Base", "Dimmer"), (3, 7, "Wash", "Pan")];
    let bytes = file_of(&[("Wide", WIDE), ("Stray", stray), ("Plain", plain)]);
    let mut single = File::read(&bytes).unwrap();
    for mode in ["Wide", "Stray", "Plain"] {
        assert!(definition(&mut single, "plate", mode).is_err(), "{mode}");
        assert_eq!(single.mode(mode).unwrap().footprint, None);
    }
    // A mode Luma cannot drive still says what its addresses have to hold.
    let mut every = File::read_breaks(&bytes).unwrap();
    assert!(definition(&mut every, "plate", "Stray").is_err());
    let breaks = every.mode("Stray").unwrap().breaks.as_ref().unwrap();
    let spans = breaks.as_slice().iter().map(|b| (b.patch(), b.footprint));
    assert_eq!(spans.collect::<Vec<_>>(), [(0, 1), (2, 7)]);

    let head = imported_par();
    let [old, new] = [File::read, File::read_breaks]
        .map(|read| definition(&mut read(&head).unwrap(), "par", "Dim").unwrap());
    for def in [&old, &new] {
        let spans = import(def).breaks.as_slice().to_vec();
        assert_eq!((spans.len(), spans[0].footprint), (1, 4));
    }
    assert_eq!(format!("{:?}", old.modes), format!("{:?}", new.modes));
    assert_eq!(format!("{:?}", old.channels), format!("{:?}", new.channels));
    assert_eq!(old.library.unwrap().built, new.library.unwrap().built);
}

fn imported_par() -> Vec<u8> {
    crate::fixtures::imported::test_file("Par", &[("Dim", 4)])
}

/// `def` with each `(number, universe, address, channels)` patched.
fn patched_at(def: &FixtureDefinition, blocks: &[(u32, u16, u16, u16)]) -> PatchedFixture {
    let blocks = blocks.iter().map(|&(number, universe, address, channels)| {
        let at = Footprint::new(universe, address, channels).unwrap();
        (number, at)
    });
    let source = def.library.as_ref().unwrap();
    PatchedFixture {
        patch: crate::models::fixtures::Patch::At(Blocks::new(blocks.collect()).unwrap()),
        num_channels: def.modes[0].channels.len() as i64,
        mode_name: def.modes[0].name.clone(),
        fixture_path: source.id.clone(),
        ..patched(&dim(), 1)
    }
}

/// A light of four channels at one address.
fn dim() -> FixtureDefinition {
    definition(&mut File::read(&imported_par()).unwrap(), "par", "Dim").unwrap()
}

type Frame = HashMap<i64, [u8; 512]>;

/// What each of `lights` is sent, asked for its primitive.
fn sent(
    lights: &[(&PatchedFixture, &FixtureDefinition, PrimitiveState)],
    previous: Option<&Frame>,
) -> Frame {
    let (mut fixtures, mut definitions, mut primitives) =
        (Vec::new(), HashMap::new(), HashMap::new());
    for (n, (row, def, asked)) in lights.iter().enumerate() {
        let id = format!("light {n}");
        primitives.insert(id.clone(), asked.clone());
        definitions.insert(row.fixture_path.clone(), (*def).clone());
        fixtures.push(PatchedFixture {
            id,
            ..(*row).clone()
        });
    }
    let state = UniverseState {
        primitives,
        lasers: Vec::new(),
    };
    generate_dmx(&state, &fixtures, &definitions, previous, 1.0, 0.0)
}

/// The slots, from 0, that are not zero.
fn lit(frame: &Frame) -> Vec<(i64, usize)> {
    let mut lit: Vec<_> = frame
        .iter()
        .flat_map(|(&universe, slots)| {
            (0..512)
                .filter(|&slot| slots[slot] > 0)
                .map(move |slot| (universe, slot))
        })
        .collect();
    lit.sort_unstable();
    lit
}

#[test]
fn every_break_is_sent_from_its_own_address() {
    let def = wide();
    let full = || white(1.0, [0.0; 2]);
    // Its dimmer and the wash's red, then the red of each pixel.
    let both = patched_at(&def, &[(0, 1, 101, 400), (1, 2, 212, 301)]);
    assert_eq!(
        lit(&sent(&[(&both, &def, full())], None)),
        [(1, 100), (1, 499), (2, 211), (2, 511)]
    );
    let second = patched_at(&def, &[(1, 7, 1, 301)]);
    let frame = sent(&[(&second, &def, full())], None);
    assert_eq!(lit(&frame), [(7, 0), (7, 300)]);
    assert_eq!(frame.len(), 1, "nothing is sent for the break left out");
}

/// `CHANNELS` without its zoom, pan in one break and tilt and dimmer in two
/// others. No channel is in break 3.
fn split() -> FixtureDefinition {
    let channels = CHANNELS
        .replace(r#"Offset="2,4""#, r#"DMXBreak="2" Offset="2,4""#)
        .replace(r#"Offset="6,7""#, r#"DMXBreak="4" Offset="6,7""#);
    let (channels, _zoom) = channels.split_once(r#"<DMXChannel Offset="8,9""#).unwrap();
    let mut file = File::read_breaks(&packed(&mode("Split", channels))).unwrap();
    definition(&mut file, "split", "Split").unwrap()
}

/// The oracle is the same head at one address: each pair of bytes is the same
/// from wherever its break is.
#[test]
fn a_head_of_several_breaks_moves_as_the_same_head_at_one_address() {
    let (one, def) = (read(CHANNELS), split());
    // Apart, one behind the other in one universe, and out of order.
    for at in [
        [(1, 510), (2, 509), (9, 506)],
        [(3, 1), (3, 4), (3, 8)],
        [(3, 200), (4, 1), (3, 100)],
    ] {
        let [(pan_u, pan), (tilt_u, tilt), (dim_u, dim)] = at;
        let blocks = [(0, pan_u, pan, 3), (1, tilt_u, tilt, 4), (3, dim_u, dim, 7)];
        for invert in [[false, false], [true, false], [false, true], [true, true]] {
            let row = PatchedFixture {
                invert_pan: invert[0],
                invert_tilt: invert[1],
                ..patched_at(&def, &blocks)
            };
            let pair =
                |frame: &Frame, (universe, address): (u16, u16), coarse: usize, fine: usize| {
                    let slots = &frame[&i64::from(universe)][usize::from(address) - 1..];
                    u16::from_be_bytes([slots[coarse - 1], slots[fine - 1]])
                };
            let axes = |frame: &Frame| [pair(frame, at[0], 1, 3), pair(frame, at[1], 2, 4)];
            let asked = [33.3, -44.4];
            let frame = sent(&[(&row, &def, white(0.7, asked))], None);
            let same = send_inverted(&one, ADDRESS, invert, asked, None);
            assert_eq!(axes(&frame), [word(&same, 1, 3), word(&same, 2, 4)]);
            let dimmer = word(&send(&one, white(0.7, asked)), 6, 7);
            assert_eq!(pair(&frame, at[2], 6, 7), dimmer);

            // An angle nobody asks for holds what its own universe was sent.
            let hold = white(1.0, [f32::NAN; 2]);
            let held = sent(&[(&row, &def, hold)], Some(&frame));
            assert_eq!(axes(&held), axes(&frame));
            assert_ne!(pair(&held, at[2], 6, 7), dimmer);
        }
    }
}

/// An app that knows one address can change the mode and leave the addresses.
#[test]
fn addresses_of_another_mode_send_nothing_to_any_light() {
    let (def, neighbour) = (wide(), dim());
    let next = patched(&neighbour, 401);
    let full = || white(1.0, [0.0; 2]);
    let alone = sent(&[(&next, &neighbour, full())], None);
    assert_eq!(lit(&alone), [(1, 400)]);

    let whole = patched_at(&def, &[(0, 1, 1, 400), (1, 2, 1, 301)]);
    let total = |row: &PatchedFixture, num_channels| PatchedFixture {
        num_channels,
        ..row.clone()
    };
    let one_address = patched_at(&def, &[(0, 1, 1, 400)]);
    let stale = PatchedFixture {
        mode_name: neighbour.modes[0].name.clone(),
        fixture_path: neighbour.library.as_ref().unwrap().id.clone(),
        ..total(&whole, 4)
    };
    for (what, row, def) in [
        ("another width", patched_at(&def, &[(0, 1, 1, 399)]), &def),
        (
            "widths of each other",
            patched_at(&def, &[(0, 1, 1, 301), (1, 2, 1, 400)]),
            &def,
        ),
        (
            "a break the mode lacks",
            patched_at(&def, &[(0, 1, 1, 400), (2, 2, 1, 301)]),
            &def,
        ),
        ("fewer channels", total(&whole, 700), &def),
        ("more channels", total(&whole, 702), &def),
        ("one address for two breaks", total(&one_address, 400), &def),
        ("a mode of one address", stale, &neighbour),
    ] {
        let frame = sent(&[(&row, def, full()), (&next, &neighbour, full())], None);
        assert_eq!(lit(&frame), lit(&alone), "{what}");
    }
    // Its universes are sent dark, so that no device holds its last look.
    let fewer = total(&whole, 700);
    assert!(sent(&[(&fewer, &def, full())], None).contains_key(&2));
}

/// An old patch can still name a definition that has grown. Its extra
/// channels must never overwrite the next fixture.
#[test]
fn a_wider_definition_cannot_write_past_its_single_address_patch() {
    let (def, neighbour) = (read(CHANNELS), dim());
    let next = patched(&neighbour, 6);
    let lit_next = || (&next, &neighbour, white(0.4, [0.0; 2]));
    let alone = sent(&[lit_next()], None);
    assert!(alone[&1][5] > 0);
    let row = PatchedFixture {
        num_channels: 5,
        patch: Footprint::new(1, 1, 5).unwrap().into(),
        ..patched(&def, 1)
    };
    let frame = sent(&[lit_next(), (&row, &def, white(1.0, [0.0; 2]))], None);
    assert_eq!(&frame[&1][5..], &alone[&1][5..]);
}
