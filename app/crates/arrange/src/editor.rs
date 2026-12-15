use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use luma_arrange_doc::{Clip, ClipId, Score, assign_rows};
use luma_core::history::History;
use luma_core::workspace::Target;
use luma_lib::models::beat_grid::BeatGrid;
use luma_lib::models::tracks::{BeatValidationReason, BeatValidationVerdict};
use luma_lib::models::waveforms::TrackWaveform;
use rune::{Live, LiveRev};

use crate::commands::{Clipboard, Snapshot};
use crate::comment::CommentDraft;
use crate::input::Gesture;
use crate::insertion::InsertMenu;
use crate::layout::{Layout, View, lane_count};
use crate::navigation::Anchor;
use crate::playback_clock;
use crate::preview::Preview;
use crate::timeline_menu::TimelineMenu;
use crate::{fades, grid_edit, minimap, paint, waveform, zoom_motion};

pub(crate) struct Editor {
    pub(crate) track_id: String,
    pub(crate) venue_id: String,
    /// Fixed for the body's life: the score is the body's identity, so
    /// another score is another body.
    pub(crate) score: Score,
    pub(crate) waveform: Option<Rc<TrackWaveform>>,
    pub(crate) peaks: Option<Rc<waveform::Peaks>>,
    /// Once built, it draws the waveform instead of [`Self::peaks`].
    pub(crate) gpu: Option<waveform::Gpu>,
    pub(crate) minimap_drag: Option<minimap::Drag>,
    pub(crate) beats: Option<Rc<BeatGrid>>,
    pub(crate) beat_verdict: BeatValidationVerdict,
    pub(crate) beat_reason: Option<BeatValidationReason>,
    pub(crate) beat_reason_menu: bool,
    pub(crate) beat_validation_pending: bool,
    /// While it is set, [`Self::beats`] and [`Self::clips`] are its preview.
    pub(crate) grid_edit: Option<grid_edit::GridEdit>,
    /// Rows depend on every clip's layer priority, so they are rebuilt when
    /// the clips change, never during a draw.
    pub(crate) clips: Rc<[Clip]>,
    pub(crate) graph_score: Option<luma_patterns::Score>,
    pub(crate) previews: HashMap<ClipId, Preview>,
    pub(crate) preview_inflight: HashSet<ClipId>,
    /// The cause is in the log; the clip just draws without its picture.
    pub(crate) preview_failed: HashSet<ClipId>,
    /// Re-issued when the render in flight lands: the render reads the clip's
    /// current state at issue, so one trailing render covers everything a
    /// burst of edits did.
    pub(crate) preview_queued: HashSet<ClipId>,
    pub(crate) history: History<Snapshot>,
    pub(crate) clipboard: Option<Clipboard>,
    /// A property of playback and not of the score: it is never written back.
    pub(crate) loop_region: Option<(f64, f64)>,
    pub(crate) menu: Option<InsertMenu>,
    pub(crate) timeline_menu: Option<TimelineMenu>,
    pub(crate) comment: Option<CommentDraft>,
    /// Kept between comments.
    pub(crate) send_comments: bool,
    pub(crate) bad_clips: HashSet<ClipId>,
    /// In the order they were added. A list rather than one id because
    /// shift-click, marquee and group drag all act on a set.
    pub(crate) selected: Vec<ClipId>,
    /// Meaningless with nothing selected, which [`Editor::clip_graph_shown`]
    /// folds in.
    pub(crate) graph_open: bool,
    /// The first press of a double click, kept so the second opens the clip
    /// the first one took even after opening the inspector moved the canvas.
    pub(crate) pressed_clip: Option<(ClipId, [f32; 2])>,
    pub(crate) cursor: Option<Cursor>,
    pub(crate) follow: bool,
    pub(crate) view: View,
    pub(crate) transport: Transport,
    pub(crate) gesture: Option<Gesture>,
    pub(crate) alpha_hover: Option<fades::Part>,
    /// Held for the whole zoom gesture so a momentum flick cannot walk the
    /// point it is zooming about.
    pub(crate) anchor: Option<Anchor>,
    pub(crate) zoom_motion: Option<zoom_motion::Zoom>,
    /// A scrub writes the playhead every move and the transport at most once
    /// per `SEEK_THROTTLE`: the picture is free, the IPC is not.
    pub(crate) seek_pending: Option<f32>,
    pub(crate) seek_at: Option<Instant>,
    /// The canvas as it was last laid out, in points.
    pub(crate) size: Cell<[f32; 2]>,
    /// A flag rather than a queue of edits: a write sends everything that
    /// differs from the saved base, so there is only ever one thing owed.
    pub(crate) dirty: bool,
    /// Serialized: two writes against one base in the air at once would land
    /// in an order nobody chose.
    pub(crate) saving: bool,
    /// A reload read that saw this change under it may hold the document from
    /// before our own write.
    pub(crate) writes: u64,
    pub(crate) load_failed: bool,
    pub(crate) loaded: bool,
    pub(crate) audition: crate::composite::Audition,
    pub(crate) composited: Option<Rc<[Clip]>>,
    /// One composite at a time: two installs racing would leave whichever
    /// landed later lighting the rig.
    pub(crate) compositing: bool,
    pub(crate) compositing_sent: Option<Rc<[Clip]>>,
    pub(crate) surface: Surface,
    pub(crate) sheet: luma_arrange_sheet::State,
    /// Bumped on every change the timeline's elements show; the subtree is
    /// reused while it holds.
    pub(crate) rev: u64,
}

pub(crate) struct Surface {
    pub(crate) canvas: LiveRev,
    pub(crate) scene: Rc<RefCell<paint::Scene>>,
    pub(crate) lanes: Live<[f32; 2]>,
    pub(crate) ruler: Live<[f32; 2]>,
    pub(crate) playhead: Live<[f32; 2]>,
    pub(crate) minimap_lens: Live<[f32; 2]>,
    /// The horizontal span, in content pixels, the elements were built for.
    pub(crate) built: Cell<(f32, f32)>,
}

impl Default for Surface {
    fn default() -> Self {
        Self {
            canvas: LiveRev::new(),
            scene: Rc::default(),
            lanes: Live::new([0., 0.]),
            ruler: Live::new([0., 0.]),
            playhead: Live::new([0., 0.]),
            minimap_lens: Live::new([0., 0.]),
            built: Cell::new((0., 0.)),
        }
    }
}

/// `start` and `end` are stored as the gesture produced them, not normalised,
/// because a right-to-left sweep is a real cursor and every reader takes its
/// own min and max. Normalising here would quietly change which end a later
/// edit anchors to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cursor {
    pub(crate) row: usize,
    pub(crate) row_end: Option<usize>,
    pub(crate) start: f64,
    pub(crate) end: Option<f64>,
    pub(crate) audio: bool,
}

impl Cursor {
    pub(crate) fn over(clip: &Clip) -> Self {
        Self {
            row: clip.row,
            row_end: None,
            start: clip.start,
            end: Some(clip.end),
            audio: false,
        }
    }

    pub(crate) fn audio_at(start: f64) -> Self {
        Self {
            row: 0,
            row_end: None,
            start,
            end: None,
            audio: true,
        }
    }

    pub(crate) fn span(self) -> Option<(f64, f64)> {
        self.end
            .filter(|&end| end != self.start)
            .map(|end| (self.start.min(end), self.start.max(end)))
    }

    pub(crate) fn rows(self) -> (usize, usize) {
        let end = self.row_end.unwrap_or(self.row);
        (self.row.min(end), self.row.max(end))
    }
}

#[derive(Default)]
pub(crate) struct Transport {
    pub(crate) clock: playback_clock::Clock,
    pub(crate) playing: bool,
    pub(crate) position: f32,
    pub(crate) duration: f32,
    pub(crate) session: Option<u64>,
    pub(crate) ready: bool,
    pub(crate) polling: u64,
    pub(crate) status_second: u64,
}

/// 30 Hz: twice the rate the desktop app's broadcaster emits at, because a
/// poll's phase is arbitrary and halving the period halves the worst-case lag.
pub(crate) const POLL: Duration = Duration::from_millis(33);

impl Editor {
    pub(crate) fn new(target: &Target, score: Score) -> Self {
        let Target::Score { venue, track, .. } = target else {
            unreachable!("an editor is opened for a score");
        };
        Self {
            track_id: track.clone(),
            venue_id: venue.clone(),
            score,
            waveform: None,
            peaks: None,
            gpu: None,
            minimap_drag: None,
            beats: None,
            beat_verdict: BeatValidationVerdict::Unreviewed,
            beat_reason: None,
            beat_reason_menu: false,
            beat_validation_pending: false,
            grid_edit: None,
            clips: Vec::new().into(),
            graph_score: None,
            previews: HashMap::new(),
            preview_inflight: HashSet::new(),
            preview_failed: HashSet::new(),
            preview_queued: HashSet::new(),
            history: History::default(),
            clipboard: None,
            loop_region: None,
            menu: None,
            timeline_menu: None,
            comment: None,
            send_comments: false,
            bad_clips: HashSet::new(),
            selected: Vec::new(),
            graph_open: false,
            pressed_clip: None,
            cursor: None,
            follow: false,
            view: View::default(),
            transport: Transport::default(),
            gesture: None,
            alpha_hover: None,
            anchor: None,
            zoom_motion: None,
            seek_pending: None,
            seek_at: None,
            size: Cell::new([0., 0.]),
            dirty: false,
            saving: false,
            writes: 0,
            load_failed: false,
            loaded: false,
            audition: Default::default(),
            composited: None,
            compositing: false,
            compositing_sent: None,
            surface: Surface::default(),
            sheet: luma_arrange_sheet::State::default(),
            rev: 0,
        }
    }

    pub(crate) fn target(&self) -> Target {
        Target::Score {
            venue: self.venue_id.clone(),
            track: self.track_id.clone(),
            score: self.score.id.clone(),
        }
    }

    pub(crate) fn score_label(&self) -> String {
        format!("#{}", self.score.ordinal)
    }

    pub(crate) fn score_title(&self) -> String {
        self.score
            .name
            .clone()
            .unwrap_or_else(|| self.score_label())
    }

    /// An adjustment's preview is not a score: its clips are on a grid
    /// nothing has saved.
    pub(crate) fn exportable(&self) -> bool {
        self.transport.duration > 0. && !self.adjusting_grid()
    }

    pub(crate) fn agent_context(&self) -> luma_lib::agent::EditorState {
        let cursor = self.cursor.map(|cursor| {
            let (first_lane, last_lane) = cursor.rows();
            let (start, end) = match cursor.span() {
                Some((start, end)) => (start, Some(end)),
                None => (cursor.start, None),
            };
            luma_lib::agent::CursorSpan {
                start,
                end,
                first_lane,
                last_lane,
                audio: cursor.audio,
            }
        });
        let clips = self.clips.iter().map(|clip| luma_lib::agent::ClipSpan {
            id: clip.id.to_string(),
            name: clip.label.to_string(),
            lane: clip.row,
            z: clip.z,
            start: clip.start,
            end: clip.end,
            selected: self.selected.contains(&clip.id),
        });
        luma_lib::agent::EditorState::capture(
            f64::from(self.transport.position),
            cursor,
            clips,
            self.beats.as_deref(),
        )
    }

    /// **The only way the clip list changes**, which is what makes "a lane is
    /// a function of every clip's priority" a fact rather than a convention,
    /// keeps [`Editor::dirty`] from being something a caller can forget, and is
    /// where a score that is not the reader's stays as it was read: no gesture
    /// or command changes it, so none owes a write the backend would refuse.
    /// The clips stay put while the beat grid is being adjusted too: what is
    /// on screen then is a preview of them on another grid.
    pub(crate) fn replace_clips(&mut self, mut clips: Vec<Clip>) {
        if !self.score.editable || self.adjusting_grid() {
            return;
        }
        assign_rows(&mut clips);
        self.clips = clips.into();
        self.audition.retain(&self.clips);
        self.dirty = true;
    }

    pub(crate) fn deselect(&mut self) {
        self.selected.clear();
        self.cursor = None;
        self.graph_open = false;
    }

    /// A selection the graph was opened on can be emptied from elsewhere (an
    /// undo, the agent deleting the clip), and then the timeline is what is
    /// left to show. `playback::on_frame` then closes the page for good, rather
    /// than leaving it to spring back on the next clip a click selects.
    pub(crate) fn clip_graph_shown(&self) -> bool {
        self.graph_open && !self.selected.is_empty()
    }

    pub(crate) fn width(&self) -> f32 {
        self.size.get()[0]
    }

    pub(crate) fn height(&self) -> f32 {
        self.size.get()[1]
    }

    pub(crate) fn layout(&self) -> Layout {
        Layout::new(lane_count(&self.clips), self.height(), self.view)
    }

    pub(crate) fn visible(&self) -> (f64, f64) {
        self.view.visible(self.width())
    }
}

#[cfg(test)]
mod tests {
    use super::Cursor;

    #[test]
    fn a_vertical_sweep_is_a_line_over_its_lanes() {
        let sweep = |end: f64| Cursor {
            row: 1,
            row_end: Some(3),
            start: 4.,
            end: Some(end),
            audio: false,
        };
        assert_eq!(sweep(4.).span(), None);
        assert_eq!(sweep(4.).rows(), (1, 3));
        assert_eq!(sweep(2.).span(), Some((2., 4.)));
    }
}
