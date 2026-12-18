//! How finished a score's lighting is, from 0 to 1, as a small model
//! estimates it from the score's clips and the track's waveform.
//!
//! The model (`completeness/completeness_v1.bin`, 13,041 weights) was trained
//! to tell a finished score from the same score cut short, thinned out or
//! left dark where the music is loud. It renders nothing and runs no pattern:
//! it reads where the clips are, what kind they are, and how loud the track is
//! there. That is under a millisecond a score, so nothing is stored and an
//! edit shows in the next listing.
//!
//! It is an estimate. A score a person calls done can read below 1, and it
//! says nothing of whether the lighting is any good.

mod features;
mod graph;
mod model;

pub use features::{Clip, Envelope};

/// The estimate for a score of `clips` on a track `total_beats` long, with
/// the track's `audio` when it has a waveform. A score with no clip inside
/// the track is 0; one without audio is judged on its clips alone.
pub fn score(clips: &[Clip], total_beats: f64, audio: Option<&Envelope>) -> f32 {
    features::extract(clips, total_beats, audio).map_or(0.0, |features| model::MODEL.run(&features))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const BEATS: f64 = 512.0;

    /// A clip's row: start, duration, layer, blend mode, selection, graph.
    pub(crate) type Row = (f64, f64, i64, &'static str, String, &'static str);

    /// The clips of a score written the way a finished one is, from `from`
    /// to `to` beats: a wash under everything, a moving look that changes
    /// every eight beats on its own group, and strobes on the off phrases.
    pub(crate) fn show(from: f64, to: f64) -> Vec<Row> {
        const WASH: &str = r#"{"nodes":{"c":{"kind":"color","inputs":{"color":[1,0.4,0.1]}}}}"#;
        const LOOK: &str = r#"{"nodes":{"t":{"kind":"time","inputs":{"every":1}},"k":{"kind":"curve","inputs":{"x":{"node":"t"},"shape":{"points":[[0,1],[1,0.4]]}}},"s":{"kind":"space"},"c":{"kind":"color","inputs":{"brightness":{"node":"k"}}}}}"#;
        const STROBE: &str = r#"{"nodes":{"s":{"kind":"strobe"},"t":{"kind":"time"}}}"#;
        let group = |name: &str| format!(r#"{{"groups":["{name}"]}}"#);
        let mut rows = Vec::new();
        let mut beat = from;
        while beat < to {
            let phrase = (beat / 8.0) as usize;
            if phrase.is_multiple_of(4) {
                let all = r#"{"all":true}"#.to_owned();
                rows.push((beat, 32f64.min(to - beat), 0, "replace", all, WASH));
            }
            let lead = group(["front", "back", "sides"][phrase % 3]);
            rows.push((beat, 8f64.min(to - beat), 1, "replace", lead, LOOK));
            if phrase % 2 == 1 {
                rows.push((beat + 4.0, 4.0, 2, "add", group("strobes"), STROBE));
            }
            beat += 8.0;
        }
        rows
    }

    fn clips(from: f64, to: f64) -> Vec<Clip> {
        show(from, to)
            .iter()
            .map(|(start, duration, layer, blend, selection, graph)| {
                Clip::read(*start, *duration, *layer, blend, selection, graph)
            })
            .collect()
    }

    /// The preview waveform of a track that is `intro` loud for its first
    /// quarter and full after.
    pub(crate) fn waveform(intro: f32) -> Vec<f32> {
        (0..1000)
            .flat_map(|bucket| {
                let level = if bucket < 250 { intro } else { 0.9 };
                [-level, level]
            })
            .collect()
    }

    fn audio(intro: f32) -> Envelope {
        Envelope::of(&waveform(intro), None).unwrap()
    }

    #[test]
    fn a_score_with_nothing_in_the_song_is_nothing() {
        let loud = audio(0.9);
        assert_eq!(score(&[], BEATS, Some(&loud)), 0.0);
        assert_eq!(score(&clips(BEATS, 2.0 * BEATS), BEATS, None), 0.0);
        assert_eq!(score(&clips(0.0, BEATS), 0.0, Some(&loud)), 0.0);
    }

    #[test]
    fn a_show_lit_from_end_to_end_is_complete() {
        let whole = clips(0.0, BEATS);
        assert!(score(&whole, BEATS, Some(&audio(0.9))) > 0.95);
        assert!(score(&whole, BEATS, None) > 0.95);
    }

    #[test]
    fn a_show_cut_short_reads_as_the_part_that_is_written() {
        for audio in [None, Some(audio(0.9))] {
            let upto = |fraction: f64| score(&clips(0.0, BEATS * fraction), BEATS, audio.as_ref());
            let half = upto(0.5);
            assert!((0.4..0.6).contains(&half), "half a show read {half}");
            assert!(upto(0.25) < half && half < upto(0.75) && upto(0.75) < upto(1.0));
        }
    }

    #[test]
    fn a_dark_intro_costs_only_where_the_music_is_loud() {
        // Nothing lit for the first quarter of the track.
        let late = clips(BEATS / 4.0, BEATS);
        let over_quiet = score(&late, BEATS, Some(&audio(0.02)));
        let over_loud = score(&late, BEATS, Some(&audio(0.9)));
        assert!(
            over_quiet > 0.95,
            "a quiet intro left dark read {over_quiet}"
        );
        assert!(over_loud < 0.85, "a loud intro left dark read {over_loud}");
    }

    #[test]
    fn without_a_waveform_a_score_is_judged_on_its_clips() {
        // With nothing to say the intro is quiet, leaving it dark counts.
        let late = score(&clips(BEATS / 4.0, BEATS), BEATS, None);
        assert!(late > 0.5 && late < 0.9, "a dark intro unheard read {late}");
        assert!(late < score(&clips(0.0, BEATS), BEATS, None));
    }
}
