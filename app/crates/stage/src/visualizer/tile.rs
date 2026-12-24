//! Pictures to choose from: a small stage on each ground and under each sky.
//!
//! Rendered by `luma-render`'s `look_pictures` example, small enough to embed.
//! A new floor or sky needs its picture: run that again.

use std::cell::OnceCell;

use luma_scene::environment::{CloudCover, Floor};
use luma_ui::node::{AgentNode as _, NodeFlags, Role};
use luma_ui::{fonts, glass, ladder, radius};
use rune::{Cursor, El, Pixels, SurfaceFit, col, el, row, text};

const WIDTH: f32 = 114.;
const HEIGHT: f32 = 52.;
const GAP: f32 = 8.;

/// A picture, decoded the first time it is shown.
pub(super) struct Picture {
    jpeg: &'static [u8],
    decoded: OnceCell<Option<Pixels>>,
}

impl Picture {
    const fn new(jpeg: &'static [u8]) -> Self {
        Self {
            jpeg,
            decoded: OnceCell::new(),
        }
    }

    fn pixels(&self) -> Option<Pixels> {
        self.decoded
            .get_or_init(|| {
                let image = image::load_from_memory(self.jpeg).ok()?.into_rgba8();
                let (width, height) = image.dimensions();
                Some(Pixels::from_rgba(width, height, image.into_raw()))
            })
            .clone()
    }
}

macro_rules! pictures {
    ($($name:ident = $file:literal),* $(,)?) => {
        thread_local! {
            $(static $name: Picture =
                const { Picture::new(include_bytes!(concat!("../../assets/looks/", $file, ".jpg"))) };)*
        }
    };
}

pictures! {
    INDOOR = "indoor",
    OUTDOOR = "outdoor",
    CLEAR = "sky_clear",
    FAIR_WEATHER = "sky_fair_weather",
    WISPY = "sky_wispy",
    SCATTERED = "sky_scattered",
    OVERCAST = "sky_overcast",
    STORM = "sky_storm",
    GRASS = "floor_grass",
    DIRT = "floor_dirt",
    FINE_SAND = "floor_fine_sand",
    BEACH = "floor_beach",
    GRAVELLY_SAND = "floor_gravelly_sand",
    ASPHALT = "floor_asphalt",
    CONCRETE = "floor_concrete",
    CONCRETE_OUTDOOR = "floor_concrete_outdoor",
    GRAVEL = "floor_gravel",
    STAGE_DECK = "floor_stage_deck",
    HALL_FLOOR = "floor_hall_floor",
    BLACK_STAGE = "floor_black_stage",
    CARPET = "floor_carpet",
}

pub(super) fn place(indoor: bool) -> Option<Pixels> {
    if indoor { &INDOOR } else { &OUTDOOR }.with(Picture::pixels)
}

pub(super) fn sky(clouds: CloudCover) -> Option<Pixels> {
    match clouds {
        CloudCover::Clear => &CLEAR,
        CloudCover::FairWeather => &FAIR_WEATHER,
        CloudCover::Wispy => &WISPY,
        CloudCover::Scattered => &SCATTERED,
        CloudCover::Overcast => &OVERCAST,
        CloudCover::Storm => &STORM,
    }
    .with(Picture::pixels)
}

/// Concrete alone is both a room's floor and open ground.
pub(super) fn floor(floor: Floor, indoor: bool) -> Option<Pixels> {
    match floor {
        Floor::Grass => &GRASS,
        Floor::Dirt => &DIRT,
        Floor::FineSand => &FINE_SAND,
        Floor::Beach => &BEACH,
        Floor::GravellySand => &GRAVELLY_SAND,
        Floor::Asphalt => &ASPHALT,
        Floor::Concrete if indoor => &CONCRETE,
        Floor::Concrete => &CONCRETE_OUTDOOR,
        Floor::Gravel => &GRAVEL,
        Floor::StageDeck => &STAGE_DECK,
        Floor::HallFloor => &HALL_FLOOR,
        Floor::BlackStage => &BLACK_STAGE,
        Floor::Carpet => &CARPET,
    }
    .with(Picture::pixels)
}

/// The caller gives it its press.
pub(super) fn tile(label: &'static str, picture: Option<Pixels>, chosen: bool, key: String) -> El {
    let mut plate = el()
        .w(WIDTH)
        .h(HEIGHT)
        .radius(radius::ROW)
        .fill(ladder::control());
    if let Some(pixels) = picture {
        plate = plate.pixels_fit(&pixels, SurfaceFit::Fill);
    }
    plate = if chosen {
        plate.outline(1.5, 2., ladder::foreground())
    } else {
        plate.border(1., glass::hairline(0.08))
    };
    let words = text(label).font(fonts::sans(11., fonts::REGULAR)).nowrap();
    col()
        .key(key)
        .w(WIDTH)
        .gap(5.)
        .cursor(Cursor::Pointer)
        .hover_group()
        .child(plate)
        .child(if chosen {
            words.color(ladder::foreground())
        } else {
            words
                .color(ladder::foreground_alpha(glass::TEXT_SECONDARY))
                .group_color(ladder::foreground())
        })
        .agent_node_with(Role::Toggle, label, NodeFlags::focused(chosen))
}

/// Two to a line.
pub(super) fn grid(tiles: impl IntoIterator<Item = El>) -> El {
    let mut tiles = tiles.into_iter();
    let mut lines = col().gap(GAP + 2.);
    while let Some(first) = tiles.next() {
        lines = lines.child(row().gap(GAP).child(first).children(tiles.next()));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_choice_has_a_picture() {
        for indoor in [true, false] {
            assert!(place(indoor).is_some());
            for &kind in Floor::options(indoor) {
                assert!(floor(kind, indoor).is_some(), "{kind:?}");
            }
        }
        for clouds in CloudCover::ALL {
            assert!(sky(clouds).is_some(), "{clouds:?}");
        }
    }
}
