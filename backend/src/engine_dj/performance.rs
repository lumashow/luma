//! Engine's per-track analysis, stored in `PerformanceData` as compressed blobs.

use std::io::Read;

use flate2::read::ZlibDecoder;

use crate::models::beat_grid::BeatGrid;

/// Engine counts four beats to the bar: beat 0, 4, 8 and so on start one.
const BEATS_PER_BAR: i64 = 4;
/// More beats than any track has, to refuse a corrupt marker before expanding it.
const MAX_BEATS: i64 = 200_000;
const MARKER_BYTES: usize = 24;

/// One point of Engine's grid: a beat number at a sample position.
#[derive(Clone, Copy)]
struct Marker {
    sample: f64,
    beat: i64,
}

/// The beats of a `beatData` blob, in seconds of the track at its own sample
/// rate: the grid as the DJ adjusted it on the player. `None` when the track
/// has no grid.
pub fn beat_grid(blob: &[u8]) -> Result<Option<BeatGrid>, String> {
    let data = unpack(blob)?;
    let mut reader = Reader { data: &data, at: 0 };
    let rate = reader.f64_be()?;
    let samples = reader.f64_be()?;
    reader.skip(1)?;
    reader.markers()?; // The grid Engine detected, before any adjustment.
    let markers = reader.markers()?;
    if !(rate > 0.0 && samples > 0.0 && rate.is_finite() && samples.is_finite()) {
        return Err(format!(
            "Engine beat data has rate {rate} and length {samples}"
        ));
    }
    if markers.len() < 2 {
        return Ok(None);
    }
    let in_order = markers
        .windows(2)
        .all(|pair| pair[0].sample < pair[1].sample && pair[0].beat < pair[1].beat);
    let (first, last) = (markers[0], markers[markers.len() - 1]);
    if !in_order || last.beat.saturating_sub(first.beat) > MAX_BEATS {
        return Err("Engine beat grid markers are out of order".into());
    }

    let duration = samples / rate;
    let mut beats = Vec::new();
    let mut downbeats = Vec::new();
    let mut place = |beat: i64, sample: f64| {
        let at = sample / rate;
        if (0.0..=duration).contains(&at) {
            beats.push(at as f32);
            if beat.rem_euclid(BEATS_PER_BAR) == 0 {
                downbeats.push(at as f32);
            }
        }
    };
    for pair in markers.windows(2) {
        let per_beat = (pair[1].sample - pair[0].sample) / (pair[1].beat - pair[0].beat) as f64;
        for beat in pair[0].beat..pair[1].beat {
            place(
                beat,
                pair[0].sample + (beat - pair[0].beat) as f64 * per_beat,
            );
        }
    }
    place(last.beat, last.sample);
    if beats.is_empty() {
        return Ok(None);
    }

    let bpm = (last.beat - first.beat) as f64 / (last.sample - first.sample) * rate * 60.0;
    let downbeat_offset = downbeats.first().copied().unwrap_or(beats[0]);
    Ok(Some(BeatGrid {
        beats,
        downbeats,
        bpm: bpm as f32,
        downbeat_offset,
        beats_per_bar: BEATS_PER_BAR as i32,
    }))
}

/// Undo Qt's `qCompress`: a big-endian length, then a zlib stream.
fn unpack(blob: &[u8]) -> Result<Vec<u8>, String> {
    let (length, stream) = blob
        .split_first_chunk::<4>()
        .ok_or("Engine blob is too short")?;
    let length = u32::from_be_bytes(*length) as usize;
    let mut data = Vec::with_capacity(length.min(1 << 20));
    ZlibDecoder::new(stream)
        .take(length as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|error| format!("Engine blob did not decompress: {error}"))?;
    if data.len() != length {
        return Err(format!(
            "Engine blob holds {} bytes, its header declares {length}",
            data.len()
        ));
    }
    Ok(data)
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(count)
            .filter(|end| *end <= self.data.len())
            .ok_or("Engine beat data ends early")?;
        let taken = &self.data[self.at..end];
        self.at = end;
        Ok(taken)
    }

    fn skip(&mut self, count: usize) -> Result<(), String> {
        self.take(count).map(|_| ())
    }

    fn f64_be(&mut self) -> Result<f64, String> {
        Ok(f64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }

    /// A grid: a big-endian count, then little-endian markers of a sample
    /// position, a beat number and two counts this reader has no use for.
    fn markers(&mut self) -> Result<Vec<Marker>, String> {
        let count = i64::from_be_bytes(self.take(8)?.try_into().unwrap());
        let count = usize::try_from(count)
            .ok()
            .filter(|count| count.saturating_mul(MARKER_BYTES) <= self.data.len() - self.at)
            .ok_or("Engine beat grid declares more markers than it holds")?;
        (0..count)
            .map(|_| {
                let marker = self.take(MARKER_BYTES)?;
                Ok(Marker {
                    sample: f64::from_le_bytes(marker[..8].try_into().unwrap()),
                    beat: i64::from_le_bytes(marker[8..16].try_into().unwrap()),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    /// A real `beatData` blob from a Prime 4 on firmware 5.3: a 44.1 kHz track
    /// of 7,484,544 samples at a steady 150 BPM.
    const CAPTURED: &str = "0000008a789c7378dad1c000048e31bd0a209a910102984084c2ee0f07fefc8780b5401976885c83ebec18c7953095489a28d0c7c000007cd21f37";

    fn captured() -> Vec<u8> {
        (0..CAPTURED.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&CAPTURED[at..at + 2], 16).unwrap())
            .collect()
    }

    fn pack(data: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        let mut blob = (data.len() as u32).to_be_bytes().to_vec();
        blob.extend(encoder.finish().unwrap());
        blob
    }

    fn blob(rate: f64, samples: f64, markers: &[(f64, i64)]) -> Vec<u8> {
        let mut data = rate.to_be_bytes().to_vec();
        data.extend(samples.to_be_bytes());
        data.push(1);
        for _ in 0..2 {
            data.extend((markers.len() as i64).to_be_bytes());
            for (sample, beat) in markers {
                data.extend(sample.to_le_bytes());
                data.extend(beat.to_le_bytes());
                data.extend([0u8; 8]);
            }
        }
        data.extend([0u8; 9]);
        pack(&data)
    }

    #[test]
    fn a_captured_grid_reads_as_steady_beats_and_bars() {
        let grid = beat_grid(&captured()).unwrap().unwrap();
        assert!((grid.bpm - 150.0).abs() < 0.01);
        assert!((grid.beats[0] - 2030.0 / 44_100.0).abs() < 1e-4);
        assert_eq!(grid.downbeats[0], grid.beats[0]);
        assert_eq!(grid.downbeats[1], grid.beats[4]);
        assert!(grid.beats.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(*grid.beats.last().unwrap() <= 7_484_544.0 / 44_100.0);
    }

    #[test]
    fn beats_before_the_track_starts_are_left_out() {
        let grid = beat_grid(&blob(1000.0, 10_000.0, &[(-1000.0, -2), (9000.0, 18)]))
            .unwrap()
            .unwrap();
        assert!(grid.beats.iter().all(|at| *at >= 0.0));
        assert_eq!(grid.beats[0], 0.0);
    }

    #[test]
    fn a_grid_with_a_tempo_change_follows_each_stretch() {
        let grid = beat_grid(&blob(1000.0, 8000.0, &[(0.0, 0), (2000.0, 4), (6000.0, 6)]))
            .unwrap()
            .unwrap();
        assert_eq!(grid.beats, vec![0.0, 0.5, 1.0, 1.5, 2.0, 4.0, 6.0]);
    }

    #[test]
    fn a_track_with_no_markers_has_no_grid() {
        assert_eq!(beat_grid(&blob(44_100.0, 1000.0, &[])).unwrap(), None);
    }

    #[test]
    fn a_damaged_blob_is_an_error() {
        let whole = captured();
        assert!(beat_grid(&whole[..whole.len() / 2]).is_err());
        assert!(beat_grid(&pack(&[0u8; 12])).is_err());
        let backwards = blob(1000.0, 8000.0, &[(2000.0, 4), (0.0, 0)]);
        assert!(beat_grid(&backwards).is_err());
    }
}
