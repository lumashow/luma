//! A CIE 1931 xy diagram, as lighting desks pick color, over a level strip.
//! The diagram shows every color a light can take, Rec. 2020's triangle,
//! bright; the rest of the spectral horseshoe is faint, and a drag out there
//! keeps to the triangle's edge. sRGB's triangle is drawn for reference: what
//! lies outside it shows on this screen as the nearest color it can.

use std::f32::consts::FRAC_PI_2;

use luma_patterns::color_space::{self, D65, REC2020_PRIMARIES, SRGB_PRIMARIES};
use luma_ui_base::node::{AgentNode, Role};
use luma_ui_base::{Borders as _, glass, instant_paint, radius, rpx};
use rune::{Color, Drag, El, Phase, Pixels, Shape, Tx, canvas_with, col, el};

use super::{Chroma, Light, paint};

pub(crate) const PICKER_WIDTH: f32 = 192.;
const LEVEL_HEIGHT: f32 = 12.;
/// The chromaticities the diagram spans, from 0.
const SPAN: [f64; 2] = [0.75, 0.85];
/// The diagram's image, in pixels across; it is drawn once.
const IMAGE_W: usize = 150;
const MARKER: f32 = 10.;

/// The CIE 1931 2° spectral locus, 380–700 nm.
const LOCUS: [[f64; 2]; 41] = [
    [0.1741, 0.0050],
    [0.1738, 0.0049],
    [0.1733, 0.0048],
    [0.1726, 0.0048],
    [0.1714, 0.0051],
    [0.1689, 0.0069],
    [0.1644, 0.0109],
    [0.1566, 0.0177],
    [0.1440, 0.0297],
    [0.1355, 0.0399],
    [0.1241, 0.0578],
    [0.1096, 0.0868],
    [0.0913, 0.1327],
    [0.0687, 0.2007],
    [0.0454, 0.2950],
    [0.0235, 0.4127],
    [0.0082, 0.5384],
    [0.0039, 0.6548],
    [0.0139, 0.7502],
    [0.0389, 0.8120],
    [0.0743, 0.8338],
    [0.1142, 0.8262],
    [0.1547, 0.8059],
    [0.1929, 0.7816],
    [0.2296, 0.7543],
    [0.2658, 0.7243],
    [0.3016, 0.6923],
    [0.3373, 0.6589],
    [0.3731, 0.6245],
    [0.4441, 0.5547],
    [0.5125, 0.4866],
    [0.5752, 0.4242],
    [0.6270, 0.3725],
    [0.6658, 0.3340],
    [0.6915, 0.3083],
    [0.7079, 0.2920],
    [0.7190, 0.2809],
    [0.7260, 0.2740],
    [0.7300, 0.2700],
    [0.7334, 0.2666],
    [0.7347, 0.2653],
];

fn diagram_height() -> f32 {
    PICKER_WIDTH * (SPAN[1] / SPAN[0]) as f32
}

/// The value is absolute, not a delta, so a drag that
/// outruns the box clamps instead of winding up.
pub(crate) fn drag_fraction(d: &Drag) -> Option<[f32; 2]> {
    if d.w <= 0. || d.h <= 0. {
        return None;
    }
    Some([(d.x / d.w).clamp(0., 1.), (d.y / d.h).clamp(0., 1.)])
}

/// From a chromaticity to a point in a `[w, h]` diagram, and back from
/// fractions of it.
fn on_diagram([x, y]: [f64; 2], [w, h]: [f32; 2]) -> [f32; 2] {
    [(x / SPAN[0]) as f32 * w, (1. - y / SPAN[1]) as f32 * h]
}

fn off_diagram([fx, fy]: [f32; 2]) -> [f64; 2] {
    [f64::from(fx) * SPAN[0], (1. - f64::from(fy)) * SPAN[1]]
}

fn cross(o: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

fn in_triangle(p: [f64; 2], [a, b, c]: [[f64; 2]; 3]) -> bool {
    let (d1, d2, d3) = (cross(a, b, p), cross(b, c, p), cross(c, a, p));
    !((d1 < 0. || d2 < 0. || d3 < 0.) && (d1 > 0. || d2 > 0. || d3 > 0.))
}

fn nearest_on(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
    [a[0] + t * dx, a[1] + t * dy]
}

/// `p`, or the nearest chromaticity a light can take.
fn into_gamut(p: [f64; 2]) -> [f64; 2] {
    if in_triangle(p, REC2020_PRIMARIES) {
        return p;
    }
    let [r, g, b] = REC2020_PRIMARIES;
    [(r, g), (g, b), (b, r)]
        .map(|(a, b)| nearest_on(p, a, b))
        .into_iter()
        .min_by(|a, b| {
            let far = |q: &[f64; 2]| (q[0] - p[0]).hypot(q[1] - p[1]);
            far(a).total_cmp(&far(b))
        })
        .unwrap_or(D65)
}

/// Whether `p` is inside the spectral locus, closed by the line of purples.
fn in_locus(p: [f64; 2]) -> bool {
    let mut inside = false;
    for (i, a) in LOCUS.iter().enumerate() {
        let b = LOCUS[(i + 1) % LOCUS.len()];
        if (a[1] > p[1]) != (b[1] > p[1])
            && p[0] < a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0])
        {
            inside = !inside;
        }
    }
    inside
}

/// Each chromaticity at its brightest, as this screen shows it.
fn diagram() -> Pixels {
    let height = (IMAGE_W as f64 * SPAN[1] / SPAN[0]).round() as usize;
    let mut rgba = vec![0u8; IMAGE_W * height * 4];
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    for row in 0..height {
        for column in 0..IMAGE_W {
            let at = off_diagram([
                (column as f32 + 0.5) / IMAGE_W as f32,
                (row as f32 + 0.5) / height as f32,
            ]);
            let pixel = match color_space::brightest(at) {
                Some(light) if in_triangle(at, REC2020_PRIMARIES) => {
                    let [r, g, b] = Light::opaque(light).display_srgb();
                    [byte(r), byte(g), byte(b), 255]
                }
                _ if in_locus(at) => [255, 255, 255, 16],
                _ => [0; 4],
            };
            let i = (row * IMAGE_W + column) * 4;
            rgba[i..i + 4].copy_from_slice(&pixel);
        }
    }
    Pixels::from_rgba(IMAGE_W as u32, height as u32, rgba)
}

thread_local! {
    static DIAGRAM: Pixels = diagram();
}

pub fn luma_xy_picker<S: 'static>(
    id: impl Into<String>,
    chroma: Chroma,
    on_change: impl Fn(&mut S, Chroma, &mut Tx) + Clone + 'static,
) -> El {
    let id = id.into();
    instant_paint(col())
        .gap(rpx(6.))
        .child(chromaticity(&id, chroma, on_change.clone()))
        .child(level_strip(&id, chroma, on_change))
}

fn outline(points: impl IntoIterator<Item = [f64; 2]>, size: [f32; 2]) -> Vec<[f32; 2]> {
    let mut line: Vec<[f32; 2]> = points.into_iter().map(|p| on_diagram(p, size)).collect();
    line.extend(line.first().copied());
    line
}

fn chromaticity<S: 'static>(
    id: &str,
    chroma: Chroma,
    on_change: impl Fn(&mut S, Chroma, &mut Tx) + 'static,
) -> El {
    let (w, h) = (rpx(PICKER_WIDTH), rpx(diagram_height()));
    let lines = canvas_with(|size, _| {
        let [x, y] = on_diagram(D65, size);
        Shape::new()
            .stroke(outline(LOCUS, size), 1., glass::hairline(0.22))
            .stroke(outline(SRGB_PRIMARIES, size), 1., glass::hairline(0.18))
            .stroke(outline(REC2020_PRIMARIES, size), 1., glass::hairline(0.55))
            .rect([x - 1.5, y - 1.5, 3., 3.], glass::hairline(0.7))
    })
    .absolute(0., 0.)
    .w_full()
    .h_full();
    let [mx, my] = on_diagram(chroma.xy, [w, h]);
    let ring = rpx(MARKER);
    el().key(format!("{id}:xy"))
        .size(w, h)
        .radius(rpx(radius::CONTROL))
        .fill(glass::ink(0.02))
        .child(
            el().absolute(0., 0.)
                .w_full()
                .h_full()
                .pixels(&DIAGRAM.with(Pixels::clone)),
        )
        .child(lines)
        .child(
            el().size(ring, ring)
                .absolute(mx - ring / 2., my - ring / 2.)
                .radius(ring / 2.)
                .border_all(2., Color::WHITE)
                .shadow(0., 1., glass::scrim(0.6)),
        )
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            if !matches!(d.phase, Phase::Down | Phase::Move) {
                return;
            }
            if let Some(at) = drag_fraction(d) {
                let xy = into_gamut(off_diagram(at));
                on_change(s, Chroma { xy, ..chroma }, tx);
            }
        })
        .agent_node(Role::Slider, format!("{id}:xy"))
}

fn level_strip<S: 'static>(
    id: &str,
    chroma: Chroma,
    on_change: impl Fn(&mut S, Chroma, &mut Tx) + 'static,
) -> El {
    // Stops along the level, so the strip steps as the level does.
    let stops: Vec<(f32, Color)> = (0..=4)
        .map(|i| {
            let level = i as f32 / 4.;
            (level, paint(Chroma { level, ..chroma }.light(), 1.))
        })
        .collect();
    let (w, h) = (rpx(PICKER_WIDTH), rpx(LEVEL_HEIGHT));
    el().key(format!("{id}:level"))
        .size(w, h)
        .radius(rpx(radius::CONTROL))
        .linear_gradient(FRAC_PI_2, stops)
        .border_all(1., glass::hairline(0.10))
        .child(
            el().size(rpx(2.), h)
                .absolute(chroma.level.clamp(0., 1.) * w - rpx(1.), 0.)
                .radius(rpx(1.))
                .fill(Color::WHITE),
        )
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            if !matches!(d.phase, Phase::Down | Phase::Move) {
                return;
            }
            if let Some([x, _]) = drag_fraction(d) {
                on_change(s, Chroma { level: x, ..chroma }, tx);
            }
        })
        .agent_node(Role::Slider, format!("{id}:level"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drag_out_of_the_gamut_keeps_to_its_edge() {
        let [r, g, _] = REC2020_PRIMARIES;
        // Past the red–green edge, toward spectral yellow.
        let at = into_gamut([0.5, 0.55]);
        let on = nearest_on(at, r, g);
        assert!(
            (on[0] - at[0]).hypot(on[1] - at[1]) < 1e-9,
            "{at:?} is off the red–green edge"
        );
        assert!(color_space::brightest(at).is_some());
        assert_eq!(into_gamut(D65), D65);
    }

    #[test]
    fn the_locus_holds_white_and_not_the_corners() {
        assert!(in_locus(D65));
        // Rec. 2020's primaries are spectral, on the locus: just inside them
        // is inside it.
        for [x, y] in REC2020_PRIMARIES {
            let inside = [x + (D65[0] - x) * 0.05, y + (D65[1] - y) * 0.05];
            assert!(in_locus(inside), "{inside:?}");
        }
        assert!(!in_locus([0.7, 0.7]) && !in_locus([0.02, 0.02]));
    }

    #[test]
    fn the_diagram_maps_back() {
        let size = [PICKER_WIDTH, diagram_height()];
        let [x, y] = on_diagram(D65, size);
        let back = off_diagram([x / size[0], y / size[1]]);
        assert!((back[0] - D65[0]).abs() < 1e-6 && (back[1] - D65[1]).abs() < 1e-6);
    }
}
