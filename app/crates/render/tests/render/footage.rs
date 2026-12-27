//! ```sh
//! cargo test -p luma-render --test render footage:: -- --test-threads=1
//! ```

use luma_render::scene_desc::{Catalogue, Footage, Lens, Look, Optics, Scene};
use luma_render::{build_frame_at, footage, Frame, Renderer};

const WIDTH: u32 = 160;
const HEIGHT: u32 = 96;

fn catalogue() -> Catalogue {
    Catalogue::load(
        &std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("goldens/scenes.json"),
    )
    .unwrap()
}

fn strobe_scene(catalogue: &Catalogue, footage: Footage) -> Scene {
    let mut scene = catalogue
        .scenes
        .iter()
        .find(|scene| scene.id == "strobe-duty")
        .expect("the strobe golden")
        .clone();
    scene.render.look = Look {
        footage,
        ..Look::NEUTRAL
    };
    scene
}

fn frame(catalogue: &Catalogue, scene: &Scene, end: f64, interval: f64) -> Frame {
    let mut library = crate::common::library();
    build_frame_at(
        scene,
        &catalogue.definitions,
        &|id, head| scene.primitive(id, head),
        footage::moment(end, interval, 0.0),
        &mut library,
    )
    .unwrap()
}

fn quiet_camera() -> Footage {
    Footage {
        enabled: true,
        noise: 0.0,
        handheld: 0.0,
        bass: 0.0,
    }
}

#[test]
fn a_frame_shows_the_share_of_its_interval_the_gate_is_on() {
    let catalogue = catalogue();
    let scene = strobe_scene(&catalogue, Footage::OFF);
    let mut steady = scene.clone();
    for state in steady.state.values_mut() {
        state.strobe = 0.0;
    }
    let mut renderer = Renderer::new().unwrap();
    let mut mean = |scene: &Scene, end: f64, interval: f64| {
        let frame = frame(&catalogue, scene, end, interval);
        crate::common::mean_rgb(&renderer.render(&frame, WIDTH, HEIGHT, 16).unwrap())
    };
    // The gate's first flash after a second in, and the dark after it, read
    // off the gate as the output tick samples it.
    let strobe = scene
        .state
        .values()
        .map(|s| s.strobe)
        .fold(0.0_f32, f32::max);
    let on = |t: f64| {
        luma_scene::strobe::gain(
            strobe,
            luma_scene::strobe::Slice {
                open: t,
                length: 0.0,
            },
        ) > 0.5
    };
    let step = 1e-4;
    let mut t = 1.0;
    while on(t) {
        t += step;
    }
    while !on(t) {
        t += step;
    }
    let flash = t;
    while on(t) {
        t += step;
    }
    let edge = t;
    while !on(t) {
        t += step;
    }
    let next = t;
    let full = mean(&steady, flash + 0.01, footage::FRAME_S);
    // Frames of 30, 45, 60 and 144 per second inside a flash all show the
    // steady light's brightness...
    for interval in [1.0 / 30.0, 1.0 / 45.0, 1.0 / 60.0, 1.0 / 144.0] {
        if interval >= edge - flash {
            continue;
        }
        let lit = mean(
            &scene,
            flash + interval + (edge - flash - interval) / 2.0,
            interval,
        );
        assert!(
            (lit - full).abs() < 0.01 * full,
            "{interval}: {lit} vs steady {full}"
        );
    }
    // ...a frame inside the dark between flashes shows none of it...
    let gap = (next - edge).min(footage::FRAME_S);
    let dark = mean(&scene, edge + gap, gap * 0.9);
    assert!(
        full > dark + 1.0,
        "the flash lights the stage: {full} vs {dark}"
    );
    // ...and a frame across the edge shows part of it.
    let part = mean(&scene, edge + gap / 2.0, gap);
    assert!(
        dark + 0.5 < part && part < full - 0.5,
        "half on: {dark} < {part} < {full}"
    );
}

#[test]
fn sensor_noise_repeats_per_frame_and_grows_with_the_gain() {
    let catalogue = catalogue();
    let mut renderer = Renderer::new().unwrap();
    // The dark stage between two flashes: what shows is the read noise.
    let mut picture = |noise: f32, ev: f32, end: f64| {
        let mut scene = strobe_scene(
            &catalogue,
            Footage {
                noise,
                ..quiet_camera()
            },
        );
        scene.render.look.exposure.ev100 = luma_render::photometry::ev100_for_stops(ev);
        let frame = frame(&catalogue, &scene, end, footage::FRAME_S);
        renderer.render(&frame, WIDTH, HEIGHT, 1).unwrap()
    };
    let grain = |a: &[u8], b: &[u8]| {
        a.iter()
            .zip(b)
            .map(|(a, b)| f64::from(a.abs_diff(*b)))
            .sum::<f64>()
            / a.len() as f64
    };
    let clean = picture(0.0, 0.0, 0.05);
    let noisy = picture(1.0, 0.0, 0.05);
    assert_eq!(noisy, picture(1.0, 0.0, 0.05), "a frame's grain is its own");
    assert!(grain(&clean, &noisy) > 0.0, "the sensor adds grain");
    assert_ne!(
        noisy,
        picture(1.0, 0.0, 0.06),
        "the next frame's grain differs"
    );
    let gained = grain(&picture(0.0, 2.0, 0.05), &picture(1.0, 2.0, 0.05));
    assert!(
        gained > grain(&clean, &noisy),
        "two stops of gain show more grain"
    );
}

/// The light a sensor catches decides its grain: a bigger sensor or a wider
/// aperture, less of it, at the same exposure.
#[test]
fn a_sensor_that_catches_more_light_is_less_noisy() {
    let catalogue = catalogue();
    let mut renderer = Renderer::new().unwrap();
    let mut grain = |lens, f_stop| {
        let mut picture = |noise| {
            let mut scene = strobe_scene(
                &catalogue,
                Footage {
                    noise,
                    ..quiet_camera()
                },
            );
            scene.render.look.exposure.ev100 = luma_render::photometry::ev100_for_stops(5.0);
            scene.render.look.glare = Some(lens);
            scene.render.look.optics = Optics {
                f_stop,
                ..Optics::DEFAULT
            };
            let frame = frame(&catalogue, &scene, 0.05, footage::FRAME_S);
            renderer.render(&frame, WIDTH, HEIGHT, 1).unwrap()
        };
        let (clean, noisy) = (picture(0.0), picture(1.0));
        let off: f64 = clean
            .iter()
            .zip(&noisy)
            .map(|(a, b)| f64::from(a.abs_diff(*b)))
            .sum();
        off / clean.len() as f64
    };
    let (phone, cinema) = (grain(Lens::Phone, 1.8), grain(Lens::Cinema, 1.8));
    assert!(phone > 1.5 * cinema, "phone {phone}, full frame {cinema}");
    let stopped = grain(Lens::Phone, 5.6);
    assert!(stopped > 1.5 * phone, "f/5.6 {stopped}, f/1.8 {phone}");
}
