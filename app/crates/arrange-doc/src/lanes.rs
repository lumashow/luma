use crate::{Clip, ClipId};

/// Each row plays over the ones above it. The empty insertion lane is the row
/// after the last.
pub fn assign_rows(clips: &mut [Clip]) {
    let mut zs: Vec<i64> = clips.iter().map(|clip| clip.z).collect();
    zs.sort_unstable();
    zs.dedup();
    for clip in clips {
        clip.row = zs.partition_point(|&z| z < clip.z);
    }
}

/// Seconds are derived from stored beats, and that round trip is not bit
/// exact.
const TOUCH: f64 = 1e-6;

/// Deliberately smaller than what a hand at the edge of a clip is held to.
pub const MIN_CLIP: f64 = 0.05;

/// Each placed clip cuts away the part of every other clip in its layer that
/// it covers, so layers never overlap.
pub fn settle(clips: &[Clip], placed: &[ClipId], kept: &[ClipId]) -> Option<Vec<Clip>> {
    let mut order: Vec<&Clip> = clips
        .iter()
        .filter(|clip| placed.contains(&clip.id))
        .collect();
    order.sort_by(|a, b| a.start.total_cmp(&b.start));
    let order: Vec<ClipId> = order.into_iter().map(|clip| clip.id.clone()).collect();
    let mut out = clips.to_vec();
    let mut changed = false;
    for (index, id) in order.iter().enumerate() {
        // An earlier placed clip may have covered this one whole.
        let Some(clip) = out.iter().find(|clip| &clip.id == id) else {
            continue;
        };
        let (z, from, to) = (clip.z, clip.start, clip.end);
        let done = &order[..=index];
        let cut = |other: &Clip| {
            other.z == z
                && other.start < to - TOUCH
                && from < other.end - TOUCH
                && !done.contains(&other.id)
                && !kept.contains(&other.id)
        };
        if out.iter().any(cut) {
            out = clear_region(&out, (from, to), cut);
            changed = true;
        }
    }
    changed.then_some(out)
}

pub fn z_ladder(clips: &[Clip]) -> Vec<i64> {
    let mut layers = vec![0; clips.iter().map(|clip| clip.row + 1).max().unwrap_or(0)];
    for clip in clips {
        layers[clip.row] = clip.z;
    }
    layers
}

/// Minting a z off either end is what lets a clip be dragged into a lane that
/// does not exist yet, and it is why lane moves need no create-a-layer command
/// of their own.
pub fn row_to_z(layers: &[i64], row: i32) -> i64 {
    let Some((&first, &last)) = layers.first().zip(layers.last()) else {
        return 0;
    };
    if row < 0 {
        return first + i64::from(row);
    }
    match layers.get(row as usize) {
        Some(z) => *z,
        None => last + (i64::from(row) - (layers.len() as i64 - 1)),
    }
}

/// One function rather than a plan-then-apply pair, because no caller inspects
/// the plan. A remnant shorter than [`MIN_CLIP`] is dropped instead of being
/// left as a sliver nothing can grab.
pub fn clear_region(clips: &[Clip], span: (f64, f64), hit: impl Fn(&Clip) -> bool) -> Vec<Clip> {
    let (from, to) = span;
    let mut out = Vec::with_capacity(clips.len());
    for clip in clips {
        let touched = hit(clip) && clip.start < to && clip.end > from;
        if !touched {
            out.push(clip.clone());
            continue;
        }
        let (left, right) = (from - clip.start, clip.end - to);
        if left >= MIN_CLIP {
            let mut head = clip.clone();
            head.end = from;
            out.push(head);
        }
        if right >= MIN_CLIP {
            // The tail keeps the original id when the head did not take it, so
            // a clip merely trimmed at its start stays the same clip.
            let mut tail = if left >= MIN_CLIP {
                clip.copy(to, clip.end, clip.z)
            } else {
                clip.clone()
            };
            tail.start = to;
            out.push(tail);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_patterns::BlendMode;

    fn clip(id: &str, start: f64, end: f64, z: i64) -> Clip {
        Clip {
            id: id.into(),
            output: "color".into(),
            label: id.into(),
            summary: "".into(),
            color: luma_ui_base::ladder::pattern("test"),
            start,
            end,
            row: 0,
            z,
            blend: BlendMode::Replace,
            core: None,
        }
    }

    fn spans(clips: &[Clip]) -> Vec<(&str, f64, f64, i64)> {
        let mut spans: Vec<_> = clips
            .iter()
            .map(|c| (c.id.as_ref(), c.start, c.end, c.z))
            .collect();
        spans.sort_by(|a, b| a.3.cmp(&b.3).then(a.1.total_cmp(&b.1)));
        spans
    }

    #[test]
    fn layers_read_down_the_screen_in_the_order_they_play() {
        let mut clips = vec![
            clip("bed", 0., 10., 0),
            clip("accent", 1., 3., 4),
            clip("next", 3., 5., 4),
            clip("top", 0., 10., 7),
        ];
        assign_rows(&mut clips);
        let rows: Vec<usize> = clips.iter().map(|c| c.row).collect();
        assert_eq!(rows, vec![0, 1, 1, 2]);
    }

    #[test]
    fn a_placed_clip_trims_splits_and_removes_what_it_covers() {
        let clips = vec![
            clip("placed", 2., 6., 0),
            clip("before", 0., 3., 0),
            clip("around", 1., 8., 0),
            clip("inside", 3., 4., 0),
            clip("other layer", 2., 6., 1),
        ];
        let settled = settle(&clips, &["placed".into()], &[]).unwrap();
        let mut spans = spans(&settled);
        let tail = spans.iter().position(|s| s.1 == 6.).unwrap();
        assert!(clips.iter().all(|clip| &*clip.id != spans[tail].0));
        spans.remove(tail);
        assert_eq!(
            spans,
            vec![
                ("before", 0., 2., 0),
                ("around", 1., 2., 0),
                ("placed", 2., 6., 0),
                ("other layer", 2., 6., 1),
            ]
        );
    }

    #[test]
    fn a_clip_that_only_touches_another_cuts_nothing() {
        // The end comes back from a beat round trip a hair past the start.
        let clips = vec![clip("a", 0., 2.000_000_000_001, 0), clip("b", 2., 4., 0)];
        assert!(settle(&clips, &["b".into()], &[]).is_none());
        assert!(settle(&clips, &["a".into()], &[]).is_none());
    }

    #[test]
    fn kept_clips_are_not_cut() {
        let clips = vec![clip("a", 0., 4., 0), clip("b", 2., 6., 0)];
        assert!(settle(&clips, &["b".into()], &["a".into()]).is_none());
    }

    #[test]
    fn the_earlier_of_two_placed_clips_wins() {
        let clips = vec![clip("a", 0., 4., 0), clip("b", 2., 6., 0)];
        let settled = settle(&clips, &["b".into(), "a".into()], &[]).unwrap();
        assert_eq!(spans(&settled), vec![("a", 0., 4., 0), ("b", 4., 6., 0)]);
    }
}
