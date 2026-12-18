use std::collections::HashMap;
use std::mem::discriminant;
use std::time::{Duration, Instant};

use luma_core::library::LibraryError;
use luma_core::shell::Gate;
use luma_core::tracks::InFlight;
use luma_core::{Event, Luma};
use luma_lib::models::background::{BackgroundWork, JobKind, JobState};
use luma_lib::models::sync::{SyncStatus, SyncSummary};
use rune::Tx;

/// A quick background sync should not flash the bar at every edit.
const SYNCING_HOLD: Duration = Duration::from_millis(800);
/// Connecting at launch, or riding out one dropped request, is not worth a
/// word.
const OFFLINE_HOLD: Duration = Duration::from_secs(3);
const BACKLOG: usize = 10;
const WORK_HOLD: Duration = Duration::from_millis(800);

const BUSY_POLL: Duration = Duration::from_millis(500);
const IDLE_POLL: Duration = Duration::from_millis(1000);

#[derive(Default)]
pub struct Status {
    pub sync: SyncState,
    pub background: BackgroundState,
    pub refusals_open: bool,
    pub work_open: bool,
}

pub struct SyncState {
    pub status: SyncStatus,
    pub shown: SyncSummary,
    held_since: Option<(std::mem::Discriminant<SyncSummary>, Instant)>,
    read_error: Option<String>,
}

impl Default for SyncState {
    fn default() -> Self {
        Self {
            status: SyncStatus::default(),
            shown: SyncSummary::UpToDate,
            held_since: None,
            read_error: None,
        }
    }
}

impl SyncState {
    fn observe(&mut self, status: SyncStatus, now: Instant) -> bool {
        let summary = status.summary();
        let hold = match summary {
            SyncSummary::UpToDate | SyncSummary::NotSaved { .. } | SyncSummary::UpdateRequired => {
                None
            }
            SyncSummary::Syncing if status.pending_uploads >= BACKLOG => None,
            SyncSummary::Syncing => Some(SYNCING_HOLD),
            SyncSummary::Offline { .. } => Some(OFFLINE_HOLD),
        };
        let kind = discriminant(&summary);
        let shown = match hold {
            _ if discriminant(&self.shown) == kind => summary,
            None => summary,
            Some(hold) => {
                let since = match self.held_since {
                    Some((held, since)) if held == kind => since,
                    _ => now,
                };
                self.held_since = Some((kind, since));
                if now.duration_since(since) >= hold {
                    summary
                } else {
                    self.shown
                }
            }
        };
        if discriminant(&shown) == kind {
            self.held_since = None;
        }
        let changed = shown != self.shown || status != self.status;
        self.shown = shown;
        self.status = status;
        changed
    }
}

#[derive(Default)]
pub struct BackgroundState {
    pub work: BackgroundWork,
    pub shown: Option<String>,
    since: Option<Instant>,
    read_error: Option<String>,
}

impl BackgroundState {
    fn observe(&mut self, work: BackgroundWork, now: Instant) -> bool {
        let shown = match (work.summary(), &self.shown) {
            (None, _) => {
                self.since = None;
                None
            }
            (Some(summary), Some(_)) => Some(summary),
            (Some(summary), None) => {
                let since = *self.since.get_or_insert(now);
                (now.duration_since(since) >= WORK_HOLD).then_some(summary)
            }
        };
        if shown.is_some() {
            self.since = None;
        }
        let changed = shown != self.shown || work != self.work;
        self.shown = shown;
        self.work = work;
        changed
    }
}

fn status(s: &mut Luma) -> &mut Status {
    s.area_mut::<Status>()
}

pub fn watch_sync(s: &mut Luma) {
    if !s.library.cloud_sync_enabled() {
        return;
    }
    let read = s.library.sync_status();
    s.spawn_if(read, |s, result, tx| {
        let state = &mut status(s).sync;
        let was_required = state.status.update_required;
        let changed = match result {
            Ok(read) => {
                state.read_error = None;
                state.observe(read, Instant::now())
            }
            Err(error) => {
                let error = error.to_string();
                if state.read_error.as_ref() != Some(&error) {
                    log::warn!("[sync] could not read the sync status: {error}");
                    state.read_error = Some(error);
                }
                false
            }
        };
        let state = &status(s).sync;
        if !matches!(state.shown, SyncSummary::NotSaved { .. }) {
            status(s).refusals_open = false;
        }
        let state = &status(s).sync;
        let busy =
            state.status.uploading || state.status.downloading || state.status.media.is_some();
        s.after_if(if busy { BUSY_POLL } else { IDLE_POLL }, |s, _| {
            watch_sync(s);
            false
        });
        let required = status(s).sync.status.update_required;
        if required && !was_required {
            luma_settings::fetch_required_update(s);
        }
        let gate = s.shell.gate;
        gate_on_update(s, required);
        crate::quit::sync_changed(s, tx);
        changed || s.shell.gate != gate
    });
}

fn in_flight(work: &BackgroundWork) -> HashMap<String, InFlight> {
    work.jobs
        .iter()
        .filter(|job| {
            job.kind == JobKind::Analysis
                && matches!(job.state, JobState::Running | JobState::Queued)
        })
        .filter_map(|job| {
            let track = InFlight {
                doing: job.what.clone(),
                unheard: job.unheard,
            };
            Some((job.track_id.clone()?, track))
        })
        .collect()
}

pub fn watch_background(s: &mut Luma) {
    let read = s.library.background_work();
    s.spawn_if(read, |s, result, tx| {
        let changed = background_read(s, result, tx);
        let busy = !status(s).background.work.jobs.is_empty();
        s.after_if(if busy { BUSY_POLL } else { IDLE_POLL }, |s, _| {
            watch_background(s);
            false
        });
        changed
    });
}

/// A look between two polls, as tracks are imported: their chats hold a message
/// from the first moment they can be opened.
pub fn look_at_background(s: &mut Luma) {
    let read = s.library.background_work();
    s.spawn_if(read, background_read);
}

fn background_read(
    s: &mut Luma,
    result: Result<BackgroundWork, LibraryError>,
    tx: &mut Tx,
) -> bool {
    if let Ok(work) = &result {
        let moved = s.tracks.analysis_moved(in_flight(work));
        if !moved.is_empty() {
            s.emit(Event::AnalysisMoved(moved), tx);
        }
    }
    let state = &mut status(s).background;
    match result {
        Ok(work) => {
            state.read_error = None;
            state.observe(work, Instant::now())
        }
        Err(error) => {
            let error = error.to_string();
            if state.read_error.as_ref() != Some(&error) {
                log::warn!("[background] could not read the background work: {error}");
                state.read_error = Some(error);
            }
            false
        }
    }
}

/// A build behind the server's data cannot sync: it says so in place of the
/// app until the update is in or someone puts it off. Never over the splash
/// or sign-in, which come first.
fn gate_on_update(s: &mut Luma, required: bool) {
    let wanted = required && !luma_settings::update_put_off(s);
    match s.shell.gate {
        Some(Gate::UpdateRequired) if !wanted => s.shell.gate = None,
        None | Some(Gate::Terms | Gate::PickAgent | Gate::AboutYou) if wanted => {
            s.shell.gate = Some(Gate::UpdateRequired);
        }
        _ => {}
    }
}

pub fn dismiss_refusals(s: &mut Luma) {
    status(s).refusals_open = false;
    let dismissed = s.library.dismiss_sync_refusals();
    s.spawn(dismissed, |s, result, _| match result {
        Ok(()) => {
            let state = &mut status(s).sync;
            let mut read = state.status.clone();
            read.refused.clear();
            state.observe(read, Instant::now());
        }
        Err(error) => s.report_failure("Could not clear the list of changes not saved", error),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_lib::models::background::BackgroundJob;

    fn connected(pending: usize, uploading: bool) -> SyncStatus {
        SyncStatus {
            connected: true,
            uploading,
            pending_uploads: pending,
            ..SyncStatus::default()
        }
    }

    #[test]
    fn a_quick_sync_does_not_flash_the_bar() {
        let start = Instant::now();
        let mut state = SyncState::default();
        state.observe(connected(1, true), start);
        assert_eq!(state.shown, SyncSummary::UpToDate);
        state.observe(connected(0, false), start + SYNCING_HOLD / 2);
        assert_eq!(state.shown, SyncSummary::UpToDate);

        state.observe(connected(1, true), start + SYNCING_HOLD);
        state.observe(connected(1, true), start + SYNCING_HOLD * 3);
        assert_eq!(state.shown, SyncSummary::Syncing);
    }

    #[test]
    fn offline_waits_for_its_hold_and_a_backlog_does_not() {
        let start = Instant::now();
        let mut state = SyncState::default();
        let offline = SyncStatus {
            pending_uploads: 3,
            ..SyncStatus::default()
        };
        state.observe(offline.clone(), start);
        state.observe(offline.clone(), start + SYNCING_HOLD);
        assert_eq!(state.shown, SyncSummary::UpToDate);
        state.observe(offline, start + OFFLINE_HOLD);
        assert_eq!(state.shown.to_string(), "Offline · 3 pending");

        let mut state = SyncState::default();
        state.observe(connected(BACKLOG, true), start);
        assert_eq!(state.shown, SyncSummary::Syncing);
    }

    fn analyzing(tracks: usize) -> BackgroundWork {
        BackgroundWork {
            jobs: (0..tracks)
                .map(|index| BackgroundJob {
                    kind: JobKind::Analysis,
                    what: "Queued".into(),
                    track_id: Some(format!("t{index}")),
                    track: Some(format!("Track {index}")),
                    steps: Vec::new(),
                    unheard: false,
                    state: JobState::Queued,
                })
                .collect(),
        }
    }

    #[test]
    fn quick_work_does_not_flash_the_bar() {
        let start = Instant::now();
        let mut state = BackgroundState::default();
        state.observe(analyzing(1), start);
        assert_eq!(state.shown, None);
        state.observe(BackgroundWork::default(), start + WORK_HOLD / 2);
        assert_eq!(state.shown, None);

        state.observe(analyzing(1), start + WORK_HOLD);
        assert_eq!(state.shown, None);
        state.observe(analyzing(1), start + WORK_HOLD * 2);
        assert_eq!(state.shown.as_deref(), Some("Analyzing Track 0"));
        state.observe(analyzing(3), start + WORK_HOLD * 2);
        assert_eq!(state.shown.as_deref(), Some("Analyzing 3 tracks"));

        state.observe(BackgroundWork::default(), start + WORK_HOLD * 2);
        assert_eq!(state.shown, None);
    }
}
