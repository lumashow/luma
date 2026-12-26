use glam::Vec2;
use luma_core::Luma;
use luma_render::scene_desc::SocketMarkState;
use luma_scene::coords;
use luma_ui::float;
use luma_ui::icons::IconName;
use luma_ui::ladder;
use luma_ui::node::{AgentNode as _, NodeFlags, Role};
use rune::{El, PointerEvent, PointerPress, Shadow, Tx, el, row, text};

use super::build::{Build, Freedom};
use super::hand::{self, Hand, Holding};

/// Measured from the *picture*, not from the tab: the venue's own header row
/// sits above the room, and chrome that floated over it would cover the one
/// line naming what is being built.
const INSET: f32 = 12.0;

const ROTATE_PAIR_HALF: f32 = 28.0;
/// How far below the joint the rotate pair hangs, in pixels — clear of the
/// bead drawn on the same socket.
const ROTATE_PAIR_GAP: f32 = 14.0;

pub(crate) struct Mark {
    pub(crate) at: Vec2,
    pub(crate) label: String,
    pub(crate) refused: bool,
}

/// In pane pixels.
///
/// The element-layer twin of the ghosts `install` pushes at the renderer —
/// same poses, same count, from the same state — because a preview drawn only
/// in pixels has no evidence under a headless run, and the spec asks that a
/// value change move these *before* Apply.
pub(crate) fn marks(build: &Build, camera: &luma_scene::Camera, size: (f32, f32)) -> Vec<Mark> {
    let mut out = Vec::new();
    if let Some(held) = build.hand.held()
        && let Some(landed) = held.landed.as_ref().filter(|l| l.refused.is_none())
    {
        for body in build.ghost_bodies(&held.what, landed) {
            if let Some(at) = project(camera, size, body.world.w_axis.truncate()) {
                out.push(Mark {
                    at,
                    label: format!("Ghost {}", held.what.label()),
                    refused: false,
                });
            }
        }
    }
    if let Some(row) = build.hand.configuring()
        && let Ok(stations) = &row.preview
    {
        for (index, station) in stations.iter().enumerate() {
            if let Some(at) = project(camera, size, station.w_axis.truncate()) {
                out.push(Mark {
                    at,
                    label: format!("Station {} {}", index + 1, row.what.label()),
                    refused: false,
                });
            }
        }
    }
    out
}

/// `Some` for the whole of [`Hand::Extending`], because a run with nothing in
/// front of it is still a run being built: it gets its length box and its
/// commit, and what a ray hitting nothing takes away is only the
/// *measurement*. The design's fourth extend case — "ray hits nothing → ghost
/// at [`hand::STUB_LENGTH_M`], type a length" — is unreachable if the card is
/// gated on there being a gap to report.
fn run_card(build: &Build, camera: &luma_scene::Camera, size: (f32, f32)) -> Option<RunCard> {
    let run = build.hand.extending()?;
    let from = build.room.socket_world(&run.from_node, &run.from_socket)?;
    build.room.socket(&run.from_node, &run.from_socket)?;
    // The socket the run comes *out* of, not the middle of the line.
    //
    // A dimension belongs at the middle, and that is where this sat until the
    // controls joined it: the midpoint is a function of the length, so
    // dragging the length box slid the box out from under the pointer that
    // was dragging it. The socket does not move while a run grows, which is
    // the whole requirement for anchoring a control to it.
    let at = project(camera, size, from)?;
    Some(RunCard {
        at,
        measured: run.measurement().zip(
            run.reach
                .as_ref()
                .map(|reach| hand::feet_and_inches(reach.gap_m)),
        ),
    })
}

struct RunCard {
    at: Vec2,
    /// The gap, in metres and in feet, when the ray found one to report.
    measured: Option<(String, String)>,
}

/// The projection [`beads`] does, shared so a station and a socket cannot
/// disagree about where the same metre is.
pub(super) fn project(
    camera: &luma_scene::Camera,
    size: (f32, f32),
    at: glam::DVec3,
) -> Option<Vec2> {
    let (width, height) = size;
    if width <= 1.0 || height <= 1.0 {
        return None;
    }
    let world = coords::world_from_three(at.as_vec3());
    let forward = (camera.target - camera.position()).normalize_or_zero();
    if (world - camera.position()).dot(forward) <= 0.0 {
        return None;
    }
    let ndc = camera.project(world, width / height);
    if ndc.x.abs() > 1.2 || ndc.y.abs() > 1.2 {
        return None;
    }
    Some(Vec2::new(
        (ndc.x * 0.5 + 0.5) * width,
        (1.0 - (ndc.y * 0.5 + 0.5)) * height,
    ))
}

/// The widest a run may be scrubbed to, in metres. A bound rather than a
/// limit: a scrub maps a box to a range, so the range is the control's scale,
/// and a truss longer than this is asked for by number rather than swept to.
pub(super) const MAX_RUN_M: f64 = 12.0;

pub(super) const RUN_SCRUB_W: f32 = 84.0;

/// How wide the run's whole control strip is: the measurement with its
/// imperial small print, the length box and the commit, inside the card's own
/// padding.
///
/// Fixed rather than fitted, because the strip has to be *placed* before it
/// could be measured — see the clamp in [`build_layer`] — and a card that had
/// to be laid out before it could be kept reachable is a card that cannot be.
const RUN_CARD_W: f32 = 360.0;

const MARK_HALF: f32 = 9.0;
const STATION_DOT: f32 = 6.0;

/// A socket nobody is aiming at: small enough to read as a mark on the room
/// rather than as a control laid over it.
const BEAD_QUIET: f32 = 5.0;

const BEAD_LIVE: f32 = 7.0;

/// The one projection the builder has: the marks are drawn through it and the
/// snap chooses through it, so a pointer and a mark cannot disagree about
/// where a joint is. `None` for a socket behind the eye, which is a socket no
/// gesture can mean.
pub(crate) fn project_socket(
    camera: &luma_scene::Camera,
    size: (f32, f32),
    at: glam::DVec3,
) -> Option<(Vec2, f64)> {
    let (width, height) = size;
    if width <= 1.0 || height <= 1.0 {
        return None;
    }
    let world = coords::world_from_three(at.as_vec3());
    let forward = (camera.target - camera.position()).normalize_or_zero();
    let depth = (world - camera.position()).dot(forward);
    if depth <= 0.0 {
        return None;
    }
    let ndc = camera.project(world, width / height);
    Some((
        Vec2::new(
            (ndc.x * 0.5 + 0.5) * width,
            (1.0 - (ndc.y * 0.5 + 0.5)) * height,
        ),
        f64::from(depth),
    ))
}

pub(crate) struct Bead {
    pub(crate) node: String,
    pub(crate) socket: String,
    pub(crate) label: String,
    pub(crate) at: Vec2,
    pub(crate) state: SocketMarkState,
}

/// **Not a second pick system.** Nothing here nudges a mark off its socket and
/// nothing here aims by name: the pixel a mark sits on is the socket's own
/// projection, and the snap chooses through the very same [`project_socket`]
/// — so pointing at a mark and pointing at the pixel under it are the same
/// gesture, and a script that finds a socket by name reaches it by pointing
/// like a hand does.
///
/// While a piece is in the air these are *positions only* — see
/// [`build_layer`] for why nothing is painted on them.
pub(crate) fn beads(build: &Build, camera: &luma_scene::Camera, size: (f32, f32)) -> Vec<Bead> {
    let held = build.held_sockets();
    let held_kind = build
        .hand
        .held()
        .map_or(luma_scene::venue::NodeKind::Fixture, |held| {
            held.what.kind()
        });
    let latched = build
        .hand
        .held()
        .and_then(|held| held.latched.as_ref())
        .cloned();
    let mut out = Vec::new();
    for (node, socket) in build.room.open_sockets() {
        if !build.socket_shown(node) || !hand::can_host(socket) {
            continue;
        }
        let Some(world) = build.room.socket_world(node, &socket.name) else {
            continue;
        };
        let Some((at, _)) = project_socket(camera, size, world) else {
            continue;
        };
        // A tenth of a pane clear of it: a mark whose socket is off screen is
        // a claim about a joint nobody can point at.
        let margin = (size.0 * 0.1, size.1 * 0.1);
        if at.x < -margin.0
            || at.y < -margin.1
            || at.x > size.0 + margin.0
            || at.y > size.1 + margin.1
        {
            continue;
        }
        let state = if latched
            .as_ref()
            .is_some_and(|m| m.host_id.as_deref() == Some(node) && m.host_socket == socket.name)
        {
            SocketMarkState::Latched
        } else if !held.is_empty() && hand::compatible(socket, &held, held_kind) {
            SocketMarkState::Compatible
        } else {
            SocketMarkState::Open
        };
        out.push(Bead {
            node: node.to_string(),
            socket: socket.name.clone(),
            label: format!("Socket {} {}", build.label_of(node), socket.name),
            at,
            state,
        });
    }
    out
}

/// Rune hands a press on an element with no press handler to whatever is
/// under it, here the viewport, which would select or deselect in the room.
fn occlude(card: El) -> El {
    card.on_press(|_: &mut Luma| {})
}

fn window_point(p: &PointerEvent) -> Vec2 {
    Vec2::new(p.window_x, p.window_y)
}

/// It mounts whether or not the renderer is running, because the claims it
/// carries — which sockets are open, which one the ghost is stuck to — are
/// facts about the room and not about the picture, and a builder whose only
/// evidence was pixels would have none at all with no picture drawn.
pub(crate) fn build_layer(
    s: &Luma,
    build: &Build,
    camera: &luma_scene::Camera,
    origin: Vec2,
    size: (f32, f32),
    wired: bool,
) -> El {
    let mut layer = el()
        .key("stage/build-layer")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    // A held piece still *claims* the room — this card is the element tree's
    // evidence for what the hand is doing — but with a live viewport it does
    // not take the pointer: the viewport's own handlers route a click to a
    // placement and a drag to the camera, which is what makes an orbit
    // available with a ghost in the air. With no viewport (`!wired`, the
    // headless state) there is no handler, so the card carries the handlers
    // itself and does not occlude — there is no camera gesture to protect.
    if build.hand.owns_pointer() {
        let mut surface =
            el().key("stage-drop-surface")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
        if !wired && build.hand.aims_with_pointer() {
            surface = surface
                .on_pointer_move_local(|s: &mut Luma, p: PointerEvent, tx: &mut Tx| {
                    super::placing::aim_from_pointer(s, window_point(&p), tx);
                })
                .on_press_tx(|s: &mut Luma, tx: &mut Tx| {
                    if let Some(p) = tx.press_point() {
                        super::placing::click_room(s, window_point(&p), tx);
                    }
                });
        }
        layer = layer.child(surface.agent_node(Role::Card, "Stage drop surface"));
    } else if !wired && matches!(build.hand, Hand::Idle) {
        // The headless twin of the viewport's click-to-select: with no canvas
        // there is no handler, so the room at rest is a surface a press can
        // pick a piece off (`Room::pick`). Behind the beads, like the canvas.
        layer = layer.child(
            el().key("stage-room-surface")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .on_press_tx(|s: &mut Luma, tx: &mut Tx| {
                    if let Some(p) = tx.press_point() {
                        super::page::pick_at(s, window_point(&p), tx);
                    }
                })
                .agent_node(Role::Card, "Stage room"),
        );
    }
    // Lines on the floor are for working on the crowd. Any other time they
    // lie over the room and take nothing.
    if crate::area(s)
        .visualizer
        .as_ref()
        .is_some_and(crate::visualizer::Visualizer::crowd_open)
    {
        layer = layer.children(super::audience::layer(build, camera, origin, size));
    }
    // Socket marks first, then everything that sits over them: a control
    // drawn before a mark is a control the mark swallows — which is exactly
    // what the run's length box did from under one.
    //
    // **While a piece is in the air, nothing is painted on them.** A field of
    // dots over every socket in the room was not an affordance but a second,
    // worse pick system: each dot *hovered* the ghost onto its own joint by
    // name, so the ghost latched a corner the operator was not pointing at and
    // the hysteresis then welded it there. The ghost is already the answer to
    // "where will this go", and the one mark left in the air is the joint it
    // is stuck to, drawn in the picture at its own depth (`SocketMark`). What
    // survives here is the socket's *position* — the claim the element tree
    // carries, the anchor a mark at rest hangs on, and a press that means
    // nothing more than a press on the room at that pixel.
    let placing = matches!(build.hand, Hand::Placing(_));
    for bead in beads(build, camera, size) {
        let (node, socket) = (bead.node.clone(), bead.socket.clone());
        let mut mark = row()
            .key(format!("bead:{node}:{socket}"))
            .absolute(
                bead.at.x - hand::SOCKET_MARK_PICK_PX,
                bead.at.y - hand::SOCKET_MARK_PICK_PX,
            )
            .size(
                hand::SOCKET_MARK_PICK_PX * 2.0,
                hand::SOCKET_MARK_PICK_PX * 2.0,
            )
            .center()
            // The joint's own menu, which is where a run is begun.
            .on_secondary_press(move |s: &mut Luma, p: PointerPress, _tx: &mut Tx| {
                if let Some(build) = super::page::build_mut(s) {
                    build.select(Some(node.clone()));
                }
                super::page::open_menu(s, Vec2::new(p.x, p.y), node.clone(), Some(socket.clone()));
            });
        // A press on a mark is a press on the room at that pixel and nothing
        // more: it aims where the pointer is, exactly as a press on bare
        // floor does, and the screen-space search is what turns that pixel
        // into this joint. With a held piece over a live viewport the press
        // is the viewport's, so a drag that starts here still orbits.
        if !(placing && wired) {
            mark = mark.on_press_tx(|s: &mut Luma, tx: &mut Tx| {
                if let Some(p) = tx.press_point() {
                    super::placing::click_room(s, window_point(&p), tx);
                }
            });
        }
        // Rune gives a move only to the topmost target, so the drop surface and
        // the viewport under an unpainted mark would miss it; the mark aims on
        // their behalf.
        if build.hand.aims_with_pointer() {
            mark = mark.on_pointer_move_local(|s: &mut Luma, p: PointerEvent, tx: &mut Tx| {
                super::placing::aim_from_pointer(s, window_point(&p), tx);
            });
        }
        if !placing {
            // Quiet unless it is a candidate. An open socket is a fact about
            // the room; a compatible one is an answer to what is in the hand.
            let (dot, colour, ring) = match bead.state {
                SocketMarkState::Open => (BEAD_QUIET, ladder::foreground_alpha(0.34), 0.0),
                SocketMarkState::Compatible => (BEAD_LIVE, ladder::accent(), 0.0),
                SocketMarkState::Latched => (BEAD_LIVE, ladder::foreground(), 3.0),
            };
            // No border: a hairline around a 5px dot over a dark room is most
            // of the dot. A halo instead — light *around* the mark rather than
            // a line closing it in.
            let mut dot_el = luma_ui::instant_paint(el())
                .size(dot, dot)
                .radius(dot / 2.0)
                .fill(colour);
            if ring > 0.0 {
                dot_el = dot_el.box_shadow(Shadow {
                    color: ladder::foreground_alpha(0.35),
                    blur: ring,
                    spread: ring * 0.5,
                    ..Shadow::default()
                });
            }
            mark = mark.child(dot_el);
        }
        layer = layer.child(mark.agent_node(Role::Button, bead.label));
    }
    if matches!(build.hand, Hand::Idle)
        && let Some(selected) = build.selected_view()
        // The joint's turn, at the joint. A rolled piece rotates about the
        // socket it is mated by, so the two step buttons sit on that socket —
        // a control drawn anywhere else claims a pivot the solver does not
        // use. The step is the joint's own: a quarter at a bolt circle, five
        // degrees at a rail post.
        && selected.freedom == Freedom::Roll
        && let Some(at) = selected
            .joint
            .and_then(|joint| project(camera, size, joint))
    {
        let mut pair = occlude(row())
            .key("stage-rotate-pair")
            .absolute(
                (at.x - ROTATE_PAIR_HALF).clamp(INSET, size.0 - INSET),
                (at.y + ROTATE_PAIR_GAP).clamp(INSET, size.1 - INSET),
            )
            .gap(6.0);
        for (icon, direction) in [(IconName::RotateLeft, 1.0), (IconName::RotateRight, -1.0)] {
            let node = selected.node.clone();
            let turned = selected.turn + direction * selected.roll_step;
            pair = pair.child(
                float::key_cap_pressable(float::key_cap())
                    .key(format!("stage-rotate-{direction}"))
                    .child(icon.el(14.0).color(ladder::foreground()))
                    .on_press_tx(move |s: &mut Luma, tx: &mut Tx| {
                        super::edit::set_param(s, &node, "yaw", turned.to_radians(), tx);
                    })
                    .agent_node(
                        Role::Button,
                        format!("Rotate {}", if direction > 0.0 { "ccw" } else { "cw" }),
                    ),
            );
        }
        layer = layer.child(pair);
    }
    // What the hand is doing, where the hand is doing it. These are the
    // builder's evidence — for an eye because they are drawn over the room,
    // and for a driver because they are nodes. Neither reads a caption.
    for mark in marks(build, camera, size) {
        layer = layer.child(
            row()
                .absolute(mark.at.x - MARK_HALF, mark.at.y - MARK_HALF)
                .size(MARK_HALF * 2.0, MARK_HALF * 2.0)
                .center()
                .child(
                    luma_ui::instant_paint(el())
                        .size(STATION_DOT, STATION_DOT)
                        .radius(STATION_DOT / 2.0)
                        .fill(if mark.refused {
                            ladder::danger()
                        } else {
                            ladder::accent()
                        }),
                )
                .agent_node(Role::Text, mark.label),
        );
    }
    // The run's own controls, on the line the renderer draws. A length is a
    // property of *this* measurement, so the number and the press that commits
    // it ride the thing they are about rather than a bar somewhere else — which
    // is the same argument the configure popover makes about a face.
    if let Some(RunCard { at, measured }) = run_card(build, camera, size) {
        // Clear of the inspector, which is painted over this layer: a run out
        // of a socket on the house-right side of the room put its commit
        // *under* the sheet, where the pointer could not reach it and nothing
        // in the tree said so. Anchored to the socket until that would hide
        // it, and pushed left exactly as far as it must be.
        let reachable = size.0 - INSET;
        let left = at.x.min(reachable - RUN_CARD_W).max(INSET);
        let refused = build.run_refused().is_some();
        let length = build.hand.extending().map_or(0.0, |run| run.length_m);
        let mut strip = row().w(RUN_CARD_W).items_center().gap(6.0).padding(4.0);
        // The measurement, when the ray found one to make. Nothing stands in
        // for it when it did not: a readout echoing the length back as a
        // "gap" would invent a measurement out of the number being typed.
        if let Some((metres, feet)) = measured {
            strip = strip.child(
                row()
                    .pl(6.0)
                    .items_end()
                    .gap(5.0)
                    .child(
                        text(metres.clone())
                            .font(luma_ui::fonts::mono(11.0, luma_ui::fonts::REGULAR))
                            .color(ladder::foreground()),
                    )
                    .child(
                        text(feet.clone())
                            .font(luma_ui::fonts::sans(9.5, luma_ui::fonts::REGULAR))
                            .color(ladder::foreground_alpha(0.45)),
                    )
                    .agent_node(Role::Text, format!("{metres} · {feet}")),
            );
        }
        let mut place = float::btn_primary("Place run").key("stage-place-run");
        if refused {
            place = place.opacity(float::INERT_OPACITY);
        }
        strip = strip
            .child(float::scrub(
                "stage-length",
                length,
                hand::LENGTH_STEP_M,
                MAX_RUN_M,
                hand::LENGTH_STEP_M,
                RUN_SCRUB_W,
                |s: &mut Luma, metres: f64, _tx: &mut Tx| super::placing::set_length(s, metres),
            ))
            .child(place.on_press(super::placing::commit_run).agent_node_with(
                Role::Button,
                "Place run",
                NodeFlags::disabled(refused),
            ));
        layer = layer.child(
            occlude(el().key("stage-run-card").absolute(left, at.y))
                .child(float::frosted_card(strip)),
        );
    }
    // A held truss's one parameter, editable in the hand: the ghost is the
    // preview and this is its dial. Top-centre, clear of the add button and
    // the room the ghost is over.
    if let Some(hand::Held {
        what: Holding::Piece {
            catalog_ref,
            params,
            ..
        },
        ..
    }) = build.hand.held()
    {
        let truss = matches!(
            luma_scene::catalog::piece(catalog_ref).map(|piece| piece.geometry),
            Some(luma_scene::catalog::Geometry::Procedural(
                luma_scene::catalog::Family::Truss
            ))
        );
        if truss {
            let span = params
                .get("span")
                .copied()
                .unwrap_or(f64::from(luma_scene::catalog::DEFAULT_TRUSS_SPAN_M));
            layer = layer.child(
                row()
                    .key("stage-held-span-bar")
                    .pin(Some(0.0), Some(INSET), Some(0.0), None)
                    .justify_center()
                    .child(float::frosted_card(
                        occlude(row())
                            .items_center()
                            .gap(6.0)
                            .padding(4.0)
                            .child(float::label("Length (m)"))
                            .child(float::scrub(
                                "stage-held-span",
                                span,
                                hand::LENGTH_STEP_M,
                                MAX_RUN_M,
                                hand::LENGTH_STEP_M,
                                RUN_SCRUB_W,
                                |s: &mut Luma, value: f64, _tx: &mut Tx| {
                                    super::placing::set_held_param(s, "span", value);
                                },
                            ))
                            .agent_node(Role::Card, "Held length"),
                    )),
            );
        }
    }
    layer
}
