//! The camera stays spherical (see [`crate::camera`]). Every verb here moves
//! the eye and the target together and hands the pose back through
//! [`Camera::looking_from`], or slides the target along the view with the
//! angles untouched — so no verb stores a position beside the angles.
//!
//! # Why the pivot is picked, and why from an area
//!
//! An orbit about the rig's centre turns the camera about a point the operator
//! is usually not looking at, and a zoom that scales the distance to it slows
//! to nothing as it arrives. So a drag or a wheel step first asks what is under
//! the pointer ([`area_pick`]) and turns or zooms about that. A truss is mostly
//! air, and a single ray through a gap finds the floor metres behind it; a
//! small disc of rays finds the truss the pointer is visibly on.

use glam::{Quat, Vec2, Vec3};

use crate::bvh::Ray;
use crate::camera::{Camera, MIN_EYE_Z};
use crate::framing::{Framing, Viewfinder};

/// Radius of the pointer's pick area, in logical pixels.
pub const PICK_RADIUS_PX: f32 = 12.0;

/// A pick further than this multiple of the current pivot distance does not
/// size the zoom step, and floor that far, and further than the rig is wide,
/// is no pivot. See [`Camera::zoom_toward`] and [`Camera::pivot`].
pub const JUMP_LIMIT: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    /// Truss, fixtures and the other pieces of the rig: what the operator
    /// inspects.
    Rig,
    /// The floor, a deck, the ground: what the rig stands on.
    Floor,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceHit {
    pub point: Vec3,
    /// From the ray's origin, in metres.
    pub distance: f32,
    pub surface: Surface,
}

/// The outer ring's spacing is about six pixels, finer than a truss chord at
/// any distance the operator zooms from.
pub fn pick_offsets() -> impl Iterator<Item = Vec2> {
    let ring = |count: u32, radius: f32| {
        (0..count).map(move |i| {
            let angle = std::f32::consts::TAU * i as f32 / count as f32;
            Vec2::new(angle.cos(), angle.sin()) * radius
        })
    };
    std::iter::once(Vec2::ZERO)
        .chain(ring(8, PICK_RADIUS_PX * 0.5))
        .chain(ring(12, PICK_RADIUS_PX))
}

/// The rig wins: the nearest rig hit anywhere in the area is the pivot, even
/// where the pointer's own ray went through a gap to the floor. The floor is
/// the pivot only when no ray met the rig. `None` when nothing was hit.
pub fn area_pick(
    rays: impl IntoIterator<Item = Ray>,
    mut cast: impl FnMut(Ray) -> Option<SurfaceHit>,
) -> Option<SurfaceHit> {
    let (mut rig, mut floor) = (None::<SurfaceHit>, None::<SurfaceHit>);
    for hit in rays.into_iter().filter_map(&mut cast) {
        let best = match hit.surface {
            Surface::Rig => &mut rig,
            Surface::Floor => &mut floor,
        };
        if best.is_none_or(|best| hit.distance < best.distance) {
            *best = Some(hit);
        }
    }
    rig.or(floor)
}

#[must_use]
pub fn ground_hit(ray: Ray, ground_z: f32) -> Option<SurfaceHit> {
    if ray.dir.z >= -1e-6 || ray.origin.z < ground_z {
        return None;
    }
    let distance = (ground_z - ray.origin.z) / ray.dir.z;
    Some(SurfaceHit {
        point: ray.at(distance),
        distance,
        surface: Surface::Floor,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoomLimits {
    /// Closest the eye comes to a pivot before it dollies through instead.
    pub near: f32,
    /// Furthest the eye may back away from a pivot.
    pub far: f32,
    /// Smallest distance a step is sized from, so a step never shrinks to
    /// nothing at a surface.
    pub reach: f32,
    /// Floor the eye stays above, by [`MIN_EYE_Z`].
    pub floor_z: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FlyKeys {
    pub forward: bool,
    pub back: bool,
    pub left: bool,
    pub right: bool,
    pub down: bool,
    pub up: bool,
    pub fast: bool,
}

impl FlyKeys {
    /// Speed multiple while Shift is held.
    pub const FAST: f32 = 3.0;

    pub fn set(&mut self, key: &str, down: bool) -> bool {
        let slot = match key {
            "w" => &mut self.forward,
            "s" => &mut self.back,
            "a" => &mut self.left,
            "d" => &mut self.right,
            "q" => &mut self.down,
            "e" => &mut self.up,
            _ => return false,
        };
        *slot = down;
        true
    }

    #[must_use]
    pub fn moving(self) -> bool {
        self.forward || self.back || self.left || self.right || self.down || self.up
    }
}

/// Fly speed at the default multiple, in metres per second, after the keys
/// have been held for `held` seconds.
///
/// A fixed pace that grows the longer the fly keeps moving, as Unity's scene
/// view flies: slow enough at the start to place the eye, and fast enough a
/// few seconds in to cross a hall. It does not follow the rig's size, which
/// made the same keys crawl in a small venue.
#[must_use]
pub fn fly_speed(held: f32) -> f32 {
    /// The pace a fly starts at, in metres per second.
    const START: f32 = 4.0;
    /// How much faster the fly is after each second of moving.
    const GROWTH: f32 = 1.8;
    /// The most the hold multiplies the starting pace by.
    const MOST: f32 = 10.0;
    START * GROWTH.powf(held.max(0.0)).min(MOST)
}

impl Camera {
    #[must_use]
    pub fn forward(&self) -> Vec3 {
        (self.target - self.position()).normalize_or(Vec3::NEG_Z)
    }

    /// The ray through a pixel of a `viewport`-sized pane, `at` measured from
    /// its top-left corner.
    #[must_use]
    pub fn pixel_ray(&self, at: Vec2, viewport: Vec2) -> Ray {
        let ndc = Vec2::new(
            at.x / viewport.x.max(1.0) * 2.0 - 1.0,
            1.0 - at.y / viewport.y.max(1.0) * 2.0,
        );
        self.ray(ndc, viewport.x / viewport.y.max(1.0))
    }

    /// The point an orbit turns about and a pan holds under the pointer, given
    /// the pointer's `ray` and what [`area_pick`] found along it.
    ///
    /// Any part of the rig is one, however far. Floor more than
    /// [`JUMP_LIMIT`] times the current distance away is not: near the horizon
    /// it is hundreds of metres off, and a small drag about it throws the rig
    /// out of view. There, and where nothing was hit, the pivot is on the ray
    /// at the current distance.
    ///
    /// The distance counts as no less than the radius of `framing`, the rig:
    /// zoomed in on a lamp it is a metre, and the floor the rig stands on is
    /// still within reach.
    #[must_use]
    pub fn pivot(&self, ray: Ray, hit: Option<SurfaceHit>, framing: &Framing) -> Vec3 {
        let eye = self.position();
        let reach = JUMP_LIMIT * self.radius.max(framing.radius());
        match hit {
            Some(hit) if hit.surface == Surface::Rig || hit.point.distance(eye) <= reach => {
                hit.point
            }
            _ => eye + ray.dir * self.radius,
        }
    }

    /// Slide the eye and the target together so the point `depth` metres ahead
    /// follows a pointer that moved `delta`, in heights of the pane. The eye
    /// stays above the floor.
    pub fn pan(&mut self, delta: Vec2, depth: f32, floor_z: f32) {
        let forward = self.forward();
        let right = forward.cross(Vec3::Z).normalize_or(Vec3::X);
        let up = right.cross(forward);
        let extent = 2.0 * depth * (self.fov_y_deg.to_radians() / 2.0).tan();
        let travel = (right * -delta.x + up * delta.y) * extent;
        self.target += above_floor(self.position(), travel, floor_z);
    }

    /// This camera moved, not turned, so `subject` fills `view`. Where that
    /// would put the eye under the floor — looking up at something low — it
    /// looks up only as far as the floor allows.
    #[must_use]
    pub fn framed(&self, subject: &Framing, floor_z: f32, view: &Viewfinder) -> Camera {
        let fit = |direction: Vec3| subject.fit(subject.target(), direction, view);
        let mut fitted = fit(-self.forward());
        // How far the floor allows depends on the distance, and the distance
        // on the direction. Each refit moves both less than the one before.
        for _ in 0..8 {
            let raised = fitted.above_floor(floor_z);
            if raised == fitted {
                break;
            }
            fitted = fit(-raised.forward());
        }
        fitted.above_floor(floor_z)
    }

    /// Turn the eye and the target together about `pivot`: `azimuth` about
    /// world +Z and `polar` down from it, the orbit's own angle deltas.
    ///
    /// A rigid turn, so the pivot stays where it is on screen. About the
    /// target it is the plain spherical orbit; about the eye it turns the
    /// camera in place. The view's polar keeps
    /// [`Framing::clamp_orbit_polar`], measured about the pivot, so the eye
    /// stays off the pole and above the floor.
    pub fn orbit_about(&mut self, pivot: Vec3, azimuth: f32, polar: f32, framing: &Framing) {
        let (eye, target) = (self.position(), self.target);
        let polar_now = (eye - target)
            .normalize_or(Vec3::Z)
            .z
            .clamp(-1.0, 1.0)
            .acos();
        let wanted = framing.clamp_orbit_polar(polar_now + polar, pivot.z, eye.distance(pivot));
        let spin = Quat::from_rotation_z(azimuth);
        // Tilting about the horizontal axis square to the view's plane moves
        // the view's polar by exactly the angle, and keeps the horizon level.
        let axis = Vec3::Z.cross(spin * (eye - target)).normalize_or(Vec3::X);
        let turn = Quat::from_axis_angle(axis, wanted - polar_now) * spin;
        let (fov_y_deg, znear) = (self.fov_y_deg, self.znear);
        *self = Camera {
            fov_y_deg,
            znear,
            ..Camera::looking_from(
                pivot + turn * (eye - pivot),
                pivot + turn * (target - pivot),
                fov_y_deg,
            )
        };
    }

    /// One zoom step along `ray`, the pointer's ray, towards `hit`, the
    /// point [`area_pick`] found there. `factor` below one zooms in and above
    /// one out, as the wheel's curve gives it. Returns the pivot.
    ///
    /// The step is a share of the distance to the pivot, measured from no
    /// closer than [`ZoomLimits::reach`], so it never shrinks to nothing. A
    /// hit more than [`JUMP_LIMIT`] times the current distance away — a gap
    /// in the rig, the far wall — does not size the step: the zoom keeps the
    /// current distance and only aims along the ray. So does a miss.
    ///
    /// Zooming in, the eye stops no closer than [`ZoomLimits::near`] to the
    /// pivot. A step that would pass it moves the eye and the target forward
    /// together instead, through the surface, and the next pick finds the
    /// surface behind. Zooming out stops at [`ZoomLimits::far`]. The view
    /// never turns: afterwards the target sits at the pivot's depth.
    pub fn zoom_toward(
        &mut self,
        factor: f32,
        ray: Ray,
        hit: Option<Vec3>,
        limits: &ZoomLimits,
    ) -> Vec3 {
        let eye = self.position();
        let forward = self.forward();
        let (distance, aim) = match hit {
            Some(point) if point.distance(eye) <= JUMP_LIMIT * self.radius => {
                (point.distance(eye), (point - eye).normalize_or(ray.dir))
            }
            _ => (self.radius, ray.dir),
        };
        let pivot = eye + aim * distance;
        let step = distance.max(limits.reach) * (factor - 1.0).abs();
        let travel = if factor < 1.0 {
            if distance - step < limits.near {
                // Through: the pair moves on, and the depth stays.
                let travel = above_floor(eye, forward * step, limits.floor_z);
                self.target += travel;
                return pivot;
            }
            aim * step
        } else {
            -aim * step.min((limits.far - distance).max(0.0))
        };
        let eye = eye + above_floor(eye, travel, limits.floor_z);
        self.radius = (pivot - eye).dot(forward).max(limits.near);
        self.target = eye + forward * self.radius;
        pivot
    }

    /// One frame of a fly: move the eye and the target together, `speed`
    /// metres per second for `dt` seconds along the held keys. Forward is the
    /// view, right is level, and up is world +Z.
    pub fn fly(&mut self, keys: FlyKeys, speed: f32, dt: f32, floor_z: f32) {
        if !keys.moving() {
            return;
        }
        let axis = |plus: bool, minus: bool| f32::from(u8::from(plus)) - f32::from(u8::from(minus));
        let forward = self.forward();
        let right = forward.cross(Vec3::Z).normalize_or(Vec3::X);
        let direction = (forward * axis(keys.forward, keys.back)
            + right * axis(keys.right, keys.left)
            + Vec3::Z * axis(keys.up, keys.down))
        .normalize_or_zero();
        let fast = if keys.fast { FlyKeys::FAST } else { 1.0 };
        self.target += above_floor(self.position(), direction * speed * fast * dt, floor_z);
    }

    pub fn refocus(&mut self, distance: f32) {
        let eye = self.position();
        self.radius = distance;
        self.target = eye + self.forward() * distance;
    }
}

/// `travel` from `eye`, with its fall cut so the eye ends no lower than
/// [`MIN_EYE_Z`] above `floor_z`. Only the height is cut: a move that meets
/// the floor slides along it rather than stopping dead, which scaling the
/// whole move did to anything aimed even slightly down. Rising is never cut,
/// and an eye already below the limit is not lifted.
fn above_floor(eye: Vec3, travel: Vec3, floor_z: f32) -> Vec3 {
    let lowest = (floor_z + MIN_EYE_Z).min(eye.z);
    Vec3::new(travel.x, travel.y, travel.z.max(lowest - eye.z))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aabb::Aabb;
    use crate::bvh::TriMesh;

    fn cube(bounds: Aabb) -> TriMesh {
        let (lo, hi) = (bounds.min, bounds.max);
        let v = |x: bool, y: bool, z: bool| {
            Vec3::new(
                if x { hi.x } else { lo.x },
                if y { hi.y } else { lo.y },
                if z { hi.z } else { lo.z },
            )
        };
        let positions = (0..8)
            .map(|i| v(i & 1 != 0, i & 2 != 0, i & 4 != 0))
            .collect();
        let quads = [
            [0, 1, 3, 2],
            [4, 6, 7, 5],
            [0, 4, 5, 1],
            [2, 3, 7, 6],
            [0, 2, 6, 4],
            [1, 5, 7, 3],
        ];
        let triangles = quads
            .iter()
            .flat_map(|[a, b, c, d]| [[*a, *b, *c], [*a, *c, *d]])
            .collect();
        TriMesh::new(positions, triangles)
    }

    fn limits() -> ZoomLimits {
        ZoomLimits {
            near: Camera::MIN_RADIUS,
            far: 60.0,
            reach: 1.0,
            floor_z: 0.0,
        }
    }

    fn at(eye: Vec3, target: Vec3) -> Camera {
        Camera::looking_from(eye, target, 50.0)
    }

    const VIEWPORT: Vec2 = Vec2::new(800.0, 600.0);

    #[test]
    fn the_area_pick_prefers_the_rig_over_the_floor_through_a_gap() {
        let chords = [
            cube(Aabb::new(
                Vec3::new(-3.0, -0.15, 3.9),
                Vec3::new(3.0, -0.1, 4.0),
            )),
            cube(Aabb::new(
                Vec3::new(-3.0, 0.1, 3.9),
                Vec3::new(3.0, 0.15, 4.0),
            )),
        ];
        let camera = at(Vec3::new(0.0, 0.0, 12.0), Vec3::new(0.0, 0.0, 4.0));
        let cast = |ray: Ray| {
            let rig = chords
                .iter()
                .filter_map(|chord| chord.raycast(ray))
                .map(|hit| SurfaceHit {
                    point: hit.point,
                    distance: hit.t,
                    surface: Surface::Rig,
                })
                .min_by(|a, b| a.distance.total_cmp(&b.distance));
            let ground = ground_hit(ray, 0.0);
            [rig, ground]
                .into_iter()
                .flatten()
                .min_by(|a, b| a.distance.total_cmp(&b.distance))
        };
        let centre = VIEWPORT / 2.0;
        // The control: the pointer's own ray goes through the gap.
        let alone = cast(camera.pixel_ray(centre, VIEWPORT)).unwrap();
        assert_eq!(alone.surface, Surface::Floor);

        let rays = pick_offsets().map(|offset| camera.pixel_ray(centre + offset, VIEWPORT));
        let picked = area_pick(rays, cast).unwrap();
        assert_eq!(picked.surface, Surface::Rig);
        assert!((picked.point.z - 4.0).abs() < 1e-3, "{:?}", picked.point);

        // With the pointer well away from the truss, the floor is the pivot.
        let rays =
            pick_offsets().map(|offset| camera.pixel_ray(Vec2::new(40.0, 40.0) + offset, VIEWPORT));
        let floor = area_pick(rays, cast).unwrap();
        assert_eq!(floor.surface, Surface::Floor);
        assert!(floor.point.z.abs() < 1e-3);
    }

    #[test]
    fn a_miss_is_no_pivot() {
        let rays = pick_offsets().map(|o| Ray::new(o.extend(0.0), Vec3::Z));
        assert!(area_pick(rays, |_| None).is_none());
    }

    #[test]
    fn a_far_pick_does_not_inflate_the_zoom_step() {
        let start = at(Vec3::new(0.0, -5.0, 3.0), Vec3::new(0.0, 0.0, 3.0));
        let ray = start.pixel_ray(VIEWPORT / 2.0, VIEWPORT);
        let moved = |hit| {
            let mut camera = start;
            camera.zoom_toward(0.8, ray, hit, &limits());
            camera.position().distance(start.position())
        };
        let far = moved(Some(ray.at(40.0)));
        let miss = moved(None);
        assert!((far - miss).abs() < 1e-4, "{far} vs {miss}");
        // A near hit sizes the step off itself, so it is smaller.
        assert!(moved(Some(ray.at(2.0))) < miss);
    }

    #[test]
    fn zooming_in_never_stops_and_passes_through_a_surface() {
        let wall_y = 0.0;
        let mut camera = at(Vec3::new(0.0, -6.0, 3.0), Vec3::new(0.0, 0.0, 3.0));
        let limits = limits();
        let smallest = limits.reach * (1.0 - 0.8);
        for step in 0..80 {
            let before = camera.position();
            if before.y > wall_y {
                return;
            }
            let ray = camera.pixel_ray(VIEWPORT / 2.0, VIEWPORT);
            let hit = ray.at((wall_y - ray.origin.y) / ray.dir.y);
            camera.zoom_toward(0.8, ray, Some(hit), &limits);
            let moved = camera.position().distance(before);
            assert!(moved >= smallest - 1e-4, "step {step} moved {moved}");
            assert!(camera.radius >= limits.near - 1e-4);
        }
        panic!("the eye never passed the wall: {:?}", camera.position());
    }

    #[test]
    fn zooming_out_stops_at_the_far_limit() {
        let mut camera = at(Vec3::new(0.0, -5.0, 3.0), Vec3::new(0.0, 0.0, 3.0));
        for _ in 0..200 {
            let ray = camera.pixel_ray(VIEWPORT / 2.0, VIEWPORT);
            camera.zoom_toward(1.25, ray, None, &limits());
        }
        assert!(camera.radius <= limits().far + 1e-3, "{}", camera.radius);
        assert!(camera.radius > limits().far * 0.9, "{}", camera.radius);
    }

    #[test]
    fn zooming_at_the_floor_keeps_the_eye_above_it() {
        let mut camera = at(Vec3::new(0.0, -2.0, 3.0), Vec3::new(0.0, 0.0, 0.0));
        for _ in 0..60 {
            let ray = camera.pixel_ray(VIEWPORT / 2.0, VIEWPORT);
            let hit = ground_hit(ray, 0.0).map(|hit| hit.point);
            camera.zoom_toward(0.8, ray, hit, &limits());
        }
        assert!(
            camera.position().z >= MIN_EYE_Z - 1e-4,
            "{:?}",
            camera.position()
        );
    }

    #[test]
    fn orbiting_about_the_target_is_the_spherical_orbit() {
        let framing = Framing::default();
        let start = at(Vec3::new(3.0, -6.0, 5.0), Vec3::new(0.5, 0.0, 1.0));
        let mut camera = start;
        camera.orbit_about(start.target, 0.3, -0.2, &framing);
        let azimuth = (camera.azimuth - (start.azimuth + 0.3)).rem_euclid(std::f32::consts::TAU);
        assert!(!(1e-4..=std::f32::consts::TAU - 1e-4).contains(&azimuth));
        assert!((camera.polar - (start.polar - 0.2)).abs() < 1e-4);
        assert!((camera.radius - start.radius).abs() < 1e-4);
        assert!(camera.target.abs_diff_eq(start.target, 1e-4));
    }

    #[test]
    fn orbiting_about_a_picked_point_keeps_it_on_screen() {
        let framing = Framing::default();
        let mut camera = at(Vec3::new(3.0, -8.0, 5.0), Vec3::new(0.0, 0.0, 1.0));
        let pivot = Vec3::new(1.5, 0.5, 4.0);
        let aspect = VIEWPORT.x / VIEWPORT.y;
        let before = camera.project(pivot, aspect);
        camera.orbit_about(pivot, 0.4, 0.15, &framing);
        let after = camera.project(pivot, aspect);
        assert!(
            before.truncate().abs_diff_eq(after.truncate(), 1e-3),
            "{before} vs {after}"
        );
    }

    #[test]
    fn a_drag_near_the_horizon_keeps_the_rig_in_reach() {
        let framing = Framing::default();
        let start = at(Vec3::new(0.0, -12.0, 3.0), Vec3::new(0.0, 0.0, 2.5));
        // Just under the horizon, where the floor is far behind the rig.
        let ray = start.pixel_ray(Vec2::new(400.0, 280.0), VIEWPORT);
        let floor = ground_hit(ray, 0.0).unwrap();
        assert!(floor.distance > 5.0 * start.radius, "{floor:?}");
        let orbited = |pivot| {
            let mut camera = start;
            camera.orbit_about(pivot, 0.5, 0.0, &framing);
            camera.position().distance(start.target)
        };
        // The control: about the floor itself the eye leaves the rig behind.
        assert!(orbited(floor.point) > 2.0 * start.radius);
        assert!(orbited(start.pivot(ray, Some(floor), &framing)) < 1.2 * start.radius);
        assert_eq!(
            start.pivot(ray, Some(floor), &framing),
            start.pivot(ray, None, &framing)
        );
    }

    #[test]
    fn a_picked_rig_is_the_pivot_at_any_distance() {
        let framing = Framing::default();
        let camera = at(Vec3::new(0.0, -5.0, 3.0), Vec3::new(0.0, -4.0, 3.0));
        let ray = camera.pixel_ray(VIEWPORT / 2.0, VIEWPORT);
        let hit = |distance, surface| SurfaceHit {
            point: ray.at(distance),
            distance,
            surface,
        };
        let truss = hit(30.0, Surface::Rig);
        assert_eq!(camera.pivot(ray, Some(truss), &framing), truss.point);
        let deck = hit(1.5, Surface::Floor);
        assert_eq!(camera.pivot(ray, Some(deck), &framing), deck.point);
    }

    #[test]
    fn a_pan_holds_the_grabbed_point_under_the_pointer() {
        let mut camera = at(Vec3::new(3.0, -8.0, 5.0), Vec3::new(0.0, 0.0, 1.0));
        let (from, to) = (Vec2::new(300.0, 200.0), Vec2::new(420.0, 330.0));
        let grabbed = camera.pixel_ray(from, VIEWPORT).at(6.0);
        let depth = (grabbed - camera.position()).dot(camera.forward());
        camera.pan((to - from) / VIEWPORT.y, depth, 0.0);
        let ndc = camera.project(grabbed, VIEWPORT.x / VIEWPORT.y);
        let now = Vec2::new(ndc.x + 1.0, 1.0 - ndc.y) / 2.0 * VIEWPORT;
        assert!(now.abs_diff_eq(to, 0.1), "{now} vs {to}");
    }

    #[test]
    fn a_pan_stops_at_the_floor() {
        let start = at(Vec3::new(0.0, -8.0, 2.0), Vec3::new(0.0, 0.0, 2.0));
        let mut camera = start;
        camera.pan(Vec2::new(0.1, -3.0), 8.0, 0.0);
        assert!((camera.position().z - MIN_EYE_Z).abs() < 1e-4);
        assert!(camera.position().x < start.position().x);
        assert!(camera.forward().abs_diff_eq(start.forward(), 1e-5));
    }

    /// From wherever the camera got lost to: every point of the subject is on
    /// screen, the eye is in the room, and the bearing is the one it had.
    #[test]
    fn framing_brings_a_lost_view_back() {
        let view = Viewfinder::new(50.0, VIEWPORT.x / VIEWPORT.y);
        let subjects = [
            Framing::of(
                [],
                [
                    Aabb::new(Vec3::new(-6.0, -1.0, 0.0), Vec3::new(6.0, 4.0, 1.0)),
                    Aabb::new(Vec3::new(-6.0, 2.0, 5.0), Vec3::new(6.0, 2.3, 5.3)),
                ],
            ),
            // A floor light.
            Framing::of(
                [],
                [Aabb::new(
                    Vec3::new(2.0, 0.0, 0.0),
                    Vec3::new(2.3, 0.3, 0.4),
                )],
            ),
        ];
        let lost = [
            at(Vec3::new(400.0, 90.0, 60.0), Vec3::new(900.0, 90.0, 70.0)),
            at(Vec3::new(0.0, 0.5, 0.3), Vec3::new(0.0, 5.0, 8.0)),
            at(Vec3::new(1.0, 2.0, -40.0), Vec3::new(1.0, 2.5, -30.0)),
            at(Vec3::new(0.0, 0.1, 300.0), Vec3::ZERO),
        ];
        for subject in &subjects {
            for camera in lost {
                let found = camera.framed(subject, 0.0, &view);
                assert!(found.position().z >= MIN_EYE_Z - 1e-4, "{found:?}");
                for point in subject.points() {
                    let ndc = found.project(point, view.aspect);
                    assert!(
                        ndc.x.abs() <= 1.0 && ndc.y.abs() <= 1.0 && ndc.z > 0.0,
                        "{point:?} is at {ndc:?} from {found:?}"
                    );
                }
                let again = found.framed(subject, 0.0, &view);
                assert!(
                    again.position().abs_diff_eq(found.position(), 1e-3),
                    "framing twice moved the eye: {found:?} then {again:?}"
                );
                let bearing = |camera: &Camera| camera.forward().truncate().normalize();
                assert!(bearing(&found).abs_diff_eq(bearing(&camera), 1e-3));
            }
        }
    }

    #[test]
    fn fly_moves_along_the_held_keys() {
        let start = at(Vec3::new(0.0, -5.0, 2.0), Vec3::new(0.0, 0.0, 2.0));
        let flown = |keys: FlyKeys| {
            let mut camera = start;
            camera.fly(keys, 2.0, 0.5, 0.0);
            // The view never turns.
            assert!(camera.forward().abs_diff_eq(start.forward(), 1e-5));
            camera.position() - start.position()
        };
        let keys = |set: &[&str]| {
            let mut keys = FlyKeys::default();
            for key in set {
                assert!(keys.set(key, true));
            }
            keys
        };
        assert!(flown(keys(&["w"])).abs_diff_eq(start.forward(), 1e-4));
        assert!(flown(keys(&["s"])).abs_diff_eq(-start.forward(), 1e-4));
        assert!(flown(keys(&["d"])).abs_diff_eq(Vec3::X, 1e-4));
        assert!(flown(keys(&["a"])).abs_diff_eq(Vec3::NEG_X, 1e-4));
        assert!(flown(keys(&["e"])).abs_diff_eq(Vec3::Z, 1e-4));
        // Diagonals are not faster than one key.
        assert!((flown(keys(&["w", "d"])).length() - 1.0).abs() < 1e-4);
        let fast = FlyKeys {
            fast: true,
            ..keys(&["w"])
        };
        assert!((flown(fast).length() - FlyKeys::FAST).abs() < 1e-4);
        assert_eq!(flown(FlyKeys::default()), Vec3::ZERO);
        // Down stops at the floor.
        let mut camera = start;
        camera.fly(keys(&["q"]), 10.0, 1.0, 0.0);
        assert!((camera.position().z - MIN_EYE_Z).abs() < 1e-4);
        // At the floor, a move aimed down slides along it rather than
        // sticking: the level part of the step survives the cut.
        let before = camera.position();
        let mut camera = Camera::looking_from(before, before + Vec3::new(1.0, 0.0, -1.0), 50.0);
        camera.fly(keys(&["w"]), 10.0, 1.0, 0.0);
        let slid = camera.position() - before;
        assert!(
            slid.z.abs() < 1e-4,
            "the eye stays on the floor limit: {slid:?}"
        );
        assert!(
            slid.x > 5.0,
            "the eye slides forward along the floor: {slid:?}"
        );
        assert!(!FlyKeys::default().set("x", true));
    }

    #[test]
    fn look_and_strafe_together_keep_the_eye_on_an_even_path() {
        let framing = Framing::default();
        let mut camera = at(Vec3::new(0.0, -5.0, 2.0), Vec3::new(0.0, 0.0, 2.0));
        let mut keys = FlyKeys::default();
        keys.set("d", true);
        let (speed, dt) = (2.0, 1.0 / 60.0);
        for frame in 0..120 {
            let eye = camera.position();
            camera.orbit_about(eye, 0.01, 0.002 * ((frame % 7) as f32 - 3.0), &framing);
            assert!(
                camera.position().abs_diff_eq(eye, 1e-4),
                "frame {frame}: a look moved the eye {:?} -> {:?}",
                eye,
                camera.position()
            );
            camera.fly(keys, speed, dt, 0.0);
            let step = camera.position().distance(eye);
            assert!(
                (step - speed * dt).abs() < 1e-4,
                "frame {frame}: step {step}"
            );
        }
    }

    #[test]
    fn looking_turns_the_camera_in_place() {
        let framing = Framing::default();
        let mut camera = at(Vec3::new(0.0, -5.0, 2.0), Vec3::new(0.0, 0.0, 2.0));
        let eye = camera.position();
        camera.orbit_about(eye, 0.5, 0.2, &framing);
        assert!(camera.position().abs_diff_eq(eye, 1e-4));
        camera.refocus(7.0);
        assert!(camera.position().abs_diff_eq(eye, 1e-4));
        assert!((camera.target.distance(eye) - 7.0).abs() < 1e-4);
    }
}
