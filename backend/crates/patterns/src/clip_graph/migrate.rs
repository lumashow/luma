use crate::{Error, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};

const V4: u32 = 4;

/// A v3 `laser` clip with multiple
/// `figure` nodes splits into one v4 `laser` graph per figure (meant to be
/// stacked with `add`).
pub fn v3_to_v4(raw: &Value) -> Result<Vec<Value>> {
    let Some(obj) = raw.as_object() else {
        return Err(Error("graph: expected a JSON object".into()));
    };
    let version = obj.get("version").and_then(Value::as_u64).unwrap_or(0);
    if version == u64::from(V4) {
        return Ok(vec![raw.clone()]);
    }
    let Some(nodes) = obj.get("nodes").and_then(Value::as_object) else {
        return Err(Error("graph: expected nodes".into()));
    };

    if let Some((laser_id, laser_node)) = nodes
        .iter()
        .find(|(_, n)| n.get("kind").and_then(Value::as_str) == Some("laser"))
    {
        if laser_node
            .get("inputs")
            .and_then(|i| i.get("figures"))
            .is_some()
        {
            return migrate_laser_clip(nodes, laser_id, laser_node);
        }
    }

    let mut nodes = nodes.clone();
    migrate_common(&mut nodes)?;
    dedup_pure_nodes(&mut nodes);
    Ok(vec![json!({
        "version": V4,
        "nodes": nodes,
    })])
}

pub fn v3_to_v4_single(raw: &Value) -> Result<Value> {
    v3_to_v4(raw)?
        .into_iter()
        .next()
        .ok_or_else(|| Error("migration produced no graph".into()))
}

fn rename_reserved_ids(nodes: &mut Map<String, Value>) {
    let bad: Vec<String> = nodes
        .keys()
        .filter(|id| super::is_reserved(id))
        .cloned()
        .collect();
    if bad.is_empty() {
        return;
    }
    let mut renames = HashMap::new();
    for old in bad {
        let mut n = 1usize;
        let new_id = loop {
            let candidate = format!("{old}_{n}");
            if !nodes.contains_key(&candidate) && !renames.values().any(|v| v == &candidate) {
                break candidate;
            }
            n += 1;
        };
        if let Some(node) = nodes.remove(&old) {
            nodes.insert(new_id.clone(), node);
        }
        renames.insert(old, new_id);
    }
    for node in nodes.values_mut() {
        if let Some(inputs) = node.get_mut("inputs").and_then(Value::as_object_mut) {
            for val in inputs.values_mut() {
                rewrite_wires(val, &renames);
            }
        }
    }
}

fn rewrite_wires(val: &mut Value, renames: &HashMap<String, String>) {
    match val {
        Value::Object(map) => {
            if map.len() == 1 {
                if let Some(target) = map.get("node").and_then(Value::as_str) {
                    if let Some(new_id) = renames.get(target) {
                        map.insert("node".into(), json!(new_id));
                    }
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                rewrite_wires(item, renames);
            }
        }
        _ => {}
    }
}

fn migrate_common(nodes: &mut Map<String, Value>) -> Result<()> {
    rename_reserved_ids(nodes);

    for node in nodes.values_mut() {
        let kind = node
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(inputs) = node.get_mut("inputs").and_then(Value::as_object_mut) {
            if let Some(heads) = inputs.remove("heads") {
                inputs.insert("points".into(), heads);
            }
            if kind == "aim" {
                if let Some(point) = inputs.remove("point") {
                    inputs.insert("target".into(), point);
                }
            }
        }
        if kind == "aim" {
            if let Some(settings) = node.get_mut("settings").and_then(Value::as_object_mut) {
                if settings.get("base").and_then(Value::as_str) == Some("point") {
                    settings.insert("base".into(), json!("target"));
                }
            }
        }
    }

    let strobe_ids: Vec<String> = nodes
        .iter()
        .filter(|(_, n)| n.get("kind").and_then(Value::as_str) == Some("strobe"))
        .map(|(id, _)| id.clone())
        .collect();
    for sid in strobe_ids {
        let rate_input = nodes
            .get_mut(&sid)
            .and_then(|n| n.get_mut("inputs"))
            .and_then(Value::as_object_mut)
            .and_then(|i| i.remove("rate"));
        if let Some(rate) = rate_input {
            let hz = scale_strobe_rate(nodes, &sid, rate);
            if let Some(inputs) = nodes
                .get_mut(&sid)
                .and_then(|n| n.get_mut("inputs"))
                .and_then(Value::as_object_mut)
            {
                inputs.insert("hz".into(), hz);
            }
        }
    }

    let curve_ids: Vec<String> = nodes
        .iter()
        .filter(|(_, n)| n.get("kind").and_then(Value::as_str) == Some("curve"))
        .map(|(id, _)| id.clone())
        .collect();
    for cid in curve_ids {
        convert_jump_curve(nodes, &cid);
    }

    Ok(())
}

fn scale_strobe_rate(nodes: &mut Map<String, Value>, strobe_id: &str, rate: Value) -> Value {
    let factor = super::MAX_STROBE_HZ;
    if let Some(num) = rate.as_f64() {
        return json!((num * factor).clamp(0., factor));
    }
    if let Some(src) = rate.get("node").and_then(Value::as_str).map(str::to_string) {
        let readers = count_readers(nodes, &src);
        let is_num_curve = nodes.get(&src).is_some_and(|n| {
            n.get("kind").and_then(Value::as_str) == Some("curve")
                && n.get("settings")
                    .and_then(|s| s.get("kind"))
                    .and_then(Value::as_str)
                    .unwrap_or("number")
                    == "number"
        });
        if is_num_curve {
            let can_scale = nodes
                .get(&src)
                .and_then(|n| n.get("inputs"))
                .and_then(Value::as_object)
                .is_some_and(|i| {
                    i.get("low").is_none_or(Value::is_f64)
                        && i.get("high").is_none_or(Value::is_f64)
                });
            if can_scale {
                // `"rate"` was already removed from `strobe.inputs`, so `readers == 0`
                // means `src` fed only this strobe; otherwise clone so units stay separate.
                let target_id = if readers == 0 {
                    src.clone()
                } else {
                    let cloned_id = free_id(nodes, "curve");
                    if let Some(cloned) = nodes.get(&src).cloned() {
                        nodes.insert(cloned_id.clone(), cloned);
                    }
                    cloned_id
                };
                if let Some(inputs) = nodes
                    .get_mut(&target_id)
                    .and_then(|n| n.get_mut("inputs"))
                    .and_then(Value::as_object_mut)
                {
                    let lo = inputs.get("low").and_then(Value::as_f64).unwrap_or(0.);
                    let hi = inputs.get("high").and_then(Value::as_f64).unwrap_or(1.);
                    inputs.insert("low".into(), json!((lo * factor).clamp(0., factor)));
                    inputs.insert("high".into(), json!((hi * factor).clamp(0., factor)));
                }
                return json!({"node": target_id});
            }
        }
        let mid = free_id(nodes, "math");
        nodes.insert(
            mid.clone(),
            json!({
                "kind": "math",
                "settings": {"op": "*"},
                "inputs": {"values": [{"node": src}, factor]}
            }),
        );
        let _ = strobe_id;
        return json!({"node": mid});
    }
    rate
}

fn count_readers(nodes: &Map<String, Value>, target: &str) -> usize {
    let mut n = 0;
    for node in nodes.values() {
        if let Some(inputs) = node.get("inputs").and_then(Value::as_object) {
            for val in inputs.values() {
                if val.get("node").and_then(Value::as_str) == Some(target) {
                    n += 1;
                }
                if let Some(arr) = val.as_array() {
                    for item in arr {
                        if item.get("node").and_then(Value::as_str) == Some(target) {
                            n += 1;
                        }
                    }
                }
            }
        }
    }
    n
}

fn free_id(nodes: &Map<String, Value>, prefix: &str) -> String {
    (1..)
        .map(|n| format!("{prefix}{n}"))
        .find(|id| !nodes.contains_key(id))
        .expect("free node id")
}

#[derive(Clone, Debug)]
struct Pt {
    x: f64,
    v: f64,
    ease: Option<Value>,
}

fn parse_points(shape: &Value) -> Option<Vec<Pt>> {
    let arr = shape.get("points")?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let tup = item.as_array()?;
        let x = tup.first()?.as_f64()?;
        let v = tup.get(1)?.as_f64()?;
        let ease = tup.get(2).cloned();
        out.push(Pt { x, v, ease });
    }
    Some(out)
}

fn format_points(pts: &[Pt]) -> Value {
    let arr: Vec<Value> = pts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let is_last = i + 1 == pts.len();
            match &p.ease {
                Some(ease) if !is_last && ease.as_str() != Some("linear") => {
                    json!([p.x, p.v, ease])
                }
                _ => json!([p.x, p.v]),
            }
        })
        .collect();
    json!({"points": arr})
}

fn has_jump(pts: &[Pt]) -> bool {
    pts.windows(2).any(|w| (w[0].x - w[1].x).abs() < 1e-12)
}

fn is_hold(ease: &Option<Value>) -> bool {
    ease.as_ref().and_then(Value::as_str) == Some("hold")
}

fn as_single_mask(pts: &[Pt]) -> Option<(Option<f64>, Option<f64>, f64, f64)> {
    if pts.len() < 2 {
        return None;
    }
    let mut segs: Vec<(Option<f64>, Option<f64>, f64)> = Vec::new();
    segs.push((None, Some(0.), pts[0].v));
    for i in 0..pts.len() - 1 {
        let (a, b) = (&pts[i], &pts[i + 1]);
        if (a.x - b.x).abs() < 1e-12 {
            continue;
        }
        if (a.v - b.v).abs() > 1e-9 && !is_hold(&a.ease) {
            return None;
        }
        segs.push((Some(a.x), Some(b.x), a.v));
    }
    segs.push((Some(1.), None, pts.last()?.v));

    let mut merged: Vec<(Option<f64>, Option<f64>, f64)> = Vec::new();
    for (s, e, v) in segs {
        if let Some(last) = merged.last_mut() {
            if (last.2 - v).abs() < 1e-9 {
                last.1 = e;
                continue;
            }
        }
        merged.push((s, e, v));
    }

    match merged.as_slice() {
        [(None, Some(b), v0), (Some(_), None, v1)] => {
            if *v0 >= *v1 {
                Some((None, Some(*b), *v1, *v0))
            } else {
                Some((Some(*b), None, *v0, *v1))
            }
        }
        [(None, Some(a), v0), (Some(_), Some(b), v1), (Some(_), None, v2)]
            if (v0 - v2).abs() < 1e-9 =>
        {
            Some((Some(*a), Some(*b), *v0, *v1))
        }
        _ => None,
    }
}

fn convert_jump_curve(nodes: &mut Map<String, Value>, id: &str) {
    let Some(node) = nodes.get(id).cloned() else {
        return;
    };
    let kind = node
        .get("settings")
        .and_then(|s| s.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("number");
    let Some(shape) = node.get("inputs").and_then(|i| i.get("shape")) else {
        return;
    };
    let Some(raw_pts) = parse_points(shape) else {
        return;
    };
    if !has_jump(&raw_pts) {
        return;
    }

    // Drop redundant zero-width duplicate points `(x0 == x1 && v0 == v1)`,
    // keeping the later point (which holds the outgoing segment's ease).
    let mut pts: Vec<Pt> = Vec::with_capacity(raw_pts.len());
    for pt in raw_pts {
        if let Some(prev) = pts.last() {
            if (prev.x - pt.x).abs() < 1e-12 && (prev.v - pt.v).abs() < 1e-12 {
                pts.pop();
            }
        }
        pts.push(pt);
    }
    if !has_jump(&pts) {
        if let Some(inputs) = nodes
            .get_mut(id)
            .and_then(|n| n.get_mut("inputs"))
            .and_then(Value::as_object_mut)
        {
            inputs.insert("shape".into(), format_points(&pts));
        }
        return;
    }

    if kind == "number" {
        if let Some((start, end, v_out, v_in)) = as_single_mask(&pts) {
            if let Some(mask_node) = build_mask_from_curve(&node, start, end, v_out, v_in) {
                nodes.insert(id.to_string(), mask_node);
                return;
            }
        }
    }

    if kind == "number" {
        let low_is_zero = node
            .get("inputs")
            .and_then(|i| i.get("low"))
            .is_none_or(|v| v.as_f64().is_some_and(|n| n.abs() < 1e-12));
        if low_is_zero {
            if let Some((clean_pts, m_start, m_end)) = split_zero_bounded_curve(&pts) {
                let mut inner_curve = node.clone();
                if let Some(inputs) = inner_curve.get_mut("inputs").and_then(Value::as_object_mut) {
                    inputs.insert("shape".into(), format_points(&clean_pts));
                }
                let x_wire = node
                    .get("inputs")
                    .and_then(|i| i.get("x"))
                    .cloned()
                    .unwrap_or(json!(null));
                let curve_id = free_id(nodes, "curve");
                let mask_id = free_id(nodes, "mask");
                let mut mask_inputs = Map::new();
                mask_inputs.insert("x".into(), x_wire);
                if let Some(s) = m_start {
                    mask_inputs.insert("start".into(), json!(s));
                }
                if let Some(e) = m_end {
                    mask_inputs.insert("end".into(), json!(e));
                }
                nodes.insert(curve_id.clone(), inner_curve);
                nodes.insert(
                    mask_id.clone(),
                    json!({
                        "kind": "mask",
                        "inputs": mask_inputs
                    }),
                );
                nodes.insert(
                    id.to_string(),
                    json!({
                        "kind": "math",
                        "settings": {"op": "*"},
                        "inputs": {"values": [{"node": curve_id}, {"node": mask_id}]}
                    }),
                );
                return;
            }
        }
    }

    let cleaned = eliminate_jumps_in_place(&pts);
    if let Some(inputs) = nodes
        .get_mut(id)
        .and_then(|n| n.get_mut("inputs"))
        .and_then(Value::as_object_mut)
    {
        inputs.insert("shape".into(), format_points(&cleaned));
    }
}

fn build_mask_from_curve(
    node: &Value,
    start: Option<f64>,
    end: Option<f64>,
    v_out: f64,
    v_in: f64,
) -> Option<Value> {
    let old_inputs = node.get("inputs")?.as_object()?;
    let x = old_inputs.get("x")?.clone();
    let mut inputs = Map::new();
    inputs.insert("x".into(), x);

    let is_unit_pill =
        start.is_some_and(|s| s.abs() < 1e-12) && end.is_some_and(|e| (e - 1.).abs() < 1e-12);
    if !is_unit_pill {
        if let Some(s) = start {
            inputs.insert("start".into(), json!(s));
        }
        if let Some(e) = end {
            inputs.insert("end".into(), json!(e));
        }
    }

    let old_low = old_inputs.get("low");
    let old_high = old_inputs.get("high");
    match (old_low, old_high) {
        (None | Some(Value::Number(_)), None | Some(Value::Number(_))) => {
            let lo = old_low.and_then(Value::as_f64).unwrap_or(0.);
            let hi = old_high.and_then(Value::as_f64).unwrap_or(1.);
            let out_lo = lo + v_out * (hi - lo);
            let out_hi = lo + v_in * (hi - lo);
            if out_lo.abs() > 1e-12 {
                inputs.insert("low".into(), json!(out_lo));
            }
            if (out_hi - 1.).abs() > 1e-12 {
                inputs.insert("high".into(), json!(out_hi));
            }
        }
        _ if v_out.abs() < 1e-9 && (v_in - 1.).abs() < 1e-9 => {
            if let Some(lo) = old_low {
                inputs.insert("low".into(), lo.clone());
            }
            if let Some(hi) = old_high {
                inputs.insert("high".into(), hi.clone());
            }
        }
        _ if (v_out - 1.).abs() < 1e-9 && v_in.abs() < 1e-9 => {
            if let Some(hi) = old_high {
                inputs.insert("low".into(), hi.clone());
            } else {
                inputs.insert("low".into(), json!(1.));
            }
            if let Some(lo) = old_low {
                inputs.insert("high".into(), lo.clone());
            } else {
                inputs.insert("high".into(), json!(0.));
            }
        }
        _ => return None,
    }

    Some(json!({
        "kind": "mask",
        "inputs": inputs
    }))
}

fn split_zero_bounded_curve(pts: &[Pt]) -> Option<(Vec<Pt>, Option<f64>, Option<f64>)> {
    if pts.len() < 3 {
        return None;
    }
    let mut start_idx = 0usize;
    let mut end_idx = pts.len() - 1;
    let mut m_start: Option<f64> = None;
    let mut m_end: Option<f64> = None;

    if pts[0].v.abs() < 1e-9 {
        if (pts[0].x - pts[1].x).abs() < 1e-12 && pts[1].v.abs() > 1e-9 {
            m_start = Some(0.);
            start_idx = 1;
        } else if pts.len() >= 4
            && pts[1].v.abs() < 1e-9
            && (pts[1].x - pts[2].x).abs() < 1e-12
            && pts[2].v.abs() > 1e-9
        {
            m_start = Some(pts[2].x);
            start_idx = 2;
        }
    }

    if pts[end_idx].v.abs() < 1e-9 && end_idx >= start_idx + 2 {
        if (pts[end_idx].x - pts[end_idx - 1].x).abs() < 1e-12 && pts[end_idx - 1].v.abs() > 1e-9 {
            m_end = Some(1.);
            end_idx -= 1;
        } else if end_idx >= start_idx + 3
            && pts[end_idx - 1].v.abs() < 1e-9
            && (pts[end_idx - 1].x - pts[end_idx - 2].x).abs() < 1e-12
            && pts[end_idx - 2].v.abs() > 1e-9
        {
            m_end = Some(pts[end_idx - 2].x);
            end_idx -= 2;
        }
    }

    if m_start.is_none() && m_end.is_none() {
        return None;
    }

    let mut inner: Vec<Pt> = pts[start_idx..=end_idx].to_vec();
    if inner.is_empty() {
        return None;
    }
    if inner[0].x > 0. {
        let first_v = inner[0].v;
        inner.insert(
            0,
            Pt {
                x: 0.,
                v: first_v,
                ease: None,
            },
        );
    }
    if inner.last()?.x < 1. {
        let last_v = inner.last()?.v;
        if let Some(last) = inner.last_mut() {
            last.ease = None;
        }
        inner.push(Pt {
            x: 1.,
            v: last_v,
            ease: None,
        });
    }
    let cleaned = eliminate_jumps_in_place(&inner);
    Some((cleaned, m_start, m_end))
}

fn eliminate_jumps_in_place(pts: &[Pt]) -> Vec<Pt> {
    let mut out: Vec<Pt> = Vec::with_capacity(pts.len());
    let mut i = 0;
    while i < pts.len() {
        if i + 1 < pts.len() && (pts[i].x - pts[i + 1].x).abs() < 1e-12 {
            let x = pts[i].x;
            if let Some(prev) = out.last_mut() {
                if (prev.v - pts[i].v).abs() < 1e-9 || is_hold(&prev.ease) {
                    prev.ease = Some(json!("hold"));
                    out.push(pts[i + 1].clone());
                    i += 2;
                    continue;
                }
            }
            if x <= 0. {
                out.push(pts[i].clone());
                let mut next = pts[i + 1].clone();
                let limit = pts.get(i + 2).map_or(1., |p| p.x);
                next.x = (1e-4_f64).min(limit * 0.5);
                out.push(next);
            } else if x >= 1. {
                let prev_x = out.last().map_or(0., |p| p.x);
                let mut before = pts[i].clone();
                before.x = (1.0_f64 - 1e-4).max((prev_x + 1.) * 0.5);
                out.push(before);
                out.push(pts[i + 1].clone());
            } else {
                let prev_x = out.last().map_or(0., |p| p.x);
                let mut before = pts[i].clone();
                before.x = (x - 1e-4).max((prev_x + x) * 0.5);
                out.push(before);
                out.push(pts[i + 1].clone());
            }
            i += 2;
        } else {
            out.push(pts[i].clone());
            i += 1;
        }
    }
    if let Some(last) = out.last_mut() {
        last.ease = None;
    }
    for k in 1..out.len() {
        if out[k].x <= out[k - 1].x {
            let next_x = out.get(k + 1).map_or(1., |p| p.x);
            out[k].x = ((out[k - 1].x + next_x) * 0.5).min(1.);
        }
    }
    out
}

fn migrate_laser_clip(
    old_nodes: &Map<String, Value>,
    laser_id: &str,
    laser_node: &Value,
) -> Result<Vec<Value>> {
    let figure_ids: Vec<String> = laser_node
        .get("inputs")
        .and_then(|i| i.get("figures"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.get("node").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if figure_ids.is_empty() {
        return Err(Error("v3 laser node has no figures".into()));
    }
    let alpha = laser_node
        .get("inputs")
        .and_then(|i| i.get("alpha"))
        .cloned();
    let mut out_graphs = Vec::with_capacity(figure_ids.len());

    for fig_id in figure_ids {
        let Some(fig) = old_nodes.get(&fig_id) else {
            continue;
        };
        let mut nodes = old_nodes.clone();
        nodes.retain(|_, n| {
            !matches!(
                n.get("kind").and_then(Value::as_str),
                Some("figure" | "laser")
            )
        });

        let fig_kind = fig
            .get("settings")
            .and_then(|s| s.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("beams");
        let fig_inputs = fig.get("inputs").and_then(Value::as_object);
        let uses_along = old_nodes
            .values()
            .any(|n| n.get("kind").and_then(Value::as_str) == Some("along"));

        let (shape, draw, default_count) = match fig_kind {
            "line" => ("line", "line", if uses_along { 32 } else { 2 }),
            "ring" => ("ring", "loop", 32),
            "polygon" => {
                let sides = fig_inputs
                    .and_then(|i| i.get("sides"))
                    .and_then(Value::as_f64)
                    .map_or(3, |v| v.round().clamp(3., 12.) as usize);
                ("ring", "loop", sides)
            }
            "grid" => ("grid", "beams", 8),
            _ => ("line", "beams", 8),
        };
        let count = if fig_kind == "polygon" {
            default_count
        } else if matches!(fig_kind, "beams" | "grid") {
            fig_inputs
                .and_then(|i| i.get("count"))
                .and_then(Value::as_f64)
                .map_or(default_count, |v| {
                    v.round().clamp(1., super::MAX_ELEMENTS as f64) as usize
                })
        } else {
            default_count
        };

        let along_ids: Vec<String> = nodes
            .iter()
            .filter(|(_, n)| n.get("kind").and_then(Value::as_str) == Some("along"))
            .map(|(id, _)| id.clone())
            .collect();
        for aid in along_ids {
            let sid = free_id(&nodes, "split");
            nodes.insert(
                sid.clone(),
                json!({
                    "kind": "split",
                    "settings": {"by": "fixture"}
                }),
            );
            nodes.insert(
                aid,
                json!({
                    "kind": "space",
                    "settings": {"kind": "order", "wrap": "no"},
                    "inputs": {"points": {"node": sid}}
                }),
            );
        }

        let mut new_inputs = Map::new();
        new_inputs.insert("count".into(), json!(count));
        if let Some(fi) = fig_inputs {
            if let Some(h) = fi.get("heads") {
                new_inputs.insert("points".into(), h.clone());
            }
            let has_x = fi.contains_key("x");
            if let Some(x) = fi.get("x") {
                new_inputs.insert("x".into(), x.clone());
            }
            if let Some(y) = fi.get("y") {
                new_inputs.insert("y".into(), y.clone());
            }
            // In v3, wiring `x` on `beams`/`grid` replaced the home place; setting
            // `size = 0` reproduces exact `(px, py) = (x, y)` parity.
            if matches!(fig_kind, "beams" | "grid") && has_x {
                new_inputs.insert("size".into(), json!(0.));
            } else if let Some(size) = fi.get("size") {
                new_inputs.insert("size".into(), size.clone());
            } else {
                // v3 default size was 0.5 (v4 default is 1.0).
                new_inputs.insert("size".into(), json!(0.5));
            }
            if let Some(rot) = fi.get("rotation") {
                new_inputs.insert("rotation".into(), rot.clone());
            }
            if let Some(color) = fi.get("color") {
                new_inputs.insert("color".into(), color.clone());
            }
        } else {
            new_inputs.insert("size".into(), json!(0.5));
        }
        if let Some(a) = &alpha {
            new_inputs.insert("alpha".into(), a.clone());
        }

        nodes.insert(
            laser_id.to_string(),
            json!({
                "kind": "laser",
                "settings": {"shape": shape, "draw": draw},
                "inputs": new_inputs
            }),
        );

        prune_unreachable(&mut nodes, laser_id);
        migrate_common(&mut nodes)?;
        simplify_v4_laser(&mut nodes, laser_id);
        dedup_pure_nodes(&mut nodes);
        prune_unreachable(&mut nodes, laser_id);
        out_graphs.push(json!({
            "version": V4,
            "nodes": nodes,
        }));
    }

    Ok(out_graphs)
}

fn is_fixture_order_space(nodes: &Map<String, Value>, id: &str) -> bool {
    let Some(n) = nodes.get(id) else {
        return false;
    };
    if n.get("kind").and_then(Value::as_str) != Some("space") {
        return false;
    }
    let st = n.get("settings").and_then(Value::as_object);
    if st.and_then(|s| s.get("kind")).and_then(Value::as_str) != Some("order") {
        return false;
    }
    if st
        .and_then(|s| s.get("wrap"))
        .and_then(Value::as_str)
        .unwrap_or("no")
        != "no"
    {
        return false;
    }
    let Some(inp) = n.get("inputs").and_then(Value::as_object) else {
        return false;
    };
    if inp.len() != 1 {
        return false;
    }
    let Some(pid) = inp
        .get("points")
        .and_then(|v| v.get("node"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    let Some(sp) = nodes.get(pid) else {
        return false;
    };
    sp.get("kind").and_then(Value::as_str) == Some("split")
        && sp
            .get("settings")
            .and_then(|s| s.get("by"))
            .and_then(Value::as_str)
            .unwrap_or("fixture")
            == "fixture"
        && sp
            .get("inputs")
            .and_then(Value::as_object)
            .is_none_or(Map::is_empty)
}

fn linear_fan_curve(nodes: &Map<String, Value>, id: &str) -> Option<(f64, f64)> {
    let n = nodes.get(id)?;
    if n.get("kind").and_then(Value::as_str) != Some("curve") {
        return None;
    }
    if n.get("settings")
        .and_then(|s| s.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("number")
        != "number"
    {
        return None;
    }
    let inp = n.get("inputs")?.as_object()?;
    let x_id = inp.get("x")?.get("node")?.as_str()?;
    if !is_fixture_order_space(nodes, x_id) {
        return None;
    }
    if let Some(shape) = inp.get("shape") {
        let pts = parse_points(shape)?;
        if pts.len() != 2
            || pts[0].x.abs() > 1e-9
            || pts[0].v.abs() > 1e-9
            || (pts[1].x - 1.).abs() > 1e-9
            || (pts[1].v - 1.).abs() > 1e-9
            || pts[0]
                .ease
                .as_ref()
                .is_some_and(|e| e.as_str() != Some("linear"))
        {
            return None;
        }
    }
    let lo = match inp.get("low") {
        None => 0.0,
        Some(v) => v.as_f64()?,
    };
    let hi = match inp.get("high") {
        None => 1.0,
        Some(v) => v.as_f64()?,
    };
    if hi <= lo {
        return None;
    }
    Some(((lo + hi) * 0.5, (hi - lo) * 0.5))
}

fn can_wire_to_size(nodes: &Map<String, Value>, id: &str) -> bool {
    let Some(n) = nodes.get(id) else {
        return false;
    };
    match n.get("kind").and_then(Value::as_str) {
        Some("curve") => {
            if n.get("settings")
                .and_then(|s| s.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("number")
                != "number"
            {
                return false;
            }
            let Some(inp) = n.get("inputs").and_then(Value::as_object) else {
                return false;
            };
            let lo = inp.get("low").map_or(Some(0.0), Value::as_f64);
            let hi = inp.get("high").map_or(Some(1.0), Value::as_f64);
            matches!((lo, hi), (Some(l), Some(h)) if (0.0..=2.0).contains(&l) && (0.0..=2.0).contains(&h))
        }
        Some("mask") => {
            let Some(inp) = n.get("inputs").and_then(Value::as_object) else {
                return false;
            };
            let lo = inp.get("low").map_or(Some(0.0), Value::as_f64);
            let hi = inp.get("high").map_or(Some(1.0), Value::as_f64);
            matches!((lo, hi), (Some(l), Some(h)) if (0.0..=2.0).contains(&l) && (0.0..=2.0).contains(&h))
        }
        _ => false,
    }
}

fn extract_fan_term(nodes: &Map<String, Value>, id: &str) -> Option<(f64, Value)> {
    if let Some((center, half)) = linear_fan_curve(nodes, id) {
        if (0.0..=2.0).contains(&half) && (-1.0..=1.0).contains(&center) {
            return Some((center, json!(half)));
        }
        return None;
    }
    let n = nodes.get(id)?;
    if n.get("kind").and_then(Value::as_str) != Some("math")
        || n.get("settings")
            .and_then(|s| s.get("op"))
            .and_then(Value::as_str)
            .unwrap_or("*")
            != "*"
    {
        return None;
    }
    let vals = n.get("inputs")?.get("values")?.as_array()?;
    if vals.len() != 2 {
        return None;
    }
    for (fi, oi) in [(0, 1), (1, 0)] {
        let Some(fid) = vals[fi].get("node").and_then(Value::as_str) else {
            continue;
        };
        let Some((center, half)) = linear_fan_curve(nodes, fid) else {
            continue;
        };
        if center.abs() > 1e-9 {
            continue;
        }
        if let Some(c) = vals[oi].as_f64() {
            let sz = half * c;
            if (0.0..=2.0).contains(&sz) {
                return Some((0.0, json!(sz)));
            }
        } else if let Some(oid) = vals[oi].get("node").and_then(Value::as_str) {
            if (half - 1.0).abs() < 1e-9 && can_wire_to_size(nodes, oid) {
                return Some((0.0, json!({"node": oid})));
            }
        }
    }
    None
}

/// Collapse v3 `figure(kind="beams")` manual fan math (`slot * spread + jig` with `size = 0`)
/// into idiomatic v4 `laser(size = spread, x = jig)` and upgrade `random(scale <= 0.05)` to `scale = 0`.
fn simplify_v4_laser(nodes: &mut Map<String, Value>, laser_id: &str) {
    // Upgrade tiny-scale v3 laser random hack (`scale <= 0.05`) to true v4 `scale = 0`.
    for node in nodes.values_mut() {
        if node.get("kind").and_then(Value::as_str) == Some("random") {
            if let Some(inp) = node.get_mut("inputs").and_then(Value::as_object_mut) {
                if inp
                    .get("scale")
                    .and_then(Value::as_f64)
                    .is_some_and(|s| s > 0.0 && s <= 0.05)
                {
                    inp.insert("scale".into(), json!(0.0));
                }
            }
        }
    }

    let Some(laser) = nodes.get(laser_id).cloned() else {
        return;
    };
    if laser
        .get("settings")
        .and_then(|s| s.get("shape"))
        .and_then(Value::as_str)
        != Some("line")
    {
        return;
    }
    let Some(inp) = laser.get("inputs").and_then(Value::as_object) else {
        return;
    };
    if inp
        .get("size")
        .and_then(Value::as_f64)
        .is_none_or(|s| s.abs() > 1e-9)
    {
        return;
    }
    let Some(x_id) = inp
        .get("x")
        .and_then(|v| v.get("node"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return;
    };

    if let Some((center, size_val)) = extract_fan_term(nodes, &x_id) {
        if let Some(linp) = nodes
            .get_mut(laser_id)
            .and_then(|n| n.get_mut("inputs"))
            .and_then(Value::as_object_mut)
        {
            if size_val.as_f64().is_some_and(|v| (v - 1.0).abs() < 1e-9) {
                linp.remove("size");
            } else {
                linp.insert("size".into(), size_val);
            }
            if center.abs() < 1e-9 {
                linp.remove("x");
            } else {
                linp.insert("x".into(), json!(center));
            }
        }
        return;
    }

    let Some(x_node) = nodes.get(&x_id).cloned() else {
        return;
    };
    if x_node.get("kind").and_then(Value::as_str) != Some("math")
        || x_node
            .get("settings")
            .and_then(|s| s.get("op"))
            .and_then(Value::as_str)
            != Some("+")
    {
        return;
    }
    let Some(vals) = x_node
        .get("inputs")
        .and_then(|i| i.get("values"))
        .and_then(Value::as_array)
    else {
        return;
    };
    let mut found: Option<(usize, Value)> = None;
    for (idx, item) in vals.iter().enumerate() {
        if let Some(tid) = item.get("node").and_then(Value::as_str) {
            if let Some((center, size_val)) = extract_fan_term(nodes, tid) {
                if center.abs() < 1e-9 {
                    found = Some((idx, size_val));
                    break;
                }
            }
        }
    }
    let Some((fan_idx, size_val)) = found else {
        return;
    };
    let rest: Vec<Value> = vals
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != fan_idx)
        .map(|(_, v)| v.clone())
        .collect();
    let new_x = match rest.as_slice() {
        [] => None,
        [only] => Some(only.clone()),
        _ => {
            let mid = free_id(nodes, "math");
            nodes.insert(
                mid.clone(),
                json!({
                    "kind": "math",
                    "settings": {"op": "+"},
                    "inputs": {"values": rest}
                }),
            );
            Some(json!({"node": mid}))
        }
    };
    if let Some(linp) = nodes
        .get_mut(laser_id)
        .and_then(|n| n.get_mut("inputs"))
        .and_then(Value::as_object_mut)
    {
        if size_val.as_f64().is_some_and(|v| (v - 1.0).abs() < 1e-9) {
            linp.remove("size");
        } else {
            linp.insert("size".into(), size_val);
        }
        match new_x {
            Some(xv) => {
                linp.insert("x".into(), xv);
            }
            None => {
                linp.remove("x");
            }
        }
    }
}

/// Never deduplicates `random` since its noise hash is salted by its node id.
fn dedup_pure_nodes(nodes: &mut Map<String, Value>) {
    loop {
        let mut by_key: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        let mut renames: HashMap<String, String> = HashMap::new();
        for (id, node) in nodes.iter() {
            let Some(kind) = node.get("kind").and_then(Value::as_str) else {
                continue;
            };
            if !matches!(
                kind,
                "time" | "split" | "space" | "mirror" | "group" | "value"
            ) {
                continue;
            }
            let key = serde_json::to_string(&json!({
                "kind": kind,
                "settings": node.get("settings").and_then(Value::as_object).cloned().unwrap_or_default(),
                "inputs": node.get("inputs").and_then(Value::as_object).cloned().unwrap_or_default(),
            }))
            .unwrap_or_default();
            if let Some(canonical) = by_key.get(&key) {
                renames.insert(id.clone(), canonical.clone());
            } else {
                by_key.insert(key, id.clone());
            }
        }
        if renames.is_empty() {
            break;
        }
        for old in renames.keys() {
            nodes.remove(old);
        }
        for node in nodes.values_mut() {
            if let Some(inputs) = node.get_mut("inputs").and_then(Value::as_object_mut) {
                for val in inputs.values_mut() {
                    rewrite_wires(val, &renames);
                }
            }
        }
    }
}

fn prune_unreachable(nodes: &mut Map<String, Value>, root: &str) {
    let mut keep = BTreeSet::from([root.to_string()]);
    let mut stack = vec![root.to_string()];
    let mut wire_map: HashMap<String, Vec<String>> = HashMap::new();
    for (id, node) in nodes.iter() {
        let mut deps = Vec::new();
        if let Some(inputs) = node.get("inputs").and_then(Value::as_object) {
            for val in inputs.values() {
                if let Some(s) = val.get("node").and_then(Value::as_str) {
                    deps.push(s.to_string());
                }
                if let Some(arr) = val.as_array() {
                    for item in arr {
                        if let Some(s) = item.get("node").and_then(Value::as_str) {
                            deps.push(s.to_string());
                        }
                    }
                }
            }
        }
        wire_map.insert(id.clone(), deps);
    }
    while let Some(id) = stack.pop() {
        if let Some(deps) = wire_map.get(&id) {
            for d in deps {
                if keep.insert(d.clone()) {
                    stack.push(d.clone());
                }
            }
        }
    }
    nodes.retain(|id, _| keep.contains(id));
}
