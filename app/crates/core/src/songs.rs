//! The library's songs: the one place a song's name, artist and cover live.
//! An area holds a track id and reads the song here as it draws, so a tab,
//! the song list and the editor show the same song the moment it is known.
//!
//! The library reads them, as a venue opens and after anything that adds a
//! song, and is their only writer.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use luma_lib::models::tracks::TrackBrowserRow;
use luma_ui_base::{glass, image::scaled_bilinear, radius};
use rune::{AppHandle, El, Image, ImageCache, Pixels, SurfaceFit, el};

use crate::Luma;

pub struct Songs {
    rows: Rc<[TrackBrowserRow]>,
    covers: Covers,
}

impl Songs {
    pub(crate) fn new(app: AppHandle<Luma>) -> Self {
        Self {
            rows: Rc::from(Vec::new()),
            covers: Covers::new(app),
        }
    }

    /// Every song in the library, each saying whether the open venue has it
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

    /// The library's alone: its song list holds places in these rows, and
    /// places itself again as it replaces them.
    pub fn replace(&mut self, rows: Rc<[TrackBrowserRow]>) {
        self.rows = rows;
    }

    /// A cover on its plate. The plate is always there and the image sits
    /// *inside* it, which is what makes the two states one rect: a song with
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

/// What a song is called: its title, or failing that its file's name.
pub fn name(song: &TrackBrowserRow) -> String {
    if let Some(title) = song.title.as_ref().filter(|title| !title.is_empty()) {
        return title.clone();
    }
    std::path::Path::new(&song.file_path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| song.file_path.clone())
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
