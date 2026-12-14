use glam::Vec3;

use super::fixture_surface_frame;
use crate::frame::{Frame, Hazer};
use crate::gpu::Renderer;
use crate::haze_sim::Grid;

fn room() -> Frame {
    let mut frame = fixture_surface_frame(1);
    frame.fixture_cones.clear();
    frame.haze_density = 0.5;
    // The haze's bounds are the room and 8 m round it (`frame.rs`).
    frame.haze_bounds =
        luma_scene::Aabb::new(Vec3::new(-16.0, -16.0, -8.0), Vec3::new(16.0, 16.0, 16.0));
    frame.hazers = vec![Hazer {
        position: Vec3::new(-4.0, 0.0, 0.3),
        direction: Vec3::X,
    }];
    frame
}

fn play(
    renderer: &mut Renderer,
    frame: &mut Frame,
    times: impl Iterator<Item = f32>,
) -> (Grid, Vec<f32>) {
    for time in times {
        frame.time = time;
        let mut encoder = renderer
            .gpu
            .device
            .create_command_encoder(&Default::default());
        let mut queries = crate::pass_profile::PassQueries::new(None);
        renderer
            .haze_sim
            .update(
                &renderer.gpu.device,
                &renderer.gpu.queue,
                &renderer.gpu.haze_sim,
                &renderer.gpu.haze_field,
                &mut encoder,
                frame,
                &mut queries,
            )
            .expect("the room simulates its haze");
        renderer.gpu.queue.submit([encoder.finish()]);
    }
    renderer
        .haze_sim
        .read_field(&renderer.gpu.device, &renderer.gpu.queue)
        .unwrap()
}

fn seconds(from: f32, to: f32) -> impl Iterator<Item = f32> {
    let steps = ((to - from) * 30.0).round() as u32;
    (0..=steps).map(move |k| from + k as f32 / 30.0)
}

/// Where haze cell `i` is, metres.
fn place(grid: &Grid, i: usize) -> Vec3 {
    let n = grid.fine();
    let c = glam::UVec3::new(
        i as u32 % n.x,
        (i as u32 / n.x) % n.y,
        i as u32 / (n.x * n.y),
    );
    grid.lo + (c.as_vec3() + 0.5) * (0.5 * grid.cell)
}

#[test]
fn the_room_keeps_its_haze_and_the_field_stays_bounded() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let mut frame = room();
    let (_, field) = play(&mut renderer, &mut frame, seconds(0.0, 20.0));
    assert!(field
        .iter()
        .all(|d| d.is_finite() && (0.0..=40.0).contains(d)));
    let mean = field.iter().sum::<f32>() / field.len() as f32;
    assert!(
        (0.8..1.2).contains(&mean),
        "the room's mean drifted to {mean}"
    );
    let spread = field.iter().map(|d| (d - mean).abs()).sum::<f32>() / field.len() as f32;
    assert!(spread > 0.02, "the haze is even: {spread}");
    Ok(())
}

#[test]
fn warm_air_lifts_a_hazers_haze() -> anyhow::Result<()> {
    // The haze from head height to 3 m in a column 2 m across over the
    // heat, where the hazer's jet passes at the floor.
    let aloft = |heat: f32| -> anyhow::Result<f32> {
        let mut renderer = Renderer::new()?;
        let mut frame = room();
        let mut cone = fixture_surface_frame(1).fixture_cones[0];
        cone.position = Vec3::new(-2.0, 0.0, 0.5);
        cone.intensity = heat;
        frame.fixture_cones = vec![cone; 4];
        let (grid, field) = play(&mut renderer, &mut frame, seconds(0.0, 12.0));
        let (mut sum, mut count) = (0.0, 0.0);
        for (i, d) in field.iter().enumerate() {
            let at = place(&grid, i);
            if (at.x + 2.0).abs() < 1.0 && at.y.abs() < 1.0 && (1.5..3.0).contains(&at.z) {
                sum += d;
                count += 1.0;
            }
        }
        Ok(sum / count)
    };
    let (cold, warm) = (aloft(0.0)?, aloft(4.0)?);
    assert!(
        warm > 1.3 * cold,
        "heat under the plume took {cold} aloft to {warm}"
    );
    Ok(())
}

#[test]
fn a_seek_leaves_what_a_fresh_start_does_and_a_history_repeats() -> anyhow::Result<()> {
    let mut frame = room();
    let mut played = Renderer::new()?;
    let (_, before) = play(&mut played, &mut frame, seconds(0.0, 3.0));
    let (_, sought) = play(&mut played, &mut frame, std::iter::once(9.0));
    let (_, fresh) = play(&mut Renderer::new()?, &mut frame, std::iter::once(9.0));
    assert_eq!(sought, fresh, "a seek kept haze from where it came from");
    let (_, again) = play(&mut Renderer::new()?, &mut frame, seconds(0.0, 3.0));
    assert_eq!(before, again, "the same times gave different haze");
    assert_ne!(before, sought);
    Ok(())
}
