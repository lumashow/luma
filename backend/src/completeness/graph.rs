//! What the model reads of a clip's pattern graph: whether it lights
//! anything, moves, repeats, and fades in or out.
//!
//! A venue's graphs are megabytes of JSON of which this wants a few strings
//! and a curve's points, so the document is skimmed, not built: [`Skim`]
//! hands a reader the entries it names and steps over everything else.

use std::borrow::Cow;
use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

/// The node kinds that put light on a fixture; a clip with none of them only
/// aims.
const LIGHT_KINDS: [&str; 3] = ["color", "laser", "strobe"];
/// The node kinds that make a clip change over its length or across the rig.
const DYNAMIC_KINDS: [&str; 8] = [
    "time", "curve", "audio", "strobe", "random", "space", "shuffle", "mirror",
];
/// A curve on a clip shorter than this many beats is a shape, not a fade.
const FADE_BEATS: f64 = 2.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Graph {
    pub(super) light: bool,
    pub(super) dynamic: bool,
    pub(super) repeating: bool,
    pub(super) fade_in: bool,
    pub(super) fade_out: bool,
}

impl Graph {
    /// The graph of a clip `duration` beats long.
    pub(super) fn read(graph_json: &str, duration: f64) -> Self {
        let mut nodes = Nodes {
            graph: Self::default(),
            count: 0,
            fades: duration >= FADE_BEATS,
        };
        let mut json = serde_json::Deserializer::from_str(graph_json);
        let read = Skim(&mut Document(&mut nodes))
            .deserialize(&mut json)
            .and_then(|()| json.end());
        if read.is_err() || nodes.count == 0 {
            // A graph that says nothing is taken for a light that moves: the
            // clip is on the timeline, and that is the likelier reading.
            return Self {
                light: true,
                dynamic: true,
                ..Self::default()
            };
        }
        nodes.graph
    }
}

/// What a value is read into. Each method is one thing the value can be, and
/// by default reads nothing of it.
trait Reader {
    /// One entry of an object. It must take the entry's value from `map`.
    fn entry<'de, A: MapAccess<'de>>(&mut self, _key: &str, map: &mut A) -> Result<(), A::Error> {
        map.next_value::<IgnoredAny>().map(drop)
    }

    /// The item at `index` of an array: false once there are no more.
    fn item<'de, A: SeqAccess<'de>>(
        &mut self,
        _index: usize,
        items: &mut A,
    ) -> Result<bool, A::Error> {
        Ok(items.next_element::<IgnoredAny>()?.is_some())
    }

    fn string(&mut self, _value: &str) {}

    fn number(&mut self, _value: f64) {}
}

struct Skim<'a, R>(&'a mut R);

impl<'de, R: Reader> DeserializeSeed<'de> for Skim<'_, R> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de, R: Reader> Visitor<'de> for Skim<'_, R> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<Cow<str>>()? {
            self.0.entry(&key, &mut map)?;
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<(), A::Error> {
        let mut index = 0;
        while self.0.item(index, &mut items)? {
            index += 1;
        }
        Ok(())
    }

    fn visit_str<E>(self, value: &str) -> Result<(), E> {
        self.0.string(value);
        Ok(())
    }

    fn visit_f64<E>(self, value: f64) -> Result<(), E> {
        self.0.number(value);
        Ok(())
    }

    fn visit_i64<E>(self, value: i64) -> Result<(), E> {
        self.0.number(value as f64);
        Ok(())
    }

    fn visit_u64<E>(self, value: u64) -> Result<(), E> {
        self.0.number(value as f64);
        Ok(())
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
}

struct Document<'a>(&'a mut Nodes);

impl Reader for Document<'_> {
    fn entry<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        match key {
            "nodes" => map.next_value_seed(Skim(&mut *self.0)),
            _ => map.next_value::<IgnoredAny>().map(drop),
        }
    }
}

struct Nodes {
    graph: Graph,
    count: usize,
    fades: bool,
}

impl Reader for Nodes {
    fn entry<'de, A: MapAccess<'de>>(&mut self, _id: &str, map: &mut A) -> Result<(), A::Error> {
        let mut node = Node::default();
        map.next_value_seed(Skim(&mut node))?;
        self.count += 1;
        let kind = node.kind.as_str();
        self.graph.light |= LIGHT_KINDS.contains(&kind);
        self.graph.dynamic |= DYNAMIC_KINDS.contains(&kind);
        match kind {
            "time" => self.graph.repeating |= node.every,
            "audio" => self.graph.repeating = true,
            "curve" if self.fades => {
                let (fade_in, fade_out) = fades(&node.heights);
                self.graph.fade_in |= fade_in;
                self.graph.fade_out |= fade_out;
            }
            _ => {}
        }
        Ok(())
    }
}

/// A node's kind, whether it names how often it repeats, and the height of
/// each point of its curve: `None` for a point that has none.
#[derive(Default)]
struct Node {
    kind: String,
    every: bool,
    heights: Vec<Option<f64>>,
}

impl Reader for Node {
    fn entry<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        match key {
            "kind" => map.next_value_seed(Skim(&mut Kind(&mut self.kind))),
            "inputs" => map.next_value_seed(Skim(&mut Inputs(self))),
            _ => map.next_value::<IgnoredAny>().map(drop),
        }
    }
}

struct Kind<'a>(&'a mut String);

impl Reader for Kind<'_> {
    fn string(&mut self, value: &str) {
        value.clone_into(self.0);
    }
}

struct Inputs<'a>(&'a mut Node);

impl Reader for Inputs<'_> {
    fn entry<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        match key {
            "every" => {
                self.0.every = map.next_value::<Option<IgnoredAny>>()?.is_some();
                Ok(())
            }
            "shape" => map.next_value_seed(Skim(&mut Shape(&mut self.0.heights))),
            _ => map.next_value::<IgnoredAny>().map(drop),
        }
    }
}

struct Shape<'a>(&'a mut Vec<Option<f64>>);

impl Reader for Shape<'_> {
    fn entry<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        match key {
            "points" => map.next_value_seed(Skim(&mut Points(self.0))),
            _ => map.next_value::<IgnoredAny>().map(drop),
        }
    }
}

struct Points<'a>(&'a mut Vec<Option<f64>>);

impl Reader for Points<'_> {
    fn item<'de, A: SeqAccess<'de>>(
        &mut self,
        _index: usize,
        items: &mut A,
    ) -> Result<bool, A::Error> {
        let mut height = None;
        let more = items
            .next_element_seed(Skim(&mut Point(&mut height)))?
            .is_some();
        if more {
            self.0.push(height);
        }
        Ok(more)
    }
}

/// A point is `[x, height, easing]`.
struct Point<'a>(&'a mut Option<f64>);

impl Reader for Point<'_> {
    fn item<'de, A: SeqAccess<'de>>(
        &mut self,
        index: usize,
        items: &mut A,
    ) -> Result<bool, A::Error> {
        if index != 1 {
            return Ok(items.next_element::<IgnoredAny>()?.is_some());
        }
        Ok(items
            .next_element_seed(Skim(&mut Height(self.0)))?
            .is_some())
    }
}

struct Height<'a>(&'a mut Option<f64>);

impl Reader for Height<'_> {
    fn number(&mut self, value: f64) {
        *self.0 = Some(value);
    }
}

/// Whether a curve rises from nothing, and whether it falls to nothing. A
/// curve with a point it cannot place does neither.
fn fades(heights: &[Option<f64>]) -> (bool, bool) {
    let Some(heights) = heights.iter().copied().collect::<Option<Vec<f64>>>() else {
        return (false, false);
    };
    let [first, .., last] = heights[..] else {
        return (false, false);
    };
    let peak = heights.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    (
        first <= 0.15 && peak >= 0.40 && last >= first + 0.25,
        last <= 0.15 && peak >= 0.40 && first >= last + 0.25,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(graph: &str) -> Graph {
        Graph::read(graph, 8.0)
    }

    #[test]
    fn a_graph_is_read_for_what_it_does() {
        let colour =
            read(r#"{"version":5,"nodes":{"c":{"kind":"color","inputs":{"color":[1,0,0]}}}}"#);
        assert!(colour.light && !colour.dynamic && !colour.repeating);
        let aim = read(r#"{"nodes":{"a":{"kind":"aim"},"t":{"kind":"time","inputs":{}}}}"#);
        assert!(!aim.light && aim.dynamic && !aim.repeating);
        let looped = r#"{"nodes":{"t":{"inputs":{"every":{"node":"n"}},"kind":"time"},"c":{"kind":"color"}}}"#;
        assert!(read(looped).light && read(looped).repeating);
        let unlooped = r#"{"nodes":{"t":{"kind":"time","inputs":{"every":null}}}}"#;
        assert!(!read(unlooped).repeating);
        assert!(read(r#"{"nodes":{"a":{"kind":"audio"}}}"#).repeating);
    }

    #[test]
    fn a_graph_that_says_nothing_is_a_light_that_moves() {
        let unread = Graph {
            light: true,
            dynamic: true,
            ..Graph::default()
        };
        for graph in [
            "",
            "{}",
            "not json",
            r#"{"nodes":{}}"#,
            r#"{"nodes":[1,2]}"#,
            "[]",
            "3",
        ] {
            assert_eq!(read(graph), unread, "{graph}");
        }
    }

    #[test]
    fn what_a_graph_holds_besides_is_stepped_over() {
        let odd = r#"{"nodes":{
            "a":7,
            "b":{"kind":3,"inputs":"none"},
            "c":{"kind":"curve","inputs":{"shape":"sine","every":2}},
            "d":{"kind":"color","settings":{"kind":"number","nodes":{"x":{"kind":"audio"}}}}
        },"version":5}"#;
        let graph = read(odd);
        assert!(graph.light && graph.dynamic);
        assert!(!graph.repeating && !graph.fade_in && !graph.fade_out);
    }

    #[test]
    fn a_curve_fades_only_from_or_to_nothing() {
        let curve = |points: &str, duration: f64| {
            let graph = format!(
                r#"{{"nodes":{{"c":{{"kind":"color"}},"k":{{"kind":"curve","inputs":{{"x":{{"node":"t"}},"shape":{{"points":{points}}}}}}}}}}}"#
            );
            let read = Graph::read(&graph, duration);
            (read.fade_in, read.fade_out)
        };
        assert_eq!(curve("[[0,0],[1,1]]", 8.0), (true, false));
        assert_eq!(
            curve(r#"[[0.0,1.0,"sine-out"],[0.2,0.6],[1,0]]"#, 8.0),
            (false, true)
        );
        assert_eq!(curve("[[0,0.5],[1,0.6]]", 8.0), (false, false));
        assert_eq!(curve("[[0,0]]", 8.0), (false, false));
        assert_eq!(curve(r#"[[0,0],[1],[1,1]]"#, 8.0), (false, false));
        assert_eq!(curve(r#"[[0,0],"end",[1,1]]"#, 8.0), (false, false));
        // On a clip too short to fade over, a curve is only a shape.
        assert_eq!(curve("[[0,0],[1,1]]", 1.0), (false, false));
    }
}
