//! Modes patched at more than one address, on invented fixtures.

use std::io::{Cursor, Write};

use luma_gdtf::{read, Break, Breaks, Mode};
use zip::{write::SimpleFileOptions, ZipWriter};

/// `channels` are each `(DMXBreak, Offset, Geometry)`.
fn mode(geometries: &str, channels: &[(&str, &str, &str)]) -> Mode {
    let channels: String = channels
        .iter()
        .map(|(number, offset, geometry)| {
            format!(
                r#"<DMXChannel DMXBreak="{number}" Offset="{offset}" Geometry="{geometry}"><LogicalChannel Attribute="Dimmer"><ChannelFunction Attribute="Dimmer" Default="0/1"/></LogicalChannel></DMXChannel>"#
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
    let file = read(&zip.finish().unwrap().into_inner()).unwrap();
    file.modes.into_iter().next().unwrap()
}

/// `Break`s, each `(DMXBreak, DMXOffset)`.
fn reference(name: &str, to: &str, breaks: &[(u32, usize)]) -> String {
    let breaks: String = breaks
        .iter()
        .map(|(number, offset)| format!(r#"<Break DMXBreak="{number}" DMXOffset="{offset}"/>"#))
        .collect();
    format!(r#"<GeometryReference Name="{name}" Geometry="{to}">{breaks}</GeometryReference>"#)
}

fn pixels(references: &[String]) -> String {
    format!(
        r#"<Geometry Name="Base"><Beam Name="Beam"/>{}</Geometry><Beam Name="Pixel"/>"#,
        references.concat()
    )
}

const PLAIN: &str = r#"<Geometry Name="Base"><Beam Name="Beam"/></Geometry>"#;

/// Each break's number and footprint.
fn spans(mode: &Mode) -> Vec<(u32, usize)> {
    let breaks = mode.breaks.as_ref().unwrap().as_slice();
    breaks.iter().map(|b| (b.number, b.footprint)).collect()
}

/// What every patch path asks of a mode before it gives it one address.
fn patches_at_one_address(mode: &Mode) -> bool {
    mode.footprint.is_some() || mode.head.is_ok()
}

#[test]
fn a_mode_with_one_address_is_one_break_of_its_footprint() {
    let mode = mode(PLAIN, &[("1", "1", "Beam"), ("1", "4,5", "Base")]);
    assert!(mode.head.is_ok());
    assert_eq!(mode.footprint, Some(5));
    assert_eq!(spans(&mode), [(1, 5)]);
}

#[test]
fn each_break_has_its_own_span_and_the_mode_has_no_single_address() {
    let mode = mode(
        PLAIN,
        &[
            ("4", "1,3", "Base"),
            ("1", "1", "Beam"),
            ("1", "512", "Base"),
        ],
    );
    assert_eq!(spans(&mode), [(1, 512), (4, 3)]);
    assert!(!patches_at_one_address(&mode));
}

#[test]
fn every_slot_of_every_break_has_one_flat_index() {
    let mode = mode(
        PLAIN,
        &[("1", "3", "Beam"), ("2", "2", "Base"), ("7", "1", "Base")],
    );
    let breaks: Breaks = mode.breaks.unwrap();
    let mut flat = 0;
    for &Break {
        number, footprint, ..
    } in breaks.as_slice()
    {
        for slot in 0..footprint {
            assert_eq!(breaks.flat(number, slot), Some(flat));
            assert_eq!(breaks.locate(flat), Some((number, slot)));
            flat += 1;
        }
        assert_eq!(breaks.flat(number, footprint), None);
    }
    assert_eq!(flat, 6);
    assert_eq!(breaks.locate(flat), None);
    assert_eq!(breaks.flat(3, 0), None);
}

#[test]
fn a_reference_repeats_its_channels_at_its_offset_in_each_break() {
    let geometries = pixels(&[
        reference("P1", "Pixel", &[(1, 5), (2, 1)]),
        reference("P2", "Pixel", &[(1, 6), (2, 4)]),
    ]);
    let mode = mode(
        &geometries,
        &[
            ("1", "1", "Base"),
            ("1", "1", "Pixel"),
            ("2", "1", "Pixel"),
            ("2", "2,3", "Pixel"),
        ],
    );
    assert_eq!(spans(&mode), [(1, 6), (2, 6)]);
    assert!(!patches_at_one_address(&mode));
}

/// The same references serve a mode of numbered channels and one of
/// "Overwrite", whose `Break` is the last.
#[test]
fn overwrite_takes_the_last_break_of_the_reference() {
    let geometries = pixels(&[
        reference("P1", "Pixel", &[(1, 1), (1, 1)]),
        reference("P2", "Pixel", &[(1, 5), (1, 4)]),
        reference("P3", "Pixel", &[(1, 9), (2, 1)]),
    ]);
    let numbered = mode(&geometries, &[("1", "1", "Pixel")]);
    assert_eq!(spans(&numbered), [(1, 9)]);
    let overwrite = mode(&geometries, &[("Overwrite", "1,2,3", "Pixel")]);
    assert_eq!(spans(&overwrite), [(1, 6), (2, 3)]);
    for mode in [numbered, overwrite] {
        assert!(!patches_at_one_address(&mode));
    }
}

#[test]
fn an_offset_past_the_break_matters_only_where_a_channel_uses_it() {
    let geometries = pixels(&[reference("P1", "Pixel", &[(1, 600), (3, 1)])]);
    let used = mode(&geometries, &[("1", "1", "Pixel")]).breaks;
    assert!(used.unwrap_err().to_string().contains("reaches slot 600"));
    let unused = mode(&geometries, &[("Overwrite", "1", "Pixel")]);
    assert_eq!(spans(&unused), [(3, 1)]);
}

#[test]
fn a_channel_with_no_address_takes_no_slot() {
    let mode = mode(PLAIN, &[("1", "1", "Beam"), ("2", "", "Base")]);
    assert_eq!(spans(&mode), [(1, 1)]);
    assert!(patches_at_one_address(&mode));
}

#[test]
fn slots_that_are_not_certain_are_refused_with_the_reason() {
    let one = |breaks| pixels(&[reference("P1", "Pixel", breaks)]);
    let pixel = |number| (number, "1", "Pixel");
    let nested = r#"<Geometry Name="Base"><GeometryReference Name="A" Geometry="Arm"><Break/></GeometryReference></Geometry>
<Geometry Name="Arm"><GeometryReference Name="P" Geometry="Pixel"><Break/></GeometryReference></Geometry><Beam Name="Pixel"/>"#;
    let looped = r#"<Geometry Name="Base"><GeometryReference Name="A" Geometry="Arm"/></Geometry>
<Geometry Name="Arm"><GeometryReference Name="B" Geometry="Arm"/><GeometryReference Name="C" Geometry="Arm"/></Geometry>"#;
    let twins = r#"<Geometry Name="Base"><Beam Name="Beam"/><Beam Name="Beam"/></Geometry>"#;
    let ambiguous = r#"<Geometry Name="Base"><Beam Name="Pixel"/><GeometryReference Name="A" Geometry="Arm"><Break DMXOffset="2"/></GeometryReference></Geometry>
<Geometry Name="Arm"><Beam Name="Pixel"/></Geometry>"#;
    let overlap = pixels(&[
        reference("P1", "Pixel", &[(2, 1)]),
        reference("P2", "Pixel", &[(2, 2)]),
    ]);
    let cases = [
        (
            mode(PLAIN, &[("2", "1,2", "Base"), ("2", "2", "Beam")]),
            "break 2 uses slot 2 twice",
        ),
        (
            mode(&overlap, &[("2", "1,2", "Pixel")]),
            "break 2 uses slot 2 twice",
        ),
        (
            mode(&one(&[(2, 512)]), &[("2", "1,2", "Pixel")]),
            "break 2 reaches slot 513",
        ),
        (mode(PLAIN, &[("2", "513", "Beam")]), "Offset"),
        (mode(PLAIN, &[("0", "1", "Beam")]), "\"0\" is not"),
        (
            mode(PLAIN, &[("Overwrite", "1", "Beam")]),
            "\"Overwrite\" is not",
        ),
        (mode(PLAIN, &[("1", "1", "Pixel")]), "no geometry \"Pixel\""),
        (mode(twins, &[("1", "1", "Beam")]), "two geometries"),
        (mode(&one(&[]), &[pixel("1")]), "has no Break"),
        (mode(&one(&[(1, 1)]), &[pixel("2")]), "has no Break 2"),
        (mode(&one(&[(1, 0)]), &[pixel("1")]), "DMXOffset"),
        (
            mode(&one(&[(1, 1), (1, 5), (1, 9)]), &[pixel("1")]),
            "repeats Break 1",
        ),
        (mode(ambiguous, &[pixel("1")]), "two geometries"),
        (mode(nested, &[pixel("1")]), "inside a referenced geometry"),
        (mode(looped, &[("1", "1", "Base")]), "too many geometries"),
    ];
    for (mode, why) in cases {
        let got = mode.breaks.expect_err(why).to_string();
        assert!(got.contains(why), "{got:?} for {why:?}");
    }
}

#[test]
fn repeated_geometry_is_bounded_in_names_and_attributes() {
    let read = |beam: &str| {
        let refs = reference("P", "Pixel", &[]).repeat(128);
        mode(
            &format!(
                r#"<Geometry Name="Base">{refs}</Geometry><Geometry Name="Pixel">{beam}</Geometry>"#
            ),
            &[],
        )
        .breaks
    };
    assert!(read(r#"<Beam Name="Lens"/>"#).is_ok());
    let long = "x".repeat(4096);
    assert!(read(&format!(r#"<Beam Name="{long}"/>"#)).is_err());
    let attrs: String = (0..1024).map(|i| format!(r#" a{i}="0""#)).collect();
    assert!(read(&format!(r#"<Beam{attrs} Name="Lens"/>"#)).is_err());
}
