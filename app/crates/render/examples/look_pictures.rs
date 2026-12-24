//! Renders the pictures the Rig page's environment panel offers its places,
//! skies and floors with: a small stage in each place, and the skies and floors
//! with nothing in the way.
//!
//! ```text
//! cargo run --release --manifest-path app/Cargo.toml -p luma-render --example look_pictures [NAME…]
//! ```
//!
//! Writes `app/crates/stage/assets/looks/*.jpg`, all of them or the ones whose
//! names hold a NAME. Run it after adding a floor or a sky, or changing how
//! one looks; the panel reads them in `luma-stage`'s `visualizer/tile.rs`.

use std::collections::BTreeMap;
use std::f32::consts::FRAC_PI_2;
use std::path::Path;

use anyhow::Context as _;
use glam::Vec3;
use image::{codecs::jpeg::JpegEncoder, imageops, RgbaImage};
use luma_render::frame::FixtureCone;
use luma_render::scene_desc::{
    CameraPose, Exposure, Geometry, Metering, Piece, Quality, RenderSettings, Scene,
};
use luma_render::{assets::Library, build_frame, Renderer};
use luma_scene::coords::three_from_world;
use luma_scene::environment::{CloudCover, Floor, VenueEnvironment, VenueHaze};
use luma_scene::luminaire::Lens;
use luma_scene::truss::Procedural;

const SIZE: (u32, u32) = (288, 132);
/// Drawn this much larger and scaled down, so a truss's tubes stay clean.
const OVERDRAW: u32 = 4;
const JPEG_QUALITY: u8 = 88;

/// Where the camera stands and looks, world metres, the crowd at +Y.
struct Eye {
    from: Vec3,
    to: Vec3,
    fov: f32,
}

/// Low, with the sky over the stage.
const AT_THE_FIELD: Eye = Eye {
    from: Vec3::new(0.0, 25.0, 1.7),
    to: Vec3::new(0.0, 0.0, 6.0),
    fov: 33.0,
};
/// Mostly sky, over a strip of the ground it lights.
const AT_THE_SKY: Eye = Eye {
    from: Vec3::new(0.0, 25.0, 1.7),
    to: Vec3::new(0.0, 0.0, 7.0),
    fov: 36.0,
};
/// Down at a few metres of floor, to see what it is made of.
const AT_THE_GROUND: Eye = Eye {
    from: Vec3::new(0.0, 2.4, 1.7),
    to: Vec3::new(0.0, 0.0, 0.0),
    fov: 32.0,
};
/// Raised, with the beams falling toward it.
const AT_THE_SHOW: Eye = Eye {
    from: Vec3::new(0.0, 19.0, 3.4),
    to: Vec3::new(0.0, 0.0, 2.6),
    fov: 28.0,
};

struct Picture {
    name: String,
    environment: VenueEnvironment,
    eye: Eye,
    /// The haze a lit stage's beams are seen in; `None` for no stage.
    show: Option<f32>,
    exposure: Exposure,
}

/// This many stops over what the camera meters.
fn metered(stops: f32) -> Exposure {
    Exposure {
        metering: Metering::Eye,
        compensation: stops,
        ev100: 0.0,
    }
}

/// One exposure for every floor in the same light: metered, asphalt would come
/// out as pale as concrete.
fn held(ev100: f32) -> Exposure {
    Exposure {
        metering: Metering::Manual,
        compensation: 0.0,
        ev100,
    }
}

/// A file's name for a sky or a floor, `FairWeather` as `fair_weather`.
fn file_name(kind: &str, label: &str) -> String {
    format!("{kind}_{}", label.to_lowercase().replace(' ', "_"))
}

fn pictures() -> Vec<Picture> {
    let day = VenueEnvironment::outdoor(38.0).with_sun_azimuth(55.0);
    let dusk = VenueEnvironment::outdoor(3.0).with_sun_azimuth(255.0);
    let room = VenueEnvironment::indoor(1.0);
    let mut all = vec![
        Picture {
            name: "indoor".into(),
            environment: VenueEnvironment::indoor(0.12).with_floor(Floor::Concrete),
            eye: AT_THE_SHOW,
            show: Some(0.2),
            exposure: metered(0.0),
        },
        Picture {
            name: "outdoor".into(),
            environment: dusk.with_floor(Floor::Grass),
            eye: AT_THE_FIELD,
            show: Some(0.012),
            exposure: metered(0.6),
        },
    ];
    all.extend(CloudCover::ALL.map(|clouds| Picture {
        name: file_name("sky", clouds.label()),
        environment: day.with_floor(Floor::Grass).with_clouds(clouds),
        eye: AT_THE_SKY,
        show: None,
        // The meter would make a storm as bright as any other sky.
        exposure: metered(match clouds {
            CloudCover::Storm => -0.9,
            CloudCover::Overcast | CloudCover::Scattered => 1.6,
            _ => 0.9,
        }),
    }));
    all.extend(Floor::INDOOR.map(|floor| Picture {
        name: format!("floor_{}", floor.set()),
        environment: room.with_floor(floor),
        eye: AT_THE_GROUND,
        show: None,
        exposure: held(6.4),
    }));
    all.extend(Floor::OUTDOOR.map(|floor| Picture {
        // Concrete is a floor of both, and looks different under a sky.
        name: if floor == Floor::Concrete {
            "floor_concrete_outdoor".into()
        } else {
            format!("floor_{}", floor.set())
        },
        environment: day.with_floor(floor),
        eye: AT_THE_GROUND,
        show: None,
        exposure: held(14.3),
    }));
    all
}

fn piece(id: String, geometry: Geometry, pos: [f32; 3], rot: [f32; 3]) -> Piece {
    Piece {
        id,
        geometry,
        kind: String::new(),
        pos,
        rot,
        scale: 1.0,
    }
}

/// Decks under a goal-post truss, with subs along the front. Pieces are placed
/// with upstage at +Y.
fn stage() -> Vec<Piece> {
    const WIDE: usize = 8;
    let mut pieces = Vec::new();
    for column in 0..WIDE {
        for row in 0..2 {
            pieces.push(piece(
                format!("deck-{column}-{row}"),
                Geometry::mesh("stage_lab/stage_praticavel_2x1x1.glb"),
                [
                    0.5 + column as f32 - WIDE as f32 / 2.0,
                    row as f32 * 2.0,
                    0.0,
                ],
                [0.0; 3],
            ));
        }
        pieces.push(piece(
            format!("sub-{column}"),
            Geometry::mesh("stage_lab/speaker_dual18sub.glb"),
            [(column as f32 - (WIDE as f32 - 1.0) / 2.0) * 1.1, -1.7, 0.0],
            [0.0; 3],
        ));
    }
    for (i, y) in [-0.6, 3.6].into_iter().enumerate() {
        pieces.push(piece(
            format!("span-{i}"),
            Geometry::Procedural(Procedural::Truss { span: 10.0 }),
            [0.0, y, 6.0],
            [0.0; 3],
        ));
        for (j, x) in [-5.15, 5.15].into_iter().enumerate() {
            pieces.push(piece(
                format!("tower-{i}-{j}"),
                Geometry::Procedural(Procedural::Truss { span: 6.0 }),
                [x, y, 3.0],
                [0.0, FRAC_PI_2, 0.0],
            ));
        }
    }
    pieces
}

/// Beams off the back truss, fanned over the crowd.
fn beams() -> impl Iterator<Item = FixtureCone> {
    [-4.0_f32, -2.0, 0.0, 2.0, 4.0].into_iter().map(|x| {
        let from = Vec3::new(x, -3.4, 5.7);
        FixtureCone {
            position: from,
            range: 40.0,
            direction: (Vec3::new(x * 2.3, 6.0, 0.0) - from).normalize(),
            cos_beam: 4.0_f32.to_radians().cos(),
            cos_field: 6.5_f32.to_radians().cos(),
            color: Vec3::new(0.2, 0.42, 1.0),
            intensity: 14.0,
            gobo: 0,
            gobo_rotation: 0.0,
            haze_gain: 1.0,
            lens: Lens::POINT,
        }
    })
}

fn render(
    renderer: &mut Renderer,
    library: &mut Library,
    picture: &Picture,
) -> anyhow::Result<RgbaImage> {
    let haze = VenueHaze {
        enabled: picture.show.is_some(),
        density: picture.show.unwrap_or_default(),
        ..VenueHaze::default()
    };
    let mut render = RenderSettings::room(picture.environment, haze, picture.eye.fov, 1.0);
    render.show_grid = false;
    render.show_gizmos = false;
    render.show_cables = false;
    render.look.exposure = picture.exposure;
    render.geometry_shadows = true;
    render.quality = Quality::High;
    if picture.show.is_some() && matches!(picture.environment, VenueEnvironment::Indoor { .. }) {
        render.room = Some([26.0, 44.0, 9.0]);
    }
    let scene = Scene {
        id: picture.name.clone(),
        times: vec![0.0],
        camera: CameraPose {
            position: three_from_world(picture.eye.from).into(),
            target: three_from_world(picture.eye.to).into(),
        },
        editing: false,
        aim_arrows: false,
        render,
        selected_fixture_ids: Vec::new(),
        editor: Default::default(),
        fixtures: Vec::new(),
        pieces: picture.show.map_or_else(Vec::new, |_| stage()),
        state: BTreeMap::new(),
    };
    let mut frame = build_frame(&scene, &BTreeMap::new(), 0.0, library)?;
    if picture.show.is_some() {
        frame.fixture_cones.extend(beams());
    }
    let (width, height) = (SIZE.0 * OVERDRAW, SIZE.1 * OVERDRAW);
    // The meter and the bounced light settle over a few frames.
    let mut pixels = Vec::new();
    for _ in 0..12 {
        pixels = renderer.render(&frame, width, height, 2)?;
    }
    RgbaImage::from_raw(width, height, pixels).context("the renderer gave a short picture")
}

fn main() -> anyhow::Result<()> {
    let wanted: Vec<String> = std::env::args().skip(1).collect();
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../stage/assets/looks");
    let mut library = Library::new(luma_scene::meshes_root());
    for picture in pictures() {
        if !wanted.is_empty() && !wanted.iter().any(|name| picture.name.contains(name)) {
            continue;
        }
        // Its own renderer, so no picture is metered through the last one.
        let large = render(&mut Renderer::new()?, &mut library, &picture)?;
        let small = imageops::resize(&large, SIZE.0, SIZE.1, imageops::FilterType::Lanczos3);
        let small = image::DynamicImage::ImageRgba8(small).into_rgb8();
        let path = out.join(format!("{}.jpg", picture.name));
        let file = std::fs::File::create(&path)?;
        JpegEncoder::new_with_quality(file, JPEG_QUALITY).encode_image(&small)?;
        println!("{}", path.display());
    }
    Ok(())
}
