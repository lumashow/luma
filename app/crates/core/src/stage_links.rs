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
