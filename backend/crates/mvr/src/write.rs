//! Writes a new MVR 1.6 archive.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::io::{Cursor, Write as _};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

use crate::{
    error, Address, Error, Geometry, Matrix, Mvr, Source, Symdef, MAX_DEPTH, MAX_ENTRIES, MAX_FILE,
    SCENE,
};

/// A layer of a new scene. Every UUID is the caller's, so that exporting the
/// same thing again names it the same.
#[derive(Debug, Clone)]
pub struct Layer {
    pub uuid: String,
    pub name: String,
    pub matrix: Matrix,
    pub children: Vec<SceneNode>,
}

#[derive(Debug, Clone)]
pub struct SceneNode {
    pub uuid: String,
    pub name: String,
    /// In MVR space, relative to the parent. See [`Matrix`].
    pub matrix: Matrix,
    /// The geometry of the parent's GDTF that `matrix` is relative to instead.
    /// Only for a fixture or a truss: nothing else may say so in an MVR.
    pub child_position: Option<String>,
    pub content: Content,
    pub children: Vec<SceneNode>,
}

#[derive(Debug, Clone)]
pub enum Content {
    Group,
    /// A `SceneObject` of models and symbols.
    SceneObject(Vec<Geometry>),
    /// As a `SceneObject`, and drawn or not.
    Truss(Vec<Geometry>),
    VideoScreen(Vec<Geometry>),
    /// What a fixture is aimed at. It has nothing under it.
    FocusPoint(Vec<Geometry>),
    Fixture(Fixture),
}

#[derive(Debug, Clone)]
pub struct Fixture {
    /// The `.gdtf` file that describes it.
    pub gdtf: String,
    /// An explicit model for a light whose housing is unavailable.
    pub geometry: Option<Geometry>,
    /// The name of a DMX mode in that file.
    pub mode: String,
    /// Empty only for one that goes by the number of its `multipatch`.
    pub fixture_id: String,
    /// The UUID of a [`Content::FocusPoint`] of the scene.
    pub focus: Option<String>,
    /// The UUID of the fixture whose number this goes by.
    pub multipatch: Option<String>,
    /// One per DMX break. None for a fixture that is not patched.
    pub addresses: Vec<Address>,
    pub invert_pan: bool,
    pub invert_tilt: bool,
}

impl Fixture {
    /// The number written alongside a console id such as A101 or 101A.
    #[must_use]
    pub fn numeric_id(id: &str) -> u32 {
        id.trim_matches(|c: char| !c.is_ascii_digit())
            .parse()
            .unwrap_or(0)
    }
}

impl Mvr {
    /// A new archive: the scene, the symbols its objects place, and `files` by
    /// the names both use for them. The same input gives the same bytes. The files are stored as they
    /// are; whether a GDTF has the mode named is not checked.
    pub fn new(
        layers: &[Layer],
        symdefs: &[Symdef],
        files: &BTreeMap<String, Vec<u8>>,
    ) -> Result<Self, Error> {
        check_files(files)?;
        let names = Names { symdefs, files };
        let mut xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <GeneralSceneDescription verMajor=\"1\" verMinor=\"6\" provider=\"Luma\" \
             providerVersion=\"{}\"><Scene>",
            env!("CARGO_PKG_VERSION"),
        );
        if !symdefs.is_empty() {
            xml.push_str("<AUXData>");
            for symdef in symdefs {
                let (uuid, name) = (guid(&symdef.uuid)?, escape(&symdef.name)?);
                let _ = write!(xml, "<Symdef uuid=\"{uuid}\" name=\"{name}\"><ChildList>");
                names.write_geometry(&mut xml, uuid, &symdef.geometry)?;
                xml.push_str("</ChildList></Symdef>");
            }
            xml.push_str("</AUXData>");
        }
        xml.push_str("<Layers>");
        for layer in layers {
            let _ = write!(
                xml,
                "<Layer uuid=\"{}\" name=\"{}\">",
                guid(&layer.uuid)?,
                escape(&layer.name)?,
            );
            if layer.matrix != Matrix::default() {
                let _ = write!(xml, "<Matrix>{}</Matrix>", layer.matrix);
            }
            write_children(&mut xml, &layer.children, &names, 1)?;
            xml.push_str("</Layer>");
        }
        xml.push_str("</Layers></Scene></GeneralSceneDescription>\n");

        // Fixed, so that the clock is not in the output.
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(DateTime::default());
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let scene = (SCENE, xml.as_bytes());
        let files = files.iter().map(|(n, d)| (n.as_str(), d.as_slice()));
        for (name, data) in std::iter::once(scene).chain(files) {
            zip.start_file(name, options)?;
            zip.write_all(data)?;
        }
        // Reading it back holds it to every limit a reader has, and refuses
        // two objects with one UUID and a matrix that is not finite.
        let mvr = Self::read(zip.finish()?.into_inner())?;
        let points: HashSet<&str> = mvr
            .objects()
            .iter()
            .filter(|object| object.kind == "FocusPoint")
            .map(|object| object.uuid.as_str())
            .collect();
        for object in mvr.objects() {
            let focus = object.focus.as_deref();
            if focus.is_some_and(|uuid| !points.contains(uuid)) {
                return error(format!(
                    "{:?} needs a focus point of the scene",
                    object.name
                ));
            }
        }
        Ok(mvr)
    }
}

fn check_files(files: &BTreeMap<String, Vec<u8>>) -> Result<(), Error> {
    if files.len() >= MAX_ENTRIES {
        return error("the archive has too many entries");
    }
    let mut names = HashSet::from([SCENE.to_lowercase()]);
    for (name, data) in files {
        // Files sit at the root, under names FAT32 and NTFS can hold.
        let plain = name.trim() == name
            && name.len() <= 255
            && !name.contains(|c: char| c.is_control() || "<>:\"/\\|?*".contains(c))
            && name
                .rsplit_once('.')
                .is_some_and(|(base, kind)| !base.is_empty() && matches!(kind, "gdtf" | "glb"));
        if !plain {
            return error(format!("not a .gdtf or .glb file name: {name:?}"));
        }
        if !names.insert(name.to_lowercase()) {
            return error(format!("two files are named {name:?} but for case"));
        }
        if data.len() as u64 > MAX_FILE {
            return error(format!("{name:?} is too large"));
        }
    }
    Ok(())
}

/// What the scene may refer to.
struct Names<'a> {
    symdefs: &'a [Symdef],
    files: &'a BTreeMap<String, Vec<u8>>,
}

impl Names<'_> {
    /// `of` is the UUID of what the file is for.
    fn file(&self, of: &str, name: &str, kind: &str) -> Result<String, Error> {
        if name.ends_with(kind) && self.files.contains_key(name) {
            escape(name)
        } else {
            error(format!(
                "{of} needs {name:?}, which is not a {kind} file given"
            ))
        }
    }

    /// What the object or symbol `of` is drawn as.
    fn write_geometry(&self, xml: &mut String, of: &str, list: &[Geometry]) -> Result<(), Error> {
        for geometry in list {
            let (tag, named) = match &geometry.source {
                Source::File(name) => {
                    let name = self.file(of, name, ".glb")?;
                    ("Geometry3D", format!("fileName=\"{name}\""))
                }
                Source::Symbol(symdef) => {
                    if !self.symdefs.iter().any(|given| given.uuid == *symdef) {
                        return error(format!("{of} needs the symbol {symdef:?}, not given"));
                    }
                    let uuid = symbol_uuid(of, symdef);
                    ("Symbol", format!("uuid=\"{uuid}\" symdef=\"{symdef}\""))
                }
            };
            let _ = if geometry.matrix == Matrix::default() {
                write!(xml, "<{tag} {named}/>")
            } else {
                let matrix = geometry.matrix;
                write!(xml, "<{tag} {named}><Matrix>{matrix}</Matrix></{tag}>")
            };
        }
        Ok(())
    }
}

/// The UUID of one placing of a symbol, the same on every export: the bits
/// that the object and the symbol differ in, and those that say which kind of
/// UUID the object has.
fn symbol_uuid(object: &str, symdef: &str) -> String {
    let bits = |uuid: &str| u128::from_str_radix(&uuid.replace('-', ""), 16).unwrap_or_default();
    let kind = 0xf << 76 | 0b11 << 62;
    let object = bits(object);
    let hex = format!("{:032x}", (object ^ bits(symdef)) & !kind | object & kind);
    [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    ]
    .join("-")
}

fn write_children(
    xml: &mut String,
    children: &[SceneNode],
    names: &Names,
    depth: usize,
) -> Result<(), Error> {
    xml.push_str("<ChildList>");
    for child in children {
        write_node(xml, child, names, depth)?;
    }
    xml.push_str("</ChildList>");
    Ok(())
}

fn write_node(
    xml: &mut String,
    node: &SceneNode,
    names: &Names,
    depth: usize,
) -> Result<(), Error> {
    // The reader has the same limit; this one keeps the recursion off the end
    // of the stack.
    if depth > MAX_DEPTH {
        return error("the scene is nested too deeply");
    }
    let tag = match node.content {
        Content::Group => "GroupObject",
        Content::SceneObject(_) => "SceneObject",
        Content::Truss(_) => "Truss",
        Content::VideoScreen(_) => "VideoScreen",
        Content::FocusPoint(_) if !node.children.is_empty() => {
            return error(format!(
                "{:?} is a focus point with something under it",
                node.name
            ))
        }
        Content::FocusPoint(_) => "FocusPoint",
        Content::Fixture(_) => "Fixture",
    };
    // Writing to a string cannot fail.
    let _ = write!(
        xml,
        "<{tag} uuid=\"{}\" name=\"{}\"",
        guid(&node.uuid)?,
        escape(&node.name)?,
    );
    if let Content::Fixture(Fixture {
        multipatch: Some(parent),
        ..
    }) = &node.content
    {
        let _ = write!(xml, " multipatch=\"{}\"", guid(parent)?);
    }
    let _ = write!(xml, "><Matrix>{}</Matrix>", node.matrix);
    match &node.content {
        Content::Group => {}
        Content::SceneObject(geometry)
        | Content::Truss(geometry)
        | Content::VideoScreen(geometry)
        | Content::FocusPoint(geometry) => {
            xml.push_str("<Geometries>");
            names.write_geometry(xml, &node.uuid, geometry)?;
            xml.push_str("</Geometries>");
            if !matches!(node.content, Content::FocusPoint(_)) {
                xml.push_str("<FixtureID/><FixtureIDNumeric>0</FixtureIDNumeric>");
            }
        }
        Content::Fixture(fixture) => {
            if let Some(model) = &fixture.geometry {
                xml.push_str("<Geometries>");
                names.write_geometry(xml, &node.uuid, std::slice::from_ref(model))?;
                xml.push_str("</Geometries>");
            }
            let unnumbered = fixture.fixture_id.trim().is_empty();
            if fixture.mode.trim().is_empty() || unnumbered != fixture.multipatch.is_some() {
                return error(format!(
                    "{:?} needs a mode and either a fixture ID or a multipatch",
                    node.name
                ));
            }
            let _ = write!(
                xml,
                "<GDTFSpec>{}</GDTFSpec><GDTFMode>{}</GDTFMode>",
                names.file(&node.uuid, &fixture.gdtf, ".gdtf")?,
                escape(&fixture.mode)?,
            );
            for (inverted, tag) in [
                (fixture.invert_pan, "DMXInvertPan"),
                (fixture.invert_tilt, "DMXInvertTilt"),
            ] {
                if inverted {
                    let _ = write!(xml, "<{tag}>true</{tag}>");
                }
            }
            if let Some(focus) = &fixture.focus {
                let _ = write!(xml, "<Focus>{}</Focus>", guid(focus)?);
            }
            xml.push_str("<Addresses>");
            let mut breaks = HashSet::new();
            for &Address {
                dmx_break,
                absolute,
            } in &fixture.addresses
            {
                if absolute == 0 || !breaks.insert(dmx_break) {
                    return error(format!(
                        "{:?} has two addresses for one break, or address 0",
                        node.name
                    ));
                }
                let _ = write!(xml, "<Address break=\"{dmx_break}\">{absolute}</Address>");
            }
            xml.push_str("</Addresses>");
            if fixture.multipatch.is_none() {
                let _ = write!(
                    xml,
                    "<FixtureID>{}</FixtureID><FixtureIDNumeric>{}</FixtureIDNumeric>",
                    escape(&fixture.fixture_id)?,
                    Fixture::numeric_id(&fixture.fixture_id),
                );
            }
            xml.push_str("<UnitNumber>0</UnitNumber>");
        }
    }
    if let Some(geometry) = &node.child_position {
        if !matches!(node.content, Content::Fixture(_) | Content::Truss(_)) {
            return error(format!("{:?} is a {tag} on a geometry", node.name));
        }
        let _ = write!(xml, "<ChildPosition>{}</ChildPosition>", escape(geometry)?);
    }
    // A group is nothing but its list, so one with none in it still has one.
    if !node.children.is_empty() || matches!(node.content, Content::Group) {
        write_children(xml, &node.children, names, depth + 1)?;
    }
    let _ = write!(xml, "</{tag}>");
    Ok(())
}

/// `8-4-4-4-12` hex digits, which is what other readers parse.
fn guid(uuid: &str) -> Result<&str, Error> {
    let groups = uuid.split('-').map(str::len);
    if uuid != "00000000-0000-0000-0000-000000000000"
        && groups.eq([8, 4, 4, 4, 12])
        && uuid.chars().all(|c| c == '-' || c.is_ascii_hexdigit())
    {
        Ok(uuid)
    } else {
        error(format!("not a UUID: {uuid:?}"))
    }
}

/// Text for an element or an attribute. White space other than a space is
/// written as a reference, or a parser would turn it into one.
fn escape(text: &str) -> Result<String, Error> {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => {
                let _ = write!(out, "&#{};", u32::from(c));
            }
            '\0'..='\x1f' | '\u{fffe}' | '\u{ffff}' => {
                return error(format!("XML cannot hold {c:?} in {text:?}"))
            }
            _ => out.push(c),
        }
    }
    Ok(out)
}
