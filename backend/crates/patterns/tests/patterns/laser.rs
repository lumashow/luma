use luma_patterns::clip_graph::ClipGraph;
use luma_patterns::laser::{Layer, Point, OUTPUT};
use luma_patterns::{standard_library, Cell, Frame, PreparedGraph};
use serde_json::{json, Value};

fn graph(nodes: Value) -> ClipGraph {
    serde_json::from_value(json!({"version": 5, "nodes": nodes})).expect("graph JSON")
}

fn projectors(count: usize) -> Vec<Cell> {
    ["left", "right"]
        .into_iter()
        .zip([-2., 2.])
        .flat_map(|(name, u)| {
            (0..count).map(move |i| Cell {
                id: format!("{name}:{i}"),
                group: "lasers".into(),
                world: [u, 0., 4.],
                uvz: [u, 0., 4.],
                home: [0., 0., -1.],
            })
        })
        .collect()
}

fn eval_points(graph: &ClipGraph, cells: &[Cell], beat: f64) -> Vec<(f64, Point)> {
    graph.check().expect("a valid graph");
    let frame = Frame {
        cells,
        features: None,
        beat,
        clip_start: 0.,
        clip_duration: 4.,
        seed: 42,
    };
    let prepared = PreparedGraph::new(&standard_library(), graph, frame).expect("prepares");
    let out = prepared.evaluate_batch(&[beat]).expect("evaluates");
    let mut ids: Vec<String> = cells.iter().map(|c| c.id.clone()).collect();
    ids.sort();
    Layer::read(&out[OUTPUT], &ids, 1).expect("points")[0].clone()
}

#[test]
fn plain_fan_spreads_full_width_on_every_projector() {
    let g = graph(json!({"laser1": {"kind": "laser", "inputs": {"count": 5}}}));
    let out = eval_points(&g, &projectors(5), 1.);
    let xs: Vec<f64> = out.iter().map(|(_, p)| p.at[0]).collect();
    assert_eq!(xs, [-1., -0.5, 0., 0.5, 1., -1., -0.5, 0., 0.5, 1.]);
    assert!(out
        .iter()
        .all(|(a, p)| *a == 1. && p.at[1] == 0. && p.rgb == [1.; 3]));
}

#[test]
fn laser_writes_no_lighting_channels() {
    let g = graph(json!({"laser1": {"kind": "laser", "inputs": {"count": 2}}}));
    let cells = projectors(2);
    let frame = Frame {
        cells: &cells,
        features: None,
        beat: 0.,
        clip_start: 0.,
        clip_duration: 4.,
        seed: 0,
    };
    let prepared = PreparedGraph::new(&standard_library(), &g, frame).unwrap();
    let out = prepared.evaluate_batch(&[0.]).unwrap();
    let lighting = out[luma_patterns::clip_graph::OUTPUT]
        .lighting()
        .expect("lighting");
    assert_eq!(lighting.writes(), [false; 6]);
}

#[test]
fn per_beam_wiggle_is_independent_non_crossing_and_mirrors_symmetrically() {
    let g = graph(json!({
        "m": {"kind": "mirror"},
        "t": {"kind": "time", "inputs": {"every": 1}},
        "w": {"kind": "random", "inputs": {"points": {"node": "m"}, "time": {"node": "t"}, "glide": 1, "scale": 0}},
        "dx": {"kind": "curve", "inputs": {"x": {"node": "w"}, "low": -0.05, "high": 0.05}},
        "laser1": {"kind": "laser", "inputs": {"points": {"node": "m"}, "count": 8, "x": {"node": "dx"}}},
    }));
    let out = eval_points(&g, &projectors(8), 0.3);
    let (left, right) = out.split_at(8);
    for i in 0..8 {
        assert!(
            (left[i].1.at[0] + right[i].1.at[0]).abs() < 1e-12,
            "beam {i}: left={:?} right={:?}",
            left[i].1.at,
            right[i].1.at
        );
    }
    let rxs: Vec<f64> = right.iter().map(|(_, p)| p.at[0]).collect();
    assert!(rxs.windows(2).all(|w| w[0] < w[1]), "crossed: {rxs:?}");
    let offsets: Vec<f64> = rxs
        .iter()
        .enumerate()
        .map(|(i, &x)| x - (-1. + 2. * i as f64 / 7.))
        .collect();
    let spread = offsets.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - offsets.iter().copied().fold(f64::INFINITY, f64::min);
    assert!(spread > 0.02, "all beams moved together: {offsets:?}");
}

#[test]
fn split_space_bends_sheet_and_mask_softens_edges() {
    let g = graph(json!({
        "s": {"kind": "split"},
        "p": {"kind": "space", "inputs": {"points": {"node": "s"}}},
        "bend": {"kind": "curve", "inputs": {"x": {"node": "p"}, "shape": {"points": [[0, 0], [0.5, 1], [1, 0]]}, "high": 0.5}},
        "soft": {"kind": "mask", "inputs": {"x": {"node": "p"}, "soft": 0.25}},
        "laser1": {"kind": "laser", "settings": {"shape": "line", "draw": "line"},
                   "inputs": {"count": 9, "y": {"node": "bend"}, "brightness": {"node": "soft"}}},
    }));
    let cells: Vec<Cell> = projectors(9).into_iter().take(9).collect();
    let out = eval_points(&g, &cells, 1.);
    assert!(out[0].1.at[1].abs() < 1e-12 && out[8].1.at[1].abs() < 1e-12);
    assert!((out[4].1.at[1] - 0.5).abs() < 1e-12);
    assert!(out[0].1.rgb[0] < 1e-9 && out[8].1.rgb[0] < 1e-9);
    assert!((out[4].1.rgb[0] - 1.).abs() < 1e-9);
}

#[test]
fn ring_with_order_runs_gradient_around_pentagon() {
    let g = graph(json!({
        "s": {"kind": "split"},
        "ord": {"kind": "space", "settings": {"kind": "order"}, "inputs": {"points": {"node": "s"}}},
        "col": {"kind": "curve", "settings": {"kind": "color"}, "inputs": {
            "x": {"node": "ord"},
            "gradient": {"stops": [{"t": 0, "color": [1, 0, 0]}, {"t": 1, "color": [0, 0, 1]}]}
        }},
        "laser1": {"kind": "laser", "settings": {"shape": "ring", "draw": "loop"},
                   "inputs": {"count": 5, "color": {"node": "col"}}},
    }));
    let cells: Vec<Cell> = projectors(5).into_iter().take(5).collect();
    let out = eval_points(&g, &cells, 1.);
    for (_, p) in &out {
        assert!((p.at[0].hypot(p.at[1]) - 1.).abs() < 1e-12, "{p:?}");
    }
    assert!(out[0].1.rgb[0] > out[4].1.rgb[0]);
    assert!(out[0].1.rgb[2] < out[4].1.rgb[2]);
}

#[test]
fn size_zero_uses_raw_x_y_coordinates() {
    let g = graph(json!({
        "t": {"kind": "time"},
        "move": {"kind": "curve", "inputs": {"x": {"node": "t"}, "low": -0.8, "high": 0.8}},
        "laser1": {"kind": "laser", "inputs": {"count": 4, "size": 0, "x": {"node": "move"}, "y": 0.25}},
    }));
    let cells: Vec<Cell> = projectors(4).into_iter().take(4).collect();
    let out = eval_points(&g, &cells, 2.);
    assert!(out
        .iter()
        .all(|(_, p)| p.at[0].abs() < 1e-9 && (p.at[1] - 0.25).abs() < 1e-9));
}

#[test]
fn shuffled_split_mask_lights_exact_beam_share() {
    let g = graph(json!({
        "t": {"kind": "time", "inputs": {"every": 1}},
        "sp": {"kind": "split"},
        "sh": {"kind": "shuffle", "inputs": {"points": {"node": "sp"}, "time": {"node": "t"}}},
        "rk": {"kind": "space", "settings": {"kind": "order"}, "inputs": {"points": {"node": "sh"}}},
        "pick": {"kind": "mask", "inputs": {"x": {"node": "rk"}, "end": 0.25}},
        "laser1": {"kind": "laser", "inputs": {"count": 16, "brightness": {"node": "pick"}}},
    }));
    let cells: Vec<Cell> = projectors(16).into_iter().take(16).collect();
    let mut sets = std::collections::BTreeSet::new();
    for beat in [0.1, 1.1, 2.1, 3.1] {
        let lit: Vec<usize> = eval_points(&g, &cells, beat)
            .iter()
            .enumerate()
            .filter(|(_, (_, p))| p.rgb[0] > 0.5)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(lit.len(), 4, "beat {beat}: {lit:?}");
        sets.insert(lit);
    }
    assert!(sets.len() > 1, "shuffle never changed: {sets:?}");
}

#[test]
fn count_must_be_whole_number_up_to_64_and_not_wired() {
    let err = |nodes: Value| graph(nodes).check().unwrap_err().0;
    assert_eq!(
        err(json!({"laser1": {"kind": "laser", "inputs": {"count": 2.5}}})),
        "laser1.count: expected a whole number; got 2.5. Example: count=16"
    );
    assert!(
        err(json!({"laser1": {"kind": "laser", "inputs": {"count": 70}}}))
            .starts_with("laser1.count: expected points between 1 and 64; got 70")
    );
    assert!(err(json!({
        "t": {"kind": "time"},
        "c": {"kind": "curve", "inputs": {"x": {"node": "t"}, "low": 1, "high": 8}},
        "laser1": {"kind": "laser", "inputs": {"count": {"node": "c"}}},
    }))
    .starts_with("laser1.count: expected a whole number that stays for the whole clip"));
}
