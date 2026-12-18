//! The library's tracks: the one place a track's name, artist and cover live.
//! An area holds a track id and reads the track here as it draws, so a tab,
//! the track list and the editor show the same track the moment it is known.
//!
//! The library reads them, as a venue opens and after anything that adds a
//! track, and is their only writer.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use luma_lib::models::tracks::TrackBrowserRow;
use luma_ui_base::{glass, image::scaled_bilinear, radius};
use rune::{AppHandle, El, Image, ImageCache, Pixels, SurfaceFit, el};

use crate::Luma;

/// A track's analysis in flight, as the last look at the background work found
/// it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InFlight {
    /// What it is doing, in plain words.
    pub doing: String,
    /// It has never been analysed far enough to be listened to.
    pub unheard: bool,
}

pub struct Tracks {
    rows: Rc<[TrackBrowserRow]>,
    in_flight: HashMap<String, InFlight>,
    covers: Covers,
}

impl Tracks {
    pub(crate) fn new(app: AppHandle<Luma>) -> Self {
        Self {
            rows: Rc::from(Vec::new()),
            in_flight: HashMap::new(),
            covers: Covers::new(app),
        }
    }

    /// Every track in the library, each saying whether the open venue has it
    /// (`is_in_venue`).
    pub fn rows(&self) -> &Rc<[TrackBrowserRow]> {
        &self.rows
    }

    pub fn get(&self, track: &str) -> Option<&TrackBrowserRow> {
        self.rows.iter().find(|row| row.id == track)
    }

    pub fn name(&self, track: &str) -> Option<String> {
        self.get(track).map(name)
    }

    /// Whether the track is in its first analysis, which its chat cannot listen
    /// without.
    pub fn unheard(&self, track: &str) -> bool {
        self.in_flight
            .get(track)
            .is_some_and(|flight| flight.unheard)
    }

    /// The tracks whose analysis moved since the last look: started, went on to
    /// another step, or ended. Each may have written something an open view
    /// shows.
    pub fn analysis_moved(&mut self, now: HashMap<String, InFlight>) -> Vec<String> {
        let moved = moved(&self.in_flight, &now);
        self.in_flight = now;
        moved
    }

    /// The library's alone: its track list holds places in these rows, and
    /// places itself again as it replaces them.
    pub fn replace(&mut self, rows: Rc<[TrackBrowserRow]>) {
        self.rows = rows;
    }

    /// A cover on its plate. The plate is always there and the image sits
    /// *inside* it, which is what makes the two states one rect: a track with
    /// no art, a path that no longer resolves, and a decode still in flight
    /// all show the same square, and none of them can reflow what holds it.
    pub fn cover(&self, path: Option<&str>, size: f32, rounded: bool) -> El {
        let radius = if rounded { radius::CHIP } else { 0.0 };
        let plate = el()
            .size(size, size)
            .radius(radius)
            .clip_rounded(radius)
            .fill(glass::wash(glass::WASH_SUBTLE));
        match path.filter(|path| !path.is_empty()) {
            Some(path) => plate.children(self.covers.cover(path, size)),
            None => plate,
        }
    }
}

fn moved(before: &HashMap<String, InFlight>, now: &HashMap<String, InFlight>) -> Vec<String> {
    let ended = before.keys().filter(|track| !now.contains_key(*track));
    let went_on = now
        .iter()
        .filter(|(track, flight)| before.get(*track) != Some(flight))
        .map(|(track, _)| track);
    ended.chain(went_on).cloned().collect()
}

/// What a track is called: its title, or failing that its file's name.
pub fn name(track: &TrackBrowserRow) -> String {
    if let Some(title) = track.title.as_ref().filter(|title| !title.is_empty()) {
        return title.clone();
    }
    std::path::Path::new(&track.file_path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| track.file_path.clone())
}

/// A dropped handle frees its pixels; 512 thumbnails of a
/// 36 pt square at 2x is under 11 MB.
const KEPT: usize = 512;
/// Decoded at twice the size they draw at, which is what a retina display
/// shows them at.
const SCALE: f32 = 2.0;

struct Covers {
    cache: ImageCache,
    kept: RefCell<Kept>,
}

#[derive(Default)]
struct Kept {
    covers: HashMap<(String, u32), Cover>,
    /// Oldest first, for eviction.
    order: VecDeque<(String, u32)>,
}

enum Cover {
    /// Decoding at the file's own size.
    Loading(Image),
    Ready(Pixels),
    Failed,
}

impl Covers {
    fn new(app: AppHandle<Luma>) -> Self {
        // The handle wakes the window when a decode lands, so the cover
        // replaces its plate without anyone polling.
        let app = Mutex::new(app);
        let waker: rune::Waker = Arc::new(move || {
            if let Ok(app) = app.lock() {
                app.wake();
            }
        });
        Self {
            cache: ImageCache::new(waker),
            kept: RefCell::default(),
        }
    }

    /// Asked for at layout, so only covers on screen are read.
    ///
    /// Resampled from the full-size decode with `scaled_bilinear`.
    fn cover(&self, path: &str, size: f32) -> Option<El> {
        let key = (path.to_string(), size.to_bits());
        let mut kept = self.kept.borrow_mut();
        if !kept.covers.contains_key(&key) {
            let image = self.cache.file(path, size, SCALE);
            kept.covers.insert(key.clone(), Cover::Loading(image));
            kept.order.push_back(key.clone());
            while kept.order.len() > KEPT {
                if let Some(old) = kept.order.pop_front() {
                    kept.covers.remove(&old);
                }
            }
        }
        let cover = kept.covers.get_mut(&key)?;
        if let Cover::Loading(image) = cover {
            if !image.is_ready() {
                return None;
            }
            let device = (size * SCALE).round() as u32;
            // `with_rgba` reads only raw frames; a cache decode is mip-backed
            // and needs `to_rgba`.
            *cover = image
                .pixels()
                .to_rgba()
                .map_or(Cover::Failed, |(width, height, rgba)| {
                    let scaled = scaled_bilinear(&rgba, width, height, device, device);
                    Cover::Ready(Pixels::from_rgba(device, device, scaled))
                });
        }
        match cover {
            Cover::Ready(pixels) => {
                Some(el().size(size, size).pixels_fit(pixels, SurfaceFit::Fill))
            }
            Cover::Loading(_) | Cover::Failed => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(tracks: &[(&str, &str)]) -> HashMap<String, InFlight> {
        tracks
            .iter()
            .map(|(track, doing)| {
                let flight = InFlight {
                    doing: (*doing).into(),
                    unheard: true,
                };
                ((*track).into(), flight)
            })
            .collect()
    }

    #[test]
    fn a_track_moves_when_its_analysis_starts_goes_on_or_ends() {
        let before = at(&[("still", "stems"), ("on", "beats"), ("ended", "stems")]);
        let now = at(&[("still", "stems"), ("on", "stems"), ("started", "beats")]);
        let mut tracks = moved(&before, &now);
        tracks.sort();
        assert_eq!(tracks, ["ended", "on", "started"]);
        assert!(moved(&now, &now).is_empty());
    }
}
