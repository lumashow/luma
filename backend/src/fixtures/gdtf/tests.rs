//! An invented head, written here, through the whole of what sends it: file,
//! lowering, [`generate_dmx`]. The bytes are then read back by the file's own
//! numbers, with nothing of Luma's.

use std::collections::HashMap;
use std::io::{Cursor, Write};

use fixture_kinematics::{beam_ray, Articulation, FixtureGeometry, Mount};
use glam::{DMat4, DVec3, Mat3};
use luma_scene::{coords, library};
use zip::write::SimpleFileOptions;

use super::*;
use crate::fixtures::engine::generate_dmx;
use crate::models::fixtures::PatchedFixture;
use crate::models::universe::{PrimitiveState, UniverseState};

mod models;

const YOKE: DVec3 = DVec3::new(0.0, 0.0, -0.1);
const HEAD: DVec3 = DVec3::new(0.0, 0.0, -0.3);
const LENS: DVec3 = DVec3::new(0.02, 0.03, -0.2);

/// Pan on 1 and 3, tilt on 2 and 4 (coarse, fine), dimmer on 6 and 7, and a
/// zoom Luma holds on 8 and 9. Nothing claims 5.
const CHANNELS: &str = r#"
<DMXChannel Offset="1,3" Geometry="Yoke"><LogicalChannel Attribute="Pan"><ChannelFunction Attribute="Pan" Default="32768/2" PhysicalFrom="-270" PhysicalTo="270"/></LogicalChannel></DMXChannel>
<DMXChannel Offset="2,4" Geometry="Head"><LogicalChannel Attribute="Tilt"><ChannelFunction Attribute="Tilt" Default="32768/2" PhysicalFrom="-130" PhysicalTo="130"/></LogicalChannel></DMXChannel>
<DMXChannel Offset="6,7" Geometry="Beam"><LogicalChannel Attribute="Dimmer"><ChannelFunction Attribute="Dimmer" Default="0/1" PhysicalFrom="0" PhysicalTo="1"/></LogicalChannel></DMXChannel>
<DMXChannel Offset="8,9" Geometry="Beam"><LogicalChannel Attribute="Zoom"><ChannelFunction Attribute="Zoom" Default="4660/2" PhysicalFrom="5" PhysicalTo="50"/></LogicalChannel></DMXChannel>"#;
const FOOTPRINT: usize = 9;

fn mode(name: &str, channels: &str) -> String {
    format!(
        r#"<DMXMode Name="{name}" Geometry="Base"><DMXChannels>{channels}</DMXChannels></DMXMode>"#
    )
}

fn file(modes: &str) -> File {
    let at = |p: DVec3| {
        format!(
            "{{1,0,0,{}}}{{0,1,0,{}}}{{0,0,1,{}}}{{0,0,0,1}}",
            p.x, p.y, p.z
        )
    };
    let xml = format!(
        r#"<GDTF DataVersion="1.2"><FixtureType Name="Probe" Manufacturer="Synthetic"><Geometries>
<Geometry Name="Base"><Axis Name="Yoke" Position="{}"><Axis Name="Head" Position="{}">
<Beam Name="Beam" Position="{}" BeamAngle="12" FieldAngle="14" LuminousFlux="9000"/>
</Axis></Axis></Geometry></Geometries><DMXModes>{modes}</DMXModes></FixtureType></GDTF>"#,
        at(YOKE),
        at(HEAD),
        at(LENS)
    );
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("description.xml", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(xml.as_bytes()).unwrap();
    File::read(&zip.finish().unwrap().into_inner()).unwrap()
}

fn read(channels: &str) -> FixtureDefinition {
    definition(&mut file(&mode("Standard", channels)), "file", "Standard").unwrap()
}

/// `def` patched at `address` of universe 1, under its own id.
fn patched(def: &FixtureDefinition, address: i64) -> PatchedFixture {
    let id = def.library.as_ref().unwrap().id.clone();
    PatchedFixture {
        id: id.clone(),
        uid: None,
        venue_id: "v".into(),
        universe: 1,
        address,
        num_channels: def.modes[0].channels.len() as i64,
        manufacturer: def.manufacturer.clone(),
        model: def.model.clone(),
        mode_name: def.modes[0].name.clone(),
        fixture_path: id,
        label: None,
        address_pinned: false,
    }
}

fn white(dimmer: f32, position: [f32; 2]) -> PrimitiveState {
    PrimitiveState {
        dimmer,
        color: luma_patterns::color_space::from_linear_srgb([1.0; 3]).map(|v| v as f32),
        strobe: 0.0,
        position,
        speed: 0.0,
        aim: None,
    }
}

/// The universe the engine sends for each of `heads` asked for its primitive.
fn send_all(
    heads: &[(&FixtureDefinition, i64, PrimitiveState)],
    grand_master: f32,
    previous: Option<[u8; 512]>,
) -> [u8; 512] {
    let fixtures: Vec<PatchedFixture> = heads.iter().map(|(d, at, _)| patched(d, *at)).collect();
    let state = UniverseState {
        primitives: fixtures
            .iter()
            .zip(heads)
            .map(|(f, (_, _, p))| (f.id.clone(), p.clone()))
            .collect(),
        lasers: Vec::new(),
    };
    let definitions: HashMap<String, FixtureDefinition> = fixtures
        .iter()
        .zip(heads)
        .map(|(f, (d, _, _))| (f.fixture_path.clone(), (*d).clone()))
        .collect();
    let previous = previous.map(|frame| HashMap::from([(1, frame)]));
    generate_dmx(
        &state,
        &fixtures,
        &definitions,
        previous.as_ref(),
        grand_master,
        0.0,
    )[&1]
}

const ADDRESS: usize = 101;

fn send(def: &FixtureDefinition, primitive: PrimitiveState) -> [u8; 512] {
    send_all(&[(def, ADDRESS as i64, primitive)], 1.0, None)
}

/// The 16-bit value at two of the fixture's one-based offsets.
fn word(frame: &[u8; 512], coarse: usize, fine: usize) -> u16 {
    let at = |offset: usize| frame[ADDRESS - 1 + offset - 1];
    u16::from_be_bytes([at(coarse), at(fine)])
}

fn along(value: u16, [from, to]: [f64; 2]) -> f64 {
    from + (to - from) * f64::from(value) / 65535.0
}

/// Asked to aim, the engine sends bytes that, by the file's own offsets,
/// physical ends and axes, put the lens and the beam where Luma has them.
#[test]
fn the_bytes_turn_the_head_to_where_luma_aims_it() {
    let backwards = CHANNELS
        .replace(
            r#"PhysicalFrom="-270" PhysicalTo="270""#,
            r#"PhysicalFrom="270" PhysicalTo="-270""#,
        )
        .replace(
            r#"PhysicalFrom="-130" PhysicalTo="130""#,
            r#"PhysicalFrom="130" PhysicalTo="-130""#,
        );
    for (channels, pan_ends, tilt_ends) in [
        (CHANNELS, [-270.0, 270.0], [-130.0, 130.0]),
        (&backwards, [270.0, -270.0], [130.0, -130.0]),
    ] {
        let def = read(channels);
        let built = &def.library.as_ref().unwrap().built;
        let cells = library::cell_centres(built)
            .into_iter()
            .map(coords::three_from_data)
            .collect();
        let geometry = FixtureGeometry::unauthored(cells);
        // Hung straight, with the tilt pivot at the origin.
        let mount = Mount::from_frame(Vec3::ZERO, Mat3::IDENTITY);
        for pan in [-270.0, -123.45, 0.0, 0.1, 88.8, 270.0] {
            for tilt in [-130.0, -20.2, 0.0, 45.6, 130.0] {
                let frame = send(&def, white(1.0, [pan, tilt]));
                let turn = along(word(&frame, 1, 3), pan_ends).to_radians();
                let lean = along(word(&frame, 2, 4), tilt_ends).to_radians();
                let lens = DMat4::from_rotation_z(turn)
                    * DMat4::from_translation(HEAD)
                    * DMat4::from_rotation_x(lean)
                    * DMat4::from_translation(LENS);
                // GDTF's (x, y, z), from its tilt pivot, as data space.
                let data = |v: DVec3| coords::three_from_data(DVec3::new(v.x, v.z, -v.y).as_vec3());
                let ray = beam_ray(&geometry, &mount, &Articulation::from_degrees(pan, tilt), 0);
                let at = data(lens.w_axis.truncate() - HEAD);
                let beam = data(-lens.z_axis.truncate());
                assert!(
                    ray.origin.distance(at) < 1e-4 && ray.direction.distance(beam) < 2e-4,
                    "{pan}/{tilt}: {ray:?} for {at} {beam}"
                );
            }
        }
    }
}

#[test]
fn only_the_heads_own_slots_are_written_and_a_held_channel_keeps_its_default() {
    let def = read(CHANNELS);
    let frame = send(&def, white(1.0, [270.0, 130.0]));
    assert_eq!(word(&frame, 8, 9), 0x1234, "the zoom's default");
    assert_eq!(frame[ADDRESS - 1 + 4], 0, "the slot nothing claims");
    let own = ADDRESS - 1..ADDRESS - 1 + FOOTPRINT;
    for (slot, byte) in frame.iter().enumerate() {
        assert!(own.contains(&slot) || *byte == 0, "slot {slot} is {byte}");
    }
    // A dark, parked head holds the same default.
    let dark = send(&def, white(0.0, [0.0, 0.0]));
    assert_eq!(word(&dark, 8, 9), 0x1234);
    assert_eq!(word(&dark, 6, 7), 0);
}

#[test]
fn the_dimmer_follows_intensity_and_the_grand_master_to_its_fine_byte() {
    let def = read(CHANNELS);
    let level = |dimmer: f32, grand_master: f32| {
        let frame = send_all(
            &[(&def, ADDRESS as i64, white(dimmer, [0.0; 2]))],
            grand_master,
            None,
        );
        f64::from(word(&frame, 6, 7)) / 65535.0
    };
    for (dimmer, master) in [(1.0, 1.0), (0.5, 1.0), (0.123, 1.0), (0.5, 0.5), (1.0, 0.0)] {
        let want = f64::from(dimmer) * f64::from(master);
        let got = level(dimmer, master);
        assert!((got - want).abs() < 2e-4, "{dimmer} at {master}: {got}");
    }
    assert_eq!(level(7.0, 1.0), 1.0, "past full is full");
    assert_eq!(level(-1.0, 1.0), 0.0);
}

/// A head with no dimmer of its own dims by its colours. Its cyan is one Luma
/// does not mix with, so it is sent as dark whatever the file rests it at.
#[test]
fn a_head_without_a_dimmer_is_dimmed_by_its_emitters() {
    let colour = |offset: usize, attribute: &str| {
        format!(
            r#"<DMXChannel Offset="{offset}" Geometry="Beam"><LogicalChannel Attribute="{attribute}"><ChannelFunction Attribute="{attribute}" Default="0/1"/></LogicalChannel></DMXChannel>"#
        )
    };
    let aim = CHANNELS.split("<DMXChannel Offset=\"6,7\"").next().unwrap();
    let def = read(
        &(aim.to_string()
            + &colour(6, "ColorAdd_R")
            + &colour(7, "ColorAdd_G")
            + &colour(8, "ColorAdd_B")
            + &colour(9, "ColorAdd_C").replace("0/1", "255/1")),
    );
    let rgb = |dimmer: f32| {
        let frame = send(&def, white(dimmer, [0.0; 2]));
        assert_eq!(frame[ADDRESS - 1 + 8], 0, "cyan at {dimmer}");
        [6, 7, 8].map(|offset| i32::from(frame[ADDRESS - 1 + offset - 1]))
    };
    let (full, half) = (rgb(1.0), rgb(0.5));
    assert!(full.iter().all(|&v| v >= 254), "{full:?}");
    assert!(half.iter().all(|&v| (v - 128).abs() <= 1), "{half:?}");
}

/// The file's default is closed, where a held shutter would keep a lit head
/// dark.
#[test]
fn a_lit_head_opens_its_shutter_and_strobes_by_it() {
    let shutter = r#"<DMXChannel Offset="5" Geometry="Beam"><LogicalChannel Attribute="Shutter1">
<ChannelFunction Attribute="Shutter1" DMXFrom="0/1" Default="0/1" PhysicalFrom="0" PhysicalTo="0"/>
<ChannelFunction Attribute="Shutter1" DMXFrom="20/1" PhysicalFrom="1" PhysicalTo="1"/>
<ChannelFunction Attribute="Shutter1Strobe" DMXFrom="40/1" RATE/>
</LogicalChannel></DMXChannel>"#;
    for rate in [r#"PhysicalFrom="1" PhysicalTo="20""#, ""] {
        let shutter = shutter.replace("RATE", rate);
        let def = read(&(CHANNELS.to_string() + &shutter));
        let sent = |strobe: f32| {
            let asked = PrimitiveState {
                strobe,
                ..white(1.0, [0.0; 2])
            };
            let frame = send(&def, asked);
            assert_eq!(word(&frame, 6, 7), u16::MAX, "the dimmer does not flash");
            frame[ADDRESS - 1 + 4]
        };
        assert!((20..40).contains(&sent(0.0)));
        assert!(40 <= sent(0.2) && sent(0.2) < sent(0.8));
    }
}

/// Nothing says where a channel that closes, dims and opens is dark or full
/// but its default, and held open it would be lit at any dimmer or master.
#[test]
fn a_channel_that_is_shutter_and_dimmer_keeps_its_default() {
    let both = r#"<DMXChannel Offset="5" Geometry="Beam"><LogicalChannel Attribute="Shutter1">
<ChannelFunction Attribute="Shutter1" DMXFrom="0/1" Default="3/1" PhysicalFrom="0" PhysicalTo="0"/>
<ChannelFunction Attribute="Dimmer" DMXFrom="8/1"/>
<ChannelFunction Attribute="Shutter1Strobe" DMXFrom="135/1" PhysicalFrom="1" PhysicalTo="20"/>
<ChannelFunction Attribute="Shutter1" DMXFrom="240/1" PhysicalFrom="1" PhysicalTo="1"/>
</LogicalChannel></DMXChannel>"#;
    let def = read(&(CHANNELS.to_string() + both));
    for (dimmer, master) in [(0.0, 1.0), (1.0, 0.0), (1.0, 1.0)] {
        let head = (&def, ADDRESS as i64, white(dimmer, [0.0; 2]));
        assert_eq!(send_all(&[head], master, None)[ADDRESS - 1 + 4], 3);
    }
}

/// A shutter with no strobe Luma can ask for stays open, and the dimmer
/// flashes the light.
#[test]
fn a_shutter_with_no_strobe_to_ask_for_leaves_it_to_the_dimmer() {
    let shutter = r#"<DMXChannel Offset="5" Geometry="Beam"><LogicalChannel Attribute="Shutter1">
<ChannelFunction Attribute="Shutter1" DMXFrom="0/1" Default="0/1" PhysicalFrom="1" PhysicalTo="1"/>
<ChannelFunction Attribute="Shutter1StrobePulse" DMXFrom="16/1"/>
</LogicalChannel></DMXChannel>"#;
    let def = read(&(CHANNELS.to_string() + shutter));
    let universe = |t: f64| {
        let fixture = patched(&def, ADDRESS as i64);
        let asked = PrimitiveState {
            strobe: 0.5,
            ..white(1.0, [0.0; 2])
        };
        let state = UniverseState {
            primitives: HashMap::from([(fixture.id.clone(), asked)]),
            lasers: Vec::new(),
        };
        let definitions = HashMap::from([(fixture.fixture_path.clone(), def.clone())]);
        generate_dmx(&state, &[fixture], &definitions, None, 1.0, t)[&1]
    };
    let frames: Vec<[u8; 512]> = (0..44).map(|n| universe(f64::from(n) / 44.0)).collect();
    let levels: Vec<u16> = frames.iter().map(|f| word(f, 6, 7)).collect();
    assert!(
        levels.contains(&0) && levels.contains(&u16::MAX),
        "{levels:?}"
    );
    assert!(frames.iter().all(|f| f[ADDRESS - 1 + 4] < 16));
}

#[test]
fn an_angle_past_the_travel_stops_at_the_nearer_end() {
    let def = read(CHANNELS);
    let aim = |pan: f32, tilt: f32| {
        let frame = send(&def, white(1.0, [pan, tilt]));
        (word(&frame, 1, 3), word(&frame, 2, 4))
    };
    assert_eq!(aim(400.0, 200.0), aim(270.0, 130.0));
    assert_eq!(aim(-400.0, -200.0), aim(-270.0, -130.0));
    assert_eq!(aim(400.0, 0.0).0, u16::MAX);
    // GDTF leans the other way, so Luma's furthest tilt is its least value.
    assert_eq!(aim(0.0, 200.0).1, 0);
}

#[test]
fn an_angle_nobody_asks_for_is_left_where_it_was() {
    let def = read(CHANNELS);
    let before = send(&def, white(1.0, [33.0, 44.0]));
    let after = send_all(
        &[(&def, ADDRESS as i64, white(0.5, [f32::NAN, f32::NAN]))],
        1.0,
        Some(before),
    );
    for (coarse, fine) in [(1, 3), (2, 4)] {
        assert_eq!(word(&after, coarse, fine), word(&before, coarse, fine));
    }
    assert_ne!(word(&after, 6, 7), word(&before, 6, 7));
}

/// Two modes of one file are two definitions, and a rig can hold both.
#[test]
fn each_mode_is_its_own_fixture() {
    let short = CHANNELS
        .replace("\"1,3\"", "\"1\"")
        .replace("\"2,4\"", "\"2\"");
    let mut file = file(&(mode("Standard", CHANNELS) + &mode("Short", &short)));
    let mut read = |name: &str| definition(&mut file, "file", name).unwrap();
    let (standard, coarse) = (read("Standard"), read("Short"));
    let id = |d: &FixtureDefinition| d.library.as_ref().unwrap().id.clone();
    assert_ne!(id(&standard), id(&coarse));
    for (def, name) in [(&standard, "Standard"), (&coarse, "Short")] {
        let modes: Vec<&str> = def.modes.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(modes, [name]);
        assert!(def.supports_mode(name));
    }
    assert_ne!(
        id(&standard),
        id(&definition(&mut file, "another", "Standard").unwrap())
    );

    let aimed = white(1.0, [10.0, 0.0]);
    let frame = send_all(
        &[(&standard, 1, aimed.clone()), (&coarse, 201, aimed)],
        1.0,
        None,
    );
    // The same turn, with the fine byte on slot 3 only where the mode has it.
    assert_eq!(frame[0], frame[200]);
    assert_ne!(frame[2], 0);
    assert_eq!(frame[202], 0);
}

#[test]
fn the_definition_says_what_the_file_does() {
    let def = read(CHANNELS);
    assert_eq!(
        (def.manufacturer.as_str(), def.model.as_str()),
        ("Synthetic", "Probe")
    );
    assert_eq!(def.type_, "Moving Head");
    assert_eq!(def.moves(&def.modes[0]), [true, true]);
    assert_eq!(def.travel(), [[-270.0, 270.0], [-130.0, 130.0]]);
    let physical = def.physical.as_ref().unwrap();
    assert!(physical.dimensions.is_none(), "its housing is not read");
    assert_eq!(physical.bulb.as_ref().unwrap().output_lumens, Some(9000.0));
    let scene = luma_scene::definition::Definition::from(&def);
    assert_eq!(
        luma_scene::luminaire::beam_angle_deg(Some(&scene), None),
        12.0
    );
    assert!(scene.built.is_some());

    let import = def.library.as_ref().unwrap().import.as_ref().unwrap();
    assert!(import.drawn.base_plate.abs_diff_eq(Vec3::Y * 0.4, 1e-6));
    assert_eq!(import.beam.field_angle, 14.0);
    assert!(import.notes.contains(&Note::Held {
        attribute: "Zoom".into(),
        geometry: "Beam".into(),
        slots: vec![7, 8],
        value: 0x1234,
    }));
    assert!(import.notes.contains(&Note::Unassigned { slot: 4 }));
}

#[test]
fn a_mode_that_cannot_be_driven_is_an_error_that_says_why() {
    let modes = mode("Good", CHANNELS)
        + &mode("Twice", CHANNELS)
        + &mode("Twice", CHANNELS)
        + &mode(
            "Split",
            &CHANNELS.replace(r#"Offset="6,7""#, r#"DMXBreak="2" Offset="1""#),
        )
        + &mode(
            "Switched",
            &CHANNELS.replace(
                r#"<ChannelFunction Attribute="Pan""#,
                r#"<ChannelFunction Attribute="Pan" ModeMaster="Beam_Zoom""#,
            ),
        )
        + &mode("Still", &CHANNELS.replace("\"Tilt\"", "\"Focus1\""));
    let mut file = file(&modes);
    assert!(definition(&mut file, "file", "Good").is_ok());
    for (mode, why) in [
        ("Missing", "no mode"),
        ("Twice", "two modes"),
        ("Split", "break 2"),
        ("Switched", "depends on another channel"),
        ("Still", "no Tilt channel"),
    ] {
        let error = definition(&mut file, "file", mode).expect_err(mode);
        assert!(
            error.contains(why) && error.contains(mode),
            "{mode}: {error}"
        );
    }
}

/// A head that moves but whose light nothing drives is read, and is not
/// offered as one Luma can light.
#[test]
fn a_mode_with_no_light_to_drive_says_so() {
    let dark = read(&CHANNELS.replace("\"Dimmer\"", "\"DimmerCurve\""));
    assert!(!dark.supports_mode("Standard"));
    assert!(read(CHANNELS).supports_mode("Standard"));
}

#[test]
fn two_fixed_rgb_beams_follow_their_own_cells_and_the_shared_master() {
    let mut channels = String::from(
        r#"<DMXChannel Offset="1" Geometry="Base"><LogicalChannel Attribute="Dimmer"><ChannelFunction Attribute="Dimmer"/></LogicalChannel></DMXChannel>"#,
    );
    for (offset, (geometry, colour)) in (2..).zip(
        ["Right", "Left"]
            .into_iter()
            .flat_map(|g| ["R", "G", "B"].map(|c| (g, c))),
    ) {
        channels.push_str(&format!(r#"<DMXChannel Offset="{offset}" Geometry="{geometry}"><LogicalChannel Attribute="ColorAdd_{colour}"><ChannelFunction Attribute="ColorAdd_{colour}"/></LogicalChannel></DMXChannel>"#));
    }
    let xml = format!(
        r#"<GDTF DataVersion="1.2"><FixtureType Name="Pair"><Geometries>
<Geometry Name="Base"><Beam Name="Left" LuminousFlux="400"/><Beam Name="Right" LuminousFlux="400"/></Geometry></Geometries>
<DMXModes>{}</DMXModes></FixtureType></GDTF>"#,
        mode("RGB", &channels)
    );
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("description.xml", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(xml.as_bytes()).unwrap();
    let mut file = File::read(&zip.finish().unwrap().into_inner()).unwrap();
    let def = definition(&mut file, "pair", "RGB").unwrap();
    assert_eq!(def.modes[0].heads.len(), 2);
    assert_eq!(
        def.physical
            .as_ref()
            .unwrap()
            .bulb
            .as_ref()
            .unwrap()
            .output_lumens,
        Some(800.0)
    );
    let fixture = patched(&def, ADDRESS as i64);
    let state = UniverseState {
        primitives: [[1., 0., 0.], [0., 0., 1.]]
            .into_iter()
            .enumerate()
            .map(|(i, rgb)| {
                let mut p = white(1., [0.; 2]);
                p.color = luma_patterns::color_space::from_linear_srgb(rgb).map(|v| v as f32);
                (format!("{}:{i}", fixture.id), p)
            })
            .collect(),
        lasers: vec![],
    };
    let defs = HashMap::from([(fixture.fixture_path.clone(), def)]);
    let fixtures = [fixture];
    let frame = |master| generate_dmx(&state, &fixtures, &defs, None, master, 0.)[&1];
    assert_eq!(
        &frame(1.)[ADDRESS - 1..ADDRESS + 6],
        &[255, 0, 0, 255, 255, 0, 0]
    );
    assert_eq!(frame(0.)[ADDRESS - 1], 0);
}
