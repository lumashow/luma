use luma_core::Luma;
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

pub(crate) fn selection_controls(s: &Luma, build: &Build) -> Option<El> {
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
        .is_some_and(|node| node.kind == luma_scene::venue::NodeKind::Fixture);
    let mut actions = row().items_center().gap(8.0).mt(6.0);
    if is_light {
        actions = actions.child(
            float::btn("Move", "selection-move")
                .on_press_tx(super::placing::move_light)
                .agent_node(Role::Button, "Move light"),
        );
    }
    actions = actions
        .child(
            float::btn("Duplicate", "selection-duplicate")
                .on_press(super::placing::duplicate)
                .agent_node(Role::Button, "Duplicate element"),
        )
        .child(
            float::btn("Remove", "selection-remove")
                .on_press_tx(super::edit::delete)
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
    let height = build
        .graph
        .edge(&selected.node)
        .and_then(|edge| build.room.socket_world(&selected.node, &edge.my_socket))
        .map(|pose| pose.y);
    if let Some(height) = height {
        let liftable = build.graph.edge(&selected.node).is_some_and(|edge| {
            build
                .room
                .socket(&edge.parent, &edge.their_socket)
                .is_some_and(|host| {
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
            "Span",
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
    if let Some(relation) = selected.relation.clone() {
        card = card.child(note("relation", relation));
    }
    if let Some(constraint) = selected.constraint.clone() {
        card = card.child(note("constraint", constraint));
    }
    Some(
        card.child(actions.key("actions"))
            .agent_node(Role::Card, "Selection card"),
    )
}
