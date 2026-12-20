//! Reads a GDTF file (DIN SPEC 15800) into what Luma draws and drives a native
//! fixture with: a [`Built`] and a [`Control`]. Section names below are the
//! specification's (<https://github.com/mvrdevelopment/spec>).
//!
//! It reads a single moving head, or matching fixed beams directly on a base,
//! patched at one address. Every mode is read by itself, and one
//! this crate cannot drive faithfully is [`Refused`] with the reason: a mode of
//! several DMX breaks among them, which only [`read_breaks`] lowers. What a
//! readable mode has that Luma does not act on is in [`MovingHead::notes`], so
//! a caller can show it; no channel is given a meaning its file does not state.
//!
//! Nothing here keeps the file but its GLB models' bytes, which the caller
//! decodes. GDTF has far more in it than this reads, so a caller that will
//! export the fixture again stores the original bytes.
//!
//! # Space
//!
//! GDTF is right-handed and Z-up, drawn hanging: the origin is the middle of
//! the base plate, the front is `-Y` and a beam leaves along its own `-Z`.
//! Luma's housing space (see `luma_fixture`) is Y-up with the front at `+Z` and
//! the origin at the tilt pivot (the base plate for fixed beams), so
//!
//! ```text
//! housing_from_gdtf = T(-pivot) · (x, y, z) -> (x, z, -y)
//! ```
//!
//! and [`Built::housing_from_spec`] is that transform. A node keeps its
//! geometry's GDTF name and frame; only the root of the tree is converted.
//!
//! # The sense of an angle
//!
//! A GDTF angle is a right-handed turn about the geometry's own axis, `Z` for
//! pan and `X` for tilt. Luma's pan and tilt are one convention for every
//! fixture, and its DMX side reads a range's degrees in it. So the joints and
//! the degree ranges that come out of here are both in Luma's sense: for a
//! head whose axes are not turned over, pan keeps GDTF's sign and tilt flips.

#![warn(clippy::pedantic)]
#![allow(
    clippy::missing_errors_doc,
    // A file writes 0, 1 and an unmoving range exactly.
    clippy::float_cmp
)]

mod breaks;
mod dmx;
mod geometry;
mod value;

use std::cell::Cell;
use std::io::{Cursor, Read};

pub use breaks::{Break, Breaks};
use glam::Vec3;
use luma_fixture::control::Control;
use luma_fixture::Built;
use roxmltree::{Document, Node, ParsingOptions};

/// The largest `description.xml` read. The biggest published files, pixel
/// washes with dozens of modes, are a few megabytes.
const MAX_DESCRIPTION: u64 = 32 << 20;
const MAX_XML_NODES: u32 = 1_000_000;
/// Every element that declares a namespace copies the ones it inherits, so the
/// parser's memory takes the square of these. A GDTF needs none.
const MAX_NAMESPACES: usize = 10_000;
const MAX_MODES: usize = 256;
/// Bytes of a name that is copied into everything under it or built again for
/// every mode. Published ones are well under a hundred.
const MAX_NAME: usize = 256;
/// The most unpacked from a file's models, all together.
const MAX_MODEL_BYTES: u64 = 64 << 20;
const MAX_MODELS: usize = 256;
/// About the bytes one mode and all of a file's modes may take once names are
/// spelled out and references followed. Neither is bounded by the file's size.
const MAX_MODE_BYTES: usize = 16 << 20;
const MAX_LOWERED_BYTES: usize = 64 << 20;

#[derive(Debug, Clone, PartialEq)]
pub struct FixtureType {
    pub manufacturer: String,
    pub name: String,
    /// `FixtureTypeID`, as written.
    pub id: String,
    pub modes: Vec<Mode>,
    /// The models that come as a GLB. A geometry names one in its
    /// [`Note::Undrawn`].
    pub models: Vec<Model>,
}

/// An embedded GLB, not decoded.
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub name: String,
    pub glb: Vec<u8>,
    /// `Length`, `Width` and `Height`: the metres the mesh is scaled to along
    /// its geometry's GDTF `X`, `Y` and `Z` ("Model Collect"). 0 is unstated.
    pub size: Vec3,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mode {
    pub name: String,
    /// The single address span, if known. Reserving it doesn't require
    /// understanding the housing, aiming axes or beam. `None` for a mode with
    /// geometry references or more than one break, and from [`read_breaks`],
    /// whose modes are patched by their breaks.
    pub footprint: Option<usize>,
    /// Its DMX breaks, each patched by itself, also where the head is refused.
    /// Only [`Mode::footprint`] may be patched at one address.
    pub breaks: Result<Breaks, Refused>,
    pub head: Result<MovingHead, Refused>,
}

/// Why Luma cannot drive a mode as its file describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

#[derive(Debug, Clone, PartialEq)]
pub struct MovingHead {
    /// One node per geometry of the mode under the housing root. Only the lens
    /// is in its meshes: the models are [`Note::Undrawn`] until the caller
    /// draws them.
    pub built: Built,
    /// This mode alone, under its GDTF name. Every DMX offset in it and in
    /// `notes` is an index in the flat list of the mode's [`Breaks`], which of
    /// a mode with one address is the offset from it.
    pub control: Control,
    /// The optics of each of the build's heads. [`read`] gives only fixtures
    /// whose beams are alike.
    pub beams: Vec<Beam>,
    /// The middle of the base plate in housing space: where the fixture is
    /// mounted, and what an MVR matrix places. The build's bounds do not reach
    /// it: the base is not in its meshes.
    pub base_plate: Vec3,
    pub notes: Vec<Note>,
}

/// The `Beam` geometry's optics, with the specification's defaults for what
/// the file leaves out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Beam {
    /// Degrees across.
    pub beam_angle: f64,
    /// Degrees across.
    pub field_angle: f64,
    pub lumens: f64,
    pub kelvin: f64,
    /// Metres, at the lens.
    pub radius: f64,
}

/// Something in a readable mode that Luma does not act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// A channel nothing drives: it is sent `value`, its default in the file.
    /// `slots` are offsets like those of the control, most significant first.
    Held {
        attribute: String,
        geometry: String,
        slots: Vec<usize>,
        value: u32,
    },
    /// A slot inside the footprint that no channel claims, or whose channel has
    /// no function. It is sent 0.
    Unassigned { slot: usize },
    /// A function of a driven channel that Luma never selects, such as an
    /// endless pan or a shutter effect.
    Unused { function: String },
    /// A channel with no DMX address: a level the maker's visualizer computes.
    Virtual { attribute: String, geometry: String },
    /// A relation onto a channel Luma drives.
    Relation {
        kind: String,
        master: String,
        follower: String,
    },
    /// A geometry whose model (`Model`'s name) is not drawn. `node` is its
    /// place in [`Built::nodes`].
    Undrawn {
        node: usize,
        geometry: String,
        model: String,
    },
    /// Something in a drawn model that is not shown as its author made it.
    Omitted { model: String, what: String },
}

impl std::fmt::Display for Note {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Held { attribute, .. } => write!(f, "{attribute} is held at its default"),
            Self::Unassigned { slot } => write!(f, "slot {slot} is sent 0"),
            Self::Unused { function } => write!(f, "{function} is never selected"),
            Self::Virtual { attribute, .. } => write!(f, "virtual {attribute} is not driven"),
            Self::Relation {
                kind,
                master,
                follower,
            } => write!(
                f,
                "{kind} relation of {master} onto {follower} is not applied"
            ),
            Self::Undrawn { model, .. } => write!(f, "model {model} is not drawn"),
            Self::Omitted { model, what } => write!(f, "model {model}: {what}"),
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Archive(zip::result::ZipError),
    /// `description.xml` is larger than this crate will read.
    TooLarge,
    Text(std::io::Error),
    Xml(roxmltree::Error),
    Malformed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Archive(e) => write!(f, "not a GDTF archive: {e}"),
            Self::TooLarge => write!(f, "description.xml is too large"),
            Self::Text(e) => write!(f, "description.xml: {e}"),
            Self::Xml(e) => write!(f, "description.xml: {e}"),
            Self::Malformed(why) => write!(f, "description.xml: {why}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Archive(e) => Some(e),
            Self::Text(e) => Some(e),
            Self::Xml(e) => Some(e),
            Self::TooLarge | Self::Malformed(_) => None,
        }
    }
}

/// Reads the fixture type in a `.gdtf` file's bytes. The file is untrusted:
/// only `description.xml` and the GLB models it names are unpacked, and their
/// sizes, the XML's nodes and what is built from it are bounded.
///
/// It gives a head for the modes a caller with one address can drive. A caller
/// that patches every break by itself asks [`read_breaks`].
pub fn read(gdtf: &[u8]) -> Result<FixtureType, Error> {
    lowered(gdtf, Reader::Single)
}

/// [`read`] for a caller that gives every one of [`Mode::breaks`] an address.
/// It gives a head for more modes: also for one of several breaks, one whose
/// geometries are referenced and one of several beams on a moving head. A mode
/// [`read`] has a head for has the same one here.
pub fn read_breaks(gdtf: &[u8]) -> Result<FixtureType, Error> {
    lowered(gdtf, Reader::Every)
}

/// A venue may contain both kinds of fixture. Keep single-address modes
/// on [`read`]'s rules and use [`read_breaks`] only where the layout needs it.
pub fn read_placed(gdtf: &[u8]) -> Result<FixtureType, Error> {
    lowered(gdtf, Reader::Placed)
}

#[derive(Clone, Copy)]
enum Reader {
    Single,
    Every,
    Placed,
}

fn lowered(gdtf: &[u8], reader: Reader) -> Result<FixtureType, Error> {
    let mut archive = zip::ZipArchive::new(Cursor::new(gdtf)).map_err(Error::Archive)?;
    let description = archive.by_name("description.xml").map_err(Error::Archive)?;
    let mut text = String::new();
    description
        .take(MAX_DESCRIPTION + 1)
        .read_to_string(&mut text)
        .map_err(Error::Text)?;
    if text.len() as u64 > MAX_DESCRIPTION {
        return Err(Error::TooLarge);
    }
    if text.matches("xmlns").nth(MAX_NAMESPACES).is_some() {
        return Err(Error::Malformed("too many namespaces".into()));
    }
    let options = ParsingOptions {
        nodes_limit: MAX_XML_NODES,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(&text, options).map_err(Error::Xml)?;
    let mut file = fixture_type(document.root_element(), reader)?;
    file.models = models(&mut archive, document.root_element());
    Ok(file)
}

/// A model that is missing, of another format or past the bounds is left out,
/// and its geometries stay [`Note::Undrawn`].
fn models(archive: &mut zip::ZipArchive<Cursor<&[u8]>>, gdtf: Node) -> Vec<Model> {
    let mut left = MAX_MODEL_BYTES;
    child(gdtf, "FixtureType")
        .and_then(|fixture| child(fixture, "Models"))
        .into_iter()
        .flat_map(|all| children(all, "Model").take(MAX_MODELS))
        .filter_map(|model| {
            let file = Some(text(model, "File")).filter(|f| !f.is_empty())?;
            let entry = archive.by_name(&format!("models/gltf/{file}.glb")).ok()?;
            if entry.size() > left {
                return None;
            }
            // The stated size is the file's to misstate, so what is read is
            // bounded too, and paid for even when it fails.
            let mut glb = Vec::new();
            let read = entry.take(left).read_to_end(&mut glb);
            left -= glb.len() as u64;
            read.ok()?;
            #[allow(clippy::cast_possible_truncation)]
            let size = |name| value::float(model, name, 0.0).ok().map(|v| v as f32);
            Some(Model {
                name: text(model, "Name").into(),
                glb,
                size: Vec3::new(size("Length")?, size("Width")?, size("Height")?),
            })
        })
        .collect()
}

fn fixture_type(gdtf: Node, reader: Reader) -> Result<FixtureType, Error> {
    let malformed = |why: &str| Error::Malformed(why.into());
    if !gdtf.has_tag_name("GDTF") {
        return Err(malformed("the root is not GDTF"));
    }
    let version = gdtf.attribute("DataVersion").unwrap_or_default();
    if version.split('.').next() != Some("1") {
        return Err(Error::Malformed(format!(
            "DataVersion {version:?} is not 1.x"
        )));
    }
    let fixture = child(gdtf, "FixtureType").ok_or_else(|| malformed("no FixtureType"))?;
    let modes = child(fixture, "DMXModes").ok_or_else(|| malformed("no DMXModes"))?;
    let modes: Vec<Node> = children(modes, "DMXMode").collect();
    if modes.len() > MAX_MODES {
        return Err(malformed("too many modes"));
    }
    let budget = Budget {
        file: Cell::new(MAX_LOWERED_BYTES),
        mode: Cell::new(0),
    };
    let geometries = geometry::top_level(fixture);
    Ok(FixtureType {
        manufacturer: text(fixture, "Manufacturer").into(),
        name: text(fixture, "Name").into(),
        id: text(fixture, "FixtureTypeID").into(),
        modes: modes
            .into_iter()
            .map(|mode| read_mode(fixture, &geometries, mode, reader, &budget))
            .collect(),
        models: Vec::new(),
    })
}

/// What the modes of a file may still take up.
struct Budget {
    file: Cell<usize>,
    mode: Cell<usize>,
}

impl Budget {
    fn spend(&self, bytes: usize) -> Result<(), Refused> {
        let left = |of: &Cell<usize>| of.get().checked_sub(bytes);
        let (Some(file), Some(mode)) = (left(&self.file), left(&self.mode)) else {
            return refuse("the file's modes take up too much");
        };
        self.file.set(file);
        self.mode.set(mode);
        Ok(())
    }
}

fn read_mode(
    fixture: Node,
    geometries: &geometry::TopLevel,
    mode: Node,
    reader: Reader,
    budget: &Budget,
) -> Mode {
    budget.mode.set(MAX_MODE_BYTES);
    let mut footprint = None;
    let tree = name(mode, "Geometry").and_then(|top| geometry::Tree::read(geometries, top));
    let breaks = (tree.as_ref().map_err(Refused::clone)).and_then(|tree| breaks::read(tree, mode));
    let single = match reader {
        Reader::Single => true,
        Reader::Every => false,
        Reader::Placed => breaks
            .as_ref()
            .map_or(true, |b| b.as_slice().is_empty() || b.at_one_address()),
    };
    let head = tree.and_then(|tree| {
        // Before the channels: a GeometryReference can repeat one at offsets
        // that the DMXChannels alone do not describe.
        tree.drawable(single)?;
        let channels = if single {
            let channels = dmx::channels(mode, budget, |c| dmx::Place::single(&tree, c))?;
            footprint = dmx::footprint(&channels);
            channels
        } else {
            let breaks = breaks.as_ref().map_err(Refused::clone)?;
            dmx::channels(mode, budget, |c| dmx::Place::every(&tree, breaks, c))?
        };
        moving_head(fixture, mode, &tree, &channels, single, budget)
    });
    Mode {
        name: text(mode, "Name").into(),
        footprint,
        breaks,
        head,
    }
}

/// `single` holds a mode to what [`read`] promises of one with one address.
fn moving_head(
    fixture: Node,
    mode: Node,
    tree: &geometry::Tree,
    channels: &[dmx::Channel],
    single: bool,
    budget: &Budget,
) -> Result<MovingHead, Refused> {
    budget.spend(tree.weight())?;
    let mut notes = Vec::new();
    // A fixed light can have a yoke or a virtual tilt for a hand-adjusted bracket.
    let rig = if channels.iter().any(|c| c.drives("Pan") || c.drives("Tilt")) {
        geometry::Rig::find(
            tree,
            dmx::driver(channels, "Pan")?,
            dmx::driver(channels, "Tilt")?,
            single,
        )?
    } else {
        geometry::Rig::fixed(tree, single)?
    };
    let patch = dmx::control(fixture, mode, channels, &rig, budget, &mut notes)?;
    let (built, base_plate) = rig.build(tree, patch.travel);
    tree.note_models(&mut notes);
    let kelvin = rig.beams[0].kelvin;
    let alike = rig.beams.iter().all(|beam| beam.kelvin == kelvin);
    Ok(MovingHead {
        built,
        control: Control {
            native_cct_k: alike.then_some(kelvin),
            ..patch.control
        },
        beams: rig.beams,
        base_plate,
        notes,
    })
}

fn refuse<T>(why: impl Into<String>) -> Result<T, Refused> {
    Err(Refused(why.into()))
}

fn children<'a, 'i: 'a>(node: Node<'a, 'i>, tag: &'a str) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(move |n| n.has_tag_name(tag))
}

fn child<'a, 'i: 'a>(node: Node<'a, 'i>, tag: &'a str) -> Option<Node<'a, 'i>> {
    children(node, tag).next()
}

fn text<'a>(node: Node<'a, '_>, attribute: &str) -> &'a str {
    node.attribute(attribute).unwrap_or_default()
}

/// [`text`] no longer than [`MAX_NAME`].
fn name<'a>(node: Node<'a, '_>, attribute: &str) -> Result<&'a str, Refused> {
    let name = text(node, attribute);
    if name.len() > MAX_NAME {
        return refuse(format!("a {attribute} is longer than {MAX_NAME} bytes"));
    }
    Ok(name)
}
