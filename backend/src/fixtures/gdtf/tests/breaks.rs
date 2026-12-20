//! Modes a fixture needs an address for each DMX break of, from a file to the
//! definition a patch sends.

use luma_fixture::control::Attr;
use luma_scene::patch::{Address, Block, BlockId};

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

fn wide() -> FixtureDefinition {
    let mut file = File::read_breaks(&file_of(&[("Wide", WIDE)])).unwrap();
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
    for (beam, head) in import.beams.iter().zip(&built.heads) {
        let wash = built.nodes[head.node].name == "Wash";
        assert_eq!(beam.beam_angle, if wash { 60.0 } else { 10.0 });
    }
    assert_eq!(import.beams.len(), built.heads.len());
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
