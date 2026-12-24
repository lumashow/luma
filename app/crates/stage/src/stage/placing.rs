use glam::Vec2;
use luma_core::{LibraryError, Luma};
use luma_lib::models::venue_graph::PlacementReport;
use rune::Tx;

use super::hand::{self, Extending, Hand, Held, Holding, Landing};
use super::layer::project_socket;
use super::page::{build_mut, build_state};

/// One verb in flight. Boxed because the four placements are four different
/// futures of one shape, and the caller only ever awaits them.
type Verb = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<PlacementReport, LibraryError>> + Send>,
>;

/// Both halves of the aim are used and they answer different questions: the
/// pointer's *pixel* chooses which joint the gesture means, and the world
/// point it met is where a free seat actually goes. The projection is taken
/// from the same camera the marks are drawn through ([`project_socket`]), so
/// a pointer and a mark cannot disagree.
pub(crate) fn aim(s: &mut Luma, aimed: hand::Aimed) {
    let Some(state) = crate::area(s).visualizer.as_ref() else {
        return;
    };
    let camera = state.camera();
    let pane = state.stage_pane();
    let size = (pane.size.x, pane.size.y);
    let cursor = glam::DVec2::new(
        f64::from(aimed.at.x - pane.origin.x),
        f64::from(aimed.at.y - pane.origin.y),
    );
    let project = |at: glam::DVec3| {
        project_socket(&camera, size, at)
            .map(|(p, depth)| glam::DVec3::new(f64::from(p.x), f64::from(p.y), depth))
    };
    // No pane yet is no camera to point through, and then the ladder falls
    // back to the world-space radii rather than aiming at nothing.
    let aim = (size.0 > 1.0 && size.1 > 1.0).then_some(luma_scene::snap::Aim {
        cursor,
        project: &project,
    });
    let hand::Aimed { world, hit, .. } = &aimed;
    let (world, hit) = (*world, hit.clone());
    let Some(build) = build_mut(s) else {
        return;
    };
    let held = build.held_sockets();
    let body = build.held_bounds();
    let Some(hand::Held { what, latched, .. }) = build.hand.held() else {
        return;
    };
    let kind = what.kind();
    let footing = what.footing().map(str::to_string);
    let exclude = match what {
        Holding::Duplicate { root, .. } => Some(root.clone()),
        Holding::Fixture { moving, .. } => moving.clone(),
        Holding::Piece { .. } => None,
    };
    let latch = latched.clone();
    let solved = build.room.land(
        &held,
        kind,
        footing.as_deref(),
        world,
        aim.as_ref(),
        latch.as_ref(),
        hit.as_ref(),
        exclude.as_deref(),
        body,
    );
    if let Hand::Placing(held) = &mut build.hand {
        held.cursor = Some(aimed);
        match solved {
            Some((landed, latch)) => {
                held.landed = Some(landed);
                held.latched = latch;
            }
            None => {
                held.landed = None;
                held.latched = None;
            }
        }
    }
}

/// The landing re-solves from the remembered cursor, so the ghost grows in
/// place instead of waiting for the pointer to move.
pub(crate) fn set_held_param(s: &mut Luma, key: &str, value: f64) {
    let Some(build) = build_mut(s) else {
        return;
    };
    let Hand::Placing(held) = &mut build.hand else {
        return;
    };
    let Holding::Piece { params, .. } = &mut held.what else {
        return;
    };
    params.insert(key.to_string(), value);
    // A changed parameter moves the sockets, so last frame's latch may
    // describe a joint the piece no longer reaches.
    held.latched = None;
    if let Some(aimed) = held.cursor.clone() {
        aim(s, aimed);
    }
}

pub(crate) fn aim_from_pointer(s: &mut Luma, at: Vec2, _tx: &mut Tx) {
    if build_state(s).is_some_and(|build| matches!(build.hand, Hand::Drawing(_))) {
        super::audience::aim(s, at);
        return;
    }
    let Some((world, hit)) = crate::area(s)
        .visualizer
        .as_ref()
        .and_then(|state| state.stage_cursor(at))
    else {
        return;
    };
    aim(s, hand::Aimed { at, world, hit });
}

/// The viewport's release handler calls this for a *click* — a left drag is
/// the camera's, which is what makes an orbit available with a ghost in the
/// air.
pub(crate) fn click_room(s: &mut Luma, at: Vec2, tx: &mut Tx) {
    if !build_state(s).is_some_and(|build| build.hand.aims_with_pointer()) {
        return;
    }
    if build_state(s).is_some_and(|build| matches!(build.hand, Hand::Drawing(_))) {
        super::audience::click(s, at, tx);
        return;
    }
    aim_from_pointer(s, at, tx);
    drop_held(s, at, tx);
}

/// `at` is where the release landed in window pixels, which only a fixture
/// needs: it is the point the configure popover anchors to.
pub(crate) fn drop_held(s: &mut Luma, at: Vec2, tx: &mut Tx) {
    let Some(build) = build_mut(s) else {
        return;
    };
    if build.committing {
        return;
    }
    let venue = build.venue_id.clone();
    let root = build.room.root().to_string();
    let Some(held) = build.hand.held() else {
        return;
    };
    let Some(landed) = held.landed.clone() else {
        return;
    };
    if landed.refused.is_some() {
        return;
    }
    let what = held.what.clone();
    // A light being moved goes where the ghost stands, on whatever face that
    // is: the same seat a new one would be refused or accepted at.
    if let Holding::Fixture {
        moving: Some(node), ..
    } = &what
    {
        let (host, at) = match &landed.how {
            Landing::Free { surface, seat, .. } => (surface.clone(), (seat.u, seat.v)),
            Landing::Socket {
                parent,
                their_socket,
                ..
            } => (Some((parent.clone(), their_socket.clone())), (0.0, 0.0)),
        };
        build.hand = Hand::Idle;
        let pending = s.library.move_light(
            &venue,
            node,
            host.as_ref().map(|(n, s)| (n.as_str(), s.as_str())),
            luma_lib::models::distribute::DistributeLayout::At {
                metres: at.0,
                across: at.1,
            },
        );
        super::edit::verb(s, pending);
        return;
    }
    // A fixture on the venue's own floor is one light at the point under the
    // pointer, which is what the ghost showed. Anywhere else it is a *row*,
    // and a row needs a face to lie along: whatever the ghost is standing on.
    // A truss's underside and a deck top are areas, and a face a person can
    // point at is a face they can distribute along. Landing on something that
    // is not a feature — a bolt circle, a clamp — leaves the ghost in the
    // hand, because "one of them there" is not what a row means.
    if let (
        Holding::Fixture { path, mode, .. },
        Landing::Free {
            surface: None,
            seat,
            ..
        },
    ) = (&what, &landed.how)
    {
        // No mode until the definition lands; the ghost stays in the hand.
        let Some(mode) = mode.clone() else {
            return;
        };
        let pending = s.library.distribute(
            &venue,
            None,
            path,
            &mode,
            1,
            luma_lib::models::distribute::DistributeLayout::Point {
                u: seat.u,
                v: seat.v,
                trim: 0.0,
            },
            None,
        );
        super::row::place_row(s, pending, Hand::Placing(Held::again(&what)));
        return;
    }
    if matches!(what, Holding::Fixture { .. }) {
        let (node, socket) = match &landed.how {
            Landing::Free { surface, .. } => surface
                .clone()
                .unwrap_or((root, luma_scene::venue::FLOOR_SOCKET.to_string())),
            Landing::Socket {
                parent,
                their_socket,
                ..
            } => (parent.clone(), their_socket.clone()),
        };
        if build
            .room
            .socket(&node, &socket)
            .is_some_and(hand::is_feature)
        {
            super::row::configure(s, what, node, socket, at);
        }
        return;
    }
    // Place mode is sticky, and only for a catalog piece: that is a stamp,
    // and an operator rigging a row of them should not have to walk back to
    // the dialog between each. A duplicate is one specific thing — once
    // placed there is no second one to hold.
    build.hand = match &what {
        Holding::Piece { .. } => Hand::Placing(Held::again(&what)),
        Holding::Duplicate { .. } | Holding::Fixture { .. } => Hand::Idle,
    };
    let pending: Verb = match (&what, &landed.how) {
        // Handled above: a fixture is created by `distribute`.
        (Holding::Fixture { .. }, _) => return,
        (
            Holding::Piece {
                catalog_ref,
                kind,
                display_name,
                params,
                ..
            },
            Landing::Socket {
                parent,
                my_socket,
                their_socket,
                yaw,
            },
        ) => Box::pin(s.library.attach(
            &venue,
            kind.as_str(),
            Some(catalog_ref),
            Some(display_name),
            parent,
            my_socket,
            their_socket,
            *yaw,
            params.clone(),
        )),
        (
            Holding::Piece {
                catalog_ref,
                kind,
                display_name,
                params,
                ..
            },
            Landing::Free {
                surface,
                my_socket,
                seat,
            },
        ) => Box::pin(s.library.place_free(
            &venue,
            kind.as_str(),
            Some(catalog_ref),
            Some(display_name),
            surface.as_ref().map(|(n, s)| (n.as_str(), s.as_str())),
            my_socket,
            *seat,
            params.clone(),
        )),
        (Holding::Duplicate { root, flip, .. }, how) => {
            duplicate_commit(s, &venue, root, *flip, how);
            return;
        }
    };
    let _ = tx;
    super::edit::verb(s, pending);
}

pub(crate) fn extend_from(s: &mut Luma, node: String, socket: String) {
    let Some(build) = build_mut(s) else {
        return;
    };
    // The measurement is the verb's, not a ray of the page's own: `extend`
    // refuses against exactly this number, and a second cast here could offer
    // a length the command would then reject. Asked once, on the click — the
    // answer is a property of the room, and re-casting it while a length is
    // being typed would move the number under the operator.
    let venue = build.venue_id.clone();
    build.hand = Hand::Extending(Box::new(Extending {
        from_node: node.clone(),
        from_socket: socket.clone(),
        reach: None,
        length_m: hand::STUB_LENGTH_M,
    }));
    let measuring = s.library.extend_reach(&venue, &node, &socket);
    s.spawn(measuring, move |s, reach, _| {
        let reach = reach.ok().flatten();
        if let Some(Hand::Extending(run)) = build_mut(s).map(|b| &mut b.hand) {
            // Only if the same run is still in hand: the operator may have
            // escaped or clicked elsewhere while this was in flight, and a
            // measurement for a socket nobody is pointing at is worse than
            // none.
            if run.from_node == node && run.from_socket == socket {
                run.length_m = reach.as_ref().map_or(hand::STUB_LENGTH_M, |r| r.gap_m);
                run.reach = reach;
            }
        }
    });
}

pub(crate) fn set_length(s: &mut Luma, metres: f64) {
    if let Some(Hand::Extending(run)) = build_mut(s).map(|build| &mut build.hand) {
        run.length_m = hand::quantize(metres);
    }
}

/// One verb: `extend` re-measures the gap, refuses a length past it, and
/// writes the far-end check itself when the run bridges — so the page does
/// not compose an attach and a constrain of its own, and the Python facade
/// and this button cannot disagree about what an extend is.
pub(crate) fn commit_run(s: &mut Luma) {
    let Some(build) = build_mut(s) else {
        return;
    };
    let Some(run) = build.hand.extending() else {
        return;
    };
    if build.run_refused().is_some() {
        return;
    }
    let venue = build.venue_id.clone();
    let parent = run.from_node.clone();
    let socket = run.from_socket.clone();
    let length = run.length_m;
    build.hand = Hand::Idle;
    let pending = s.library.extend(&venue, &parent, &socket, Some(length));
    super::edit::verb(s, pending);
}

pub(crate) fn move_light(s: &mut Luma, tx: &mut Tx) {
    let Some(build) = build_state(s) else {
        return;
    };
    let Some((node, path)) = build.selected.as_ref().and_then(|id| {
        let node = build.graph.node(id)?;
        (node.kind == luma_scene::venue::NodeKind::Fixture)
            .then(|| Some((id.clone(), node.catalog_ref.clone()?)))?
    }) else {
        return;
    };
    let label = build.label_of(&node);
    super::chooser::take(
        s,
        Holding::Fixture {
            path,
            label,
            mode: None,
            width_m: luma_lib::services::distribute::DEFAULT_FIXTURE_WIDTH_M,
            dims: None,
            moving: Some(node),
        },
        tx,
    );
}

pub(crate) fn duplicate(s: &mut Luma) {
    let Some(build) = build_mut(s) else {
        return;
    };
    let Some(root) = build.selected.clone().filter(|id| build.can_duplicate(id)) else {
        return;
    };
    let display_name = build.label_of(&root);
    build.hand = Hand::Placing(Held::new(Holding::Duplicate {
        root,
        display_name,
        flip: false,
    }));
}

pub(crate) fn flip(s: &mut Luma) {
    if let Some(Hand::Placing(held)) = build_mut(s).map(|build| &mut build.hand)
        && let Holding::Duplicate { flip, .. } = &mut held.what
    {
        *flip = !*flip;
    }
}

/// One verb: `duplicate` walks the same plan the ghost previewed and writes
/// every copy in one call, so the page owns no loop of its own to drift from
/// the one the Python facade calls.
fn duplicate_commit(s: &mut Luma, venue: &str, root: &str, flip: bool, how: &Landing) {
    // A duplicate is placed on a socket: every compatible open socket lights
    // up precisely so the copy lands on a joint, and a copy seated free would
    // be a second, different gesture.
    let Landing::Socket {
        parent,
        their_socket,
        ..
    } = how
    else {
        return;
    };
    let pending = s.library.duplicate(venue, root, parent, their_socket, flip);
    super::edit::verb(s, pending);
}
