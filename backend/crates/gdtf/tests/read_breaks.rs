//! Modes with an address for each DMX break, on invented fixtures: what each
//! channel drives, and the break and slot it is sent at.

use std::io::{Cursor, Write};

use glam::Vec3;
use luma_fixture::control::{Attr, Resolved};
use luma_gdtf::{read, read_breaks, Breaks, MovingHead, Refused};
use luma_scene::library;
use zip::{write::SimpleFileOptions, ZipWriter};

fn at(x: f64, y: f64, z: f64) -> String {
    format!(r#"Position="{{1,0,0,{x}}}{{0,1,0,{y}}}{{0,0,1,{z}}}{{0,0,0,1}}""#)
}

/// A lamp in the middle of a head and three pixels of other optics beside it,
/// two of them in a ring. `extra` goes beside the base.
fn head(extra: &str) -> String {
    let pixel = |name: &str, x: f64, first: usize| {
        format!(
            r#"<GeometryReference Name="{name}" Geometry="Pixel" {}><Break DMXBreak="1" DMXOffset="{first}"/><Break DMXBreak="2" DMXOffset="{first}"/></GeometryReference>"#,
            at(x, 0.0, -0.1)
        )
    };
    format!(
        r#"<Geometry Name="Base"><Axis Name="Yoke" {}><Axis Name="Head" {}>
<Beam Name="Lamp" BeamAngle="10"/><Geometry Name="Ring">{}{}</Geometry><Geometry Name="Cover"/>{}</Axis></Axis></Geometry>
<Beam Name="Pixel" BeamAngle="40"/>{extra}"#,
        at(0.0, 0.0, -0.1),
        at(0.0, 0.0, -0.3),
        pixel("P1", 0.1, 4),
        pixel("P2", 0.2, 1),
        pixel("P3", 0.3, 7),
    )
}

/// `(DMXBreak, Offset, Geometry, Attribute)`.
type Channel<'a> = (&'a str, &'a str, &'a str, &'a str);

const AIM: [Channel; 2] = [("1", "1,2", "Yoke", "Pan"), ("1", "3,4", "Head", "Tilt")];

fn gdtf(geometries: &str, channels: &[Channel]) -> Vec<u8> {
    let channels: String = channels
        .iter()
        .map(|(number, offset, geometry, attribute)| {
            let function = match *attribute {
                "Pan" | "Tilt" => r#"Default="32768/2" PhysicalFrom="-90" PhysicalTo="90""#,
                _ => r#"Default="0/1""#,
            };
            format!(
                r#"<DMXChannel DMXBreak="{number}" Offset="{offset}" Geometry="{geometry}"><LogicalChannel Attribute="{attribute}"><ChannelFunction Attribute="{attribute}" {function}/></LogicalChannel></DMXChannel>"#
            )
        })
        .collect();
    let xml = format!(
        r#"<GDTF DataVersion="1.2"><FixtureType Name="Probe"><Geometries>{geometries}</Geometries>
<DMXModes><DMXMode Name="Standard" Geometry="Base"><DMXChannels>{channels}</DMXChannels></DMXMode></DMXModes>
</FixtureType></GDTF>"#
    );
    zipped(&xml)
}

fn zipped(xml: &str) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("description.xml", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(xml.as_bytes()).unwrap();
    zip.finish().unwrap().into_inner()
}

#[derive(Debug)]
struct Drive {
    head: MovingHead,
    breaks: Breaks,
}

fn only(file: &[u8]) -> Result<Drive, Refused> {
    let mode = read_breaks(file).unwrap().modes.remove(0);
    assert_eq!(mode.footprint, None, "it is patched by its breaks");
    Ok(Drive {
        head: mode.head?,
        breaks: mode.breaks?,
    })
}

/// The one mode, which no caller with one address is given.
fn drive(geometries: &str, channels: &[Channel]) -> Result<Drive, Refused> {
    let file = gdtf(geometries, channels);
    let mode = read(&file).unwrap().modes.remove(0);
    assert!(mode.head.is_err());
    let drive = only(&file);
    if let Ok(drive) = &drive {
        assert_eq!(mode.breaks.as_ref(), Ok(&drive.breaks));
    }
    drive
}

fn resolved(drive: &Drive) -> Resolved {
    drive.head.control.resolve("Standard").unwrap()
}

/// The first and last cell a channel drives, `None` for all, with the break and
/// the slot of each of its bytes.
type Sent = (Option<[u32; 2]>, Vec<(u32, usize)>);

fn sent(drive: &Drive, attr: Attr) -> Vec<Sent> {
    let params = resolved(drive)
        .params
        .into_iter()
        .filter(|p| p.attr == attr);
    params
        .map(|p| {
            let bytes = p.bytes.iter().map(|&i| drive.breaks.locate(i).unwrap());
            (p.cell.map(|c| c.span()), bytes.collect())
        })
        .collect()
}

#[test]
fn every_channel_is_sent_in_its_own_break_to_its_own_beam() {
    let channels = [
        &AIM[..],
        &[
            ("1", "5", "Head", "Dimmer"),
            ("1", "6", "Lamp", "ColorAdd_R"),
            ("2", "1,2", "Pixel", "ColorAdd_R"),
            ("2", "3", "Pixel", "ColorAdd_G"),
        ],
    ]
    .concat();
    let drive = drive(&head(""), &channels).unwrap();
    assert_eq!(sent(&drive, Attr::Pan), [(None, vec![(1, 0), (1, 1)])]);
    assert_eq!(sent(&drive, Attr::Tilt), [(None, vec![(1, 2), (1, 3)])]);
    assert_eq!(sent(&drive, Attr::Dimmer), [(None, vec![(1, 4)])]);
    let cell = |i| Some([i, i]);

    // Which cell is which beam is for the build to say.
    let worlds = library::worlds(&drive.head.built, &[]);
    let cell_at = |x: f32| {
        let mut cells = 0..4;
        let found = cells.find(|&i| {
            let (p, _) = library::beam(&drive.head.built, &worlds, i as usize).unwrap();
            (p.x - x).abs() < 1e-6
        });
        cell(found.unwrap())
    };
    let mut red = sent(&drive, Attr::Red);
    red.sort_by_key(|(_, bytes)| bytes[0]);
    assert_eq!(
        red,
        [
            (cell_at(0.0), vec![(1, 5)]),
            (cell_at(0.2), vec![(2, 0), (2, 1)]),
            (cell_at(0.1), vec![(2, 3), (2, 4)]),
            (cell_at(0.3), vec![(2, 6), (2, 7)]),
        ]
    );
    let mut green = sent(&drive, Attr::Green);
    green.sort_by_key(|(_, bytes)| bytes[0]);
    let slots: Vec<_> = green.into_iter().flat_map(|(_, bytes)| bytes).collect();
    assert_eq!(slots, [(2, 2), (2, 5), (2, 8)]);
}

#[test]
fn every_beam_turns_with_the_head_and_keeps_its_own_optics() {
    let drive = drive(&head(""), &AIM).unwrap();
    let mut angles: Vec<f64> = drive.head.beams.iter().map(|b| b.beam_angle).collect();
    assert_eq!(drive.head.beams.len(), drive.head.built.heads.len());
    angles.sort_by(f64::total_cmp);
    assert_eq!(angles, [10.0, 40.0, 40.0, 40.0]);
    let worlds = drive.head.built.world_matrices(&[0.0, 60.0]);
    let ways: Vec<Vec3> = (0..4)
        .map(|i| library::beam(&drive.head.built, &worlds, i).unwrap().1)
        .collect();
    assert!(ways[0].distance(Vec3::NEG_Y) > 0.5);
    assert!(ways.iter().all(|way| way.distance(ways[0]) < 1e-6));
}

#[test]
fn a_channel_on_a_part_drives_the_beams_the_part_carries() {
    let level = |geometry| {
        let channels = [&AIM[..], &[("2", "1", geometry, "Dimmer")]].concat();
        drive(&head(""), &channels).map(|drive| {
            let cells = sent(&drive, Attr::Dimmer).remove(0).0;
            let [first, last] = cells.unwrap_or([0, 3]);
            (first..=last)
                .map(|i| {
                    let node = drive.head.built.heads[i as usize].node;
                    drive.head.built.nodes[node].name.clone()
                })
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(level("Ring").unwrap(), ["P1", "P2"]);
    assert_eq!(level("Lamp").unwrap(), ["Lamp"]);
    assert_eq!(level("Base").unwrap().len(), 4);
    assert!(level("Cover").unwrap_err().0.contains("carries one"));
}

/// The bytes of a channel Luma does not drive rest where its file says, in the
/// break it is in.
#[test]
fn a_held_channel_rests_in_its_own_break() {
    let channels = [&AIM[..], &[("2", "3", "Base", "Zoom")]].concat();
    let file = gdtf(&head(""), &channels);
    let drive = only(&file).unwrap();
    let mode = resolved(&drive);
    assert_eq!(mode.footprint, 7);
    let held = drive.breaks.flat(2, 2).unwrap();
    assert_eq!(mode.params[mode.slots[held].0].attr, Attr::Other);
}

#[test]
fn a_mode_that_is_not_certain_is_refused_with_the_reason() {
    let with = |geometries: &str, channel: Channel| {
        let channels = [&AIM[..], &[channel]].concat();
        drive(geometries, &channels).unwrap_err().0
    };
    let red = ("2", "1", "Pixel", "ColorAdd_R");
    let own_place = head("").replace(
        r#"<Beam Name="Pixel""#,
        &format!(r#"<Beam Name="Pixel" {}"#, at(0.0, 0.0, -0.2)),
    );
    assert!(with(&own_place, red).contains("a Position of its own"));
    let laser = head("").replace(r#"<Geometry Name="Cover"/>"#, r#"<Laser Name="Cover"/>"#);
    assert!(with(&laser, red).contains("Laser"));
    let wide = ("2", "1,2,3,4", "Pixel", "ColorAdd_R");
    assert!(with(&head(""), wide).contains("twice"));
    let aura = head("").replace(r#"BeamAngle="40""#, r#"BeamType="Glow""#);
    assert!(with(&aura, red).contains("Glow"));
    // A pan of every pixel is not the head's.
    assert!(with(&head(""), ("2", "1", "Pixel", "Pan")).contains("more than one Pan"));
}

/// The pixels of a bar beside a lamp, deeper in one half than in the other.
#[test]
fn a_part_of_mixed_depth_drives_its_beams_as_a_run_of_cells() {
    let geometries = r#"<Geometry Name="Base">
<Geometry Name="BarA"><Geometry Name="Sub"><Beam Name="A2"/></Geometry><Beam Name="A1"/></Geometry>
<Geometry Name="BarB"><Beam Name="B1"/></Geometry></Geometry>"#;
    let drive = drive(
        geometries,
        &[
            ("1", "1", "BarA", "Dimmer"),
            ("1", "2", "BarB", "Dimmer"),
            ("1", "3", "A1", "ColorAdd_R"),
        ],
    )
    .unwrap();
    let built = &drive.head.built;
    let beam = |cell: u32| built.nodes[built.heads[cell as usize].node].name.as_str();
    let mut levels = sent(&drive, Attr::Dimmer);
    levels.sort_by_key(|(_, bytes)| bytes[0]);
    let driven: Vec<Vec<&str>> = levels
        .into_iter()
        .map(|(cells, _)| {
            let [first, last] = cells.unwrap();
            let mut names: Vec<&str> = (first..=last).map(beam).collect();
            names.sort_unstable();
            names
        })
        .collect();
    assert_eq!(driven, [vec!["A1", "A2"], vec!["B1"]]);
    let [red, _] = sent(&drive, Attr::Red)[0].0.unwrap();
    assert_eq!(beam(red), "A1");
    // The nodes stay in the order they are read in, parents first.
    let names: Vec<&str> = built.nodes[1..].iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["Base", "BarA", "BarB", "Sub", "A1", "B1", "A2"]);
}

/// `modes` modes of one channel of `functions` functions, on a geometry of
/// `pixels` places, each name as long as `name`.
fn crowd(modes: usize, pixels: usize, functions: usize, name: &str) -> Vec<u8> {
    let pixels: String = (1..=pixels)
        .map(|i| {
            format!(r#"<GeometryReference Name="P{i}" Geometry="{name}"><Break DMXOffset="{i}"/></GeometryReference>"#)
        })
        .collect();
    let function = r#"<ChannelFunction Attribute="Zoom" Default="0/1"/>"#.repeat(functions);
    let modes: String = (0..modes)
        .map(|i| {
            format!(r#"<DMXMode Name="{i}" Geometry="Base"><DMXChannels><DMXChannel Offset="1" Geometry="{name}"><LogicalChannel Attribute="{name}">{function}</LogicalChannel></DMXChannel></DMXChannels></DMXMode>"#)
        })
        .collect();
    zipped(&format!(
        r#"<GDTF DataVersion="1.2"><FixtureType><Geometries><Geometry Name="Base">{pixels}</Geometry><Beam Name="{name}"/></Geometries><DMXModes>{modes}</DMXModes></FixtureType></GDTF>"#
    ))
}

fn lowered(file: &[u8]) -> Vec<bool> {
    let modes = read_breaks(file).unwrap().modes;
    modes.iter().map(|mode| mode.head.is_ok()).collect()
}

/// A file spells a name, a function and a geometry out once for all the places
/// and modes that have it, so a small one could ask for gigabytes.
#[test]
fn what_a_file_repeats_is_bounded_in_a_mode_and_over_all_of_them() {
    assert_eq!(lowered(&crowd(1, 512, 1, "Pixel")), [true]);
    assert_eq!(lowered(&crowd(1, 512, 1_000, "Pixel")), [false]);
    // The same functions, under names that are short and then long.
    let long = "x".repeat(250);
    assert_eq!(lowered(&crowd(1, 100, 400, "Pixel")), [true]);
    assert_eq!(lowered(&crowd(1, 100, 400, &long)), [false]);

    // Each of these is read alone, and not all of them together.
    let one = crowd(1, 512, 40, "Pixel");
    assert_eq!(lowered(&one), [true]);
    let many = crowd(200, 512, 40, "Pixel");
    assert!(many.len() < 100_000);
    let read = lowered(&many);
    assert!(read[0] && !read[199]);
    // A mode nothing is left for still says where it is patched.
    assert!(read_breaks(&many).unwrap().modes[199].breaks.is_ok());
}
