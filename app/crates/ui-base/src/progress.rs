use rune::{Color, El, LineCap, Shape, el};

use crate::{glass, ladder};

pub fn bar(fraction: f32) -> El {
    el().w_full().h(6.).radius(3.).fill(glass::ink(0.08)).child(
        el().h_full()
            .w_frac(fraction.clamp(0.0, 1.0))
            .radius(3.)
            .fill(ladder::foreground()),
    )
}

/// A ring `diameter` across that fills clockwise from twelve o'clock, the
/// direction a reader expects a dial to fill. `track` is the whole circle,
/// drawn at any fraction so an empty ring still reads as one; `fill` covers
/// `fraction` of it.
///
/// Track and fill share one `stroke`: a fill heavier than its track reads as
/// a slider handle. Painted with no tween: a gauge that animated toward its
/// new value would be showing a number that was never true.
pub fn ring(diameter: f32, stroke: f32, fraction: f32, track: Color, fill: Color) -> El {
    let radius = (diameter - stroke) / 2.0;
    let center = [diameter / 2.0, diameter / 2.0];
    let mut shape = Shape::new().stroke_with(
        arc(center, radius, 1.0),
        false,
        stroke,
        LineCap::Butt,
        track,
    );
    if fraction > 0.0 {
        shape = shape.stroke_with(
            arc(center, radius, fraction),
            false,
            stroke,
            LineCap::Butt,
            fill,
        );
    }
    rune::canvas(shape).size(diameter, diameter)
}

/// Enough that the polyline's corners fall below a physical pixel at the
/// diameters a ring is drawn at.
const SEGMENTS: usize = 48;

/// Points along `turns` of a circle from twelve o'clock, clockwise.
fn arc(center: [f32; 2], radius: f32, turns: f32) -> Vec<[f32; 2]> {
    let turns = turns.clamp(0.0, 1.0);
    // At least one segment, so a fraction too small to round to a segment
    // still paints a mark rather than vanishing.
    let steps = ((SEGMENTS as f32 * turns).ceil() as usize).max(1);
    (0..=steps)
        .map(|step| {
            let theta = std::f32::consts::TAU * turns * (step as f32 / steps as f32)
                - std::f32::consts::FRAC_PI_2;
            [
                center[0] + radius * theta.cos(),
                center[1] + radius * theta.sin(),
            ]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A gauge that vanished at 1% would be indistinguishable from a gauge
    /// that had no reading at all.
    #[test]
    fn the_arc_starts_at_the_top_and_never_collapses_to_nothing() {
        let center = [0.0, 0.0];
        let quarter = arc(center, 10.0, 0.25);
        let first = quarter.first().expect("an arc has a start");
        assert!(first[0].abs() < 0.001, "starts on the vertical");
        assert!(first[1] < 0.0, "starts above the centre");
        let last = quarter.last().expect("an arc has an end");
        assert!(last[0] > 0.0, "a quarter turn ends to the right");
        assert!(arc(center, 10.0, 0.0001).len() >= 2, "still a line");
    }
}
