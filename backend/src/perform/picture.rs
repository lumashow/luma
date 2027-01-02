//! A deck's show as one picture: time across, every light in the venue down,
//! each pixel the light those heads give at that moment with all of the
//! deck's clips layered. The deck strip on Live shows it under the waveform.
//!
//! It is painted in tiles from the scene the deck plays. A tile is kept under
//! a digest of everything its pixels come from, so a track loaded again, an
//! edited score and light the model is still making repaint only the tiles
//! whose clips changed.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_util::StreamExt as _;

use super::Shared;
use crate::annotation_preview::{head_order, render_preview};
use crate::database::local::venue_access::{Read, VenueAccess, VenueResource};
use crate::eval::{Arena, CompiledAnnotation, Scene, Scope};
use crate::models::beat_grid::BeatGrid;
use crate::models::perform::{LightPicture, LightTile};
use crate::models::universe::{PrimitiveState, UniverseState};

/// Enough to show a chase that steps every 1/16 of a beat.
const COLUMNS_PER_BEAT: f64 = 16.;
const TILE_COLUMNS: usize = 512;
/// A longer track gets wider columns instead of more tiles.
const MAX_TILES: usize = 256;
/// Where in a column its light is read. A hit starts on a column's edge, and
/// read there rounding could put it in the column before.
const SAMPLE_AT: f64 = 0.25;
/// A track with no beat grid: two beats a second.
const UNTIMED_BEAT: f64 = 0.5;
/// Tiles painted at once. The rest of the processor is the show's.
const PAINTERS: usize = 3;
const KEPT_BYTES: usize = 48 * 1024 * 1024;

/// Painted tiles by the digest of what is in them, the least recently used
/// dropped past [`KEPT_BYTES`].
#[derive(Default)]
pub(super) struct Tiles(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    tiles: HashMap<u64, (u64, Arc<LightTile>)>,
    bytes: usize,
    clock: u64,
}

impl Tiles {
    /// A painter that panicked left the tiles whole: each is put in at once.
    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, key: u64) -> Option<Arc<LightTile>> {
        let mut kept = self.lock();
        kept.clock += 1;
        let now = kept.clock;
        let (used, tile) = kept.tiles.get_mut(&key)?;
        *used = now;
        Some(tile.clone())
    }

    fn keep(&self, key: u64, tile: Arc<LightTile>) {
        let mut kept = self.lock();
        kept.clock += 1;
        let now = kept.clock;
        kept.bytes += tile.pixels.len();
        if let Some((_, replaced)) = kept.tiles.insert(key, (now, tile)) {
            kept.bytes -= replaced.pixels.len();
        }
        while kept.bytes > KEPT_BYTES {
            let Some(oldest) = kept
                .tiles
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(key, _)| *key)
            else {
                return;
            };
            if let Some((_, tile)) = kept.tiles.remove(&oldest) {
                kept.bytes -= tile.pixels.len();
            }
        }
    }
}

/// The picture's columns: even in time, as the waveform above is, and on the
/// beats of a track that keeps its tempo.
#[derive(Clone, Copy, Debug)]
struct Columns {
    start: f64,
    seconds: f64,
    count: usize,
}

impl Columns {
    fn over(grid: Option<&BeatGrid>, scene: &Scene) -> Self {
        let beats = grid.map(|grid| grid.beats.as_slice()).unwrap_or_default();
        let (first, last) = match (beats.first(), beats.last()) {
            (Some(first), Some(last)) => (f64::from(*first), f64::from(*last)),
            _ => (0., 0.),
        };
        let beat = match beats.len() {
            0 | 1 => UNTIMED_BEAT,
            n => (last - first) / (n - 1) as f64,
        };
        let beat = if beat.is_finite() && beat > 0. {
            beat
        } else {
            UNTIMED_BEAT
        };
        let bar = grid
            .and_then(|grid| grid.downbeats.first())
            .map_or(first, |at| f64::from(*at));
        let end = scene
            .annotations
            .iter()
            .map(|clip| f64::from(clip.span.1))
            .filter(|end| end.is_finite())
            .fold(last + beat, f64::max);
        let seconds = (beat / COLUMNS_PER_BEAT).max(end / (MAX_TILES * TILE_COLUMNS) as f64);
        let start = bar - (bar / seconds).ceil() * seconds;
        Self {
            start,
            seconds,
            count: ((end - start) / seconds).ceil().max(1.) as usize,
        }
    }

    fn tiles(&self) -> usize {
        self.count.div_ceil(TILE_COLUMNS).min(MAX_TILES)
    }

    fn at(&self, column: usize) -> f64 {
        self.start + column as f64 * self.seconds
    }

    /// How many of `tile`'s columns are before both `until` and the end.
    fn lit(&self, tile: usize, until: f64) -> usize {
        let until = ((until - self.start) / self.seconds).round().max(0.) as usize;
        until
            .min(self.count)
            .saturating_sub(tile * TILE_COLUMNS)
            .min(TILE_COLUMNS)
    }
}

/// The venue's heads and projectors, by where each sits along the picture's
/// height.
struct Rows {
    order: HashMap<String, f64>,
    digest: u64,
}

impl Rows {
    fn of(cells: &[luma_patterns::Cell]) -> Self {
        let order = head_order(cells);
        let mut hasher = DefaultHasher::new();
        for cell in cells {
            (&cell.id, order[&cell.id].to_bits()).hash(&mut hasher);
        }
        Self {
            order,
            digest: hasher.finish(),
        }
    }
}

/// What one tile is painted from.
struct Part {
    scene: Scene,
    columns: Columns,
    tile: usize,
    /// Columns from here on are left empty.
    lit: usize,
}

impl Part {
    fn of(scene: &Scene, columns: Columns, tile: usize, until: f64) -> Self {
        let first = columns.at(tile * TILE_COLUMNS) as f32;
        let end = columns.at((tile + 1) * TILE_COLUMNS) as f32;
        let clips: Vec<CompiledAnnotation> = scene
            .annotations
            .iter()
            // An aim gives no light, and solving it is most of a frame's work.
            .filter(|clip| !clip.plan.outputs.aim && clip.span.0 < end && clip.span.1 > first)
            .cloned()
            .collect();
        Self {
            scene: Scene::new(clips),
            columns,
            tile,
            lit: columns.lit(tile, until),
        }
    }

    /// `None` when a clip does not say what it was compiled from.
    fn key(&self, rows: &Rows) -> Option<u64> {
        let mut hasher = DefaultHasher::new();
        rows.digest.hash(&mut hasher);
        self.columns
            .at(self.tile * TILE_COLUMNS)
            .to_bits()
            .hash(&mut hasher);
        self.columns.seconds.to_bits().hash(&mut hasher);
        self.lit.hash(&mut hasher);
        for clip in &self.scene.annotations {
            clip.plan.source?.hash(&mut hasher);
            (clip.span.0.to_bits(), clip.span.1.to_bits()).hash(&mut hasher);
            clip.z_index.hash(&mut hasher);
            format!("{:?}", clip.blend_mode).hash(&mut hasher);
        }
        Some(hasher.finish())
    }

    fn paint(&self, rows: &Rows) -> Result<LightTile, String> {
        let first = self.tile * TILE_COLUMNS;
        let times: Vec<f32> = (first..first + TILE_COLUMNS)
            .map(|column| (self.columns.at(column) + SAMPLE_AT * self.columns.seconds) as f32)
            .collect();
        let mut frames =
            self.scene
                .try_render(&times[..self.lit], Scope::Composite, &mut Arena::default())?;
        for frame in &mut frames {
            light_projectors(frame);
        }
        frames.resize_with(TILE_COLUMNS, UniverseState::default);
        let picture = render_preview(String::new(), &frames, Some(&rows.order));
        let mut pixels = picture.pixels;
        for row in pixels.chunks_exact_mut(picture.width as usize * 4) {
            row[self.lit * 4..].fill(0);
        }
        Ok(LightTile {
            width: picture.width,
            height: picture.height,
            pixels,
        })
    }
}

/// Show each laser projector as a light: its brightest point.
fn light_projectors(frame: &mut UniverseState) {
    for layer in std::mem::take(&mut frame.lasers) {
        let peak = |rgb: [f64; 3]| rgb.into_iter().fold(0., f64::max);
        let Some(point) = layer
            .points
            .iter()
            .max_by(|a, b| peak(a.rgb).total_cmp(&peak(b.rgb)))
        else {
            continue;
        };
        let light = PrimitiveState {
            dimmer: layer.intensity as f32,
            color: luma_patterns::color_space::from_srgb(point.rgb).map(|v| v as f32),
            strobe: 0.,
            position: [0.; 2],
            speed: 1.,
            aim: None,
        };
        let shown =
            |light: &PrimitiveState| light.dimmer * light.color.into_iter().fold(0., f32::max);
        // A projector's one cell, as `ProjectorMode::One` names it.
        let id = format!("{}:0", layer.projector);
        if frame
            .primitives
            .get(&id)
            .is_none_or(|other| shown(other) < shown(&light))
        {
            frame.primitives.insert(id, light);
        }
    }
}

/// The deck a picture is of, for as long as its track stays loaded.
#[derive(Clone, Copy)]
pub(super) struct Easel {
    pub run: u64,
    pub deck: u8,
    pub load: u64,
}

/// Paint `scene` for `easel`'s deck up to `until` track seconds, from the
/// playhead on and then what has played, showing each tile as it is done.
pub(super) async fn paint(
    shared: Arc<Shared>,
    easel: Easel,
    venue_id: String,
    scene: Scene,
    grid: Option<BeatGrid>,
    until: f64,
) {
    let rows = match venue_rows(&shared, &venue_id).await {
        Ok(rows) if rows.order.is_empty() => return,
        Ok(rows) => Arc::new(rows),
        Err(message) => {
            log::warn!("[light picture] lights of {venue_id}: {message}");
            return;
        }
    };
    let columns = Columns::over(grid.as_ref(), &scene);
    let mut picture = LightPicture {
        start: columns.start,
        seconds_per_tile: columns.seconds * TILE_COLUMNS as f64,
        tiles: vec![None; columns.tiles()],
    };
    let mut missing = Vec::new();
    for tile in 0..picture.tiles.len() {
        let part = Part::of(&scene, columns, tile, until);
        if part.lit == 0 {
            continue;
        }
        let key = part.key(&rows);
        match key.and_then(|key| shared.tiles.get(key)) {
            Some(painted) => picture.tiles[tile] = Some(painted),
            None => missing.push((part, key)),
        }
    }
    let Some(playhead) = shared.show_picture(easel, |shown| {
        // What a tile showed stands until it is painted again.
        if let Some(shown) = shown.filter(|shown| shown.lines_up(&picture)) {
            for (part, _) in &missing {
                picture.tiles[part.tile] = shown.tiles[part.tile].clone();
            }
        }
        picture.clone()
    }) else {
        return;
    };
    missing.sort_by_key(|(part, _)| {
        let played = columns.at((part.tile + 1) * TILE_COLUMNS) <= playhead;
        (played, part.tile)
    });
    let mut painting = futures_util::stream::iter(missing)
        .map(|(part, key)| {
            let (shared, rows) = (shared.clone(), rows.clone());
            tokio::task::spawn_blocking(move || {
                let tile = Arc::new(part.paint(&rows)?);
                if let Some(key) = key {
                    shared.tiles.keep(key, tile.clone());
                }
                Ok::<_, String>((part.tile, tile))
            })
        })
        .buffered(PAINTERS);
    while let Some(painted) = painting.next().await {
        match painted.map_err(|error| error.to_string()).and_then(|t| t) {
            Ok((at, tile)) => {
                picture.tiles[at] = Some(tile);
                if shared.show_picture(easel, |_| picture.clone()).is_none() {
                    return;
                }
            }
            Err(message) => log::warn!("[light picture] {message}"),
        }
    }
}

async fn venue_rows(shared: &Shared, venue_id: &str) -> Result<Rows, String> {
    let mut access = VenueAccess::<Read>::read(&shared.pool, VenueResource::Venue(venue_id))
        .await
        .map_err(|error| error.to_string())?;
    let cells = crate::services::composable_patterns::resolve_cells(
        &mut access,
        &shared.resources_root,
        &[luma_patterns::Selection::all()],
        crate::eval::context::ProjectorMode::One,
    )
    .await?;
    Ok(Rows::of(&cells))
}

impl Shared {
    /// Put `paint`'s picture, made from the one shown, on `easel`'s deck.
    /// Returns the deck's playhead, or `None` once it has another track.
    fn show_picture(
        &self,
        easel: Easel,
        paint: impl FnOnce(Option<&LightPicture>) -> LightPicture,
    ) -> Option<f64> {
        let mut state = self.lock();
        let deck = Self::media_deck(&mut state, easel.run, easel.deck, easel.load)?;
        deck.picture = Some(Arc::new(paint(deck.picture.as_deref())));
        let now = std::time::Instant::now();
        Some(
            deck.follower
                .clock()
                .map_or(0., |clock| clock.position_at(now)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(beat: f32, from: f32, beats: usize) -> BeatGrid {
        let beats: Vec<f32> = (0..beats).map(|i| from + i as f32 * beat).collect();
        BeatGrid {
            downbeats: beats.iter().copied().skip(1).step_by(4).collect(),
            beats,
            bpm: 60. / beat,
            downbeat_offset: 0.,
            beats_per_bar: 4,
        }
    }

    #[test]
    fn a_column_starts_on_every_beat_and_the_first_is_at_or_before_zero() {
        let grid = grid(0.4286, 0.31, 700);
        let columns = Columns::over(Some(&grid), &Scene::default());
        assert!(columns.start <= 0. && columns.start > -columns.seconds);
        for beat in &grid.beats {
            let column = (f64::from(*beat) - columns.start) / columns.seconds;
            assert!((column - column.round()).abs() < 0.05, "{beat}: {column}");
        }
        let end = columns.at(columns.tiles() * TILE_COLUMNS);
        assert!(end >= f64::from(*grid.beats.last().unwrap()));
    }

    #[test]
    fn a_very_long_track_keeps_to_the_most_tiles_and_still_reaches_its_end() {
        let grid = grid(0.35, 0., 40_000);
        let columns = Columns::over(Some(&grid), &Scene::default());
        assert_eq!(columns.tiles(), MAX_TILES);
        let end = columns.at(columns.tiles() * TILE_COLUMNS);
        assert!(end >= f64::from(*grid.beats.last().unwrap()), "{end}");
    }

    #[test]
    fn columns_past_what_is_made_or_past_the_end_are_not_lit() {
        let grid = grid(0.5, 0., 200);
        let columns = Columns::over(Some(&grid), &Scene::default());
        let lit =
            |until: f64| -> usize { (0..columns.tiles()).map(|n| columns.lit(n, until)).sum() };
        assert_eq!(lit(0.), lit(-3.));
        assert_eq!(lit(f64::INFINITY), columns.count);
        // Twenty beats, whole tiles and the start of one.
        let made = lit(10.) - lit(0.);
        assert_eq!(made, 20 * COLUMNS_PER_BEAT as usize);
    }

    #[test]
    fn the_tiles_kept_stay_within_their_bytes_and_the_ones_in_use_stay() {
        let tiles = Tiles::default();
        let bytes = KEPT_BYTES / 8;
        let tile = || {
            Arc::new(LightTile {
                width: 1,
                height: 1,
                pixels: vec![0; bytes],
            })
        };
        for key in 0..40 {
            tiles.keep(key, tile());
            assert!(tiles.get(0).is_some(), "used all along");
            assert!(tiles.lock().bytes <= KEPT_BYTES);
        }
        assert!(tiles.get(1).is_none());
        assert!(tiles.get(39).is_some());
    }
}
