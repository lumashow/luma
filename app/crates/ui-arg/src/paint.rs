use luma_patterns::{Ease, Envelope};
use luma_ui_base::ladder;
use rune::{Color, LineCap, Path, Shape};

/// `[x, y, w, h]` in element points.
pub(crate) type Rect = [f32; 4];

pub(crate) fn at(rect: Rect, p: [f64; 2]) -> [f32; 2] {
    [
        rect[0] + rect[2] * p[0] as f32,
        rect[1] + rect[3] * (1. - p[1]) as f32,
    ]
}

pub(crate) fn envelope(
    shape: Shape,
    rect: Rect,
    value: &Envelope,
    width: f32,
    color: Color,
) -> Shape {
    let at = |p| at(rect, p);
    let mut path = Path::new().move_to(at(value.point(0)));
    for i in 0..value.points.len() - 1 {
        let c = value.controls(i);
        // A jump, two points at one x, is a vertical line whatever its ease.
        if c[0][0] == c[3][0] {
            path = path.line_to(at(c[3]));
            continue;
        }
        path = match value.ease(i) {
            Ease::Linear => path.line_to(at(c[3])),
            Ease::Hold => path.line_to(at([c[3][0], c[0][1]])).line_to(at(c[3])),
            _ => path.cubic_to(at(c[1]), at(c[2]), at(c[3])),
        };
    }
    shape.stroke_path(&path, width, LineCap::Round, color)
}

pub(crate) fn outline(shape: Shape, rect: Rect, color: Color) -> Shape {
    let [x, y, w, h] = rect;
    shape
        .rect([x, y, w, 1.], color)
        .rect([x, y + h - 1., w, 1.], color)
        .rect([x, y + 1., 1., h - 2.], color)
        .rect([x + w - 1., y + 1., 1., h - 2.], color)
}

const MAX_LINES: f64 = 96.;

pub(crate) fn grid(mut shape: Shape, rect: Rect, beats: f64, over_color: bool) -> Shape {
    if !(beats.is_finite() && beats > 0.) {
        return shape;
    }
    let step = if beats <= MAX_LINES {
        1
    } else if beats / 4. <= MAX_LINES {
        4
    } else {
        return shape;
    };
    let alpha = |bar: bool| match (bar, over_color) {
        (true, true) => 0.45,
        (false, true) => 0.2,
        (true, false) => 0.16,
        (false, false) => 0.06,
    };
    let mut beat = step;
    while (beat as f64) < beats {
        let bar = beat % 4 == 0;
        let x = rect[0] + rect[2] * (beat as f64 / beats) as f32;
        shape = shape.rect(
            [x - 0.5, rect[1], 1., rect[3]],
            ladder::foreground_alpha(alpha(bar)),
        );
        beat += step;
    }
    shape
}
