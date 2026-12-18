use std::collections::HashSet;

use luma_arrange_doc::ClipId;
use luma_core::Luma;
use luma_lib::database::local::feedback::{Feedback, Target as FeedbackTarget, Verdict};
use luma_ui::menu::ContextMenu;
use rune::{El, PointerEvent, Tx};

use crate::editor::{Cursor, Editor};
use crate::insertion::InsertMenu;
use crate::layout::{HEADER_HEIGHT, TRACK_AREA_Y};

/// All of it is worked out on the press, because the view can scroll under an
/// open menu, and then that point in the window is over something else.
pub(crate) struct TimelineMenu {
    press: LanePress,
    insert: Option<InsertMenu>,
}

#[derive(Clone)]
pub(crate) struct LanePress {
    /// Window space, which is what the menu and the comment's pill hang from.
    pub(crate) at: [f32; 2],
    pub(crate) time: f64,
    pub(crate) row: usize,
    pub(crate) clip: Option<ClipId>,
    pub(crate) audio: bool,
}

pub(crate) fn bad_clips(verdicts: Vec<Feedback>) -> HashSet<ClipId> {
    verdicts
        .into_iter()
        .filter(|feedback| feedback.verdict == Verdict::Bad)
        .filter_map(|feedback| match feedback.target {
            FeedbackTarget::Clip { clip_id } => Some(clip_id.into()),
            FeedbackTarget::Turn { .. } => None,
        })
        .collect()
}

impl Editor {
    pub(crate) fn select_under(&mut self, press: &LanePress) {
        let LanePress {
            time, row, audio, ..
        } = *press;
        if audio {
            let swept = self.cursor.is_some_and(|cursor| {
                cursor.audio
                    && cursor
                        .span()
                        .is_some_and(|(start, end)| (start..=end).contains(&time))
            });
            if !swept {
                let snapped = self
                    .snapped(time)
                    .clamp(0., f64::from(self.transport.duration));
                self.put_audio_cursor(snapped);
            }
            return;
        }
        let swept = self.cursor.is_some_and(|cursor| {
            !cursor.audio && {
                let (top, bottom) = cursor.rows();
                (top..=bottom).contains(&row)
                    && cursor
                        .span()
                        .is_some_and(|(start, end)| (start..=end).contains(&time))
            }
        });
        let clip = press
            .clip
            .as_ref()
            .and_then(|id| self.clips.iter().find(|clip| &clip.id == id));
        match clip {
            Some(clip) if self.selected.contains(&clip.id) => {}
            _ if swept => {}
            Some(clip) => {
                self.cursor = Some(Cursor::over(clip));
                self.selected = vec![clip.id.clone()];
            }
            None => {
                // Not onto the clip beside it: a cursor at a clip's start is
                // in that clip, and the press was on the gap before it.
                let snapped = self.snapped(time);
                let taken = self
                    .clips
                    .iter()
                    .any(|clip| clip.row == row && (clip.start..clip.end).contains(&snapped));
                self.put_cursor(row, if taken { time } else { snapped });
            }
        }
    }
}

/// The clips are not to be edited while the grid is adjusted, so there is no
/// menu then.
pub(crate) fn open(s: &mut Luma, event: PointerEvent, _tx: &mut Tx) {
    let at = [event.x, event.y];
    crate::with_active(s, |editor| {
        if editor.adjusting_grid() || at[1] < HEADER_HEIGHT {
            return;
        }
        let audio = at[1] < TRACK_AREA_Y;
        editor.timeline_menu = Some(TimelineMenu {
            press: LanePress {
                at: [event.window_x, event.window_y],
                time: editor.view.time_at(at[0]),
                row: if audio {
                    0
                } else {
                    editor.layout().nearest_row(at[1])
                },
                clip: (!audio)
                    .then(|| editor.clip_under(at).map(|clip| clip.id.clone()))
                    .flatten(),
                audio,
            },
            insert: (!audio).then(|| editor.insertion_at(at, 1)).flatten(),
        });
    });
}

pub(crate) fn dismiss(s: &mut Luma) -> bool {
    crate::with_active(s, |editor| editor.timeline_menu.take().is_some()).unwrap_or(false)
}

fn mark_clip(s: &mut Luma, clip: ClipId, bad: bool) {
    let Some(target) = crate::active_target(s) else {
        return;
    };
    let mark = |editor: &mut Editor, clip: ClipId, bad: bool| {
        if bad {
            editor.bad_clips.insert(clip);
        } else {
            editor.bad_clips.remove(&clip);
        }
    };
    crate::edit_tab(s, &target, |editor| {
        editor.timeline_menu = None;
        mark(editor, clip.clone(), bad);
    });
    let stored = s.library.set_feedback(
        FeedbackTarget::Clip {
            clip_id: clip.to_string(),
        },
        bad.then_some(Verdict::Bad),
    );
    s.spawn(stored, move |s, result, _| {
        if let Err(error) = result {
            crate::edit_tab(s, &target, |editor| mark(editor, clip, !bad));
            s.report_failure("Could not save your feedback", error);
        }
    });
}

pub(crate) fn view(editor: &Editor) -> Option<El> {
    let TimelineMenu { press, insert } = editor.timeline_menu.as_ref()?;
    let insert = *insert;
    let about = press.clone();
    let mut menu = ContextMenu::new("timeline-menu", (press.at[0], press.at[1]))
        .item("Add to chat", move |s: &mut Luma, _| {
            crate::comment::open(s, &about)
        });
    if editor.score.editable && !press.audio {
        menu = menu.item("Insert pattern", move |s: &mut Luma, tx| {
            dismiss(s);
            crate::insertion::timeline_insert_menu(s, insert, tx);
        });
    }
    if let Some(clip) = &press.clip {
        let bad = editor.bad_clips.contains(clip);
        let clip = clip.clone();
        menu = menu.separator().item(
            if bad { "Unmark as bad" } else { "Mark as bad" },
            move |s: &mut Luma, _| mark_clip(s, clip.clone(), !bad),
        );
    }
    Some(menu.render(|s: &mut Luma, _| {
        dismiss(s);
    }))
}
