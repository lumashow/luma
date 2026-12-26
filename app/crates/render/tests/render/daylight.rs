//! What daylight does to a building: it comes in by the openings and nowhere
//! else.
//!
//! `LUMA_RENDER_CAPTURE_DIR` saves every frame these tests look at.
use std::collections::BTreeMap;

use glam::{Mat4, Vec3};
use luma_render::{
    Frame, Renderer, build_frame,
    frame::{Draw, MaterialTextures},
    scene_desc::{CameraPose, Exposure, Metering, Quality, RenderSettings, Scene},
};
use luma_scene::environment::{VenueEnvironment, VenueHaze};
use luma_scene::mesh::Material;

use crate::common::{capture, cube, library, mean_rgb};

const SIZE: (u32, u32) = (480, 300);
const HALF: Vec3 = Vec3::new(6.0, 10.0, 4.0);
const THICK: f32 = 0.25;

const PLASTER: Material = Material {
    base_color: Vec3::new(0.62, 0.58, 0.52),
    metallic: 0.0,
    roughness: 0.9,
    emissive: Vec3::ZERO,
    normal_scale: 1.0,
    occlusion_strength: 1.0,
    led: None,
    beam: None,
};

/// A box from `lo` to `hi`.
type Slab = (Vec3, Vec3);

/// A closed building of slabs on a floor of its own, with the wall at -X
/// left out.
fn three_walls_and_a_roof() -> Vec<Slab> {
    let (x, y, z) = (HALF.x, HALF.y, 2.0 * HALF.z);
    let t = THICK;
    vec![
        (Vec3::new(x, -y - t, 0.0), Vec3::new(x + t, y + t, z)),
        (Vec3::new(-x, -y - t, 0.0), Vec3::new(x, -y, z)),
        (Vec3::new(-x, y, 0.0), Vec3::new(x, y + t, z)),
        (Vec3::new(-x - t, -y - t, z), Vec3::new(x + t, y + t, z + t)),
        (Vec3::new(-x, -y, 0.0), Vec3::new(x, y, 0.05)),
    ]
}

/// The wall at -X, whole or with a doorway in it.
fn last_wall(door: bool) -> Vec<Slab> {
    let (x, y, z) = (HALF.x, HALF.y, 2.0 * HALF.z);
    let slab = |from: Vec3, to: Vec3| (from.with_x(-x - THICK), to.with_x(-x));
    if !door {
        return vec![slab(
            Vec3::new(0.0, -y - THICK, 0.0),
            Vec3::new(0.0, y + THICK, z),
        )];
    }
    let (near, far, top) = (-1.5, 0.5, 2.4);
    vec![
        slab(Vec3::new(0.0, -y - THICK, 0.0), Vec3::new(0.0, near, z)),
        slab(Vec3::new(0.0, far, 0.0), Vec3::new(0.0, y + THICK, z)),
        slab(Vec3::new(0.0, near, top), Vec3::new(0.0, far, z)),
    ]
}

/// The building under a sky with the sun low over -X, seen from inside at an
/// exposure held for a dark room.
fn inside(slabs: &[Slab], haze: f32, quality: Quality) -> Frame {
    let environment = VenueEnvironment::outdoor(25.0).with_sun_azimuth(180.0);
    let haze = VenueHaze {
        enabled: haze > 0.0,
        density: haze,
        ..VenueHaze::default()
    };
    let mut render = RenderSettings::room(environment, haze, 65.0, 1.0);
    render.quality = quality;
    render.show_grid = false;
    render.show_gizmos = false;
    render.look.exposure = Exposure {
        metering: Metering::Manual,
        compensation: 0.0,
        ev100: 4.0,
    };
    let three = |p: Vec3| [p.x, p.z, -p.y];
    let scene = Scene {
        id: "daylight".into(),
        times: vec![0.0],
        camera: CameraPose {
            position: three(Vec3::new(3.5, 8.0, 1.7)),
            target: three(Vec3::new(-3.0, -4.0, 2.5)),
        },
        editing: false,
        aim_arrows: false,
        render,
        selected_fixture_ids: Vec::new(),
        editor: Default::default(),
        fixtures: Vec::new(),
        pieces: Vec::new(),
        state: BTreeMap::new(),
    };
    let mut frame = build_frame(&scene, &BTreeMap::new(), 0.0, &mut library()).unwrap();
    let mesh = frame.meshes.len();
    frame.meshes.push(cube("::daylight-slab"));
    let at = frame.draws.len() - frame.transparent.len();
    for &(lo, hi) in slabs {
        frame.draws.insert(
            at,
            Draw {
                mesh,
                model: Mat4::from_translation((lo + hi) * 0.5) * Mat4::from_scale(hi - lo),
                material: PLASTER,
                textures: MaterialTextures::default(),
                editor_object: None,
            },
        );
    }
    frame
}

fn picture(name: &str, frame: &Frame) -> Vec<u8> {
    let pixels = Renderer::new()
        .unwrap()
        .render(frame, SIZE.0, SIZE.1, 1)
        .unwrap();
    capture(name, &pixels, SIZE.0, SIZE.1);
    pixels
}

#[test]
fn a_closed_building_is_dark_at_midday_and_a_doorway_lights_it() {
    for quality in Quality::ALL {
        for haze in [0.0, 0.05] {
            let picture = |door: bool| {
                let slabs = [three_walls_and_a_roof(), last_wall(door)].concat();
                let name = format!("daylight-{}-{haze}-{door}", quality.as_str());
                mean_rgb(&picture(&name, &inside(&slabs, haze, quality)))
            };
            let (closed, open) = (picture(false), picture(true));
            assert!(
                closed < 0.05,
                "{quality:?}, haze {haze}: a closed building let daylight in: {closed}"
            );
            assert!(
                open > closed + 5.0,
                "{quality:?}, haze {haze}: a doorway lit nothing: {open}"
            );
        }
    }
}
