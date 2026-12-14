use std::sync::Arc;

use luma_arrange_sheet::{self as sheet, Host, HostRef, Subject};
use luma_core::Luma;
use luma_core::workspace::Target;
use luma_lib::models::perform::PerformPattern;
use luma_patterns::{BlendMode, ClipPreset, Selection};
use rune::{Cx, El, Tx, col};

use crate::body::Perform;
use crate::surface::View;
use crate::{backend, body, body_mut};

pub struct PatternSheet {
    /// Ahead of the set by whatever save is owed.
    pub pattern: Option<PerformPattern>,
    pub sheet: sheet::State,
}

impl PatternSheet {
    pub fn pattern_id(&self) -> &str {
        self.pattern.as_ref().map_or("", |pattern| &pattern.id)
    }
}

struct PatternHost {
    target: Target,
}

fn host(target: &Target) -> HostRef {
    Arc::new(PatternHost {
        target: target.clone(),
    })
}

impl PatternHost {
    fn open<'a>(&self, s: &'a Luma) -> Option<&'a PatternSheet> {
        body(s, &self.target)?.pattern_sheet.as_ref()
    }

    fn open_mut<'a>(&self, s: &'a mut Luma) -> Option<&'a mut PatternSheet> {
        body_mut(s, &self.target)?.pattern_sheet.as_mut()
    }
}

impl Host for PatternHost {
    fn sheet<'a>(&self, s: &'a Luma) -> Option<&'a sheet::State> {
        self.open(s).map(|open| &open.sheet)
    }

    fn sheet_mut<'a>(&self, s: &'a mut Luma) -> Option<&'a mut sheet::State> {
        self.open_mut(s).map(|open| &mut open.sheet)
    }

    fn venue(&self, _s: &Luma) -> Option<String> {
        Some(self.target.venue().to_owned())
    }

    fn subject<'a>(&self, s: &'a Luma) -> Option<Subject<'a>> {
        let pattern = self.open(s)?.pattern.as_ref()?;
        Some(Subject {
            id: &pattern.id,
            name: &pattern.name,
            summary: None,
            selection: &pattern.selection,
            seed: pattern.seed,
            graph: &pattern.graph,
            blend: pattern.blend_mode,
        })
    }

    fn count(&self, s: &Luma) -> usize {
        self.open(s)
            .map_or(0, |open| usize::from(open.pattern.is_some()))
    }

    fn shape(&self, s: &Luma) -> Option<String> {
        let pattern = self.open(s)?.pattern.as_ref()?;
        Some(sheet::edit::shape(&pattern.graph))
    }

    fn beats(&self, _s: &Luma) -> Option<sheet::Beats> {
        None
    }

    /// The copy is checked as a clip timed as the backend checks a pattern it
    /// saves.
    fn live(
        &self,
        s: &mut Luma,
        _first: bool,
        edit: &mut dyn FnMut(&mut luma_patterns::Clip),
        _tx: &mut Tx,
    ) -> sheet::Live {
        let Some(pattern) = self.open_mut(s).and_then(|open| open.pattern.as_mut()) else {
            return sheet::Live::default();
        };
        let library = luma_patterns::standard_library();
        match sheet::edited(&library, &pattern.id, &pattern.as_clip(0., 1.), edit) {
            Ok(Some(clip)) => {
                pattern.name = clip.name;
                pattern.selection = clip.selection;
                pattern.blend_mode = clip.blend_mode;
                pattern.seed = clip.seed;
                pattern.graph = clip.graph;
                sheet::Live {
                    changed: true,
                    refused: None,
                }
            }
            Ok(None) => sheet::Live::default(),
            Err(error) => sheet::Live {
                changed: false,
                refused: Some(error),
            },
        }
    }

    /// The pattern's place and exclusive set may have changed since the editor
    /// opened.
    fn flush(&self, s: &mut Luma, _tx: &mut Tx) {
        let Some(state) = body(s, &self.target) else {
            return;
        };
        let Some(edited) = state
            .pattern_sheet
            .as_ref()
            .and_then(|open| open.pattern.as_ref())
        else {
            return;
        };
        let pattern = match state.pattern(&edited.id) {
            Some(current) => PerformPattern {
                name: edited.name.clone(),
                selection: edited.selection.clone(),
                blend_mode: edited.blend_mode,
                graph: edited.graph.clone(),
                ..current.clone()
            },
            None => edited.clone(),
        };
        backend::store_pattern(s, &self.target, pattern);
    }

    fn blend(&self, s: &mut Luma, mode: BlendMode, tx: &mut Tx) {
        sheet::live_blend(&host(&self.target), s, mode, tx);
    }

    fn rename(&self, s: &mut Luma, name: String, tx: &mut Tx) -> bool {
        sheet::live_rename(&host(&self.target), s, name, tx)
    }

    fn place_preset(&self, s: &mut Luma, preset: &'static ClipPreset, _tx: &mut Tx) {
        backend::add_pattern(s, &self.target, preset);
    }
}

pub fn edit(s: &mut Luma, target: &Target, pattern_id: &str, tx: &mut Tx) {
    let pattern = body_mut(s, target).and_then(|state| state.pattern(pattern_id).cloned());
    if let Some(pattern) = pattern {
        open(s, target, Some(pattern), tx);
    }
}

pub fn browse(s: &mut Luma, target: &Target, tx: &mut Tx) {
    open(s, target, None, tx);
}

fn open(s: &mut Luma, target: &Target, pattern: Option<PerformPattern>, tx: &mut Tx) {
    close(s, target, tx);
    if let Some(state) = body_mut(s, target) {
        state.pattern_sheet = Some(PatternSheet {
            pattern,
            sheet: sheet::State::default(),
        });
    }
}

pub fn close(s: &mut Luma, target: &Target, tx: &mut Tx) -> bool {
    if body(s, target).is_none_or(|state| state.pattern_sheet.is_none()) {
        return false;
    }
    sheet::flush_now(&host(target), s, tx);
    if let Some(state) = body_mut(s, target) {
        state.pattern_sheet = None;
    }
    true
}

pub fn flush(s: &mut Luma, target: &Target, tx: &mut Tx) {
    sheet::flush_now(&host(target), s, tx);
}

pub fn dismiss_menu(s: &mut Luma, target: &Target) -> bool {
    body_mut(s, target)
        .and_then(|state| state.pattern_sheet.as_mut())
        .is_some_and(|open| open.sheet.dismiss_menu())
}

pub fn fixtures_picked(s: &mut Luma, target: &Target, chosen: &Selection, tx: &mut Tx) {
    if body(s, target).is_some_and(|state| state.pattern_sheet.is_some()) {
        sheet::fixtures_picked(&host(target), s, chosen, tx);
    }
}

pub fn page(s: &Luma, state: &Perform, target: &Target, cx: &mut Cx<Luma>) -> El {
    let (label, agent) = match state.surface.view {
        View::Perform => ("Live", "Back to Live"),
        View::Setup => ("Layout", "Back to layout"),
    };
    let back_target = target.clone();
    let back = sheet::back("pattern-sheet-back", label, agent, move |s, tx| {
        close(s, &back_target, tx);
    });
    col()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .child(sheet::panel(&host(target), s, cx, Some(back)))
}
