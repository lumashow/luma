use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BeatGrid {
    pub beats: Vec<f32>,
    pub downbeats: Vec<f32>,
    pub bpm: f32,
    pub downbeat_offset: f32,
    pub beats_per_bar: i32,
}

impl BeatGrid {
    /// The same musical origin and variable-tempo clock for authored clips,
    /// preview sampling, and playback.
    pub fn timeline(&self) -> luma_patterns::Result<luma_patterns::BeatTimeline> {
        luma_patterns::BeatTimeline::new(
            self.beats.iter().map(|time| f64::from(*time)).collect(),
            f64::from(
                self.downbeats
                    .first()
                    .copied()
                    .unwrap_or(self.downbeat_offset),
            ),
        )
    }
}

/// One change a person makes to a beat grid by hand.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum GridAdjustment {
    /// Every beat this many seconds later; earlier when negative.
    Slide(f64),
    /// Bars start this many beats later; earlier when negative.
    BarStart(i32),
    /// The tempo times this, about the first bar line.
    Tempo(f64),
    /// A beat between every two: twice the tempo.
    Double,
    /// Every other beat: half the tempo.
    Halve,
}

impl GridAdjustment {
    /// `self` then `next` as one adjustment, when one says both.
    fn then(self, next: Self) -> Option<Self> {
        match (self, next) {
            (Self::Slide(a), Self::Slide(b)) => Some(Self::Slide(a + b)),
            (Self::BarStart(a), Self::BarStart(b)) => Some(Self::BarStart(a + b)),
            (Self::Tempo(a), Self::Tempo(b)) => Some(Self::Tempo(a * b)),
            _ => None,
        }
    }

    fn changes_nothing(self) -> bool {
        match self {
            Self::Slide(seconds) => seconds.abs() < 1e-9,
            Self::BarStart(beats) => beats == 0,
            Self::Tempo(ratio) => (ratio - 1.).abs() < 1e-12,
            Self::Double | Self::Halve => false,
        }
    }

    /// Add `next` to the end of `list`, folded into the adjustment before it
    /// when the two are of a kind, so a drag is one slide however many moves
    /// it took.
    pub fn push(list: &mut Vec<Self>, next: Self) {
        match (list.last().copied(), next) {
            (Some(Self::Double), Self::Halve) | (Some(Self::Halve), Self::Double) => {
                list.pop();
            }
            (Some(last), next) => match last.then(next) {
                Some(merged) if merged.changes_nothing() => {
                    list.pop();
                }
                Some(merged) => *list.last_mut().unwrap() = merged,
                None if next.changes_nothing() => {}
                None => list.push(next),
            },
            (None, next) if next.changes_nothing() => {}
            (None, next) => list.push(next),
        }
    }
}

/// How an adjusted grid numbers the beats of the grid it came from: beat `b`
/// there is beat `scale * b + shift` here. Clips are placed in beats, so this
/// is what keeps each on the beat it was on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BeatMap {
    pub scale: f64,
    pub shift: f64,
}

impl BeatMap {
    pub fn is_identity(&self) -> bool {
        self.scale == 1. && self.shift == 0.
    }

    /// Move `clip` from the grid this map came from onto the adjusted one.
    pub fn apply(&self, clip: &mut luma_patterns::Clip) {
        clip.start = self.scale * clip.start + self.shift;
        clip.duration *= self.scale;
    }
}

/// More beats than any track has: a tempo that asks for more is a mistake.
const MAX_BEATS: usize = 200_000;
/// How far past an edge of the track, in seconds, a beat still counts as on
/// it: a beat slid to the very start must not be lost to rounding.
const EDGE: f64 = 1e-6;

impl BeatGrid {
    /// This grid after `adjustments`, filled out to cover the track from its
    /// start to `end` seconds, and how its beats are numbered against this
    /// one's.
    ///
    /// A slide, a bar start and a tempo change carry the clips with the grid:
    /// a clip stays on its beat. Doubling and halving leave the clips where
    /// they sound, and renumber the beats under them.
    pub fn adjusted(
        &self,
        adjustments: &[GridAdjustment],
        end: f64,
    ) -> Result<(BeatGrid, BeatMap), String> {
        let mut map = BeatMap {
            scale: 1.,
            shift: 0.,
        };
        if adjustments.is_empty() {
            return Ok((self.clone(), map));
        }
        let no_grid = || "This track has no beat grid to adjust".to_string();
        let bar = i64::from(self.beats_per_bar.max(1));
        let mut times: Vec<f64> = self.beats.iter().map(|time| f64::from(*time)).collect();
        if times.len() < 2 || times.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(no_grid());
        }
        // Each beat's place in its bar; a downbeat is at 0. Beats before the
        // first downbeat count down to it.
        let mut starts = vec![false; times.len()];
        for downbeat in &self.downbeats {
            let downbeat = f64::from(*downbeat);
            let after = times.partition_point(|time| *time < downbeat);
            let nearest = [after.saturating_sub(1), after.min(times.len() - 1)]
                .into_iter()
                .min_by(|a, b| {
                    (times[*a] - downbeat)
                        .abs()
                        .total_cmp(&(times[*b] - downbeat).abs())
                })
                .unwrap();
            starts[nearest] = true;
        }
        let first = starts.iter().position(|start| *start).ok_or_else(no_grid)?;
        let mut since = 0;
        let mut places: Vec<i64> = (0..times.len())
            .map(|index| {
                if index < first {
                    return (index as i64 - first as i64).rem_euclid(bar);
                }
                since = if starts[index] { 0 } else { since + 1 };
                since % bar
            })
            .collect();
        // Where beat 0 of this grid, its first downbeat, is in `times`.
        let mut origin = first as f64;
        let mut tempo = 1.;

        for adjustment in adjustments {
            match *adjustment {
                GridAdjustment::Slide(seconds) if seconds.is_finite() => {
                    times.iter_mut().for_each(|time| *time += seconds);
                }
                GridAdjustment::Tempo(ratio) if ratio.is_finite() && ratio > 0. => {
                    let pivot = places
                        .iter()
                        .position(|place| *place == 0)
                        .map_or(times[0], |index| times[index]);
                    times
                        .iter_mut()
                        .for_each(|time| *time = pivot + (*time - pivot) / ratio);
                    tempo *= ratio;
                }
                GridAdjustment::BarStart(beats) => {
                    let beats = i64::from(beats);
                    places
                        .iter_mut()
                        .for_each(|place| *place = (*place - beats).rem_euclid(bar));
                    origin += beats as f64;
                }
                GridAdjustment::Double => {
                    if times.len() * 2 > MAX_BEATS {
                        return Err("That tempo is too fast for a beat grid".into());
                    }
                    times = (0..times.len() * 2 - 1)
                        .map(|index| match index % 2 {
                            0 => times[index / 2],
                            _ => (times[index / 2] + times[index / 2 + 1]) / 2.,
                        })
                        .collect();
                    places = (0..times.len())
                        .map(|index| (2 * places[index / 2] + (index % 2) as i64) % bar)
                        .collect();
                    origin *= 2.;
                    map.scale *= 2.;
                    tempo *= 2.;
                }
                GridAdjustment::Halve => {
                    // Keep the beats a whole number of new beats from the
                    // first bar line, so it stays one.
                    let anchor = places.iter().position(|place| *place == 0).unwrap_or(0);
                    let skipped = anchor % 2;
                    times = times.iter().copied().skip(skipped).step_by(2).collect();
                    if times.len() < 2 {
                        return Err("That tempo is too slow for this track".into());
                    }
                    let anchor = ((anchor - skipped) / 2) as i64;
                    places = (0..times.len() as i64)
                        .map(|index| (index - anchor).rem_euclid(bar))
                        .collect();
                    origin = (origin - skipped as f64) / 2.;
                    map.scale /= 2.;
                    tempo /= 2.;
                }
                GridAdjustment::Slide(_) | GridAdjustment::Tempo(_) => {
                    return Err("That is not a beat grid adjustment".into());
                }
            }
        }

        // Cover the track: no beat is kept outside it, and at an end that
        // falls short of the edge the beats continue at that end's spacing.
        let end = if end.is_finite() && end > 0. {
            end
        } else {
            f64::from(self.beats[self.beats.len() - 1])
        };
        let dropped = times.partition_point(|time| *time < -EDGE);
        let kept = times.partition_point(|time| *time <= end + EDGE);
        let (first_time, last_time) = (times[0], times[times.len() - 1]);
        let (lead, tail) = (times[1] - first_time, last_time - times[times.len() - 2]);
        let before = if dropped == 0 {
            (first_time / lead).floor().max(0.)
        } else {
            0.
        };
        let after = if kept == times.len() {
            ((end - last_time) / tail).floor().max(0.)
        } else {
            0.
        };
        let count = times.len() as f64 + before + after;
        if !count.is_finite() || count > MAX_BEATS as f64 {
            return Err("That tempo is too fast for a beat grid".into());
        }
        let (before, after) = (before as i64, after as i64);
        let (first_place, last_place) = (places[0], places[places.len() - 1]);
        let mut beats = Vec::new();
        let mut bars = Vec::new();
        let mut place = |time: f64, in_bar: i64| {
            beats.push(time.max(0.) as f32);
            bars.push(in_bar.rem_euclid(bar) == 0);
        };
        for step in (1..=before).rev() {
            place(first_time - step as f64 * lead, first_place - step);
        }
        for index in dropped..kept.max(dropped) {
            place(times[index], places[index]);
        }
        for step in 1..=after {
            place(last_time + step as f64 * tail, last_place + step);
        }
        origin += before as f64 - dropped as f64;

        let downbeats: Vec<f32> = beats
            .iter()
            .zip(&bars)
            .filter_map(|(time, bar)| bar.then_some(*time))
            .collect();
        let start = bars
            .iter()
            .position(|bar| *bar)
            .ok_or("That would leave the track without a bar line")?;
        map.shift = origin - start as f64;
        let grid = BeatGrid {
            beats,
            bpm: (f64::from(self.bpm) * tempo) as f32,
            downbeat_offset: downbeats[0],
            downbeats,
            beats_per_bar: self.beats_per_bar,
        };
        grid.timeline()
            .map_err(|_| "That would leave the track without a beat grid".to_string())?;
        Ok((grid, map))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixed grid: `count` beats `period` apart from `first`, a bar line
    /// every four from beat `downbeat`.
    fn grid(first: f64, period: f64, count: usize, downbeat: usize) -> BeatGrid {
        let beats: Vec<f32> = (0..count)
            .map(|index| (first + index as f64 * period) as f32)
            .collect();
        let downbeats: Vec<f32> = beats.iter().copied().skip(downbeat).step_by(4).collect();
        BeatGrid {
            downbeat_offset: downbeats[0],
            beats,
            downbeats,
            bpm: (60. / period) as f32,
            beats_per_bar: 4,
        }
    }

    fn sounds(before: &BeatGrid, adjustments: &[GridAdjustment], beat: f64) -> (f64, f64) {
        let (after, map) = before.adjusted(adjustments, 60.).unwrap();
        let was = before.timeline().unwrap().seconds_at(beat).unwrap();
        let is = after
            .timeline()
            .unwrap()
            .seconds_at(map.scale * beat + map.shift)
            .unwrap();
        (was, is)
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn a_slide_carries_every_beat_and_clip_with_it() {
        let before = grid(0.2, 0.5, 120, 3);
        let (after, map) = before
            .adjusted(&[GridAdjustment::Slide(-0.17)], 60.)
            .unwrap();
        assert!(near(f64::from(after.beats[0]), 0.03));
        assert!(near(
            f64::from(after.downbeats[0]),
            f64::from(before.downbeats[0]) - 0.17
        ));
        assert!(map.is_identity());
        let (was, is) = sounds(&before, &[GridAdjustment::Slide(-0.17)], 8.);
        assert!(near(is, was - 0.17));
    }

    #[test]
    fn a_grid_slid_past_the_start_keeps_its_clips_on_their_beats() {
        // The first downbeat is the first beat: sliding it before the start of
        // the track takes that bar line away, and sliding the other way makes
        // room for a bar before it. Either way a clip moves by the slide alone.
        let before = grid(0.1, 0.5, 120, 0);
        for slide in [-0.3, 2.2] {
            let adjustments = [GridAdjustment::Slide(slide)];
            let (after, _) = before.adjusted(&adjustments, 60.).unwrap();
            assert!(after.beats[0] >= 0. && after.beats[0] < 0.5);
            assert!(*after.beats.last().unwrap() <= 60.);
            let (was, is) = sounds(&before, &adjustments, 8.);
            assert!(near(is, was + slide), "slide {slide}: {was} -> {is}");
        }
    }

    #[test]
    fn moving_the_bar_start_moves_the_bars_and_their_clips_a_beat() {
        let before = grid(0.2, 0.5, 120, 1);
        let adjustments = [GridAdjustment::BarStart(1)];
        let (after, _) = before.adjusted(&adjustments, 60.).unwrap();
        assert_eq!(after.beats, before.beats);
        assert!(near(
            f64::from(after.downbeats[0]),
            f64::from(before.downbeats[0]) + 0.5
        ));
        let (was, is) = sounds(&before, &adjustments, 4.);
        assert!(near(is, was + 0.5));
        // Three beats later is one beat earlier, a bar on.
        let back = [GridAdjustment::BarStart(-1)];
        let (earlier, _) = before.adjusted(&back, 60.).unwrap();
        assert!(near(f64::from(earlier.downbeats[0]), 0.2));
        let (was, is) = sounds(&before, &back, 4.);
        assert!(near(is, was - 0.5));
    }

    #[test]
    fn a_tempo_change_turns_about_the_first_bar_line() {
        let before = grid(0.25, 0.5, 120, 0);
        let adjustments = [GridAdjustment::Tempo(1.25)];
        let (after, map) = before.adjusted(&adjustments, 60.).unwrap();
        assert!(near(f64::from(after.downbeats[0]), 0.25));
        assert!(near(f64::from(after.beats[1] - after.beats[0]), 0.4));
        assert!(near(f64::from(after.bpm), 150.));
        assert!(map.is_identity());
        // The faster grid needs more beats to reach the end of the track.
        assert!(after.beats.len() > before.beats.len());
        assert!(60. - f64::from(*after.beats.last().unwrap()) < 0.4);
    }

    #[test]
    fn doubling_and_halving_leave_clips_where_they_sound() {
        let before = grid(0.2, 0.5, 120, 2);
        for adjustments in [[GridAdjustment::Double], [GridAdjustment::Halve]] {
            let (after, _) = before.adjusted(&adjustments, 60.).unwrap();
            let faster = adjustments[0] == GridAdjustment::Double;
            let period = if faster { 0.25 } else { 1. };
            assert!(near(f64::from(after.beats[1] - after.beats[0]), period));
            assert!(near(f64::from(after.bpm), 60. / period));
            // Four beats to the bar still, and the first bar line stays one.
            assert!(near(
                f64::from(after.downbeats[1] - after.downbeats[0]),
                4. * period
            ));
            assert!(after
                .downbeats
                .iter()
                .any(|bar| near(f64::from(*bar), f64::from(before.downbeats[0]))));
            for beat in [0., 6., 17.5] {
                let (was, is) = sounds(&before, &adjustments, beat);
                assert!(near(is, was), "{adjustments:?} beat {beat}: {was} -> {is}");
            }
        }
    }

    #[test]
    fn adjustments_of_a_kind_fold_into_one() {
        let mut list = Vec::new();
        for next in [
            GridAdjustment::Slide(0.01),
            GridAdjustment::Slide(0.02),
            GridAdjustment::Double,
            GridAdjustment::Halve,
            GridAdjustment::Slide(-0.01),
            GridAdjustment::BarStart(1),
            GridAdjustment::BarStart(-1),
        ] {
            GridAdjustment::push(&mut list, next);
        }
        assert_eq!(list.len(), 1);
        assert!(matches!(list[0], GridAdjustment::Slide(by) if near(by, 0.02)));
        GridAdjustment::push(&mut list, GridAdjustment::Slide(-0.02));
        assert!(list.is_empty());
    }

    #[test]
    fn a_grid_that_cannot_be_is_refused() {
        let before = grid(0.2, 0.5, 120, 0);
        assert!(before.adjusted(&[GridAdjustment::Tempo(0.)], 60.).is_err());
        assert!(before
            .adjusted(&[GridAdjustment::Slide(f64::NAN)], 60.)
            .is_err());
        assert!(before.adjusted(&[GridAdjustment::Tempo(1e6)], 60.).is_err());
        assert_eq!(before.adjusted(&[], 60.).unwrap().0, before);
    }
}
