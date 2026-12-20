//! An invented moving head, written here, read and then held against the file's
//! own kinematic chain. No third-party fixture is used.

use std::io::{Cursor, Write};

use fixture_kinematics::{beam_ray, Articulation, FixtureGeometry, Mount};
use glam::{DMat3, DMat4, DVec3, Mat4, Vec3};
use luma_fixture::control::{Attr, Param, Resolved, State};
use luma_gdtf::{read, read_breaks, Error, FixtureType, MovingHead, Note};
use luma_scene::{coords, library};
use zip::{write::SimpleFileOptions, ZipWriter};

const BASE_TO_YOKE: f64 = 0.1;
const YOKE_TO_HEAD: f64 = 0.3;
/// The lens is off the middle of the head both ways, so no turn leaves it put.
const LENS: DVec3 = DVec3::new(0.02, 0.03, -0.2);

fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn moved(at: DVec3) -> String {
    turned("1,0,0", "0,1,0", "0,0,1", at)
}

fn turned(a: &str, b: &str, c: &str, at: DVec3) -> String {
    format!(
        "{{{a},{}}}{{{b},{}}}{{{c},{}}}{{0,0,0,1}}",
        at.x, at.y, at.z
    )
}

/// What a test changes about the head.
struct Head {
    yoke: String,
    head: String,
    lens: String,
    channels: String,
    extra_geometry: String,
    relations: String,
}

fn function(attribute: &str, from: &str, default: &str, phys: [f64; 2], rest: &str) -> String {
    format!(
        r#"<ChannelFunction Name="{attribute} 1" Attribute="{attribute}" DMXFrom="{from}" Default="{default}" PhysicalFrom="{}" PhysicalTo="{}" {rest}/>"#,
        phys[0], phys[1]
    )
}

fn channel(geometry: &str, offset: &str, attribute: &str, functions: &str) -> String {
    format!(
        r#"<DMXChannel DMXBreak="1" Offset="{offset}" Geometry="{geometry}" InitialFunction="{geometry}_{attribute}.{attribute}.{attribute} 1"><LogicalChannel Attribute="{attribute}">{functions}</LogicalChannel></DMXChannel>"#
    )
}

fn pan(offset: &str, phys: [f64; 2]) -> String {
    channel(
        "Yoke",
        offset,
        "Pan",
        &function("Pan", "0/1", "32768/2", phys, ""),
    )
}

fn tilt(offset: &str, phys: [f64; 2]) -> String {
    channel(
        "Head",
        offset,
        "Tilt",
        &function("Tilt", "0/1", "32768/2", phys, ""),
    )
}

fn dimmer(offset: &str) -> String {
    channel(
        "Beam",
        offset,
        "Dimmer",
        &function("Dimmer", "0/1", "0/1", [0.0, 1.0], ""),
    )
}

impl Default for Head {
    fn default() -> Self {
        Self {
            yoke: moved(DVec3::new(0.0, 0.0, -BASE_TO_YOKE)),
            head: moved(DVec3::new(0.0, 0.0, -YOKE_TO_HEAD)),
            lens: moved(LENS),
            channels: pan("1,2", [-270.0, 270.0]) + &tilt("3,4", [-135.0, 135.0]) + &dimmer("5"),
            extra_geometry: String::new(),
            relations: String::new(),
        }
    }
}

impl Head {
    fn mode(&self, name: &str) -> String {
        format!(
            r#"<DMXMode Name="{name}" Geometry="Base"><DMXChannels>{}</DMXChannels><Relations>{}</Relations></DMXMode>"#,
            self.channels, self.relations
        )
    }

    fn xml(&self, modes: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<GDTF DataVersion="1.2"><FixtureType Name="Probe" Manufacturer="Synthetic" FixtureTypeID="6E1F3A52-6B1B-4C57-9B5C-0D2C6D9B0A01">
<Geometries><Geometry Name="Base" Model="Box">
<Axis Name="Yoke" Position="{}"><Axis Name="Head" Position="{}">
<Beam Name="Beam" Position="{}" BeamRadius="0.06" BeamAngle="12" FieldAngle="14" LuminousFlux="9000" ColorTemperature="7200" BeamType="Spot"/>{}
</Axis></Axis></Geometry></Geometries>
<DMXModes>{modes}</DMXModes></FixtureType></GDTF>"#,
            self.yoke, self.head, self.lens, self.extra_geometry
        )
    }

    fn gdtf(&self) -> Vec<u8> {
        let xml = self.xml(&self.mode("Standard"));
        archive(&[("description.xml", xml.as_bytes())])
    }

    fn fixture(&self) -> FixtureType {
        read(&self.gdtf()).unwrap()
    }

    fn read(&self) -> MovingHead {
        let head = self.fixture().modes.remove(0).head.unwrap();
        // Whatever has one address is the same with one for each break.
        let patched = read_breaks(&self.gdtf()).unwrap().modes.remove(0);
        assert_eq!(patched.head.as_ref(), Ok(&head));
        head
    }

    fn refusal(&self) -> String {
        match self.fixture().modes.remove(0).head {
            Ok(_) => "read".into(),
            Err(why) => why.to_string(),
        }
    }
}

fn resolved(head: &MovingHead) -> Resolved {
    head.control.resolve("Standard").unwrap()
}

fn param(mode: &Resolved, attr: Attr) -> &Param {
    mode.params.iter().find(|p| p.attr == attr).unwrap()
}

/// What Luma sends for `degrees` of its own pan or tilt, as the bytes at the
/// fixture's address.
fn send(mode: &Resolved, attr: Attr, degrees: f64, frame: &mut [u8]) {
    let p = param(mode, attr);
    let range = p.ranges.iter().find(|r| r.covers("deg", degrees)).unwrap();
    let value = p.through(range, degrees);
    for (rank, &slot) in (0..).zip(&p.bytes) {
        frame[slot] = p.byte(value, rank);
    }
}

/// The physical angle the fixture turns to, read straight off its file: the
/// channel's bytes, most significant first, along `phys`.
fn obeys(frame: &[u8], slots: &[usize], phys: [f64; 2]) -> f64 {
    let value = slots
        .iter()
        .fold(0.0, |v, &s| v * 256.0 + f64::from(frame[s]));
    let full = 256_f64.powi(i32::try_from(slots.len()).unwrap()) - 1.0;
    phys[0] + (phys[1] - phys[0]) * value / full
}

/// GDTF's Z-up space as the Y-up one housings are in.
fn three_from_gdtf() -> DMat4 {
    DMat4::from_mat3(DMat3::from_cols(DVec3::X, DVec3::NEG_Z, DVec3::Y))
}

struct Case {
    what: &'static str,
    head: Head,
    /// The yoke's and the head's frames in their parents'.
    frames: [DMat4; 2],
    phys: [[f64; 2]; 2],
    slots: [&'static [usize]; 2],
}

fn cases() -> Vec<Case> {
    let at = |z: f64| DVec3::new(0.0, 0.0, z);
    let straight = [-BASE_TO_YOKE, -YOKE_TO_HEAD].map(|z| DMat4::from_translation(at(z)));
    let with = |pan_at: &str, tilt_at: &str, phys: [[f64; 2]; 2]| Head {
        channels: pan(pan_at, phys[0]) + &tilt(tilt_at, phys[1]),
        ..Head::default()
    };
    let usual = [[-270.0, 270.0], [-135.0, 135.0]];
    let reversed = [[270.0, -270.0], [135.0, -135.0]];
    let wide: [&[usize]; 2] = [&[0, 1], &[2, 3]];
    let half_turn = DMat4::from_rotation_z(std::f64::consts::PI);
    let over = DMat4::from_rotation_x(std::f64::consts::PI);
    vec![
        Case {
            what: "a usual head",
            head: with("1,2", "3,4", usual),
            frames: straight,
            phys: usual,
            slots: wide,
        },
        Case {
            what: "channels that run backwards",
            head: with("1,2", "3,4", reversed),
            frames: straight,
            phys: reversed,
            slots: wide,
        },
        Case {
            what: "fine bytes apart from their coarse ones",
            head: with("1,3", "2,4", usual),
            frames: straight,
            phys: usual,
            slots: [&[0, 2], &[1, 3]],
        },
        Case {
            what: "three byte channels",
            head: with("1,2,3", "4,5,6", usual),
            frames: straight,
            phys: usual,
            slots: [&[0, 1, 2], &[3, 4, 5]],
        },
        Case {
            what: "a head turned half way round its yoke",
            head: Head {
                head: turned("-1,0,0", "0,-1,0", "0,0,1", at(-YOKE_TO_HEAD)),
                ..with("1,2", "3,4", usual)
            },
            frames: [straight[0], straight[1] * half_turn],
            phys: usual,
            slots: wide,
        },
        Case {
            what: "a yoke whose own axis points down",
            head: Head {
                yoke: turned("1,0,0", "0,-1,0", "0,0,-1", at(-BASE_TO_YOKE)),
                head: turned("1,0,0", "0,-1,0", "0,0,-1", at(YOKE_TO_HEAD)),
                ..with("1,2", "3,4", usual)
            },
            frames: [
                straight[0] * over,
                DMat4::from_translation(at(YOKE_TO_HEAD)) * over,
            ],
            phys: usual,
            slots: wide,
        },
    ]
}

/// The whole promise: for a pan and tilt asked of Luma, the bytes it sends turn
/// the fixture its file describes to where Luma draws it and to where Luma's
/// beam math aims it, however the fixture is mounted.
#[test]
fn the_fixture_luma_draws_is_the_one_its_bytes_turn() {
    let mounts = [
        DMat4::from_translation(DVec3::new(1.0, 2.0, 6.0)),
        DMat4::from_translation(DVec3::new(-3.0, 0.5, 4.0))
            * DMat4::from_rotation_y(90_f64.to_radians()),
        DMat4::from_rotation_x(180_f64.to_radians()),
        DMat4::from_rotation_z(0.7) * DMat4::from_rotation_x(-0.4) * DMat4::from_rotation_y(1.1),
    ];
    for case in cases() {
        let what = case.what;
        let read = case.head.read();
        let mode = resolved(&read);
        let built = &read.built;
        let cells: Vec<Vec3> = library::cell_centres(built)
            .into_iter()
            .map(coords::three_from_data)
            .collect();
        let geometry = FixtureGeometry::unauthored(cells);
        for pan in [-250.0, -90.0, 0.0, 33.3, 200.0] {
            for tilt in [-130.0, -45.0, 0.0, 12.34, 90.0] {
                let mut frame = vec![0; mode.footprint];
                send(&mode, Attr::Pan, pan, &mut frame);
                send(&mode, Attr::Tilt, tilt, &mut frame);

                let turn = obeys(&frame, case.slots[0], case.phys[0]).to_radians();
                let lean = obeys(&frame, case.slots[1], case.phys[1]).to_radians();
                let lens = case.frames[0]
                    * DMat4::from_rotation_z(turn)
                    * case.frames[1]
                    * DMat4::from_rotation_x(lean)
                    * DMat4::from_translation(LENS);

                #[allow(clippy::cast_possible_truncation)]
                let asked = [pan as f32, tilt as f32];
                // The joints turn in Luma's sense, as their travel reads.
                assert_eq!(library::angles(built, &[asked]), asked, "{what}");
                let worlds = library::worlds(built, &[asked]);
                let (lens_at, along) = library::beam(built, &worlds, 0).unwrap();
                for mount in mounts {
                    let want = three_from_gdtf() * mount * lens;
                    let want_at = want.w_axis.truncate();
                    let want_along = -want.z_axis.truncate();
                    let near = |got: Vec3, want: DVec3, which: &str| {
                        let miss = got.as_dvec3().distance(want);
                        assert!(
                            miss < 2e-4,
                            "{what}, {which} at {pan}/{tilt}: {got} for {want}"
                        );
                    };

                    let pose = three_from_gdtf()
                        * mount
                        * three_from_gdtf().inverse()
                        * DMat4::from_translation(-read.base_plate.as_dvec3());
                    let drawn: Mat4 = pose.as_mat4();
                    near(drawn.transform_point3(lens_at), want_at, "the lens");
                    near(drawn.transform_vector3(along), want_along, "the beam");

                    let (at, basis) = coords::data_basis_from_three(pose);
                    let ray = beam_ray(
                        &geometry,
                        &Mount::from_frame(at.as_vec3(), basis.as_mat3()),
                        &Articulation::from_degrees(asked[0], asked[1]),
                        0,
                    );
                    near(
                        coords::three_from_data(ray.origin),
                        want_at,
                        "the ray's origin",
                    );
                    near(
                        coords::three_from_data(ray.direction),
                        want_along,
                        "the ray",
                    );
                }
            }
        }
    }
}

/// `the_fixture_luma_draws_is_the_one_its_bytes_turn` compares poses, which
/// agree to a fine step. This holds the fine byte itself.
#[test]
fn every_byte_of_a_position_counts() {
    let read = Head::default().read();
    let mode = resolved(&read);
    let pan = param(&mode, Attr::Pan);
    assert_eq!(pan.bytes, [0, 1]);
    assert_eq!(param(&mode, Attr::Tilt).bytes, [2, 3]);
    let step = 540.0 / 65535.0;
    let mut frames = [vec![0; 5], vec![0; 5]];
    send(&mode, Attr::Pan, 10.0, &mut frames[0]);
    send(&mode, Attr::Pan, 10.0 + step, &mut frames[1]);
    let value = |f: &[u8]| u16::from_be_bytes([f[0], f[1]]);
    assert_eq!(value(&frames[1]), value(&frames[0]) + 1);
    for (end, want) in [(-270.0, 0), (270.0, u16::MAX)] {
        send(&mode, Attr::Pan, end, &mut frames[0]);
        assert_eq!(value(&frames[0]), want);
    }
}

#[test]
fn travel_need_not_be_even_about_zero() {
    let phys = [-100.0, 300.0];
    let quarter = channel(
        "Yoke",
        "1,2",
        "Pan",
        &function("Pan", "0/1", "16384/2", phys, ""),
    );
    let read = Head {
        channels: quarter + &tilt("3,4", [-135.0, 135.0]),
        ..Head::default()
    }
    .read();
    assert_eq!(read.built.joints[0].range, Some([-100.0, 300.0]));
    let mut frame = vec![0; 4];
    send(&resolved(&read), Attr::Pan, 0.0, &mut frame);
    assert!(obeys(&frame, &[0, 1], phys).abs() < 0.01);
}

#[test]
fn the_lens_and_its_light_are_the_files() {
    let file = Head::default().fixture();
    assert_eq!(
        (file.manufacturer.as_str(), file.name.as_str()),
        ("Synthetic", "Probe")
    );
    let read = file.modes[0].head.as_ref().unwrap();
    assert_eq!(read.beams[0].beam_angle, 12.0);
    assert_eq!(read.beams[0].field_angle, 14.0);
    assert_eq!(read.beams[0].lumens, 9000.0);
    assert_eq!(read.control.native_cct_k, Some(7200.0));
    let built = &read.built;
    assert_eq!((built.heads.len(), built.cells.len()), (1, 1));
    assert_eq!(built.heads[0].size, [0.12; 2]);
    assert!(built.heads[0].round);

    // What `luma_fixture` promises of housing space: the origin is the tilt
    // pivot, with the pan bearing and the base straight above it.
    let worlds = built.world_matrices(&[]);
    let pivot = |joint: usize| worlds[built.joints[joint].node].w_axis.truncate();
    assert!(pivot(1).length() < 1e-6);
    assert!(pivot(0).abs_diff_eq(Vec3::Y * 0.3, 1e-6));
    assert!(read.base_plate.abs_diff_eq(Vec3::Y * 0.4, 1e-6));

    // The disc fills the lens and faces the way the beam leaves.
    let lens = &built.nodes[built.heads[0].node].meshes[0];
    for t in lens.indices.chunks(3) {
        let [a, b, c] = [t[0], t[1], t[2]].map(|i| Vec3::from(lens.positions[i as usize]));
        assert!((b - a).cross(c - a).dot(built.heads[0].beam) > 0.0);
    }
}

#[test]
fn what_a_file_leaves_out_takes_the_specifications_default() {
    let xml = Head::default()
        .xml(&Head::default().mode("Standard"))
        .replace(r#" BeamRadius="0.06" BeamAngle="12" FieldAngle="14" LuminousFlux="9000" ColorTemperature="7200" BeamType="Spot""#, "");
    let file = read(&archive(&[("description.xml", xml.as_bytes())])).unwrap();
    let beam = file.modes[0].head.as_ref().unwrap().beams[0];
    assert_eq!((beam.beam_angle, beam.lumens), (25.0, 10_000.0));
    assert_eq!((beam.radius, beam.kelvin), (0.05, 6000.0));
}

/// Nothing is guessed at: a channel Luma has no use for keeps its exact default
/// and is named, and so is every other thing it passes over.
#[test]
fn channels_luma_does_not_drive_are_held_and_named() {
    let base = Head::default();
    let read = Head {
        channels: base.channels.clone()
            + &channel(
                "Beam",
                "9,8",
                "Zoom",
                &function("Zoom", "0/1", "4660/2", [5.0, 50.0], ""),
            )
            + r#"<DMXChannel Offset="7" Geometry="Head"><LogicalChannel Attribute="NoFeature"/></DMXChannel>"#
            + &channel(
                "Beam",
                "None",
                "ColorAdd_R",
                &function("ColorAdd_R", "0/1", "255/1", [0.0, 1.0], ""),
            ),
        relations: r#"<Relation Name="r" Master="Beam_Zoom" Follower="Beam_Dimmer.Dimmer.Dimmer 1" Type="Override"/>"#.into(),
        ..base
    }
    .read();
    let mode = resolved(&read);
    assert_eq!(mode.footprint, 9);
    let home: Vec<u8> = mode
        .slots
        .iter()
        .map(|&(p, rank)| mode.params[p].byte(mode.params[p].home, rank))
        .collect();
    // Head, dimmer dark, a slot nothing claims, a channel with no function, zoom 0x1234 fine byte first.
    assert_eq!(home, [0x80, 0x00, 0x80, 0x00, 0, 0, 0, 0x34, 0x12]);
    let notes = [
        Note::Virtual {
            attribute: "ColorAdd_R".into(),
            geometry: "Beam".into(),
        },
        Note::Held {
            attribute: "Zoom".into(),
            geometry: "Beam".into(),
            slots: vec![8, 7],
            value: 0x1234,
        },
        Note::Unassigned { slot: 5 },
        Note::Unassigned { slot: 6 },
        Note::Relation {
            kind: "Override".into(),
            master: "Beam_Zoom".into(),
            follower: "Beam_Dimmer.Dimmer.Dimmer 1".into(),
        },
        Note::Undrawn {
            node: 1,
            geometry: "Base".into(),
            model: "Box".into(),
        },
    ];
    for note in &notes {
        assert!(read.notes.contains(note), "{note:?} in {:?}", read.notes);
    }
    assert_eq!(read.notes.len(), notes.len());
}

#[test]
fn a_shutter_opens_where_its_file_says_it_does() {
    let shutter = r#"<DMXChannel Offset="6" Geometry="Beam"><LogicalChannel Attribute="Shutter1">
        <ChannelFunction Attribute="Shutter1" DMXFrom="0/1" Default="0/1" PhysicalFrom="0" PhysicalTo="1">
            <ChannelSet Name="Closed" DMXFrom="0/1" PhysicalFrom="0" PhysicalTo="0"/>
            <ChannelSet Name="Moving" DMXFrom="10/1"/>
            <ChannelSet Name="Open" DMXFrom="20/1" PhysicalFrom="1" PhysicalTo="1"/>
        </ChannelFunction>
        <ChannelFunction Attribute="Shutter1Strobe" DMXFrom="40/1" PhysicalFrom="1" PhysicalTo="20"/>
        <ChannelFunction Attribute="Shutter1StrobePulse" DMXFrom="200/1" PhysicalFrom="1" PhysicalTo="5"/>
        </LogicalChannel></DMXChannel>"#;
    let with = |shutter: &str| {
        let base = Head::default();
        Head {
            channels: base.channels.clone() + shutter,
            ..base
        }
        .read()
    };
    let read = with(shutter);
    let mode = resolved(&read);
    let p = param(&mode, Attr::Shutter);
    let dmx = |state| p.state(state).map(|r| r.dmx);
    assert_eq!(dmx(State::Closed), Some([0, 9]));
    assert_eq!(dmx(State::Open), Some([20, 39]));
    assert_eq!(dmx(State::Strobe), Some([40, 199]));
    assert!(p.state(State::Strobe).unwrap().covers("Hz", 10.0));
    assert!(
        (20..=39).contains(&p.home),
        "it rests open, not at its default"
    );
    assert!(read.notes.iter().any(
        |n| matches!(n, Note::Unused { function } if function.ends_with("Shutter1StrobePulse 3"))
    ));

    // A strobe whose rate nobody measured strobes, and states no rate.
    let unmeasured = shutter.replace(r#"PhysicalFrom="1" PhysicalTo="20""#, "");
    let read = with(&unmeasured);
    let mode = resolved(&read);
    let strobe = param(&mode, Attr::Shutter).state(State::Strobe).unwrap();
    assert_eq!(
        (strobe.dmx, &strobe.unit, strobe.phys),
        ([40, 199], &None, None)
    );
    assert!(!read
        .notes
        .iter()
        .any(|n| matches!(n, Note::Unused { function } if function.ends_with("Shutter1Strobe 2"))));

    // Where the file also has a measured strobe, that is the one asked.
    let both = shutter.replace(
        r#"<ChannelFunction Attribute="Shutter1Strobe""#,
        r#"<ChannelFunction Attribute="Shutter1Strobe" DMXFrom="30/1"/>
        <ChannelFunction Attribute="Shutter1Strobe""#,
    );
    let read = with(&both);
    let mode = resolved(&read);
    let p = param(&mode, Attr::Shutter);
    assert_eq!(p.state(State::Strobe).map(|r| r.dmx), Some([40, 199]));

    // With no range said to be open there is nothing to open it with.
    let read = with(&shutter.replace(r#"PhysicalFrom="1" PhysicalTo="1""#, ""));
    assert!(resolved(&read)
        .params
        .iter()
        .all(|p| p.attr != Attr::Shutter));
    assert!(read
        .notes
        .iter()
        .any(|n| matches!(n, Note::Held { attribute, value: 0, .. } if attribute == "Shutter1")));
}

#[test]
fn a_level_is_driven_only_when_it_runs_from_none_to_full() {
    let red = |phys: [f64; 2], rest: &str| {
        let base = Head::default();
        let read = Head {
            channels: base.channels.clone()
                + &channel(
                    "Beam",
                    "6,7",
                    "ColorAdd_R",
                    &function("ColorAdd_R", "0/1", "0/1", phys, rest),
                ),
            ..base
        }
        .read();
        resolved(&read)
            .params
            .iter()
            .find(|p| p.attr == Attr::Red)
            .map(|p| p.bytes.clone())
    };
    assert_eq!(red([0.0, 1.0], ""), Some(vec![5, 6]));
    assert_eq!(red([1.0, 0.0], ""), None);
    assert_eq!(red([0.0, 1.0], r#"ModeMaster="Beam_Dimmer""#), None);
    assert_eq!(red([0.0, 1.0], r#"DMXProfile="Curve""#), None);
}

#[test]
fn a_default_is_the_channels_own_before_gdtf_1_1() {
    let mut head = Head::default();
    head.channels = head
        .channels
        .replace(r#" Default="32768/2""#, "")
        .replace("<DMXChannel ", r#"<DMXChannel Default="32768/2" "#);
    assert_eq!(resolved(&head.read()), resolved(&Head::default().read()));
}

#[test]
fn a_mode_luma_cannot_drive_is_refused_with_its_reason() {
    let usual = Head::default().channels;
    let channels = |from: &str, to: &str| {
        assert!(usual.contains(from), "{from}");
        Head {
            channels: usual.replace(from, to),
            ..Head::default()
        }
    };
    let quarter = turned(
        "0,-1,0",
        "1,0,0",
        "0,0,1",
        DVec3::new(0.0, 0.0, -YOKE_TO_HEAD),
    );
    let geometry = |extra: &str| Head {
        extra_geometry: extra.into(),
        ..Head::default()
    };
    let cases = [
        (channels(r#""Pan""#, r#""PanRotate""#), "no Pan channel"),
        (
            channels(r#"Attribute="Dimmer""#, r#"Attribute="Pan""#),
            "more than one Pan",
        ),
        (
            channels(r#"DMXBreak="1" Offset="5""#, r#"DMXBreak="2" Offset="1""#),
            "break 2",
        ),
        (
            channels(r#"Offset="5""#, r#"Offset="4""#),
            "share DMX slot 4",
        ),
        (channels(r#"Offset="5""#, r#"Offset="513""#), "Offset"),
        (channels(r#"Offset="5""#, r#"Offset="0""#), "Offset"),
        (
            channels(r#"Offset="1,2""#, r#"Offset="1,2,6,7""#),
            "4 bytes wide",
        ),
        (
            channels(r#"Offset="1,2""#, r#"Offset="1,7,6""#),
            "out of order",
        ),
        (
            channels(r#"Geometry="Beam""#, r#"Geometry="Elsewhere""#),
            "no geometry \"Elsewhere\"",
        ),
        (
            channels(
                r#"Attribute="Tilt" DMXFrom"#,
                r#"Attribute="Tilt" ModeMaster="Beam_Dimmer" DMXFrom"#,
            ),
            "depends on another channel",
        ),
        (
            channels(
                r#"DMXFrom="0/1" Default="32768/2""#,
                r#"DMXFrom="5/2" Default="32768/2""#,
            ),
            "coarse step",
        ),
        (
            channels(
                r#"PhysicalFrom="-270" PhysicalTo="270""#,
                r#"PhysicalFrom="0" PhysicalTo="1""#,
            ),
            "states no degrees",
        ),
        (
            channels(r#"Default="32768/2""#, r#"Default="40000/2""#),
            "rests at",
        ),
        (channels(r#"Default="32768/2""#, ""), "no default"),
        (
            channels(r#"PhysicalTo="270""#, r#"PhysicalTo="inf""#),
            "not a number",
        ),
        (
            Head {
                head: quarter,
                ..Head::default()
            },
            "the tilt axis is not square",
        ),
        (
            Head {
                head: moved(DVec3::new(0.05, 0.0, -YOKE_TO_HEAD)),
                ..Head::default()
            },
            "off the pan axis",
        ),
        (
            Head {
                lens: turned("1,0,0", "0,0,-1", "0,1,0", LENS),
                ..Head::default()
            },
            "straight down",
        ),
        (
            Head {
                lens: turned("2,0,0", "0,2,0", "0,0,2", LENS),
                ..Head::default()
            },
            "not a rigid transform",
        ),
        (geometry(r#"<Beam Name="Second"/>"#), "more than one Beam"),
        (geometry(r#"<Geometry Name="Yoke"/>"#), "two geometries"),
        (
            geometry(r#"<GeometryReference Name="Pixel 1" Geometry="Pixel"/>"#),
            "GeometryReference",
        ),
    ];
    for (head, why) in cases {
        let got = head.refusal();
        assert!(got.contains(why), "{got:?} for {why:?}");
    }
}

#[test]
fn a_refused_mode_leaves_the_others_readable() {
    let good = Head::default();
    let modes = good.mode("Standard")
        + &good
            .mode("Split")
            .replace("DMXBreak=\"1\"", "DMXBreak=\"2\"");
    let file = read(&archive(&[(
        "description.xml",
        good.xml(&modes).as_bytes(),
    )]))
    .unwrap();
    let readable: Vec<(&str, bool)> = file
        .modes
        .iter()
        .map(|m| (m.name.as_str(), m.head.is_ok()))
        .collect();
    assert_eq!(readable, [("Standard", true), ("Split", false)]);
}

#[test]
fn a_file_that_is_not_a_gdtf_is_an_error() {
    let description = |text: &str| read(&archive(&[("description.xml", text.as_bytes())]));
    assert!(matches!(read(b"not a zip"), Err(Error::Archive(_))));
    assert!(matches!(
        read(&archive(&[("other.xml", b"<GDTF/>")])),
        Err(Error::Archive(_))
    ));
    assert!(matches!(description("<GDTF"), Err(Error::Xml(_))));
    assert!(matches!(
        description(r#"<MVR DataVersion="1.2"/>"#),
        Err(Error::Malformed(_))
    ));
    assert!(matches!(
        description(r#"<GDTF DataVersion="2.0"><FixtureType/></GDTF>"#),
        Err(Error::Malformed(_))
    ));
}

#[test]
fn a_hostile_file_is_refused_and_not_unpacked() {
    let bomb = vec![b' '; 40 << 20];
    let file = archive(&[("description.xml", &bomb)]);
    assert!(file.len() < 1 << 20, "it compresses");
    assert!(matches!(read(&file), Err(Error::TooLarge)));

    let entities = r#"<!DOCTYPE x [<!ENTITY a "aaaa"><!ENTITY b "&a;&a;">]><GDTF>&b;</GDTF>"#;
    assert!(matches!(
        read(&archive(&[("description.xml", entities.as_bytes())])),
        Err(Error::Xml(_))
    ));

    // Each is compared with every other of its element.
    let attributes: String = (0..100_000).map(|i| format!("a{i}='' ")).collect();
    let wide = format!("<GDTF {attributes}/>");
    assert!(matches!(
        read(&archive(&[("description.xml", wide.as_bytes())])),
        Err(Error::Xml(_))
    ));

    // Each inherits, and copies, every one above it.
    let spaces = format!("<GDTF>{}</GDTF>", "<a xmlns='b'/>".repeat(10_001));
    assert!(matches!(
        read(&archive(&[("description.xml", spaces.as_bytes())])),
        Err(Error::Malformed(why)) if why.contains("namespaces")
    ));

    let refusal = |extra: String| {
        Head {
            extra_geometry: extra,
            ..Head::default()
        }
        .refusal()
    };
    let deep = 100_000;
    assert_eq!(
        refusal("<Geometry>".repeat(deep) + &"</Geometry>".repeat(deep)),
        "too many geometries"
    );
    assert_eq!(refusal("<Geometry/>".repeat(deep)), "too many geometries");

    // Work grows with the file, not with its square: this many would not end.
    let functions = "<ChannelFunction Attribute=\"Pan\"/>".repeat(300_000);
    let crowded = Head {
        channels: channel("Yoke", "1", "Pan", &functions) + &tilt("3,4", [-135.0, 135.0]),
        ..Head::default()
    };
    assert_ne!(crowded.refusal(), "read");
}

/// A name is repeated by what is built under it, so a long one would multiply
/// the file's size by its functions or its modes.
#[test]
fn a_name_too_long_to_repeat_is_refused() {
    let long = "x".repeat(10_000);
    let usual = Head::default().channels;
    for (what, head) in [
        (
            "Geometry",
            Head {
                channels: usual.clone() + &channel(&long, "6", "Zoom", ""),
                ..Head::default()
            },
        ),
        (
            "Attribute",
            Head {
                channels: usual.clone() + &channel("Beam", "6", &long, ""),
                ..Head::default()
            },
        ),
        (
            "Name",
            Head {
                extra_geometry: format!(r#"<Geometry Name="{long}"/>"#),
                ..Head::default()
            },
        ),
        (
            "Model",
            Head {
                extra_geometry: format!(r#"<Geometry Name="Cover" Model="{long}"/>"#),
                ..Head::default()
            },
        ),
    ] {
        let why = head.refusal();
        assert!(
            why.contains(&format!("a {what} is longer")),
            "{what}: {why:.80}"
        );
    }
}

/// Damage anywhere is an answer, never a panic.
#[test]
fn a_damaged_file_never_panics() {
    let file = Head::default().gdtf();
    for cut in 0..file.len() {
        assert!(read(&file[..cut]).is_err());
        assert!(read_breaks(&file[..cut]).is_err());
    }
    let xml = Head::default().xml(&Head::default().mode("Standard"));
    for at in 0..xml.len() {
        for put in *b"\"9/ " {
            let mut damaged = xml.clone().into_bytes();
            damaged[at] = put;
            let damaged = archive(&[("description.xml", &damaged)]);
            let _ = read(&damaged);
            let _ = read_breaks(&damaged);
        }
    }
}

fn fixed(beams: &str, channels: &str) -> Result<MovingHead, luma_gdtf::Refused> {
    let xml = format!(
        r#"<GDTF DataVersion="1.2"><FixtureType Name="Fixed">
<Geometries><Geometry Name="Base">{beams}</Geometry></Geometries>
<DMXModes><DMXMode Name="Standard" Geometry="Base"><DMXChannels>{channels}</DMXChannels></DMXMode></DMXModes>
</FixtureType></GDTF>"#
    );
    read(&archive(&[("description.xml", xml.as_bytes())]))
        .unwrap()
        .modes
        .remove(0)
        .head
}

#[test]
fn a_fixed_array_routes_channels_by_geometry_even_in_reverse_slot_order() {
    let right = moved(DVec3::new(0.3, 0., -0.1));
    let head=fixed(&format!(r#"<Beam Name="Left"/><Beam Name="Right" Position="{right}"/>"#),
        r#"<DMXChannel Offset="1" Geometry="Right"><LogicalChannel Attribute="ColorAdd_R"><ChannelFunction Attribute="ColorAdd_R"/></LogicalChannel></DMXChannel>
        <DMXChannel Offset="2" Geometry="Left"><LogicalChannel Attribute="ColorAdd_R"><ChannelFunction Attribute="ColorAdd_R"/></LogicalChannel></DMXChannel>
        <DMXChannel Offset="3" Geometry="Base"><LogicalChannel Attribute="Dimmer"><ChannelFunction Attribute="Dimmer"/></LogicalChannel></DMXChannel>"#).unwrap();
    let mode = resolved(&head);
    let cell = |i: usize| {
        mode.params
            .iter()
            .find(|p| p.bytes == [i])
            .unwrap()
            .cell
            .map(|c| c.span())
    };
    assert_eq!(
        [cell(0), cell(1), cell(2)],
        [Some([1, 1]), Some([0, 0]), None]
    );
    assert!(head.built.joints.is_empty());
    assert_eq!(head.built.sources[1].cells, [1]);
    let worlds = library::worlds(&head.built, &[]);
    let (p, d) = library::beam(&head.built, &worlds, 1).unwrap();
    assert!(p.distance(Vec3::new(0.3, -0.1, 0.)) < 1e-6);
    assert!(d.distance(Vec3::NEG_Y) < 1e-6);
}

#[test]
fn an_additive_cyan_is_driven_only_on_a_cell_that_mixes_red() {
    let beams = r#"<Beam Name="Left"/><Beam Name="Right"/>"#;
    let colour = |geometry: &str, offset: &str, attribute: &str| {
        let level = function(attribute, "0/1", "0/1", [0., 1.], "");
        channel(geometry, offset, attribute, &level)
    };
    let right = colour("Right", "2", "ColorAdd_C")
        + &colour("Right", "3", "ColorAdd_M")
        + &colour("Right", "4", "ColorAdd_Y");
    let cyan = |red: &str| -> Vec<usize> {
        let left = colour("Left", "1", "ColorAdd_C");
        let head = fixed(beams, &(left + &right + red)).unwrap();
        let params = resolved(&head).params;
        let cyan = params.into_iter().filter(|p| p.attr == Attr::Cyan);
        cyan.flat_map(|p| p.bytes).collect()
    };
    assert!(cyan("").is_empty());
    assert_eq!(cyan(&colour("Left", "5", "ColorAdd_R")), [0]);
    assert_eq!(cyan(&colour("Base", "5", "ColorAdd_R")), [0, 1]);
}

#[test]
fn a_static_beam_does_not_need_dummy_pan_and_tilt() {
    let head = fixed(r#"<Beam Name="Beam"/>"#, &dimmer("1")).unwrap();
    assert_eq!(head.built.heads.len(), 1);
    assert_eq!(param(&resolved(&head), Attr::Dimmer).cell, None);
    assert!(fixed(
        r#"<Beam Name="Beam"/><Beam Name="B" BeamAngle="4"/>"#,
        &dimmer("1")
    )
    .is_err());
    assert!(fixed(
        r#"<Axis Name="Arm"><Beam Name="Beam"/></Axis>"#,
        &dimmer("1")
    )
    .is_err());
}

#[test]
fn a_manual_yoke_does_not_turn_a_par_into_a_moving_head() {
    let parts = r#"<Beam Name="Beam"/><Axis Name="Head"/>"#;
    let channels = |offset| dimmer("1") + &tilt(offset, [0., 1.]);
    let head = fixed(parts, &channels("")).unwrap();
    assert!(head.built.joints.is_empty());
    assert_eq!(head.control.modes[0].footprint, 1);
    assert!(head.notes.contains(&Note::Virtual {
        attribute: "Tilt".into(),
        geometry: "Head".into()
    }));
    assert!(fixed(parts, &channels("2")).is_err());
}

/// Only the GLBs a `Model` names are unpacked, and only so much of them: a
/// file that packs to nothing can unpack to anything.
#[test]
fn embedded_models_are_read_to_a_bound() {
    let xml = Head::default()
        .xml(&Head::default().mode("Standard"))
        .replace(
            "<Geometries>",
            r#"<Models><Model Name="Bomb" File="bomb"/><Model Name="Box" File="box" Length="0.1" Width="0.2" Height="0.3"/><Model Name="Flat" File="flat"/></Models><Geometries>"#,
        );
    let bomb = vec![0; (64 << 20) + 1];
    let file = read(&archive(&[
        ("description.xml", xml.as_bytes()),
        ("models/gltf/bomb.glb", &bomb),
        ("models/gltf/box.glb", b"glb"),
        ("models/3ds/flat.3ds", b"3ds"),
    ]))
    .unwrap();
    let [only] = &file.models[..] else {
        panic!(
            "{:?}",
            file.models.iter().map(|m| &m.name).collect::<Vec<_>>()
        );
    };
    assert_eq!((only.name.as_str(), &only.glb[..]), ("Box", &b"glb"[..]));
    assert_eq!(only.size, Vec3::new(0.1, 0.2, 0.3));
}
