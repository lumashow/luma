//! Finding the library track a deck has loaded.

use std::collections::HashSet;
use std::path::Path;

use sqlx::SqlitePool;

use super::LoadedTrack;
use crate::database::local::tracks::{self, TrackFile};

/// How close two files' lengths must be to be one recording in two formats.
const SAME_RECORDING_SECONDS: f64 = 1.0;

/// The library track `loaded` is, if one is close enough.
///
/// `content_hash` is the audio the deck actually holds, when it has been
/// copied. A source that names the file (StageLinQ) is matched among the
/// library's files of that name in any format, so a score written on the WAV
/// of a track plays when the deck holds its MP3: a file with a score in
/// `venue_id` first, then the same audio, then the same filename. Any other is
/// matched by metadata, in an ordered cascade where each stage narrows the
/// last:
///   1. duration within ±5 s, when the source reports one (rkbx_link does not),
///   2. BPM within 5%, allowing the ×2 / ÷2 harmonic analyzers disagree on,
///   3. bigram similarity of the normalized `title artist`, best above 0.25.
pub(crate) async fn find_track(
    pool: &SqlitePool,
    loaded: &LoadedTrack,
    content_hash: Option<&str>,
    venue_id: &str,
) -> Result<Option<String>, String> {
    let same_audio = match content_hash {
        Some(hash) => tracks::track_id_by_hash(pool, hash).await?,
        None => None,
    };
    if let Some(path) = &loaded.network_path {
        let Some(filename) = stagelinq::extract_filename_from_network_path(path) else {
            return Ok(same_audio);
        };
        let files = tracks::track_files(pool, file_stem(filename), venue_id).await?;
        let best = best_file(&files, filename, same_audio.as_deref(), loaded.duration);
        return Ok(match (best, same_audio) {
            (Some(file), _) if file.scored => Some(file.id.clone()),
            (_, Some(track_id)) => Some(track_id),
            (file, None) => file.map(|file| file.id.clone()),
        });
    }
    if same_audio.is_some() {
        return Ok(same_audio);
    }
    if loaded.title.is_empty() && loaded.artist.is_empty() {
        return Ok(None);
    }

    let candidates =
        tracks::get_match_candidates(pool, loaded.duration.map(|seconds| (seconds, 5.0))).await?;
    let query = normalize(&format!("{} {}", loaded.title, loaded.artist));
    let best = candidates
        .iter()
        .filter(|track| bpm_matches(track.bpm.unwrap_or(0.0), loaded.bpm.unwrap_or(0.0)))
        .map(|track| {
            let library = normalize(&format!(
                "{} {}",
                track.title.as_deref().unwrap_or(""),
                track.artist.as_deref().unwrap_or("")
            ));
            (track, bigram_similarity(&query, &library))
        })
        .filter(|(_, score)| *score >= 0.25)
        .max_by(|a, b| a.1.total_cmp(&b.1));
    Ok(best.map(|(track, _)| track.id.clone()))
}

/// Whether `lib_bpm` is within 5% of `src_bpm` at any of the ×1 / ×2 / ÷2
/// harmonics analyzers disagree on. Missing BPM on either side passes through
/// rather than filtering the candidate out.
fn bpm_matches(lib_bpm: f64, src_bpm: f64) -> bool {
    if lib_bpm <= 0.0 || src_bpm <= 0.0 {
        return true;
    }
    let tolerance = 0.05;
    [1.0f64, 2.0, 0.5]
        .iter()
        .any(|ratio| (lib_bpm * ratio - src_bpm).abs() / src_bpm <= tolerance)
}

fn normalize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_lowercase().next().unwrap_or(c)
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Character-bigram Jaccard similarity in [0, 1].
fn bigram_similarity(a: &str, b: &str) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    let bigrams_a: HashSet<(char, char)> = a.chars().zip(a.chars().skip(1)).collect();
    let bigrams_b: HashSet<(char, char)> = b.chars().zip(b.chars().skip(1)).collect();
    if bigrams_a.is_empty() || bigrams_b.is_empty() {
        return 0.0;
    }
    let intersection = bigrams_a.intersection(&bigrams_b).count();
    let union = bigrams_a.len() + bigrams_b.len() - intersection;
    if union == 0 {
        0.0
    } else {
        intersection as f64 / union as f64
    }
}

fn file_stem(filename: &str) -> &str {
    Path::new(filename)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(filename)
}

/// Which of a track's library files the deck holding `filename` plays. Another
/// format counts only when its length says it is the same recording.
fn best_file<'a>(
    files: &'a [TrackFile],
    filename: &str,
    same_audio: Option<&str>,
    length: Option<f64>,
) -> Option<&'a TrackFile> {
    let is_audio = |file: &TrackFile| same_audio == Some(file.id.as_str());
    let length = length.or_else(|| {
        files
            .iter()
            .find(|file| is_audio(file))
            .and_then(|file| file.duration_seconds)
    });
    let stem = file_stem(filename);
    files
        .iter()
        .filter(|file| file_stem(&file.source_filename) == stem)
        .filter(|file| {
            is_audio(file)
                || file.source_filename == filename
                || length
                    .zip(file.duration_seconds)
                    .is_some_and(|(a, b)| (a - b).abs() <= SAME_RECORDING_SECONDS)
        })
        .rev()
        .max_by_key(|file| {
            (
                file.scored,
                is_audio(file),
                file.source_filename == filename,
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harmonic_bpm_disagreements_still_match() {
        assert!(bpm_matches(64.0, 128.0));
        assert!(bpm_matches(256.0, 128.0));
        assert!(!bpm_matches(100.0, 128.0));
        assert!(
            bpm_matches(0.0, 128.0),
            "an unanalyzed track is not ruled out"
        );
    }

    #[test]
    fn punctuation_and_case_do_not_change_similarity() {
        let a = normalize("Strobe (Club Edit) - deadmau5");
        let b = normalize("strobe club edit deadmau5");
        assert_eq!(bigram_similarity(&a, &b), 1.0);
        assert!(bigram_similarity("strobe deadmau5", "ghosts n stuff deadmau5") < 1.0);
    }

    #[tokio::test]
    async fn the_same_audio_wins_over_the_same_filename() {
        let (_directory, pool) = crate::database::local::scores::tests::test_pool().await;
        crate::database::local::auth::arm_write_admission(&pool, Some("alice"))
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO tracks (id, uid, file_path, track_hash, source_filename) VALUES
             ('same-name', 'alice', '/a.mp3', 'other-audio', 'song.mp3'),
             ('same-audio', 'alice', '/b.mp3', 'deck-audio', 'renamed.mp3')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let loaded = LoadedTrack {
            title: String::new(),
            artist: String::new(),
            network_path: Some("net://device/DJ (USB 1)/Engine Library/Music/song.mp3".into()),
            duration: None,
            bpm: None,
        };

        let by_audio = find_track(&pool, &loaded, Some("deck-audio"), "venue")
            .await
            .unwrap();
        assert_eq!(by_audio.as_deref(), Some("same-audio"));
        let unknown_audio = find_track(&pool, &loaded, Some("unknown"), "venue")
            .await
            .unwrap();
        assert_eq!(unknown_audio.as_deref(), Some("same-name"));
        let before_the_copy = find_track(&pool, &loaded, None, "venue").await.unwrap();
        assert_eq!(before_the_copy.as_deref(), Some("same-name"));
    }

    fn file(id: &str, name: &str, seconds: f64, scored: bool) -> TrackFile {
        TrackFile {
            id: id.into(),
            source_filename: name.into(),
            duration_seconds: Some(seconds),
            scored,
        }
    }

    #[test]
    fn a_score_on_another_format_of_the_recording_wins() {
        let files = [
            file("mp3", "song.mp3", 165.0, false),
            file("wav", "song.wav", 165.2, true),
        ];
        let best = best_file(&files, "song.mp3", Some("mp3"), Some(165.0));
        assert_eq!(best.unwrap().id, "wav");
    }

    #[test]
    fn a_different_length_is_a_different_recording() {
        let files = [
            file("mp3", "song.mp3", 165.0, false),
            file("extended", "song.wav", 300.0, true),
        ];
        let best = best_file(&files, "song.mp3", Some("mp3"), Some(165.0));
        assert_eq!(best.unwrap().id, "mp3");
    }

    #[test]
    fn with_no_score_the_decks_own_audio_wins() {
        let files = [
            file("wav", "song.wav", 165.0, false),
            file("mp3", "song.mp3", 165.0, false),
        ];
        let best = best_file(&files, "song.mp3", Some("mp3"), Some(165.0));
        assert_eq!(best.unwrap().id, "mp3");
    }

    #[test]
    fn a_longer_name_sharing_the_start_is_another_song() {
        let files = [file("other", "song.remix.mp3", 165.0, true)];
        assert!(best_file(&files, "song.mp3", None, Some(165.0)).is_none());
    }
}
