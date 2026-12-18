//! Editor context is captured in the durable user turn, never in tool arguments.
//!
//! The system prompt stays the same for the whole thread, so its cache holds.

use std::fmt::Write as _;

use crate::controls::perform as names;
use crate::models::agent_threads::AgentThread;
use crate::models::beat_grid::BeatGrid;
use crate::models::groups::FixtureGroup;
use crate::models::perform::{
    Cell, CellContent, PerformClock, PerformLayout, PerformPattern, PerformSource, PerformState,
};
use crate::services::groups::GroupNames;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use super::hand_edits;
use super::model::ContentBlock;
use super::transcript::{AgentChatMessage, AgentChatPart, Role};
use super::{Page, TurnContext, UserPrompt};
use crate::storage::StorageRoot;

pub const PART_TYPE: &str = "data-luma-context";

/// At most this many clips are listed for one place: the timeline as it stood
/// when the message was sent, or when a comment in it was written.
pub const MAX_CLIPS: usize = 40;

pub const MAX_PLAYING: usize = 40;

/// Times are seconds from the
/// start of the track.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EditorState {
    pub playhead: TimePoint,
    pub cursor: Option<EditorCursor>,
    pub clips: Vec<EditorClip>,
    #[serde(default)]
    pub clips_omitted: usize,
    /// The turn fills this in when the message arrives:
    /// the editor does not know what the agent last saw.
    #[serde(default)]
    pub hand_edits: Vec<HandEdit>,
    #[serde(default)]
    pub hand_edits_omitted: usize,
}

/// One clip the user changed by hand, where it stands now, or stood when it
/// was removed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HandEdit {
    pub id: String,
    pub name: String,
    pub start: TimePoint,
    pub end: TimePoint,
    /// `added`, `removed`, or what changed: `moved, look`.
    pub change: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TimePoint {
    pub seconds: f64,
    pub bar: Option<BarBeat>,
}

/// A position in bars. Bar 1 beat 1.00 is the first downbeat; a pickup before
/// it is bar 0 or lower. The model reads it as `bar.beat.16th`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BarBeat {
    pub bar: i64,
    /// From 1 up to, not including, `beats_per_bar + 1`.
    pub beat: f64,
}

/// Lanes count down from lane 0, the empty lane for new clips.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EditorCursor {
    pub start: TimePoint,
    pub end: Option<TimePoint>,
    pub first_lane: usize,
    pub last_lane: usize,
    #[serde(default)]
    pub audio: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EditorClip {
    pub id: String,
    pub name: String,
    pub lane: usize,
    /// Rows written before z was captured have none.
    #[serde(default)]
    pub z: Option<i64>,
    pub start: TimePoint,
    pub end: TimePoint,
    pub selected: bool,
}

/// A message carries the comments left since the last one.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub text: String,
    pub cursor: Option<EditorCursor>,
    pub clips: Vec<EditorClip>,
    #[serde(default)]
    pub clips_omitted: usize,
}

impl Comment {
    #[must_use]
    pub fn at(editor: EditorState) -> Self {
        Self {
            text: String::new(),
            cursor: editor.cursor,
            clips: editor.clips,
            clips_omitted: editor.clips_omitted,
        }
    }

    #[must_use]
    pub fn place(&self) -> String {
        place_labels(self.cursor.as_ref(), self.clips.len() + self.clips_omitted).join(" · ")
    }
}

/// The cursor as the editor holds it, in seconds, lowest first.
#[derive(Clone, Copy, Debug)]
pub struct CursorSpan {
    pub start: f64,
    pub end: Option<f64>,
    pub first_lane: usize,
    pub last_lane: usize,
    pub audio: bool,
}

/// One clip as the editor holds it, in seconds.
#[derive(Clone, Debug)]
pub struct ClipSpan {
    pub id: String,
    pub name: String,
    pub lane: usize,
    pub z: i64,
    pub start: f64,
    pub end: f64,
    pub selected: bool,
}

impl EditorState {
    #[must_use]
    pub fn capture(
        playhead: f64,
        cursor: Option<CursorSpan>,
        clips: impl IntoIterator<Item = ClipSpan>,
        grid: Option<&BeatGrid>,
    ) -> Self {
        let bars = grid.and_then(Bars::new);
        let at = |seconds: f64| TimePoint {
            seconds,
            bar: bars.as_ref().and_then(|bars| bars.at(seconds)),
        };
        let touched = |clip: &ClipSpan| {
            cursor.is_some_and(|cursor| {
                if cursor.audio {
                    return false;
                }
                let in_lanes = (cursor.first_lane..=cursor.last_lane).contains(&clip.lane);
                let in_time = match cursor.end {
                    Some(end) => clip.start < end && clip.end > cursor.start,
                    None => clip.start <= cursor.start && cursor.start < clip.end,
                };
                in_lanes && in_time
            })
        };
        let mut kept: Vec<ClipSpan> = clips
            .into_iter()
            .filter(|clip| clip.selected || touched(clip))
            .collect();
        kept.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.lane.cmp(&b.lane)));
        let clips_omitted = kept.len().saturating_sub(MAX_CLIPS);
        kept.truncate(MAX_CLIPS);
        Self {
            playhead: at(playhead),
            cursor: cursor.map(|cursor| EditorCursor {
                start: at(cursor.start),
                end: cursor.end.map(at),
                first_lane: cursor.first_lane,
                last_lane: cursor.last_lane,
                audio: cursor.audio,
            }),
            clips: kept
                .into_iter()
                .map(|clip| EditorClip {
                    start: at(clip.start),
                    end: at(clip.end),
                    id: clip.id,
                    name: clip.name,
                    lane: clip.lane,
                    z: Some(clip.z),
                    selected: clip.selected,
                })
                .collect(),
            clips_omitted,
            hand_edits: Vec::new(),
            hand_edits_omitted: 0,
        }
    }

    /// Nothing is recorded without a grid: a clip's place is in beats.
    pub fn note_hand_edits(&mut self, edits: Vec<hand_edits::Edit>, grid: Option<&BeatGrid>) {
        let Some(bars) = grid.and_then(Bars::new) else {
            return;
        };
        self.hand_edits_omitted = edits.len().saturating_sub(MAX_CLIPS);
        self.hand_edits = edits
            .into_iter()
            .take(MAX_CLIPS)
            .filter_map(|edit| {
                Some(HandEdit {
                    start: bars.at_beat(edit.start)?,
                    end: bars.at_beat(edit.end)?,
                    id: edit.id,
                    name: edit.name,
                    change: match edit.change {
                        hand_edits::Change::Added => "added".into(),
                        hand_edits::Change::Removed => "removed".into(),
                        hand_edits::Change::Changed(what) => what.join(", "),
                    },
                })
            })
            .collect();
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PerformView {
    /// Setup, where the set is arranged, rather than Perform, where it is
    /// played.
    pub setup: bool,
    pub page: Option<PerformPageView>,
    pub selected: Option<PerformCellView>,
    pub playing: Vec<PlayingPattern>,
    #[serde(default)]
    pub playing_omitted: usize,
    /// The groups chosen: what the next action acts on. None is everything.
    #[serde(default)]
    pub chosen: Vec<String>,
    /// The Perform master, 0–1.
    pub master: f64,
    pub clock: Option<PerformClockView>,
    pub source: Option<PerformSourceView>,
    pub decks: Vec<PerformDeckView>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PerformPageView {
    pub id: String,
    pub name: String,
    /// Counted from 1.
    pub number: usize,
    pub of: usize,
    pub columns: u16,
    pub rows: u16,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PerformCellView {
    pub id: String,
    pub column: u16,
    pub row: u16,
    pub width: u16,
    pub height: u16,
    /// `pattern <id> "<name>", selection <expression>`, `master`, `tap`,
    /// `select`, `clear`, `fader "<label>"` and what it moves, a list, or a
    /// group.
    pub holds: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlayingPattern {
    pub id: String,
    pub name: String,
    pub level: f64,
    /// The groups it plays on; empty for its own selection.
    #[serde(default)]
    pub on: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PerformClockView {
    /// The deck it follows; `None` is the tapped tempo.
    pub deck: Option<u8>,
    pub bpm: Option<f64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PerformSourceView {
    pub name: String,
    pub connected: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PerformDeckView {
    pub id: u8,
    pub title: String,
    pub artist: String,
    pub bpm: f64,
    pub playing: bool,
}

impl PerformView {
    /// Put the Perform tab's state into the shape a message carries: the
    /// page on screen (`page` indexes `layout.pages`), the selected cell, and
    /// from `live`, what plays and to what. `groups` is the venue's groups:
    /// the message names each one the set refers to.
    #[must_use]
    pub fn capture(
        setup: bool,
        layout: Option<&PerformLayout>,
        page: usize,
        selected: Option<&str>,
        patterns: &[PerformPattern],
        groups: &[FixtureGroup],
        live: Option<&PerformState>,
    ) -> Self {
        let groups = GroupNames::of_rows(groups);
        let named = |chosen: &[String]| -> Vec<String> {
            chosen.iter().map(|group| called(&groups, group)).collect()
        };
        let pages = layout.map_or(&[][..], |layout| &layout.pages[..]);
        let shown = pages.get(page.min(pages.len().saturating_sub(1)));
        let value = |name: &str, rest: f64| {
            live.and_then(|live| live.bank.controls.get(name).copied())
                .unwrap_or(rest)
        };
        let on = |button: &str| {
            live.is_some_and(|live| live.bank.buttons.get(button).is_some_and(|b| b.on()))
        };
        let mut playing: Vec<PlayingPattern> = patterns
            .iter()
            .filter(|pattern| match names::pad(pattern) {
                Some(pad) => on(&pad),
                None => live.is_some_and(|live| live.clock.is_some()),
            })
            .map(|pattern| PlayingPattern {
                id: pattern.id.clone(),
                name: pattern.name.clone(),
                level: value(&names::level(&pattern.id), 1.0),
                on: live
                    .and_then(|live| live.bank.effects.get(&pattern.id))
                    .map(|effect| named(&effect.groups))
                    .unwrap_or_default(),
            })
            .collect();
        let playing_omitted = playing.len().saturating_sub(MAX_PLAYING);
        playing.truncate(MAX_PLAYING);
        Self {
            setup,
            page: shown.map(|shown| PerformPageView {
                id: shown.id.clone(),
                name: shown.name.clone(),
                number: pages.iter().position(|one| one.id == shown.id).unwrap_or(0) + 1,
                of: pages.len(),
                columns: shown.columns,
                rows: shown.rows,
            }),
            selected: shown
                .and_then(|shown| {
                    shown
                        .cells
                        .iter()
                        .find(|cell| Some(cell.id.as_str()) == selected)
                })
                .map(|cell| PerformCellView {
                    id: cell.id.clone(),
                    column: cell.column,
                    row: cell.row,
                    width: cell.width,
                    height: cell.height,
                    holds: holds(cell, patterns, &groups),
                }),
            playing,
            playing_omitted,
            chosen: live
                .map(|live| named(&live.bank.chosen))
                .unwrap_or_default(),
            master: value(names::MASTER, 1.0),
            clock: live
                .and_then(|live| live.clock.as_ref())
                .map(|clock| match clock {
                    PerformClock::Deck { deck } => PerformClockView {
                        deck: Some(*deck),
                        bpm: live
                            .and_then(|live| live.decks.iter().find(|one| one.id == *deck))
                            .map(|one| one.bpm),
                    },
                    PerformClock::Tap(tempo) => PerformClockView {
                        deck: None,
                        bpm: Some(tempo.bpm),
                    },
                }),
            source: live.and_then(|live| {
                live.source.as_ref().map(|source| PerformSourceView {
                    name: match source {
                        PerformSource::RkbxLink { .. } => "Rekordbox (rkbx_link)",
                        PerformSource::ProDjLink { .. } => "Pro DJ Link",
                        PerformSource::StageLinq => "StageLinQ",
                        PerformSource::Virtual => "Luma's player",
                    }
                    .into(),
                    connected: live.connected,
                })
            }),
            decks: live
                .map(|live| {
                    live.decks
                        .iter()
                        .map(|deck| PerformDeckView {
                            id: deck.id,
                            title: deck.title.clone(),
                            artist: deck.artist.clone(),
                            bpm: deck.bpm,
                            playing: deck.playing,
                        })
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

fn called(groups: &GroupNames, group: &str) -> String {
    groups.name(group).unwrap_or("a deleted group").to_owned()
}

fn holds(cell: &Cell, patterns: &[PerformPattern], groups: &GroupNames) -> String {
    let name = |id: &str| {
        patterns
            .iter()
            .find(|pattern| pattern.id == id)
            .map_or_else(
                || "a deleted pattern".to_owned(),
                |pattern| format!("{:?}", pattern.name),
            )
    };
    let moves = |targets: &[crate::models::perform::ControlTarget]| {
        let targets: Vec<String> = targets
            .iter()
            .map(|target| match target {
                crate::models::perform::ControlTarget::Level { pattern_id } => {
                    format!("the level of {}", name(pattern_id))
                }
                crate::models::perform::ControlTarget::Node { pattern_id, node } => {
                    format!("{node} of {}", name(pattern_id))
                }
                crate::models::perform::ControlTarget::Named { name } => {
                    format!("control {name}")
                }
            })
            .collect();
        targets.join(", ")
    };
    match &cell.content {
        CellContent::Pattern { pattern_id } => {
            match patterns.iter().find(|p| &p.id == pattern_id) {
                Some(pattern) => format!(
                    "pattern {} {:?}, selection {}",
                    pattern.id,
                    pattern.name,
                    groups.spell(&pattern.selection)
                ),
                None => format!("pattern {pattern_id}, deleted"),
            }
        }
        CellContent::Master => "master".into(),
        CellContent::Tap => "tap".into(),
        CellContent::Fader { label, targets } => {
            if targets.is_empty() {
                format!("fader {label:?}, moving nothing")
            } else {
                format!("fader {label:?}, moving {}", moves(targets))
            }
        }
        CellContent::Select => "select".into(),
        CellContent::Clear => "clear".into(),
        CellContent::List {
            label,
            values,
            fade,
            unit,
            targets,
            step,
        } => {
            let unit = match unit {
                luma_patterns::press::TimeUnit::Beats => "beats",
                luma_patterns::press::TimeUnit::Seconds => "seconds",
            };
            let colors = cell.content.colors();
            let setting = match (targets.is_empty(), colors) {
                (false, _) => format!("setting {}", moves(targets)),
                (true, true) => "setting the base color".to_owned(),
                (true, false) => "setting nothing".to_owned(),
            };
            let step = step.map_or(String::new(), |step| {
                format!(
                    ", the next every {} bars{}",
                    step.bars,
                    if step.loops { ", looping" } else { "" }
                )
            });
            let kind = if colors { "colors" } else { "numbers" };
            format!(
                "list {label:?}, {} {kind}, {setting}, fading over {fade} {unit}{step}",
                values.len()
            )
        }
        CellContent::Group { label, group } if label.is_empty() => {
            format!("group {}", called(groups, group))
        }
        CellContent::Group { label, group } => {
            format!("group {label:?}, {}", called(groups, group))
        }
    }
}

/// A beat grid read as bars, as the editor ruler draws them: bar n starts at
/// the n-th detected downbeat, and beats inside a bar are the detected beats.
/// Before the first downbeat and after the last, bars are `beats_per_bar`
/// beats long. `luma_exec/track.py` `BarGrid` is the same rule.
struct Bars {
    timeline: luma_patterns::BeatTimeline,
    /// Where each bar starts, in beats from the first downbeat.
    starts: Vec<f64>,
    beats_per_bar: f64,
}

impl Bars {
    fn new(grid: &BeatGrid) -> Option<Self> {
        if grid.beats_per_bar <= 0 {
            return None;
        }
        let timeline = grid.timeline().ok()?;
        let mut starts = grid
            .downbeats
            .iter()
            .map(|time| timeline.beat_at(f64::from(*time)).ok())
            .collect::<Option<Vec<f64>>>()?;
        if starts.is_empty() {
            starts.push(0.0);
        }
        Some(Self {
            timeline,
            starts,
            beats_per_bar: f64::from(grid.beats_per_bar),
        })
    }

    /// The beat where a bar (from 1) starts.
    #[allow(clippy::cast_precision_loss)]
    fn start(&self, bar: i64) -> f64 {
        let (first, last) = (self.starts[0], self.starts[self.starts.len() - 1]);
        let index = bar - 1;
        let count = self.starts.len() as i64;
        match usize::try_from(index) {
            Err(_) => first + index as f64 * self.beats_per_bar,
            Ok(i) if i < self.starts.len() => self.starts[i],
            Ok(_) => last + (index - count + 1) as f64 * self.beats_per_bar,
        }
    }

    /// The bar (from 1) that holds a beat.
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    fn bar_at(&self, beat: f64) -> i64 {
        let (first, last) = (self.starts[0], self.starts[self.starts.len() - 1]);
        if beat < first {
            1 - ((first - beat) / self.beats_per_bar - 1e-9).ceil() as i64
        } else if beat >= last {
            self.starts.len() as i64 + ((beat - last) / self.beats_per_bar + 1e-9).floor() as i64
        } else {
            self.starts.partition_point(|start| *start <= beat) as i64
        }
    }

    fn at(&self, seconds: f64) -> Option<BarBeat> {
        Some(self.position(self.timeline.beat_at(seconds).ok()?))
    }

    fn at_beat(&self, beat: f64) -> Option<TimePoint> {
        Some(TimePoint {
            seconds: self.timeline.seconds_at(beat).ok()?,
            bar: Some(self.position(beat)),
        })
    }

    fn position(&self, beat: f64) -> BarBeat {
        let mut bar = self.bar_at(beat);
        // Rounded to what is shown (a hundredth of a 16th) first, so the end
        // of a bar never prints as 16th 5 of its last beat.
        let mut within = ((beat - self.start(bar)) * 400.0).round() / 400.0;
        if within >= ((self.start(bar + 1) - self.start(bar)) * 400.0).round() / 400.0 {
            bar += 1;
            within = 0.0;
        }
        BarBeat {
            bar,
            beat: within + 1.0,
        }
    }
}

#[must_use]
pub fn of_message(message: &AgentChatMessage) -> Option<TurnContext> {
    message.parts.iter().find_map(|part| match part {
        AgentChatPart::Unknown(value) if value["type"] == PART_TYPE => {
            serde_json::from_value(value["data"].clone()).ok()
        }
        _ => None,
    })
}

#[must_use]
pub fn said(text: &str, context: Option<&TurnContext>) -> String {
    let comments = context
        .into_iter()
        .flat_map(|context| &context.comments)
        .map(|comment| format!("{}:\n{}", comment.place(), comment.text));
    std::iter::once(text.to_owned())
        .filter(|text| !text.is_empty())
        .chain(comments)
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[must_use]
pub fn words_of(message: &AgentChatMessage) -> String {
    let comments = of_message(message)
        .into_iter()
        .flat_map(|context| context.comments)
        .map(|comment| comment.text);
    std::iter::once(message.text())
        .filter(|text| !text.is_empty())
        .chain(comments)
        .collect::<Vec<_>>()
        .join("\n")
}

#[must_use]
pub fn part(context: &TurnContext) -> AgentChatPart {
    AgentChatPart::Unknown(serde_json::json!({ "type": PART_TYPE, "data": context }))
}

#[must_use]
pub fn user_message(id: impl Into<String>, prompt: &UserPrompt) -> AgentChatMessage {
    let mut message = AgentChatMessage::user(id, prompt.text.clone());
    message.parts.extend(
        prompt
            .attachments
            .iter()
            .cloned()
            .map(AgentChatPart::Attachment),
    );
    message.parts.extend(prompt.context.as_ref().map(part));
    message
}

/// What the model reads for a prompt not yet in the transcript: a steer.
#[must_use]
pub fn prompt_blocks(prompt: &UserPrompt, storage: &StorageRoot) -> Vec<ContentBlock> {
    message_blocks(&user_message(String::new(), prompt), storage)
}

/// What the model reads for a user row: its words, the files added to it,
/// then what the editor showed.
#[must_use]
pub fn message_blocks(message: &AgentChatMessage, storage: &StorageRoot) -> Vec<ContentBlock> {
    let text = message.text();
    std::iter::once(text)
        .filter(|text| !text.is_empty())
        .map(ContentBlock::Text)
        .chain(
            message
                .attachments()
                .flat_map(|attachment| attachment.blocks(storage)),
        )
        .chain(
            of_message(message)
                .as_ref()
                .map(|context| ContentBlock::Text(render(context))),
        )
        .collect()
}

#[must_use]
pub fn render(context: &TurnContext) -> String {
    let mut out = String::from("<editor-context>\n");
    let ids: Vec<String> = context
        .scope
        .iter()
        .flat_map(|scope| {
            let track = (scope.subject_kind == super::SubjectKind::Track)
                .then(|| ("Track", scope.subject_id.clone()));
            [
                track,
                scope.venue_id.clone().map(|id| ("Venue", id)),
                scope.score_id.clone().map(|id| ("Score", id)),
            ]
        })
        .flatten()
        .map(|(name, id)| format!("{name}: {id}"))
        .collect();
    if ids.is_empty() {
        out.push_str("No track or venue is open.\n");
    } else {
        let _ = writeln!(out, "{}", ids.join("  "));
    }
    if let Some(page) = &context.page {
        let _ = writeln!(out, "Page: {}", page.describe());
    }
    if let Some(editor) = &context.editor {
        render_editor(&mut out, editor);
    }
    if let Some(perform) = &context.perform {
        render_perform(&mut out, perform);
    }
    render_comments(&mut out, &context.comments);
    out.push_str("</editor-context>");
    out
}

fn render_perform(out: &mut String, perform: &PerformView) {
    let view = if perform.setup { "Setup" } else { "Perform" };
    let _ = writeln!(out, "Perform tab, {view} view");
    match &perform.page {
        Some(page) => {
            let _ = writeln!(
                out,
                "Page {} {:?} ({} of {}), {} columns by {} rows",
                page.id, page.name, page.number, page.of, page.columns, page.rows
            );
        }
        None => out.push_str("No page yet\n"),
    }
    if let Some(cell) = &perform.selected {
        let _ = writeln!(
            out,
            "Selected cell: {} at column {}, row {}, {} by {}: {}",
            cell.id, cell.column, cell.row, cell.width, cell.height, cell.holds
        );
    }
    let total = perform.playing.len() + perform.playing_omitted;
    if total == 0 {
        out.push_str("Playing: nothing\n");
    } else {
        let _ = writeln!(out, "Playing ({total}):");
        for pattern in &perform.playing {
            let on = if pattern.on.is_empty() {
                String::new()
            } else {
                format!(" on {}", pattern.on.join(", "))
            };
            let _ = writeln!(
                out,
                "- {} {:?}{on} at level {:.2}",
                pattern.id, pattern.name, pattern.level
            );
        }
        if perform.playing_omitted > 0 {
            let _ = writeln!(out, "…and {} more", perform.playing_omitted);
        }
    }
    if !perform.chosen.is_empty() {
        let _ = writeln!(out, "Chosen: {}", perform.chosen.join(", "));
    }
    let _ = writeln!(out, "Master: {:.2}", perform.master);
    if let Some(clock) = &perform.clock {
        let bpm = clock
            .bpm
            .map(|bpm| format!(", {bpm:.1} BPM"))
            .unwrap_or_default();
        let _ = match clock.deck {
            Some(deck) => writeln!(out, "Clock: deck {deck}{bpm}"),
            None => writeln!(out, "Clock: tapped tempo{bpm}"),
        };
    }
    if let Some(source) = &perform.source {
        let state = if source.connected { "up" } else { "not up" };
        let _ = writeln!(out, "Following: {}, {state}", source.name);
    }
    for deck in &perform.decks {
        let playing = if deck.playing { "playing" } else { "stopped" };
        let _ = writeln!(
            out,
            "Deck {}: {:?} by {:?}, {:.1} BPM, {playing}",
            deck.id, deck.title, deck.artist, deck.bpm
        );
    }
}

fn render_comments(out: &mut String, comments: &[Comment]) {
    if comments.is_empty() {
        return;
    }
    let _ = writeln!(out, "Comments the user wrote ({}):", comments.len());
    for (index, comment) in comments.iter().enumerate() {
        let _ = writeln!(out, "Comment {}", index + 1);
        render_place(
            out,
            comment.cursor.as_ref(),
            &comment.clips,
            comment.clips_omitted,
        );
        let _ = writeln!(out, "The user wrote: {}", comment.text);
    }
}

fn render_place(
    out: &mut String,
    cursor: Option<&EditorCursor>,
    clips: &[EditorClip],
    clips_omitted: usize,
) {
    let heading = match cursor {
        None => {
            out.push_str("Cursor: none\n");
            "Selected clips"
        }
        Some(cursor) => {
            let where_ = if cursor.audio {
                "audio".to_string()
            } else {
                lanes(cursor.first_lane, cursor.last_lane)
            };
            match cursor.end {
                None => {
                    let _ = writeln!(out, "Cursor: {}, {where_}", point(cursor.start));
                    "Clips at the cursor"
                }
                Some(end) => {
                    let _ = writeln!(out, "Selection: {}, {where_}", range(cursor.start, end));
                    "Clips in the selection"
                }
            }
        }
    };
    let total = clips.len() + clips_omitted;
    if total > 0 {
        let _ = writeln!(out, "{heading} ({total}):");
    }
    for clip in clips {
        let z = clip.z.map(|z| format!(" z {z}")).unwrap_or_default();
        let _ = writeln!(
            out,
            "- {} {:?} lane {}{z}, {}{}",
            clip.id,
            clip.name,
            clip.lane,
            range(clip.start, clip.end),
            if clip.selected { ", selected" } else { "" }
        );
    }
    if clips_omitted > 0 {
        let _ = writeln!(out, "…and {clips_omitted} more");
    }
}

fn render_editor(out: &mut String, editor: &EditorState) {
    let _ = writeln!(out, "Playhead: {}", point(editor.playhead));
    render_place(
        out,
        editor.cursor.as_ref(),
        &editor.clips,
        editor.clips_omitted,
    );
    let edited = editor.hand_edits.len() + editor.hand_edits_omitted;
    if edited == 0 {
        return;
    }
    let _ = writeln!(out, "Changed by hand since your last reply ({edited}):");
    for edit in &editor.hand_edits {
        let _ = writeln!(
            out,
            "- {} {:?} {}: {}",
            edit.id,
            edit.name,
            range(edit.start, edit.end),
            edit.change
        );
    }
    if editor.hand_edits_omitted > 0 {
        let _ = writeln!(out, "…and {} more", editor.hand_edits_omitted);
    }
}

/// The page the user message at `ix` was sent from, when it is the first
/// to name one or another than the last message that did: where its label
/// says the user wrote from. Moving between pages without writing is no
/// move.
#[must_use]
pub fn page_moved(messages: &[AgentChatMessage], ix: usize) -> Option<Page> {
    let message = messages.get(ix)?;
    if message.role != Role::User {
        return None;
    }
    let page = of_message(message)?.page?;
    let before = messages[..ix]
        .iter()
        .rev()
        .filter(|message| message.role == Role::User)
        .filter_map(of_message)
        .find_map(|context| context.page);
    (before.as_ref() != Some(&page)).then_some(page)
}

/// Comments are not among the labels: they are what the user said, see [`said`].
#[must_use]
pub fn labels(context: &TurnContext) -> Vec<String> {
    let mut labels = Vec::new();
    if let Some(editor) = &context.editor {
        labels.push(format!("Playhead {}", short(editor.playhead)));
        labels.extend(place_labels(
            editor.cursor.as_ref(),
            editor.clips.len() + editor.clips_omitted,
        ));
        let edits = editor.hand_edits.len() + editor.hand_edits_omitted;
        if edits > 0 {
            labels.push(count(edits, "hand edit", "hand edits"));
        }
    }
    if let Some(perform) = &context.perform {
        if let Some(page) = &perform.page {
            labels.push(format!("Page {}", page.name));
        }
        if perform.selected.is_some() {
            labels.push("Selected cell".into());
        }
        let playing = perform.playing.len() + perform.playing_omitted;
        if playing > 0 {
            labels.push(format!("{playing} playing"));
        }
    }
    labels
}

fn place_labels(cursor: Option<&EditorCursor>, clips: usize) -> Vec<String> {
    let cursor = cursor.map(|cursor| match cursor.end {
        Some(end) => format!("Selection {}–{}", short(cursor.start), short(end)),
        None => format!("Cursor {}", short(cursor.start)),
    });
    cursor
        .into_iter()
        .chain((clips > 0).then(|| count(clips, "clip", "clips")))
        .collect()
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn short(at: TimePoint) -> String {
    at.bar.map_or_else(|| seconds(at), bar)
}

fn seconds(at: TimePoint) -> String {
    format!("{:.2} s", at.seconds)
}

/// `bar.beat.16th`, all three from 1, as the Python tools print it: `17.2.3`,
/// or `17.2.3.5` between two 16ths.
fn bar(at: BarBeat) -> String {
    let sixteenths = ((at.beat - 1.0) * 400.0).round() / 100.0;
    let beat = (sixteenths / 4.0).floor();
    let sixteenth = format!("{:.2}", sixteenths - beat * 4.0 + 1.0);
    let sixteenth = sixteenth.trim_end_matches('0').trim_end_matches('.');
    format!("{}.{}.{sixteenth}", at.bar, beat + 1.0)
}

fn point(at: TimePoint) -> String {
    match at.bar {
        Some(position) => format!("{} ({})", seconds(at), bar(position)),
        None => seconds(at),
    }
}

/// A range includes its start and
/// excludes its end.
fn range(start: TimePoint, end: TimePoint) -> String {
    let times = format!("{} to {}", seconds(start), seconds(end));
    match (start.bar, end.bar) {
        (Some(from), Some(to)) => format!("{times} ({}-{})", bar(from), bar(to)),
        _ => times,
    }
}

fn lanes(first: usize, last: usize) -> String {
    if first == last {
        format!("lane {first}")
    } else {
        format!("lanes {first} to {last}")
    }
}

/// The thread as its current turn sees it: routed to what the latest prompt's
/// context names — nothing, for a prompt sent from no subject — so a
/// conversation's turns may move between scores, rooms and Perform sets. A
/// thread none of whose prompts carry a context (an MCP session's, a
/// subagent's first) keeps the route it was created with. Python's scope,
/// a subagent's draft and the document a turn watches are all read here, from
/// durable rows, never from what a model or a caller asserts.
pub async fn execution_thread(
    pool: &SqlitePool,
    thread_id: &str,
    principal: &str,
) -> Result<AgentThread, String> {
    Ok(execution_turn(pool, thread_id, principal).await?.0)
}

/// [`execution_thread`], and what the latest prompt was sent with.
pub async fn execution_turn(
    pool: &SqlitePool,
    thread_id: &str,
    principal: &str,
) -> Result<(AgentThread, Option<TurnContext>), String> {
    let mut thread =
        crate::database::local::agent_threads::get_thread_row(pool, thread_id, principal).await?;
    let context: Option<String> = sqlx::query_scalar(
        "WITH RECURSIVE lineage AS (
            SELECT message.id, message.parent_message_id, message.depth, message.role, message.parts_json
            FROM agent_thread_messages message
            JOIN agent_thread_transcript_heads head ON head.head_message_id = message.id
            WHERE head.thread_id = ? AND head.uid = ?
            UNION ALL
            SELECT parent.id, parent.parent_message_id, parent.depth, parent.role, parent.parts_json
            FROM agent_thread_messages parent JOIN lineage child ON parent.id = child.parent_message_id
         )
         SELECT json_extract(part.value, '$.data')
         FROM lineage, json_each(lineage.parts_json) part
         WHERE lineage.role = 'user' AND json_extract(part.value, '$.type') = ?
         ORDER BY lineage.depth DESC LIMIT 1"
    ).bind(thread_id).bind(principal).bind(PART_TYPE).fetch_optional(pool).await
        .map_err(|error| format!("read turn context: {error}"))?;
    if let Some(context) = context {
        let context: TurnContext = serde_json::from_str(&context)
            .map_err(|error| format!("invalid turn context: {error}"))?;
        apply(&mut thread, &context);
        thread.route()?;
        return Ok((thread, Some(context)));
    }
    Ok((thread, None))
}

fn apply(thread: &mut AgentThread, context: &TurnContext) {
    let scope = context.scope.as_ref();
    thread.agent_kind = scope
        .map_or("unbound", |scope| scope.agent_kind.as_str())
        .into();
    thread.subject_kind = scope.map(|scope| scope.subject_kind.as_str().into());
    thread.subject_id = scope.map(|scope| scope.subject_id.clone());
    thread.venue_id = scope.and_then(|scope| scope.venue_id.clone());
    thread.score_id = scope.and_then(|scope| scope.score_id.clone());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ThreadScope;

    fn grid() -> BeatGrid {
        BeatGrid {
            beats: (0..200).map(|beat| beat as f32 * 0.5).collect(),
            downbeats: vec![1.0],
            bpm: 120.0,
            downbeat_offset: 1.0,
            beats_per_bar: 4,
        }
    }

    fn clip(id: &str, lane: usize, start: f64, end: f64, selected: bool) -> ClipSpan {
        ClipSpan {
            id: id.into(),
            name: format!("Clip {id}"),
            lane,
            z: 10 - lane as i64,
            start,
            end,
            selected,
        }
    }

    fn track_context(editor: EditorState) -> TurnContext {
        TurnContext {
            scope: Some(ThreadScope::track("track-1", "venue-1", "score-1")),
            page: None,
            editor: Some(editor),
            perform: None,
            comments: Vec::new(),
            tabs: Vec::new(),
        }
    }

    #[test]
    fn without_a_grid_times_are_seconds_only() {
        let editor = EditorState::capture(63.4249, None, [], None);
        let text = render(&track_context(editor));
        assert_eq!(
            text,
            "<editor-context>\n\
             Track: track-1  Venue: venue-1  Score: score-1\n\
             Playhead: 63.42 s\n\
             Cursor: none\n\
             </editor-context>"
        );
    }

    #[test]
    fn hand_edits_are_told_to_the_model_and_counted_in_the_labels() {
        let grid = grid();
        let mut editor = EditorState::capture(3.0, None, [], Some(&grid));
        assert_eq!(labels(&track_context(editor.clone())), ["Playhead 2.1.1"]);
        let edit = |id: &str, start: f64, change| hand_edits::Edit {
            id: id.into(),
            name: format!("Clip {id}"),
            start,
            end: start + 4.0,
            change,
        };
        editor.note_hand_edits(
            vec![
                edit("a", 0.0, hand_edits::Change::Added),
                edit("b", 4.0, hand_edits::Change::Changed(vec!["moved", "look"])),
            ],
            Some(&grid),
        );
        let context = track_context(editor);
        let text = render(&context);
        assert!(
            text.contains(
                "Changed by hand since your last reply (2):\n\
                 - a \"Clip a\" 1.00 s to 3.00 s (1.1.1-2.1.1): added\n\
                 - b \"Clip b\" 3.00 s to 5.00 s (2.1.1-3.1.1): moved, look\n"
            ),
            "{text}"
        );
        assert_eq!(labels(&context), ["Playhead 2.1.1", "2 hand edits"]);
    }

    #[test]
    fn a_grid_gives_bar_and_beat() {
        let grid = grid();
        let editor = EditorState::capture(3.25, None, [], Some(&grid));
        assert_eq!(editor.playhead.bar, Some(BarBeat { bar: 2, beat: 1.5 }));
        assert!(render(&track_context(editor)).contains("Playhead: 3.25 s (2.1.3)"));
        let downbeat = EditorState::capture(1.0, None, [], Some(&grid));
        assert_eq!(downbeat.playhead.bar, Some(BarBeat { bar: 1, beat: 1.0 }));
    }

    #[test]
    fn a_pickup_is_bar_zero_and_never_panics() {
        let grid = grid();
        let editor = EditorState::capture(0.0, None, [], Some(&grid));
        assert_eq!(editor.playhead.bar, Some(BarBeat { bar: 0, beat: 3.0 }));
        let early = EditorState::capture(-10.0, None, [], Some(&grid));
        assert!(early
            .playhead
            .bar
            .is_some_and(|at| at.bar < 0 && (1.0..5.0).contains(&at.beat)));
    }

    #[test]
    fn a_beat_that_rounds_up_stays_in_its_bar() {
        let grid = grid();
        let editor = EditorState::capture(2.9999, None, [], Some(&grid));
        assert_eq!(editor.playhead.bar, Some(BarBeat { bar: 2, beat: 1.0 }));
    }

    #[test]
    fn bars_start_at_the_detected_downbeats_as_on_the_ruler() {
        let mut grid = grid();
        grid.downbeats = vec![1.0, 2.0, 4.0];
        let at = |seconds| {
            EditorState::capture(seconds, None, [], Some(&grid))
                .playhead
                .bar
        };
        assert_eq!(at(1.5), Some(BarBeat { bar: 1, beat: 2.0 }));
        assert_eq!(at(2.0), Some(BarBeat { bar: 2, beat: 1.0 }));
        assert_eq!(at(3.5), Some(BarBeat { bar: 2, beat: 4.0 }));
        assert_eq!(at(6.0), Some(BarBeat { bar: 4, beat: 1.0 }));
        assert_eq!(at(0.5), Some(BarBeat { bar: 0, beat: 4.0 }));
    }

    #[test]
    fn positions_read_bar_beat_sixteenth_from_one() {
        let at = |bar, beat| super::bar(BarBeat { bar, beat });
        assert_eq!(at(17, 1.0), "17.1.1");
        assert_eq!(at(17, 2.5), "17.2.3");
        assert_eq!(at(17, 4.875), "17.4.4.5");
        assert_eq!(at(0, 3.0), "0.3.1");
    }

    #[test]
    fn a_point_cursor_lists_the_clips_under_it_in_its_lane() {
        let cursor = CursorSpan {
            start: 5.0,
            end: None,
            first_lane: 2,
            last_lane: 2,
            audio: false,
        };
        let clips = [
            clip("under", 2, 4.0, 6.0, false),
            clip("other-lane", 1, 4.0, 6.0, false),
            clip("ends-here", 2, 3.0, 5.0, false),
            clip("picked", 3, 20.0, 30.0, true),
        ];
        let editor = EditorState::capture(0.0, Some(cursor), clips, None);
        let ids: Vec<_> = editor.clips.iter().map(|clip| clip.id.as_str()).collect();
        assert_eq!(ids, ["under", "picked"]);
        let text = render(&track_context(editor));
        assert!(text.contains("Cursor: 5.00 s, lane 2\n"), "{text}");
        assert!(text.contains("Clips at the cursor (2):\n"), "{text}");
        assert!(
            text.contains("- under \"Clip under\" lane 2 z 8, 4.00 s to 6.00 s\n"),
            "{text}"
        );
        assert!(
            text.contains("- picked \"Clip picked\" lane 3 z 7, 20.00 s to 30.00 s, selected\n")
        );
    }

    #[test]
    fn a_range_lists_overlapping_clips_in_its_lanes() {
        let grid = grid();
        let cursor = CursorSpan {
            start: 3.0,
            end: Some(5.0),
            first_lane: 1,
            last_lane: 3,
            audio: false,
        };
        let clips = [
            clip("late", 3, 4.5, 9.0, false),
            clip("early", 1, 1.0, 3.5, false),
            clip("touching", 2, 5.0, 6.0, false),
            clip("below", 4, 3.0, 5.0, false),
        ];
        let editor = EditorState::capture(4.0, Some(cursor), clips, Some(&grid));
        let ids: Vec<_> = editor.clips.iter().map(|clip| clip.id.as_str()).collect();
        assert_eq!(ids, ["early", "late"], "sorted by start");
        let text = render(&track_context(editor));
        assert!(
            text.contains("Selection: 3.00 s to 5.00 s (2.1.1-3.1.1), lanes 1 to 3\n"),
            "{text}"
        );
        assert!(text.contains("Clips in the selection (2):\n"), "{text}");
    }

    #[test]
    fn the_list_is_capped_and_says_how_many_are_left_out() {
        let clips = (0..55).map(|at| clip(&format!("c{at}"), 1, f64::from(at), 100.0, true));
        let editor = EditorState::capture(0.0, None, clips, None);
        assert_eq!(editor.clips.len(), MAX_CLIPS);
        assert_eq!(editor.clips_omitted, 55 - MAX_CLIPS);
        let text = render(&track_context(editor));
        assert!(text.contains("Selected clips (55):\n"), "{text}");
        assert!(text.contains("\n…and 15 more\n</editor-context>"), "{text}");
    }

    fn group(id: &str, name: &str) -> FixtureGroup {
        FixtureGroup {
            id: id.into(),
            uid: None,
            venue_id: "venue-1".into(),
            name: Some(name.into()),
            axis_lr: None,
            axis_fb: None,
            axis_ab: None,
            movement_config: None,
            display_order: 0,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn perform_pattern(id: &str, name: &str) -> PerformPattern {
        let preset = luma_patterns::presets().clip("Wash").expect("Wash");
        PerformPattern {
            id: id.into(),
            venue_id: "venue-1".into(),
            name: name.into(),
            selection: luma_patterns::Selection::groups(["group-front"]),
            z_index: 0,
            blend_mode: preset.blend_mode,
            seed: 1,
            graph: preset.graph.clone().with_pad(),
        }
    }

    #[test]
    fn a_perform_message_says_what_is_on_screen_and_what_plays() {
        let patterns = [
            perform_pattern("p1", "Warm wash"),
            perform_pattern("p2", "Strobe"),
        ];
        let mut layout = PerformLayout::generated(&patterns);
        layout.pages[0].name = "Main".into();
        let selected = layout.pages[0].cells[0].id.clone();
        let on = luma_patterns::press::Button {
            press: Default::default(),
            gate: Some(luma_patterns::press::Gate {
                on_for: 1.0,
                off_for: None,
            }),
        };
        let live = PerformState::off(
            0.0,
            Some(PerformClock::Tap(crate::models::perform::Tempo {
                bpm: 124.0,
                beat: 3.0,
            })),
            crate::controls::Playing {
                controls: [(names::level("p1"), 0.5), (names::MASTER.to_owned(), 0.8)].into(),
                buttons: [(names::pad(&patterns[0]).expect("a pad"), on)].into(),
                effects: [(
                    "p1".to_owned(),
                    crate::controls::Played {
                        groups: vec!["group-front".into()],
                        below: false,
                    },
                )]
                .into(),
                chosen: vec!["group-back".into()],
                ..Default::default()
            },
            Default::default(),
        );
        let view = PerformView::capture(
            true,
            Some(&layout),
            0,
            Some(&selected),
            &patterns,
            &[
                group("group-front", "front_wash"),
                group("group-back", "back"),
            ],
            Some(&live),
        );
        assert_eq!(view.playing.len(), 1, "only the pattern whose pad is on");
        let text = render(&TurnContext {
            scope: Some(ThreadScope::perform("venue-1")),
            page: None,
            editor: None,
            perform: Some(view),
            comments: Vec::new(),
            tabs: Vec::new(),
        });
        assert!(
            text.starts_with("<editor-context>\nVenue: venue-1\n"),
            "{text}"
        );
        assert!(text.contains("Perform tab, Setup view\n"), "{text}");
        assert!(text.contains("\"Main\" (1 of 1)"), "{text}");
        assert!(
            text.contains(
                "at column 0, row 0, 1 by 1: pattern p1 \"Warm wash\", selection front_wash"
            ),
            "{text}"
        );
        assert!(
            text.contains("- p1 \"Warm wash\" on front_wash at level 0.50\n"),
            "{text}"
        );
        assert!(!text.contains("Strobe\" at level"), "{text}");
        assert!(text.contains("Chosen: back\n"), "{text}");
        assert!(text.contains("Master: 0.80\n"), "{text}");
        assert!(text.contains("Clock: tapped tempo, 124.0 BPM\n"), "{text}");
    }

    #[test]
    fn comments_are_told_with_the_place_each_is_about() {
        let grid = grid();
        let at = |start, end, text: &str| {
            let cursor = CursorSpan {
                start,
                end,
                first_lane: 0,
                last_lane: usize::from(end.is_some()),
                audio: false,
            };
            let clips = [clip("a", 1, 3.0, 5.0, false)];
            Comment {
                text: text.into(),
                ..Comment::at(EditorState::capture(9.0, Some(cursor), clips, Some(&grid)))
            }
        };
        let mut context = track_context(EditorState::capture(9.0, None, [], Some(&grid)));
        context.comments = vec![
            at(3.0, Some(5.0), "too busy\ncalm it down"),
            at(7.0, None, "drop here"),
        ];
        let text = render(&context);
        assert!(
            text.ends_with(
                "Comments the user wrote (2):\n\
                 Comment 1\n\
                 Selection: 3.00 s to 5.00 s (2.1.1-3.1.1), lanes 0 to 1\n\
                 Clips in the selection (1):\n\
                 - a \"Clip a\" lane 1 z 9, 3.00 s to 5.00 s (2.1.1-3.1.1)\n\
                 The user wrote: too busy\ncalm it down\n\
                 Comment 2\n\
                 Cursor: 7.00 s (4.1.1), lane 0\n\
                 The user wrote: drop here\n\
                 </editor-context>"
            ),
            "{text}"
        );
        let storage = StorageRoot::from_path(std::env::temp_dir());
        assert_eq!(
            prompt_blocks(
                &UserPrompt {
                    text: String::new(),
                    context: Some(context.clone()),
                    attachments: Vec::new(),
                },
                &storage
            ),
            [ContentBlock::Text(text)]
        );
        assert_eq!(
            said("", Some(&context)),
            "Selection 2.1.1–3.1.1 · 1 clip:\ntoo busy\ncalm it down\n\n\
             Cursor 4.1.1:\ndrop here"
        );
        let message = user_message(
            "u",
            &UserPrompt {
                text: "and louder".into(),
                context: Some(context),
                attachments: Vec::new(),
            },
        );
        assert_eq!(
            words_of(&message),
            "and louder\ntoo busy\ncalm it down\ndrop here"
        );
    }

    #[test]
    fn an_old_context_row_still_parses() {
        let mut old = serde_json::to_value(TurnContext {
            scope: Some(ThreadScope::track("track-1", "venue-1", "score-1")),
            page: None,
            editor: None,
            perform: None,
            comments: Vec::new(),
            tabs: Vec::new(),
        })
        .expect("context");
        let object = old.as_object_mut().expect("object");
        object.remove("editor");
        object.remove("perform");
        object.remove("comments");
        let context: TurnContext = serde_json::from_value(old).expect("old row");
        assert!(context.editor.is_none());
        let message = AgentChatMessage {
            id: "u".into(),
            role: super::super::Role::User,
            parts: vec![AgentChatPart::Text { text: "hi".into() }, part(&context)],
        };
        let storage = StorageRoot::from_path(std::env::temp_dir());
        let blocks = message_blocks(&message, &storage);
        assert_eq!(blocks[0], ContentBlock::Text("hi".into()));
        assert!(
            matches!(&blocks[1], ContentBlock::Text(text) if text.contains("Track: track-1")),
            "{blocks:?}"
        );
        let empty = TurnContext {
            scope: None,
            page: None,
            editor: None,
            perform: None,
            comments: Vec::new(),
            tabs: Vec::new(),
        };
        assert!(render(&empty).contains("No track or venue is open."));
    }

    #[test]
    fn a_message_names_its_page_first_and_when_it_moved() {
        let said = |id: &str, page: Option<Page>| AgentChatMessage {
            id: id.into(),
            role: Role::User,
            parts: vec![
                AgentChatPart::Text { text: id.into() },
                part(&TurnContext {
                    scope: None,
                    page,
                    editor: None,
                    perform: None,
                    comments: Vec::new(),
                    tabs: Vec::new(),
                }),
            ],
        };
        let reply = AgentChatMessage {
            id: "reply".into(),
            role: Role::Assistant,
            parts: vec![AgentChatPart::Text { text: "ok".into() }],
        };
        let score = Page::Score {
            track_id: "t".into(),
            score_id: "s".into(),
        };
        let messages = [
            said("first", Some(Page::Rig)),
            reply.clone(),
            said("again", Some(Page::Rig)),
            said("nowhere", None),
            said("moved", Some(score.clone())),
            reply,
            said("back", Some(Page::Rig)),
        ];
        let moved: Vec<_> = (0..messages.len())
            .map(|ix| page_moved(&messages, ix))
            .collect();
        assert_eq!(
            moved,
            [
                Some(Page::Rig),
                None,
                None,
                None,
                Some(score),
                None,
                Some(Page::Rig)
            ]
        );
    }
}
