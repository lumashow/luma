//! A venue not yet restored waits in [`SavedVenues::unopened`] and is written
//! back unchanged, so visiting one venue does not forget another's.

use std::collections::BTreeMap;
use std::future::Future;

use luma_core::session::Stored;
use luma_core::workspace::{Mode, Modes, Target};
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

impl SavedVenue {
    /// How a venue in the window with `modes` is saved.
    fn of(modes: &Modes<()>) -> Self {
        let (mode, bodies, front) = saved(modes);
        Self {
            mode,
            bodies: bodies
                .map(|target| SavedBody {
                    target: target.clone(),
                })
                .collect(),
            front: front.cloned(),
        }
    }

    /// Whether this is how `modes` is saved, found without building it.
    fn is(&self, modes: &Modes<()>) -> bool {
        let (mode, bodies, front) = saved(modes);
        self.mode == mode
            && self.bodies.iter().map(|body| &body.target).eq(bodies)
            && self.front.as_ref() == front
    }
}

/// What a venue in the window saves, borrowed: its mode, its pages, and the
/// tab Arrange shows.
fn saved(modes: &Modes<()>) -> (Mode, impl Iterator<Item = &Target>, Option<&Target>) {
    (
        modes.mode(),
        modes.iter().map(|slot| &slot.target),
        modes.of_mode(Mode::Arrange).map(|slot| &slot.target),
    )
}

impl Snapshot {
    /// Whether this is `unopened` and the `open` venues as they are, which
    /// share no venue.
    fn is<'a>(
        &self,
        unopened: &BTreeMap<String, SavedVenue>,
        open: impl Iterator<Item = (&'a str, &'a Modes<()>)>,
    ) -> bool {
        let mut venues = unopened.len();
        for (venue, modes) in open {
            venues += 1;
            if !self.venues.get(venue).is_some_and(|saved| saved.is(modes)) {
                return false;
            }
        }
        self.venues.len() == venues
            && unopened
                .iter()
                .all(|(venue, saved)| self.venues.get(venue) == Some(saved))
    }
}

/// The venues in the window. Half-restored venues are skipped: what was
/// saved stays the truth until their score is back.
fn open_venues(s: &Luma) -> impl Iterator<Item = (&str, &Modes<()>)> {
    let unopened = &me(s).saved.unopened;
    s.venues
        .sets(&s.workspace)
        .filter(move |(venue, _)| !unopened.contains_key(*venue))
}

/// Runs every frame, so what is saved is compared in place and built only
/// when it changes.
pub(crate) fn save(s: &mut Luma) {
    let saved = &me(s).saved;
    if saved.stored.value().is(&saved.unopened, open_venues(s)) {
        return;
    }
    let mut venues = saved.unopened.clone();
    venues.extend(open_venues(s).map(|(venue, modes)| (venue.to_string(), SavedVenue::of(modes))));
    s.store_session(|s| &mut me_mut(s).saved.stored, Snapshot { venues });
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

    fn arranging(track: &str) -> Modes<()> {
        let mut modes = Modes::default();
        modes.open(
            Target::Score {
                venue: "club".into(),
                track: track.into(),
                score: "main".into(),
            },
            || (),
        );
        modes.set_mode(Mode::Arrange);
        modes
    }

    #[test]
    fn a_snapshot_is_the_unopened_and_the_open_venues_together() {
        let hall = SavedVenue {
            mode: Mode::Rig,
            bodies: Vec::new(),
            front: None,
        };
        let unopened = BTreeMap::from([("hall".to_string(), hall)]);
        let club = arranging("track");
        let mut venues = unopened.clone();
        venues.insert("club".to_string(), SavedVenue::of(&club));
        let saved = Snapshot { venues };
        assert!(saved.is(&unopened, [("club", &club)].into_iter()));

        let mut moved = arranging("track");
        moved.set_mode(Mode::Live);
        assert!(
            !saved.is(&unopened, [("club", &moved)].into_iter()),
            "a venue changed mode"
        );
        let other = arranging("other");
        assert!(
            !saved.is(&unopened, [("club", &other)].into_iter()),
            "a venue opened another score"
        );
        assert!(
            !saved.is(&BTreeMap::new(), [("club", &club)].into_iter()),
            "a venue was restored"
        );
        let park = Modes::default();
        assert!(
            !saved.is(&unopened, [("club", &club), ("park", &park)].into_iter()),
            "a venue was opened"
        );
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
