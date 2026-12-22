//! What a set piece's `catalog_ref` names, read once.
//!
//! The column is a string and syncs as one, and it has three spellings:
//!
//! - a [`catalog`](crate::catalog) id, such as `truss/straight`;
//! - `glb:<sha256>`, a GLB the venue owns, and after an `@` how it stands in
//!   its node if not as it is ([`Placement`]);
//! - [`AREA_REF`], where the audience stands.
//!
//! [`AssetRef::parse`] is the only reader of those spellings and [`ModelRef`]'s
//! `Display` the only writer of the model reference. A light without a definition can
//! name its own model. A definition path is never a set piece.

use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use glam::{Mat4, Vec3, Vec4};
use sha2::{Digest, Sha256};

use crate::aabb::Aabb;
use crate::audience::AREA_REF;
use crate::catalog::{self, Piece};
use crate::venue::NodeKind;

const FILE: &str = "glb:";

/// What a set piece looks like.
#[derive(Clone)]
pub enum AssetRef {
    Catalog(&'static Piece),
    Model(ModelRef),
    /// An area of the floor ([`crate::audience`]), which draws nothing.
    Audience,
}

impl AssetRef {
    /// `None` for a ref that names nothing: a piece this catalog does not hold,
    /// or a malformed `glb:` ref. The row is synced, so it may hold
    /// anything. A model that is named here may still be missing: only whoever
    /// reads the venue's files can tell.
    #[must_use]
    pub fn parse(catalog_ref: &str) -> Option<Self> {
        if let Some(model) = catalog_ref.strip_prefix(FILE) {
            let (file, placement) = match model.split_once('@') {
                Some((file, placement)) => (file, Placement::parse(placement)?),
                None => (model, Placement::IDENTITY),
            };
            let file = file.parse().ok()?;
            return Some(Self::Model(ModelRef { file, placement }));
        }
        if catalog_ref == AREA_REF {
            return Some(Self::Audience);
        }
        catalog::piece(catalog_ref).map(Self::Catalog)
    }

    /// A light may name a model in the absence of a fixture definition.
    /// Its fixture path must never be mistaken for a catalog piece.
    #[must_use]
    pub fn of(kind: NodeKind, catalog_ref: Option<&str>) -> Option<Self> {
        match Self::parse(catalog_ref?)? {
            Self::Catalog(_) | Self::Audience if kind == NodeKind::Fixture => None,
            asset => Some(asset),
        }
    }

    #[must_use]
    pub fn piece(&self) -> Option<&'static Piece> {
        match self {
            Self::Catalog(piece) => Some(piece),
            Self::Model(_) | Self::Audience => None,
        }
    }
}

/// A model of the venue's own. It has no catalog entry, sockets or measured
/// box, because its bytes are the venue's and not the app's.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelRef {
    /// What is loaded, once however many nodes draw it.
    pub file: FileHash,
    pub placement: Placement,
}

/// The file as it is.
impl From<FileHash> for ModelRef {
    fn from(file: FileHash) -> Self {
        let placement = Placement::IDENTITY;
        Self { file, placement }
    }
}

impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{FILE}{}", self.file)?;
        if self.placement.is_identity() {
            return Ok(());
        }
        for (i, value) in self.placement.numbers().into_iter().enumerate() {
            // `{}` writes the shortest text that reads back as the same number.
            write!(f, "{}{value}", if i == 0 { '@' } else { ',' })?;
        }
        Ok(())
    }
}

/// How a model stands in the frame of the node that draws it, which may
/// stretch, shear and mirror it. The node itself only stands and turns, so
/// none of this reaches what hangs from it.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(try_from = "[f32; 12]", into = "[f32; 12]")]
pub struct Placement(Mat4);

impl Placement {
    pub const IDENTITY: Self = Self(Mat4::IDENTITY);

    /// The largest number in one. A vertex is bounded too
    /// ([`crate::mesh::import`]), so a placed one is always finite.
    const MAX: f32 = 1e6;

    /// `None` for a matrix that projects, flattens, or puts a model out of
    /// reach.
    #[must_use]
    pub fn new(matrix: Mat4) -> Option<Self> {
        let within = matrix.to_cols_array().iter().all(|v| v.abs() <= Self::MAX);
        (within && matrix.row(3) == Vec4::W && matrix.inverse().is_finite()).then_some(Self(matrix))
    }

    #[must_use]
    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }

    #[must_use]
    pub fn matrix(self) -> Mat4 {
        self.0
    }

    /// The model `factor` times its size, with `about` (in the node's frame)
    /// where it was. One factor, so its proportions stay.
    #[must_use]
    pub fn resized(self, factor: f32, about: Vec3) -> Option<Self> {
        let grow = Mat4::from_translation(about)
            * Mat4::from_scale(Vec3::splat(factor))
            * Mat4::from_translation(-about);
        Self::new(grow * self.0).filter(|_| factor > 0.0)
    }

    /// The images of X, Y and Z, then the origin.
    fn numbers(self) -> [f32; 12] {
        let [x, y, z, origin] = [0, 1, 2, 3].map(|i| self.0.col(i).truncate().to_array());
        let mut numbers = [0.0; 12];
        numbers.copy_from_slice([x, y, z, origin].as_flattened());
        numbers
    }

    fn parse(text: &str) -> Option<Self> {
        let numbers: Result<Vec<f32>, _> = text.split(',').map(str::parse).collect();
        <[f32; 12]>::try_from(numbers.ok()?).ok()?.try_into().ok()
    }
}

impl From<Placement> for [f32; 12] {
    fn from(placement: Placement) -> Self {
        placement.numbers()
    }
}

impl TryFrom<[f32; 12]> for Placement {
    type Error = &'static str;

    fn try_from(numbers: [f32; 12]) -> Result<Self, Self::Error> {
        let [x, y, z, origin] = [0, 3, 6, 9].map(|at| Vec3::from_slice(&numbers[at..]));
        let matrix = Mat4::from_cols(
            x.extend(0.0),
            y.extend(0.0),
            z.extend(0.0),
            origin.extend(1.0),
        );
        Self::new(matrix).ok_or("a model cannot be flat or out of reach")
    }
}

/// What a model may be resized to, in metres along any one [`Dimension`].
pub const MODEL_SIZE_M: RangeInclusive<f64> = 0.01..=500.0;

/// One of the sizes of a model, along the axes of the node that draws it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Dimension {
    Width,
    Height,
    Depth,
}

impl Dimension {
    pub const ALL: [Self; 3] = [Self::Width, Self::Height, Self::Depth];

    /// In metres. `None` for a model under a millimetre this way, which is
    /// flat: no number here says how big it is.
    #[must_use]
    pub fn of(self, bounds: &Aabb) -> Option<f64> {
        let metres = f64::from(bounds.size()[self as usize]);
        (metres >= 0.001).then_some(metres)
    }
}

/// The SHA-256 of a file's bytes, in lowercase hex: its name in its venue.
#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Deserialize, serde::Serialize,
)]
#[serde(try_from = "String")]
pub struct FileHash(String);

impl FileHash {
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Sha256::new_with_prefix(bytes).into()
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The hash of everything `digest` has read.
impl From<Sha256> for FileHash {
    fn from(digest: Sha256) -> Self {
        Self(format!("{:x}", digest.finalize()))
    }
}

impl fmt::Display for FileHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotAFileHash;

impl fmt::Display for NotAFileHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("A venue file is named by a SHA-256 in lowercase hex")
    }
}

impl std::error::Error for NotAFileHash {}

impl FromStr for FileHash {
    type Err = NotAFileHash;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.to_owned().try_into()
    }
}

impl TryFrom<String> for FileHash {
    type Error = NotAFileHash;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let hex = |byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        if text.len() == 64 && text.bytes().all(hex) {
            Ok(Self(text))
        } else {
            Err(NotAFileHash)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_catalog_id_names_its_own_piece() {
        for piece in catalog::pieces() {
            let named = AssetRef::parse(piece.id).and_then(|asset| asset.piece());
            assert_eq!(named.map(|found| found.id), Some(piece.id));
        }
    }

    #[test]
    fn a_model_is_read_back_from_the_ref_it_is_written_as() {
        let hash = FileHash::of(b"bytes");
        let model = ModelRef::from(hash.clone());
        let stored = model.to_string();
        assert_eq!(stored, format!("glb:{hash}"));
        assert!(matches!(AssetRef::parse(&stored), Some(AssetRef::Model(read)) if read == model));
    }

    #[test]
    fn a_placed_model_is_read_back_to_the_last_bit() {
        let placed = Mat4::from_translation(Vec3::new(0.1, -30.7, 1e-5))
            * Mat4::from_scale(Vec3::new(-1.8, 1.0, 1.0 / 3.0))
            * Mat4::from_rotation_z(0.8);
        let model = ModelRef {
            file: FileHash::of(b"bytes"),
            placement: Placement::new(placed).unwrap(),
        };
        let read = AssetRef::parse(&model.to_string());
        assert!(matches!(read, Some(AssetRef::Model(read)) if read == model));
    }

    #[test]
    fn a_model_is_resized_about_a_point_and_keeps_its_proportions() {
        let sheared = Mat4::from_scale(Vec3::new(-2.0, 1.0, 1.0)) * Mat4::from_rotation_y(0.5);
        let was = Placement::new(sheared).unwrap();
        let foot = Vec3::new(40.0, 0.5, -3.0);
        let now = was.resized(2.5, foot).unwrap();
        for corner in [Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z] {
            let [was, now] = [was, now].map(|p| p.matrix().transform_point3(corner) - foot);
            assert!((was * 2.5).distance(now) < 1e-4, "{was} {now}");
        }
        for factor in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(was.resized(factor, foot), None);
        }
    }

    #[test]
    fn a_malformed_ref_names_nothing() {
        let hash = FileHash::of(b"bytes");
        let upper = hash.as_str().to_uppercase();
        let short = &hash.as_str()[1..];
        for stored in [
            String::new(),
            "truss/stright".into(),
            "glb:".into(),
            format!("glb:{short}"),
            format!("glb:{upper}"),
            format!("glb:{hash} "),
            format!("glb:{hash}/object"),
            format!("glb:{hash}@"),
            format!("glb:{hash}@1,0,0,0,1,0,0,0,1,0,0"),
            format!("glb:{hash}@1,0,0,0,1,0,0,0,1,0,0,0,0"),
            format!("glb:{hash}@1,0,0,0,1,0,0,0,1,0,0,x"),
            format!("glb:{hash}@1,0,0,0,1,0,0,0,1,0,0,NaN"),
            format!("glb:{hash}@1,0,0,0,1,0,0,0,1,0,0,1e30"),
            // Flat.
            format!("glb:{hash}@1,0,0,0,1,0,0,0,0,0,0,0"),
            format!("GLB:{hash}"),
            hash.to_string(),
            // A known name after a prefix is still not the piece.
            "glb:truss/straight".into(),
        ] {
            assert!(AssetRef::parse(&stored).is_none(), "{stored:?}");
        }
    }

    #[test]
    fn only_a_model_can_stand_in_for_a_light() {
        let spelled = Some("truss/straight");
        assert!(AssetRef::of(NodeKind::Piece, spelled).is_some());
        assert!(AssetRef::of(NodeKind::Fixture, spelled).is_none());
        assert!(AssetRef::of(NodeKind::Venue, None).is_none());
        let model = format!("glb:{}", "a".repeat(64));
        assert!(matches!(
            AssetRef::of(NodeKind::Fixture, Some(&model)),
            Some(AssetRef::Model(_))
        ));
    }
}
