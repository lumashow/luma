use std::sync::Arc;

use glam::{Mat4, Vec3};

use crate::frame::{Camera, Draw, Frame, MaterialTextures};
use crate::gpu::Renderer;
use luma_scene::mesh::{Material, MeshData, Vertex};

use super::fixture_surface_frame;

const WIDTH: u32 = 160;
const HEIGHT: u32 = 120;

/// A matte quad from `a` along `across` and `up`, cut into `cuts` by `cuts`
/// pieces, facing `across` x `up`.
fn quad(frame: &mut Frame, a: Vec3, across: Vec3, up: Vec3, cuts: u32) {
    let normal = across.cross(up).normalize();
    let mut vertices = Vec::new();
    for j in 0..=cuts {
        for i in 0..=cuts {
            let p = a + across * (i as f32 / cuts as f32) + up * (j as f32 / cuts as f32);
            vertices.push(Vertex {
                position: p.to_array(),
                normal: normal.to_array(),
                uv: [0.0; 2],
                tangent: [1.0, 0.0, 0.0, 1.0],
            });
        }
    }
    let row = cuts + 1;
    let indices: Vec<u32> = (0..cuts)
        .flat_map(|j| (0..cuts).map(move |i| j * row + i))
        .flat_map(|k| [k, k + 1, k + row + 1, k, k + row + 1, k + row])
        .collect();
    frame.meshes.push(MeshData {
        key: format!("::bounce-quad-{}", frame.meshes.len()).into(),
        vertices: vertices.into(),
        indices: Arc::from(indices),
    });
    frame.draws.push(Draw {
        mesh: frame.meshes.len() - 1,
        model: Mat4::IDENTITY,
        material: Material {
            base_color: Vec3::splat(0.65),
            roughness: 0.8,
            ..Material::default()
        },
        textures: MaterialTextures::default(),
        editor_object: None,
    });
}

/// A slope leaning on the floor beside a pool of light, out of the lamp's
/// cone and turned up toward the pool, like a wedge monitor on a deck. It
/// is drawn in pieces too small to carry discs (`bounce/stage.rs`), so it
/// takes its bounce from the air. A backdrop far behind it is all the floor
/// round it sees. Seen head on, the slope fills the middle of the picture.
fn slope_frame() -> Frame {
    let mut frame = fixture_surface_frame(1);
    frame.ambient = Vec3::ZERO;
    let light = &mut frame.fixture_cones[0];
    light.position = Vec3::new(0.0, -2.5, 3.0);
    light.intensity = 30.0;
    let (foot, rise) = (Vec3::new(0.3, 0.4, 0.0), Vec3::new(0.0, 0.4, 0.4));
    quad(&mut frame, foot, Vec3::X * 0.4, rise, 8);
    quad(
        &mut frame,
        Vec3::new(-5.0, 4.0, 0.0),
        Vec3::X * 10.0,
        Vec3::Z * 3.0,
        1,
    );
    let middle = foot + Vec3::X * 0.2 + rise * 0.5;
    frame.camera = Camera {
        eye: middle + Vec3::new(0.0, -1.0, 1.0).normalize() * 1.2,
        target: middle,
        fov_y_deg: 30.0,
    };
    frame
}

/// The floor's discs face the sky, and little lands on them. Within a
/// floor disc's reach the slope took that, and drew a dark square on its
/// lower half; it takes what the pool sends its way, all over.
#[test]
fn a_small_face_takes_no_bounce_from_the_floor_it_stands_on() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let mut frame = slope_frame();
    let lit = renderer.render(&frame, WIDTH, HEIGHT, 1)?;
    frame.bounce.enabled = false;
    let unlit = renderer.render(&frame, WIDTH, HEIGHT, 1)?;
    let (width, height) = (WIDTH as usize, HEIGHT as usize);
    let sum = |pixels: &[u8], x: usize, y: usize| {
        let at = (y * width + x) * 4;
        pixels[at..at + 3]
            .iter()
            .map(|&c| u32::from(c))
            .sum::<u32>()
    };
    let slope: Vec<(usize, usize)> = (height * 20 / 100..height * 80 / 100)
        .flat_map(|y| (width * 42 / 100..width * 58 / 100).map(move |x| (x, y)))
        .collect();
    for &(x, y) in &slope {
        assert!(
            sum(&lit, x, y) > sum(&unlit, x, y) + 6,
            "no bounce on the slope at ({x}, {y}): {} with it, {} without",
            sum(&lit, x, y),
            sum(&unlit, x, y)
        );
    }
    let (darkest, brightest) = slope
        .iter()
        .map(|&(x, y)| sum(&lit, x, y))
        .fold((u32::MAX, 0), |(lo, hi), v| (lo.min(v), hi.max(v)));
    assert!(
        2 * darkest >= brightest,
        "a dark patch on the slope: {darkest} against {brightest}"
    );
    Ok(())
}

/// A stage on screen shows its quick bake first and the slow one after it; a
/// still waits for the quick one alone, and a film for the slow one alone.
#[test]
fn each_kind_of_view_gets_the_bakes_it_waits_for() {
    use crate::bounce::{BounceWait, Job};
    let frame = slope_frame();
    let budget = crate::quality::QualityBudget::of(frame.quality)
        .bounce
        .expect("this quality bounces light");
    let rays = |wait| -> Vec<u32> {
        let input = crate::bounce::stage::input(&frame, frame.draws.len(), budget)
            .expect("the frame has surfaces");
        let job = Job::start(input, wait);
        job.done.iter().map(|stage| stage.sun_points).collect()
    };
    let [quick, slow] = rays(BounceWait::Live)[..] else {
        panic!("a live view gets two");
    };
    assert!(slow > quick);
    assert_eq!(rays(BounceWait::Quick), [quick]);
    assert_eq!(rays(BounceWait::Fine), [slow]);
}
