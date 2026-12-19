//! The Stage tree follows placement edges, including lights and empty frames.
//! Fixture selection groups are independent of where anything hangs.
use std::borrow::Cow;
use std::collections::HashSet;
use std::rc::Rc;

use luma_core::Luma;
use luma_scene::venue::{NodeKind, VenueGraph};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, NodeFlags, Role};
use luma_ui::{float, fonts, glass, ladder};
use rune::{Cursor, Cx, El, GrowthSpec, ScrollSpec, Tx, col, el, row, text};

use super::Build;
use super::page::{ELEMENTS_KEY, build_mut, build_state, select_element};

const HEIGHT: f32 = 28.0;

struct Entry {
    id: String,
    depth: usize,
    children: usize,
}

impl Build {
    pub(super) fn reveal(&mut self, id: &str) {
        if self.folded.is_empty() {
            return;
        }
        let mut parent = self.graph.edge(id);
        let mut seen = HashSet::new();
        while let Some(edge) = parent {
            if !seen.insert(&edge.parent) {
                break;
            }
            self.folded.remove(&edge.parent);
            parent = self.graph.edge(&edge.parent);
        }
    }
}

// Walk the stored graph, not just the objects the solver could draw. A partial
// sync can leave a parent missing. Visit disconnected nodes too, exactly once.
fn entries(graph: &VenueGraph, folded: &HashSet<String>) -> Vec<Entry> {
    let mut children = graph.children();
    // Keep the explicit order. For older venues, put Beam 2 before Beam 10
    // without changing the solver's traversal or the order saved to a file.
    for siblings in children.values_mut() {
        let start = siblings.partition_point(|(_, edge)| edge.sibling_order.is_some());
        siblings[start..].sort_by_key(|(node, _)| {
            let name = node
                .label
                .as_deref()
                .or(node.catalog_ref.as_deref())
                .unwrap_or_default();
            let stem = name.trim_end_matches(|c: char| c.is_ascii_digit());
            (stem, name[stem.len()..].parse::<u64>().ok())
        });
    }
    let mut roots = vec![graph.root()];
    for node in graph.nodes().filter(|node| node.kind != NodeKind::Venue) {
        if graph
            .edge(&node.id)
            .and_then(|e| graph.node(&e.parent))
            .is_none()
        {
            roots.push(&node.id);
        }
    }
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = Vec::new();
    // Only a cycle can leave an object unreachable from the roots.
    for start in roots
        .into_iter()
        .chain(graph.nodes().map(|n| n.id.as_str()))
    {
        if seen.contains(start) {
            continue;
        }
        stack.push((start, 0, false));
        while let Some((id, depth, hidden)) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let below = children.get(id).map_or(&[][..], Vec::as_slice);
            if !hidden {
                rows.push(Entry {
                    id: id.to_owned(),
                    depth,
                    children: below.len(),
                });
            }
            let hide = hidden || folded.contains(id);
            stack.extend(
                below
                    .iter()
                    .rev()
                    .map(|(child, _)| (child.id.as_str(), depth + 1, hide)),
            );
        }
    }
    rows
}

fn toggle(s: &mut Luma, id: &str) {
    if let Some(build) = build_mut(s)
        && !build.folded.remove(id)
    {
        build.folded.insert(id.to_owned());
    }
}

fn element_row(s: &Luma, entry: &Entry) -> El {
    let Some(view) = crate::area(s).visualizer.as_ref() else {
        return el();
    };
    let Some(build) = view.build.as_ref() else {
        return el();
    };
    let id = &entry.id;
    let root = id == build.graph.root();
    let label = if root {
        view.venue_name.clone()
    } else {
        build.label_of(id)
    };
    let selected = build.selected.as_ref() == Some(id);
    let mut line = luma_ui::instant_paint(row())
        .w_full()
        .h(HEIGHT)
        .pl(6.0 + 17.0 * entry.depth.min(9) as f32)
        .pr(10.0)
        .items_center()
        .fill(if selected {
            glass::card_selected_bg()
        } else {
            glass::wash(0.0)
        })
        .cursor(Cursor::Pointer);
    if !selected {
        line = luma_ui::motion::fade_hover(line.hover_fill(glass::glass_hover()));
    }
    let pressed = id.clone();
    let mut arrow = el().size(24.0, HEIGHT).center();
    if entry.children > 0 {
        let (action, icon) = if build.folded.contains(id) {
            ("Expand", IconName::ChevronRight)
        } else {
            ("Collapse", IconName::ChevronDown)
        };
        let target = id.clone();
        arrow = arrow
            .key(format!("disclose-{id}"))
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut Luma| toggle(s, &target))
            .agent_node(Role::Button, format!("{action} {label}"))
            .child(icon.el(12.0).color(ladder::foreground_alpha(0.8)));
    }
    let mut body = row()
        .items_center()
        .h(HEIGHT)
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .child(
            text(label.clone())
                .truncate()
                .min_w(0.0)
                .font(fonts::sans(
                    12.5,
                    if root { fonts::MEDIUM } else { fonts::REGULAR },
                ))
                .color(ladder::foreground()),
        );
    let frame = match build
        .graph
        .node(id)
        .filter(|n| n.label.is_some())
        .map(|n| n.kind)
    {
        Some(NodeKind::Layer) => Some("Layer"),
        Some(NodeKind::Group) => Some("Group"),
        _ => None,
    };
    let detail = match (frame, entry.children) {
        (kind, 0) => kind.map(str::to_owned),
        (Some(kind), count) => Some(format!("{kind} · {count}")),
        (None, count) => Some(count.to_string()),
    };
    if let Some(detail) = detail {
        body = body.child(
            text(detail)
                .font(fonts::sans(11.0, fonts::REGULAR))
                .color(ladder::foreground_alpha(0.46)),
        );
    }
    line.child(arrow)
        .child(body)
        .on_press_tx(move |s: &mut Luma, tx: &mut Tx| {
            if root {
                toggle(s, &pressed)
            } else {
                select_element(s, pressed.clone(), tx)
            }
        })
        .agent_node_with(
            Role::Row,
            format!("Element {label}"),
            NodeFlags::focused(selected),
        )
}

pub fn elements(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let content = match build_state(s) {
        None => float::empty_row("The stage is not up."),
        Some(build) if build.graph.nodes().nth(1).is_none() => {
            float::empty_row("No stage elements yet. Add one.")
        }
        Some(build) => {
            let rows: Rc<[Entry]> = entries(&build.graph, &build.folded).into();
            let keys = rows.clone();
            col()
                .key("venue-element-list")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    rows.len(),
                    HEIGHT,
                    move |_: &Luma, i| Cow::Owned(format!("venue-element-{}", keys[i].id)),
                    move |s: &Luma, i| element_row(s, &rows[i]),
                )
        }
    };
    col()
        .key(ELEMENTS_KEY)
        .grow(1.0)
        .min_h(0.0)
        .child(
            col()
                .key("venue-element-rows")
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(content),
        )
        .agent_node(Role::Card, "Stage hierarchy")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage::build::tests::{build_of, piece};
    use luma_scene::venue::{Edge, LocalTransform};

    fn room() -> VenueGraph {
        let mut root = piece("venue", 0.);
        root.kind = NodeKind::Venue;
        root.catalog_ref = None;
        VenueGraph::new(root)
    }

    fn add(graph: &mut VenueGraph, id: &str, parent: &str, kind: NodeKind) {
        let mut node = piece(id, 0.);
        node.kind = kind;
        node.catalog_ref = None;
        graph.insert_placed(node, Edge::free(parent, LocalTransform::IDENTITY));
    }

    #[test]
    fn sibling_order_precedes_ids_and_unordered_children_follow() {
        let mut graph = room();
        add(&mut graph, "layer", "venue", NodeKind::Layer);
        add(&mut graph, "a", "layer", NodeKind::Piece);
        for (id, order) in [("c", 1), ("b", 1), ("z", 0)] {
            let mut group = piece(id, 0.);
            group.kind = NodeKind::Group;
            group.catalog_ref = None;
            let mut edge = Edge::free("layer", LocalTransform::IDENTITY);
            edge.sibling_order = Some(order);
            graph.insert_placed(group, edge);
        }
        let rows = entries(&graph, &HashSet::new());
        assert_eq!(
            rows.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["venue", "layer", "z", "b", "c", "a"]
        );
    }

    #[test]
    fn only_unordered_siblings_are_sorted_by_name_and_number() {
        let mut graph = room();
        for (id, name, order) in [
            ("a", "Deck", None),
            ("b", "Beam 10", None),
            ("c", "Beam 2", None),
            ("d", "Beam 1", Some(1)),
            ("e", "Wing", Some(0)),
        ] {
            let mut node = piece(id, 0.);
            node.label = Some(name.into());
            let mut edge = Edge::free("venue", LocalTransform::IDENTITY);
            edge.sibling_order = order;
            graph.insert_placed(node, edge);
        }
        let rows = entries(&graph, &HashSet::new());
        assert_eq!(
            rows.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["venue", "e", "d", "c", "b", "a"]
        );
    }

    #[test]
    fn picking_a_nested_light_opens_just_its_path() {
        let mut graph = room();
        add(&mut graph, "layer", "venue", NodeKind::Piece);
        add(&mut graph, "a", "layer", NodeKind::Piece);
        add(&mut graph, "b", "layer", NodeKind::Piece);
        add(&mut graph, "spot", "a", NodeKind::Fixture);
        add(&mut graph, "flag", "spot", NodeKind::Piece);
        add(&mut graph, "stand", "b", NodeKind::Piece);
        let mut build = build_of(graph);
        build.folded.extend(["layer", "a", "b"].map(String::from));
        assert_eq!(entries(&build.graph, &build.folded).len(), 2);
        build.select(Some("spot".into()));
        let rows = entries(&build.graph, &build.folded);
        let shown: Vec<_> = rows
            .iter()
            .map(|e| (e.id.as_str(), e.depth, e.children))
            .collect();
        assert_eq!(
            shown,
            [
                ("venue", 0, 1),
                ("layer", 1, 2),
                ("a", 2, 1),
                ("spot", 3, 1),
                ("flag", 4, 0),
                ("b", 2, 1)
            ]
        );
    }

    #[test]
    fn incomplete_or_cyclic_attachments_remain_reachable_once() {
        let mut graph = room();
        add(&mut graph, "prop", "missing", NodeKind::Piece);
        add(&mut graph, "b", "a", NodeKind::Piece);
        add(&mut graph, "a", "b", NodeKind::Piece);
        let mut ids: Vec<_> = entries(&graph, &HashSet::new())
            .into_iter()
            .map(|row| row.id)
            .collect();
        ids.sort();
        assert_eq!(ids, ["a", "b", "prop", "venue"]);
    }
}
