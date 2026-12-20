//! Reads an MVR (DIN SPEC 15801, <https://github.com/mvrdevelopment/spec>) and
//! writes new ones ([`Mvr::new`]).
//!
//! What a scene says that [`Object`] has no field for is named, so that a
//! caller who keeps only what is here can say what it left behind. Nothing is
//! extracted to disk.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Cursor, Read};
use std::sync::Arc;

use roxmltree::{Document, Node, ParsingOptions};
use zip::{CompressionMethod, ZipArchive};

mod write;

pub use write::{Content, Fixture, Layer, SceneNode};

/// The archive entry that is the scene itself.
pub const SCENE: &str = "GeneralSceneDescription.xml";
pub const MAX_ARCHIVE: usize = 512 << 20;
const MAX_ENTRIES: usize = 10_000;
/// Uncompressed. A scene of thousands of fixtures is a few megabytes.
const MAX_SCENE: u64 = 32 << 20;
/// Uncompressed, for any other entry.
const MAX_FILE: u64 = 256 << 20;
const MAX_XML_NODES: u32 = 1_000_000;
const MAX_NAMESPACES: usize = 10_000;
/// Objects inside objects.
const MAX_DEPTH: usize = 64;

/// Why a file was not read or not written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<zip::result::ZipError> for Error {
    fn from(error: zip::result::ZipError) -> Self {
        Self(format!("zip: {error}"))
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self(format!("zip: {error}"))
    }
}

fn error<T>(message: impl Into<String>) -> Result<T, Error> {
    Err(Error(message.into()))
}

/// A placement in the parent's space, as the file writes it: the images `u`,
/// `v`, `w` of the three axes, then the origin `o` in millimetres. Right-handed
/// and Z-up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix(pub [[f64; 3]; 4]);

impl Default for Matrix {
    fn default() -> Self {
        Self([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.], [0., 0., 0.]])
    }
}

impl std::str::FromStr for Matrix {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let parse = || {
            let mut rows = [[0.; 3]; 4];
            let mut rest = text.trim();
            for row in &mut rows {
                let (inside, after) = rest.strip_prefix('{')?.split_once('}')?;
                let mut values = inside.split(',');
                for value in row {
                    *value = values.next()?.trim().parse().ok()?;
                }
                if values.next().is_some() {
                    return None;
                }
                rest = after.trim_start();
            }
            (rest.is_empty() && rows.as_flattened().iter().copied().all(f64::is_finite))
                .then_some(Self(rows))
        };
        parse().ok_or_else(|| Error("invalid matrix".into()))
    }
}

impl std::fmt::Display for Matrix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `{}` writes the shortest text that reads back as the same number.
        self.0
            .iter()
            .try_for_each(|[x, y, z]| write!(f, "{{{x},{y},{z}}}"))
    }
}

/// A layer, group, fixture or other member of the scene tree.
#[derive(Debug, Clone)]
pub struct Object {
    /// The element's name: `Layer`, `GroupObject`, `Fixture`, `Truss`,
    /// `SceneObject` or any other the file has.
    pub kind: String,
    pub uuid: String,
    pub name: String,
    /// Index into [`Mvr::objects`]. Layers have none.
    pub parent: Option<usize>,
    pub matrix: Matrix,
    /// The UUID of the fixture whose console number this goes by. Its address
    /// is its own.
    pub multipatch: Option<String>,
    /// The archive entry that defines it. Some writers leave off `.gdtf`.
    pub gdtf_spec: Option<String>,
    pub gdtf_mode: Option<String>,
    pub fixture_id: Option<String>,
    /// The UUID of the `FocusPoint` it is aimed at, as written.
    pub focus: Option<String>,
    pub addresses: Vec<Address>,
    /// The name of the hanging position it belongs to.
    pub position: Option<Arc<str>>,
    /// The geometry of the parent's GDTF it is mounted on. `matrix` is then
    /// relative to that geometry.
    pub child_position: Option<String>,
    pub invert_pan: bool,
    pub invert_tilt: bool,
    pub geometry: Vec<Geometry>,
    /// The names of its attributes, elements and geometry that say something
    /// no field here holds, such as `UnitNumber`, `Color` or a vendor's own.
    pub ignored: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address {
    /// The DMX break, as written.
    pub dmx_break: u32,
    /// The first channel of the first universe is 1. Zero means unpatched.
    pub absolute: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Geometry {
    pub source: Source,
    pub matrix: Matrix,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// An archive entry. A name without an extension means `.3ds`.
    File(String),
    /// The UUID of a [`Symdef`].
    Symbol(String),
}

/// Geometry the scene places more than once.
#[derive(Debug, Clone, PartialEq)]
pub struct Symdef {
    pub uuid: String,
    pub name: String,
    pub geometry: Vec<Geometry>,
}

#[derive(Debug, Clone)]
pub struct Mvr {
    bytes: Vec<u8>,
    scene: Scene,
}

#[derive(Debug, Clone)]
struct Scene {
    objects: Vec<Object>,
    symdefs: Vec<Symdef>,
    ignored: BTreeSet<String>,
}

impl Mvr {
    pub fn read(bytes: Vec<u8>) -> Result<Self, Error> {
        if bytes.len() > MAX_ARCHIVE {
            return error("the archive is too large");
        }
        let mut zip = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
        if zip.len() > MAX_ENTRIES {
            return error("the archive has too many entries");
        }
        let directory = usize::try_from(zip.central_directory_start())
            .ok()
            .and_then(|start| bytes.get(start..));
        if directory.map(listed_entries) != Some(zip.len()) {
            return error("two entries have the same name");
        }
        let mut packed = 0u64;
        for index in 0..zip.len() {
            let entry = zip.by_index_raw(index)?;
            if entry.encrypted()
                || !matches!(
                    entry.compression(),
                    CompressionMethod::Stored | CompressionMethod::Deflated
                )
            {
                return error(format!("{:?} is not stored or deflated", entry.name()));
            }
            packed = packed.saturating_add(entry.compressed_size());
        }
        // Entries that share data would be written out once each.
        if packed > bytes.len() as u64 {
            return error("the archive's entries overlap");
        }
        let scene = String::from_utf8(read_entry(&mut zip, SCENE, MAX_SCENE)?)
            .map_err(|_| Error(format!("{SCENE} is not UTF-8")))?;
        let scene = parse(&scene)?;
        Ok(Self { bytes, scene })
    }

    /// The archive, as it was read or written.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Depth first, in the file's order: a parent comes before its children.
    #[must_use]
    pub fn objects(&self) -> &[Object] {
        &self.scene.objects
    }

    #[must_use]
    pub fn symdefs(&self) -> &[Symdef] {
        &self.scene.symdefs
    }

    /// What the scene says besides its objects that nothing here holds, as
    /// [`Object::ignored`] has it: user data, classes, mapping definitions.
    #[must_use]
    pub fn ignored(&self) -> &BTreeSet<String> {
        &self.scene.ignored
    }

    /// One entry of the archive, uncompressed.
    pub fn file(&self, name: &str) -> Result<Vec<u8>, Error> {
        read_entry(
            &mut ZipArchive::new(Cursor::new(self.bytes.as_slice()))?,
            name,
            MAX_FILE,
        )
    }

    /// The archive's entries by name, without unpacking any.
    pub fn file_names(&self) -> Result<Vec<String>, Error> {
        let zip = ZipArchive::new(Cursor::new(self.bytes.as_slice()))?;
        Ok(zip.file_names().map(str::to_owned).collect())
    }

    /// The entries `wanted` picks by name, uncompressed, at most `limit`
    /// bytes in all. The archive is opened once, however many there are.
    pub fn files(
        &self,
        wanted: impl Fn(&str) -> bool,
        limit: u64,
    ) -> Result<HashMap<String, Vec<u8>>, Error> {
        let mut zip = ZipArchive::new(Cursor::new(self.bytes.as_slice()))?;
        let names: Vec<String> = zip
            .file_names()
            .filter(|name| wanted(name))
            .map(str::to_owned)
            .collect();
        let mut left = limit;
        let mut files = HashMap::new();
        for name in names {
            let data = read_entry(&mut zip, &name, left.min(MAX_FILE))?;
            left -= data.len() as u64;
            files.insert(name, data);
        }
        Ok(files)
    }
}

/// The records of a central directory. `zip` keeps one of two entries with one
/// name, which leaves it open what the scene meant by it.
fn listed_entries(mut directory: &[u8]) -> usize {
    let mut count = 0;
    while let Some(header) = directory
        .first_chunk::<46>()
        .filter(|h| h.starts_with(b"PK\x01\x02"))
    {
        let length = |at: usize| usize::from(u16::from_le_bytes([header[at], header[at + 1]]));
        let record = 46 + length(28) + length(30) + length(32);
        directory = directory.get(record..).unwrap_or_default();
        count += 1;
    }
    count
}

fn read_entry(
    zip: &mut ZipArchive<Cursor<&[u8]>>,
    name: &str,
    limit: u64,
) -> Result<Vec<u8>, Error> {
    let mut data = Vec::new();
    // The declared size is the file's own claim, so count what comes out.
    zip.by_name(name)?.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return error(format!("{name:?} is too large"));
    }
    Ok(data)
}

fn parse(scene: &str) -> Result<Scene, Error> {
    // roxmltree copies all inherited bindings for each element declaring a
    // namespace. Bound that work before it allocates, including in vendor XML.
    if scene.matches("xmlns").count() > MAX_NAMESPACES {
        return error("too many XML namespace declarations");
    }
    let options = ParsingOptions {
        nodes_limit: MAX_XML_NODES,
        ..ParsingOptions::default()
    };
    let document =
        Document::parse_with_options(scene, options).map_err(|e| Error(format!("{SCENE}: {e}")))?;
    let root = document.root_element();
    if root.tag_name().name() != "GeneralSceneDescription"
        || root.attribute("verMajor") != Some("1")
    {
        return error("not an MVR 1.x scene");
    }
    let Some(body) = child(root, "Scene") else {
        return error("the file has no Scene");
    };

    let mut reader = Reader::default();
    let mut symdefs = Vec::new();
    let mut ignored = unread(
        root,
        &["verMajor", "verMinor", "provider", "providerVersion"],
        &["Scene"],
    );
    ignored.extend(unread(body, &[], &["AUXData", "Layers"]));
    if let Some(aux) = child(body, "AUXData") {
        ignored.extend(unread(aux, &[], &["Position", "Symdef"]));
    }
    for node in child(body, "AUXData").into_iter().flat_map(elements) {
        match node.tag_name().name() {
            "Position" => {
                reader.positions.insert(
                    uuid(node)?.to_ascii_lowercase(),
                    node.attribute("name").unwrap_or_default().into(),
                );
            }
            "Symdef" => symdefs.push(Symdef {
                uuid: uuid(node)?,
                name: attribute(node, "name"),
                geometry: geometry(child(node, "ChildList"), &mut ignored)?,
            }),
            _ => {}
        }
    }
    if let Some(layers) = child(body, "Layers") {
        reader.walk(layers, None, 0)?;
    }
    Ok(Scene {
        objects: reader.objects,
        symdefs,
        ignored,
    })
}

/// The elements of an object that [`Object`] has a field for, and the one that
/// repeats another.
const READ: [&str; 13] = [
    "Matrix",
    "GDTFSpec",
    "GDTFMode",
    "FixtureID",
    "FixtureIDNumeric",
    "Focus",
    "Addresses",
    "Position",
    "ChildPosition",
    "DMXInvertPan",
    "DMXInvertTilt",
    "Geometries",
    "ChildList",
];

/// The names of what `node` says in attributes and elements besides these. An
/// element that is empty, zero or false says nothing.
fn unread(node: Node, attributes: &[&str], read: &[&str]) -> BTreeSet<String> {
    let ours = |c: &Node| c.tag_name().namespace() == node.tag_name().namespace();
    let says = |c: &Node| {
        c.attributes().len() > 0
            || c.children().any(|inner| inner.is_element())
            || !matches!(c.text().unwrap_or_default().trim(), "" | "0" | "false")
    };
    let elements = node
        .children()
        .filter(|c| c.is_element() && !(ours(c) && read.contains(&c.tag_name().name())))
        .filter(says)
        .map(|c| c.tag_name().name());
    node.attributes()
        .filter(|a| a.namespace().is_none() && !attributes.contains(&a.name()))
        .map(|a| a.name())
        .chain(elements)
        // A name is listed to a person, and may be any length.
        .map(|name| name.chars().take(64).collect())
        .collect()
}

#[derive(Default)]
struct Reader {
    positions: HashMap<String, Arc<str>>,
    seen: HashSet<String>,
    objects: Vec<Object>,
}

impl Reader {
    fn walk(&mut self, list: Node, parent: Option<usize>, depth: usize) -> Result<(), Error> {
        if depth > MAX_DEPTH {
            return error("the scene is nested too deeply");
        }
        for node in elements(list) {
            let uuid = uuid(node)?;
            // An object is told from the others by its UUID.
            if !self.seen.insert(uuid.to_ascii_lowercase()) {
                return error(format!("two objects have the UUID {uuid}"));
            }
            let mut addresses = Vec::new();
            for address in child(node, "Addresses").into_iter().flat_map(elements) {
                if address.tag_name().name() == "Address" {
                    addresses.push(read_address(address)?);
                }
            }
            let owned = |name| text(node, name).map(str::to_owned);
            let mut ignored = unread(node, &["uuid", "name", "multipatch"], &READ);
            let mut fixture_id = owned("FixtureID");
            if let Some(number) = text(node, "FixtureIDNumeric") {
                match (number.parse::<u32>(), fixture_id.as_deref()) {
                    (Ok(0), _) => {}
                    (Ok(_), None) => fixture_id = Some(number.to_owned()),
                    (Ok(n), Some(id)) if Fixture::numeric_id(id) == n => {}
                    _ => {
                        ignored.insert("FixtureIDNumeric".into());
                    }
                }
            }
            let geometry = geometry(child(node, "Geometries"), &mut ignored)?;
            let index = self.objects.len();
            self.objects.push(Object {
                kind: node.tag_name().name().to_owned(),
                uuid,
                name: attribute(node, "name"),
                parent,
                matrix: matrix(node)?,
                multipatch: node
                    .attribute("multipatch")
                    .map(str::trim)
                    // Both are how a writer says there is none.
                    .filter(|id| id.contains(|c: char| c != '0' && c != '-'))
                    .map(str::to_owned),
                gdtf_spec: owned("GDTFSpec"),
                gdtf_mode: owned("GDTFMode"),
                fixture_id,
                focus: owned("Focus"),
                addresses,
                position: text(node, "Position")
                    .and_then(|id| self.positions.get(&id.to_ascii_lowercase()))
                    .cloned(),
                child_position: owned("ChildPosition"),
                invert_pan: flag(node, "DMXInvertPan"),
                invert_tilt: flag(node, "DMXInvertTilt"),
                geometry,
                ignored,
            });
            if let Some(children) = child(node, "ChildList") {
                self.walk(children, Some(index), depth + 1)?;
            }
        }
        Ok(())
    }
}

/// The child elements in the node's own namespace: a vendor's are not MVR's.
fn elements<'a, 'input>(node: Node<'a, 'input>) -> impl Iterator<Item = Node<'a, 'input>> {
    node.children()
        .filter(move |c| c.is_element() && c.tag_name().namespace() == node.tag_name().namespace())
}

fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    elements(node).find(|c| c.tag_name().name() == name)
}

fn text<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    let text = child(node, name)?.text()?.trim();
    (!text.is_empty()).then_some(text)
}

fn flag(node: Node, name: &str) -> bool {
    text(node, name).is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("true"))
}

fn attribute(node: Node, name: &str) -> String {
    node.attribute(name).unwrap_or_default().to_owned()
}

fn uuid(node: Node) -> Result<String, Error> {
    match node.attribute("uuid") {
        Some(uuid) => Ok(uuid.to_owned()),
        None => error(format!("a {} has no uuid", node.tag_name().name())),
    }
}

fn matrix(node: Node) -> Result<Matrix, Error> {
    text(node, "Matrix").map_or(Ok(Matrix::default()), str::parse)
}

/// `break` and either an absolute address or `universe.channel`.
fn read_address(node: Node) -> Result<Address, Error> {
    let value = node.text().unwrap_or_default().trim();
    let absolute = || match value.split_once('.') {
        None if value.is_empty() => Some(0),
        Some(("0", "0")) => Some(0),
        None => value.parse().ok(),
        Some((universe, channel)) => {
            let before = universe.parse::<u32>().ok()?.checked_sub(1)?;
            let channel = channel.parse().ok().filter(|c| (1..=512).contains(c))?;
            before.checked_mul(512)?.checked_add(channel)
        }
    };
    let dmx_break = node.attribute("break").unwrap_or("0").parse().ok();
    match (dmx_break, absolute()) {
        (Some(dmx_break), Some(absolute)) => Ok(Address {
            dmx_break,
            absolute,
        }),
        _ => error("invalid DMX address"),
    }
}

/// The geometry in a list, and into `ignored` the names of what else is there.
fn geometry(list: Option<Node>, ignored: &mut BTreeSet<String>) -> Result<Vec<Geometry>, Error> {
    let mut geometry = Vec::new();
    if let Some(list) = list {
        ignored.extend(unread(list, &[], &["Geometry3D", "Symbol"]));
    }
    for node in list.into_iter().flat_map(elements) {
        let source = match node.tag_name().name() {
            "Geometry3D" => node
                .attribute("fileName")
                .map(|f| Source::File(f.to_owned())),
            "Symbol" => node
                .attribute("symdef")
                .map(|s| Source::Symbol(s.to_owned())),
            _ => continue,
        };
        let Some(source) = source else {
            return error(format!("a {} names nothing", node.tag_name().name()));
        };
        // A single reference can be expanded many times through symbols.
        let (Source::File(name) | Source::Symbol(name)) = &source;
        if name.len() > 1024 {
            return error("a geometry reference is too long");
        }
        geometry.push(Geometry {
            source,
            matrix: matrix(node)?,
        });
    }
    Ok(geometry)
}
