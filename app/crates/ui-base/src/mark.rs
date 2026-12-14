//! The app icon is an **L made of light**: a fan of beams leaving one bright
//! point, the longest reaching up for the stem and the widest lying right for
//! the foot. That description is the whole drawing, so the mark is a handful of
//! triangles sharing an apex — which is why it is painted here instead of
//! shipped as an asset. A raster icon would need an asset source registered in
//! three binaries and would still be the wrong thing: the shipped icon is a
//! coloured squircle, and a screen wants the bare mark on its own ground.
//!
//! The beams differ in *alpha*, not in hue, so the
//! mark reads on any plane the ladder can produce.

use std::sync::LazyLock;

use rune::{Color, El, Icon, Shape, canvas};

use crate::icons;

/// One beam: where it points, how far it reaches, and how wide it opens —
/// polar because that is what a fan is. Lengths and angles are fractions of the
/// mark's box, so the whole figure scales with one number.
struct Beam {
    /// Degrees clockwise from the +x axis (y grows downward), so negative is up.
    angle: f32,
    /// Reach from the apex, as a fraction of the box's edge.
    length: f32,
    /// Half-opening, in degrees.
    spread: f32,
    alpha: f32,
}

/// Where every beam starts, as a fraction of the box. Low and left: the corner
/// of the L is the light, and everything else is what it throws.
const APEX: (f32, f32) = (0.14, 0.84);

/// The stem and the foot carry the letter; the three between them
/// are the fan that makes it light rather than type.
const BEAMS: &[Beam] = &[
    Beam {
        angle: -74.0,
        length: 0.84,
        spread: 4.2,
        alpha: 1.00,
    },
    Beam {
        angle: -56.0,
        length: 0.42,
        spread: 2.8,
        alpha: 0.34,
    },
    Beam {
        angle: -38.0,
        length: 0.52,
        spread: 2.6,
        alpha: 0.28,
    },
    Beam {
        angle: -18.0,
        length: 0.44,
        spread: 2.4,
        alpha: 0.24,
    },
    Beam {
        angle: 0.0,
        length: 0.86,
        spread: 4.8,
        alpha: 0.95,
    },
];

/// `edge` is in points.
#[must_use]
pub fn luma(edge: f32) -> El {
    let mut shape = Shape::new();
    let apex = [APEX.0 * edge, APEX.1 * edge];
    for beam in BEAMS {
        let mut points = vec![apex];
        for edge_angle in [beam.angle - beam.spread, beam.angle + beam.spread] {
            let (sin, cos) = edge_angle.to_radians().sin_cos();
            points.push([
                apex[0] + cos * beam.length * edge,
                apex[1] + sin * beam.length * edge,
            ]);
        }
        shape = shape.fill(points, Color::WHITE.alpha(beam.alpha));
    }
    canvas(shape).size(edge, edge)
}

static LIT: LazyLock<Icon> =
    LazyLock::new(|| icons::load("luma/mark", include_str!("../assets/luma/mark.svg")));

/// The asset is white on transparent, and its gradients, opacities and blurs differ only in
/// alpha, so drawn as one colour's silhouette it keeps all of it: `.color(c)`
/// on the element is the whole tint, and its alpha the mark's strength. The
/// viewBox is trimmed to the drawing, so the box centres the mark itself
/// rather than an empty canvas around it.
#[must_use]
pub fn lit(width: f32) -> El {
    rune::icon(&LIT, width)
        .icon_one_color()
        .size(width, width * LIT_ASPECT)
}

/// Height over width of the trimmed viewBox (644 × 552).
const LIT_ASPECT: f32 = 552.0 / 644.0;
