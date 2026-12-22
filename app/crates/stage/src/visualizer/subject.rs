use super::*;

use luma_core::workspace::Target;

/// A named triple rather than a bare tuple: the two `String`s are the same
/// type as each other, which is exactly when positional returns start getting
/// swapped by accident.
struct StageSubject {
    venue_id: String,
    lit: Option<Lit>,
    bass: Option<Bass>,
    /// The open score's track.
    track: Option<String>,
    rigging: bool,
}

/// The id is the answer to *which document*; the ordinal is only how a person
/// names it, carried alongside so stage automation can identify it without a
/// second read. Compared whole rather than by id, so a renumbering — a
/// sibling score deleted out from under this one — refreshes the readout
/// instead of leaving it naming a position the sidebar no longer uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Lit {
    pub(crate) score: String,
    pub(crate) ordinal: i64,
}

/// **The room comes from the venue on screen, not from the visible tab.**
/// Every tab in a venue's set is worked on against that room, so switching
/// tabs leaves the stage exactly where it was. Only the *lighting* asks the
/// tab, because only a score tab has a score to composite.
fn stage_subject(s: &Luma) -> Option<StageSubject> {
    // A hidden pane drops the stage rather than merely leaving it undrawn,
    // so a collapsed pane does not keep a GPU and a loaded rig alive
    // behind it.
    if s.shell.visualizer_hidden {
        return None;
    }
    // Nothing open below it is nothing to be a view *of*. A venue picked in
    // the sidebar is a browser, not a room being worked on, and raising a
    // stage over it loads that venue's whole rig and builds its scene for a
    // surface nobody asked for.
    if s.workspace.is_empty() {
        return None;
    }
    let venue_id = s.venues.current()?.to_string();
    let score = match s.workspace.active() {
        Some(Target::Score {
            venue,
            track,
            score,
        }) if *venue == venue_id => Some((track, score)),
        _ => None,
    };
    let lit = score.map(|(_, score)| Lit {
        score: score.clone(),
        ordinal: s
            .stage
            .score_ordinal
            .and_then(|ordinal| ordinal(s, score))
            .unwrap_or_default(),
    });
    let bass = score.and_then(|(track, _)| s.library.track_audio(track));
    Some(StageSubject {
        venue_id,
        lit,
        bass,
        track: score.map(|(track, _)| track.clone()),
        rigging: matches!(s.workspace.active(), Some(Target::Venue { .. })),
    })
}

/// Done every frame rather than at every navigation: a navigation is a field
/// assignment, and a gesture that forgot to ask would leave the stage
/// lighting a room nothing on screen is about. Comparing the venue *and* the
/// score is what separates the two costs — a different room rebuilds, a
/// different track only re-composites (see [`Visualizer::relight`]).
pub(crate) fn sync_visualizer(s: &mut Luma) -> bool {
    let Some(StageSubject {
        venue_id,
        lit: subject,
        bass,
        track,
        rigging,
    }) = stage_subject(s)
    else {
        return crate::area_mut(s).visualizer.take().is_some();
    };
    let mut changed = false;
    let current = crate::area(s)
        .visualizer
        .as_ref()
        .map(|state| (state.venue_id == venue_id, state.subject != subject));
    match current {
        Some((true, relight)) => {
            if relight {
                Visualizer::relight(s, subject);
                changed = true;
            }
        }
        _ => {
            let mut opened = Visualizer::open(s, &venue_id, subject);
            opened.restore_pose(crate::area(s).saved_cameras.value().pose(&venue_id));
            crate::area_mut(s).visualizer = Some(opened);
            changed = true;
        }
    }
    let exporting = s.shell.exporting_show;
    crowd::follow_song(s, track, &bass);
    if let Some(state) = crate::visualizer_mut(s) {
        state.bass = bass;
        if state.exporting != exporting {
            state.exporting = exporting;
            changed = true;
        }
        if state.rigging != rigging {
            state.set_rigging(rigging);
            changed = true;
        }
    }
    changed
}
