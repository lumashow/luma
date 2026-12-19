//! What a set piece's `catalog_ref` names, read once.
//!
//! The column is a string and syncs as one, and it has two spellings:
//!
//! - a [`catalog`](crate::catalog) id, such as `truss/straight`;
//! - `glb:<sha256>`, a GLB the venue owns.
//!
//! [`AssetRef::parse`] is the only reader of those spellings and [`ModelRef`]'s
//! `Display` the only writer of the model reference. A light without a definition can
//! name its own model. A definition path is never a set piece.

use std::fmt;
use std::str::FromStr;

use sha2::{Digest, Sha256};

use crate::catalog::{self, Piece};
use crate::venue::NodeKind;

const FILE: &str = "glb:";

/// What a set piece looks like.
#[derive(Clone)]
pub enum AssetRef {
    Catalog(&'static Piece),
    Model(ModelRef),
}

impl AssetRef {
    /// `None` for a ref that names nothing: a piece this catalog does not hold,
    /// or a malformed `glb:` ref. The row is synced, so it may hold
    /// anything. A model that is named here may still be missing: only whoever
    /// reads the venue's files can tell.
    #[must_use]
    pub fn parse(catalog_ref: &str) -> Option<Self> {
        if let Some(hash) = catalog_ref.strip_prefix(FILE) {
            return Some(Self::Model(ModelRef(hash.parse().ok()?)));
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
#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Deserialize, serde::Serialize,
)]
pub struct ModelRef(pub FileHash);

impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{FILE}{}", self.0)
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
        let model = ModelRef(hash.clone());
        let stored = model.to_string();
        assert_eq!(stored, format!("glb:{hash}"));
        assert!(matches!(AssetRef::parse(&stored), Some(AssetRef::Model(read)) if read == model));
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
            Some(AssetRef::Model(ModelRef(_)))
        ));
    }
}
