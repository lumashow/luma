use glam::{DQuat, EulerRot};
use luma_core::Luma;
use luma_scene::asset::{Dimension, MODEL_SIZE_M};
use luma_scene::audience::{self, Area, DENSITY_PARAM, PHONES_PARAM};
use luma_scene::coords;
use luma_scene::venue::{Attachment, LocalTransform, MAX_OFFSET_M, NodeKind};
use luma_ui::float;
use luma_ui::ladder;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::scrub_number::ScrubNumber;
use rune::{El, Tx, col, row, text};

use super::build::{Build, Freedom};
use super::hand::{self, Hand};
use super::layer::MAX_RUN_M;
use super::page::{build_mut, page, page_mut};
use super::row::{DEFAULT_PITCH_M, MAX_COUNT};

const SELECTED_CARD_CONTROL_W: f32 = 174.0;

/// A rig's trim, not a building's.
const MAX_TRIM_M: f64 = 8.0;

/// The card's lines come and go with the selection, so each carries a key
/// and its neighbours keep theirs.
fn note(key: &'static str, words: String) -> El {
    text(words.clone())
        .font(luma_ui::fonts::sans(11.0, luma_ui::fonts::REGULAR))
        .color(ladder::foreground_alpha(0.5))
        .agent_node(Role::Text, words)
        .key(key)
}

fn field(label: &'static str, control: El) -> El {
    float::inline_field_row(label, control).key(label)
}

pub(crate) fn selection_controls(s: &Luma, build: &Build) -> Option<(&'static str, El)> {
    if !matches!(build.hand, Hand::Idle) {
        return None;
    }
    let selected = build.selected_view()?;
    let mut card = col().w_full().gap(6.0);
    card = card.child(
        text(selected.label.clone())
            .font(luma_ui::fonts::sans(12.0, luma_ui::fonts::REGULAR))
            .color(ladder::foreground())
            .truncate()
            .agent_node(Role::Text, selected.label.clone())
            .key("label"),
    );
    let is_light = build
        .graph
        .node(&selected.node)
        .is_some_and(|node| node.kind == NodeKind::Fixture);
    let mut actions = row().items_center().gap(8.0).mt(6.0);
    if is_light {
        actions = actions.child(
            float::btn("Move", "selection-move")
                .on_press_tx(super::placing::move_light)
                .agent_node(Role::Button, "Move light"),
        );
    }
    if build.can_duplicate(&selected.node) {
        actions = actions.child(
            float::btn("Duplicate", "selection-duplicate")
                .on_press(super::placing::duplicate)
                .agent_node(Role::Button, "Duplicate element"),
        );
    }
    actions = actions.child(
        float::btn("Remove", "selection-remove")
            .on_press(super::edit::delete)
            .agent_node(Role::Button, "Remove element"),
    );
    // A fixture clicked out of a row selected the row, and the row is what
    // this card edits: count and layout re-run the same `distribute` the
    // configure popover committed, live.
    if build.distribution.len() > 1 && build.distribution.contains(&selected.node) {
        let n = build.distribution.len();
        card = card.child(
            text(format!("Row of {n}"))
                .font(luma_ui::fonts::sans(11.0, luma_ui::fonts::REGULAR))
                .color(ladder::foreground_alpha(0.45))
                .agent_node(Role::Text, format!("Row of {n}"))
                .key("row-of"),
        );
        let member = selected.node.clone();
        card = card.child(field(
            "Count",
            float::scrub(
                "stage-row-count",
                n as f64,
                1.0,
                MAX_COUNT,
                1.0,
                SELECTED_CARD_CONTROL_W,
                move |s: &mut Luma, value: f64, _tx: &mut Tx| {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let count = value.round().max(1.0) as usize;
                    if count != n {
                        super::edit::redistribute(s, member.clone(), count);
                    }
                },
            ),
        ));
        let even_now = matches!(
            build.distribution_layout,
            luma_scene::distribute::Layout::Even
        );
        let mut track = float::segmented().w(SELECTED_CARD_CONTROL_W);
        for (name, even) in [("Even", true), ("Spacing", false)] {
            let member = selected.node.clone();
            track = track.child(
                float::segment(name, even_now == even, format!("row-layout-{name}"))
                    .on_press(move |s: &mut Luma| {
                        if let Some(build) = build_mut(s) {
                            build.distribution_layout = if even {
                                luma_scene::distribute::Layout::Even
                            } else {
                                luma_scene::distribute::Layout::Spacing(DEFAULT_PITCH_M)
                            };
                        }
                        super::edit::redistribute(s, member.clone(), n);
                    })
                    .agent_node(Role::Toggle, format!("Row {name}")),
            );
        }
        card = card.child(field("Layout", track));
    }
    if let Some(area) = build.graph.node(&selected.node).and_then(Area::of) {
        card = area_fields(s, build, &selected.node, &area, card);
    }
    let title = if let Some(edge) = build.graph.edge(&selected.node)
        && let Attachment::Free { at: pose, .. } = &edge.attachment
    {
        card = card.child(placement_fields(s, build, &selected.node, *pose));
        "Transform"
    } else {
        "Placement"
    };
    let height = build
        .graph
        .edge(&selected.node)
        .and_then(|edge| edge.mate())
        .and_then(|mate| build.room.socket_world(&selected.node, &mate.my_socket))
        .map(|pose| pose.y);
    if let Some(height) = height {
        let liftable = build.graph.edge(&selected.node).is_some_and(|edge| {
            build.host_socket(edge).is_some_and(|host| {
                host.socket_type.kind() == luma_scene::sockets::SocketKind::Surface
                    && build
                        .room
                        .pose(&edge.parent)
                        .is_some_and(|pose| pose.transform_vector3(host.normal).y.abs() > 0.001)
            })
        });
        let base = height - selected.trim;
        let (surface_name, support) = build
            .surface_below(&selected.node)
            .map(|(id, height)| {
                let label = if id == build.room.root() {
                    "floor".to_string()
                } else {
                    build.label_of(&id)
                };
                (label, height.max(base))
            })
            .unwrap_or_else(|| ("surface".to_string(), base));
        if liftable {
            card = card.child(field(
                "Height",
                ScrubNumber::new(
                    format!("stage-height-{}", selected.node),
                    height,
                    support..=(base + MAX_TRIM_M).max(support),
                    0.01,
                    SELECTED_CARD_CONTROL_W,
                    "m",
                    move |s: &mut Luma, height: f64, _tx: &mut Tx| {
                        super::edit::set_trim(s, (height - base).max(0.0));
                    },
                )
                .on_preview(move |s: &mut Luma, height: f64, _tx: &mut Tx| {
                    super::edit::preview_trim(s, (height - base).max(0.0));
                })
                .build(&page(s).scrubs, |s: &mut Luma| &mut page_mut(s).scrubs),
            ));
            card = card.child(note(
                "height-note",
                if (height - support).abs() < 0.005 {
                    format!("Above floor · seated on {surface_name}")
                } else {
                    format!(
                        "Above floor · {:.2} m above {surface_name}",
                        height - support
                    )
                },
            ));
        } else {
            card = card.child(field(
                "Height",
                text(format!("{height:.2} m"))
                    .font(luma_ui::fonts::sans(12.0, luma_ui::fonts::REGULAR))
                    .color(ladder::foreground()),
            ));
            card = card.child(note(
                "height-note",
                "Above floor · follows its mount".to_string(),
            ));
        }
    }
    // A joint that turns is turned here. Where a thing sits on a face is not
    // a number on this card: it is dragged, or picked up and put down.
    if selected.freedom == Freedom::Roll {
        let node = selected.node.clone();
        card = card.child(field(
            "Turn",
            float::scrub(
                "stage-yaw",
                selected.turn,
                0.0,
                360.0,
                // The joint says what a turn lands on: 90° at a bolt circle,
                // 5° at a rail post.
                selected.roll_step,
                SELECTED_CARD_CONTROL_W,
                move |s: &mut Luma, value: f64, tx: &mut Tx| {
                    super::edit::set_param(s, &node, "yaw", value.to_radians(), tx);
                },
            ),
        ));
    }
    if let Some(angle) = selected.angle {
        let node = selected.node.clone();
        card = card.child(field(
            "Angle",
            float::scrub(
                "stage-angle",
                angle,
                0.0,
                180.0,
                5.0,
                SELECTED_CARD_CONTROL_W,
                move |s: &mut Luma, value: f64, tx: &mut Tx| {
                    super::edit::set_param(s, &node, "angle", value, tx);
                },
            ),
        ));
    }
    // Pan turns about the mount normal, tilt leans off it; `[0, 0]` is
    // straight out of the surface it is clamped to.
    for ((key, title, limit), value) in [("pan", "Pan", 180.0), ("tilt", "Tilt", 90.0)]
        .into_iter()
        .zip(selected.aim)
        .filter_map(|(axis, value)| Some((axis, value?)))
    {
        let node = selected.node.clone();
        card = card.child(field(
            title,
            float::scrub(
                format!("stage-{key}"),
                value,
                -limit,
                limit,
                5.0,
                SELECTED_CARD_CONTROL_W,
                move |s: &mut Luma, value: f64, tx: &mut Tx| {
                    super::edit::set_param(s, &node, key, value.to_radians(), tx);
                },
            ),
        ));
    }
    if let Some(span) = selected.span {
        let node = selected.node.clone();
        card = card.child(field(
            "Length (m)",
            float::scrub(
                "stage-span",
                span,
                hand::LENGTH_STEP_M,
                MAX_RUN_M,
                hand::LENGTH_STEP_M,
                SELECTED_CARD_CONTROL_W,
                move |s: &mut Luma, value: f64, tx: &mut Tx| {
                    super::edit::set_param(s, &node, "span", value, tx);
                },
            ),
        ));
    }
    if let Some(relation) = selected
        .relation
        .clone()
        .filter(|_| !build.is_audience(&selected.node))
    {
        card = card.child(note("relation", relation));
    }
    if let Some(constraint) = selected.constraint.clone() {
        card = card.child(note("constraint", constraint));
    }
    Some((
        title,
        card.child(actions.key("actions"))
            .agent_node(Role::Card, "Selection card"),
    ))
}

/// How full an area is beside the others, and how many people there are over
/// all of them.
fn area_fields(s: &Luma, build: &Build, node: &str, area: &Area, card: El) -> El {
    let size = audience::size_m2(&area.outline);
    let (id, phones_of) = (node.to_owned(), node.to_owned());
    let mut card = card
        .child(note("area-size", format!("{size:.0} m²")))
        .child(field(
            "Density",
            float::scrub(
                "audience-density",
                build.param(node, DENSITY_PARAM, 1.0) * 100.0,
                0.0,
                100.0,
                5.0,
                SELECTED_CARD_CONTROL_W,
                move |s: &mut Luma, value: f64, tx: &mut Tx| {
                    super::edit::set_param(s, &id, DENSITY_PARAM, value / 100.0, tx);
                },
            ),
        ));
    card = card
        .child(field(
            "Phones",
            float::scrub(
                "audience-phones",
                build.phones(node) * 100.0,
                0.0,
                100.0,
                5.0,
                SELECTED_CARD_CONTROL_W,
                move |s: &mut Luma, value: f64, tx: &mut Tx| {
                    super::audience::set_people(s, &phones_of, PHONES_PARAM, value / 100.0, tx);
                },
            ),
        ))
        .child(float::label("Dress code"))
        .child(crate::visualizer::dress_rows(
            node,
            build.dress(node),
            "As the venue",
        ));
    if let Some(view) = crate::area(s).visualizer.as_ref() {
        card = card.child(field(
            "Crowd",
            float::scrub(
                "audience-crowd",
                f64::from(view.crowd()),
                0.0,
                f64::from(crate::visualizer::MOST_PEOPLE),
                10.0,
                SELECTED_CARD_CONTROL_W,
                |s: &mut Luma, value: f64, _tx: &mut Tx| crate::visualizer::set_crowd(s, value),
            ),
        ));
        card = card.child(note("crowd-note", "People over all areas".to_owned()));
    }
    card
}

#[derive(Clone, Copy)]
enum Coordinate {
    Position(usize),
    Rotation(usize),
}

// Show the gizmo's parent axes (Z up). The graph uses Y up. Apply the
// basis change to the quaternion's axis, leaving its angle alone.
fn angles(pose: LocalTransform) -> [f64; 3] {
    let q = pose.rotation();
    let world = DQuat::from_vec4(coords::world_from_three_d(q.xyz()).extend(q.w));
    let (x, y, z) = world.to_euler(EulerRot::XYZEx);
    [x, y, z].map(f64::to_degrees)
}

impl Coordinate {
    fn change(self, pose: LocalTransform, value: f64) -> Option<LocalTransform> {
        let mut position = pose.translation();
        let mut rotation = pose.rotation();
        match self {
            Self::Position(axis) => {
                let mut xyz = coords::world_from_three_d(position);
                xyz[axis] = value;
                position = coords::three_from_world_d(xyz);
            }
            Self::Rotation(axis) => {
                let mut degrees = angles(pose);
                degrees[axis] = value;
                let [x, y, z] = degrees.map(f64::to_radians);
                let q = DQuat::from_euler(EulerRot::XYZEx, x, y, z);
                rotation = DQuat::from_vec4(coords::three_from_world_d(q.xyz()).extend(q.w));
            }
        }
        LocalTransform::new(position, rotation).ok()
    }
}

/// A line of numbers, one to an axis.
fn axes(label: &'static str) -> El {
    row().key(label).items_center().gap(4.0).child(
        note("label", label.into())
            .w(46.0)
            .color(ladder::foreground_alpha(0.75)),
    )
}

fn axis(name: &'static str, number: El) -> El {
    row()
        .items_center()
        .key(name)
        .gap(1.0)
        .child(note(name, name.into()).w(11.0))
        .child(number)
}

const AXIS_W: f32 = 47.0;

/// How big the model of the venue's own that a piece draws is, in metres along
/// the piece's axes. Setting one keeps the proportions. A catalog piece is as
/// big as it is made and a light as its definition says, so neither has this.
fn size_fields(s: &Luma, build: &Build, node: &str) -> Option<El> {
    if build.graph.node(node)?.kind != NodeKind::Piece {
        return None;
    }
    let bounds = crate::area(s).visualizer.as_ref()?.model_bounds(node)?;
    let open = luma_lib::dispatch::handlers::stage::RESIZE_MODELS;
    let mut size = axes("Size (m)");
    for (name, dimension) in ["W", "H", "D"].into_iter().zip(Dimension::ALL) {
        let metres = dimension.of(&bounds);
        let number = if let Some(metres) = metres.filter(|_| open) {
            let id = node.to_owned();
            let edit = move |s: &mut Luma, metres, preview| {
                super::edit::resize_model(s, &id, dimension, metres, preview);
            };
            let preview = edit.clone();
            ScrubNumber::new(
                format!("size-{name}-{node}"),
                metres,
                MODEL_SIZE_M,
                0.01,
                AXIS_W,
                "m",
                move |s: &mut Luma, metres, _| edit(s, metres, false),
            )
            .compact()
            .on_preview(move |s, metres, _| preview(s, metres, true))
            .build(&page(s).scrubs, |s| &mut page_mut(s).scrubs)
        } else {
            note("metres", format!("{:.2}", metres.unwrap_or_default())).w(AXIS_W)
        };
        size = size.child(axis(name, number));
    }
    Some(size)
}

fn placement_fields(s: &Luma, build: &Build, node: &str, pose: LocalTransform) -> El {
    let mut position = axes("Position");
    let mut rotation = axes("Rotation");
    let metres = coords::world_from_three_d(pose.translation());
    let degrees = angles(pose);
    for (i, letter) in ["X", "Y", "Z"].into_iter().enumerate() {
        let control = |coordinate: Coordinate| {
            let (name, value, limit, step, unit) = match coordinate {
                Coordinate::Position(axis) => ("position", metres[axis], MAX_OFFSET_M, 0.01, "m"),
                Coordinate::Rotation(axis) => ("rotation", degrees[axis], 360.0, 0.5, "°"),
            };
            let id = node.to_owned();
            let edit = move |s: &mut Luma, value, preview| {
                super::edit::edit_free(s, &id, |pose| coordinate.change(pose, value), preview);
            };
            let preview = edit.clone();
            let number = ScrubNumber::new(
                format!("{name}-{letter}-{node}"),
                value,
                -limit..=limit,
                step,
                AXIS_W,
                unit,
                move |s: &mut Luma, value, _| edit(s, value, false),
            )
            .compact()
            .on_preview(move |s, value, _| preview(s, value, true))
            .build(&page(s).scrubs, |s| &mut page_mut(s).scrubs);
            axis(letter, number)
        };
        position = position.child(control(Coordinate::Position(i)));
        rotation = rotation.child(control(Coordinate::Rotation(i)));
    }
    let mut fields = col().key("placement-fields").gap(4.0);
    if let Some(size) = size_fields(s, build, node) {
        fields = fields.child(size);
    }
    fields.child(position).child(rotation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{DMat4, DVec3};

    #[test]
    fn moving_one_axis_keeps_the_other_coordinates_and_exact_orientation() {
        let q = DQuat::from_rotation_z(0.123456789);
        let pose = LocalTransform::new(DVec3::new(1.23456, 3.0, -2.0), q).unwrap();
        let moved = Coordinate::Position(1).change(pose, -1.75).unwrap();
        assert_eq!(moved.translation(), DVec3::new(1.23456, 3.0, 1.75));
        assert_eq!(moved.rotation(), pose.rotation());
        let raised = Coordinate::Position(2).change(moved, 5.0).unwrap();
        assert_eq!(raised.translation(), DVec3::new(1.23456, 5.0, 1.75));
    }

    #[test]
    fn rotations_follow_the_parent_axes_and_survive_a_quarter_turn() {
        let pos = DVec3::new(1.25, 2.2, -0.5);
        for y in [-90.0_f64, -45.0, 15.0, 89.999, 90.0] {
            let pose = LocalTransform::new(pos, DQuat::IDENTITY).unwrap();
            let pose = Coordinate::Rotation(0).change(pose, 30.0).unwrap();
            let pose = Coordinate::Rotation(1).change(pose, y).unwrap();
            let expected = DMat4::from_translation(pos)
                * DMat4::from_rotation_z(-y.to_radians())
                * DMat4::from_rotation_x(30.0_f64.to_radians());
            assert!(pose.matrix().abs_diff_eq(expected, 1e-10));
            for (i, angle) in angles(pose).into_iter().enumerate() {
                let same = Coordinate::Rotation(i).change(pose, angle).unwrap();
                assert!(same.matrix().abs_diff_eq(expected, 1e-9));
            }
            let turned = Coordinate::Rotation(2)
                .change(pose, angles(pose)[2] + 65.0)
                .unwrap();
            assert_eq!(turned.translation(), pos);
            assert!(turned.rotation().abs_diff_eq(
                DQuat::from_rotation_y(65.0_f64.to_radians()) * pose.rotation(),
                1e-9
            ));
        }
    }
}
