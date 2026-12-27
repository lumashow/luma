use glam::Vec3;
use luma_crowd::library::Library;
use luma_crowd::{Cloth, Motion, Person};

use super::{fixture_surface_frame, region_mean};
use crate::frame::{Camera, DirectionalLight, FixtureCone, Frame};
use crate::gpu::Renderer;

pub(super) const SIZE: (u32, u32) = (320, 240);

pub(super) fn person(x: f32) -> Person {
    let library = Library::shipped();
    let mut clothes = [Cloth::plain(Vec3::splat(0.4)); luma_crowd::COLORS];
    clothes[1] = Cloth::plain(Vec3::splat(0.05));
    Person {
        position: Vec3::new(x, 0.0, 0.0),
        heading: 0.0,
        scale: 1.0,
        body: 0,
        clothes,
        dance: Motion {
            clip: library.clip("bob_m1").expect("shipped"),
            beat: 0.0,
            mirrored: false,
        },
        next: None,
        limbs: None,
        holds: None,
        size: 1.0,
        bpm: 120.0,
    }
}

/// A dark stage floor with `count` lamps close together in front of the
/// origin, that share one lamp's light.
pub(super) fn stage(count: usize) -> Frame {
    let mut frame = fixture_surface_frame(1);
    let lamp = frame.fixture_cones[0].clone();
    frame.ambient = Vec3::ZERO;
    frame.geometry_shadows = true;
    frame.fixture_cones = (0..count)
        .map(|i| {
            let position = Vec3::new((i % 8) as f32 * 0.02, -3.0, 2.6 + (i / 8) as f32 * 0.02);
            FixtureCone {
                position,
                direction: (Vec3::new(0.0, 0.0, 0.9) - position).normalize(),
                range: 12.0,
                cos_beam: 0.93,
                cos_field: 0.8,
                intensity: 0.5 / count as f32,
                ..lamp.clone()
            }
        })
        .collect();
    frame.camera = Camera {
        eye: Vec3::new(3.2, -3.0, 4.0),
        target: Vec3::new(0.0, 1.0, 0.4),
        fov_y_deg: 45.0,
    };
    frame
}

/// Mean brightness in a square of the picture round a point of the world.
fn round(frame: &Frame, pixels: &[u8], at: Vec3) -> f64 {
    let camera = &frame.camera;
    let forward = (camera.target - camera.eye).normalize();
    let right = forward.cross(Vec3::Z).normalize();
    let to = at - camera.eye;
    let scale = SIZE.1 as f32 / (2.0 * (camera.fov_y_deg.to_radians() * 0.5).tan());
    let x = SIZE.0 as f32 / 2.0 + to.dot(right) / to.dot(forward) * scale;
    let y = SIZE.1 as f32 / 2.0 - to.dot(right.cross(forward)) / to.dot(forward) * scale;
    let (x, y) = (x as usize, y as usize);
    region_mean(pixels, SIZE.0 as usize, x - 3..x + 3, y - 3..y + 3)
}

/// Where the lamp's light through a chest at the origin would land.
const BEHIND: Vec3 = Vec3::new(0.0, 2.2, 0.0);

#[test]
fn a_person_shades_the_floor_behind_them() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let mut frame = stage(1);
    let empty = renderer.render(&frame, SIZE.0, SIZE.1, 1)?;
    frame.crowd = vec![person(0.0)];
    let shaded = renderer.render(&frame, SIZE.0, SIZE.1, 1)?;
    frame.fixture_shadows = false;
    let through = renderer.render(&frame, SIZE.0, SIZE.1, 1)?;
    let [empty, shaded, through] =
        [empty, shaded, through].map(|pixels| round(&frame, &pixels, BEHIND));
    assert!(shaded < 0.5 * empty, "{shaded} of {empty}");
    assert!(shaded < 0.5 * through, "{shaded} of {through}");
    Ok(())
}

#[test]
fn a_person_shades_the_floor_from_the_sun() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let mut frame = stage(0);
    frame.directional = Some(DirectionalLight {
        direction: Vec3::new(0.0, -1.0, 0.8).normalize(),
        radiance: Vec3::splat(3.0),
        shadow_eye: Vec3::ZERO,
        shadows: true,
        shadow_softness: 1.0,
    });
    // The first cascade holds what is near the camera, and the second this.
    let distant = Camera {
        eye: frame.camera.target + (frame.camera.eye - frame.camera.target) * 5.0,
        fov_y_deg: 10.0,
        ..frame.camera
    };
    let behind = Vec3::new(0.0, 1.0, 0.0);
    for camera in [frame.camera, distant] {
        frame.camera = camera;
        frame.crowd.clear();
        let empty = renderer.render(&frame, SIZE.0, SIZE.1, 1)?;
        frame.crowd = vec![person(0.0)];
        let shaded = renderer.render(&frame, SIZE.0, SIZE.1, 1)?;
        let [empty, shaded] = [empty, shaded].map(|pixels| round(&frame, &pixels, behind));
        assert!(shaded < 0.6 * empty, "{shaded} of {empty}");
    }
    Ok(())
}

/// In a live view a map waits its turn, and gets it.
#[test]
fn a_shadow_goes_with_the_person_it_is_of() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let mut frame = stage(40);
    frame.crowd = vec![person(0.0)];
    let mut settled = |frame: &Frame| -> anyhow::Result<Vec<u8>> {
        for _ in 0..7 {
            renderer.render_next(frame, SIZE.0, SIZE.1, 1)?;
        }
        renderer.render_next(frame, SIZE.0, SIZE.1, 1)
    };
    let before = settled(&frame)?;
    frame.crowd = vec![person(1.2)];
    let after = settled(&frame)?;
    frame.crowd.clear();
    let gone = settled(&frame)?;
    let [before, after, gone] = [before, after, gone].map(|pixels| round(&frame, &pixels, BEHIND));
    assert!(before < 0.6 * after, "{before} then {after}");
    assert!((after - gone).abs() < 0.1 * gone, "{after} then {gone}");
    Ok(())
}

/// A person keeps the few cones that matter most and sums the others: the
/// same light split into many cones must not look like another light.
/// A lamp behind a head lights the edge of its hair, through the hair: fair
/// hair glows and black hair stops it.
#[test]
fn light_from_behind_comes_through_fair_hair() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let mut frame = stage(1);
    let head = Vec3::new(0.0, 0.0, 1.7);
    let lamp = &mut frame.fixture_cones[0];
    lamp.position = Vec3::new(0.0, 3.0, 3.2);
    lamp.direction = (head - lamp.position).normalize();
    frame.camera = Camera {
        eye: Vec3::new(0.0, -2.5, 1.7),
        target: head,
        fov_y_deg: 14.0,
    };
    let mut lit = |hair: f32| -> anyhow::Result<f64> {
        let mut worn = person(0.0);
        worn.clothes[1] = Cloth::plain(Vec3::splat(hair));
        frame.crowd = vec![worn];
        frame.fixture_cones[0].intensity = 4.0;
        let lit = renderer.render(&frame, SIZE.0, SIZE.1, 1)?;
        frame.fixture_cones[0].intensity = 0.0;
        let dark = renderer.render(&frame, SIZE.0, SIZE.1, 1)?;
        let mean = |pixels: &[u8]| region_mean(pixels, SIZE.0 as usize, 60..260, 10..230);
        Ok(mean(&lit) - mean(&dark))
    };
    let (fair, black) = (lit(0.5)?, lit(0.005)?);
    assert!(fair > black + 0.5, "fair {fair}, black {black}");
    Ok(())
}

#[test]
fn many_lamps_light_a_person_as_one_does() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let chest = Vec3::new(0.0, -0.1, 1.25);
    let mut lit = |count: usize| -> anyhow::Result<f64> {
        let mut frame = stage(count);
        frame.crowd = vec![person(0.0)];
        let pixels = renderer.render(&frame, SIZE.0, SIZE.1, 1)?;
        Ok(round(&frame, &pixels, chest))
    };
    let (one, many) = (lit(1)?, lit(32)?);
    assert!(one > 20.0, "the lamp lights them: {one}");
    assert!(
        (one - many).abs() < 0.15 * one,
        "{one} from one, {many} from many"
    );
    Ok(())
}

#[test]
fn lamps_all_but_out_light_nobody() -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    // More than anyone keeps for themselves, so that some light is left over
    // to come from all round.
    let mut frame = stage(8);
    for lamp in &mut frame.fixture_cones {
        lamp.intensity = 1e-22;
    }
    frame.crowd = vec![person(0.0)];
    let pixels = renderer.render(&frame, SIZE.0, SIZE.1, 1)?;
    let brightest = pixels
        .chunks_exact(4)
        .flat_map(|pixel| &pixel[..3])
        .max()
        .expect("a picture has pixels");
    assert!(
        *brightest < 40,
        "somebody shines at {brightest} in the dark"
    );
    Ok(())
}

#[test]
fn somebody_plays_from_behind_the_gear() {
    use crate::scene_desc::{Geometry, Piece};
    let piece = |kind: &str, x: f32, turned: f32| Piece {
        id: kind.into(),
        geometry: Geometry::MissingFixture {},
        kind: kind.into(),
        pos: [x, 0.0, 1.0],
        rot: [0.0, 0.0, turned],
        scale: 1.0,
    };
    let frame = stage(1);
    let half = std::f32::consts::PI;
    // One person plays a whole row of units, and turns with it.
    let row = |turned: f32| {
        let units = [("cdj", -0.4), ("mixer", 0.0), ("cdj", 0.4)];
        let decks = frame.decks(&units.map(|(kind, x)| piece(kind, x, turned)));
        assert_eq!(decks.len(), 1);
        decks[0]
    };
    let (one, other) = (row(0.0), row(half));
    assert!(one.at.distance(-other.at) < 1e-3, "{one:?} {other:?}");
    let faces = |heading: f32| Vec3::new(heading.sin(), -heading.cos(), 0.0);
    for decks in [one, other] {
        // The gear is in front of them.
        assert!(faces(decks.heading).dot(-decks.at) > 0.3, "{decks:?}");
    }
    let apart = [piece("dj_booth", 0.0, 0.0), piece("dj_booth", 8.0, 0.0)];
    assert_eq!(frame.decks(&apart).len(), 2);
    // Gear added to a booth brings nobody else.
    let more = [piece("dj_booth", 0.0, 0.0), piece("cdj", 0.6, half)];
    assert_eq!(frame.decks(&more).len(), 1);
    assert!(frame.decks(&[piece("speaker", 0.0, 0.0)]).is_empty());
}
