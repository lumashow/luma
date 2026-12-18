use serde::{Deserialize, Serialize};

/// A venue's named set of tracks. It holds links, not tracks: a track's scores
/// belong to the track (track + venue), so a track in two folders shows the same
/// scores in both, and deleting a folder deletes only its links.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    pub id: String,
    pub venue_id: String,
    pub name: String,
    /// The tracks it holds, by track id.
    pub track_ids: Vec<String>,
}
