//! Where each card sits on the canvas, in canvas points at zoom 1.
//!
//! A node the editor has placed keeps its stored place ([`Node::at`]). Every
//! other node is placed here, the same way each time for the same graph: the
//! output at the origin's left, and each card left of the leftmost card it
//! feeds, level with the first, below any card already there. So a graph
//! nobody has arranged reads right to left from its output, and a node the
//! agent adds to an arranged graph lands beside what it feeds.
//!
//! [`Node::at`]: luma_patterns::clip_graph::Node::at

use std::collections::BTreeMap;

use luma_patterns::clip_graph::ClipGraph;

use crate::canvas::{COLUMN_GAP, NODE_GAP, Pt};
use crate::edit;

/// A card's height before it has been laid out once.
const UNMEASURED_H: f32 = 120.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Card {
    /// Top left.
    pub at: Pt,
    pub size: [f32; 2],
}

impl Card {
    pub(crate) fn right(&self) -> f32 {
        self.at.x + self.size[0]
    }

    pub(crate) fn bottom(&self) -> f32 {
        self.at.y + self.size[1]
    }

    fn overlaps(&self, other: &Card, margin: f32) -> bool {
        self.at.x < other.right() + margin
            && other.at.x < self.right() + margin
            && self.at.y < other.bottom() + margin
            && other.at.y < self.bottom() + margin
    }

    /// Whether it meets the box from `a` to `b`, corners in any order.
    pub(crate) fn meets(&self, a: Pt, b: Pt) -> bool {
        let (left, right) = (a.x.min(b.x), a.x.max(b.x));
        let (top, bottom) = (a.y.min(b.y), a.y.max(b.y));
        self.at.x <= right && left <= self.right() && self.at.y <= bottom && top <= self.bottom()
    }
}

/// `held` overrides the stored places: every card's place while a move
/// runs, so the cards not moving hold still. `width` is a card's width.
pub(crate) fn place(
    graph: &ClipGraph,
    sizes: &BTreeMap<String, [f32; 2]>,
    width: impl Fn(&str) -> f32,
    held: Option<&BTreeMap<String, Pt>>,
) -> BTreeMap<String, Card> {
    let size = |id: &str| {
        sizes
            .get(id)
            .copied()
            .unwrap_or_else(|| [width(id), UNMEASURED_H])
    };
    let mut placed: BTreeMap<String, Card> = BTreeMap::new();
    for (id, node) in &graph.nodes {
        let at = held
            .and_then(|held| held.get(id).copied())
            .or_else(|| node.at.map(|[x, y]| Pt::new(x as f32, y as f32)));
        if let Some(at) = at {
            placed.insert(id.clone(), Card { at, size: size(id) });
        }
    }
    let order = edit::columns(graph).into_iter().flatten();
    // A node the output does not reach has no column; it goes last.
    let strays: Vec<String> = graph.nodes.keys().cloned().collect();
    for id in order.chain(strays) {
        if placed.contains_key(&id) {
            continue;
        }
        let card_size = size(&id);
        let fed: Vec<Card> = edit::references(graph, &id)
            .iter()
            .filter_map(|(to, _)| placed.get(to).copied())
            .collect();
        let at = match fed.first() {
            Some(first) => {
                let left = fed.iter().map(|card| card.at.x).fold(f32::MAX, f32::min);
                Pt::new(left - COLUMN_GAP - card_size[0], first.at.y)
            }
            None if placed.is_empty() => Pt::new(-card_size[0], 0.),
            None => {
                let bottom = placed.values().map(Card::bottom).fold(f32::MIN, f32::max);
                Pt::new(-card_size[0], bottom + NODE_GAP)
            }
        };
        let card = clear(
            Card {
                at,
                size: card_size,
            },
            &placed,
        );
        placed.insert(id, card);
    }
    placed
}

/// Down past every card it would overlap.
fn clear(mut card: Card, placed: &BTreeMap<String, Card>) -> Card {
    // Each step clears one card, so this many steps always finish.
    for _ in 0..=placed.len() {
        let Some(below) = placed
            .values()
            .filter(|other| card.overlaps(other, NODE_GAP / 2.))
            .map(Card::bottom)
            .reduce(f32::max)
        else {
            break;
        };
        card.at.y = below + NODE_GAP;
    }
    card
}

/// The box round every card, `[left, top, right, bottom]`.
pub(crate) fn bounds<'a>(cards: impl IntoIterator<Item = &'a Card>) -> Option<[f32; 4]> {
    cards.into_iter().fold(None, |bounds, card| {
        let [l, t, r, b] = bounds.unwrap_or([f32::MAX, f32::MAX, f32::MIN, f32::MIN]);
        Some([
            l.min(card.at.x),
            t.min(card.at.y),
            r.max(card.right()),
            b.max(card.bottom()),
        ])
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_patterns::clip_graph::{Input, Kind, Node};

    const W: f32 = 200.;

    fn chain() -> ClipGraph {
        ClipGraph::new([
            ("t".to_owned(), Node::new(Kind::Time)),
            (
                "curve1".to_owned(),
                Node::new(Kind::Curve).with_input("x", Input::wire("t")),
            ),
            (
                "color1".to_owned(),
                Node::new(Kind::Color).with_input("brightness", Input::wire("curve1")),
            ),
        ])
    }

    fn placed(graph: &ClipGraph) -> BTreeMap<String, Card> {
        place(graph, &BTreeMap::new(), |_| W, None)
    }

    #[test]
    fn an_unarranged_graph_reads_right_to_left_from_its_output() {
        let cards = placed(&chain());
        assert!(cards["t"].right() < cards["curve1"].at.x);
        assert!(cards["curve1"].right() < cards["color1"].at.x);
        assert_eq!(cards["color1"].right(), 0.);
    }

    #[test]
    fn a_stored_place_is_kept_and_the_rest_fit_round_it() {
        let mut graph = chain();
        graph.nodes.get_mut("curve1").unwrap().at = Some([-900., 300.]);
        let cards = placed(&graph);
        assert_eq!(cards["curve1"].at, Pt::new(-900., 300.));
        assert!(cards["t"].right() < cards["curve1"].at.x);
        assert_eq!(cards["t"].at.y, 300.);
    }

    #[test]
    fn two_cards_feeding_one_do_not_overlap() {
        let mut graph = chain();
        graph.nodes.insert("t2".to_owned(), Node::new(Kind::Time));
        graph
            .nodes
            .get_mut("color1")
            .unwrap()
            .inputs
            .insert("alpha".to_owned(), Input::wire("t2"));
        let cards = placed(&graph);
        let (a, b) = (cards["curve1"], cards["t2"]);
        assert!(!a.overlaps(&b, 0.), "{a:?} overlaps {b:?}");
    }

    #[test]
    fn a_held_place_wins_over_the_stored_one() {
        let mut graph = chain();
        graph.nodes.get_mut("t").unwrap().at = Some([0., 0.]);
        let held = BTreeMap::from([("t".to_owned(), Pt::new(-40., 500.))]);
        let cards = place(&graph, &BTreeMap::new(), |_| W, Some(&held));
        assert_eq!(cards["t"].at, Pt::new(-40., 500.));
    }
}
