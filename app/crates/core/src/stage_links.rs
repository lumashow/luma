use std::any::Any;
use std::rc::Rc;
use std::sync::Arc;

use luma_lib::models::waveforms::WaveformSignal;
use rune::{Color, Cx, El};

use crate::Luma;

/// What the stage reads from Arrange, which it cannot name: Arrange registers
/// each on install. The camera goes the other way, written by the stage for
/// the show export.
#[derive(Default)]
pub struct StageLinks {
    /// The open score's ordinal, by score id: the stage names the score it is
    /// lit by as a person does.
    pub score_ordinal: Option<fn(&Luma, &str) -> Option<i64>>,
    pub fullscreen_transport: Option<fn(&Luma, &mut Cx<Luma>) -> Option<El>>,
    pub camera: Option<luma_scene::Camera>,
    /// The stage registers it: it owns the scene a rig becomes. Blocks, so it
    /// runs off the UI thread.
    pub preview: Option<crate::preview::Install>,
    /// The GPU waveform, which the stage's compositor paints. `None` while
    /// no stage is installed; a strip then draws on the CPU.
    pub waveform: Option<WaveformLink>,
}

/// A built GPU waveform, opaque outside the stage.
pub type GpuWaveform = Arc<dyn Any + Send + Sync>;

/// What a waveform strip shows, in logical points; the stage scales it by
/// the window's scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaveformView {
    /// Track seconds at the strip's left edge, snapped down by the stage to
    /// a whole device pixel.
    pub start: f64,
    pub seconds_per_point: f64,
    /// Top and bottom together.
    pub padding: f32,
    /// How far the shape is softened along time.
    pub smoothing: f32,
    /// Background, low, mid, high.
    pub colors: [Color; 4],
}

/// The strip's size in points, to the view it shows and how far right of the
/// strip's left edge the picture starts, in points.
pub type WaveformLayout = Rc<dyn Fn([f32; 2]) -> Option<(WaveformView, f32)>>;

pub struct WaveformLink {
    /// Whether a waveform built now lands on the window's own device.
    pub ready: fn() -> bool,
    /// Called off the UI thread.
    pub build: fn(&WaveformSignal) -> Result<GpuWaveform, String>,
    /// A new strip, for the caller to keep across frames: each call of the
    /// returned function is that strip's element this frame.
    pub strip: fn() -> Rc<dyn Fn(GpuWaveform, WaveformLayout) -> El>,
}

/// Fog in a bar, which the stage's compositor simulates and paints into an
/// effect slot: the slot's element is all a caller builds. Without a stage
/// compositor the slot paints nothing.
pub mod fog {
    use rune::{Color, El};

    pub const MARK: u32 = 0x464f;

    /// The bar's colour at its start, its middle and its end, which the fog
    /// is lit by. Size it as the bar.
    pub fn element(ramp: [Color; 3]) -> El {
        let [start, middle, end] = ramp.map(pack);
        rune::effect(MARK)
            .effect_data([start, middle, end, 0.0])
            .effect_applies_opacity(true)
    }

    /// The ramp an [`element`] carries, as linear RGB.
    pub fn ramp(data: [f32; 4]) -> [[f32; 3]; 3] {
        [data[0], data[1], data[2]].map(unpack)
    }

    /// Eight sRGB bits a channel, as a whole number a float holds exactly.
    fn pack(color: Color) -> f32 {
        let [r, g, b, _] = luma_ui_base::color::to_srgb(color);
        let byte = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u32;
        ((byte(r) << 16) | (byte(g) << 8) | byte(b)) as f32
    }

    fn unpack(packed: f32) -> [f32; 3] {
        let bits = packed as u32;
        let channel = |shift: u32| {
            let c = ((bits >> shift) & 0xff) as f32 / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        [channel(16), channel(8), channel(0)]
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_ramp_comes_back_as_the_colours_it_was_given() {
            let rgb = |r, g, b| Color { r, g, b, a: 1.0 };
            let given = [
                rgb(0.9, 0.4, 0.05),
                rgb(0.95, 0.85, 0.1),
                rgb(0.2, 0.8, 0.5),
            ];
            let packed = given.map(pack);
            for (back, color) in ramp([packed[0], packed[1], packed[2], 0.0])
                .iter()
                .zip(given)
            {
                for (b, c) in back.iter().zip([color.r, color.g, color.b]) {
                    assert!((b - c).abs() < 0.01, "{back:?} from {color:?}");
                }
            }
        }
    }
}
