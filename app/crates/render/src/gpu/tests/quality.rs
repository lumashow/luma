use glam::{Mat4, Vec3};

use crate::frame::{Camera, Draw, Frame, MaterialTextures};
use crate::gpu::Renderer;
use crate::scene_desc::Quality;
use luma_scene::mesh::Material;

use super::{fixture_surface_frame, region_mean};

const WIDTH: u32 = 160;
const HEIGHT: u32 = 120;

/// One warm beam falling from above the floor through haze, seen from the
/// side. The floor takes no fixture light, so the only light between the
/// beam's columns and the floor behind them is the haze's.
fn beam_frame(quality: Quality, haze: f32) -> Frame {
    let mut frame = fixture_surface_frame(1);
    frame.fixture_surface_lighting = false;
    frame.geometry_shadows = true;
    frame.haze_density = haze;
    (frame.haze_steps, frame.haze_resolution) = quality.limit_haze(8, crate::LIVE_HAZE_RESOLUTION);
    frame.quality = quality;
    let light = &mut frame.fixture_cones[0];
    light.position = Vec3::new(0.0, 0.0, 3.0);
    light.intensity = 3.0;
    light.color = Vec3::new(1.0, 0.35, 0.08);
    frame
}

fn channel_means(
    pixels: &[u8],
    xs: std::ops::Range<usize>,
    ys: std::ops::Range<usize>,
) -> [f64; 3] {
    let mut sum = [0_u64; 3];
    let mut count = 0_u64;
    for y in ys {
        for x in xs.clone() {
            let offset = (y * WIDTH as usize + x) * 4;
            for (channel, total) in sum.iter_mut().enumerate() {
                *total += u64::from(pixels[offset + channel]);
            }
            count += 1;
        }
    }
    sum.map(|total| total as f64 / count as f64)
}

/// The beam's middle: the centre columns between the lamp, near the top of
/// the frame, and the floor at its centre.
fn on_beam() -> (std::ops::Range<usize>, std::ops::Range<usize>) {
    let (w, h) = (WIDTH as usize, HEIGHT as usize);
    (w / 2 - 3..w / 2 + 3, h / 5..h * 2 / 5)
}

fn off_beam() -> (std::ops::Range<usize>, std::ops::Range<usize>) {
    let (w, h) = (WIDTH as usize, HEIGHT as usize);
    (w / 16..w / 16 + 6, h / 5..h * 2 / 5)
}

fn brightness(pixels: &[u8], (xs, ys): (std::ops::Range<usize>, std::ops::Range<usize>)) -> f64 {
    region_mean(pixels, WIDTH as usize, xs, ys)
}

#[test]
fn low_quality_draws_beams_in_haze_without_marching() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;

    let marched = renderer.render(&beam_frame(Quality::Medium, 0.6), WIDTH, HEIGHT, 1)?;
    assert!(
        renderer.fog_block_stats()?.is_some(),
        "Medium marches the haze through the far-field grid"
    );
    assert!(renderer.haze_glow.on, "Medium fills the haze glow");

    let analytic = renderer.render(&beam_frame(Quality::Low, 0.6), WIDTH, HEIGHT, 1)?;
    assert!(
        renderer.fog_block_stats()?.is_none(),
        "Low ran the far-field fog grid"
    );
    assert!(!renderer.haze_glow.on, "Low filled the haze glow");

    let clear = renderer.render(&beam_frame(Quality::Low, 0.0), WIDTH, HEIGHT, 1)?;

    // The beam is light in the haze and nothing without it.
    let lit = brightness(&analytic, on_beam());
    assert!(
        lit > brightness(&analytic, off_beam()) + 10.0,
        "no beam: {lit} on it, {} beside it",
        brightness(&analytic, off_beam())
    );
    assert!(
        lit > brightness(&clear, on_beam()) + 10.0,
        "the beam is not the haze's"
    );

    // Roughly the marched beam: within a factor of two of its brightness,
    // and the same hue, its channels in the lamp's order.
    let reference = brightness(&marched, on_beam());
    assert!(
        (0.5..2.0).contains(&(lit / reference)),
        "analytic beam {lit} against the marched {reference}"
    );
    for pixels in [&marched, &analytic] {
        let [r, g, b] = channel_means(pixels, on_beam().0, on_beam().1);
        assert!(r > g && g > b, "a warm beam reads {r} {g} {b}");
    }
    Ok(())
}

#[test]
fn analytic_beams_fade_from_the_source() -> anyhow::Result<()> {
    // Nearer the lamp the beam is narrower and brighter: compare the beam's
    // own core high up against low down, at Low and at Medium.
    let mut renderer = Renderer::new()?;
    let w = WIDTH as usize;
    let h = HEIGHT as usize;
    let core = |pixels: &[u8], ys: std::ops::Range<usize>| {
        region_mean(pixels, w, w / 2 - 2..w / 2 + 2, ys)
    };
    for quality in [Quality::Medium, Quality::Low] {
        let pixels = renderer.render(&beam_frame(quality, 0.6), WIDTH, HEIGHT, 1)?;
        let near = core(&pixels, h / 10..h / 5);
        let far = core(&pixels, h * 3 / 10..h * 2 / 5);
        assert!(
            near > far,
            "{quality:?}: {near} by the lamp, {far} further down"
        );
    }
    Ok(())
}

/// Low's haze deals each pixel's lights out over several lanes. Nine lamps in
/// one place at a ninth of the power each are one lamp's beam: no light is
/// dropped or taken twice.
#[test]
fn analytic_haze_takes_every_light_of_a_pixel() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let one = beam_frame(Quality::Low, 0.6);
    let mut nine = beam_frame(Quality::Low, 0.6);
    let lamp = one.fixture_cones[0];
    nine.fixture_cones = vec![
        crate::frame::FixtureCone {
            intensity: lamp.intensity / 9.0,
            ..lamp
        };
        9
    ];
    let one = renderer.render(&one, WIDTH, HEIGHT, 1)?;
    let nine = renderer.render(&nine, WIDTH, HEIGHT, 1)?;
    let lit = brightness(&one, on_beam());
    assert!(
        lit > brightness(&one, off_beam()) + 10.0,
        "no beam: {lit} on it"
    );
    let ninths = brightness(&nine, on_beam());
    assert!(
        (ninths - lit).abs() < 1.0,
        "nine ninths {ninths} against the one lamp {lit}"
    );
    Ok(())
}

/// A lamp over the floor with a dark plate between them, seen from above
/// and to the side, with no haze and no fill: every lit pixel is the lamp's.
fn shadowed_floor_frame(quality: Quality) -> Frame {
    let mut frame = fixture_surface_frame(1);
    frame.fixture_cones[0].position = Vec3::new(0.0, 0.0, 3.0);
    frame.draws.push(Draw {
        mesh: 0,
        model: Mat4::from_translation(Vec3::new(0.0, 0.0, 2.0))
            * Mat4::from_scale(Vec3::splat(0.09)),
        material: Material {
            base_color: Vec3::splat(0.08),
            roughness: 0.8,
            ..Material::default()
        },
        textures: MaterialTextures::default(),
        editor_object: None,
    });
    frame.camera = Camera {
        eye: Vec3::new(3.8, -6.0, 3.2),
        target: Vec3::new(0.0, 0.0, 1.35),
        fov_y_deg: 45.0,
    };
    frame.ambient = Vec3::ZERO;
    frame.geometry_shadows = true;
    frame.quality = quality;
    frame
}

#[test]
fn low_quality_draws_no_fixture_shadows() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let energy = |pixels: &[u8]| {
        pixels
            .chunks_exact(4)
            .map(|pixel| u64::from(pixel[0]) + u64::from(pixel[1]) + u64::from(pixel[2]))
            .sum::<u64>()
    };

    let shadowed = renderer.render(&shadowed_floor_frame(Quality::Medium), WIDTH, HEIGHT, 1)?;
    assert!(
        renderer.shadowed_fixture_count() > 0 && renderer.shadow_stats().redrawn_maps > 0,
        "Medium drew no fixture shadow map"
    );

    // The same renderer, switched down: no map is assigned, drawn or
    // reduced, and the floor under the plate takes the lamp's light.
    let open = renderer.render(&shadowed_floor_frame(Quality::Low), WIDTH, HEIGHT, 1)?;
    let stats = renderer.shadow_stats();
    assert_eq!(
        renderer.shadowed_fixture_count(),
        0,
        "Low kept a fixture shadow map"
    );
    assert_eq!(
        (stats.redrawn_maps, stats.hierarchy_layers),
        (0, 0),
        "Low drew or reduced a fixture shadow map"
    );
    let changed = shadowed
        .chunks_exact(4)
        .zip(open.chunks_exact(4))
        .filter(|(medium, low)| medium[..3] != low[..3])
        .count();
    assert!(
        changed > 100,
        "the plate shadows the floor at Low too: {changed} pixels differ"
    );
    assert!(
        energy(&open) > energy(&shadowed),
        "lighting the floor unshadowed made it darker"
    );
    Ok(())
}

#[test]
fn a_curved_edge_cannot_catch_light_from_behind() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let mut frame = fixture_surface_frame(1);
    frame.quality = Quality::High;
    frame.ambient = Vec3::ZERO;
    frame.bounce.enabled = false;
    frame.fixture_shadows = false;
    // A narrow strip of a tube. Every normal tilts left far enough
    // to face away from the light grazing it from the right.
    // The right edge crosses pixels at a slant in perspective.
    let mesh = &mut frame.meshes[0];
    mesh.key = "::curved-strip".into();
    for vertex in std::sync::Arc::make_mut(&mut mesh.vertices) {
        vertex.position[0] *= 0.014;
        vertex.position[1] *= 0.25;
        vertex.tangent = [0.0, 1.0, 0.0, 1.0];
        if vertex.position[0] < 0.0 {
            vertex.normal = [-0.8, 0.0, 0.6];
        } else {
            vertex.normal = [-0.11, 0.0, 0.994];
        }
    }
    let mut peak = |source: Vec3| -> anyhow::Result<u8> {
        let light = &mut frame.fixture_cones[0];
        light.position = source;
        light.intensity = 100.0;
        light.direction = -source.normalize();
        Ok(renderer
            .render(&frame, WIDTH, HEIGHT, 1)?
            .chunks_exact(4)
            .map(|p| p[0])
            .max()
            .unwrap())
    };
    let behind = peak(Vec3::new(3.0, 0.0, 0.3))?;
    let above = peak(Vec3::Z * 3.0)?;
    assert!(above > 0 && behind == 0, "behind {behind}, above {above}");
    Ok(())
}

#[test]
fn a_bar_reflects_continuously_along_a_truss_brace() -> anyhow::Result<()> {
    use crate::panel::{Cell, Footprint, Panel};
    use glam::Vec2;

    // A close view along a backlit brace. Part of the bar is above the
    // tangent plane even where its centre drops below it.
    let mut renderer = Renderer::new()?;
    let mut frame = fixture_surface_frame(2);
    frame.ambient = Vec3::ZERO;
    frame.bounce.enabled = false;
    let truss = luma_scene::truss::Truss::new(6.0);
    frame.meshes[0] = truss.mesh();
    frame.meshes[0].key = truss.mesh_key();
    frame.draws[0].material = crate::materials::ALUMINIUM;
    frame.draws[0].model = Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2);
    frame.camera = Camera {
        eye: Vec3::new(0.536715, 0.5532094, 0.1048324),
        target: Vec3::new(0.354401, 0.1719493, 0.0170467),
        fov_y_deg: 50.0,
    };
    for (light, pos) in frame.fixture_cones.iter_mut().zip([
        [0.671595, -1.13395, -0.2929175],
        [0.034926, -1.13395, 0.6163414],
    ]) {
        light.position = Vec3::from(pos);
        light.direction = Vec3::Y;
        light.intensity = 0.48;
        light.cos_beam = 0.99339;
        light.cos_field = 0.98163;
        light.lens.radius = 0.488;
    }
    let cells: Vec<_> = (0..24)
        .map(|i| Cell {
            at: Vec2::new((i as f32 - 11.5) * 0.04104, 0.0),
            size: Vec2::splat(0.031),
            intensity: 1.0 / 24.0,
            colour: Vec3::ONE,
        })
        .collect();
    let half = Vec2::new(0.488, 0.0155);
    for (i, light) in frame.fixture_cones.iter().enumerate() {
        frame.panels.push(Panel::new(
            i,
            Vec3::new(0.5735765, 0., -0.819152),
            (-half, half),
            0.031,
            (&cells, 24),
            Footprint::of(light.cos_beam, light.cos_field),
        ));
    }
    // Slide the camera by a fraction of a pixel per frame. A still
    // camera can miss the gaps entirely at a favourable sample phase.
    let camera = frame.camera;
    let right = (camera.target - camera.eye).cross(Vec3::Z).normalize();
    for step in 0..8 {
        let shift = -right * (step as f32 * 0.00008);
        frame.camera.eye = camera.eye + shift;
        frame.camera.target = camera.target + shift;
        let pixels = renderer.render(&frame, 1089, 792, 1)?;
        let peak = |x: usize, rows: std::ops::Range<usize>| {
            rows.map(|y| pixels[(y * 1089 + x) * 4]).max().unwrap()
        };
        // The shorter brace sits just below the screen diagonal. With
        // ambient and bounce off, a missed reflection is completely black.
        for x in 260..430 {
            assert!(
                peak(x, x + 1..x + 16) > 0,
                "short brace gap at {x}, step {step}"
            );
        }
        // On the longer brace, also guard against lighting the back edge.
        for x in 440..610 {
            let underside = peak(x, x - 45..x - 20);
            let top = x * 11 / 10;
            let opposite = peak(x, top - 150..top - 136);
            assert!(
                underside > opposite,
                "step {step}, column {x}: underside {underside}, opposite {opposite}"
            );
        }
    }
    Ok(())
}

/// The warm beam seen from outside a walled room whose near wall cuts
/// through its cone: the haze, and the beam's glow in it, ends at the wall.
fn walled_beam_frame(quality: Quality) -> Frame {
    let mut frame = beam_frame(quality, 0.6);
    let light = &mut frame.fixture_cones[0];
    light.cos_beam = 0.8;
    light.cos_field = 0.6;
    let room = luma_scene::Aabb::new(Vec3::new(-4.0, -0.4, 0.0), Vec3::new(4.0, 4.0, 4.0));
    frame.haze_bounds = room;
    frame.walls = Some(room);
    frame
}

/// Across the beam, each row of its glow rises to one peak and falls away:
/// the haze in the room is uniform and the wall a plane, so nothing along a
/// ray can make a second one. Low's three nodes about the lamp once sampled
/// the wall's edge itself, and the glow stepped in bands where they crossed.
#[test]
fn analytic_beams_end_smoothly_at_the_wall() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let pixels = renderer.render(&walled_beam_frame(Quality::Low), WIDTH, HEIGHT, 1)?;
    let (w, h) = (WIDTH as usize, HEIGHT as usize);
    // The rows where the near wall cuts the cone, above where the beam meets
    // the floor. A step down of one level is the eight-bit rounding.
    for y in h * 3 / 10..h * 9 / 20 {
        let row: Vec<i32> = (0..w).map(|x| i32::from(pixels[(y * w + x) * 4])).collect();
        let peak = (0..w).max_by_key(|&x| row[x]).unwrap();
        let rises = row[..=peak].windows(2).all(|pair| pair[1] >= pair[0] - 1);
        let falls = row[peak..].windows(2).all(|pair| pair[1] <= pair[0] + 1);
        assert!(rises && falls, "row {y} has more than one peak: {row:?}");
    }
    Ok(())
}
