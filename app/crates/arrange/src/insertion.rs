use luma_arrange_doc::{MIN_CLIP, z_ladder};
use luma_core::Luma;
use rune::Tx;

use crate::beat_grid::{SNAP_CAPTURE, bar_length, bars_after, snap};
use crate::editor::{Cursor, Editor};
use crate::layout::TRACK_AREA_Y;
pub(crate) use luma_arrange_doc::InsertChoice;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InsertMenu {
    pub(crate) start: f64,
    pub(crate) end: f64,
    pub(crate) row: usize,
    pub(crate) insert: bool,
}

/// In lanes.
const INSERT_BOUNDARY: f32 = 0.25;

impl Editor {
    /// `[x, y]` is a canvas position.
    pub(crate) fn insertion_at(&self, [x, y]: [f32; 2], bars: usize) -> Option<InsertMenu> {
        let time = self.view.time_at(x);
        let layout = self.layout();
        if y < TRACK_AREA_Y {
            return None;
        }
        let offset = ((y - layout.start) / layout.lane).max(0.);
        if let Some((start, end)) = self
            .cursor
            .filter(|cursor| !cursor.audio)
            .and_then(|cursor| {
                let (start, end) = cursor.span()?;
                let (top, bottom) = cursor.rows();
                let row = offset.floor() as usize;
                (time >= start && time <= end && (top..=bottom).contains(&row))
                    .then_some((start.max(0.), end.min(f64::from(self.transport.duration))))
            })
        {
            return (end - start >= MIN_CLIP).then_some(InsertMenu {
                start,
                end,
                row: offset.floor() as usize,
                insert: false,
            });
        }
        let beats = self.beats.as_deref();
        let start = snap(beats, time, self.view.zoom, SNAP_CAPTURE).max(0.);
        let end = bars_after(beats, start, bars).min(f64::from(self.transport.duration));
        if end - start < MIN_CLIP {
            return None;
        }
        let layers = z_ladder(&self.clips).len();
        let boundary = offset.round();
        let insert = (offset - boundary).abs() < INSERT_BOUNDARY
            && (1. ..=layers as f32).contains(&boundary);
        Some(InsertMenu {
            start,
            end,
            row: if insert { boundary } else { offset.floor() } as usize,
            insert,
        })
    }
}

pub(crate) fn choices(query: &str) -> Vec<InsertChoice> {
    let query = query.to_lowercase();
    luma_patterns::presets()
        .clips
        .iter()
        .map(InsertChoice::Preset)
        .chain(InsertChoice::BLANKS.map(InsertChoice::Blank))
        .filter(|choice| {
            choice.name().to_lowercase().contains(&query)
                || choice.origin().to_lowercase().contains(&query)
        })
        .collect()
}

/// Someone else's score offers no new pattern, where a dialog whose every
/// answer does nothing would.
fn takes_patterns(s: &Luma) -> bool {
    crate::active(s).is_some_and(|editor| editor.score.editable)
}

pub(crate) fn add_pattern(s: &mut Luma, tx: &mut Tx) {
    if !takes_patterns(s) {
        return;
    }
    crate::with_active(s, |editor| {
        let time = editor
            .cursor
            .map_or(f64::from(editor.transport.position), |cursor| cursor.start);
        let beats = editor.beats.as_deref();
        let start = snap(beats, time, editor.view.zoom, SNAP_CAPTURE).max(0.);
        let end = editor
            .cursor
            .and_then(Cursor::span)
            .map_or_else(|| start + bar_length(beats, start), |(_, end)| end)
            .min(f64::from(editor.transport.duration));
        if end - start < MIN_CLIP {
            return;
        }
        editor.menu = Some(InsertMenu {
            start,
            end,
            row: editor.cursor.map_or_else(
                || z_ladder(&editor.clips).len().saturating_sub(1),
                |cursor| cursor.row,
            ),
            insert: false,
        });
    });
    crate::picker::open(s, tx);
}

pub(crate) fn timeline_insert_menu(s: &mut Luma, menu: Option<InsertMenu>, tx: &mut Tx) {
    if !takes_patterns(s) {
        return;
    }
    crate::with_active(s, |editor| editor.menu = menu);
    crate::picker::open(s, tx);
}

pub(crate) fn insert_pattern(
    s: &mut Luma,
    menu: InsertMenu,
    choice: InsertChoice,
    selection: luma_patterns::Selection,
    tx: &mut Tx,
) {
    crate::picker::close(s, tx);
    let mut failed = None;
    crate::commands::track_command(s, tx, |editor| {
        if let Err(error) = editor.insert_preset(menu, &choice, selection) {
            failed = Some(error);
        }
    });
    if let Some(error) = failed {
        s.report_failure("Could not insert the pattern", error);
    }
}
