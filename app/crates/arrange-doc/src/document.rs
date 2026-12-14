use std::sync::Arc;

use luma_lib::models::beat_grid::BeatGrid;
use luma_patterns as p;
use luma_ui_base::ladder;

use crate::{Clip, assign_rows};

/// Storage does not give floats back bit for bit: a beat comes back with 15
/// significant digits, an envelope handle one ulp off. Exact equality would
/// call every stored copy changed, and each sync event would reinstall the
/// score, rebuilding every preview and dropping the undo history.
pub fn same_document(ours: &p::Score, stored: &p::Score) -> bool {
    ours == stored
        || match (serde_json::to_value(ours), serde_json::to_value(stored)) {
            (Ok(a), Ok(b)) => close(&a, &b),
            _ => false,
        }
}

pub fn close(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => match (a.as_f64(), b.as_f64()) {
            (Some(x), Some(y)) if a.is_f64() || b.is_f64() => {
                (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.)
            }
            _ => a == b,
        },
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| close(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| close(a, b)))
        }
        _ => a == b,
    }
}

pub fn resolve_document(score: &p::Score, beats: Option<&BeatGrid>) -> Result<Vec<Clip>, String> {
    if score.clips.is_empty() {
        return Ok(Vec::new());
    }
    let clock = beats
        .ok_or("Waiting for the track's beat grid")?
        .timeline()
        .map_err(|error| error.to_string())?;
    let mut clips = score
        .clips
        .iter()
        .map(|(id, clip)| {
            let mut resolved = Clip {
                id: id.as_str().into(),
                output: "".into(),
                label: "".into(),
                summary: "".into(),
                color: ladder::pattern(""),
                start: clock
                    .seconds_at(clip.start)
                    .map_err(|error| error.to_string())?,
                end: clock
                    .seconds_at(clip.start + clip.duration)
                    .map_err(|error| error.to_string())?,
                row: 0,
                z: clip.z_index,
                blend: clip.blend_mode,
                core: Some(Arc::new(clip.clone())),
            };
            resolved.refresh();
            Ok(resolved)
        })
        .collect::<Result<Vec<_>, String>>()?;
    assign_rows(&mut clips);
    Ok(clips)
}

#[cfg(test)]
mod tests {
    use super::{p, same_document};

    /// A clip as the editor wrote it, from a session that blinked.
    const CLIP: &str = r#"{"name": "Chase", "start": 73.0, "duration": 0.99988652, "seed": 1029648076447695423, "selection": {"all": true}, "z_index": 1, "blend_mode": "replace", "graph": {"version": 2, "nodes": {"time1": {"kind": "time"}, "curve1": {"kind": "curve", "settings": {"kind": "number"}, "inputs": {"x": {"node": "time1"}, "shape": {"points": [[0.0, 0.0, [0.4920748472213745, 0.0070618391036987305, 0.4920748472213745, 0.9999237060546875]], [1.0, 1.0]]}}}, "color1": {"kind": "color", "inputs": {"color": [0.38823529411764707, 0.38823529411764707, 0.38823529411764707], "brightness": {"node": "curve1"}}}}}}"#;

    fn score(clip: serde_json::Value) -> p::Score {
        serde_json::from_value(serde_json::json!({
            "clips": { "c": clip }
        }))
        .unwrap()
    }

    #[test]
    fn storage_float_noise_is_the_same_document() {
        let ours: serde_json::Value = serde_json::from_str(CLIP).unwrap();
        let mut stored = ours.clone();
        // What storage handed back: one ulp on a handle, a last digit on a beat.
        stored["graph"]["nodes"]["curve1"]["inputs"]["shape"]["points"][0][2][3] =
            serde_json::json!(0.9999237060546876);
        stored["duration"] = serde_json::json!(ours["duration"].as_f64().unwrap() + 1e-15);
        assert!(same_document(&score(ours.clone()), &score(stored)));

        let mut moved = ours.clone();
        moved["start"] = serde_json::json!(73.5);
        assert!(!same_document(&score(ours), &score(moved)));
    }
}
