//! What daylight does to a building: it comes in by the openings and nowhere
//! else, and by glass in the glass's colour. So does a fixture's light.
//!
//! `LUMA_RENDER_CAPTURE_DIR` saves every frame these tests look at.
use std::collections::BTreeMap;

use glam::{Mat4, Vec3};
use luma_render::{
    build_frame,
    frame::{Draw, FixtureCone, MaterialTextures, Transparent},
    scene_desc::{CameraPose, Exposure, Metering, Quality, RenderSettings, Scene},
    Frame, Renderer,
};
use luma_scene::environment::{VenueEnvironment, VenueHaze};
use luma_scene::luminaire::Lens;
use luma_scene::mesh::{Glass, Material};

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
    glass: None,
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
    let sunny = VenueEnvironment::outdoor(25.0).with_sun_azimuth(180.0);
    room(sunny, slabs, haze, quality)
}

fn scene(environment: VenueEnvironment, haze: f32, quality: Quality) -> Scene {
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
    Scene {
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
    }
}

fn room(environment: VenueEnvironment, slabs: &[Slab], haze: f32, quality: Quality) -> Frame {
    let scene = scene(environment, haze, quality);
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

/// Hangs a pane of `glass` from `lo` to `hi` in `frame`.
fn glaze(frame: &mut Frame, (lo, hi): Slab, base_color: Vec3, glass: Glass) {
    let mesh = frame.meshes.len();
    frame.meshes.push(cube("::daylight-pane"));
    let at = frame.draws.len() - frame.transparent.len();
    frame.transparent.insert(0, Transparent::Glass);
    frame.draws.insert(
        at,
        Draw {
            mesh,
            model: Mat4::from_translation((lo + hi) * 0.5) * Mat4::from_scale(hi - lo),
            material: Material {
                base_color,
                roughness: 0.05,
                glass: Some(glass),
                ..PLASTER
            },
            textures: MaterialTextures::default(),
            editor_object: None,
        },
    );
}

const TINTED: Glass = Glass {
    share: 1.0,
    blended: false,
    closed: true,
};
const RED: Vec3 = Vec3::new(1.0, 0.05, 0.05);

/// How much redder than white the picture's lit pixels are, on average.
fn redness(pixels: &[u8]) -> f32 {
    let mut sum = [0.0f32; 3];
    for pixel in pixels.chunks_exact(4) {
        for c in 0..3 {
            sum[c] += f32::from(pixel[c]);
        }
    }
    sum[0] / (0.5 * (sum[1] + sum[2])).max(1.0)
}

/// The doorway glazed in red: what it lights is red, on every surface (the
/// bounce with it) and in the haze, and clear glass changes nothing much.
#[test]
fn a_red_window_lets_red_daylight_in() {
    let pane = (
        Vec3::new(-HALF.x - 0.15, -1.5, 0.0),
        Vec3::new(-HALF.x - 0.1, 0.5, 2.4),
    );
    for quality in [Quality::High, Quality::Low] {
        let slabs = [three_walls_and_a_roof(), last_wall(true)].concat();
        let shot = |name: &str, colour: Option<(Vec3, Glass)>| {
            let mut frame = inside(&slabs, 0.05, quality);
            // For the room the window lights: burnt out, red goes white.
            frame.look.exposure.ev100 = 7.0;
            if let Some((colour, glass)) = colour {
                glaze(&mut frame, pane, colour, glass);
            }
            picture(&format!("window-{}-{name}", quality.as_str()), &frame)
        };
        let open = shot("open", None);
        let clear = shot("clear", Some((Vec3::ONE, TINTED)));
        let red = shot("red", Some((RED, TINTED)));
        let blend = Glass {
            share: 0.5,
            blended: true,
            closed: true,
        };
        let blended = shot("blended", Some((RED, blend)));
        assert!(
            (mean_rgb(&clear) / mean_rgb(&open) - 1.0).abs() < 0.05,
            "{quality:?}: clear glass dims the room: {} against {}",
            mean_rgb(&clear),
            mean_rgb(&open)
        );
        for (name, pixels) in [("tinted", &red), ("blended", &blended)] {
            assert!(
                redness(pixels) > 1.5 * redness(&open),
                "{quality:?}: {name} glass lets in {} against {}",
                redness(pixels),
                redness(&open)
            );
        }
    }
}

/// A fixture behind a red pane: the wall it lights is red, and so is its beam
/// past the glass, where before the glass it is white.
#[test]
fn a_beam_through_red_glass_leaves_it_red() {
    for quality in [Quality::High, Quality::Low] {
        let slabs = [three_walls_and_a_roof(), last_wall(false)].concat();
        let shot = |haze: f32, glazed: bool| {
            let dark = VenueEnvironment::indoor(0.0);
            let mut frame = room(dark, &slabs, haze, quality);
            frame.fixture_cones.push(FixtureCone {
                position: Vec3::new(5.0, -2.0, 2.5),
                range: 40.0,
                direction: Vec3::NEG_X,
                cos_beam: 8.0_f32.to_radians().cos(),
                color: Vec3::ONE,
                intensity: 3.0,
                cos_field: 12.0_f32.to_radians().cos(),
                gobo: 0,
                gobo_rotation: 0.0,
                haze_gain: 1.0,
                lens: Lens::POINT,
            });
            if glazed {
                let pane = (Vec3::new(1.0, -4.0, 0.5), Vec3::new(1.05, 0.0, 4.5));
                glaze(&mut frame, pane, RED, TINTED);
            }
            let name = format!("beam-{}-{haze}-{glazed}", quality.as_str());
            picture(&name, &frame)
        };
        for haze in [0.0, 0.5] {
            let (white, red) = (shot(haze, false), shot(haze, true));
            // The wall it lands on is on the picture's right, and the beam
            // comes to it from the left.
            let past = |pixels: &[u8]| -> Vec<u8> {
                pixels
                    .chunks_exact(4)
                    .enumerate()
                    .filter(|(i, _)| *i as u32 % SIZE.0 > SIZE.0 * 6 / 10)
                    .flat_map(|(_, pixel)| pixel.to_vec())
                    .collect()
            };
            assert!(
                redness(&past(&red)) > 1.5 * redness(&past(&white)),
                "{quality:?}, haze {haze}: past the glass the light is {} against {}",
                redness(&past(&red)),
                redness(&past(&white))
            );
        }
    }
}

/// A room drawn as six panels opens to a camera outside it. The panel the
/// camera looks through still keeps the sun out.
#[test]
fn a_wall_the_camera_looks_through_still_keeps_the_sun_out() {
    for quality in Quality::ALL {
        let floor = |walled: bool| {
            // The sun is on the camera's side, so it could only reach the
            // floor by the panels the camera looks through.
            let sunny = VenueEnvironment::outdoor(50.0)
                .with_sun_azimuth(90.0)
                .with_house(walled.then_some(0.0));
            let mut scene = scene(sunny, 0.0, quality);
            scene.render.room = Some([12.0, 20.0, 6.0]);
            scene.render.look.exposure.ev100 = 12.0;
            let three = |p: Vec3| [p.x, p.z, -p.y];
            scene.camera = CameraPose {
                position: three(Vec3::new(0.0, 14.0, 22.0)),
                target: three(Vec3::ZERO),
            };
            let frame = build_frame(&scene, &BTreeMap::new(), 0.0, &mut library()).unwrap();
            let pixels = picture(
                &format!("looked-through-{}-{walled}", quality.as_str()),
                &frame,
            );
            // The middle of the picture, which is the middle of the floor.
            let row = |y: u32| ((y * SIZE.0 + SIZE.0 / 2 - 20) * 4) as usize;
            let middle: Vec<u8> = (SIZE.1 / 2 - 10..SIZE.1 / 2 + 10)
                .flat_map(|y| pixels[row(y)..row(y) + 160].to_vec())
                .collect();
            mean_rgb(&middle)
        };
        let (inside, open) = (floor(true), floor(false));
        assert!(
            open > 40.0,
            "{quality:?}: the open floor is in the sun: {open}"
        );
        assert!(
            inside < 0.05 * open,
            "{quality:?}: the sun came in: {inside} against {open} in the open"
        );
    }
}

/// House lights light a closed building at midday as they do under no sky, but
/// for the faint bounces the bake keeps only where daylight could need them.
#[test]
fn house_lights_are_the_same_with_a_sky_over_the_roof() {
    let slabs = [three_walls_and_a_roof(), last_wall(false)].concat();
    let house = VenueEnvironment::indoor(0.6);
    let lit = |name: &str, environment: VenueEnvironment| {
        // The same floor, or its bounce differs.
        let environment = environment.with_floor(house.floor());
        let frame = room(environment, &slabs, 0.0, Quality::High);
        mean_rgb(&picture(&format!("house-{name}"), &frame))
    };
    let (none, noon) = (lit("no-sky", house), lit("noon", house.with_sun(60.0)));
    let dark = lit("dark", house.with_sun(60.0).with_house(None));
    assert!(dark < 0.05, "{dark}");
    assert!(noon > 20.0, "{noon}");
    assert!((noon / none - 1.0).abs() < 0.2, "{noon} against {none}");
}
