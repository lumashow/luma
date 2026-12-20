//! Modes with an address for each DMX break, on invented fixtures: what each
//! channel drives, and the break and slot it is sent at.

use std::io::{Cursor, Write};

use glam::Vec3;
use luma_fixture::control::{Attr, Resolved};
use luma_gdtf::{drives, read, Drive, Refused};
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
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("description.xml", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(xml.as_bytes()).unwrap();
    zip.finish().unwrap().into_inner()
}

/// The one mode as a [`Drive`], which no caller with one address is given.
fn drive(geometries: &str, channels: &[Channel]) -> Result<Drive, Refused> {
    let file = gdtf(geometries, channels);
    let mode = read(&file).unwrap().modes.remove(0);
    assert!(mode.head.is_err());
    let drive = drives(&file).unwrap().remove(0);
    if let Ok(drive) = &drive {
        assert_eq!(mode.breaks.as_ref(), Ok(&drive.breaks));
    }
    drive
}

fn resolved(drive: &Drive) -> Resolved {
    drive.flat.control.resolve("Standard").unwrap()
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
    let worlds = library::worlds(&drive.flat.built, &[]);
    let cell_at = |x: f32| {
        let mut cells = 0..4;
        let found = cells.find(|&i| {
            let (p, _) = library::beam(&drive.flat.built, &worlds, i as usize).unwrap();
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
    let mut angles: Vec<f64> = drive.beams.iter().map(|b| b.beam_angle).collect();
    assert_eq!(drive.beams.len(), drive.flat.built.heads.len());
    angles.sort_by(f64::total_cmp);
    assert_eq!(angles, [10.0, 40.0, 40.0, 40.0]);
    let worlds = drive.flat.built.world_matrices(&[0.0, 60.0]);
    let ways: Vec<Vec3> = (0..4)
        .map(|i| library::beam(&drive.flat.built, &worlds, i).unwrap().1)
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
                    let node = drive.flat.built.heads[i as usize].node;
                    drive.flat.built.nodes[node].name.clone()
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
    let drive = drives(&file).unwrap().remove(0).unwrap();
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

/// Each place of a channel has all its functions, so a file of a few of both
/// would leave millions of notes.
#[test]
fn what_references_repeat_is_bounded() {
    let pixels: String = (1..=512)
        .map(|i| {
            format!(r#"<GeometryReference Name="P{i}" Geometry="Pixel"><Break DMXOffset="{i}"/></GeometryReference>"#)
        })
        .collect();
    let geometries = format!(r#"<Geometry Name="Base">{pixels}</Geometry><Beam Name="Pixel"/>"#);
    let file = |functions: usize| {
        let function = "<ChannelFunction Attribute=\"Zoom\" Default=\"0/1\"/>".repeat(functions);
        let xml = format!(
            r#"<GDTF DataVersion="1.2"><FixtureType><Geometries>{geometries}</Geometries><DMXModes><DMXMode Name="Standard" Geometry="Base"><DMXChannels><DMXChannel Offset="1" Geometry="Pixel"><LogicalChannel Attribute="Zoom">{function}</LogicalChannel></DMXChannel></DMXChannels></DMXMode></DMXModes></FixtureType></GDTF>"#
        );
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("description.xml", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(xml.as_bytes()).unwrap();
        drives(&zip.finish().unwrap().into_inner())
            .unwrap()
            .remove(0)
    };
    assert_eq!(file(1).unwrap().flat.built.cells.len(), 512);
    assert!(file(10_000).unwrap_err().0.contains("too many functions"));
}
