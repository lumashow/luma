//! A detected grid can sit off the music: slid, with its bars starting on the
//! wrong beat, or at half or twice the tempo.
//!
//! The backend makes the adjusted grid the track's, moves the scores that were
//! on the old one and renumbers their clips, and the tab reads the score back
//! like any change it did not make itself. So the picture during an adjustment
//! is a preview of that, made from the same arithmetic
//! ([`BeatGrid::adjusted`]), and never something to save.

use std::rc::Rc;

use luma_arrange_doc::Clip;
use luma_core::{Event, Luma};
use luma_lib::models::beat_grid::{BeatGrid, BeatMap, GridAdjustment};
use luma_ui::button::Enabled;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, ladder};
use rune::{El, Tx, col, el, row, text};

use crate::editor::Editor;
use crate::toolbar::Named as _;

pub(crate) struct GridEdit {
    base: Rc<BeatGrid>,
    clips: Rc<[Clip]>,
    adjustments: Vec<GridAdjustment>,
    phase: Phase,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Adjusting,
    Saving,
    Saved,
}

fn carried(
    clips: &[Clip],
    base: &BeatGrid,
    grid: &BeatGrid,
    map: BeatMap,
) -> Result<Vec<Clip>, String> {
    let from = base.timeline().map_err(|error| error.to_string())?;
    let to = grid.timeline().map_err(|error| error.to_string())?;
    let at = |seconds: f64| {
        let beat = from.beat_at(seconds).map_err(|error| error.to_string())?;
        to.seconds_at(map.scale * beat + map.shift)
            .map_err(|error| error.to_string())
    };
    clips
        .iter()
        .map(|clip| {
            Ok(Clip {
                start: at(clip.start)?,
                end: at(clip.end)?,
                ..clip.clone()
            })
        })
        .collect()
}

impl Editor {
    pub(crate) fn adjusting_grid(&self) -> bool {
        self.grid_edit.is_some()
    }

    pub(crate) fn grid_saved(&self) -> bool {
        self.grid_edit
            .as_ref()
            .is_some_and(|edit| edit.phase == Phase::Saved)
    }

    pub(crate) fn grid_adjustable(&self) -> bool {
        self.score.editable
            && !self.dirty
            && !self.saving
            && self
                .beats
                .as_ref()
                .is_some_and(|grid| grid.beats.len() > 1 && !grid.downbeats.is_empty())
    }

    fn begin_grid_edit(&mut self) {
        if self.adjusting_grid() || !self.grid_adjustable() {
            return;
        }
        let Some(base) = self.beats.clone() else {
            return;
        };
        self.deselect();
        self.menu = None;
        self.timeline_menu = None;
        self.comment = None;
        self.gesture = None;
        self.beat_reason_menu = false;
        self.grid_edit = Some(GridEdit {
            base,
            clips: Rc::clone(&self.clips),
            adjustments: Vec::new(),
            phase: Phase::Adjusting,
        });
    }

    pub(crate) fn end_grid_edit(&mut self) -> bool {
        let Some(edit) = self.grid_edit.take() else {
            return false;
        };
        self.gesture = None;
        self.beats = Some(edit.base);
        self.clips = edit.clips;
        true
    }

    pub(crate) fn adjust_grid(&mut self, adjustment: GridAdjustment) -> Result<(), String> {
        let Some(edit) = self
            .grid_edit
            .as_mut()
            .filter(|edit| edit.phase == Phase::Adjusting)
        else {
            return Ok(());
        };
        let mut adjustments = edit.adjustments.clone();
        GridAdjustment::push(&mut adjustments, adjustment);
        let (grid, map) = edit
            .base
            .adjusted(&adjustments, f64::from(self.transport.duration))?;
        let clips = carried(&edit.clips, &edit.base, &grid, map)?;
        edit.adjustments = adjustments;
        self.beats = Some(Rc::new(grid));
        self.clips = clips.into();
        Ok(())
    }
}

fn begin(s: &mut Luma) {
    crate::with_active(s, Editor::begin_grid_edit);
}

pub(crate) fn cancel(s: &mut Luma, tx: &mut Tx) -> bool {
    let left = crate::with_active(s, |editor| {
        // A saved adjustment is past cancelling: the read of it lands.
        !editor.grid_saved() && editor.end_grid_edit()
    })
    .unwrap_or(false);
    if left {
        // A change that arrived meanwhile was held off.
        crate::document::reload_held(s, tx);
    }
    left
}

fn adjust(s: &mut Luma, adjustment: GridAdjustment) {
    let refused = crate::with_active(s, |editor| editor.adjust_grid(adjustment).err()).flatten();
    if let Some(error) = refused {
        s.report_failure("Could not adjust the beat grid", error);
    }
}

fn step_tempo(s: &mut Luma, bpm: f64) {
    let Some(now) = crate::active(s)
        .and_then(|editor| editor.beats.as_deref())
        .map(|grid| f64::from(grid.bpm))
    else {
        return;
    };
    if now > 0. && now + bpm > 0. {
        adjust(s, GridAdjustment::Tempo((now + bpm) / now));
    }
}

fn save(s: &mut Luma, tx: &mut Tx) {
    let Some(target) = crate::active_target(s) else {
        return;
    };
    let Some(editor) = crate::editor_mut(s, &target) else {
        return;
    };
    let Some(edit) = editor
        .grid_edit
        .as_mut()
        .filter(|edit| edit.phase == Phase::Adjusting)
    else {
        return;
    };
    if edit.adjustments.is_empty() {
        cancel(s, tx);
        return;
    }
    edit.phase = Phase::Saving;
    let (base, adjustments) = (Rc::clone(&edit.base), edit.adjustments.clone());
    editor.gesture = None;
    let track = editor.track_id.clone();
    let request = s
        .library
        .adjust_track_beat_grid(&track, &base, &adjustments);
    crate::edit_tab(s, &target, |_| ());
    s.spawn(request, move |s, result, tx| {
        let saved = result.is_ok();
        crate::edit_tab(s, &target, |editor| {
            if let Some(edit) = editor.grid_edit.as_mut() {
                edit.phase = if saved {
                    Phase::Saved
                } else {
                    Phase::Adjusting
                };
            }
        });
        match result {
            // The adjusted grid is the track's, and every score that was on
            // the old one moved with this tab's.
            Ok(_) => s.emit(Event::DocumentsChanged, tx),
            Err(error) => s.report_failure("Could not save the beat grid", error),
        }
    });
}

fn button(
    label: &str,
    name: &'static str,
    enabled: Enabled,
    press: impl Fn(&mut Luma, &mut Tx) + 'static,
) -> El {
    luma_ui::button(label, enabled)
        .key(format!("arrange/grid/{name}"))
        .on_press_tx(press)
        .named(name)
}

pub(crate) fn strip(editor: &Editor) -> Option<El> {
    let edit = editor.grid_edit.as_ref()?;
    let enabled: Enabled = (edit.phase == Phase::Adjusting).into();
    let slid: f64 = edit
        .adjustments
        .iter()
        .map(|adjustment| match adjustment {
            GridAdjustment::Slide(seconds) => *seconds,
            _ => 0.,
        })
        .sum();
    let bpm = editor.beats.as_deref().map_or(0., |grid| grid.bpm);
    let step = |label: &str, name: &'static str, adjustment: GridAdjustment| {
        button(label, name, enabled, move |s, _| {
            adjust(s, adjustment.clone())
        })
    };
    let tempo = |label: &str, name: &'static str, bpm: f64| {
        button(label, name, enabled, move |s, _| step_tempo(s, bpm))
    };
    let group = || row().items_center().gap(6.);
    Some(
        row()
            .key("arrange/grid")
            .flex_wrap()
            .items_center()
            .gaps(6., 20.)
            .px(16.)
            .py(8.)
            .child(
                group()
                    .child(
                        text("Adjust beat grid")
                            .font(fonts::sans(12., fonts::MEDIUM))
                            .color(ladder::foreground()),
                    )
                    .child(luma_ui::caption("Drag the timeline to slide it")),
            )
            .child(
                group()
                    .child(luma_ui::caption("Slide"))
                    .child(step(
                        "−10 ms",
                        "Slide grid 10 ms earlier",
                        GridAdjustment::Slide(-0.01),
                    ))
                    .child(step(
                        "−1 ms",
                        "Slide grid 1 ms earlier",
                        GridAdjustment::Slide(-0.001),
                    ))
                    .child(luma_ui::caption(format!("{:+.0} ms", slid * 1000.)))
                    .child(step(
                        "+1 ms",
                        "Slide grid 1 ms later",
                        GridAdjustment::Slide(0.001),
                    ))
                    .child(step(
                        "+10 ms",
                        "Slide grid 10 ms later",
                        GridAdjustment::Slide(0.01),
                    )),
            )
            .child(
                group()
                    .child(luma_ui::caption("Bar start"))
                    .child(step(
                        "−1 beat",
                        "Bar start one beat earlier",
                        GridAdjustment::BarStart(-1),
                    ))
                    .child(step(
                        "+1 beat",
                        "Bar start one beat later",
                        GridAdjustment::BarStart(1),
                    )),
            )
            .child(
                group()
                    .child(luma_ui::caption("Tempo"))
                    .child(step("÷2", "Halve tempo", GridAdjustment::Halve))
                    .child(tempo("−0.1", "Tempo 0.1 BPM slower", -0.1))
                    .child(tempo("−0.01", "Tempo 0.01 BPM slower", -0.01))
                    .child(luma_ui::caption(format!("{bpm:.2} BPM")))
                    .child(tempo("+0.01", "Tempo 0.01 BPM faster", 0.01))
                    .child(tempo("+0.1", "Tempo 0.1 BPM faster", 0.1))
                    .child(step("×2", "Double tempo", GridAdjustment::Double)),
            )
            .child(el().grow(1.))
            .child(
                group()
                    .child(button("Cancel", "Cancel beat grid", enabled, |s, tx| {
                        cancel(s, tx);
                    }))
                    .child(button(
                        if edit.phase == Phase::Adjusting {
                            "Save"
                        } else {
                            "Saving…"
                        },
                        "Save beat grid",
                        enabled,
                        save,
                    )),
            )
            .agent_node(Role::Card, "Beat grid adjustment"),
    )
    .map(|strip| col().child(strip).child(crate::toolbar::rule()))
}

pub(crate) fn entry(editor: &Editor) -> El {
    button(
        "Adjust",
        "Adjust beat grid",
        editor.grid_adjustable().into(),
        |s, _| begin(s),
    )
}
