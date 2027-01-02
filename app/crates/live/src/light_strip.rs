//! The strip under a deck's waveform: the deck's whole show as one picture,
//! every light in the venue down it, on the waveform's scale and playhead.
//! The backend paints the picture in tiles. Here they are laid out once for a
//! zoom and slid with the deck, so playing moves finished images only.

use std::cell::Cell;
use std::sync::Arc;

use luma_lib::models::perform::{DeckMatch, LightPicture, LightStatus, LightTile, PerformDeck};
use rune::{El, ImageFilter, Live, Pixels, canvas_with_live, el};

use crate::deck_strip::{DeckLook, PLAYHEAD, paint_head, paint_played, well};

/// Each narrower image of a tile halves its columns; the last is a 32nd.
const LEVELS: usize = 6;

pub fn key(deck: u8) -> String {
    format!("live/light-{deck}")
}

/// Whether `deck` has, or is to have, light to show.
pub fn lit(deck: &PerformDeck) -> bool {
    let scored = matches!(
        deck.track,
        DeckMatch::Matched {
            has_score: true,
            ..
        }
    );
    scored
        || deck.picture.is_some()
        || !matches!(
            deck.light,
            LightStatus::Unavailable | LightStatus::Failed { .. }
        )
}

/// One deck's strip, kept across frames.
pub struct LightStrip {
    tiles: Vec<Option<Tile>>,
    slide: Live<[f32; 2]>,
    /// Points across, and device pixels per point, as last laid out.
    width: Cell<f32>,
    scale: Cell<f32>,
}

/// A tile's images, each made the first time a zoom shows it.
struct Tile {
    of: Arc<LightTile>,
    levels: [Option<Pixels>; LEVELS],
}

impl Default for LightStrip {
    fn default() -> Self {
        Self {
            tiles: Vec::new(),
            slide: Live::new([0., 0.]),
            width: Cell::new(0.),
            scale: Cell::new(1.),
        }
    }
}

impl LightStrip {
    /// Scroll to `now`, in track seconds.
    pub fn slide(&self, now: f64, span: f64) {
        let x = scroll(now, span, self.width.get(), self.scale.get());
        self.slide.set([x, 0.]);
    }

    /// `width` is the strip's own, once it has been laid out.
    pub fn element(
        &mut self,
        key: String,
        deck: &PerformDeck,
        look: &DeckLook,
        height: f32,
        width: Option<f32>,
        scale: f32,
    ) -> El {
        let id = deck.id;
        let (clock, rev) = (look.clock.clone(), &look.rev);
        let mut strip = el().w_full().h_full();
        if let (Some(picture), Some(width)) = (&deck.picture, width.filter(|width| *width > 0.)) {
            self.width.set(width);
            self.scale.set(scale);
            self.slide(clock.borrow().deck_now(id), look.span);
            strip = strip.child(
                self.images(picture, f64::from(width) / look.span, scale, height)
                    .live_offset(&self.slide),
            );
        }
        let marks = canvas_with_live(rev, move |[w, h], _, shape| {
            let playhead = w * PLAYHEAD as f32;
            paint_head(paint_played(shape, h, playhead), h, playhead)
        })
        .absolute(0., 0.)
        .w_full()
        .h_full();
        well(strip.child(marks)).key(key).h(height)
    }

    /// The tiles of `picture`, placed by their track time from zero.
    fn images(
        &mut self,
        picture: &LightPicture,
        points_per_second: f64,
        scale: f32,
        height: f32,
    ) -> El {
        self.tiles.resize_with(picture.tiles.len(), || None);
        let edge = |tile: usize| {
            let at = picture.start + tile as f64 * picture.seconds_per_tile;
            // On a whole pixel, so two tiles meet with no seam.
            let scale = f64::from(scale);
            ((at * points_per_second * scale).round() / scale) as f32
        };
        let mut images = el().absolute(0., 0.).w_full().h_full();
        for (at, (kept, tile)) in self.tiles.iter_mut().zip(&picture.tiles).enumerate() {
            let Some(tile) = tile else {
                *kept = None;
                continue;
            };
            if kept
                .as_ref()
                .is_some_and(|kept| !Arc::ptr_eq(&kept.of, tile))
            {
                *kept = None;
            }
            let kept = kept.get_or_insert_with(|| Tile {
                of: tile.clone(),
                levels: Default::default(),
            });
            let (left, right) = (edge(at), edge(at + 1));
            let level = level((right - left) * scale / tile.width as f32);
            let image = kept.level(level);
            images = images.child(
                el().absolute(left, 0.)
                    .size(right - left, height)
                    .pixels(image)
                    .image_filter(ImageFilter::Nearest),
            );
        }
        images
    }
}

impl Tile {
    fn level(&mut self, level: usize) -> &Pixels {
        let of = &self.of;
        self.levels[level].get_or_insert_with(|| {
            let (width, pixels) = narrowed(of, level);
            Pixels::from_rgba(width, of.height, pixels)
        })
    }
}

/// How far right of its place at zero the picture is, in points, with `now`
/// at the playhead. Whole pixels, and the same ones the waveform scrolls by.
fn scroll(now: f64, span: f64, width: f32, scale: f32) -> f32 {
    if width <= 0. {
        return 0.;
    }
    let pixels_per_second = f64::from(width * scale) / span;
    (-((now - span * PLAYHEAD) * pixels_per_second).floor() / f64::from(scale)) as f32
}

/// The narrowest image that still has a column for every pixel, where a
/// column of the whole one is `column` pixels: narrower than a pixel, columns
/// would be skipped, and which ones would change as they scroll.
fn level(column: f32) -> usize {
    if column >= 1. {
        return 0;
    }
    ((1. / column).log2().ceil() as usize).min(LEVELS - 1)
}

/// `tile` with every 2^`level` columns averaged into one.
fn narrowed(tile: &LightTile, level: usize) -> (u32, Vec<u8>) {
    if level == 0 {
        return (tile.width, tile.pixels.clone());
    }
    let group = 4 << level;
    let pixels = tile
        .pixels
        .chunks_exact(tile.width as usize * 4)
        .flat_map(|row| row.chunks(group))
        .flat_map(|columns| {
            let count = (columns.len() / 4) as u32;
            std::array::from_fn::<u8, 4, _>(|channel| {
                let sum: u32 = columns[channel..]
                    .iter()
                    .step_by(4)
                    .map(|v| u32::from(*v))
                    .sum();
                (sum / count) as u8
            })
        })
        .collect();
    (tile.width.div_ceil(1 << level), pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zoom_never_shows_columns_narrower_than_a_pixel() {
        for column in [3., 1., 0.9, 0.5, 0.3, 0.1] {
            let level = level(column);
            assert!(column * (1 << level) as f32 >= 1., "{column} at {level}");
            assert!(
                level == 0 || column * ((1 << level) as f32) < 2.,
                "{column} is blurred more than it needs"
            );
        }
    }

    #[test]
    fn a_narrower_tile_keeps_its_rows_and_its_light() {
        let (width, height) = (8, 2);
        // The top row lit in its first half, the bottom row dark.
        let pixels = (0..width * height)
            .flat_map(|i| [if i < width / 2 { 200 } else { 0 }, 0, 0, 255])
            .collect();
        let tile = LightTile {
            width,
            height,
            pixels,
        };
        let (narrow, pixels) = narrowed(&tile, 2);
        assert_eq!(narrow, 2);
        let red: Vec<u8> = pixels.iter().step_by(4).copied().collect();
        assert_eq!(red, [200, 0, 0, 0]);
    }

    #[test]
    fn the_picture_scrolls_by_whole_pixels_and_by_as_much_as_the_deck() {
        let (span, width, scale) = (12., 480., 2.);
        let at = |now: f64| scroll(now, span, width, scale);
        for step in 0..500 {
            let x = at(100. + f64::from(step) * 0.0083) * scale;
            assert_eq!(x, x.round());
        }
        let moved = at(100.) - at(106.);
        assert!((moved - 240.).abs() <= 1. / scale, "{moved}");
        // The playhead stands on the moment it plays.
        let drawn = 30. * f64::from(width) / span + f64::from(at(30.));
        assert!((drawn - f64::from(width) * PLAYHEAD).abs() <= 1. / f64::from(scale));
    }
}
