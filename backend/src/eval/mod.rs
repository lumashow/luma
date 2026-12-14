pub mod aim;
pub mod composite;
pub mod context;
pub mod lighting;
pub mod scene;
pub(crate) mod track_features;
use crate::models::universe::UniverseState;
pub use luma_patterns::BlendMode;
pub(crate) use scene::Digested;
pub use scene::{CompiledAnnotation, Scene, Scope};
use std::{collections::BTreeMap, sync::Arc};

/// A track's mono audio at [`crate::audio::SAMPLE_RATE`], shared.
pub type ResidentAudio = Arc<Vec<f32>>;

/// Capabilities authored by a graph. Unwritten channels preserve lower layers.
#[derive(Clone, Debug, Default)]
pub struct OutputBinding {
    pub dimmer: bool,
    pub color: bool,
    pub position: bool,
    pub strobe: bool,
    pub speed: bool,
    pub aim: bool,
    /// The plan draws laser point layers
    /// ([`luma_patterns::laser::OUTPUT`]) rather than light: they
    /// layer into [`UniverseState::lasers`].
    pub laser: bool,
}
#[derive(Clone, Debug)]
pub struct Plan {
    pub program: Option<Arc<lighting::Program>>,
    pub primitive_ids: Vec<String>,
    pub outputs: OutputBinding,
    /// The clip's absolute `[start, end]` time span in seconds.
    pub span: (f32, f32),
    /// A digest of everything the plan was compiled from, when its compiler
    /// gives one: two plans with the same source render the same light.
    /// Live controls are not part of it; they are read at every frame.
    pub source: Option<u64>,
}
/// Last batch of canonical values, reusable by output assembly and diagnostics.
#[derive(Default)]
pub struct Arena {
    pub(crate) values: BTreeMap<String, luma_patterns::EvaluatedValue>,
}
/// One clip alone over no light: its light and strobe at its opacity, or
/// its laser elements at their alpha.
pub fn try_eval(
    plan: &Plan,
    times: &[f32],
    scratch: &mut Arena,
) -> Result<Vec<UniverseState>, String> {
    if plan.outputs.laser {
        return Ok(try_elements(plan, times, 0, scratch)?
            .into_iter()
            .map(|lasers| UniverseState {
                lasers,
                ..UniverseState::default()
            })
            .collect());
    }
    Ok(try_layers(plan, times, scratch)?
        .into_iter()
        .map(lighting::Layer::over_nothing)
        .collect())
}

pub(crate) fn try_layers<'a>(
    plan: &'a Plan,
    times: &[f32],
    scratch: &mut Arena,
) -> Result<Vec<lighting::Layer<'a>>, String> {
    match &plan.program {
        Some(program) => program.layers(times, &plan.outputs, scratch),
        None => Ok(times.iter().map(|_| lighting::Layer::nothing()).collect()),
    }
}

pub(crate) fn try_elements(
    plan: &Plan,
    times: &[f32],
    layer: u32,
    scratch: &mut Arena,
) -> Result<Vec<Vec<luma_patterns::laser::Layer>>, String> {
    match &plan.program {
        Some(program) => program.elements(times, layer, scratch),
        None => Ok(times.iter().map(|_| Vec::new()).collect()),
    }
}

/// Each head's aim turn at `times`, for a plan whose clip blends with Offset.
pub(crate) fn try_turns(
    plan: &Plan,
    times: &[f32],
    scratch: &mut Arena,
) -> Result<Vec<BTreeMap<String, luma_patterns::Turn>>, String> {
    match &plan.program {
        Some(program) => program.turns(times, scratch),
        None => Ok(times.iter().map(|_| BTreeMap::new()).collect()),
    }
}
