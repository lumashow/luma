use std::path::{Path, PathBuf};

use glam::Vec3;
use luma_render::frame::Camera;
use luma_render::laser::{LaserPoint, LaserScan};
use luma_render::scene_desc::Quality;
use luma_render::{assets::Library, build_frame, Catalogue, Renderer};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| {
        args.iter()
            .find_map(|a| a.strip_prefix(&format!("--{name}=")))
    };
    let mut positional = args.iter().filter(|a| !a.starts_with("--"));
    let (Some(snapshot), Some(out)) = (positional.next(), positional.next()) else {
        anyhow::bail!("usage: laser_lab SNAPSHOT.json OUT_DIR [--lights=off|on] [--watts=W]");
    };
    let out = PathBuf::from(out);
    std::fs::create_dir_all(&out)?;
    let catalogue = Catalogue::load(Path::new(snapshot))?;
    let mut scene = catalogue
        .scenes
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no scene"))?;
    scene.editing = true;
    let render = &mut scene.render;
    (render.haze.steps, render.haze.resolution) =
        Quality::High.limit_haze(8, luma_render::LIVE_HAZE_RESOLUTION);
    if let Some(density) = flag("haze") {
        render.haze.density = density.parse()?;
    }
    render.quality = Quality::High;
    render.show_grid = false;
    render.show_gizmos = false;
    render.geometry_shadows = true;
    render.look = flag("look").map_or(
        luma_render::scene_desc::Look::STAGE,
        luma_render::scene_desc::Look::stored,
    );
    let lights_on = flag("lights") == Some("on");
    let watts: f64 = flag("watts").map_or(Ok(3.0), str::parse)?;
    let (width, height) = match flag("size") {
        Some(size) => {
            let (w, h) = size
                .split_once('x')
                .ok_or_else(|| anyhow::anyhow!("--size is WxH"))?;
            (w.parse()?, h.parse()?)
        }
        None => (960, 1280),
    };

    let time = scene.times.first().copied().unwrap_or(0.0);
    let mut library = Library::new(luma_scene::meshes_root());
    let base = build_frame(&scene, &catalogue.definitions, time, &mut library)?;
    let (lo, hi) = base.fixture_cones.iter().fold(
        (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
        |(lo, hi), cone| (lo.min(cone.position), hi.max(cone.position)),
    );
    println!(
        "camera {:?} -> {:?}; fixtures {lo:?} .. {hi:?}; haze {} in {:?}",
        base.camera.eye, base.camera.target, base.haze_density, base.haze_bounds
    );
    // The house is the side the snapshot's camera looks from.
    let (lo, hi) = if lo.x > hi.x {
        let t = base.camera.target;
        (t - Vec3::new(6.0, 1.0, t.z), t + Vec3::new(6.0, 1.0, 4.0))
    } else {
        (lo, hi)
    };
    let centre = (lo + hi) * 0.5;
    let toward_house = {
        let d = base.camera.eye - centre;
        Vec3::new(d.x, d.y, 0.0).normalize()
    };
    let across = Vec3::Z.cross(toward_house).normalize();
    let width_m = (hi - lo).dot(across).abs().max(6.0);
    let deck = lo.z.max(0.0) + 1.5;
    let projectors: Vec<Vec3> = (0..4)
        .map(|i| {
            let t = i as f32 / 3.0 - 0.5;
            centre + across * (t * width_m * 0.8) + toward_house * 2.0 - Vec3::Z * centre.z
                + Vec3::Z * deck
        })
        .collect();

    let views = [
        ("front", base.camera.eye, centre),
        (
            "side",
            centre + toward_house * 12.0 + across * 22.0 + Vec3::Z * 2.0,
            centre + toward_house * 12.0 + Vec3::Z * 6.0,
        ),
        (
            "behind",
            centre + toward_house * 0.5 + Vec3::Z * (deck + 0.5) + across * 3.0,
            centre + toward_house * 20.0 + Vec3::Z * 6.0,
        ),
        (
            "audience",
            centre + toward_house * 10.0 + Vec3::Z * 3.5 - Vec3::Z * centre.z,
            centre - Vec3::Z * centre.z + Vec3::Z * 6.0,
        ),
    ];

    let green = green_light(watts);
    let mut renderer = Renderer::new_profiled()?;
    let mut pixels = Vec::new();
    for (name, eye, target) in views {
        let mut frame = build_frame(&scene, &catalogue.definitions, time, &mut library)?;
        if !lights_on {
            frame.fixture_cones.clear();
        }
        frame.camera = Camera {
            eye,
            target,
            fov_y_deg: base.camera.fov_y_deg,
        };
        frame.lasers = projectors
            .iter()
            .map(|&origin| fan(origin, toward_house, across, green))
            .collect();
        for i in 0..90 {
            frame.time = i as f32 / 60.0;
            if i == 89 {
                renderer.profile_live_into(
                    &frame,
                    width,
                    height,
                    luma_render::LIVE_SUBFRAMES,
                    &mut pixels,
                )?;
            } else {
                renderer.profile_live_frame(&frame, width, height, luma_render::LIVE_SUBFRAMES)?;
            }
        }
        let path = out.join(format!("{name}.png"));
        luma_render::image_out::write(&path, &pixels, width, height)?;
        println!("wrote {}", path.display());
    }
    Ok(())
}

/// Linear sRGB whose luminance is lumens (`laser::Settings::light`).
fn green_light(watts: f64) -> [Vec3; 3] {
    use luma_scene::spectrum::{observer, PEAK_LUMENS_PER_WATT, XYZ_TO_SRGB};
    let xyz = observer(520.0).map(|c| c * watts * PEAK_LUMENS_PER_WATT);
    let srgb: [f64; 3] =
        std::array::from_fn(|row| (0..3).map(|k| XYZ_TO_SRGB[row][k] * xyz[k]).sum());
    let green = Vec3::new(srgb[0] as f32, srgb[1] as f32, srgb[2] as f32);
    [Vec3::ZERO, green, Vec3::ZERO]
}

fn fan(origin: Vec3, forward: Vec3, right: Vec3, light: [Vec3; 3]) -> LaserScan {
    let up = forward.cross(right).normalize();
    let mut points = Vec::new();
    for beam in 0..8 {
        let x = beam as f32 / 7.0 * 1.6 - 0.8;
        points.extend(std::iter::repeat_n(
            LaserPoint {
                x,
                y: 0.6,
                rgb: [0.0; 3],
            },
            12,
        ));
        points.extend(std::iter::repeat_n(
            LaserPoint {
                x,
                y: 0.6,
                rgb: [0.0, 1.0, 0.0],
            },
            100,
        ));
    }
    LaserScan {
        origin,
        forward,
        right,
        up,
        half_angle: 30.0,
        light,
        beam_m: 0.004,
        divergence: 0.0012,
        window: glam::Vec2::new(0.1, 0.04),
        rate: 30_000.0,
        points,
        phase: 0.0,
    }
}
