use luma_patterns::BlendMode;

#[derive(Clone, Copy)]
pub enum InsertChoice {
    Preset(&'static luma_patterns::ClipPreset),
    Blank(luma_patterns::clip_graph::Kind),
}

impl InsertChoice {
    pub const BLANKS: [luma_patterns::clip_graph::Kind; 3] = [
        luma_patterns::clip_graph::Kind::Color,
        luma_patterns::clip_graph::Kind::Aim,
        luma_patterns::clip_graph::Kind::Strobe,
    ];

    pub fn name(&self) -> &'static str {
        match self {
            Self::Preset(preset) => &preset.name,
            Self::Blank(kind) => kind.label(),
        }
    }
    /// Preset names are unique across kinds.
    pub fn id(&self) -> String {
        match self {
            Self::Preset(preset) => preset.name.clone(),
            Self::Blank(kind) => format!("blank-{}", kind.name()),
        }
    }
    pub fn origin(&self) -> &'static str {
        match self {
            Self::Preset(preset) => preset.output_kind().label(),
            Self::Blank(_) => "Blank",
        }
    }
    pub fn graph(&self) -> luma_patterns::ClipGraph {
        match self {
            Self::Preset(preset) => preset.graph.clone(),
            Self::Blank(kind) => luma_patterns::ClipGraph::new([(
                format!("{}1", kind.name()),
                luma_patterns::clip_graph::Node::new(*kind),
            )]),
        }
    }
    /// A clip of this choice from `start` for `duration` beats. A blank
    /// start is named after its output, as the checker wants a name.
    pub fn clip(&self, start: f64, duration: f64) -> luma_patterns::Clip {
        match self {
            Self::Preset(preset) => preset.clip(start, duration),
            Self::Blank(kind) => luma_patterns::Clip {
                name: kind.label().into(),
                label: None,
                start,
                duration,
                seed: 0,
                selection: luma_patterns::Selection::all(),
                z_index: 0,
                blend_mode: BlendMode::Replace,
                graph: self.graph(),
            },
        }
    }
}
