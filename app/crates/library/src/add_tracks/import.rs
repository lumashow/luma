use luma_core::library::TrackImportRequest;
use luma_core::{Event, Luma};
use luma_lib::models::background::step_label;
use luma_lib::models::tracks::{
    StageOutcome, TrackAnalysisEvent, TrackImportPhase, TrackImportProgress,
};
use rune::{FileDialogOptions, Tx};

use super::{Route, dialog_mut};
use crate::{library_mut, tracks};

pub(crate) struct TrackImportActivity {
    generation: u64,
    import_id: Option<String>,
    pub(super) progress: Option<TrackImportProgress>,
    pub(super) active: bool,
    /// What went wrong with the import as a whole, in plain words.
    pub(super) error: Option<String>,
    pub(super) rejected: Vec<RejectedTrack>,
    /// Every imported track joins it, which is what the person asked for by
    /// importing from there.
    venue_id: Option<String>,
    pub(super) items: Vec<ImportItem>,
    /// Whether the progress page has been looked at since the import ended,
    /// so the status bar keeps a failed import on screen until it has been.
    pub(crate) seen: bool,
    /// Progress that arrived before the import said its id: analysis can
    /// start before the call that started it has answered.
    early: Vec<TrackImportProgress>,
    /// Bumped whenever a row changes, so the progress list's rows rebuild.
    pub(super) version: u64,
}

pub(crate) struct RejectedTrack {
    pub(super) name: String,
    pub(super) reason: String,
}

pub(crate) struct ImportItem {
    pub(super) track_id: String,
    pub(super) title: String,
    pub(super) art: Option<String>,
    pub(super) analysis: ItemAnalysis,
}

/// Status is *derived* from this, never stored, so "Ready" cannot be written
/// down while a stage is still out — see [`Self::status`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ItemAnalysis {
    stages: Vec<String>,
    /// Started and not yet settled, in the order they started.
    running: Vec<String>,
    settled: Vec<String>,
    /// The stages that failed, by their wire names.
    failures: Vec<String>,
    /// The import has ended: whatever has not settled now never will.
    ended: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ItemStatus {
    Queued,
    Analyzing {
        running: Vec<String>,
        settled: usize,
        total: usize,
    },
    Ready,
    Failed(String),
}

impl ItemStatus {
    fn finished(&self) -> bool {
        matches!(self, Self::Ready | Self::Failed(_))
    }
}

impl ItemAnalysis {
    pub(super) fn status(&self) -> ItemStatus {
        let total = self.stages.len();
        let all_settled = total > 0 && self.settled.len() >= total;
        if all_settled || self.ended {
            if !self.failures.is_empty() {
                let stages = self
                    .failures
                    .iter()
                    .map(|stage| step_label(stage))
                    .collect::<Vec<_>>()
                    .join(", ");
                return ItemStatus::Failed(format!("Could not analyze {stages}"));
            }
            if total > 0 && !all_settled {
                return ItemStatus::Failed("Analysis stopped before it finished".to_string());
            }
            // Never queued and the import is over: the track was already in
            // the library, so there was nothing to analyse.
            return ItemStatus::Ready;
        }
        if self.running.is_empty() && self.settled.is_empty() {
            ItemStatus::Queued
        } else {
            ItemStatus::Analyzing {
                running: self.running.clone(),
                settled: self.settled.len(),
                total,
            }
        }
    }

    fn apply(&mut self, event: &TrackAnalysisEvent) {
        match event {
            TrackAnalysisEvent::Queued { stages } => self.stages = stages.clone(),
            TrackAnalysisEvent::StageStarted { stage } => {
                if !self.settled.contains(stage) && !self.running.contains(stage) {
                    self.running.push(stage.clone());
                }
            }
            TrackAnalysisEvent::StageSettled { stage, outcome } => {
                self.running.retain(|running| running != stage);
                if self.settled.contains(stage) {
                    return;
                }
                self.settled.push(stage.clone());
                if let StageOutcome::Failed(error) = outcome {
                    log::warn!("Analysis of {stage} failed: {error}");
                    self.failures.push(stage.clone());
                }
            }
        }
    }
}

impl TrackImportActivity {
    /// Only analysis events touch a track: phase one's copy events name the
    /// track they copied too, and reading one of those as "analysis started"
    /// is exactly how a track used to show Ready while it was still analysing.
    fn apply(&mut self, event: &TrackImportProgress) {
        self.version = self.version.wrapping_add(1);
        if event.phase == TrackImportPhase::Complete {
            for item in &mut self.items {
                item.analysis.ended = true;
            }
            return;
        }
        let (Some(track_id), Some(analysis)) = (&event.track_id, &event.analysis) else {
            return;
        };
        if let Some(item) = self
            .items
            .iter_mut()
            .find(|item| &item.track_id == track_id)
        {
            item.analysis.apply(analysis);
        }
    }

    pub(super) fn failed(&self) -> usize {
        self.rejected.len()
            + self
                .items
                .iter()
                .filter(|item| matches!(item.analysis.status(), ItemStatus::Failed(_)))
                .count()
    }

    /// Once the tracks are known it is counted off their rows, so the header
    /// and the list cannot disagree: it reads as finished exactly when every
    /// row does.
    pub(super) fn summary(&self) -> String {
        let total = self.items.len() + self.rejected.len();
        if total > 0 {
            let finished = self.rejected.len()
                + self
                    .items
                    .iter()
                    .filter(|item| item.analysis.status().finished())
                    .count();
            if finished < total {
                return if total == 1 {
                    "Analyzing 1 track…".to_string()
                } else {
                    format!("Analyzing {total} tracks · {finished} of {total} done")
                };
            }
            let failed = self.failed();
            return if failed > 0 {
                format!("{failed} of {total} failed to import")
            } else {
                format!("Imported {}", plural(total, "track"))
            };
        }
        if self.active {
            let (done, total) = self
                .progress
                .as_ref()
                .map_or((0, 0), |progress| (progress.done, progress.total));
            if total == 0 {
                "Importing tracks…".to_string()
            } else {
                format!("Importing {} of {total} tracks…", (done + 1).min(total))
            }
        } else if self.error.is_some() {
            "Import failed".to_string()
        } else {
            "Nothing was imported".to_string()
        }
    }
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// A cancelled prompt is not an error: it is a person changing
/// their mind, and it leaves the dialog exactly as it was.
pub(super) fn import_track_files(folder: bool, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "Import".into(),
        ..FileDialogOptions::default()
    };
    // The Linux portal picker is folder-only when folders are asked for,
    // which greys out every file, so files and folders are two prompts.
    if folder {
        pick_folders(Vec::new(), tx);
    } else {
        tx.open_files(options, |s: &mut Luma, result, tx| match result {
            Ok(Some(paths)) => import_paths(s, paths, tx),
            Ok(None) => {}
            Err(error) => s.report_failure("Could not open the file picker", error),
        });
    }
}

/// Rune's folder dialog returns one folder, so
/// each folder chosen asks for another, and Cancel imports what was chosen.
fn pick_folders(chosen: Vec<std::path::PathBuf>, tx: &mut Tx) {
    let title = match chosen.len() {
        0 => "Import".to_string(),
        1 => "Add another folder, or cancel to import 1 folder".to_string(),
        n => format!("Add another folder, or cancel to import {n} folders"),
    };
    let options = FileDialogOptions {
        title,
        ..FileDialogOptions::default()
    };
    tx.open_folder(options, move |s: &mut Luma, result, tx| {
        let mut chosen = chosen;
        match result {
            Ok(Some(path)) => {
                if !chosen.contains(&path) {
                    chosen.push(path);
                }
                pick_folders(chosen, tx);
            }
            Ok(None) => import_paths(s, chosen, tx),
            Err(error) => {
                s.report_failure("Could not open the folder picker", error);
                import_paths(s, chosen, tx);
            }
        }
    });
}

fn import_paths(s: &mut Luma, paths: Vec<std::path::PathBuf>, tx: &mut Tx) {
    let paths = audio_files_in(paths);
    if !paths.is_empty() {
        begin_track_import(s, TrackImportRequest::Files(paths), tx);
    }
}

pub(super) fn begin_track_import(s: &mut Luma, request: TrackImportRequest, tx: &mut Tx) {
    let me = library_mut(s);
    me.next_import = me
        .next_import
        .checked_add(1)
        .expect("track import generation exhausted");
    let generation = me.next_import;
    let venue_id = dialog_mut(s).map(|state| {
        state.request(Route::Progress, tx);
        state.venue_id.clone()
    });
    super::preview::reap_preview(s, tx);
    library_mut(s).import = Some(TrackImportActivity {
        generation,
        import_id: None,
        progress: None,
        active: true,
        error: None,
        rejected: Vec::new(),
        venue_id,
        items: Vec::new(),
        seen: false,
        early: Vec::new(),
        version: 0,
    });
    let me = library_mut(s);
    if !me.watching_imports {
        me.watching_imports = true;
        s.watch(s.library.import_progress(), on_progress);
    }
    let pending = s.library.import_tracks(request);
    s.spawn(pending, move |s, result, tx| {
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                if let Some(activity) = activity_of(s, generation) {
                    log::warn!("The import did not start: {error}");
                    activity.active = false;
                    activity.error = Some("Could not import the tracks".to_string());
                }
                return;
            }
        };
        s.emit(Event::TracksImported, tx);
        let Some(activity) = activity_of(s, generation) else {
            return;
        };
        activity.import_id = Some(result.import_id.clone());
        activity.rejected = result
            .failures
            .iter()
            .map(|failure| {
                log::warn!("A track was not imported: {}", failure.message);
                RejectedTrack {
                    name: failure
                        .name
                        .clone()
                        .unwrap_or_else(|| failure.source_id.clone()),
                    reason: failure.reason.sentence(),
                }
            })
            .collect();
        activity.items = result
            .tracks
            .iter()
            .map(|track| ImportItem {
                track_id: track.id.clone(),
                title: track
                    .title
                    .clone()
                    .filter(|title| !title.is_empty())
                    .or_else(|| track.source_filename.clone())
                    .unwrap_or_else(|| track.file_path.clone()),
                art: track.album_art_path.clone(),
                analysis: ItemAnalysis::default(),
            })
            .collect();
        activity.version = activity.version.wrapping_add(1);
        let venue = activity.venue_id.clone();
        let early = std::mem::take(&mut activity.early);
        if let Some(venue_id) = venue {
            let track_ids = result.tracks.iter().map(|track| track.id.clone()).collect();
            add_imported_to_venue(s, venue_id, track_ids);
        }
        super::browser::refresh_open_track_browser(s);
        for event in early {
            on_progress(s, event, tx);
        }
    });
}

fn activity_of(s: &mut Luma, generation: u64) -> Option<&mut TrackImportActivity> {
    library_mut(s)
        .import
        .as_mut()
        .filter(|activity| activity.generation == generation)
}

fn on_progress(s: &mut Luma, event: TrackImportProgress, _tx: &mut Tx) {
    let Some(activity) = library_mut(s).import.as_mut() else {
        return;
    };
    if !activity.active {
        return;
    }
    let Some(import_id) = activity.import_id.as_deref() else {
        activity.early.push(event);
        return;
    };
    if import_id != event.import_id {
        return;
    }
    let complete = event.phase == TrackImportPhase::Complete;
    activity.apply(&event);
    activity.active = !complete;
    // An error on a copy event is one track's, and that track is already among
    // the rejected.
    if let Some(error) = event.error.as_ref().filter(|_| complete) {
        log::warn!("The import reported: {error}");
        activity.error = Some("Some tracks could not be analyzed".to_string());
    }
    activity.progress = Some(event);
    if complete {
        super::browser::refresh_open_track_browser(s);
    }
}

/// The dialog stays open: it is showing the
/// import's progress, which is still going.
fn add_imported_to_venue(s: &mut Luma, venue_id: String, track_ids: Vec<String>) {
    if track_ids.is_empty() {
        return;
    }
    let pending: Vec<_> = track_ids
        .iter()
        .map(|track_id| s.library.ensure_track_in_venue(track_id, &venue_id, None))
        .collect();
    let work = async move {
        let mut errors = Vec::new();
        for added in pending {
            if let Err(error) = added.await {
                errors.push(error.to_string());
            }
        }
        errors
    };
    s.spawn(work, move |s, errors, _tx| {
        // Re-read the venue's rows *after* the scores are inserted, or the
        // query races ahead of `ensure_track_in_venue` and misses them.
        let rows = s.library.tracks(&venue_id);
        s.spawn(rows, move |s, rows, tx| {
            let generation = tracks::page(s)
                .filter(|tracks| tracks.venue_id() == venue_id)
                .map(tracks::Tracks::load_generation);
            if let (Ok(rows), Some(generation)) = (rows, generation) {
                tracks::tracks_landed(s, &venue_id, generation, Ok(rows), tx);
            }
        });
        if !errors.is_empty() {
            for error in &errors {
                log::warn!("An imported track did not join the venue: {error}");
            }
            s.report(format!(
                "Could not add {} to this venue",
                plural(errors.len(), "imported track")
            ));
        }
    });
}

const AUDIO_EXTENSIONS: [&str; 9] = [
    "mp3", "wav", "flac", "aif", "aiff", "m4a", "aac", "ogg", "opus",
];

/// Files stay as picked; a folder becomes the audio files under it, sorted so
/// the import order is stable.
fn audio_files_in(paths: Vec<std::path::PathBuf>) -> Vec<std::path::PathBuf> {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                walk(&path, out);
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| AUDIO_EXTENSIONS.iter().any(|a| ext.eq_ignore_ascii_case(a)))
            {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    for path in paths {
        if path.is_dir() {
            let mut found = Vec::new();
            walk(&path, &mut found);
            found.sort();
            out.extend(found);
        } else {
            out.push(path);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        ImportItem, ItemAnalysis, ItemStatus, RejectedTrack, StageOutcome, TrackAnalysisEvent,
        TrackImportActivity, TrackImportPhase, TrackImportProgress,
    };

    const STAGES: [&str; 4] = ["beat_grid", "stems", "roots", "waveform"];

    fn event(
        phase: TrackImportPhase,
        track_id: Option<&str>,
        analysis: Option<TrackAnalysisEvent>,
    ) -> TrackImportProgress {
        TrackImportProgress {
            import_id: "import".into(),
            source: "files".into(),
            phase,
            done: 0,
            total: 2,
            track_id: track_id.map(Into::into),
            current_track: None,
            analysis,
            error: None,
        }
    }

    fn analysis(track: &str, analysis: TrackAnalysisEvent) -> TrackImportProgress {
        event(TrackImportPhase::Analyzing, Some(track), Some(analysis))
    }

    fn queued(track: &str) -> TrackImportProgress {
        analysis(
            track,
            TrackAnalysisEvent::Queued {
                stages: STAGES.iter().map(|stage| stage.to_string()).collect(),
            },
        )
    }

    fn started(track: &str, stage: &str) -> TrackImportProgress {
        analysis(
            track,
            TrackAnalysisEvent::StageStarted {
                stage: stage.into(),
            },
        )
    }

    fn settled(track: &str, stage: &str, outcome: StageOutcome) -> TrackImportProgress {
        analysis(
            track,
            TrackAnalysisEvent::StageSettled {
                stage: stage.into(),
                outcome,
            },
        )
    }

    fn activity() -> TrackImportActivity {
        let item = |id: &str| ImportItem {
            track_id: id.into(),
            title: id.into(),
            art: None,
            analysis: ItemAnalysis::default(),
        };
        TrackImportActivity {
            generation: 1,
            import_id: Some("import".into()),
            progress: None,
            active: true,
            error: None,
            rejected: Vec::new(),
            venue_id: None,
            items: vec![item("a"), item("b")],
            seen: false,
            early: Vec::new(),
            version: 0,
        }
    }

    fn status(activity: &TrackImportActivity, index: usize) -> ItemStatus {
        activity.items[index].analysis.status()
    }

    /// The bug this fold was rewritten for: phase one's "copied" event names
    /// the track, and the old fold read it as analysis starting — so the
    /// scheduler's real start then read as the finish.
    #[test]
    fn a_copy_event_is_not_analysis() {
        let mut activity = activity();
        activity.apply(&event(TrackImportPhase::Importing, Some("a"), None));
        assert_eq!(status(&activity, 0), ItemStatus::Queued);
        activity.apply(&queued("a"));
        activity.apply(&started("a", "beat_grid"));
        assert!(matches!(status(&activity, 0), ItemStatus::Analyzing { .. }));
        assert_eq!(activity.summary(), "Analyzing 2 tracks · 0 of 2 done");
    }

    #[test]
    fn a_rejected_track_counts_as_failed() {
        let mut activity = activity();
        activity.items.clear();
        activity.active = false;
        let nothing = activity.summary();
        activity.rejected.push(RejectedTrack {
            name: "track.mp3".into(),
            reason: "Not an audio file Luma can read".into(),
        });
        assert_eq!(activity.failed(), 1);
        assert_ne!(activity.summary(), nothing);
        assert!(activity.summary().contains("failed"));
    }

    #[test]
    fn ready_is_never_shown_while_a_stage_is_pending() {
        // Every interleaving the scheduler can produce for four stages is a
        // shuffle of their start and settle events with each start before its
        // settle; a seeded walk visits enough of them to cover the orders.
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let mut activity = activity();
            activity.apply(&queued("a"));
            let mut unstarted: Vec<&str> = STAGES.to_vec();
            let mut running: Vec<&str> = Vec::new();
            let mut settled_count = 0;
            while settled_count < STAGES.len() {
                let start = !unstarted.is_empty() && (running.is_empty() || next() % 2 == 0);
                if start {
                    let stage = unstarted.remove(next() as usize % unstarted.len());
                    activity.apply(&started("a", stage));
                    running.push(stage);
                } else {
                    let stage = running.remove(next() as usize % running.len());
                    activity.apply(&settled("a", stage, StageOutcome::Done));
                    settled_count += 1;
                }
                let now = status(&activity, 0);
                if settled_count < STAGES.len() {
                    assert!(
                        matches!(now, ItemStatus::Analyzing { .. }),
                        "{settled_count} of {} settled reads {now:?}",
                        STAGES.len()
                    );
                    assert!(!activity.summary().starts_with("Imported"));
                } else {
                    assert_eq!(now, ItemStatus::Ready);
                }
            }
        }
    }

    #[test]
    fn a_failed_stage_fails_the_track_once_the_rest_settle() {
        let mut activity = activity();
        activity.apply(&queued("a"));
        activity.apply(&started("a", "stems"));
        activity.apply(&settled("a", "stems", StageOutcome::Failed("boom".into())));
        assert!(matches!(status(&activity, 0), ItemStatus::Analyzing { .. }));
        for stage in ["beat_grid", "roots", "waveform"] {
            activity.apply(&settled("a", stage, StageOutcome::Skipped));
        }
        assert_eq!(
            status(&activity, 0),
            ItemStatus::Failed("Could not analyze stems".into())
        );
        activity.apply(&settled("a", "stems", StageOutcome::Done));
        assert_eq!(
            status(&activity, 0),
            ItemStatus::Failed("Could not analyze stems".into())
        );
    }

    #[test]
    fn completion_settles_only_what_the_rows_can_account_for() {
        let mut activity = activity();
        // `a` was queued and stopped part-way; `b` was never queued, which is
        // what a track already in the library looks like.
        activity.apply(&queued("a"));
        activity.apply(&started("a", "beat_grid"));
        activity.apply(&event(TrackImportPhase::Complete, None, None));
        activity.active = false;
        assert_eq!(
            status(&activity, 0),
            ItemStatus::Failed("Analysis stopped before it finished".into())
        );
        assert_eq!(status(&activity, 1), ItemStatus::Ready);
        assert_eq!(activity.summary(), "1 of 2 failed to import");
    }

    #[test]
    fn the_header_finishes_with_the_last_row() {
        let mut activity = activity();
        for track in ["a", "b"] {
            activity.apply(&queued(track));
        }
        for stage in STAGES {
            activity.apply(&settled("a", stage, StageOutcome::Done));
        }
        assert_eq!(activity.summary(), "Analyzing 2 tracks · 1 of 2 done");
        for stage in STAGES {
            activity.apply(&settled("b", stage, StageOutcome::Done));
        }
        // Before the terminal event arrives: the rows are the truth.
        assert!(activity.active);
        assert_eq!(activity.summary(), "Imported 2 tracks");
    }
}
