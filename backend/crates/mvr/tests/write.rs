use std::collections::BTreeMap;

use luma_mvr::{
    Address, Content, Fixture, Geometry, Layer, Matrix, Mvr, SceneNode, Source, Symdef,
};

fn uuid(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012x}")
}

fn node(n: u32, name: &str, content: Content) -> SceneNode {
    SceneNode {
        uuid: uuid(n),
        name: name.into(),
        matrix: Matrix([
            [0., 1., 0.],
            [-1., 0., 0.],
            [0., 0., 1.],
            [f64::from(n), 0.1 + 0.2, -1e-9],
        ]),
        child_position: None,
        content,
        children: vec![],
    }
}

fn group(n: u32, name: &str, children: Vec<SceneNode>) -> SceneNode {
    SceneNode {
        children,
        ..node(n, name, Content::Group)
    }
}

fn drawn(file: &str) -> Geometry {
    Geometry {
        source: Source::File(file.into()),
        matrix: Matrix::default(),
    }
}

fn fixture(addresses: &[(u32, u32)]) -> Fixture {
    Fixture {
        geometry: None,
        gdtf: "Maker@Spot & co.gdtf".into(),
        mode: "Wide <16\u{a0}bit>".into(),
        fixture_id: "A101".into(),
        focus: None,
        multipatch: None,
        addresses: addresses
            .iter()
            .map(|&(dmx_break, absolute)| Address {
                dmx_break,
                absolute,
            })
            .collect(),
        invert_pan: false,
        invert_tilt: false,
    }
}

fn layer(children: Vec<SceneNode>) -> Layer {
    Layer {
        uuid: uuid(1),
        name: "Rig".into(),
        matrix: Matrix::default(),
        children,
    }
}

fn files() -> BTreeMap<String, Vec<u8>> {
    BTreeMap::from([
        ("Maker@Spot & co.gdtf".into(), vec![0, 1, 2, 255]),
        ("deck.glb".into(), b"not really a mesh".to_vec()),
    ])
}

#[test]
fn what_is_written_reads_back() {
    let name = "Spot \"<1>\" & co\t\r\nend ]]>";
    let deck = SceneNode {
        children: vec![node(
            7,
            "Case",
            Content::SceneObject(vec![drawn("deck.glb")]),
        )],
        ..node(6, "Deck", Content::SceneObject(vec![drawn("deck.glb")]))
    };
    let bar = group(
        2,
        "Bar",
        vec![
            group(
                3,
                "Inner",
                vec![node(
                    4,
                    name,
                    Content::Fixture(fixture(&[(0, 1), (1, 613)])),
                )],
            ),
            node(5, "Spare", Content::Fixture(fixture(&[]))),
            deck,
        ],
    );
    let shifted = Layer {
        uuid: uuid(8),
        name: "Empty".into(),
        matrix: node(8, "", Content::Group).matrix,
        children: vec![],
    };
    let input = [layer(vec![bar]), shifted.clone()];
    let mvr = Mvr::new(&input, &[], &files()).unwrap();

    let [root, bar, inner, spot, spare, deck, case, empty] = mvr.objects() else {
        panic!("{:?}", mvr.objects());
    };
    assert_eq!(
        [root, bar, inner, spot, spare, deck, case, empty].map(|o| (o.kind.as_str(), o.parent)),
        [
            ("Layer", None),
            ("GroupObject", Some(0)),
            ("GroupObject", Some(1)),
            ("Fixture", Some(2)),
            ("Fixture", Some(1)),
            ("SceneObject", Some(1)),
            ("SceneObject", Some(5)),
            ("Layer", None),
        ]
    );
    assert_eq!(root.matrix, Matrix::default());
    assert_eq!(empty.matrix, shifted.matrix);
    // Nothing is written that its own reader does not know.
    assert!(mvr.objects().iter().all(|o| o.ignored.is_empty()));
    assert!(mvr.ignored().is_empty());
    assert_eq!((spot.uuid.clone(), spot.name.as_str()), (uuid(4), name));
    assert_eq!(spot.matrix, node(4, "", Content::Group).matrix);
    let given = fixture(&[(0, 1), (1, 613)]);
    assert_eq!(spot.gdtf_spec.as_deref(), Some(given.gdtf.as_str()));
    assert_eq!(spot.gdtf_mode.as_deref(), Some(given.mode.as_str()));
    assert_eq!(spot.fixture_id.as_deref(), Some("A101"));
    let xml = mvr.file("GeneralSceneDescription.xml").unwrap();
    let doc = roxmltree::Document::parse(std::str::from_utf8(&xml).unwrap()).unwrap();
    let child = |parent: &str, field: &str| {
        let node = doc.descendants().find(|n| n.has_tag_name(parent)).unwrap();
        node.children()
            .find(|n| n.has_tag_name(field))
            .unwrap()
            .text()
    };
    assert_eq!(child("Fixture", "FixtureIDNumeric"), Some("101"));
    assert_eq!(child("SceneObject", "FixtureID"), None);
    assert_eq!(child("SceneObject", "FixtureIDNumeric"), Some("0"));
    assert_eq!(spot.addresses, given.addresses);
    assert!(spare.addresses.is_empty());
    assert_eq!(deck.geometry[0].source, Source::File("deck.glb".into()));
    for (name, data) in files() {
        assert_eq!(mvr.file(&name).unwrap(), data);
    }

    assert_eq!(
        Mvr::new(&input, &[], &files()).unwrap().bytes(),
        mvr.bytes()
    );
}

/// Each axis of each light is its own.
#[test]
fn an_inverted_axis_reads_back_as_that_axis() {
    for (invert_pan, invert_tilt) in [(false, false), (true, false), (false, true), (true, true)] {
        let light = Fixture {
            invert_pan,
            invert_tilt,
            ..fixture(&[(0, 1)])
        };
        let mvr = Mvr::new(
            &[layer(vec![
                node(2, "a", Content::Fixture(light)),
                node(3, "b", Content::Fixture(fixture(&[(0, 100)]))),
            ])],
            &[],
            &files(),
        )
        .unwrap();
        let [_, a, b] = mvr.objects() else {
            panic!("{:?}", mvr.objects());
        };
        assert_eq!((a.invert_pan, a.invert_tilt), (invert_pan, invert_tilt));
        assert!(!b.invert_pan && !b.invert_tilt);
        assert_eq!(a.addresses[0].absolute, 1);
    }
}

#[test]
fn a_role_reads_back_drawn_or_not_and_a_fixture_names_its_focus_point() {
    let aimed = Fixture {
        focus: Some(uuid(9)),
        ..fixture(&[])
    };
    let drawn = || vec![drawn("deck.glb")];
    let children = vec![
        SceneNode {
            children: vec![node(3, "Spot", Content::Fixture(aimed))],
            ..node(2, "Bare", Content::Truss(vec![]))
        },
        node(4, "Box", Content::Truss(drawn())),
        node(5, "Wall", Content::VideoScreen(drawn())),
        node(9, "Centre", Content::FocusPoint(vec![])),
    ];
    let mvr = Mvr::new(&[layer(children)], &[], &files()).unwrap();
    let read: Vec<_> = mvr.objects()[1..]
        .iter()
        .map(|o| (o.kind.as_str(), o.geometry.len(), o.focus.clone()))
        .collect();
    assert_eq!(
        read,
        [
            ("Truss", 0, None),
            ("Fixture", 0, Some(uuid(9))),
            ("Truss", 1, None),
            ("VideoScreen", 1, None),
            ("FocusPoint", 0, None),
        ]
    );
    assert!(mvr.objects().iter().all(|o| o.ignored.is_empty()));
}

#[test]
fn refuses_what_would_lose_or_garble_something() {
    let refused = |children, files: &BTreeMap<String, Vec<u8>>| {
        Mvr::new(&[layer(children)], &[], files)
            .unwrap_err()
            .to_string()
    };
    let one = |content| refused(vec![node(2, "a", content)], &files());
    let patched = |edit: fn(&mut Fixture)| {
        let mut f = fixture(&[(0, 1)]);
        edit(&mut f);
        one(Content::Fixture(f))
    };

    assert!(patched(|f| f.gdtf = "Other.gdtf".into()).contains("not a .gdtf file given"));
    assert!(patched(|f| f.gdtf = "deck.glb".into()).contains("not a .gdtf file given"));
    let missing = Content::SceneObject(vec![drawn("gone.glb")]);
    assert!(one(missing).contains("not a .glb file given"));
    // Nothing has the first UUID, and the second is the layer's.
    assert!(patched(|f| f.focus = Some(uuid(3))).contains("focus point"));
    assert!(patched(|f| f.focus = Some(uuid(1))).contains("focus point"));
    let over = SceneNode {
        children: vec![group(3, "g", vec![])],
        ..node(2, "Centre", Content::FocusPoint(vec![]))
    };
    assert!(refused(vec![over], &files()).contains("under it"));
    assert!(patched(|f| f.mode = " ".into()).contains("mode"));
    assert!(patched(|f| f.fixture_id.clear()).contains("fixture ID"));
    assert!(patched(|f| f.addresses[0].absolute = 0).contains("address"));
    assert!(patched(|f| f.addresses.push(f.addresses[0])).contains("address"));

    let group = |n| group(n, "g", vec![]);
    let mut bad = group(2);
    bad.uuid = "GROUP".into();
    assert!(refused(vec![bad], &files()).contains("UUID"));
    let mut nil = group(2);
    nil.uuid = "00000000-0000-0000-0000-000000000000".into();
    assert!(refused(vec![nil], &files()).contains("UUID"));
    let mut same = group(10);
    same.uuid = same.uuid.to_uppercase();
    assert!(refused(vec![group(10), same], &files()).contains("two objects"));
    assert!(refused(vec![group(1)], &files()).contains("two objects"));
    let mut bent = group(2);
    bent.matrix.0[3][0] = f64::INFINITY;
    assert!(refused(vec![bent], &files()).contains("matrix"));
    let mut bell = group(2);
    bell.name = "\u{7}".into();
    assert!(refused(vec![bell], &files()).contains("XML"));

    for name in [
        "a/b.glb",
        "..\\b.glb",
        ".glb",
        "mesh.3ds",
        "mesh",
        "a?.glb",
        " deck.glb",
    ] {
        let files = BTreeMap::from([(name.to_owned(), vec![])]);
        assert!(refused(vec![], &files).contains("file name"), "{name}");
    }
    let twice = BTreeMap::from([("a.glb".into(), vec![]), ("A.glb".into(), vec![])]);
    assert!(refused(vec![], &twice).contains("but for case"));

    let deep = (2..200).fold(group(200), |inside, n| SceneNode {
        children: vec![inside],
        ..group(n)
    });
    assert!(refused(vec![deep], &files()).contains("deeply"));
}

/// A multipatch goes by the number of the fixture it names, so it may have
/// none of its own, and its address is still its own.
#[test]
fn a_multipatch_names_its_fixture_and_needs_no_number() {
    let child = |multipatch: Option<String>| Fixture {
        fixture_id: String::new(),
        multipatch,
        ..fixture(&[(0, 41)])
    };
    let scene = |child| {
        let parent = node(2, "Parent", Content::Fixture(fixture(&[(0, 1)])));
        let child = node(3, "Child", Content::Fixture(child));
        Mvr::new(&[layer(vec![parent, child])], &[], &files())
    };
    assert!(scene(child(None)).is_err());
    assert!(scene(child(Some("2".into()))).is_err());

    let mvr = scene(child(Some(uuid(2)))).unwrap();
    let [_, parent, child] = mvr.objects() else {
        panic!("{:?}", mvr.objects());
    };
    assert_eq!(parent.multipatch, None);
    assert_eq!(child.multipatch, Some(uuid(2)));
    assert_eq!(child.fixture_id, None);
    assert_eq!(child.addresses, fixture(&[(0, 41)]).addresses);
}

/// Only a fixture and a truss can be on a part of their parent.
#[test]
fn a_place_on_a_parents_geometry_is_written_where_the_format_has_one() {
    let on = |node: SceneNode| SceneNode {
        child_position: Some("Base.A & B".into()),
        ..node
    };
    let lamp = node(3, "Lamp", Content::Fixture(fixture(&[])));
    let rail = node(4, "Rail", Content::Truss(vec![drawn("deck.glb")]));
    let carrier = SceneNode {
        children: vec![on(lamp), on(rail)],
        ..node(2, "Head", Content::Fixture(fixture(&[])))
    };
    let mvr = Mvr::new(&[layer(vec![carrier])], &[], &files()).unwrap();
    let [_, head, lamp, rail] = mvr.objects() else {
        panic!("{:?}", mvr.objects());
    };
    assert_eq!(head.child_position, None);
    for (object, kind) in [(lamp, "Fixture"), (rail, "Truss")] {
        assert_eq!(object.kind, kind);
        assert_eq!(object.child_position.as_deref(), Some("Base.A & B"));
        assert!(object.ignored.is_empty());
    }
    for other in [
        Content::Group,
        Content::SceneObject(vec![drawn("deck.glb")]),
        Content::VideoScreen(vec![]),
        Content::FocusPoint(vec![]),
    ] {
        let other = node(3, "Other", other);
        let scene = |child| {
            let head = node(2, "Head", Content::Fixture(fixture(&[])));
            let head = SceneNode {
                children: vec![child],
                ..head
            };
            Mvr::new(&[layer(vec![head])], &[], &files())
        };
        assert!(scene(other.clone()).is_ok());
        assert!(scene(on(other)).is_err());
    }
}

#[test]
fn a_symbol_is_written_once_and_placed_by_each_matrix() {
    let symdef = Symdef {
        uuid: uuid(20),
        name: "Deck & rail".into(),
        geometry: vec![drawn("deck.glb")],
    };
    let used = |matrix| Geometry {
        source: Source::Symbol(symdef.uuid.clone()),
        matrix,
    };
    let bent = Matrix([[-2., 0., 0.], [0.25, 1., 0.], [0., 0., 1.], [0., 0.5, 7.]]);
    let light = Fixture {
        geometry: Some(used(bent)),
        ..fixture(&[])
    };
    let input = [layer(vec![
        node(2, "a", Content::SceneObject(vec![used(Matrix::default())])),
        node(3, "b", Content::SceneObject(vec![used(bent)])),
        node(4, "c", Content::Fixture(light)),
    ])];
    let mvr = Mvr::new(&input, std::slice::from_ref(&symdef), &files()).unwrap();
    assert_eq!(mvr.symdefs(), [symdef.clone()]);
    for (object, matrix) in mvr.objects()[1..]
        .iter()
        .zip([Matrix::default(), bent, bent])
    {
        assert_eq!(object.geometry, [used(matrix)]);
    }
    assert!(mvr.objects().iter().all(|o| o.ignored.is_empty()));
    // Each placing has an id of its own.
    let xml = mvr.file("GeneralSceneDescription.xml").unwrap();
    let doc = roxmltree::Document::parse(std::str::from_utf8(&xml).unwrap()).unwrap();
    let mut ids: Vec<_> = doc
        .descendants()
        .filter_map(|n| n.attribute("uuid"))
        .collect();
    let all = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!((all, ids.len()), (8, 8));

    let error = Mvr::new(&input, &[], &files()).unwrap_err().to_string();
    assert!(error.contains("symbol"), "{error}");
}
