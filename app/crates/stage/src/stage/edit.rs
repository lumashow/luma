use std::collections::BTreeMap;

use luma_core::{Event, LibraryError, Luma};
use luma_lib::models::venue_graph::PlacementReport;
use luma_render::frame::EditorObject;
use luma_scene::venue::NodeSockets as _;
use rune::Tx;

use super::build::{Build, ParamScrub, Snapshot};
use super::page::{build_mut, build_state};

/// Every mutating command returns the whole solved venue, so there is exactly
/// one place a report is unpacked and exactly one place the room is re-read.
/// `committing` is what keeps a second release during the round trip from
/// placing a second copy.
pub(super) fn verb(
    s: &mut Luma,
    pending: impl std::future::Future<Output = Result<PlacementReport, LibraryError>> + Send + 'static,
) {
    // What the verb is about to replace is what undo restores.
    let snapshot = build_state(s).map(Build::snapshot);
    if let Some(build) = build_mut(s) {
        build.committing = true;
    }
    s.spawn(pending, move |s, result, tx| {
        if let Some(build) = build_mut(s) {
            build.committing = false;
            if let Ok(report) = &result {
                if let Some(snapshot) = snapshot {
                    build.remember(snapshot);
                }
                // What the verb touched is what the inspector should be
                // about: the piece just placed is the one about to be trimmed
                // or flipped.
                build.select(Some(report.node_id.clone()));
            }
        }
        if let Err(error) = result {
            s.report_failure("The stage was not changed", error);
        }
        reload_stage(s, tx);
    });
}

pub(crate) fn reload_stage(s: &mut Luma, tx: &mut Tx) {
    let Some(venue) = crate::area(s)
        .visualizer
        .as_ref()
        .map(|v| v.venue_id.clone())
    else {
        return;
    };
    s.emit(Event::VenueWritten { venue }, tx);
}

/// The whole rig rather than the report's venue: the picture is built from
/// fixture definitions and meshes as well as poses, and a builder that
/// updated the graph without the scene would draw the room it had before the
/// edit.
pub(crate) fn reload_venue(
    s: &mut Luma,
    venue: String,
    then: impl FnOnce(&mut Luma, &mut Tx) + Send + 'static,
) {
    let Some(generation) = crate::visualizer_mut(s)
        .filter(|state| state.venue_id == venue)
        .map(|state| {
            state.rig_generation += 1;
            state.rig_generation
        })
    else {
        return;
    };
    let (env_in_flight, haze_in_flight) = crate::area(s).saves.unsettled_room(&venue);
    let (env_was_clear, haze_was_clear) = (env_in_flight.is_none(), haze_in_flight.is_none());
    let pending = s.library.venue_rig(&venue);
    s.spawn(pending, move |s, loaded, tx| {
        let (env_now, haze_now) = crate::area(s).saves.unsettled_room(&venue);
        if let Some(state) = crate::visualizer_mut(s)
            .filter(|state| state.venue_id == venue && state.rig_generation == generation)
        {
            if env_was_clear && env_now.is_none() {
                state.environment_edited = false;
            }
            if haze_was_clear && haze_now.is_none() {
                state.haze_edited = false;
            }
            state.rig_reloaded(loaded);
        }
        then(s, tx);
    });
}

pub(crate) fn set_room(s: &mut Luma, size: Option<[f64; 3]>) {
    let Some(build) = build_mut(s) else {
        return;
    };
    if build.committing {
        return;
    }
    build.committing = true;
    let snapshot = build.snapshot();
    let venue = build.venue_id.clone();
    let pending = s.library.set_room(&venue, size);
    s.spawn(pending, move |s, result, tx| {
        if let Some(build) = build_mut(s) {
            build.committing = false;
            if result.is_ok() {
                build.remember(snapshot);
            }
        }
        if let Err(error) = result {
            s.report_failure("The room was not changed", error);
        }
        reload_stage(s, tx);
    });
}

/// The verb derives the row from the member server-side and answers with the
/// row as it now is; the selection follows it. A count that does not fit is
/// an `Err` and changes nothing — the report line says why.
pub(crate) fn redistribute(s: &mut Luma, member: String, count: usize) {
    let Some(build) = build_mut(s) else {
        return;
    };
    if build.committing {
        return;
    }
    build.committing = true;
    let snapshot = build.snapshot();
    let venue = build.venue_id.clone();
    let layout = luma_lib::models::distribute::DistributeLayout::from(build.distribution_layout);
    let pending = s.library.redistribute(&venue, &member, count, layout);
    s.spawn(pending, move |s, result, tx| {
        match &result {
            Ok(report) => {
                let ids: Vec<String> = report.fixtures.iter().map(|f| f.id.clone()).collect();
                if let Some(state) = crate::visualizer_mut(s) {
                    state.replace_selection(ids.iter().cloned().map(EditorObject::Fixture));
                }
                if let Some(build) = build_mut(s) {
                    build.committing = false;
                    build.select(ids.last().cloned());
                    build.distribution = ids;
                    build.remember(snapshot);
                }
            }
            Err(error) => {
                if let Some(build) = build_mut(s) {
                    build.committing = false;
                }
                s.report_failure("The lights were not spread out", error);
            }
        }
        reload_stage(s, tx);
    });
}

/// Leave graph rows untouched until release so history records one gesture.
pub(crate) fn preview_trim(s: &mut Luma, metres: f64) {
    let Some(build) = build_state(s) else {
        return;
    };
    if build.committing || !metres.is_finite() {
        return;
    }
    let Some(selected) = build.selected_view() else {
        return;
    };
    let delta = metres - selected.trim;
    let poses: Vec<_> = build
        .graph
        .subtree(&selected.node)
        .iter()
        .filter_map(|id| {
            let pose = build.solved.nodes.iter().find(|pose| &pose.id == id)?;
            let mut position = pose.position;
            position[2] += delta;
            Some((id.clone(), position))
        })
        .collect();
    if let Some(view) = crate::visualizer_mut(s) {
        view.preview_stage_positions(&poses);
    }
}

/// Children follow, because the resolver moves them — a subtree is a relation,
/// not a set of poses.
pub(crate) fn set_trim(s: &mut Luma, metres: f64) {
    let Some(build) = build_mut(s) else {
        return;
    };
    let (Some(node), venue) = (build.selected.clone(), build.venue_id.clone()) else {
        return;
    };
    if build.committing || !metres.is_finite() {
        return;
    }
    let minimum = build
        .selected_view()
        .and_then(|view| {
            let edge = build.graph.edge(&node)?;
            let height = build.room.socket_world(&node, &edge.my_socket)?.y;
            let (_, surface) = build.surface_below(&node)?;
            Some((surface - (height - view.trim)).max(0.0))
        })
        .unwrap_or(0.0);
    let metres = metres.max(minimum);
    let pending = s.library.set_params(
        &venue,
        &node,
        BTreeMap::from([("trim".to_string(), metres)]),
        None,
    );
    verb(s, pending);
}

/// `yaw` lands on the edge, which is where a mate's turn about the shared
/// normal lives.
pub(crate) fn set_param(s: &mut Luma, node: &str, key: &str, value: f64, tx: &mut Tx) {
    let Some(build) = build_mut(s) else {
        return;
    };
    match build.param_scrub.as_mut() {
        Some(scrub) if scrub.node == node && scrub.key == key => {
            scrub.value = value;
            scrub.queued = true;
            return;
        }
        // Another control's writes are still running; this value waits for a
        // moment when nothing is in flight.
        Some(_) => return,
        None => {
            build.param_scrub = Some(ParamScrub {
                node: node.to_string(),
                key: key.to_string(),
                value,
                queued: true,
                snapshot: build.snapshot(),
                wrote: false,
            });
        }
    }
    send_param_scrub(s, tx);
}

fn send_param_scrub(s: &mut Luma, tx: &mut Tx) {
    let Some(build) = build_mut(s) else {
        return;
    };
    let venue = build.venue_id.clone();
    let Some(scrub) = build.param_scrub.as_mut() else {
        return;
    };
    if !scrub.queued {
        // Caught up: the graph now holds the last value, so the control reads
        // it again, and the whole scrub is one undo step.
        // Rig's patch reads the venue once the scrub has caught up.
        let scrub = build.param_scrub.take().expect("checked above");
        if scrub.wrote {
            build.remember(scrub.snapshot);
            s.emit(Event::VenueWritten { venue }, tx);
        }
        return;
    }
    scrub.queued = false;
    let (node, key, value) = (scrub.node.clone(), scrub.key.clone(), scrub.value);
    let write = s
        .library
        .set_params(&venue, &node, BTreeMap::from([(key, value)]), None);
    s.spawn(write, move |s, result, _| {
        match &result {
            Ok(_) => {
                if let Some(scrub) = build_mut(s).and_then(|build| build.param_scrub.as_mut()) {
                    scrub.wrote = true;
                }
            }
            Err(error) => s.report_failure("The change was not saved", error),
        }
        reload_venue(s, venue, send_param_scrub);
    });
}

/// The gizmo previewed by writing the scene; a piece's position *lives* in its
/// joint, so the release inverts the mate — the same
/// [`luma_scene::venue::invert_placement`] the drop path uses — and writes
/// `(u, v, yaw, trim)` through the ordinary verb. The re-solve then hands back
/// the pose that was previewed, read out of the graph.
pub(crate) fn commit_pose(s: &mut Luma, pieces: Vec<String>, _tx: &mut Tx) {
    let Some(venue) = build_state(s).map(|build| build.venue_id.clone()) else {
        return;
    };
    let jobs: Vec<_> = pieces
        .iter()
        .filter_map(|id| gizmo_seat(s, id).map(|params| (id.clone(), params)))
        .collect();
    for (node, params) in jobs {
        let pending = s.library.set_params(&venue, &node, params, None);
        verb(s, pending);
    }
}

fn gizmo_seat(s: &Luma, node: &str) -> Option<BTreeMap<String, f64>> {
    let build = build_state(s)?;
    let world = crate::area(s).visualizer.as_ref()?.piece_pose_three(node)?;
    let edge = build.graph.edge(node)?;
    let host = build.room.socket(&edge.parent, &edge.their_socket)?;
    let parent_world = build.room.pose(&edge.parent)?;
    let data = build.graph.node(node)?;
    let held_sockets = build.sockets.sockets(data);
    let held = held_sockets.iter().find(|s| s.name == edge.my_socket)?;
    let seat = luma_scene::venue::invert_placement(world, parent_world, host, held, data.kind);
    Some(BTreeMap::from([
        ("u".to_string(), seat.u),
        ("v".to_string(), seat.v),
        ("trim".to_string(), seat.trim.max(0.0)),
        ("yaw".to_string(), seat.yaw),
    ]))
}

/// A restore the server refuses burns both stacks — what they hold no longer
/// matches the venue, and a history that might half-apply is worse than none.
pub(crate) fn time_travel(s: &mut Luma, forward: bool, _tx: &mut Tx) {
    let Some(build) = build_mut(s) else {
        return;
    };
    if build.committing {
        return;
    }
    let target = if forward {
        build.redo.pop()
    } else {
        build.undo.pop()
    };
    let Some(target) = target else {
        return;
    };
    let present = build.snapshot();
    if forward {
        build.undo.push(present);
    } else {
        build.redo.push(present);
    }
    build.committing = true;
    let venue = build.venue_id.clone();
    let pending = s.library.restore_graph(&venue, &target.rows, &target.patch);
    s.spawn(pending, move |s, result, tx| {
        if let Some(build) = build_mut(s) {
            build.committing = false;
            if result.is_err() {
                build.forget_history();
            }
        }
        if let Err(error) = result {
            s.report_failure(
                if forward {
                    "Could not redo that"
                } else {
                    "Could not undo that"
                },
                error,
            );
        }
        reload_stage(s, tx);
    });
}

/// Scene removal is undoable: a deleted light's patch row comes back with it.
pub(crate) fn delete(s: &mut Luma, tx: &mut Tx) {
    let Some(build) = build_state(s) else {
        return;
    };
    if build.committing {
        return;
    }
    let mut nodes: Vec<String> = crate::area(s)
        .visualizer
        .as_ref()
        .map(|state| {
            state
                .selected_objects()
                .iter()
                .map(|object| match object {
                    EditorObject::Fixture(id) | EditorObject::StagePiece(id) => id.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    if nodes.is_empty() {
        nodes.extend(build.selected.clone());
    }
    let has_selected_ancestor = |node: &str| {
        let mut at = node;
        while let Some(edge) = build.graph.edge(at) {
            if nodes.iter().any(|n| *n == edge.parent) {
                return true;
            }
            at = &edge.parent;
        }
        false
    };
    let jobs: Vec<String> = nodes
        .iter()
        .filter(|node| !has_selected_ancestor(node) && build.graph.node(node).is_some())
        .cloned()
        .collect();
    if jobs.is_empty() {
        return;
    }
    let venue = build.venue_id.clone();
    let snapshot = build.snapshot();
    if let Some(build) = build_mut(s) {
        build.committing = true;
        build.select(None);
    }
    if let Some(state) = crate::visualizer_mut(s) {
        state.clear_selection();
    }
    run_deletes(
        s,
        venue,
        jobs.into_iter().rev().collect(),
        snapshot,
        Vec::new(),
        tx,
    );
}

/// One at a time, so each delete sees the graph the last one left.
fn run_deletes(
    s: &mut Luma,
    venue: String,
    mut jobs: Vec<String>,
    snapshot: Snapshot,
    mut errors: Vec<String>,
    tx: &mut Tx,
) {
    let Some(node) = jobs.pop() else {
        if let Some(build) = build_mut(s) {
            build.committing = false;
            build.select(None);
            // A partial batch still changed the graph; one snapshot restores
            // all of it.
            build.remember(snapshot);
        }
        if !errors.is_empty() {
            s.report_failure("Some pieces were not removed", errors.join("; "));
        }
        reload_stage(s, tx);
        return;
    };
    let pending = s.library.delete_subtree(&venue, &node);
    s.spawn(pending, move |s, result, tx| {
        if let Err(error) = result {
            errors.push(error.to_string());
        }
        run_deletes(s, venue, jobs, snapshot, errors, tx);
    });
}
