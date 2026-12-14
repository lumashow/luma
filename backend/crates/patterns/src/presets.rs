use crate::clip_graph::{ClipGraph, Kind};
use crate::{BlendMode, Clip, Curve, Gradient, Selection};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipPreset {
    pub name: String,
    pub blend_mode: BlendMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub graph: ClipGraph,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurvePreset {
    pub name: String,
    pub curve: Curve<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradientPreset {
    pub name: String,
    pub gradient: Gradient,
}

/// The bands are the one band table: `audio("low")`
/// reads them, and `luma.music` splits the mix by them. They run low to
/// high, and each starts where the last ends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BandPreset {
    pub name: String,
    pub low_hz: f64,
    pub high_hz: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Presets {
    pub clips: Vec<ClipPreset>,
    pub curves: Vec<CurvePreset>,
    pub gradients: Vec<GradientPreset>,
    pub bands: Vec<BandPreset>,
}

pub fn empty_band() -> (f64, f64) {
    presets().band("low").expect("the shipped low band")
}

/// The presets are in menu order.
pub fn presets() -> &'static Presets {
    static PRESETS: std::sync::OnceLock<Presets> = std::sync::OnceLock::new();
    PRESETS.get_or_init(|| {
        serde_json::from_str(include_str!("presets.json")).expect("shipped presets")
    })
}

impl Presets {
    /// Names are unique across kinds.
    pub fn clip(&self, name: &str) -> Option<&ClipPreset> {
        self.clips.iter().find(|preset| preset.name == name)
    }
    pub fn curve(&self, name: &str) -> Option<&Curve<f64>> {
        self.curves
            .iter()
            .find(|preset| preset.name == name)
            .map(|preset| &preset.curve)
    }
    pub fn gradient(&self, name: &str) -> Option<&Gradient> {
        self.gradients
            .iter()
            .find(|preset| preset.name == name)
            .map(|preset| &preset.gradient)
    }
    pub fn band(&self, name: &str) -> Option<(f64, f64)> {
        self.bands
            .iter()
            .find(|preset| preset.name == name)
            .map(|preset| (preset.low_hz, preset.high_hz))
    }
}

impl ClipPreset {
    pub fn output_kind(&self) -> Kind {
        self.graph
            .output_kind()
            .expect("a shipped preset has an output")
    }

    pub fn clip(&self, start: f64, duration: f64) -> Clip {
        Clip {
            name: self.name.clone(),
            label: None,
            start,
            duration,
            seed: 0,
            selection: Selection::all(),
            z_index: 0,
            blend_mode: self.blend_mode,
            graph: self.graph.clone(),
        }
    }
}
