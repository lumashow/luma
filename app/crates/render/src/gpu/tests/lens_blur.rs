use glam::Vec3;

use super::crowd::{person, stage, SIZE};
use crate::frame::{Camera, Frame};
use crate::gpu::Renderer;
use crate::scene_desc::{Focus, Lens, Look, Optics};

/// How far away the two people stand, metres.
const NEAR: f32 = 3.0;
const FAR: f32 = 12.0;

/// Somebody near on the left of the picture and somebody far on its right,
/// each a head and shoulders of the same light, through a long lens.
fn two_people(lens: Lens, optics: Optics) -> Frame {
    let mut frame = stage(0);
    frame.ambient = Vec3::splat(0.6);
    frame.camera = Camera {
        eye: Vec3::new(0.0, -NEAR, 1.5),
        target: Vec3::new(0.0, 0.0, 1.5),
        fov_y_deg: 20.0,
    };
    let mut far = person(1.2);
    far.position.y = FAR - NEAR;
    frame.crowd = vec![person(-0.35), far];
    frame.look = Look {
        glare: Some(lens),
        optics,
        ..Look::NEUTRAL
    };
    frame
}

/// How sharp the near person and the far one are: the steepest steps from a
/// pixel to the next in each half of the picture.
fn sharpness(renderer: &mut Renderer, frame: &Frame) -> anyhow::Result<[f64; 2]> {
    let pixels = renderer.render(frame, SIZE.0, SIZE.1, 1)?;
    let half = |columns: std::ops::Range<usize>| {
        let mut steps: Vec<u8> = (0..SIZE.1 as usize)
            .flat_map(|y| columns.clone().map(move |x| (y * SIZE.0 as usize + x) * 4))
            .map(|at| pixels[at].abs_diff(pixels[at + 4]))
            .collect();
        steps.sort_unstable();
        let steepest = &steps[steps.len() - 100..];
        steepest.iter().map(|&step| f64::from(step)).sum::<f64>() / 100.0
    };
    let middle = SIZE.0 as usize / 2;
    Ok([half(0..middle - 1), half(middle..SIZE.0 as usize - 1)])
}

fn focused(focus: Focus, focus_m: f32) -> Optics {
    Optics {
        f_stop: 1.4,
        focus,
        focus_m,
        ..Optics::DEFAULT
    }
}

#[test]
fn only_what_the_lens_is_focused_on_is_sharp() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let mut seen = |focus, metres| {
        sharpness(
            &mut renderer,
            &two_people(Lens::Cinema, focused(focus, metres)),
        )
    };
    let all = seen(Focus::Everything, NEAR)?;
    let near = seen(Focus::Manual, NEAR)?;
    let far = seen(Focus::Manual, FAR)?;
    assert!(near[0] > 0.8 * all[0], "near, focused: {near:?} of {all:?}");
    assert!(near[1] < 0.6 * all[1], "near, focused: {near:?} of {all:?}");
    assert!(far[0] < 0.6 * all[0], "far, focused: {far:?} of {all:?}");
    assert!(far[1] > 0.8 * all[1], "far, focused: {far:?} of {all:?}");
    Ok(())
}

#[test]
fn a_small_sensor_or_a_small_aperture_keeps_more_in_focus() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let mut far = |lens, f_stop| -> anyhow::Result<f64> {
        let optics = Optics {
            f_stop,
            ..focused(Focus::Manual, NEAR)
        };
        Ok(sharpness(&mut renderer, &two_people(lens, optics))?[1])
    };
    let wide = far(Lens::Cinema, 1.4)?;
    let (stopped, phone) = (far(Lens::Cinema, 11.0)?, far(Lens::Phone, 1.4)?);
    assert!(stopped > 1.3 * wide, "f/11 {stopped}, f/1.4 {wide}");
    assert!(phone > 1.3 * wide, "phone {phone}, full frame {wide}");
    Ok(())
}

#[test]
fn autofocus_finds_who_is_in_the_middle() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let mut found = |x: f32, y: f32, focus, metres| {
        let mut frame = two_people(Lens::Cinema, focused(focus, metres));
        // Turned to put them in the middle.
        frame.camera.target = Vec3::new(x, y, 1.4);
        renderer.render(&frame, SIZE.0, SIZE.1, 1)
    };
    let apart = |a: &[u8], b: &[u8]| -> u64 {
        a.iter()
            .zip(b)
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum()
    };
    for (x, y, metres, other) in [(-0.35, 0.0, NEAR, FAR), (1.2, FAR - NEAR, FAR, NEAR)] {
        let auto = found(x, y, Focus::Auto, 1.0)?;
        let right = apart(&auto, &found(x, y, Focus::Manual, metres)?);
        let wrong = apart(&auto, &found(x, y, Focus::Manual, other)?);
        assert!(
            2 * right < wrong,
            "at {metres} m: {right} from it, {wrong} from {other} m"
        );
    }
    Ok(())
}
