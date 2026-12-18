//! Seconds are a view of the score's beat positions.

use std::sync::Arc;

use luma_lib::models::beat_grid::BeatGrid;
use luma_patterns as p;
use luma_patterns::BlendMode;
use luma_ui_base::ladder;
use rune::Color;

mod document;
mod insert;
mod lanes;
mod preview;

pub use document::{close, resolve_document, same_document};
pub use insert::InsertChoice;
pub use lanes::{MIN_CLIP, assign_rows, clear_region, row_to_z, settle, z_ladder};
pub use preview::{BODY_ALPHA, Preview};

pub type ClipId = Arc<str>;

#[derive(Clone, Debug)]
pub struct Score {
    pub id: String,
    /// Its display ordinal within `(track, venue)`: the `#2` the track list and
    /// the toolbar name it by. A position, not identity.
    pub ordinal: i64,
    pub name: Option<String>,
    /// Someone else's score opens to read and play, and is duplicated to be
    /// changed.
    pub editable: bool,
}

/// A superset of the authored [`luma_patterns::Clip`] rather than a projection
/// of it: a gesture that creates, splits or restacks clips has to hand the
/// seam a complete row, and a screen that kept only what it drew would have to
/// go and re-read the rest.
#[derive(Clone, Debug)]
pub struct Clip {
    pub id: ClipId,
    pub output: Arc<str>,
    pub label: Arc<str>,
    pub summary: Arc<str>,
    pub color: Color,
    /// Track seconds.
    pub start: f64,
    pub end: f64,
    /// Counting down from the first layer at row 0. One row is one lighting
    /// priority.
    pub row: usize,
    pub z: i64,
    pub blend: BlendMode,
    /// Shared, so a copy of the clip list costs its spine and not every
    /// graph in it: an edit replaces the body it changed.
    pub core: Option<Arc<p::Clip>>,
}

impl Clip {
    /// A copy at a new span is a clip of its own: a new id, which is the row's
    /// id once saved, and no label, as a label names one clip in its score and
    /// stays with the original.
    pub fn copy(&self, start: f64, end: f64, z: i64) -> Self {
        let mut core = self.core.clone();
        if let Some(core) = core.as_mut() {
            Arc::make_mut(core).label = None;
        }
        Self {
            id: uuid::Uuid::new_v4().to_string().into(),
            start,
            end,
            z,
            core,
            ..self.clone()
        }
    }

    pub fn refresh(&mut self) {
        let Some(core) = self.core.as_ref() else {
            return;
        };
        let output = core
            .graph
            .output_kind()
            .unwrap_or(p::clip_graph::Kind::Color);
        self.output = output.name().into();
        self.label = if core.name.is_empty() {
            output.label().into()
        } else {
            core.name.as_str().into()
        };
        self.summary = core.graph.summary().into();
        self.color = ladder::pattern(output.name());
    }
}

#[derive(Clone, Debug)]
pub struct ClipSpan {
    pub label: Arc<str>,
    pub color: Color,
    /// Track seconds.
    pub start: f64,
    pub end: f64,
    pub row: usize,
}

pub fn clip_spans(score: &p::Score, beats: Option<&BeatGrid>) -> Result<Vec<ClipSpan>, String> {
    Ok(resolve_document(score, beats)?
        .into_iter()
        .map(|clip| ClipSpan {
            label: clip.label,
            color: clip.color,
            start: clip.start,
            end: clip.end,
            row: clip.row,
        })
        .collect())
}

pub fn blend_modes(output: &str) -> &'static [BlendMode] {
    if output == p::clip_graph::Kind::Aim.name() {
        &[BlendMode::Replace, BlendMode::Offset]
    } else {
        &BlendMode::LIGHT
    }
}
