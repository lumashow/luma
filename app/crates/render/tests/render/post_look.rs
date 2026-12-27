//! ```sh
//! cargo test -p luma-render --test render post_look:: -- --test-threads=1
//! ```

use std::collections::BTreeMap;

use glam::Vec3;
use luma_render::assets::Library;
use luma_render::frame::FixtureCone;
use luma_render::scene_desc::{
    CameraPose, DebugView, Environment, Exposure, Lens, Look, Metering, Optics, Piece, Quality,
    RenderSettings, Scene, ToneCurve,
};
use luma_render::{build_frame_with, Frame, Renderer};
use luma_scene::environment::{VenueEnvironment, VenueHaze};

const WIDTH: u32 = 192;
const HEIGHT: u32 = 128;
const EYE: Vec3 = Vec3::new(0.0, -8.0, 1.6);

/// `aim` is how
/// far the beam is turned from straight up toward the camera: 1 puts the
/// camera on its axis.
fn frame(intensity: f32, aim: f32, look: Look) -> Frame {
    hazy_frame(intensity, aim, 0.05, look)
}

fn empty_scene(haze: f32, look: Look) -> Scene {
    let mut render = RenderSettings::dark_stage(40.0, 1.0);
    render.environment = Environment::DARK;
    render.sun = None;
    render.show_grid = false;
    render.show_gizmos = false;
    render.haze.enabled = true;
    render.haze.steps = 8;
    render.haze.density = haze;
    render.haze.enabled = haze > 0.0;
    render.debug_view = DebugView::Pbr;
    render.look = look;
    Scene {
        id: "post-look".into(),
        times: vec![0.0],
        // Three-space: y is up.
        camera: CameraPose {
            position: [EYE.x, EYE.z, -EYE.y],
            target: [0.0, 1.6, 0.0],
        },
        editing: false,
        aim_arrows: false,
        render,
        selected_fixture_ids: Vec::new(),
        editor: Default::default(),
        fixtures: Vec::new(),
        pieces: Vec::<Piece>::new(),
        state: BTreeMap::new(),
    }
}

fn build(scene: &Scene) -> Frame {
    let mut library = Library::new(luma_scene::meshes_root());
    build_frame_with(scene, &BTreeMap::new(), &|_, _| None, 0.0, &mut library).unwrap()
}

fn hazy_frame(intensity: f32, aim: f32, haze: f32, look: Look) -> Frame {
    let mut frame = build(&empty_scene(haze, look));
    let position = Vec3::new(0.0, 0.0, 1.6);
    let to_eye = (frame.camera.eye - position).normalize();
    frame.fixture_cones = vec![FixtureCone {
        position,
        range: 24.0,
        direction: Vec3::Z.lerp(to_eye, aim).normalize(),
        cos_beam: 0.985,
        color: Vec3::new(0.2, 0.5, 1.0),
        intensity,
        cos_field: 0.96,
        gobo: 0,
        gobo_rotation: 0.0,
        haze_gain: 1.0,
        lens: luma_scene::luminaire::Lens { radius: 0.05 },
    }];
    frame
}

fn render(renderer: &mut Renderer, frame: &Frame) -> Vec<u8> {
    let pixels = renderer.render(frame, WIDTH, HEIGHT, 1).unwrap();
    capture_numbered(&pixels);
    pixels
}

fn capture_numbered(pixels: &[u8]) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    crate::common::capture(&format!("{n:02}"), pixels, WIDTH, HEIGHT);
}

fn brightest(pixels: &[u8]) -> (u32, u32) {
    let (mut best, mut at) = (0u32, 0usize);
    for (i, px) in pixels.chunks_exact(4).enumerate() {
        let sum = u32::from(px[0]) + u32::from(px[1]) + u32::from(px[2]);
        if sum > best {
            best = sum;
            at = i;
        }
    }
    (at as u32 % WIDTH, at as u32 / WIDTH)
}

fn luma(pixels: &[u8], x: u32, y: u32) -> f32 {
    let i = ((y * WIDTH + x) * 4) as usize;
    0.2126 * f32::from(pixels[i])
        + 0.7152 * f32::from(pixels[i + 1])
        + 0.0722 * f32::from(pixels[i + 2])
}

fn ring(pixels: &[u8], centre: (u32, u32), radius: f32) -> f32 {
    let mut sum = 0.0;
    let mut n = 0.0;
    for step in 0..32 {
        let angle = step as f32 / 32.0 * std::f32::consts::TAU;
        let x = centre.0 as f32 + radius * angle.cos();
        let y = centre.1 as f32 + radius * angle.sin();
        if x >= 0.0 && y >= 0.0 && x < WIDTH as f32 && y < HEIGHT as f32 {
            sum += luma(pixels, x as u32, y as u32);
            n += 1.0;
        }
    }
    sum / n
}

fn manual(glare: Option<Lens>) -> Look {
    Look {
        footage: luma_render::scene_desc::Footage::OFF,
        tone: ToneCurve::Agx,
        exposure: Exposure {
            metering: Metering::Manual,
            ..Exposure::STAGE
        },
        glare,
        optics: Optics::DEFAULT,
    }
}

/// [`manual`] at the exposure a camera meters for the sun's frame looking
/// straight on: the sky is at its real brightness, far past the exposure
/// for a lit room.
fn daylight(renderer: &mut Renderer, glare: Option<Lens>) -> Look {
    let metered = Look {
        exposure: Exposure {
            metering: Metering::Camera,
            ..Exposure::STAGE
        },
        ..manual(None)
    };
    renderer
        .render(&sun_frame(0.0, metered), WIDTH, HEIGHT, 1)
        .unwrap();
    let [stops, _] = renderer.metered_exposure().unwrap();
    let mut look = manual(glare);
    look.exposure.ev100 = luma_render::photometry::ev100_for_stops(stops);
    look
}

/// The veil is a long power-law tail: from the sun it still lights the
/// frame well away from it, and it falls smoothly all the way out, with no
/// bright ring where a kernel or a fade might end.
#[test]
fn the_veil_reaches_far_without_a_ring() {
    let mut renderer = Renderer::new().unwrap();
    let (eye, none) = (
        daylight(&mut renderer, Some(Lens::Eye)),
        daylight(&mut renderer, None),
    );
    let glaring = render(&mut renderer, &sun_frame(0.0, eye));
    let plain = render(&mut renderer, &sun_frame(0.0, none));
    let sun = brightest(&glaring);
    let far = ring(&glaring, sun, 30.0);
    assert!(
        far > ring(&plain, sun, 30.0) + 1.0,
        "the veil reaches 30 px out: {far}"
    );
    // From outside the sun's clipped core, where both pictures are white and
    // their difference says nothing about the veil.
    let profile: Vec<f32> = (6..60)
        .map(|r| arc_above(&glaring, sun, r as f32) - arc_above(&plain, sun, r as f32))
        .collect();
    for (i, pair) in profile.windows(2).enumerate() {
        assert!(
            pair[1] <= pair[0] + 0.5,
            "the veil rises at {} px: {profile:?}",
            i + 7
        );
    }
}

#[test]
fn medium_quality_glares_alike() {
    let mut renderer = Renderer::new().unwrap();
    let high = render(&mut renderer, &sun_frame(0.0, manual(Some(Lens::Cinema))));
    let mut frame = sun_frame(0.0, manual(Some(Lens::Cinema)));
    frame.quality = Quality::Medium;
    let low = render(&mut renderer, &frame);
    let sun = brightest(&high);
    for radius in [4.0, 8.0, 16.0] {
        let (h, l) = (ring(&high, sun, radius), ring(&low, sun, radius));
        assert!(
            (h - l).abs() < 0.3 * h.max(l) + 2.0,
            "at {radius} px: high {h}, low {l}"
        );
    }
}

#[test]
fn the_post_chain_at_rest_is_the_composite_picture() {
    let mut renderer = Renderer::new().unwrap();
    let single = render(&mut renderer, &frame(1.0, 0.3, Look::NEUTRAL));
    // Not NEUTRAL, so the chain runs; no glare, no metering, same curve.
    let chained = render(
        &mut renderer,
        &frame(
            1.0,
            0.3,
            Look {
                // A camera with no grain and a still hand: the chain's own
                // picture of the same light.
                footage: luma_render::scene_desc::Footage {
                    enabled: true,
                    noise: 0.0,
                    handheld: 0.0,
                    bass: 0.0,
                },
                ..Look::NEUTRAL
            },
        ),
    );
    // Half-float storage and the chain's dither move a code value or two.
    let worst = single
        .iter()
        .zip(&chained)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    assert!(
        worst <= 3,
        "the chain changed a pixel by {worst} code values"
    );
}

/// A lit room follows the light most of the way: four times the light meters
/// down by less than its two stops, and what is left shows, so the brighter
/// room is the brighter picture. A dark room with one dim beam is exposed
/// for what is lit and opens no further for a dimmer one, rather than being
/// lifted until the room is grey.
#[test]
fn auto_exposure_meters_the_lit_part_of_the_frame() {
    let mut renderer = Renderer::new().unwrap();
    let auto = Look {
        glare: None,
        exposure: Exposure::STAGE,
        ..Look::STAGE
    };
    // The exposure a frame meters, and how bright its picture is.
    let mut shot = |intensity: f32, haze: f32, look: Look| {
        let pixels = render(&mut renderer, &hazy_frame(intensity, 0.4, haze, look));
        let light: f32 = (0..HEIGHT)
            .flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
            .map(|(x, y)| luma(&pixels, x, y))
            .sum();
        (renderer.metered_exposure().unwrap()[0], light)
    };
    let (dim, dim_picture) = shot(1.0, 0.3, auto);
    let (bright, bright_picture) = shot(4.0, 0.3, auto);
    assert!(
        (1.0..2.0).contains(&(dim - bright)),
        "four times the light meters most of two stops down: {dim} then {bright}"
    );
    assert!(
        bright_picture > 1.1 * dim_picture,
        "the brighter room is the brighter picture: {bright_picture} against {dim_picture}"
    );
    let mut metered = |intensity: f32, haze: f32, look: Look| shot(intensity, haze, look).0;

    // A cue almost out: the beam at a hundredth, in light haze. It is past
    // what the exposure opens for, so a dimmer one meters the same.
    let dark_room = metered(0.01, 0.05, auto);
    assert_eq!(
        dark_room,
        metered(0.005, 0.05, auto),
        "a dark room stops at the clamp"
    );

    // Compensation is added after the clamp, so it still moves a dark room.
    let lifted = metered(
        0.01,
        0.05,
        Look {
            exposure: Exposure {
                compensation: 1.0,
                ..auto.exposure
            },
            ..auto
        },
    );
    assert_eq!(lifted, dark_room + 1.0);

    // Manual exposure is the number itself.
    let half_stop = Look {
        exposure: Exposure {
            metering: Metering::Manual,
            ev100: luma_render::photometry::ev100_for_stops(0.5),
            ..Exposure::STAGE
        },
        ..auto
    };
    assert!((metered(4.0, 0.3, half_stop) - 0.5).abs() < 1e-4);
}

/// A bright scene that arrives and stays is exposed for in a moment, but not
/// in a jump.
#[test]
fn live_exposure_adapts_rather_than_jumps() {
    for metering in [Metering::Eye, Metering::Camera] {
        let look = metered_by(metering);
        let mut scenes = [4.0, 400.0].map(|light| hazy_frame(light, 0.4, 0.3, look));
        let (dim, bright) = (alone(&scenes[0]), alone(&scenes[1]));
        let apart = dim - bright;
        assert!(apart > 3.0, "the scenes meter {apart} stops apart");
        let mut renderer = Renderer::new().unwrap();
        play(&mut renderer, 0.0, 300, &mut scenes, |_| 0);
        let after = play(&mut renderer, 10.0, 60, &mut scenes, |_| 1);
        assert!(
            dim - after[0] < 0.25 * apart,
            "{metering:?} jumps {} of {apart} stops",
            dim - after[0]
        );
        assert!(
            after[59] - bright < 0.25 * apart,
            "{metering:?} is still {} of {apart} stops too bright after two seconds",
            after[59] - bright
        );
    }
}

/// A view that holds still has its exposure when it is said to have settled:
/// a stage that rests then does not freeze half way.
#[test]
fn a_still_view_has_settled_when_it_says() {
    for metering in [Metering::Eye, Metering::Camera] {
        let look = metered_by(metering);
        let mut scenes = [400.0, 4.0].map(|light| hazy_frame(light, 0.4, 0.3, look));
        let mut renderer = Renderer::new().unwrap();
        let mut time = 0.0;
        // Ten frames a second: the exposure takes no longer step.
        let mut hold = |scene: usize, seconds: f32, still: bool| {
            for _ in 0..(seconds * 10.0).ceil() as u32 {
                time += 0.1;
                scenes[scene].time = time;
                scenes[scene].still = still;
                renderer
                    .render_next(&scenes[scene], WIDTH, HEIGHT, 1)
                    .unwrap();
            }
            renderer.metered_exposure().unwrap()[0]
        };
        let bright = hold(0, 10.0, false);
        let rest = hold(1, luma_render::settles_s(&look), true);
        let end = hold(1, 15.0, true);
        assert!(end - bright > 2.0, "the cue is no darker");
        assert!(
            (end - rest).abs() < 0.1 * (end - bright),
            "{metering:?} rests at {rest}, and goes on from {bright} to {end}"
        );
    }
}

/// Live frames, thirty a second from `from`, each the one of `pictures` that
/// `which` says, and the exposure after each.
fn play(
    renderer: &mut Renderer,
    from: f32,
    frames: u32,
    pictures: &mut [Frame],
    which: impl Fn(u32) -> usize,
) -> Vec<f32> {
    (0..frames)
        .map(|i| {
            let frame = &mut pictures[which(i)];
            frame.time = from + i as f32 / 30.0;
            renderer.render_next(frame, WIDTH, HEIGHT, 1).unwrap();
            renderer.metered_exposure().unwrap()[0]
        })
        .collect()
}

fn metered_by(metering: Metering) -> Look {
    Look {
        glare: None,
        exposure: Exposure {
            metering,
            ..Exposure::STAGE
        },
        ..Look::STAGE
    }
}

/// A frame metered on its own.
fn alone(frame: &Frame) -> f32 {
    let mut renderer = Renderer::new().unwrap();
    render(&mut renderer, frame);
    renderer.metered_exposure().unwrap()[0]
}

fn swing(exposures: &[f32]) -> f32 {
    let most = exposures.iter().copied().fold(f32::MIN, f32::max);
    most - exposures.iter().copied().fold(f32::MAX, f32::min)
}

/// The floor's grid is drawn for whoever is building, not lit: the exposure
/// neither changes it nor reads it.
#[test]
fn the_grid_looks_the_same_at_any_exposure() {
    let mut renderer = Renderer::new().unwrap();
    let floor = |look, grid| {
        let mut scene = empty_scene(0.0, look);
        scene.render.show_grid = grid;
        build(&scene)
    };
    let mut lines = |stops: f32| {
        let look = Look {
            exposure: Exposure {
                metering: Metering::Manual,
                ev100: luma_render::photometry::ev100_for_stops(stops),
                ..Exposure::STAGE
            },
            ..metered_by(Metering::Manual)
        };
        render(&mut renderer, &floor(look, true))
    };
    let (closed, open) = (lines(0.0), lines(8.0));
    assert!(closed.chunks(4).any(|p| p[0] > 10), "the grid shows");
    let worst = closed.iter().zip(&open).map(|(a, b)| a.abs_diff(*b)).max();
    assert!(worst <= Some(2), "eight stops change the grid by {worst:?}");

    let look = metered_by(Metering::Camera);
    let mut lit = hazy_frame(4.0, 0.4, 0.3, look);
    let without = alone(&lit);
    lit.overlays = floor(look, true).overlays;
    assert_eq!(without, alone(&lit), "the meter reads the grid");
}

#[test]
fn a_flashing_show_does_not_pump_the_exposure() {
    for metering in [Metering::Eye, Metering::Camera] {
        let look = metered_by(metering);
        let mut looks = [100.0, 4.0].map(|light| hazy_frame(light, 0.4, 0.3, look));
        let apart = (alone(&looks[0]) - alone(&looks[1])).abs();
        assert!(apart > 2.0, "the two looks meter {apart} stops apart");
        let mut renderer = Renderer::new().unwrap();
        // Four flashes a second, a quarter of the time each.
        let exposures = play(&mut renderer, 0.0, 240, &mut looks, |i| {
            usize::from(i % 8 >= 2)
        });
        let pumped = swing(&exposures[180..]);
        assert!(
            pumped < 0.1 * apart,
            "{metering:?} moves {pumped} of {apart} stops with the flashes"
        );
    }
}

#[test]
fn a_blackout_leaves_the_exposure_where_the_show_had_it() {
    let look = metered_by(Metering::Camera);
    let mut renderer = Renderer::new().unwrap();
    let mut shown = [hazy_frame(400.0, 0.4, 0.3, look)];
    let show = play(&mut renderer, 0.0, 60, &mut shown, |_| 0);
    let mut dark = [hazy_frame(4.0, 0.4, 0.3, look)];
    let shown = *show.last().unwrap();
    let asked = alone(&dark[0]) - shown;
    assert!(asked > 3.0, "the dark asks for {asked} stops more");
    let held = play(&mut renderer, 2.0, 30, &mut dark, |_| 0);
    assert!(
        swing(&held) < 0.25 * asked,
        "a second of dark opens it {} of {asked} stops",
        swing(&held)
    );
    // The dark that stays is a scene of its own.
    let stayed = play(&mut renderer, 3.0, 900, &mut dark, |_| 0);
    assert!(
        *stayed.last().unwrap() > shown + 0.9 * asked,
        "half a minute of dark is exposed for: {:?} from {shown}, for {asked} more",
        stayed.last()
    );
}

#[test]
fn another_view_or_other_house_lights_are_exposed_for_at_once() {
    let look = metered_by(Metering::Eye);
    let mut show = [hazy_frame(0.1, 0.4, 0.3, look)];
    let mut elsewhere = hazy_frame(4.0, 0.4, 0.3, look);
    elsewhere.camera.eye += Vec3::new(0.0, 5.0, 0.0);
    let mut lit = hazy_frame(4.0, 0.4, 0.3, look);
    lit.ambient += Vec3::splat(0.2);
    for (mut cut, name) in [(elsewhere, "another view"), (lit, "the house lights")] {
        let mut renderer = Renderer::new().unwrap();
        play(&mut renderer, 0.0, 30, &mut show, |_| 0);
        let after = play(&mut renderer, 1.0, 1, std::slice::from_mut(&mut cut), |_| 0)[0];
        let own = alone(&cut);
        assert!((after - own).abs() < 0.1, "{name}: {after}, not {own}");
    }
}

#[test]
fn a_view_that_opens_on_the_dark_takes_the_first_light_as_it_comes() {
    let look = metered_by(Metering::Camera);
    let mut renderer = Renderer::new().unwrap();
    let mut lit = [hazy_frame(4.0, 0.4, 0.3, look)];
    play(
        &mut renderer,
        0.0,
        10,
        &mut [hazy_frame(0.0, 0.4, 0.0, look)],
        |_| 0,
    );
    let first = play(&mut renderer, 0.5, 1, &mut lit, |_| 0)[0];
    let own = alone(&lit[0]);
    assert!((first - own).abs() < 0.1, "{first}, not {own}");
}

#[test]
fn a_stopped_down_camera_sees_less_far_into_the_dark() {
    let dark = |f_stop| {
        let look = Look {
            optics: Optics {
                f_stop,
                ..Optics::DEFAULT
            },
            ..metered_by(Metering::Camera)
        };
        alone(&hazy_frame(0.03, 0.4, 0.3, look))
    };
    let (wide, stopped) = (dark(2.0), dark(4.0));
    assert!(
        (wide - stopped - 2.0).abs() < 0.05,
        "two stops of aperture: {wide} and {stopped}"
    );
}

fn sun_frame(away_deg: f32, look: Look) -> Frame {
    let mut render = RenderSettings::room(
        VenueEnvironment::outdoor(4.0),
        VenueHaze::default(),
        45.0,
        1.0,
    );
    render.haze.enabled = false;
    render.show_grid = false;
    render.show_gizmos = false;
    render.look = look;
    let scene = Scene {
        id: "post-look-sun".into(),
        times: vec![0.0],
        camera: CameraPose {
            position: [0.0, 1.6, 0.0],
            target: [0.0, 1.6, -10.0],
        },
        editing: false,
        aim_arrows: false,
        render,
        selected_fixture_ids: Vec::new(),
        editor: Default::default(),
        fixtures: Vec::new(),
        pieces: Vec::<Piece>::new(),
        state: BTreeMap::new(),
    };
    let meshes = luma_scene::meshes_root();
    let mut frame = build_frame_with(
        &scene,
        &BTreeMap::new(),
        &|_, _| None,
        0.0,
        &mut Library::new(meshes),
    )
    .unwrap();
    let sun = frame
        .sky
        .as_ref()
        .expect("an outdoor frame has a sky")
        .sun_direction;
    let level = Vec3::new(sun.x, sun.y, 0.0).normalize();
    let turn = glam::Quat::from_rotation_z(away_deg.to_radians());
    frame.camera.target = frame.camera.eye + turn * level * 10.0;
    frame
}

/// Mean luma over the half of a circle above `centre`, `radius` pixels
/// out: the sky over a low sun, without the ground below it. Glare adds
/// more over a darker picture, so a circle reaching the ground would rise
/// there. Finely enough that the kernel's rays, a few degrees apart, average
/// out.
fn arc_above(pixels: &[u8], centre: (u32, u32), radius: f32) -> f32 {
    let mut sum = 0.0;
    let mut n = 0.0;
    for step in 0..=180 {
        let angle = step as f32 / 180.0 * std::f32::consts::PI;
        let x = centre.0 as f32 + radius * angle.cos();
        let y = centre.1 as f32 - radius * angle.sin();
        if x >= 0.0 && y >= 0.0 && x < WIDTH as f32 {
            sum += luma(pixels, x as u32, y as u32);
            n += 1.0;
        }
    }
    sum / n
}

fn column(pixels: &[u8], x: u32) -> f32 {
    (0..HEIGHT).map(|y| luma(pixels, x, y)).sum::<f32>() / HEIGHT as f32
}

#[test]
fn the_suns_glare_is_the_same_on_both_sides_of_the_frames_edge() {
    // Large enough that the disc is several pixels across in the frame.
    const W: u32 = 768;
    const H: u32 = 512;
    let mut renderer = Renderer::new().unwrap();
    // A cinema lens, opened two stops so its rays stand well out of the
    // sky.
    let lens = Some(Lens::Cinema);
    let (with, without) = (daylight(&mut renderer, lens), daylight(&mut renderer, None));
    let level = sun_frame(0.0, with);
    let fov = level.camera.fov_y_deg;
    let elevation = level.sky.as_ref().unwrap().sun_direction.z.asin();
    let focal = H as f32 * 0.5 / (fov.to_radians() * 0.5).tan();
    let edge = (W as f32 * 0.5 / focal).atan().to_degrees();
    let luma = |pixels: &[u8], x: u32, y: u32| {
        let i = ((y * W + x) * 4) as usize;
        0.2126 * f32::from(pixels[i])
            + 0.7152 * f32::from(pixels[i + 1])
            + 0.0722 * f32::from(pixels[i + 2])
    };
    // The glare the sun adds, veil and rays, along the column a twelfth of
    // the frame's width in from it, in the sky above its own row, with the
    // sun `away` degrees to the side.
    let mut glare = |away: f32| {
        let glaring = renderer.render(&sun_frame(away, with), W, H, 1).unwrap();
        let plain = renderer.render(&sun_frame(away, without), W, H, 1).unwrap();
        crate::common::capture(&format!("edge-{away:.0}"), &glaring, W, H);
        let inward = focal * away.to_radians().tan() - W as f32 / 12.0;
        let added = |x: f32, y: u32| {
            let x = (W as f32 * 0.5 + x).round() as u32;
            luma(&glaring, x, y) - luma(&plain, x, y)
        };
        const SPAN: u32 = 12;
        let sun_row = H as f32 * 0.5 - focal * elevation.tan() / away.to_radians().cos();
        // The sun is on one side or the other; the glare is on its side.
        [-inward, inward]
            .into_iter()
            .map(|x| {
                let rows: Vec<u32> = (SPAN..H - SPAN)
                    .filter(|y| (*y as f32) < sun_row - 2.0 * SPAN as f32)
                    .collect();
                rows.iter().map(|&y| added(x, y)).sum::<f32>() / rows.len().max(1) as f32
            })
            .fold(0.0, f32::max)
    };
    let inside = glare(edge - 2.0);
    let outside = glare(edge + 2.0);
    assert!(inside > 2.0, "the sun in the frame glares: {inside}");
    assert!(
        (outside / inside - 1.0).abs() < 0.3,
        "its glare off the frame ({outside}) is its glare in it ({inside})"
    );
}

/// A sun just past the frame's edge still veils it, as it veils a real
/// lens; the convolution alone sees only the light inside the frame.
#[test]
fn a_sun_off_the_frame_still_glares() {
    let mut renderer = Renderer::new().unwrap();
    let eye = Some(Lens::Eye);
    let look = |glare| Look {
        footage: luma_render::scene_desc::Footage::OFF,
        tone: ToneCurve::Agx,
        exposure: Exposure::STAGE,
        glare,
        optics: Optics::DEFAULT,
    };
    // The frame spans about ±32° across; the sun is 40° to one side.
    let glaring = render(&mut renderer, &sun_frame(40.0, look(eye)));
    let plain = render(&mut renderer, &sun_frame(40.0, look(None)));
    let near = |p: &[u8]| column(p, 0).max(column(p, WIDTH - 1));
    assert!(
        near(&glaring) > near(&plain) + 3.0,
        "the edge nearer the sun is veiled: {} against {} without glare",
        near(&glaring),
        near(&plain)
    );
}

/// A camera's auto exposure brings what it meters all the way to grey: four
/// times the light meters two stops down. An eye goes only part of the way,
/// so for it the brighter room stays the brighter one.
#[test]
fn a_camera_meters_all_the_way_and_an_eye_part_way() {
    let mut renderer = Renderer::new().unwrap();
    let look = |metering| Look {
        glare: None,
        exposure: Exposure {
            metering,
            ..Exposure::STAGE
        },
        ..Look::STAGE
    };
    let mut metered = |intensity: f32, look: Look| {
        render(&mut renderer, &hazy_frame(intensity, 0.4, 0.3, look));
        renderer.metered_exposure().unwrap()[0]
    };
    let camera = metered(4.0, look(Metering::Camera)) - metered(16.0, look(Metering::Camera));
    let eye = metered(4.0, look(Metering::Eye)) - metered(16.0, look(Metering::Eye));
    assert!(
        (camera - 2.0).abs() < 0.25,
        "the camera meters {camera} stops down"
    );
    assert!(
        eye < camera - 0.25,
        "the eye meters {eye}, the camera {camera}"
    );
}
