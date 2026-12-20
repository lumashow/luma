use std::collections::BTreeSet;
use std::io::{Cursor, Write};

use luma_mvr::{Address, Matrix, Mvr, Source};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const SCENE: &str = "GeneralSceneDescription.xml";

/// A byte order mark, a comment, a vendor's namespace, CDATA and odd spacing.
const XML: &str = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r
<!-- written by hand -->
<GeneralSceneDescription verMajor=\"1\" verMinor=\"6\">
  <UserData><Data provider=\"Other\">opaque</Data></UserData>
  <Scene>
    <AUXData>
      <Position uuid=\"POS-1\" name=\"LX1\"/>
      <Symdef uuid=\"SYM-1\" name=\"Bit\"><ChildList><Geometry3D fileName=\"cube.glb\"/></ChildList></Symdef>
    </AUXData>
    <Layers><Layer uuid=\"LAYER\" name=\"Rig\"><ChildList>
      <GroupObject uuid=\"GROUP\" name=\"Bar\"><Matrix>{1,0,0}{0,1,0}{0,0,1}{0,2000,5000}</Matrix><ChildList>
        <Fixture uuid=\"SPOT-1\" name=\"Spot &amp; co\" vendor=\"kept\">
          <Matrix> {1,0,0} {0,1,0} {0,0,1} {-1500.000000,0,0} </Matrix>
          <GDTFSpec>Maker@Spot.gdtf</GDTFSpec><GDTFMode>Wide</GDTFMode>
          <Position>pos-1</Position><DMXInvertPan>true</DMXInvertPan>
          <Addresses><Address break=\"1\">1</Address><Address break=\"2\">2.101</Address></Addresses>
          <FixtureID>101A</FixtureID><FixtureIDNumeric>101</FixtureIDNumeric><UnitNumber>1</UnitNumber>
          <v:Rig xmlns:v=\"urn:vendor\" load=\"23.5\"><![CDATA[safety < 1]]></v:Rig>
        </Fixture>
        <Truss uuid=\"TRUSS\"><Geometries><Symbol uuid=\"I-1\" symdef=\"SYM-1\"><Matrix>{0,1,0}{-1,0,0}{0,0,1}{0,0,0}</Matrix></Symbol></Geometries></Truss>
      </ChildList></GroupObject>
    </ChildList></Layer></Layers>
  </Scene>
</GeneralSceneDescription>
";

fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (index, (name, data)) in entries.iter().enumerate() {
        let method = if index % 2 == 0 {
            CompressionMethod::Deflated
        } else {
            CompressionMethod::Stored
        };
        let options = SimpleFileOptions::default().compression_method(method);
        zip.start_file(*name, options).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn sample(xml: &str) -> Vec<u8> {
    archive(&[
        ("cube.glb", b"not really a mesh"),
        (SCENE, xml.as_bytes()),
        ("Maker@Spot.gdtf", &[0, 1, 2, 255].repeat(100)),
        ("notes.vendor", b"unknown\0\xff"),
    ])
}

fn at(x: f64, y: f64, z: f64) -> Matrix {
    Matrix([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.], [x, y, z]])
}

#[test]
fn reads_the_tree_patch_and_file_references() {
    let mvr = Mvr::read(sample(XML)).unwrap();
    let [layer, group, spot, truss] = mvr.objects() else {
        panic!("{:?}", mvr.objects());
    };
    assert_eq!((layer.kind.as_str(), layer.parent), ("Layer", None));
    assert_eq!(
        (group.parent, spot.parent, truss.parent),
        (Some(0), Some(1), Some(1))
    );
    assert_eq!(group.matrix, at(0., 2000., 5000.));
    assert_eq!(spot.matrix, at(-1500., 0., 0.));
    assert_eq!(spot.name, "Spot & co");
    assert_eq!(spot.gdtf_spec.as_deref(), Some("Maker@Spot.gdtf"));
    assert_eq!(spot.gdtf_mode.as_deref(), Some("Wide"));
    assert_eq!(spot.fixture_id.as_deref(), Some("101A"));
    assert_eq!(spot.position.as_deref(), Some("LX1"));
    assert!(spot.invert_pan && !spot.invert_tilt);
    let address = |dmx_break, absolute| Address {
        dmx_break,
        absolute,
    };
    assert_eq!(spot.addresses, [address(1, 1), address(2, 613)]);
    assert_eq!(truss.geometry[0].source, Source::Symbol("SYM-1".into()));
    assert_eq!(
        mvr.symdefs()[0].geometry[0].source,
        Source::File("cube.glb".into())
    );
    assert_eq!(mvr.file("cube.glb").unwrap(), b"not really a mesh");
    assert!(mvr.file("missing.glb").is_err());
}

#[test]
fn what_no_field_holds_is_named() {
    let mvr = Mvr::read(sample(XML)).unwrap();
    let names = |set: &BTreeSet<String>| set.iter().cloned().collect::<Vec<_>>();
    let [_, group, spot, truss] = mvr.objects() else {
        panic!("{:?}", mvr.objects());
    };
    assert_eq!(names(&spot.ignored), ["Rig", "UnitNumber", "vendor"]);
    assert!(group.ignored.is_empty() && truss.ignored.is_empty());
    assert_eq!(names(mvr.ignored()), ["UserData"]);

    let quiet = XML
        .replace(">1</UnitNumber>", ">0</UnitNumber>")
        .replace("<AUXData>", "<AUXData><Class uuid=\"C\" name=\"Stage\"/>");
    let mvr = Mvr::read(sample(&quiet)).unwrap();
    assert_eq!(names(&mvr.objects()[2].ignored), ["Rig", "vendor"]);
    assert_eq!(names(mvr.ignored()), ["Class", "UserData"]);
}

#[test]
fn a_blank_address_is_unpatched() {
    for blank in ["", "0", "0.0"] {
        let mvr = Mvr::read(sample(&XML.replace("2.101", blank))).unwrap();
        assert_eq!(mvr.objects()[2].addresses[1].absolute, 0);
    }
}

#[test]
fn a_prefix_does_not_hide_an_object() {
    let prefixed = r#"<m:GeneralSceneDescription xmlns:m="urn:mvr" verMajor="1">
        <m:Scene><m:Layers><m:Layer uuid="L"/></m:Layers></m:Scene>
        </m:GeneralSceneDescription>"#;
    let mvr = Mvr::read(sample(prefixed)).unwrap();
    assert_eq!(mvr.objects()[0].kind, "Layer");
}

#[test]
fn refuses_hostile_and_ambiguous_files() {
    let refused = |bytes: Vec<u8>| Mvr::read(bytes).unwrap_err().to_string();
    let with = |from: &str, to: &str| refused(sample(&XML.replace(from, to)));

    let long = "x".repeat(20_000);
    assert!(with("cube.glb", &long).contains("geometry reference"));
    assert!(with("SYM-1", &long).contains("geometry reference"));

    let bindings = r#"<a xmlns:p="urn:test"/>"#.repeat(12_000);
    assert!(with("opaque", &bindings).contains("namespace"));
    refused(b"not a zip".to_vec());
    refused(archive(&[("cube.glb", b"")]));
    assert!(with("verMajor=\"1\"", "verMajor=\"2\"").contains("1.x"));
    assert!(with("uuid=\"TRUSS\"", "uuid=\"spot-1\"").contains("two objects"));
    assert!(with("uuid=\"TRUSS\"", "").contains("no uuid"));
    assert!(with("{0,2000,5000}", "{0,2000,inf}").contains("matrix"));
    assert!(with("{0,2000,5000}", "{0,2000}").contains("matrix"));
    assert!(with("2.101", "2.513").contains("DMX address"));
    assert!(with(
        "<GeneralSceneDescription",
        "<!DOCTYPE x []><GeneralSceneDescription"
    )
    .contains("DTD"));

    // Nesting that would overflow a recursive reader.
    let (open, close) = (
        "<GroupObject uuid=\"n{}\"><ChildList>",
        "</ChildList></GroupObject>",
    );
    let nested: String = (0..10_000)
        .map(|i| open.replace("{}", &i.to_string()))
        .collect();
    let deep = format!("<Layers>{nested}{}</Layers>", close.repeat(10_000));
    let start = XML.find("<Layers>").unwrap();
    let end = XML.find("</Layers>").unwrap() + "</Layers>".len();
    assert!(refused(sample(&XML.replace(&XML[start..end], &deep))).contains("deeply"));

    // Small on disk, large once inflated.
    let bomb = " ".repeat((32 << 20) + 1);
    assert!(refused(archive(&[(SCENE, bomb.as_bytes())])).contains("too large"));

    // The writer will not make two entries of one name, so rename one after.
    let mut twice = archive(&[(SCENE, XML.as_bytes()), ("a.bin", b"1"), ("b.bin", b"2")]);
    for i in 0..twice.len() - 5 {
        if &twice[i..i + 5] == b"b.bin" {
            twice[i] = b'a';
        }
    }
    assert!(refused(twice).contains("same name"));
}

#[test]
fn many_entries_are_read_within_one_limit() {
    let mvr = Mvr::read(sample(XML)).unwrap();
    let wanted = |name: &str| name.ends_with(".glb") || name.ends_with(".vendor");
    let files = mvr.files(wanted, 26).unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files["cube.glb"], b"not really a mesh");
    assert_eq!(files["notes.vendor"], b"unknown\0\xff");
    assert!(mvr.files(wanted, 25).is_err());
}

#[test]
fn a_numeric_console_id_fills_a_blank_and_never_replaces_a_name() {
    for (id, expected, lost) in [
        ("", "101", false),
        ("A0101", "A0101", false),
        ("Spot", "Spot", true),
    ] {
        let xml = XML.replace(">101A<", &format!(">{id}<"));
        let mvr = Mvr::read(sample(&xml)).unwrap();
        let spot = &mvr.objects()[2];
        assert_eq!(spot.fixture_id.as_deref(), Some(expected));
        assert_eq!(spot.ignored.contains("FixtureIDNumeric"), lost);
    }
}

#[test]
fn axis_flags_accept_boolean_and_numeric_spellings() {
    for (pan, tilt) in [("1", "0"), ("True", "False")] {
        let xml = XML.replace(
            ">true</DMXInvertPan>",
            &format!(">{pan}</DMXInvertPan><DMXInvertTilt>{tilt}</DMXInvertTilt>"),
        );
        let mvr = Mvr::read(sample(&xml)).unwrap();
        let spot = &mvr.objects()[2];
        assert!(spot.invert_pan && !spot.invert_tilt);
    }
}
