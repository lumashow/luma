//! What a set piece's `catalog_ref` names, read once.
//!
//! The column is a string and syncs as one, and it has three spellings:
//!
//! - a [`catalog`](crate::catalog) id, such as `truss/straight`;
//! - `glb:<sha256>`, a GLB the venue owns;
//! - `mvr:<sha256>/<uuid>`, an object of an imported scene, whose looks are in
//!   the archive.
//!
//! [`AssetRef::parse`] is the only reader of those spellings and [`ModelRef`]'s
//! `Display` the only writer of the last two. A light without a definition can
//! name its own model. A definition path is never a set piece.

use std::fmt;
use std::str::FromStr;

use sha2::{Digest, Sha256};

use crate::catalog::{self, Piece};
use crate::venue::NodeKind;

const FILE: &str = "glb:";
const OBJECT: &str = "mvr:";

/// What a set piece looks like.
#[derive(Clone)]
pub enum AssetRef {
    Catalog(&'static Piece),
    Model(ModelRef),
}

impl AssetRef {
    /// `None` for a ref that names nothing: a piece this catalog does not hold,
    /// or a malformed `glb:` or `mvr:` ref. The row is synced, so it may hold
    /// anything. A model that is named here may still be missing: only whoever
    /// reads the venue's files can tell.
    #[must_use]
    pub fn parse(catalog_ref: &str) -> Option<Self> {
        if let Some(hash) = catalog_ref.strip_prefix(FILE) {
            return Some(Self::Model(ModelRef::File(hash.parse().ok()?)));
        }
        if let Some(object) = catalog_ref.strip_prefix(OBJECT) {
            let (archive, uuid) = object.split_once('/')?;
            let object = SceneObject::new(archive.parse().ok()?, uuid)?;
            return Some(Self::Model(ModelRef::Object(object)));
        }
        catalog::piece(catalog_ref).map(Self::Catalog)
    }

    /// A light may name a model in the absence of a fixture definition.
    /// Its fixture path must never be mistaken for a catalog piece.
    #[must_use]
    pub fn of(kind: NodeKind, catalog_ref: Option<&str>) -> Option<Self> {
        match Self::parse(catalog_ref?)? {
            Self::Catalog(_) if kind == NodeKind::Fixture => None,
            asset => Some(asset),
        }
    }

    #[must_use]
    pub fn piece(&self) -> Option<&'static Piece> {
        match self {
            Self::Catalog(piece) => Some(piece),
            Self::Model(_) => None,
        }
    }
}

/// A model of the venue's own. It has no catalog entry, sockets or measured
/// box, because its bytes are the venue's and not the app's.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ModelRef {
    /// A GLB, whole.
    File(FileHash),
    /// What one object of an imported scene draws, which may be nothing: a
    /// group is an object too.
    Object(SceneObject),
}

/// The `catalog_ref` that names this model.
impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(hash) => write!(f, "{FILE}{hash}"),
            Self::Object(SceneObject { archive, uuid }) => write!(f, "{OBJECT}{archive}/{uuid}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SceneObject {
    archive: FileHash,
    uuid: String,
}

impl SceneObject {
    /// `None` for an empty `uuid`. Any other is kept as the archive spells it,
    /// because files in use do not all hold real UUIDs.
    #[must_use]
    pub fn new(archive: FileHash, uuid: &str) -> Option<Self> {
        (!uuid.is_empty()).then(|| Self {
            archive,
            uuid: uuid.to_owned(),
        })
    }

    #[must_use]
    pub fn archive(&self) -> &FileHash {
        &self.archive
    }

    #[must_use]
    pub fn uuid(&self) -> &str {
        &self.uuid
    }
}

/// The SHA-256 of a file's bytes, in lowercase hex: its name in its venue.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Deserialize)]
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
        let object = |uuid| SceneObject::new(hash.clone(), uuid).map(ModelRef::Object);
        for (model, stored) in [
            (Some(ModelRef::File(hash.clone())), format!("glb:{hash}")),
            (
                object("B8418183-c17d-806b-aa33-4126dd742ac1"),
                format!("mvr:{hash}/B8418183-c17d-806b-aa33-4126dd742ac1"),
            ),
            // An archive's ids are whatever its maker wrote.
            (object("layer/1 ä"), format!("mvr:{hash}/layer/1 ä")),
        ] {
            let model = model.unwrap();
            assert_eq!(model.to_string(), stored);
            assert!(
                matches!(AssetRef::parse(&stored), Some(AssetRef::Model(read)) if read == model),
                "{stored}"
            );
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
            format!("GLB:{hash}"),
            hash.to_string(),
            "mvr:".into(),
            format!("mvr:{hash}"),
            format!("mvr:{hash}/"),
            format!("mvr:{short}/object"),
            format!("mvr:{upper}/object"),
            "mvr:/object".into(),
            // A known name after a prefix is still not the piece.
            "glb:truss/straight".into(),
            "mvr:truss/straight".into(),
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
            Some(AssetRef::Model(ModelRef::File(_)))
        ));
    }
}
