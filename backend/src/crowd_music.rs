//! A song as a dancing crowd hears it: beat timeline, energy envelope, drop
//! beats and dance style derived from the track's beat grid and bass level.

use luma_crowd::library::Style;
use luma_crowd::night::Music;
use luma_patterns::BeatTimeline;

use crate::models::beat_grid::BeatGrid;

/// How often a song's energy is measured, a second.
const LEVELS_PER_S: f64 = 2.0;
/// How much of a song round a moment says how hard it goes there, seconds
/// either way.
const LISTENS_S: f64 = 4.0;
/// A drop is on its way this long before, beats.
const NEAR_BEATS: f64 = 32.0;

/// A song as a crowd hears it.
pub struct Song {
    beats: BeatTimeline,
    bpm: f32,
    style: Style,
    /// How hard it goes, 0 to 1, [`LEVELS_PER_S`] a second.
    levels: Vec<f32>,
    /// The beats its drops come on, in order.
    drops: Vec<f64>,
}

impl Song {
    #[must_use]
    pub fn new(grid: &BeatGrid, bass_at: impl Fn(f32) -> f32) -> Option<Self> {
        let length = f64::from(*grid.beats.last()?);
        let bass: Vec<f32> = (0..(length * LEVELS_PER_S) as usize)
            .map(|i| {
                // Four looks at each: one alone can fall between two kicks.
                (0..4)
                    .map(|k| bass_at(((i as f64 + f64::from(k) / 4.0) / LEVELS_PER_S) as f32))
                    .fold(0.0, f32::max)
            })
            .collect();
        let beats = grid.timeline().ok()?;
        let drops = drops(&bass)
            .into_iter()
            .filter_map(|i| beats.beat_at(i as f64 / LEVELS_PER_S).ok())
            // It comes with a bar, and the measure is coarser than a beat.
            .map(|beat| (beat / 4.0).round() * 4.0)
            .collect();
        Some(Self {
            drops,
            beats,
            bpm: grid.bpm,
            style: style_at(grid.bpm),
            levels: levels(&bass),
        })
    }

    #[must_use]
    pub fn at(&self, seconds: f64) -> Music {
        let at = (seconds * LEVELS_PER_S).max(0.0);
        let level = |i: usize| {
            self.levels
                .get(i)
                .or(self.levels.last())
                .copied()
                .unwrap_or(0.0)
        };
        let (i, along) = (at as usize, at.fract() as f32);
        // Only a time that is no number has no beat.
        let beat = self.beats.beat_at(seconds).unwrap_or(0.0);
        let next = self.drops.partition_point(|drop| *drop <= beat);
        let near = |drop: &&f64| **drop - beat < NEAR_BEATS;
        let drop = self.drops.get(next).filter(near);
        Music {
            beat,
            drop: drop.or(self.drops[..next].last()).copied(),
            bpm: self.bpm,
            energy: level(i) + (level(i + 1) - level(i)) * along,
            style: self.style,
        }
    }
}

/// Where the bass comes in after a while without, as indices into `bass`.
fn drops(bass: &[f32]) -> Vec<usize> {
    let mut sorted = bass.to_vec();
    sorted.sort_unstable_by(f32::total_cmp);
    let loud = sorted.get(sorted.len() * 9 / 10).copied().unwrap_or(0.0);
    let seconds = |s: f64| (s * LEVELS_PER_S) as usize;
    let mean = |of: &[f32]| of.iter().sum::<f32>() / of.len() as f32;
    let rises: Vec<f32> = (0..bass.len())
        .map(|i| {
            let (before, after) = (seconds(6.0), seconds(4.0));
            if loud < 1e-4 || i < before || i + after > bass.len() {
                return 0.0;
            }
            let after = mean(&bass[i..i + after]) / loud;
            let rise = after - mean(&bass[i - before..i]) / loud;
            if after > 0.6 {
                rise
            } else {
                0.0
            }
        })
        .collect();
    let reach = seconds(8.0);
    (0..rises.len())
        .filter(|&i| {
            let near = &rises[i.saturating_sub(reach)..(i + reach + 1).min(rises.len())];
            // The first of equals.
            let steepest = near.iter().copied().fold(0.0, f32::max);
            let first = near.iter().position(|rise| *rise == steepest);
            rises[i] > 0.4 && first == Some(i - i.saturating_sub(reach))
        })
        .collect()
}

/// Bass over a while, against the song's own loudest: a breakdown has none.
fn levels(bass: &[f32]) -> Vec<f32> {
    let reach = (LISTENS_S * LEVELS_PER_S) as usize;
    let heard: Vec<f32> = (0..bass.len())
        .map(|i| {
            let near = &bass[i.saturating_sub(reach)..(i + reach + 1).min(bass.len())];
            near.iter().sum::<f32>() / near.len() as f32
        })
        .collect();
    let mut sorted = heard.clone();
    sorted.sort_unstable_by(f32::total_cmp);
    let loud = sorted
        .get(sorted.len() * 9 / 10)
        .copied()
        .unwrap_or(0.0)
        .max(1e-4);
    heard.iter().map(|level| (level / loud).min(1.0)).collect()
}

/// The music a tempo is most often.
fn style_at(bpm: f32) -> Style {
    match bpm {
        ..100.0 => Style::Bass,
        ..127.5 => Style::House,
        ..138.0 => Style::Techno,
        ..160.0 => Style::Bass,
        _ => Style::DrumAndBass,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_breakdown_reads_quieter_than_the_drop() {
        let bass: Vec<f32> = (0..200)
            .map(|i| if (80..120).contains(&i) { 0.02 } else { 0.7 })
            .collect();
        let levels = levels(&bass);
        assert!(levels[100] < 0.1 && levels[40] > 0.9);
    }

    #[test]
    fn a_drop_is_where_the_bass_comes_back() {
        // An intro without bass, a break of 20 s, and one missing kick.
        let bass: Vec<f32> = (0..400)
            .map(|i| match i {
                0..60 | 160..200 | 300 => 0.02,
                _ => 0.7,
            })
            .collect();
        assert_eq!(drops(&bass), [60, 200]);
        assert!(drops(&[0.7; 400]).is_empty());
        assert!(drops(&[0.0; 400]).is_empty());
        assert!(drops(&[]).is_empty());
    }
}
