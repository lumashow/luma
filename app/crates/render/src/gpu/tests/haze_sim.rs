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
    play_as(renderer, frame, times, false)
}

fn play_as(
    renderer: &mut Renderer,
    frame: &mut Frame,
    times: impl Iterator<Item = f32>,
    live: bool,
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
                live,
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

/// A building of slabs 0.2 m thick, 12 m by 12 m and 6 m high, about the
/// middle of the floor, with the wall at −x missing a doorway 1.6 m wide.
fn building(frame: &mut Frame, door: bool) {
    let mesh = frame.meshes.len();
    frame.meshes.push(luma_scene::mesh::box_mesh(Vec3::ONE));
    let mut slab = |lo: Vec3, hi: Vec3| {
        frame.draws.push(crate::frame::Draw {
            mesh,
            model: glam::Mat4::from_translation(0.5 * (lo + hi)) * glam::Mat4::from_scale(hi - lo),
            material: Default::default(),
            textures: Default::default(),
            editor_object: None,
        });
    };
    let at = |x: f32, y: f32, z: f32| Vec3::new(x, y, z);
    slab(at(6.0, -6.2, 0.0), at(6.2, 6.2, 6.0));
    slab(at(-6.2, 6.0, 0.0), at(6.2, 6.2, 6.0));
    slab(at(-6.2, -6.2, 0.0), at(6.2, -6.0, 6.0));
    slab(at(-6.2, -6.2, 6.0), at(6.2, 6.2, 6.2));
    if door {
        slab(at(-6.2, -6.2, 0.0), at(-6.0, -0.8, 6.0));
        slab(at(-6.2, 0.8, 0.0), at(-6.0, 6.2, 6.0));
        slab(at(-6.2, -0.8, 2.2), at(-6.0, 0.8, 6.0));
    } else {
        slab(at(-6.2, -6.2, 0.0), at(-6.0, 6.2, 6.0));
    }
}

/// A closed building holds its haze at the Haze control's level and leaves
/// the air round it clear; a doorway lets some out, by the doorway.
#[test]
fn walls_hold_the_haze_and_a_doorway_lets_it_out() -> anyhow::Result<()> {
    let mean = |door: bool| -> anyhow::Result<[f32; 3]> {
        let mut renderer = Renderer::new()?;
        let mut frame = room();
        building(&mut frame, door);
        // Blowing at the doorway, or at the wall where it would be.
        frame.hazers[0].direction = Vec3::NEG_X;
        let (grid, field) = play(&mut renderer, &mut frame, seconds(0.0, 20.0));
        let over = |lo: Vec3, hi: Vec3| {
            let inside = field.iter().enumerate().filter(|(i, _)| {
                let at = place(&grid, *i);
                at.cmpge(lo).all() && at.cmple(hi).all()
            });
            let (sum, count) = inside.fold((0.0, 0.0), |(s, n), (_, d)| (s + d, n + 1.0));
            sum / count
        };
        Ok([
            over(Vec3::new(-5.5, -5.5, 0.3), Vec3::new(5.5, 5.5, 5.5)),
            // Against the far wall, and in front of the doorway.
            over(Vec3::new(6.5, -5.0, 0.0), Vec3::new(8.0, 5.0, 5.0)),
            over(Vec3::new(-8.0, -1.0, 0.0), Vec3::new(-6.5, 1.0, 2.5)),
        ])
    };
    let (closed, open) = (mean(false)?, mean(true)?);
    assert!((0.7..1.3).contains(&closed[0]), "{closed:?}");
    assert!(
        closed[1] < 0.01 && closed[2] < 0.01,
        "a wall leaked: {closed:?}"
    );
    assert!((0.7..1.3).contains(&open[0]), "{open:?}");
    assert!(open[1] < 0.01, "a wall leaked: {open:?}");
    assert!(open[2] > 0.05, "nothing came out by the door: {open:?}");
    Ok(())
}

/// A live view draws before its walls are found. Once they are, no haze is
/// left outside a closed building from before.
#[test]
fn haze_from_before_the_walls_were_known_does_not_stay_outside() -> anyhow::Result<()> {
    let mut frame = room();
    building(&mut frame, false);
    let mut renderer = Renderer::new()?;
    let outside = |(grid, field): (Grid, Vec<f32>)| {
        field
            .iter()
            .enumerate()
            .filter(|(i, _)| place(&grid, *i).x > 6.5)
            .map(|(_, density)| *density)
            .fold(0.0, f32::max)
    };
    let mut time = 0.0;
    let before = play_as(&mut renderer, &mut frame, std::iter::once(time), true);
    assert!(outside(before) > 0.1, "no haze to begin with");
    while renderer.haze_sim.searching() {
        std::thread::yield_now();
        time += 1.0 / 30.0;
        play_as(&mut renderer, &mut frame, std::iter::once(time), true);
    }
    let after = play_as(&mut renderer, &mut frame, std::iter::once(time), true);
    assert!(outside(after) < 0.01, "haze stayed outside the walls");
    Ok(())
}
