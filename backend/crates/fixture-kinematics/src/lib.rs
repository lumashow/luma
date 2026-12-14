//! [`rig_position`] takes no [`Articulation`] *by construction*, so no caller
//! downstream of it can accidentally make pattern space depend on where a head
//! happens to be pointing this frame.
//!
//! # Space
//!
//! Everything here is the stored data space: **Z-up, right-handed, metres**,
//! `+X` stage right, `+Y` upstage/back, `+Z` up.
//!
//! # Rest is the mount normal
//!
//! There is no per-fixture-type rest axis — a moving head, a par and an LED bar
//! with the same mount all rest the same way, and a fixture that must point
//! elsewhere says so with its mount, not with its class.
//!
//! The renderer works in a three.js-derived Y-up space that reaches data space
//! through `S = swap(Y, Z)`, and `det(S) = -1`. That mirror is why the rotation
//! signs below look asymmetric: conjugating a rotation by a reflection negates
//! its angle, and swapping two axes also swaps which stored Euler term drives
//! which axis. It is not a fudge factor.
//!
//! Pan negates in data space for the mirror reason above.

#![warn(clippy::pedantic)]
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

use glam::{DMat3, Mat3, Vec3};

/// Public because a caller that needs "which way would this fixture point if it
/// were parked" should read it from here rather than re-deriving a sign.
pub const REST_AXIS: Vec3 = Vec3::NEG_Z;

/// This is *not* the renderer's `ModelKind` (which picks a mesh) and not a definition's
/// `Type` string (which is free text). When the defaults here are switched on,
/// the mapping from a definition to a class must be written once, in this crate,
/// and `ModelKind` lowered onto it — not a third classifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FixtureClass {
    Panel,
    Wash,
    Beam,
    Spot,
    Profile,
}

impl FixtureClass {
    /// Measured distance, in metres, from the head's pivot down to the front of
    /// the lens.
    #[must_use]
    pub fn aperture_depth_m(self) -> f32 {
        match self {
            Self::Panel => 0.06,
            Self::Wash => 0.10,
            Self::Beam => 0.20,
            Self::Spot => 0.27,
            Self::Profile => 0.31,
        }
    }
}

/// A "cell" is one addressable emitter — a head of a moving fixture (usually
/// exactly one), or one pixel of a bar or matrix. Cell offsets are in the
/// fixture's own frame, metres, and are measured from the aperture, which is
/// why a bar's pixels are a flat grid regardless of how the bar is hung.
///
/// Fields are private: a `FixtureGeometry` always has at least one cell, and
/// callers index it with a plain `usize` that can never be out of range.
#[derive(Debug, Clone, PartialEq)]
pub struct FixtureGeometry {
    pivot_offset: Vec3,
    aperture_offset: Vec3,
    cells: Vec<Vec3>,
}

impl FixtureGeometry {
    /// Geometry for a definition that carries no pivot or aperture data — one
    /// that describes a housing, a pixel layout and a lens angle
    /// but never where inside the housing the light leaves from. A library
    /// (`lib:`) fixture uses it too, with its built cells: those are measured
    /// from the pivot, which is the mount origin, and sit on the emitters, so
    /// neither offset applies.
    ///
    /// Both offsets are zero, which reproduces today's behaviour.
    ///
    /// A fixture with no addressable emitter is not a thing, and returning a `Result`
    /// here would push a `?` into every call site for a case that cannot happen.
    #[must_use]
    pub fn unauthored(cells: Vec<Vec3>) -> Self {
        Self {
            pivot_offset: Vec3::ZERO,
            aperture_offset: Vec3::ZERO,
            cells: Self::at_least_one(cells),
        }
    }

    /// See [`FixtureClass::aperture_depth_m`] for why nothing calls this yet.
    #[must_use]
    pub fn from_class(class: FixtureClass, cells: Vec<Vec3>) -> Self {
        Self {
            pivot_offset: Vec3::ZERO,
            aperture_offset: REST_AXIS * class.aperture_depth_m(),
            cells: Self::at_least_one(cells),
        }
    }

    /// The seam for imported geometry (GDTF `Position` matrices, if that import
    /// is ever written); nothing in a plain definition can fill it in.
    #[must_use]
    pub fn with_pivot_offset(mut self, offset: Vec3) -> Self {
        self.pivot_offset = offset;
        self
    }

    #[must_use]
    pub fn cell_count(&self) -> usize {
        self.cells.len()
    }

    fn at_least_one(cells: Vec<Vec3>) -> Vec<Vec3> {
        if cells.is_empty() {
            vec![Vec3::ZERO]
        } else {
            cells
        }
    }

    fn cell(&self, index: usize) -> Vec3 {
        self.cells[index.min(self.cells.len() - 1)]
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mount {
    position: Vec3,
    rotation: Mat3,
}

impl Mount {
    /// Position is in metres and `rot` is in radians.
    ///
    /// The stored triple is interpreted here and nowhere else. Callers pass what
    /// the database holds; the axis remap and sign flips that make it a data
    /// space rotation are this crate's business.
    ///
    /// This constructor survives the venue graph because `scene_desc::Fixture` and
    /// the golden vectors still carry a triple.
    #[must_use]
    pub fn from_stored(position: Vec3, rot: [f32; 3]) -> Self {
        // Conjugating the renderer's `Rx(r0)·Ry(r2)·Rz(r1)` by the Y/Z swap:
        // each factor keeps its angle's magnitude, changes sign, and moves to
        // the swapped axis.
        Self::from_frame(
            position,
            Mat3::from_rotation_x(-rot[0])
                * Mat3::from_rotation_z(-rot[2])
                * Mat3::from_rotation_y(-rot[1]),
        )
    }

    /// The venue graph hands this over — a fixture has no independent
    /// pose, it hangs off a socket, and the socket's frame *is* the mount
    /// frame (`luma_scene::venue::NodePose::data_basis`). Taking the basis
    /// rather than a triple keeps the pose out of
    /// `luma_scene::coords::euler_xyz_of`'s gimbal clamp, which a socket
    /// pointing straight down would otherwise land in.
    #[must_use]
    pub fn from_frame(position: Vec3, rotation: Mat3) -> Self {
        Self { position, rotation }
    }

    #[must_use]
    pub fn position(self) -> Vec3 {
        self.position
    }

    /// This is cheaper than `beam_ray(.., Articulation::REST, ..).direction` when the
    /// question is only "which way is this thing facing" — the agent bindings and
    /// [`StageDirection::of`] want exactly that and have no cell to speak of.
    #[must_use]
    pub fn normal(self) -> Vec3 {
        self.rotation * REST_AXIS
    }
}

/// The vocabulary a lighting designer uses, and the only place a vector becomes
/// a word: an agent asking "which fixtures point at the house" and a UI badge
/// must not disagree about where stage left is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StageDirection {
    House,
    Upstage,
    StageRight,
    StageLeft,
    Up,
    Down,
}

impl StageDirection {
    /// A zero vector reads as `Down`, the rest pose, rather than forcing every
    /// caller to handle an `Option` for a case the geometry cannot produce.
    #[must_use]
    pub fn of(v: Vec3) -> Self {
        let (ax, ay, az) = (v.x.abs(), v.y.abs(), v.z.abs());
        if az >= ax && az >= ay {
            if v.z > 0.0 {
                Self::Up
            } else {
                Self::Down
            }
        } else if ay >= ax {
            if v.y > 0.0 {
                Self::Upstage
            } else {
                Self::House
            }
        } else if v.x > 0.0 {
            Self::StageRight
        } else {
            Self::StageLeft
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::House => "house",
            Self::Upstage => "upstage",
            Self::StageRight => "stage-right",
            Self::StageLeft => "stage-left",
            Self::Up => "up",
            Self::Down => "down",
        }
    }
}

/// [`Articulation::from_degrees`] exists because DMX-derived state is quoted in
/// degrees everywhere upstream.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Articulation {
    pan: f32,
    tilt: f32,
}

impl Articulation {
    pub const REST: Self = Self {
        pan: 0.0,
        tilt: 0.0,
    };

    #[must_use]
    pub fn from_radians(pan: f32, tilt: f32) -> Self {
        Self { pan, tilt }
    }

    /// Head state is quoted in degrees upstream.
    #[must_use]
    pub fn from_degrees(pan: f32, tilt: f32) -> Self {
        Self {
            pan: pan.to_radians(),
            tilt: tilt.to_radians(),
        }
    }

    #[must_use]
    pub fn pan_rad(self) -> f32 {
        self.pan
    }

    #[must_use]
    pub fn tilt_rad(self) -> f32 {
        self.tilt
    }

    /// Public because a *rest* aim is baked into the mount frame by the venue
    /// resolver rather than replayed per frame, and the frame it bakes has to
    /// be the one the beam math would have produced. A second spelling of these
    /// two factors is how a rig's arrows and its light come to disagree.
    #[must_use]
    pub fn rotation(self) -> Mat3 {
        Mat3::from_rotation_z(-self.pan) * Mat3::from_rotation_x(self.tilt)
    }
}

/// The venue solve is `f64` — its golden poses are pinned to a micrometre —
/// so an `f32` turn on the way through would show up in the diff.
#[must_use]
pub fn articulation_basis_d(pan: f64, tilt: f64) -> DMat3 {
    DMat3::from_rotation_z(-pan) * DMat3::from_rotation_x(tilt)
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct Ray {
    /// Emission point in data space, metres.
    pub origin: Vec3,
    pub direction: Vec3,
}

/// It deliberately has no [`Articulation`] parameter, so spatial selection,
/// gradients and chases cannot become frame-dependent by accident.
///
/// The aperture offset **is** included: the light of a parked fixture comes out
/// of its lens, not out of its yoke, and pattern space should agree with what a
/// person sees.
#[must_use]
pub fn rig_position(geom: &FixtureGeometry, mount: &Mount, cell: usize) -> Vec3 {
    beam_ray(geom, mount, &Articulation::REST, cell).origin
}

#[must_use]
pub fn beam_ray(geom: &FixtureGeometry, mount: &Mount, art: &Articulation, cell: usize) -> Ray {
    let articulation = art.rotation();
    let head = articulation * (geom.aperture_offset + geom.cell(cell));
    Ray {
        origin: mount.position + mount.rotation * (geom.pivot_offset + head),
        direction: aim(mount, art),
    }
}

/// Every cell of a fixture aims the same way — a bar's pixels are parallel, a
/// head has one cell — so aim is a property of the mount and the articulation
/// alone. Callers that only want the direction (a renderer siting a cone, an
/// agent asking which fixtures face the house) take this rather than building a
/// [`FixtureGeometry`] to throw away.
#[must_use]
pub fn aim(mount: &Mount, art: &Articulation) -> Vec3 {
    (mount.rotation * art.rotation() * REST_AXIS).normalize()
}

/// This returns an [`Articulation`] rather than a `Result` because "aim there"
/// has an answer everywhere, and clamping to a fixture's own pan/tilt range is the
/// patch's business, not the geometry's.
#[must_use]
pub fn aim_at(mount: &Mount, direction: Vec3) -> Articulation {
    let wanted = direction.normalize_or_zero();
    if wanted.length_squared() < 0.5 {
        return Articulation::REST;
    }
    // The rotation is orthonormal, so its transpose is its inverse.
    let local = mount.rotation.transpose() * wanted;
    // `Rz(-pan) · Rx(tilt) · REST_AXIS` is `(sin t sin p, sin t cos p, -cos t)`,
    // so both angles fall straight out of the components. Solving the pair here
    // rather than searching is what makes the round trip exact.
    let tilt = (-local.z).clamp(-1.0, 1.0).acos();
    let pan = local.x.atan2(local.y);
    Articulation::from_radians(pan, tilt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::FRAC_PI_2;

    fn close(got: Vec3, want: Vec3) {
        assert!(got.abs_diff_eq(want, 1e-5), "got {got:?}, want {want:?}");
    }

    #[test]
    fn aiming_round_trips_through_every_direction() {
        let mount = Mount::from_stored(Vec3::new(1.0, -2.0, 5.0), [0.3, -0.7, 1.1]);
        for want in [
            Vec3::X,
            Vec3::Y,
            Vec3::Z,
            Vec3::NEG_Z,
            mount.normal(),
            -mount.normal(),
            Vec3::new(1.0, 2.0, -3.0).normalize(),
        ] {
            let art = aim_at(&mount, want);
            close(aim(&mount, &art), want);
        }
        // Nothing to aim at leaves the head parked rather than NaN.
        assert_eq!(aim_at(&mount, Vec3::ZERO), Articulation::REST);
    }

    #[test]
    fn rest_origin_is_the_rig_position() {
        let geom = FixtureGeometry::from_class(FixtureClass::Spot, vec![Vec3::ZERO])
            .with_pivot_offset(Vec3::new(0.0, 0.02, -0.15));
        let mount = Mount::from_stored(Vec3::new(1.0, -2.0, 5.0), [0.3, -0.7, 1.1]);
        for cell in 0..3 {
            assert_eq!(
                beam_ray(&geom, &mount, &Articulation::REST, cell).origin,
                rig_position(&geom, &mount, cell)
            );
        }
    }

    #[test]
    fn rig_position_of_an_unrotated_panel_is_base_plus_cell() {
        let geom = FixtureGeometry::unauthored(vec![Vec3::new(0.1, 0.0, 0.2)]);
        let mount = Mount::from_stored(Vec3::new(1.0, 2.0, 3.0), [0.0; 3]);
        close(rig_position(&geom, &mount, 0), Vec3::new(1.1, 2.0, 3.2));
    }

    #[test]
    fn stored_roll_rotates_about_data_x_with_a_negated_angle() {
        let geom = FixtureGeometry::unauthored(vec![Vec3::Y]);
        let mount = Mount::from_stored(Vec3::ZERO, [FRAC_PI_2, 0.0, 0.0]);
        close(rig_position(&geom, &mount, 0), Vec3::NEG_Z);
    }

    #[test]
    fn stored_second_euler_term_drives_data_yaw() {
        // rot[1] is the *three.js* Y term; the swap sends it to data Y as well,
        // but negated.
        let geom = FixtureGeometry::unauthored(vec![Vec3::X]);
        let mount = Mount::from_stored(Vec3::ZERO, [0.0, FRAC_PI_2, 0.0]);
        close(rig_position(&geom, &mount, 0), Vec3::Z);
    }

    #[test]
    fn stored_third_euler_term_drives_data_z() {
        let geom = FixtureGeometry::unauthored(vec![Vec3::X]);
        let mount = Mount::from_stored(Vec3::ZERO, [0.0, 0.0, FRAC_PI_2]);
        close(rig_position(&geom, &mount, 0), Vec3::NEG_Y);
    }

    #[test]
    fn pan_negates_and_tilt_does_not() {
        let geom = FixtureGeometry::unauthored(vec![Vec3::ZERO]);
        let mount = Mount::from_stored(Vec3::ZERO, [0.0; 3]);

        let tilted = beam_ray(&geom, &mount, &Articulation::from_degrees(0.0, 90.0), 0);
        close(tilted.direction, Vec3::Y);

        let panned = beam_ray(&geom, &mount, &Articulation::from_degrees(90.0, 90.0), 0);
        close(panned.direction, Vec3::X);
    }

    #[test]
    fn pan_alone_cannot_move_a_centred_beam() {
        let geom = FixtureGeometry::unauthored(vec![Vec3::ZERO]);
        let mount = Mount::from_stored(Vec3::new(0.0, 0.0, 4.0), [0.0; 3]);
        let ray = beam_ray(&geom, &mount, &Articulation::from_degrees(137.0, 0.0), 0);
        close(ray.origin, Vec3::new(0.0, 0.0, 4.0));
        close(ray.direction, REST_AXIS);
    }

    #[test]
    fn aperture_offset_swings_with_the_head() {
        // The reason `rig_position` takes no articulation: with a real aperture
        // depth, the emission point *moves* when the head tilts. Pattern space
        // must not see that.
        let geom = FixtureGeometry::from_class(FixtureClass::Beam, vec![Vec3::ZERO]);
        let mount = Mount::from_stored(Vec3::ZERO, [0.0; 3]);
        close(rig_position(&geom, &mount, 0), Vec3::new(0.0, 0.0, -0.2));
        let tilted = beam_ray(&geom, &mount, &Articulation::from_degrees(0.0, 90.0), 0);
        close(tilted.origin, Vec3::new(0.0, 0.2, 0.0));
    }

    #[test]
    fn cell_index_is_total() {
        let geom = FixtureGeometry::unauthored(vec![Vec3::ZERO, Vec3::X]);
        let mount = Mount::from_stored(Vec3::ZERO, [0.0; 3]);
        assert_eq!(geom.cell_count(), 2);
        assert_eq!(rig_position(&geom, &mount, 99), Vec3::X);
    }

    #[test]
    fn an_empty_cell_list_still_has_one_cell() {
        let geom = FixtureGeometry::unauthored(Vec::new());
        assert_eq!(geom.cell_count(), 1);
        assert_eq!(
            rig_position(&geom, &Mount::from_stored(Vec3::ZERO, [0.0; 3]), 0),
            Vec3::ZERO
        );
    }

    #[test]
    fn the_mount_normal_is_where_a_parked_head_points() {
        // The three mounts are the ones a rig actually has.
        let hung = Mount::from_stored(Vec3::new(0.0, 0.0, 6.0), [0.0; 3]);
        close(hung.normal(), Vec3::NEG_Z);
        assert_eq!(StageDirection::of(hung.normal()), StageDirection::Down);

        let floor = Mount::from_stored(Vec3::new(0.0, -2.0, 0.1), [std::f32::consts::PI, 0.0, 0.0]);
        close(floor.normal(), Vec3::Z);
        assert_eq!(StageDirection::of(floor.normal()), StageDirection::Up);

        let downstage_face = Mount::from_stored(Vec3::new(0.0, 4.0, 3.0), [FRAC_PI_2, 0.0, 0.0]);
        close(downstage_face.normal(), Vec3::NEG_Y);
        assert_eq!(
            StageDirection::of(downstage_face.normal()),
            StageDirection::House
        );
    }

    #[test]
    fn the_mount_normal_is_the_rest_beam() {
        // `normal` is a shortcut, not a second derivation: it must agree with
        // the ray for every mount, or "rest = mount normal" is only a slogan.
        let geom = FixtureGeometry::unauthored(vec![Vec3::ZERO]);
        for rot in [[0.0; 3], [0.4, -1.3, 0.9], [FRAC_PI_2, 0.0, 0.0]] {
            let mount = Mount::from_stored(Vec3::new(1.0, -2.0, 3.0), rot);
            close(
                beam_ray(&geom, &mount, &Articulation::REST, 0).direction,
                mount.normal(),
            );
        }
    }

    #[test]
    fn stage_words_name_the_dominant_axis() {
        for (v, want) in [
            (Vec3::NEG_Y, StageDirection::House),
            (Vec3::Y, StageDirection::Upstage),
            (Vec3::X, StageDirection::StageRight),
            (Vec3::NEG_X, StageDirection::StageLeft),
            (Vec3::Z, StageDirection::Up),
            (Vec3::NEG_Z, StageDirection::Down),
            (Vec3::new(-0.2, -0.9, 0.3), StageDirection::House),
            (Vec3::ZERO, StageDirection::Down),
        ] {
            assert_eq!(StageDirection::of(v), want, "{v:?}");
        }
    }

    #[test]
    fn mount_rotation_is_a_rotation() {
        // If this ever fails, a sign flip has been written as a reflection by mistake.
        let m = Mount::from_stored(Vec3::ZERO, [0.3, -1.2, 0.8]);
        assert!((m.rotation.determinant() - 1.0).abs() < 1e-5);
        let ray = beam_ray(
            &FixtureGeometry::unauthored(vec![Vec3::ZERO]),
            &m,
            &Articulation::from_degrees(31.0, -12.0),
            0,
        );
        assert!((ray.direction.length() - 1.0).abs() < 1e-6);
    }

    #[test]
    // The narrowing is the point: the `f32` spelling is what a caller with
    // `f32` angles gets, and the test asks whether it lands in the same place.
    #[allow(clippy::cast_possible_truncation)]
    fn the_two_precisions_agree() {
        for (pan, tilt) in [(0.0, 0.0), (0.4, -1.2), (-2.7, 0.9), (3.1, 3.1)] {
            let wide = articulation_basis_d(pan, tilt);
            let narrow = Articulation::from_radians(pan as f32, tilt as f32).rotation();
            assert!(
                wide.as_mat3().abs_diff_eq(narrow, 1e-6),
                "pan {pan} tilt {tilt}: {wide:?} vs {narrow:?}"
            );
        }
    }
}
