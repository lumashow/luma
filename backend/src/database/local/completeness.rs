//! Each score's [`crate::completeness`], worked out from its rows on every
//! read: nothing is stored, so an edited score reads differently the next
//! time it is listed.

use std::collections::HashMap;

use sqlx::{FromRow, SqliteConnection};

use super::tracks::current_grid;
use super::waveforms::{bytes_to_band_envelopes, bytes_to_f32_vec};
use crate::completeness::{score, Clip, Envelope};

/// Which scores to estimate. Either way only those in venues the principal
/// can open.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Scores<'a> {
    InVenue(&'a str),
    OfTrack(&'a str),
}

#[derive(FromRow)]
struct ScoreRow {
    id: String,
    track_id: String,
    beats: i64,
}

#[derive(FromRow)]
struct ClipRow {
    score_id: String,
    start: f64,
    duration: f64,
    z_index: i64,
    blend_mode: String,
    selection_json: String,
    graph_json: String,
}

#[derive(FromRow)]
struct WaveformRow {
    track_id: String,
    preview_samples_blob: Vec<u8>,
    preview_bands_blob: Option<Vec<u8>>,
}

/// One side of the predicate is bound null and matches nothing.
macro_rules! chosen {
    () => {
        "(score.venue_id = ?1 OR score.track_id = ?2)"
    };
}

/// Each chosen score's id, track and completeness.
///
/// A score's clips are in beats of the grid it was written against, so that
/// grid's beat count is the track's length here, as it was where the model
/// learned. A score whose grid has not arrived reads 0 until it does.
pub(crate) async fn estimate(
    connection: &mut SqliteConnection,
    scores: Scores<'_>,
) -> Result<Vec<(String, String, f32)>, String> {
    let (venue, track) = match scores {
        Scores::InVenue(venue) => (Some(venue), None),
        Scores::OfTrack(track) => (None, Some(track)),
    };
    // The grid is the one `Grid::of_score` reads: the score's own, else the
    // track's current one.
    let scores: Vec<ScoreRow> = sqlx::query_as(concat!(
        "SELECT score.id, score.track_id,
                COALESCE(json_array_length(beats.beats_json), 0) AS beats
         FROM scores score
         JOIN auth_venue_access access ON access.venue_id = score.venue_id
         LEFT JOIN track_beats beats ON beats.id = COALESCE(
             (SELECT written.id FROM track_beats written
               WHERE written.id = score.grid_id AND written.track_id = score.track_id),
             ",
        current_grid!("score.track_id"),
        ")
         WHERE ",
        chosen!()
    ))
    .bind(venue)
    .bind(track)
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| format!("Failed to list the scores to estimate: {error}"))?;
    let clips: Vec<ClipRow> = sqlx::query_as(concat!(
        "SELECT clip.score_id, clip.start, clip.duration, clip.z_index, clip.blend_mode,
                clip.selection_json, clip.graph_json
         FROM clips clip
         JOIN scores score ON score.id = clip.score_id
         JOIN auth_venue_access access ON access.venue_id = score.venue_id
         WHERE ",
        chosen!()
    ))
    .bind(venue)
    .bind(track)
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| format!("Failed to read the clips to estimate: {error}"))?;
    let waveforms: Vec<WaveformRow> = sqlx::query_as(concat!(
        "SELECT waveform.track_id, waveform.preview_samples_blob, waveform.preview_bands_blob
         FROM track_waveforms waveform
         WHERE waveform.track_id IN (
             SELECT score.track_id FROM scores score
             JOIN auth_venue_access access ON access.venue_id = score.venue_id
             WHERE ",
        chosen!(),
        ")"
    ))
    .bind(venue)
    .bind(track)
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| format!("Failed to read the waveforms to estimate against: {error}"))?;

    // A venue's clips are megabytes of JSON to skim and every score is a run
    // of the model: tens of milliseconds for a full venue, which is too long
    // to hold a runtime thread other reads are waiting on.
    tokio::task::spawn_blocking(move || estimates(scores, clips, waveforms))
        .await
        .map_err(|error| format!("Failed to estimate completeness: {error}"))
}

fn estimates(
    scores: Vec<ScoreRow>,
    clips: Vec<ClipRow>,
    waveforms: Vec<WaveformRow>,
) -> Vec<(String, String, f32)> {
    let mut clips_of: HashMap<String, Vec<Clip>> = HashMap::new();
    for clip in clips {
        clips_of.entry(clip.score_id).or_default().push(Clip::read(
            clip.start,
            clip.duration,
            clip.z_index,
            &clip.blend_mode,
            &clip.selection_json,
            &clip.graph_json,
        ));
    }
    let audio: HashMap<String, Envelope> = waveforms
        .into_iter()
        .filter_map(|waveform| {
            let bands = waveform
                .preview_bands_blob
                .as_deref()
                .and_then(bytes_to_band_envelopes);
            let envelope = Envelope::of(
                &bytes_to_f32_vec(&waveform.preview_samples_blob),
                bands.as_ref(),
            )?;
            Some((waveform.track_id, envelope))
        })
        .collect();
    scores
        .into_iter()
        .map(|row| {
            let completeness = clips_of.get(&row.id).map_or(0.0, |clips| {
                score(clips, row.beats as f64, audio.get(&row.track_id))
            });
            (row.id, row.track_id, completeness)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use sqlx::SqlitePool;

    use super::super::scores::{list_accessible_scores_for_track, tests::test_pool};
    use super::super::tracks::{list_tracks_enriched, record_track_beats};
    use super::super::waveforms::upsert_track_waveform;
    use crate::completeness::tests::{show, waveform, BEATS};
    use crate::models::beat_grid::BeatGrid;
    use crate::models::waveforms::{BandGains, TrackWaveform};
    use crate::services::catalog::create_score;
    use crate::sync::triggers::Attribution;

    async fn track_in_a_room(pool: &SqlitePool) {
        sqlx::query(
            "INSERT INTO venues (id, uid, name) VALUES ('room', 'alice', 'Room');
             INSERT INTO tracks (id, uid, track_hash, file_path)
             VALUES ('song', 'alice', 'hash', '/song.mp3')",
        )
        .execute(pool)
        .await
        .unwrap();
        crate::database::local::auth::arm_write_admission(pool, Some("alice"))
            .await
            .unwrap();
    }

    /// The track is analysed and found `beats` long.
    async fn analysed(pool: &SqlitePool, beats: f64) {
        let grid = BeatGrid {
            beats: (0..beats as usize).map(|beat| beat as f32 * 0.5).collect(),
            downbeats: vec![0.0],
            bpm: 120.0,
            downbeat_offset: 0.0,
            beats_per_bar: 4,
        };
        record_track_beats(&mut pool.acquire().await.unwrap(), "song", &grid, 7)
            .await
            .unwrap();
    }

    /// A new score on the track holding a show from `from` to `to` beats.
    async fn written(pool: &SqlitePool, from: f64, to: f64) -> String {
        let score = create_score(pool, "song", "room", None, Attribution::PERSON)
            .await
            .unwrap();
        for (index, (start, duration, layer, blend, selection, graph)) in
            show(from, to).into_iter().enumerate()
        {
            sqlx::query(
                "INSERT INTO clips
                 (id, uid, score_id, graph_json, graph, start, duration, seed, selection_json,
                  z_index, blend_mode)
                 VALUES (?, 'alice', ?, ?, '', ?, ?, '0', ?, ?, ?)",
            )
            .bind(format!("{}:{index}", score.id))
            .bind(&score.id)
            .bind(graph)
            .bind(start)
            .bind(duration)
            .bind(selection)
            .bind(layer)
            .bind(blend)
            .execute(pool)
            .await
            .unwrap();
        }
        score.id
    }

    async fn of_track(pool: &SqlitePool) -> f32 {
        list_tracks_enriched(pool, Some("room")).await.unwrap()[0].venue_completeness
    }

    async fn of_score(pool: &SqlitePool, score: &str) -> f32 {
        list_accessible_scores_for_track(pool, "song")
            .await
            .unwrap()
            .into_iter()
            .find(|listed| listed.id == score)
            .and_then(|listed| listed.completeness)
            .unwrap()
    }

    #[tokio::test]
    async fn a_song_is_as_finished_as_its_best_score_and_an_edit_shows_at_once() {
        let (_directory, pool) = test_pool().await;
        track_in_a_room(&pool).await;
        analysed(&pool, BEATS).await;
        let whole = written(&pool, 0.0, BEATS).await;
        let half = written(&pool, 0.0, BEATS / 2.0).await;
        let empty = written(&pool, 0.0, 0.0).await;

        assert!(of_score(&pool, &whole).await > 0.95);
        assert!(of_score(&pool, &half).await < 0.6);
        assert_eq!(of_score(&pool, &empty).await, 0.0);
        assert_eq!(of_track(&pool).await, of_score(&pool, &whole).await);
        // No venue is open, so there is no score to speak of.
        let unplaced = list_tracks_enriched(&pool, None).await.unwrap();
        assert_eq!(unplaced[0].venue_completeness, 0.0);

        // The second half of the finished score is deleted.
        sqlx::query("DELETE FROM clips WHERE score_id = ? AND start >= ?")
            .bind(&whole)
            .bind(BEATS / 2.0)
            .execute(&pool)
            .await
            .unwrap();
        assert!(of_score(&pool, &whole).await < 0.6);
        assert!(of_track(&pool).await < 0.6);
    }

    #[tokio::test]
    async fn a_score_is_measured_against_the_grid_it_was_written_on() {
        let (_directory, pool) = test_pool().await;
        track_in_a_room(&pool).await;
        // Clips with no grid to count them in are not yet a fraction of
        // anything.
        let early = written(&pool, 0.0, BEATS).await;
        assert_eq!(of_score(&pool, &early).await, 0.0);

        analysed(&pool, BEATS).await;
        let whole = written(&pool, 0.0, BEATS).await;
        let before = of_score(&pool, &whole).await;
        assert!(before > 0.95);
        assert_eq!(of_score(&pool, &early).await, before);

        // The track is analysed again and found at twice the tempo. The
        // score's clips still end where its own grid does; the same clips
        // written now reach half way.
        analysed(&pool, 2.0 * BEATS).await;
        assert_eq!(of_score(&pool, &whole).await, before);
        let late = written(&pool, 0.0, BEATS).await;
        assert!(of_score(&pool, &late).await < 0.6);
    }

    #[tokio::test]
    async fn a_dark_intro_is_forgiven_once_the_waveform_shows_it_quiet() {
        let (_directory, pool) = test_pool().await;
        track_in_a_room(&pool).await;
        analysed(&pool, BEATS).await;
        written(&pool, BEATS / 4.0, BEATS).await;
        let unheard = of_track(&pool).await;
        assert!(unheard < 0.9);

        let quiet_intro = TrackWaveform {
            track_id: "song".into(),
            uid: None,
            preview_samples: waveform(0.02),
            full_samples: None,
            bands: None,
            preview_bands: None,
            duration_seconds: 256.0,
        };
        let gains = BandGains {
            low: 1.0,
            mid: 1.0,
            high: 1.0,
        };
        upsert_track_waveform(&pool, &quiet_intro, gains)
            .await
            .unwrap();
        assert!(of_track(&pool).await > 0.95);
    }
}
