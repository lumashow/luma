use std::sync::Arc;

use luma_lib::models::patterns::{AimCurves, AnnotationPreview};
use luma_ui_base::ladder;
use rune::{El, ImageFilter, Pixels, Shape, canvas_with, el};

/// It lets the beat grid, painted first, read through both the flat fill and
/// the heatmap.
pub const BODY_ALPHA: f32 = 0.75;

/// Cheap to clone.
#[derive(Clone)]
pub enum Preview {
    /// The grid at [`BODY_ALPHA`] and opaque, so selecting a clip picks an
    /// image instead of making one.
    Heatmap {
        body: Pixels,
        opaque: Pixels,
    },
    Aim(Arc<AimCurves>),
}

impl Preview {
    /// A heatmap that is not `width * height` of RGBA is a seam drift this
    /// painter cannot draw, and skipping it leaves the flat fill, which is
    /// already what a missing preview means.
    pub fn decode(row: AnnotationPreview) -> Option<Self> {
        if let Some(curves) = row.aim {
            return Some(Self::Aim(Arc::new(curves)));
        }
        if row.width == 0
            || row.height == 0
            || row.pixels.len() != (row.width * row.height * 4) as usize
        {
            return None;
        }
        let mut body = row.pixels.clone();
        for pixel in body.chunks_exact_mut(4) {
            pixel[3] = (f32::from(pixel[3]) * BODY_ALPHA) as u8;
        }
        Some(Self::Heatmap {
            body: Pixels::from_rgba(row.width, row.height, body),
            opaque: Pixels::from_rgba(row.width, row.height, row.pixels),
        })
    }

    /// Under 8px wide the heatmap is noise, and the curves need room for two
    /// bands.
    pub fn shows(&self, [width, height]: [f32; 2]) -> bool {
        width >= 8.
            && height > 0.
            && match self {
                Self::Heatmap { .. } => true,
                Self::Aim(_) => height >= AIM_BODY,
            }
    }

    pub fn element(&self, size: [f32; 2], selected: bool) -> El {
        match self {
            Self::Heatmap { body, opaque } => el()
                .size(size[0], size[1])
                .pixels(if selected { opaque } else { body })
                .image_filter(ImageFilter::Nearest),
            Self::Aim(curves) => {
                let curves = curves.clone();
                canvas_with(move |size, _| aim(size, &curves, selected)).size(size[0], size[1])
            }
        }
    }
}

const AIM_BODY: f32 = 12.;

/// Both bands are 0-1 from the seam, bottom to top, so zoom only changes where
/// the points land.
fn aim([width, height]: [f32; 2], curves: &AimCurves, selected: bool) -> Shape {
    let alpha = if selected { 1. } else { BODY_ALPHA };
    let half = height / 2.;
    let mut shape = Shape::new()
        .rect([0., 0., width, height], ladder::background().alpha(alpha))
        .rect([0., half, width, 1.], ladder::foreground().alpha(0.12));
    for ((top, band), color) in [(0., &curves.pan), (half, &curves.tilt)]
        .into_iter()
        .zip([ladder::aim_pan(), ladder::aim_tilt()])
    {
        // 3px of air above and below each band, for the stroke's width.
        let (top, room) = (top + 3., half - 6.);
        for curve in band.iter().filter(|curve| curve.len() > 1) {
            let last = curve.len() - 1;
            let stride = ((last as f32 / (width / 2.).max(1.)).ceil() as usize).max(1);
            let at = |i: usize| {
                [
                    width * (i as f32 / last as f32),
                    top + room * (1. - curve[i].clamp(0., 1.)),
                ]
            };
            let points: Vec<[f32; 2]> = std::iter::once(0)
                .chain((stride..last).step_by(stride))
                .chain([last])
                .map(at)
                .collect();
            shape = shape.stroke(points, 1.5, color.alpha(alpha));
        }
    }
    shape
}
