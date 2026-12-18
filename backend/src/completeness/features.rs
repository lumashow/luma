//! What the model reads of a score: the track cut into 64 equal bins, with
//! what the clips and the audio do in each, and a handful of figures for the
//! track as a whole.
//!
//! This is the arithmetic the weights were trained on, so none of it is
//! tunable here: a changed threshold, bin count or scale describes a score to
//! the model in words it never learned.

use std::collections::HashSet;

use serde_json::Value;

use super::graph::Graph;
use crate::models::waveforms::{BandEnvelopes, BandGains};

pub(super) const BINS: usize = 64;
pub(super) const CHANNELS: usize = 19;
pub(super) const GLOBALS: usize = 28;

/// One channel's value in every bin of the track.
type Lane = [f32; BINS];

pub(super) struct Features {
    pub(super) lanes: [Lane; CHANNELS],
    pub(super) globals: [f32; GLOBALS],
}

// The lanes, in the order the model takes them.
const LIT: usize = 0;
const COVERED: usize = 1;
const LIGHT_DENSITY: usize = 2;
const TARGETS: usize = 3;
const ONSETS: usize = 4;
const OFFSETS: usize = 5;
const DYNAMIC: usize = 6;
const OVERLAY: usize = 7;
const CLIP_LENGTH: usize = 8;
const REPEATING: usize = 9;
const FADE_IN: usize = 10;
const FADE_OUT: usize = 11;
const POSITION: usize = 12;
/// Loudness, then the low, mid and high bands.
const AUDIO: usize = 13;
const FLUX: usize = 17;
const UNLIT_DEMAND: usize = 18;

/// The blend modes that add to what is under them rather than replace it.
const OVERLAY_BLENDS: [&str; 4] = ["add", "screen", "max", "offset"];

/// What the model reads of one clip.
#[derive(Clone, Debug)]
pub struct Clip {
    start: f64,
    duration: f64,
    z_index: i64,
    /// What it selects, spelled so two clips selecting the same groups agree.
    target: String,
    overlay: bool,
    graph: Graph,
}

impl Clip {
    /// A clip as its row stores it, `start` and `duration` in beats.
    pub fn read(
        start: f64,
        duration: f64,
        z_index: i64,
        blend_mode: &str,
        selection_json: &str,
        graph_json: &str,
    ) -> Self {
        Self {
            start,
            duration,
            z_index,
            target: target(selection_json),
            overlay: z_index > 1
                || OVERLAY_BLENDS.contains(&blend_mode.to_ascii_lowercase().as_str()),
            graph: Graph::read(graph_json, duration),
        }
    }
}

/// A stored selection in one spelling: `all`, or its group ids in order.
fn target(selection_json: &str) -> String {
    let spelled = selection_json.trim();
    let Ok(Value::Object(selection)) = serde_json::from_str(spelled) else {
        return if spelled.is_empty() { "all" } else { spelled }.to_owned();
    };
    if selection.is_empty() || selection.get("all") == Some(&Value::Bool(true)) {
        return "all".to_owned();
    }
    match selection.get("groups").and_then(Value::as_array) {
        Some(groups) if !groups.is_empty() => {
            let mut ids: Vec<&str> = groups.iter().filter_map(Value::as_str).collect();
            ids.sort_unstable();
            format!("g:{}", ids.join(","))
        }
        _ => spelled.to_owned(),
    }
}

/// A track's loudness and its low, mid and high bands, each in 64 bins of a
/// byte: all the model hears of the audio.
///
/// A byte a bin because that is what the weights were trained on; a finer
/// envelope would be one they have not seen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope([[u8; BINS]; 4]);

impl Envelope {
    /// From a track's stored preview waveform: `preview_samples` is its
    /// min/max pairs, `preview_bands` its band envelopes in stored units.
    /// `None` when there is too little waveform to describe.
    pub fn of(preview_samples: &[f32], preview_bands: Option<&BandEnvelopes>) -> Option<Self> {
        let (pairs, _) = preview_samples.as_chunks::<2>();
        let peaks: Vec<f32> = pairs
            .iter()
            .map(|[low, high]| finite(low.abs().max(high.abs())))
            .collect();
        if peaks.len() < 2 {
            return None;
        }
        // Loudness against the track's own 95th percentile, so one transient
        // does not flatten the rest.
        let mut loudness = binned(&peaks, 1.0);
        let mut sorted = loudness;
        sorted.sort_by(f32::total_cmp);
        let at = 0.95 * (BINS - 1) as f32;
        let below = at.floor() as usize;
        let reference = sorted[below] + at.fract() * (sorted[below + 1] - sorted[below]);
        loudness = loudness.map(|level| {
            if reference > 1e-6 {
                (level / reference).clamp(0.0, 1.0)
            } else {
                0.0
            }
        });

        let bands = match preview_bands.filter(|bands| bands.low.len() >= 4) {
            Some(bands) => {
                let [low, mid, high] = BandGains::ceilings();
                [
                    binned(&bands.low, low),
                    binned(&bands.mid, mid),
                    binned(&bands.high, high),
                ]
                .map(|band| band.map(|level| level.clamp(0.0, 1.0)))
            }
            // No bands stored: each is taken for the loudness, compressed as
            // a stored band is.
            None => [loudness.map(|level| (1.0 + 9.0 * level).log10()); 3],
        };
        let byte = |level: f32| (level * 255.0).round_ties_even() as u8;
        Some(Self([
            loudness.map(byte),
            bands[0].map(byte),
            bands[1].map(byte),
            bands[2].map(byte),
        ]))
    }

    fn levels(&self) -> [Lane; 4] {
        self.0.map(|lane| lane.map(|byte| f32::from(byte) / 255.0))
    }
}

fn finite(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

/// `values` averaged into the track's bins, each over `ceiling`.
fn binned(values: &[f32], ceiling: f32) -> Lane {
    std::array::from_fn(|bin| {
        let from = bin * values.len() / BINS;
        let to = ((bin + 1) * values.len() / BINS).max(from + 1);
        let sum: f32 = values[from..to].iter().map(|value| finite(*value)).sum();
        sum / (to - from) as f32 / ceiling
    })
}

/// How strongly the audio in each bin calls for light: nothing for silence
/// and tails, about one for a full section with bass.
fn demand(levels: &[Lane; 4]) -> Lane {
    // A stored band is `log10(1 + 9x)` of its linear level.
    let linear = |level: f32| (10f32.powf(level) - 1.0) / 9.0;
    std::array::from_fn(|bin| {
        let low = linear(levels[1][bin]);
        let energy = 0.50 * levels[0][bin]
            + 0.25 * low
            + 0.15 * linear(levels[2][bin])
            + 0.10 * linear(levels[3][bin]);
        ((energy - 0.14) / 0.86).clamp(0.0, 1.0).powf(0.85) * (1.0 + 0.25 * low)
    })
}

type Span = (f64, f64);

/// `spans` with every overlap and touch joined, in order.
fn merged(spans: &[Span]) -> Vec<Span> {
    let mut sorted = spans.to_vec();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut merged: Vec<Span> = Vec::with_capacity(sorted.len());
    for (start, end) in sorted {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// The track's bins, `bin_size` beats each.
#[derive(Clone, Copy)]
struct Bins {
    bin_size: f64,
}

impl Bins {
    fn holding(self, beat: f64) -> usize {
        ((beat / self.bin_size).floor() as isize).clamp(0, BINS as isize - 1) as usize
    }

    /// Each bin a span reaches with the fraction of the bin it fills. A span
    /// that ends on a bin's edge does not reach the bin after.
    fn filled(self, (start, end): Span) -> impl Iterator<Item = (usize, f64)> {
        (self.holding(start)..=self.holding(end - 1e-9)).filter_map(move |bin| {
            let from = bin as f64 * self.bin_size;
            let overlap = end.min(from + self.bin_size) - start.max(from);
            (overlap > 0.0).then_some((bin, overlap / self.bin_size))
        })
    }

    /// How much of each bin the union of `spans` fills.
    fn coverage(self, spans: &[Span]) -> Lane {
        let mut lane = [0f32; BINS];
        for span in merged(spans) {
            for (bin, fraction) in self.filled(span) {
                lane[bin] += fraction as f32;
            }
        }
        lane.map(|filled| filled.min(1.0))
    }
}

/// Of the union of `spans` over a track `total` long: the fraction covered,
/// where it starts and ends, and its widest gap and two widest gaps together,
/// all as fractions of the track.
fn extent(spans: &[Span], total: f64) -> [f64; 5] {
    let merged = merged(spans);
    let (Some(first), Some(last)) = (merged.first(), merged.last()) else {
        return [0.0, 1.0, 0.0, 1.0, 1.0];
    };
    let covered: f64 = merged.iter().map(|(start, end)| end - start).sum();
    let mut gaps: Vec<f64> = merged
        .windows(2)
        .map(|pair| (pair[1].0 - pair[0].1) / total)
        .collect();
    gaps.sort_by(|a, b| b.total_cmp(a));
    [
        (covered / total).min(1.0),
        (first.0 / total).clamp(0.0, 1.0),
        (last.1 / total).clamp(0.0, 1.0),
        gaps.first().copied().unwrap_or(0.0),
        gaps.iter()
            .take(2)
            .filter(|gap| **gap > 0.02)
            .sum::<f64>()
            .min(1.0),
    ]
}

/// The fraction of the track's bins that `holds` is true of.
fn bins_where(holds: impl Fn(usize) -> bool) -> f32 {
    (0..BINS).filter(|bin| holds(*bin)).count() as f32 / BINS as f32
}

/// `None` when no clip lies inside the track, which is nothing to estimate.
pub(super) fn extract(
    clips: &[Clip],
    total_beats: f64,
    audio: Option<&Envelope>,
) -> Option<Features> {
    if total_beats <= 0.0 {
        return None;
    }
    let bins = Bins {
        bin_size: total_beats / BINS as f64,
    };
    let mut lanes = [[0f32; BINS]; CHANNELS];
    let (mut every, mut light, mut dynamic, mut overlay, mut repeating) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut length_sum = [0f32; BINS];
    let mut length_weight = [0f32; BINS];
    let mut light_overlap = [0f32; BINS];
    let mut onsets = [0f32; BINS];
    let mut offsets = [0f32; BINS];
    let mut targets_in: [HashSet<&str>; BINS] = std::array::from_fn(|_| HashSet::new());
    let mut targets = HashSet::new();
    let mut layers = HashSet::new();
    let mut light_lengths = Vec::new();
    let mut dynamic_lights = 0usize;

    for clip in clips {
        let span = (
            clip.start.max(0.0),
            (clip.start + clip.duration).min(total_beats),
        );
        if clip.duration <= 0.0 || span.1 <= span.0 {
            continue;
        }
        every.push(span);
        targets.insert(clip.target.as_str());
        layers.insert(clip.z_index);
        let (first, last) = (bins.holding(span.0), bins.holding(span.1 - 1e-9));
        onsets[first] += 1.0;
        offsets[last] += 1.0;
        let length = (clip.duration.ln_1p() / 5.0).min(1.0);
        for (bin, fraction) in bins.filled(span) {
            targets_in[bin].insert(clip.target.as_str());
            length_sum[bin] += (length * fraction) as f32;
            length_weight[bin] += fraction as f32;
            if clip.graph.light {
                light_overlap[bin] += fraction as f32;
            }
        }
        if !clip.graph.light {
            continue;
        }
        light.push(span);
        light_lengths.push(span.1 - span.0);
        if clip.graph.dynamic {
            dynamic_lights += 1;
            dynamic.push(span);
        }
        if clip.overlay {
            overlay.push(span);
        }
        if clip.graph.repeating {
            repeating.push(span);
        }
        if clip.graph.fade_in {
            lanes[FADE_IN][first] = 1.0;
        }
        if clip.graph.fade_out {
            lanes[FADE_OUT][last] = 1.0;
        }
    }
    if every.is_empty() {
        return None;
    }

    lanes[LIT] = bins.coverage(&light);
    lanes[COVERED] = bins.coverage(&every);
    lanes[DYNAMIC] = bins.coverage(&dynamic);
    lanes[OVERLAY] = bins.coverage(&overlay);
    lanes[REPEATING] = bins.coverage(&repeating);
    for bin in 0..BINS {
        lanes[LIGHT_DENSITY][bin] = light_overlap[bin].ln_1p() / 2.5;
        lanes[TARGETS][bin] = (targets_in[bin].len() as f32).ln_1p() / 2.0;
        lanes[ONSETS][bin] = onsets[bin].ln_1p() / 2.5;
        lanes[OFFSETS][bin] = offsets[bin].ln_1p() / 2.5;
        if length_weight[bin] > 1e-6 {
            lanes[CLIP_LENGTH][bin] = length_sum[bin] / length_weight[bin];
        }
        lanes[POSITION][bin] = bin as f32 / (BINS - 1) as f32;
    }

    let [lit_fraction, lit_from, lit_to, widest_gap, widest_two] = extent(&light, total_beats);
    let [covered_fraction, ..] = extent(&every, total_beats);
    let lit = lanes[LIT].map(|filled| filled > 0.0);
    let lit_bins: Vec<usize> = (0..BINS).filter(|bin| lit[*bin]).collect();

    // How dense the first and last lit bins are against the lit bins overall:
    // a score that thins out toward one end is one still being written.
    let density = |bins: &[usize]| {
        bins.iter()
            .map(|bin| lanes[LIGHT_DENSITY][*bin])
            .sum::<f32>()
            / bins.len() as f32
    };
    let (opening, closing) = if lit_bins.is_empty() {
        (0.0, 0.0)
    } else {
        let overall = f64::from(density(&lit_bins)) + 1e-4;
        let edge = lit_bins.len().min(3);
        let against = |bins: &[usize]| (f64::from(density(bins)) / overall).min(2.0) / 2.0;
        (
            against(&lit_bins[..edge]),
            against(&lit_bins[lit_bins.len() - edge..]),
        )
    };

    light_lengths.sort_by(f64::total_cmp);
    let middle = light_lengths.len() / 2;
    let median_length = match light_lengths.len() {
        0 => 0.0,
        count if count % 2 == 1 => light_lengths[middle],
        _ => 0.5 * (light_lengths[middle - 1] + light_lengths[middle]),
    };
    let counted = |count: usize, scale: f64| ((count as f64).ln_1p() / scale).min(1.5) as f32;

    let mut globals = [0f32; GLOBALS];
    globals[..22].copy_from_slice(&[
        if light.is_empty() { 0.0 } else { 1.0 },
        counted(every.len(), 7.0),
        counted(light.len(), 7.0),
        (total_beats.ln_1p() / 7.0).min(1.5) as f32,
        lit_fraction as f32,
        covered_fraction as f32,
        bins_where(|bin| lit[bin]),
        bins_where(|bin| lanes[COVERED][bin] > 0.0),
        lit_from as f32,
        lit_to as f32,
        (lit_to - lit_from).max(0.0) as f32,
        (median_length.ln_1p() / 5.0).min(1.0) as f32,
        (1.0 - lit_to) as f32,
        widest_gap as f32,
        widest_two as f32,
        counted(targets.len(), 3.0),
        counted(layers.len(), 3.0),
        if light.is_empty() {
            0.0
        } else {
            dynamic_lights as f32 / light.len() as f32
        },
        bins_where(|bin| onsets[bin] > 0.0),
        bins_where(|bin| onsets[bin] > 0.0 || offsets[bin] > 0.0),
        closing as f32,
        opening as f32,
    ]);

    if let Some(audio) = audio {
        let levels = audio.levels();
        let demand = demand(&levels);
        lanes[AUDIO..AUDIO + 4].copy_from_slice(&levels);
        for bin in 1..BINS {
            lanes[FLUX][bin] = ((levels[0][bin] - levels[0][bin - 1]).abs() * 2.0
                + (levels[1][bin] - levels[1][bin - 1]).abs())
            .min(1.0);
        }
        for bin in 0..BINS {
            lanes[UNLIT_DEMAND][bin] = if lit[bin] { 0.0 } else { demand[bin] };
        }
        globals[22..].copy_from_slice(&unmet(&demand, &lit));
    }

    Some(Features { lanes, globals })
}

/// The audio's whole-track figures: that there is audio, the share of its
/// demand that is lit, the share before the first lit bin and after the last,
/// and the widest unlit stretch between them, alone and with the next widest.
fn unmet(demand: &Lane, lit: &[bool; BINS]) -> [f32; 6] {
    let total: f32 = demand.iter().sum();
    if total <= 1e-5 {
        // Audio that asks for nothing: what is lit stands in for what is met.
        return [1.0, bins_where(|bin| lit[bin]), 0.0, 0.0, 0.0, 0.0];
    }
    let (Some(first), Some(last)) = (
        lit.iter().position(|lit| *lit),
        lit.iter().rposition(|lit| *lit),
    ) else {
        return [1.0, 0.0, 1.0, 1.0, 1.0, 1.0];
    };
    let share = |bins: &[f32]| bins.iter().sum::<f32>() / total;
    let met: f32 = (0..BINS)
        .filter(|bin| lit[*bin])
        .map(|bin| demand[bin])
        .sum();
    // Each run of unlit bins between the first lit one and the last.
    let mut gaps = Vec::new();
    let mut gap = 0f32;
    for bin in first..=last {
        if !lit[bin] {
            gap += demand[bin];
        } else if gap > 0.0 {
            gaps.push(gap / total);
            gap = 0.0;
        }
    }
    gaps.sort_by(|a, b| b.total_cmp(a));
    [
        1.0,
        met / total,
        share(&demand[..first]),
        share(&demand[last + 1..]),
        gaps.first().copied().unwrap_or(0.0),
        gaps.iter()
            .take(2)
            .filter(|gap| **gap > 0.015)
            .sum::<f32>()
            .min(1.0),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selection_reads_the_same_however_it_is_spelled() {
        assert_eq!(target(r#"{"all":true}"#), target("{}"));
        assert_eq!(target(""), target(r#"{ "all": true }"#));
        assert_eq!(
            target(r#"{"groups":["b","a"]}"#),
            target(r#"{"groups": ["a", "b"]}"#)
        );
        assert_ne!(
            target(r#"{"groups":["a"]}"#),
            target(r#"{"groups":["a","b"]}"#)
        );
        assert_ne!(target(r#"{"groups":["a"]}"#), target(r#"{"all":true}"#));
    }

    #[test]
    fn a_span_ending_on_a_bin_edge_stays_out_of_the_next_bin() {
        let bins = Bins { bin_size: 8.0 };
        let reached: Vec<usize> = bins.filled((8.0, 16.0)).map(|(bin, _)| bin).collect();
        assert_eq!(reached, [1]);
        assert_eq!(bins.holding(16.0 - 1e-9), 1);
    }

    #[test]
    fn overlapping_clips_cover_a_bin_once() {
        let bins = Bins { bin_size: 8.0 };
        let lane = bins.coverage(&[(0.0, 6.0), (4.0, 12.0), (20.0, 22.0)]);
        assert_eq!(lane[0], 1.0);
        assert_eq!(lane[1], 0.5);
        assert_eq!(lane[2], 0.25);
        assert_eq!(lane[3], 0.0);
    }

    #[test]
    fn an_envelope_is_relative_to_the_song_and_needs_a_waveform() {
        assert_eq!(Envelope::of(&[], None), None);
        let waveform = |gain: f32| -> Vec<f32> {
            (0..1000)
                .flat_map(|bucket| {
                    let level = if bucket < 500 { 0.1 } else { 1.0 } * gain;
                    [-level, level]
                })
                .collect()
        };
        let quiet = Envelope::of(&waveform(0.25), None).unwrap();
        let loud = Envelope::of(&waveform(1.0), None).unwrap();
        // The same track turned down is the same track.
        assert_eq!(quiet, loud);
        let levels = loud.levels();
        assert!(levels[0][0] < levels[0][BINS - 1]);
        assert_eq!(levels[0][BINS - 1], 1.0);
    }

    #[test]
    fn stored_bands_are_read_against_their_ceilings() {
        let samples = vec![0.5f32; 2000];
        let [low, mid, high] = BandGains::ceilings();
        let bands = BandEnvelopes {
            low: vec![low; 1000],
            mid: vec![mid / 2.0; 1000],
            high: vec![high * 4.0; 1000],
        };
        let levels = Envelope::of(&samples, Some(&bands)).unwrap().levels();
        assert_eq!(levels[1][10], 1.0);
        assert!((levels[2][10] - 0.5).abs() < 1.0 / 255.0);
        assert_eq!(levels[3][10], 1.0);
    }
}
