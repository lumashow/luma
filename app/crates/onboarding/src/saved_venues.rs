//! A venue not yet restored waits in [`SavedVenues::unopened`] and is written
//! back unchanged, so visiting one venue does not forget another's.

use std::collections::BTreeMap;
use std::future::Future;

use luma_core::session::Stored;
use luma_core::workspace::{Mode, Target};
use luma_core::{Event, LibraryError, Luma};
use rune::Tx;
use serde::{Deserialize, Serialize};

use crate::{me, me_mut};

const KEY: &str = "venue-modes";

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub(crate) struct Snapshot {
    venues: BTreeMap<String, SavedVenue>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct SavedVenue {
    mode: Mode,
    /// Arrange's scores in their tabs' order, among the rest.
    bodies: Vec<SavedBody>,
    /// The tab Arrange showed; none for the track list.
    #[serde(default)]
    front: Option<Target>,
}

/// A snapshot from before the conversation followed the person across the
/// app also names each body's chat; that is read past.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct SavedBody {
    target: Target,
}

pub(crate) struct SavedVenues {
    stored: Stored<Snapshot>,
    unopened: BTreeMap<String, SavedVenue>,
}

impl Default for SavedVenues {
    fn default() -> Self {
        Self {
            stored: Stored::new(KEY).per_account(),
            unopened: BTreeMap::new(),
        }
    }
}

impl SavedVenues {
    pub(crate) fn read(stored: Option<&str>) -> Self {
        let stored = Stored::<Snapshot>::read(KEY, stored).per_account();
        Self {
            unopened: stored.value().venues.clone(),
            stored,
        }
    }

    #[cfg(test)]
    fn restoring(&self, venue_id: &str) -> bool {
        self.unopened.contains_key(venue_id)
    }
}

// Half-restored venues are skipped: what was saved stays the truth until
// their score is back.
fn snapshot(s: &Luma) -> Snapshot {
    let unopened = &me(s).saved.unopened;
    let mut venues = unopened.clone();
    for (venue, modes) in s.venues.sets(&s.workspace) {
        if unopened.contains_key(venue) {
            continue;
        }
        let bodies = modes
            .iter()
            .map(|slot| SavedBody {
                target: slot.target.clone(),
            })
            .collect();
        venues.insert(
            venue.to_string(),
            SavedVenue {
                mode: modes.mode(),
                bodies,
                front: modes.of_mode(Mode::Arrange).map(|slot| slot.target.clone()),
            },
        );
    }
    Snapshot { venues }
}

pub(crate) fn save(s: &mut Luma) {
    let snapshot = snapshot(s);
    s.store_session(|s| &mut me_mut(s).saved.stored, snapshot);
}

pub(crate) fn read(
    s: &Luma,
) -> impl Future<Output = Result<Option<String>, LibraryError>> + Send + use<> {
    s.library.get_session_item(&s.account_key(KEY))
}

pub(crate) fn restore_modes(s: &mut Luma, venue_id: &str, tx: &mut Tx) {
    let Some(saved) = me(s).saved.unopened.get(venue_id).cloned() else {
        return;
    };
    for body in &saved.bodies {
        if !matches!(body.target, Target::Score { .. }) {
            s.emit(
                Event::Open {
                    target: body.target.clone(),
                    thread: None,
                },
                tx,
            );
        }
    }
    s.workspace.set_mode(saved.mode);
}

pub(crate) fn catalogue_loaded(
    s: &mut Luma,
    venue_id: &str,
    tracks: &[String],
    restore_score: bool,
    tx: &mut Tx,
) {
    let Some(saved) = me_mut(s).saved.unopened.remove(venue_id) else {
        return;
    };
    if !restore_score {
        return;
    }
    // Each tab opens in its place, then the front one comes forward again.
    // Opening a score shows Arrange; the mode on screen wins.
    let mode = s.workspace.mode();
    let here =
        |target: &Target| matches!(target, Target::Score { track, .. } if tracks.contains(track));
    for body in saved.bodies.into_iter().filter(|body| here(&body.target)) {
        s.emit(
            Event::Open {
                target: body.target,
                thread: None,
            },
            tx,
        );
    }
    match saved.front.filter(here) {
        Some(front) => s.emit(
            Event::Open {
                target: front,
                thread: None,
            },
            tx,
        ),
        None => s.workspace.show_tracks(),
    }
    s.workspace.set_mode(mode);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_round_trips_through_its_stored_form() {
        let mut venues = BTreeMap::new();
        venues.insert(
            "club".to_string(),
            SavedVenue {
                mode: Mode::Live,
                bodies: vec![
                    SavedBody {
                        target: Target::Score {
                            venue: "club".into(),
                            track: "track".into(),
                            score: "main".into(),
                        },
                    },
                    SavedBody {
                        target: Target::Perform {
                            venue: "club".into(),
                        },
                    },
                ],
                front: Some(Target::Score {
                    venue: "club".into(),
                    track: "track".into(),
                    score: "main".into(),
                }),
            },
        );
        let snapshot = Snapshot { venues };
        let json = serde_json::to_string(&snapshot).unwrap();
        let read = SavedVenues::read(Some(&json));
        assert_eq!(read.stored.value(), &snapshot);
        assert_eq!(read.unopened, snapshot.venues);
        assert!(read.restoring("club"));
        assert!(!read.restoring("hall"));
    }

    #[test]
    fn a_snapshot_that_named_each_pages_chat_still_reads() {
        let json = r#"{"venues":{"club":{"mode":"arrange","bodies":[{"target":{"kind":"perform","venue":"club"},"thread":"old"}]}}}"#;
        let read = SavedVenues::read(Some(json));
        assert_eq!(
            read.unopened["club"].bodies,
            [SavedBody {
                target: Target::Perform {
                    venue: "club".into()
                }
            }]
        );
    }

    #[test]
    fn a_snapshot_saved_before_tabs_still_reads() {
        let json = r#"{"venues":{"club":{"mode":"arrange","bodies":[]}}}"#;
        let read = SavedVenues::read(Some(json));
        assert_eq!(read.unopened["club"].front, None);
        assert!(read.restoring("club"));
    }
}
