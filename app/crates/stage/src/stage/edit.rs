use std::collections::{BTreeMap, HashSet};

use luma_core::{Event, LibraryError, Luma};
use luma_lib::models::venue_graph::PlacementReport;
use luma_render::frame::EditorObject;
use luma_scene::asset::Dimension;
use luma_scene::venue::{Attachment, LocalTransform, NodeSockets as _};
use rune::Tx;

use super::build::ParamScrub;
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
    let Some(build) = build_mut(s) else { return };
    let snapshot = build.snapshot();
    let venue = build.venue_id.clone();
    build.committing = true;
    s.spawn(pending, move |s, result, tx| {
        if let Some(build) = build_mut(s).filter(|b| b.venue_id == venue) {
            build.committing = false;
            if let Ok(report) = &result {
                build.remember(snapshot);
                // What the verb touched is what the inspector should be
                // about: the piece just placed is the one about to be trimmed
                // or flipped.
                build.select(Some(report.node_id.clone()));
            }
        }
        if let Err(error) = result {
            s.report_failure("The stage was not changed", error);
        }
        s.emit(Event::VenueWritten { venue }, tx);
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
        let mut wanted = Default::default();
        if let Some(state) = crate::visualizer_mut(s)
            .filter(|state| state.venue_id == venue && state.rig_generation == generation)
        {
            if env_was_clear && env_now.is_none() {
                state.environment_edited = false;
            }
            if haze_was_clear && haze_now.is_none() {
                state.haze_edited = false;
            }
            wanted = state.rig_reloaded(loaded);
        }
        crate::visualizer::load_models(s, venue, wanted);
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
    preview_subtree(
        s,
        &selected.node,
        glam::DMat4::from_translation(glam::DVec3::Y * delta),
    );
}

pub(super) fn edit_free(
    s: &mut Luma,
    node: &str,
    change: impl FnOnce(LocalTransform) -> Option<LocalTransform>,
    preview: bool,
) {
    let Some(build) = build_state(s) else { return };
    if build.committing || build.selected.as_deref() != Some(node) {
        return;
    }
    let Some(edge) = build.graph.edge(node) else {
        return;
    };
    let Attachment::Free { at: old, .. } = &edge.attachment else {
        return;
    };
    let Some(next) = change(*old) else { return };
    if preview {
        let Some(parent) = build.held_by(edge) else {
            return;
        };
        let delta = parent * next.matrix() * (parent * old.matrix()).inverse();
        preview_subtree(s, node, delta);
    } else {
        let pending = s
            .library
            .move_free(&build.venue_id, vec![(node.to_owned(), next)]);
        verb(s, pending);
    }
}

/// A preview changes only what is drawn, so a drag is one write and one undo
/// step.
pub(super) fn resize_model(
    s: &mut Luma,
    node: &str,
    dimension: Dimension,
    metres: f64,
    preview: bool,
) {
    let Some(build) = build_state(s) else { return };
    if build.committing || build.selected.as_deref() != Some(node) {
        return;
    }
    if preview {
        if let Some(view) = crate::visualizer_mut(s) {
            view.preview_model_size(node, dimension, metres);
        }
    } else if let Some(node) = build.graph.node(node)
        && let Some(was) = &node.catalog_ref
    {
        let pending = s
            .library
            .resize_model(&build.venue_id, &node.id, was, dimension, metres);
        verb(s, pending);
    }
}

/// Apply each preview to the solved poses, never to the last preview. This
/// carries children rigidly and preserves a light's aim relative to its mount.
fn preview_subtree(s: &mut Luma, node: &str, delta: glam::DMat4) {
    let Some(build) = build_state(s) else { return };
    let poses = build
        .graph
        .subtree(node)
        .into_iter()
        .filter_map(|id| {
            let pose = build.room.pose(&id)?;
            Some((id, delta * pose))
        })
        .collect();
    if let Some(view) = crate::visualizer_mut(s) {
        view.preview_stage_poses(&poses);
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
            let mate = build.graph.edge(&node)?.mate()?;
            let height = build.room.socket_world(&node, &mate.my_socket)?.y;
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
    set_param_over(s, node, Vec::new(), key, value, tx);
}

/// [`set_param`], and `under`, the nodes whose own value would hide this one,
/// lose theirs: one edit, and one undo.
pub(crate) fn set_param_over(
    s: &mut Luma,
    node: &str,
    under: Vec<String>,
    key: &str,
    value: f64,
    tx: &mut Tx,
) {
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
                under,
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
    let writes: Vec<_> = std::mem::take(&mut scrub.under)
        .into_iter()
        .map(|node| (node, 0.0))
        .chain([(node, value)])
        .map(|(node, value)| {
            let params = BTreeMap::from([(key.clone(), value)]);
            s.library.set_params(&venue, &node, params, None)
        })
        .collect();
    let write = async move {
        for write in writes {
            write.await?;
        }
        Ok::<_, LibraryError>(())
    };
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

/// The gizmo previewed by writing the scene. A node held by a transform is
/// written as the transform it now has from its parent; a piece on a socket's
/// position *lives* in its joint, so the release inverts the mate — the same
/// [`luma_scene::venue::invert_placement`] the drop path uses — and writes
/// `(u, v, yaw, trim)` through the ordinary verb. The re-solve then hands back
/// the pose that was previewed, read out of the graph.
pub(crate) fn commit_pose(s: &mut Luma, pieces: Vec<String>, _tx: &mut Tx) {
    let Some(build) = build_state(s) else {
        return;
    };
    let venue = build.venue_id.clone();
    // What hangs on a moved node follows it: written too, it would move twice.
    let carried: HashSet<String> = pieces
        .iter()
        .flat_map(|id| build.graph.subtree(id).into_iter().skip(1))
        .collect();
    let (free, seated): (Vec<&String>, Vec<&String>) = pieces
        .iter()
        .filter(|id| !carried.contains(*id))
        .partition(|id| {
            build
                .graph
                .edge(id)
                .is_some_and(|edge| edge.mate().is_none())
        });
    let moves: Vec<_> = free
        .into_iter()
        .filter_map(|id| {
            let drawn = crate::area(s).visualizer.as_ref()?.piece_pose_three(id)?;
            Some((id.clone(), build.moved_transform(id, drawn)?))
        })
        .collect();
    let jobs: Vec<_> = seated
        .into_iter()
        .filter_map(|id| gizmo_seat(s, id).map(|params| (id.clone(), params)))
        .collect();
    if !moves.is_empty() {
        let pending = s.library.move_free(&venue, moves);
        verb(s, pending);
    }
    for (node, params) in jobs {
        let pending = s.library.set_params(&venue, &node, params, None);
        verb(s, pending);
    }
}

fn gizmo_seat(s: &Luma, node: &str) -> Option<BTreeMap<String, f64>> {
    let build = build_state(s)?;
    let world = crate::area(s).visualizer.as_ref()?.piece_pose_three(node)?;
    let edge = build.graph.edge(node)?;
    let mate = edge.mate()?;
    let host = build.room.socket(&edge.parent, &mate.their_socket)?;
    let parent_world = build.room.pose(&edge.parent)?;
    let data = build.graph.node(node)?;
    let held_sockets = build.sockets.sockets(data);
    let held = held_sockets.iter().find(|s| s.name == mate.my_socket)?;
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
pub(crate) fn delete(s: &mut Luma) {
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
    if nodes.is_empty() {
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
    // The whole selection in one write, so it goes at once or not at all.
    let pending = s.library.delete_subtrees(&venue, &nodes);
    s.spawn(pending, move |s, result, tx| {
        let deleted = result.is_ok();
        if let Some(build) = build_mut(s) {
            build.committing = false;
            build.select(None);
            if deleted {
                build.remember(snapshot);
            }
        }
        if let Err(error) = result {
            s.report_failure("The pieces were not removed", error.to_string());
        }
        reload_stage(s, tx);
    });
}
