//! The visualizer reads the point stream a projector would play, nothing
//! else. An eye sees a scanned laser as the light it sends over a short
//! while, so the pass takes the points the projector emits over
//! [`PERSISTENCE_S`], runs them through a model of the mirrors, and builds
//! what that light lights:
//!
//! - where the mirrors barely move, the light stacks on one direction: a
//!   **beam**, a thin line from the projector with the power of all the time
//!   spent there;
//! - where they sweep, it spreads over the angle swept: a **sheet**, a thin
//!   triangle from the projector whose power per radian is the time spent
//!   over the angle.
//!
//! So a dwell is bright and a sweep is dim, and a scan too slow for the
//! window flickers here as it would in the room. Each is drawn additively
//! into the HDR scene before glare, with the haze's own extinction and
//! phase, and tested against the scene's depth.

use glam::{Mat4, Vec3};

use crate::shadow::{shadow_matrix_bits, ShadowCacheKey};

/// The share of a projector's light its optics send out of the beam: each
/// diode lens, combiner, mirror and the exit window scatters a little of
/// what crosses it, 0.01 to 0.1% for a clean coated surface, and a show
/// projector has some eight of them, its window dusty and filmed with haze.
pub const APERTURE_SCATTER: f32 = 0.005;
/// How much wider than the scan the scattered light spreads, radians: most
/// of it leaves near the direction the beam was going.
const APERTURE_SPREAD: f32 = 0.7;
/// How far the aperture's glow is worth lighting, metres.
const APERTURE_RANGE_M: f32 = 15.0;

/// How long an eye adds a scanned laser's light up for, seconds.
pub const PERSISTENCE_S: f32 = 0.05;
/// How far the mirrors' natural oscillation turns in one point, radians: a
/// damped spring each. A scanner is rated by the points a second at which it
/// still just draws ILDA's test pattern's corners, a rise of about three
/// points, and a projector is sent points at its rating. So the mirrors
/// answer a point the same way whatever the rating: 4 kHz at 30 kpps
/// (a small mirror settles a 0.1° step in 100–130 µs, Cambridge Technology
/// 6210H and 6215H datasheets; a show scanner's larger mirror is slower).
const GALVO_TURN: f32 = std::f32::consts::TAU * 4_000.0 / 30_000.0;
/// The mirrors' damping ratio: a servo tuned a little under critical, as
/// shipped, overshoots a step by about 5% and settles within 0.3 ms.
const GALVO_ZETA: f32 = 0.7;
/// Below this angle between two points, radians, the light is one beam.
const BEAM_ANGLE: f32 = 0.002;
/// Steps the mirrors are followed in over each point period. A sweep's
/// light per angle is the time the mirrors take over it, and they speed up
/// and slow down within a point; followed once a point, each point's sheet
/// held one level and the sheet broke into bands where they met, worst
/// where the mirrors turn round.
const GALVO_STEPS: usize = 4;
/// How far a beam or sheet reaches, metres, when nothing stops it first.
pub const RANGE_M: f32 = 80.0;
/// Texels across each projector's depth map: a few centimetres at ten
/// metres over the widest scan, fine enough that a truss chord shades a
/// sheet.
pub(crate) const DEPTH_SIZE: u32 = 1024;
/// The depth map's near plane, metres from the aperture: the projector's own
/// window and body sit behind it and never stop its light.
const DEPTH_NEAR_M: f32 = 0.02;
/// Texels across each projector's emission maps. A texel spans the scan
/// over 512, 14 cm at ten metres over the widest scan; neither a beam's dot
/// nor a sheet's line is that coarse ([`PLACE_FORMAT`]).
pub(crate) const EMISSION_SIZE: u32 = 512;
/// Light per texel adds up in half floats: a 40 W projector's lumens fit.
const EMISSION_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Where in its texel the light passes, per finest emission texel, weighted
/// by its luminance so that what shares a texel averages:
///
/// - a beam's layer holds the beams' offset from the texel's middle (xy, in
///   texels) and their luminance (z): each dot is drawn as its own Gaussian
///   there, as wide as the beam, rather than as the texel;
/// - a sheet's layer holds the offset from the texel's middle to the line,
///   square to it (xy), and the line's direction as `(cos 2θ, sin 2θ)` (zw),
///   which has no sign to cancel: each line is drawn as a ridge as wide as
///   the beam, rather than as a row of texels. Its coarser levels hold the
///   same of the texels under each of theirs, so a surface reads a line at
///   the scale it is drawn at and it stays where it runs.
const PLACE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Levels of each emission map down to one texel. Level `k` holds the mean
/// of the `4^k` texels under each of its own, so a surface reads the light
/// averaged over as much of the map as its pixel covers across a line or
/// round a dot.
const EMISSION_LEVELS: u32 = EMISSION_SIZE.ilog2() + 1;

/// One point of a projector's stream: galvo coordinates −1 to 1 across and up
/// its scan, and how hard each diode is driven, 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LaserPoint {
    /// Across the scan, −1 to 1.
    pub x: f32,
    /// Up the scan, −1 to 1.
    pub y: f32,
    /// Red, green and blue, 0 to 1; black is the light off.
    pub rgb: [f32; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct LaserScan {
    pub origin: Vec3,
    /// Unit vector: the scan's middle.
    pub forward: Vec3,
    /// Unit vector: the axis the across mirror moves the light along.
    pub right: Vec3,
    /// Unit vector: the axis the up mirror moves the light along.
    pub up: Vec3,
    /// Half the scan angle, degrees: one galvo unit.
    pub half_angle: f32,
    /// What the red, green and blue diode each give at full drive: linear
    /// sRGB whose luminance is lumens.
    pub light: [Vec3; 3],
    /// The beam's diameter where it leaves, metres.
    pub beam_m: f32,
    /// How fast it widens, radians (full angle).
    pub divergence: f32,
    /// The exit window round `origin`: its width along `right` and height
    /// along `up`, metres.
    pub window: glam::Vec2,
    /// Points a second: the scanner's rating.
    pub rate: f32,
    /// One scan, played on repeat.
    pub points: Vec<LaserPoint>,
    /// Where in the stream this frame's window ends, in points from the scan's
    /// start: the clock that decides which part of a long scan the eye sees.
    pub phase: f32,
}

impl LaserScan {
    /// The across
    /// mirror turns the beam first and the up mirror tips that whole fan,
    /// as the solver has it (`Projector::direction`).
    pub fn direction(&self, x: f32, y: f32) -> Vec3 {
        let (across, up) = (
            (x * self.half_angle).to_radians(),
            (y * self.half_angle).to_radians(),
        );
        self.forward * (across.cos() * up.cos())
            + self.right * across.sin()
            + self.up * (across.cos() * up.sin())
    }

    /// A laser line lies outside
    /// sRGB, so one diode alone has a component below zero; a screen shows
    /// none of that.
    fn emitted(&self, rgb: [f32; 3]) -> Vec3 {
        (self.light[0] * rgb[0] + self.light[1] * rgb[1] + self.light[2] * rgb[2]).max(Vec3::ZERO)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Beam {
    pub origin: Vec3,
    /// Unit vector it travels along.
    pub direction: Vec3,
    /// Its light, averaged over the window: linear sRGB, luminance lumens.
    pub power: Vec3,
    /// Half its thickness where it leaves, metres.
    pub half_width: f32,
    /// Half the angle it spreads by, radians.
    pub half_divergence: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sheet {
    pub origin: Vec3,
    /// Unit vector of one edge.
    pub from: Vec3,
    /// Unit vector of the other edge.
    pub to: Vec3,
    /// Its light per radian, averaged over the window.
    pub density: Vec3,
}

impl Sheet {
    /// The angle between its edges, radians.
    pub fn angle(&self) -> f32 {
        angle(self.from, self.to)
    }
}

/// The angle between unit vectors, radians, as exact for the hundredth of a
/// degree between two points of a scan as for a right angle. `acos` of their
/// dot product, near 1, keeps only a few bits of so small an angle, and a
/// sheet's light per radian would carry that error as stripes.
pub(crate) fn angle(a: Vec3, b: Vec3) -> f32 {
    a.cross(b).length().atan2(a.dot(b))
}

/// Whether [`angle`]`(a, b)` is under the angle whose tangent is `tangent`,
/// without the arctangent: [`light`] asks it of every step of the mirrors.
fn within(a: Vec3, b: Vec3, tangent: f32) -> bool {
    a.cross(b).length() < tangent * a.dot(b)
}

/// The two mirrors: each a damped spring pulled toward the point it was last
/// sent, with the point held until the next. So it rounds a corner, slowing
/// into it and speeding out, and overshoots a jump a little before settling.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Galvo {
    position: [f32; 2],
    velocity: [f32; 2],
    /// How a step of the point period carries (offset from the target,
    /// velocity) on: the spring's exact solution over one period, rows
    /// `[offset, velocity]`.
    step: [[f32; 2]; 2],
    /// The same over a [`GALVO_STEPS`]th of it.
    fine: [[f32; 2]; 2],
}

impl Galvo {
    /// Mirrors at rest at `(x, y)`. Time is in points, so velocity is
    /// galvo units a point.
    pub(crate) fn new(x: f32, y: f32) -> Self {
        Self {
            position: [x, y],
            velocity: [0.0; 2],
            step: Self::over(1.0),
            fine: Self::over(1.0 / GALVO_STEPS as f32),
        }
    }

    fn over(t: f32) -> [[f32; 2]; 2] {
        let decay = GALVO_ZETA * GALVO_TURN * t;
        let ringing = GALVO_TURN * (1.0 - GALVO_ZETA * GALVO_ZETA).sqrt();
        let fade = (-decay).exp();
        let (sin, cos) = (ringing * t).sin_cos();
        // Velocity is in galvo units a point, so the rows mix in `t`.
        let (zeta_turn, turn2) = (GALVO_ZETA * GALVO_TURN, GALVO_TURN * GALVO_TURN);
        [
            [
                fade * (cos + zeta_turn / ringing * sin),
                fade * sin / ringing,
            ],
            [
                -fade * turn2 / ringing * sin,
                fade * (cos - zeta_turn / ringing * sin),
            ],
        ]
    }

    pub(crate) fn follow(&mut self, point: LaserPoint) -> [f32; 2] {
        self.advance(point, self.step)
    }

    fn follow_finely(&mut self, point: LaserPoint) -> [[f32; 2]; GALVO_STEPS] {
        std::array::from_fn(|_| self.advance(point, self.fine))
    }

    fn advance(&mut self, point: LaserPoint, step: [[f32; 2]; 2]) -> [f32; 2] {
        let [[a, b], [c, d]] = step;
        for (axis, target) in [point.x, point.y].into_iter().enumerate() {
            let offset = self.position[axis] - target;
            let velocity = self.velocity[axis];
            self.position[axis] = target + a * offset + b * velocity;
            self.velocity[axis] = c * offset + d * velocity;
        }
        self.position
    }
}

pub fn light(scan: &LaserScan) -> (Vec<Beam>, Vec<Sheet>) {
    let n = scan.points.len();
    if n == 0 || scan.rate <= 0.0 {
        return (vec![], vec![]);
    }
    // A scan that repeats inside the window shows the eye its average, one
    // whole scan's worth whatever the phase. A window cut mid-scan would
    // count part of it once more than the rest, and that part would flicker
    // as the phase moved.
    let persistence = ((PERSISTENCE_S * scan.rate).round() as usize).max(2);
    let window = if n <= persistence { n } else { persistence };
    let end = scan.phase.rem_euclid(n as f32) as usize;
    let start = end + n * window.div_ceil(n) - window;
    let at = |k: usize| scan.points[k % n];
    // The mirrors lag the stream; run them over the scan before the window
    // so they arrive where a projector's would.
    let last = at(start + n - 1);
    let mut galvo = Galvo::new(last.x, last.y);
    for k in start..start + n {
        galvo.follow(at(k));
    }
    // A scan longer than the window is seen a stretch at a time. The eye
    // forgets gradually, not all at once, so the stretch fades in and out
    // and a point does not pop as the window passes it.
    let weight = |i: usize| {
        if window == n {
            1.0
        } else {
            let t = (i as f32 + 0.5) / window as f32;
            (std::f32::consts::PI * t).sin().powi(2)
        }
    };
    let total: f32 = (0..window).map(weight).sum();
    let mut beams = Vec::new();
    let mut sheets = Vec::new();
    // The beam being gathered: its direction, and the light so far.
    let mut gathering: Option<(Vec3, Vec3)> = None;
    let flush = |gathering: &mut Option<(Vec3, Vec3)>, beams: &mut Vec<Beam>| {
        if let Some((direction, power)) = gathering.take() {
            beams.push(Beam {
                origin: scan.origin,
                direction,
                power,
                half_width: 0.5 * scan.beam_m,
                half_divergence: 0.5 * scan.divergence,
            });
        }
    };
    // The mirrors move less than `BEAM_ANGLE` a point; a beam's light stays
    // within `BEAM_ANGLE` of where it began.
    let slow = (BEAM_ANGLE / GALVO_STEPS as f32).tan();
    let near = BEAM_ANGLE.tan();
    let [x, y] = galvo.position;
    let mut from = scan.direction(x, y);
    for k in start..start + window {
        let p = at(k);
        let light = scan.emitted(p.rgb) * (weight(k - start) / total / GALVO_STEPS as f32);
        for [x, y] in galvo.follow_finely(p) {
            let to = scan.direction(x, y);
            if light.max_element() <= 0.0 {
                flush(&mut gathering, &mut beams);
            } else if within(from, to, slow) {
                // A beam holds the light that stays near its own direction;
                // a slow sweep drifts off it and starts the next beam.
                if gathering.is_some_and(|(anchor, _)| !within(anchor, to, near)) {
                    flush(&mut gathering, &mut beams);
                }
                let (_, power) = gathering.get_or_insert((to, Vec3::ZERO));
                *power += light;
            } else {
                flush(&mut gathering, &mut beams);
                sheets.push(Sheet {
                    origin: scan.origin,
                    from,
                    to,
                    density: light / angle(from, to),
                });
            }
            from = to;
        }
    }
    flush(&mut gathering, &mut beams);
    (beams, sheets)
}

/// The light `scan`'s optics scatter out of its beams and sheets
/// ([`APERTURE_SCATTER`] of it), as a fixture cone at the aperture: as wide
/// as the scan to half its peak and fading out [`APERTURE_SPREAD`] past it,
/// so it lights the truss and the deck round the box and shows in the haze
/// in front of it. `None` when the projector sends nothing.
pub(crate) fn aperture_glow(
    scan: &LaserScan,
    beams: &[Beam],
    sheets: &[Sheet],
) -> Option<crate::frame::FixtureCone> {
    let light = beams.iter().map(|beam| beam.power).sum::<Vec3>()
        + sheets
            .iter()
            .map(|sheet| sheet.density * sheet.angle())
            .sum::<Vec3>();
    if light.max_element() <= 0.0 {
        return None;
    }
    // `light`'s luminance is its lumens (Rec. 709, the renderer's primaries).
    let lumens = light.dot(Vec3::new(0.2126, 0.7152, 0.0722));
    if lumens <= 0.0 {
        return None;
    }
    let half = scan.half_angle.to_radians().clamp(0.05, 1.2);
    let (cos_beam, cos_field) = (half.cos(), (half + APERTURE_SPREAD).min(1.5).cos());
    // A cone's colour is a lumen of its light; its intensity carries the
    // lumens.
    Some(crate::frame::FixtureCone {
        position: scan.origin,
        range: APERTURE_RANGE_M,
        direction: scan.forward,
        cos_beam,
        color: light / lumens,
        intensity: crate::photometry::cone_intensity(
            APERTURE_SCATTER * lumens,
            cos_beam,
            cos_field,
        ),
        cos_field,
        gobo: 0,
        gobo_rotation: 0.0,
        haze_gain: 1.0,
        lens: luma_scene::luminaire::Lens::POINT,
    })
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniform {
    view_proj: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    /// x: extinction σ (1/m); y unused; z: gain; w: range (m).
    haze: [f32; 4],
    /// Pixels across and down; zw unused.
    viewport: [f32; 4],
}

/// A beam as the shader reads it: `origin.w` half its thickness where it
/// leaves, `direction.w` half the angle it spreads by.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BeamInstance {
    origin: [f32; 4],
    direction: [f32; 4],
    power: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SheetVertex {
    position: [f32; 4],
    /// The sheet's unit normal, and the origin's distance along nothing: w 0.
    normal: [f32; 4],
    origin: [f32; 4],
    density: [f32; 4],
}

pub(crate) struct FrameInput<'a> {
    pub scans: &'a [LaserScan],
    /// Each scan's beams and sheets ([`light`]), in scan order.
    pub light: &'a [(Vec<Beam>, Vec<Sheet>)],
    pub view_proj: glam::Mat4,
    pub eye: Vec3,
    pub haze_density: f32,
    pub medium: crate::medium::Uniform,
    pub haze_field: &'a crate::haze_field::HazeField,
    pub haze_sim: &'a wgpu::TextureView,
    pub width: u32,
    pub height: u32,
    /// Every projector's depth map ([`Maps`]), a layer each in scan order.
    pub depth: &'a wgpu::TextureView,
}

/// The projection of `scan`'s depth map: from its aperture along the scan's
/// middle, square, and just wide enough for the scan's corners. The up
/// mirror tips the across mirror's fan, so at a corner the light is
/// `tan(across) / cos(up)` off the middle sideways.
pub(crate) fn depth_matrix(scan: &LaserScan) -> Mat4 {
    let reach = map_reach(scan);
    let view = Mat4::look_at_rh(scan.origin, scan.origin + scan.forward, scan.up);
    // Reverse-Z, as every other depth target in this renderer.
    Mat4::perspective_rh(2.0 * reach.atan(), 1.0, RANGE_M, DEPTH_NEAR_M) * view
}

/// How far off the middle a projector's maps reach, as a tangent: the same
/// across and up.
fn map_reach(scan: &LaserScan) -> f32 {
    let half = scan.half_angle.clamp(0.5, 60.0).to_radians();
    half.tan() / half.cos() * 1.02
}

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct EmissionVertex {
    ndc: [f32; 2],
    light: [f32; 4],
    /// A sheet's line, as a unit vector in texels (down is +y); zero for a
    /// beam.
    along: [f32; 2],
}

/// What `scan` sends through its emission maps' texels:
///
/// - its beams, as points: each one's light on the texel of its direction;
/// - its sheets, each along the line between its edges, as a line segment:
///   an equal share to each texel the line crosses. A line rasterises one
///   fragment per texel along its longer axis, so that many shares add back
///   to the sheet's light, and each share is the light over one texel of
///   that axis;
/// - or, for a sheet shorter than a texel, as a point at its middle with its
///   direction: a sweep is cut into many of them, which add up in each texel
///   to the light over one texel of the line as well.
fn emission(scan: &LaserScan, beams: &[Beam], sheets: &[Sheet]) -> Emission {
    let matrix = depth_matrix(scan);
    let ndc = |direction: Vec3| {
        let clip = matrix * (scan.origin + direction).extend(1.0);
        glam::Vec2::new(clip.x, clip.y) / clip.w
    };
    let vertex = |at: glam::Vec2, light: Vec3, along: glam::Vec2| EmissionVertex {
        ndc: at.to_array(),
        light: light.extend(0.0).to_array(),
        along: along.to_array(),
    };
    let mut out = Emission {
        beams: beams
            .iter()
            .map(|beam| vertex(ndc(beam.direction), beam.power, glam::Vec2::ZERO))
            .collect(),
        pieces: Vec::new(),
        lines: Vec::new(),
    };
    for sheet in sheets {
        let (a, b) = (ndc(sheet.from), ndc(sheet.to));
        let light = sheet.density * sheet.angle();
        let texels = (b - a).abs().max_element() * 0.5 * EMISSION_SIZE as f32;
        // Texels run down where clip space runs up.
        let along = glam::Vec2::new(b.x - a.x, a.y - b.y).normalize_or_zero();
        if texels < 1.0 {
            out.pieces.push(vertex((a + b) * 0.5, light, along));
        } else {
            out.lines.push(vertex(a, light / texels, along));
            out.lines.push(vertex(b, light / texels, along));
        }
    }
    out
}

/// One frame's [`emission`] of a scan.
struct Emission {
    beams: Vec<EmissionVertex>,
    /// Sheets shorter than a texel, as points.
    pieces: Vec<EmissionVertex>,
    /// Longer sheets, as line segments.
    lines: Vec<EmissionVertex>,
}

/// The exit window as the camera sees it: its glass, lit by the light the
/// optics scatter, which leaves through all of it.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct WindowInstance {
    centre: [f32; 4],
    /// Half the window's width, along the scan's across axis.
    across: [f32; 4],
    /// Half its height, along the scan's up axis.
    up: [f32; 4],
    /// The window's outward normal.
    forward: [f32; 4],
    /// Its intensity toward the camera, as irradiance at one metre.
    intensity: [f32; 4],
}

/// `scan`'s exit window seen from `eye`: the light [`aperture_glow`] sends
/// toward the eye, leaving through the window. Seen from outside that cone,
/// or from behind, it is dark.
fn window(scan: &LaserScan, beams: &[Beam], sheets: &[Sheet], eye: Vec3) -> Option<WindowInstance> {
    let cone = aperture_glow(scan, beams, sheets)?;
    let toward = (eye - scan.origin).normalize_or_zero();
    let profile = luma_scene::luminaire::angular_profile(
        cone.direction.dot(toward),
        cone.cos_beam,
        cone.cos_field,
    );
    let intensity = cone.color * cone.intensity * crate::photometry::BEAM_GAIN * profile;
    let half = scan.window.max(glam::Vec2::splat(0.005)) * 0.5;
    (intensity.max_element() > 0.0).then(|| WindowInstance {
        // A hair ahead of the glass, so the glass does not hide it.
        centre: (scan.origin + scan.forward * 0.002).extend(1.0).to_array(),
        across: (scan.right * half.x).extend(0.0).to_array(),
        up: (scan.up * half.y).extend(0.0).to_array(),
        forward: scan.forward.extend(0.0).to_array(),
        intensity: intensity.extend(0.0).to_array(),
    })
}

/// A projector as a surface reads it (`LaserProjector` in
/// `shaders/laser_surface.wgsl`).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct SurfaceProjector {
    matrix: [[f32; 4]; 4],
    /// xyz: the aperture; w: how far off the middle its maps reach, as a
    /// tangent.
    origin: [f32; 4],
    /// x: the beam's radius where it leaves, metres; y: half the angle it
    /// spreads by, radians. The dot it makes is this wide.
    beam: [f32; 4],
}

pub(crate) fn surface_projectors(scans: &[LaserScan]) -> Vec<SurfaceProjector> {
    scans
        .iter()
        .map(|scan| SurfaceProjector {
            matrix: depth_matrix(scan).to_cols_array_2d(),
            origin: scan.origin.extend(map_reach(scan)).to_array(),
            beam: [0.5 * scan.beam_m, 0.5 * scan.divergence, 0.0, 0.0],
        })
        .collect()
}

pub(crate) fn surface_layout_entries(
    first: u32,
    visibility: wgpu::ShaderStages,
) -> [wgpu::BindGroupLayoutEntry; 5] {
    let texture = |binding, sample_type| wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type,
            view_dimension: wgpu::TextureViewDimension::D2Array,
            multisampled: false,
        },
        count: None,
    };
    [
        texture(first, wgpu::TextureSampleType::Float { filterable: true }),
        texture(first + 1, wgpu::TextureSampleType::Depth),
        wgpu::BindGroupLayoutEntry {
            binding: first + 2,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: first + 3,
            visibility,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        },
        texture(
            first + 4,
            wgpu::TextureSampleType::Float { filterable: true },
        ),
    ]
}

pub(crate) fn surface_prelude() -> String {
    format!(
        "const LASER_DEPTH_SIZE: u32 = {DEPTH_SIZE}u;\nconst LASER_EMISSION_SIZE: u32 = {EMISSION_SIZE}u;\n\
         const LASER_EMISSION_LEVELS: u32 = {EMISSION_LEVELS}u;\n\
         const LASER_DEPTH_NEAR: f32 = {DEPTH_NEAR_M:?};\nconst LASER_DEPTH_FAR: f32 = {RANGE_M:?};\n\
         const LASER_GAIN: f32 = {GAIN:?};\n{}",
        include_str!("shaders/laser_surface.wgsl")
    )
}

/// Each projector's maps, in scan order, in the projection of
/// [`depth_matrix`]:
///
/// - **depth**: what its light meets first in each direction, a layer each,
///   drawn when the projector or the geometry moves;
/// - **emission**: the light it sends through each texel over the window,
///   drawn every frame ([`emission`]): its beams' in layer `i`, its sheets'
///   in layer `n + i` of `n`, so each is read at its own scale;
/// - **place**: where in each emission texel that light passes
///   ([`PLACE_FORMAT`]), in the same layers.
///
/// A surface looks itself up in them and is lit as by a projector with a
/// moving gobo (`shaders/laser_surface.wgsl`): a beam's dot is a Gaussian as
/// wide as the beam where it lands, a sheet's line a ridge as wide as the
/// beam where it runs.
pub(crate) struct Maps {
    pub depth: wgpu::TextureView,
    /// Each projector's depth layer, `[projector][0]`.
    depth_layers: Vec<Vec<wgpu::TextureView>>,
    keys: Vec<Option<ShadowCacheKey>>,
    pub emission: wgpu::TextureView,
    /// Each emission layer's levels, `[layer][level]`.
    emission_layers: Vec<Vec<wgpu::TextureView>>,
    pub place: wgpu::TextureView,
    /// Each place layer's levels, `[layer][level]`.
    place_layers: Vec<Vec<wgpu::TextureView>>,
    sampler: wgpu::Sampler,
}

impl Maps {
    pub(crate) fn surface_bindings<'a>(
        &'a self,
        first: u32,
        projectors: &'a wgpu::Buffer,
    ) -> [wgpu::BindGroupEntry<'a>; 5] {
        use crate::gpu::binding;
        [
            binding(first, wgpu::BindingResource::TextureView(&self.emission)),
            binding(first + 1, wgpu::BindingResource::TextureView(&self.depth)),
            binding(first + 2, projectors.as_entire_binding()),
            binding(first + 3, wgpu::BindingResource::Sampler(&self.sampler)),
            binding(first + 4, wgpu::BindingResource::TextureView(&self.place)),
        ]
    }

    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let (depth, depth_layers) = layers(
            device,
            "laser-depth",
            DEPTH_SIZE,
            crate::gpu::DEPTH_FORMAT,
            1,
            1,
        );
        let (emission, emission_layers) = layers(
            device,
            "laser-emission",
            EMISSION_SIZE,
            EMISSION_FORMAT,
            2,
            EMISSION_LEVELS,
        );
        let (place, place_layers) = layers(
            device,
            "laser-place",
            EMISSION_SIZE,
            PLACE_FORMAT,
            2,
            EMISSION_LEVELS,
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("laser-emission"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        Self {
            depth,
            depth_layers,
            keys: vec![None],
            emission,
            emission_layers,
            place,
            place_layers,
            sampler,
        }
    }

    /// A layer of each map for every one of `count` projectors. Call before
    /// anything binds the maps this frame: a new count makes new textures.
    pub(crate) fn resize(&mut self, device: &wgpu::Device, count: usize) {
        let count = count.max(1);
        if self.depth_layers.len() == count {
            return;
        }
        let n = count as u32;
        (self.depth, self.depth_layers) = layers(
            device,
            "laser-depth",
            DEPTH_SIZE,
            crate::gpu::DEPTH_FORMAT,
            n,
            1,
        );
        (self.emission, self.emission_layers) = layers(
            device,
            "laser-emission",
            EMISSION_SIZE,
            EMISSION_FORMAT,
            2 * n,
            EMISSION_LEVELS,
        );
        (self.place, self.place_layers) = layers(
            device,
            "laser-place",
            EMISSION_SIZE,
            PLACE_FORMAT,
            2 * n,
            EMISSION_LEVELS,
        );
        self.keys = vec![None; count];
    }

    /// Which of `scans`' depth maps must be drawn: those whose projection or
    /// `casters` changed since they were last drawn. Marks them drawn.
    pub(crate) fn dirty(&mut self, scans: &[LaserScan], casters: u64) -> Vec<(usize, Mat4)> {
        scans
            .iter()
            .enumerate()
            .filter_map(|(i, scan)| {
                let matrix = depth_matrix(scan);
                let key = ShadowCacheKey {
                    matrix_bits: shadow_matrix_bits(&matrix.to_cols_array_2d()),
                    caster_hash: casters,
                };
                (self.keys[i] != Some(key)).then(|| {
                    self.keys[i] = Some(key);
                    (i, matrix)
                })
            })
            .collect()
    }

    pub(crate) fn depth_layer(&self, i: usize) -> &wgpu::TextureView {
        &self.depth_layers[i][0]
    }
}

fn layers(
    device: &wgpu::Device,
    label: &str,
    size: u32,
    format: wgpu::TextureFormat,
    count: u32,
    mips: u32,
) -> (wgpu::TextureView, Vec<Vec<wgpu::TextureView>>) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: count,
        },
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    });
    let layers = (0..count)
        .map(|layer| {
            (0..mips)
                .map(|mip| {
                    texture.create_view(&wgpu::TextureViewDescriptor {
                        dimension: Some(wgpu::TextureViewDimension::D2),
                        base_array_layer: layer,
                        array_layer_count: Some(1),
                        base_mip_level: mip,
                        mip_level_count: Some(1),
                        ..Default::default()
                    })
                })
                .collect()
        })
        .collect();
    (view, layers)
}

pub(crate) struct Pipelines {
    layout: wgpu::BindGroupLayout,
    beams: wgpu::RenderPipeline,
    sheets: wgpu::RenderPipeline,
    windows: wgpu::RenderPipeline,
    emission_points: wgpu::RenderPipeline,
    emission_pieces: wgpu::RenderPipeline,
    emission_lines: wgpu::RenderPipeline,
    emission_level: wgpu::RenderPipeline,
    level_layout: wgpu::BindGroupLayout,
}

/// Adds each vertex's light to the emission texel under it, and where in
/// that texel it passes ([`PLACE_FORMAT`]). `SIZE`, the map's side in
/// texels, is prepended.
const EMISSION_WGSL: &str = "
struct Out {
    @builtin(position) clip: vec4<f32>,
    @location(0) light: vec4<f32>,
    @location(1) ndc: vec2<f32>,
    @location(2) @interpolate(flat) along: vec2<f32>,
};

struct Texel {
    @location(0) light: vec4<f32>,
    @location(1) place: vec4<f32>,
};

@vertex
fn vs(
    @location(0) ndc: vec2<f32>,
    @location(1) light: vec4<f32>,
    @location(2) along: vec2<f32>,
) -> Out {
    var out: Out;
    out.clip = vec4<f32>(ndc, 0.0, 1.0);
    out.light = light;
    out.ndc = ndc;
    out.along = along;
    return out;
}

fn luminance(light: vec4<f32>) -> f32 {
    return max(dot(light.rgb, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.0);
}

// Where the vertex's point is, in texels from the top left.
fn texels(ndc: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5) * SIZE;
}

// A sheet's share of a texel, from a line or from a piece shorter than a
// texel drawn as its middle: the line runs through the point here, so its
// offset square to the line is that point's, less the part along it; and
// its direction, doubled.
@fragment
fn fs_line(in: Out) -> Texel {
    let t = in.along;
    let off = texels(in.ndc) - in.clip.xy;
    let square = clamp(off - dot(off, t) * t, vec2<f32>(-1.0), vec2<f32>(1.0));
    let l = luminance(in.light);
    let doubled = vec2<f32>(t.x * t.x - t.y * t.y, 2.0 * t.x * t.y);
    return Texel(in.light, vec4<f32>(l * square, l * doubled));
}

// A beam: its light, and its luminance at its offset from the texel's middle.
@fragment
fn fs_point(in: Out) -> Texel {
    let offset = clamp(texels(in.ndc) - in.clip.xy, vec2<f32>(-0.5), vec2<f32>(0.5));
    let l = luminance(in.light);
    return Texel(in.light, vec4<f32>(l * offset, l, 0.0));
}

@group(0) @binding(0) var finer: texture_2d<f32>;
@group(0) @binding(1) var finer_place: texture_2d<f32>;

@vertex
fn vs_level(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0);
}

// The mean of the four texels of the finer level under this one, and where
// in this texel their light passes: each one's place, moved from its own
// middle to this one's, in this level's texels; directions averaged as
// they are.
@fragment
fn fs_level(@builtin(position) at: vec4<f32>) -> Texel {
    let p = vec2<u32>(at.xy) * 2u;
    var light = vec4<f32>(0.0);
    var place = vec4<f32>(0.0);
    for (var k = 0u; k < 4u; k += 1u) {
        let step = vec2<u32>(k & 1u, k >> 1u);
        let child = textureLoad(finer, p + step, 0);
        let child_place = textureLoad(finer_place, p + step, 0);
        light += child;
        let middle = vec2<f32>(step) - 0.5;
        place += vec4<f32>(0.5 * (child_place.xy + luminance(child) * middle), child_place.zw);
    }
    return Texel(0.25 * light, 0.25 * place);
}
";

impl Pipelines {
    pub(crate) fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let both = wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT;
        let fragment = wgpu::ShaderStages::FRAGMENT;
        let storage = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: both,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("laser"),
            entries: &[
                crate::gpu::uniform_entry(0, both),
                storage(1),
                storage(2),
                crate::gpu::uniform_entry(3, fragment),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: fragment,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: fragment,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: fragment,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                storage(7),
                storage(8),
                crate::haze_sim::layout_entry(fragment),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("laser"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let source = format!(
            "const PIECES: u32 = {BEAM_PIECES}u;\nconst DEPTH_SIZE: u32 = {DEPTH_SIZE}u;\n\
             const DEPTH_NEAR: f32 = {DEPTH_NEAR_M:?};\nconst DEPTH_FAR: f32 = {RANGE_M:?};\n{}{}{}{}",
            crate::haze_field::prelude(),
            include_str!("shaders/medium.wgsl"),
            crate::haze_phase::prelude(),
            include_str!("shaders/laser.wgsl"),
        );
        let module = crate::gpu::shader(device, "laser", &source);
        let pipeline = |label: &str, vs: &str, fs: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(vs),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fs),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState {
                            color: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::One,
                                dst_factor: wgpu::BlendFactor::One,
                                operation: wgpu::BlendOperation::Add,
                            },
                            alpha: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::Zero,
                                dst_factor: wgpu::BlendFactor::One,
                                operation: wgpu::BlendOperation::Add,
                            },
                        }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: crate::gpu::DEPTH_FORMAT,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let emission_module = crate::gpu::shader(
            device,
            "laser-emission",
            &format!("const SIZE: f32 = {EMISSION_SIZE}.0;\n{EMISSION_WGSL}"),
        );
        let emission_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("laser-emission"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        let additive = Some(wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::REPLACE,
        });
        let emission = |label: &str, topology, fragment_entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&emission_layout),
                vertex: wgpu::VertexState {
                    module: &emission_module,
                    entry_point: Some("vs"),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<EmissionVertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![
                            0 => Float32x2,
                            1 => Float32x4,
                            2 => Float32x2
                        ],
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &emission_module,
                    entry_point: Some(fragment_entry),
                    targets: &[
                        Some(wgpu::ColorTargetState {
                            format: EMISSION_FORMAT,
                            blend: additive,
                            write_mask: wgpu::ColorWrites::ALL,
                        }),
                        Some(wgpu::ColorTargetState {
                            format: PLACE_FORMAT,
                            blend: additive,
                            write_mask: wgpu::ColorWrites::ALL,
                        }),
                    ],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let level_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("laser-emission-level"),
            entries: &[0, 1].map(|binding| wgpu::BindGroupLayoutEntry {
                binding,
                visibility: fragment,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }),
        });
        let emission_level = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("laser-emission-level"),
            layout: Some(
                &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("laser-emission-level"),
                    bind_group_layouts: &[Some(&level_layout)],
                    immediate_size: 0,
                }),
            ),
            vertex: wgpu::VertexState {
                module: &emission_module,
                entry_point: Some("vs_level"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &emission_module,
                entry_point: Some("fs_level"),
                targets: &[Some(EMISSION_FORMAT.into()), Some(PLACE_FORMAT.into())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Pipelines {
            emission_level,
            level_layout,
            beams: pipeline("laser-beams", "vs_beam", "fs_beam"),
            sheets: pipeline("laser-sheets", "vs_sheet", "fs_sheet"),
            windows: pipeline("laser-windows", "vs_window", "fs_window"),
            emission_points: emission(
                "laser-emission-points",
                wgpu::PrimitiveTopology::PointList,
                "fs_point",
            ),
            emission_pieces: emission(
                "laser-emission-pieces",
                wgpu::PrimitiveTopology::PointList,
                "fs_line",
            ),
            emission_lines: emission(
                "laser-emission-lines",
                wgpu::PrimitiveTopology::LineList,
                "fs_line",
            ),
            layout,
        }
    }

    pub(crate) fn encode_emission(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        maps: &Maps,
        scans: &[LaserScan],
        light: &[(Vec<Beam>, Vec<Sheet>)],
    ) {
        use wgpu::util::DeviceExt;
        // Beams' layers first, then sheets' ([`Maps`]).
        let n = maps.emission_layers.len() / 2;
        for (i, (scan, (beams, sheets))) in scans.iter().zip(light).enumerate() {
            let drawn = emission(scan, beams, sheets);
            for (layer, draws) in [
                (
                    i,
                    [
                        (&self.emission_points, &drawn.beams),
                        (&self.emission_lines, &Vec::new()),
                    ],
                ),
                (
                    n + i,
                    [
                        (&self.emission_pieces, &drawn.pieces),
                        (&self.emission_lines, &drawn.lines),
                    ],
                ),
            ] {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("laser-emission"),
                    color_attachments: &[
                        &maps.emission_layers[layer][0],
                        &maps.place_layers[layer][0],
                    ]
                    .map(|view| {
                        Some(wgpu::RenderPassColorAttachment {
                            view,
                            resolve_target: None,
                            depth_slice: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                                store: wgpu::StoreOp::Store,
                            },
                        })
                    }),
                    ..Default::default()
                });
                for (pipeline, vertices) in draws {
                    if vertices.is_empty() {
                        continue;
                    }
                    let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("laser-emission"),
                        contents: bytemuck::cast_slice(vertices),
                        usage: wgpu::BufferUsages::VERTEX,
                    });
                    pass.set_pipeline(pipeline);
                    pass.set_vertex_buffer(0, buffer.slice(..));
                    pass.draw(0..vertices.len() as u32, 0..1);
                }
            }
            for layer in [i, n + i] {
                self.encode_levels(
                    device,
                    encoder,
                    &maps.emission_layers[layer],
                    &maps.place_layers[layer],
                );
            }
        }
    }

    /// Each level of an emission layer and its place layer after the first,
    /// from the one before (`fs_level`).
    fn encode_levels(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        emission: &[wgpu::TextureView],
        place: &[wgpu::TextureView],
    ) {
        for level in 1..emission.len() {
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("laser-emission-level"),
                layout: &self.level_layout,
                entries: &[
                    crate::gpu::binding(
                        0,
                        wgpu::BindingResource::TextureView(&emission[level - 1]),
                    ),
                    crate::gpu::binding(1, wgpu::BindingResource::TextureView(&place[level - 1])),
                ],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("laser-emission-level"),
                color_attachments: &[&emission[level], &place[level]].map(|view| {
                    Some(wgpu::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })
                }),
                ..Default::default()
            });
            pass.set_pipeline(&self.emission_level);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    pub(crate) fn encode(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        input: &FrameInput<'_>,
    ) {
        use wgpu::util::DeviceExt;
        let mut beams = Vec::new();
        let mut sheets = Vec::new();
        for (projector, (b, s)) in input.light.iter().enumerate() {
            // The shader finds the projector's depth map by this index.
            let projector = projector as f32;
            beams.extend(b.iter().map(|beam| BeamInstance {
                origin: beam.origin.extend(beam.half_width).to_array(),
                direction: beam.direction.extend(beam.half_divergence).to_array(),
                power: beam.power.extend(projector).to_array(),
            }));
            for sheet in s {
                let normal = sheet.from.cross(sheet.to).normalize_or_zero();
                let corner = |position: Vec3| SheetVertex {
                    position: position.extend(1.0).to_array(),
                    normal: normal.extend(0.0).to_array(),
                    origin: sheet.origin.extend(1.0).to_array(),
                    density: sheet.density.extend(projector).to_array(),
                };
                sheets.push(corner(sheet.origin));
                sheets.push(corner(sheet.origin + sheet.from * RANGE_M));
                sheets.push(corner(sheet.origin + sheet.to * RANGE_M));
            }
        }
        let windows: Vec<WindowInstance> = input
            .scans
            .iter()
            .zip(input.light)
            .filter_map(|(scan, (b, s))| window(scan, b, s, input.eye))
            .collect();
        if beams.is_empty() && sheets.is_empty() {
            return;
        }
        let uniform = Uniform {
            view_proj: input.view_proj.to_cols_array_2d(),
            camera_pos: input.eye.extend(1.0).to_array(),
            haze: [
                input.haze_density * crate::gpu::Transport::EXTINCTION,
                0.0,
                GAIN,
                RANGE_M,
            ],
            viewport: [input.width as f32, input.height as f32, 0.0, 0.0],
        };
        // A storage binding cannot be empty: an unused one holds one zero.
        fn bytes<T: bytemuck::Pod + bytemuck::Zeroable>(items: &[T]) -> Vec<u8> {
            if items.is_empty() {
                bytemuck::bytes_of(&T::zeroed()).to_vec()
            } else {
                bytemuck::cast_slice(items).to_vec()
            }
        }
        let buffer = |label: &str, contents: &[u8], usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents,
                usage,
            })
        };
        let uniform = buffer(
            "laser-uniform",
            bytemuck::bytes_of(&uniform),
            wgpu::BufferUsages::UNIFORM,
        );
        let beam_buffer = buffer("laser-beams", &bytes(&beams), wgpu::BufferUsages::STORAGE);
        let sheet_buffer = buffer("laser-sheets", &bytes(&sheets), wgpu::BufferUsages::STORAGE);
        let window_buffer = buffer(
            "laser-windows",
            &bytes(&windows),
            wgpu::BufferUsages::STORAGE,
        );
        let medium = buffer(
            "laser-medium",
            bytemuck::bytes_of(&input.medium),
            wgpu::BufferUsages::UNIFORM,
        );
        let matrices: Vec<[[f32; 4]; 4]> = input
            .scans
            .iter()
            .map(|scan| depth_matrix(scan).to_cols_array_2d())
            .collect();
        let matrices = buffer(
            "laser-depth-matrices",
            &bytes(&matrices),
            wgpu::BufferUsages::STORAGE,
        );
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("laser"),
            layout: &self.layout,
            entries: &[
                crate::gpu::binding(0, uniform.as_entire_binding()),
                crate::gpu::binding(1, beam_buffer.as_entire_binding()),
                crate::gpu::binding(2, sheet_buffer.as_entire_binding()),
                crate::gpu::binding(3, medium.as_entire_binding()),
                crate::gpu::binding(
                    4,
                    wgpu::BindingResource::TextureView(&input.haze_field.view),
                ),
                crate::gpu::binding(5, wgpu::BindingResource::Sampler(&input.haze_field.sampler)),
                crate::gpu::binding(
                    crate::haze_sim::BINDING,
                    wgpu::BindingResource::TextureView(input.haze_sim),
                ),
                crate::gpu::binding(6, wgpu::BindingResource::TextureView(input.depth)),
                crate::gpu::binding(7, matrices.as_entire_binding()),
                crate::gpu::binding(8, window_buffer.as_entire_binding()),
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("lasers"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        pass.set_bind_group(0, &bind_group, &[]);
        if !sheets.is_empty() {
            pass.set_pipeline(&self.sheets);
            pass.draw(0..sheets.len() as u32, 0..1);
        }
        if !beams.is_empty() {
            pass.set_pipeline(&self.beams);
            pass.draw(0..6 * BEAM_PIECES, 0..beams.len() as u32);
        }
        if !windows.is_empty() {
            pass.set_pipeline(&self.windows);
            pass.draw(0..6, 0..windows.len() as u32);
        }
    }
}

/// Pieces `vs_beam` cuts a beam's strip into along its length, so its width
/// follows its distance from the camera and from the projector.
const BEAM_PIECES: u32 = 16;

pub(crate) const GAIN: f32 = crate::photometry::LASER_GAIN;

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(points: Vec<LaserPoint>) -> LaserScan {
        LaserScan {
            origin: Vec3::ZERO,
            forward: Vec3::Y,
            right: Vec3::X,
            up: Vec3::Z,
            half_angle: 30.0,
            // Each diode gives one unit, so light is the share of the time.
            light: [Vec3::X, Vec3::Y, Vec3::Z],
            beam_m: 0.004,
            divergence: 0.0015,
            window: glam::Vec2::new(0.1, 0.04),
            rate: 30_000.0,
            points,
            phase: 0.0,
        }
    }

    fn dot(x: f32, lit: bool) -> LaserPoint {
        LaserPoint {
            x,
            y: 0.0,
            rgb: if lit { [1.0; 3] } else { [0.0; 3] },
        }
    }

    #[test]
    fn within_agrees_with_the_angle() {
        let limit = BEAM_ANGLE;
        for turn in [0.0, 0.01, 0.5, 0.99, 1.01, 2.0, 50.0, 400.0] {
            let turn = turn * limit;
            let (a, b) = (Vec3::Y, Vec3::new(turn.sin(), turn.cos(), 0.0));
            assert_eq!(
                within(a, b, limit.tan()),
                angle(a, b) < limit,
                "{turn} rad against {limit}"
            );
        }
    }

    #[test]
    fn dwells_make_beams() {
        let mut points = Vec::new();
        for x in [-0.5, 0.5] {
            points.extend(std::iter::repeat_n(dot(x, false), 24));
            points.extend(std::iter::repeat_n(dot(x, true), 40));
        }
        let (beams, sheets) = light(&scan(points));
        assert!(sheets.is_empty(), "{sheets:?}");
        let mut xs: Vec<i32> = beams
            .iter()
            .map(|b| (b.direction.x * 10.0).round() as i32)
            .collect();
        xs.sort_unstable();
        xs.dedup();
        assert_eq!(xs.len(), 2, "{beams:?}");
    }

    #[test]
    fn a_slow_sweep_spreads_its_light() {
        let points: Vec<LaserPoint> = (0..1000)
            .map(|i| dot(i as f32 / 1000.0 - 0.5, true))
            .collect();
        let (beams, _) = light(&scan(points));
        let most = beams.iter().map(|b| b.power.x).fold(0.0, f32::max);
        assert!(most < 0.05, "{most}");
    }

    #[test]
    fn sweeps_make_dim_sheets() {
        let points: Vec<LaserPoint> = (0..100).map(|i| dot(i as f32 / 50.0 - 1.0, true)).collect();
        let (beams, sheets) = light(&scan(points));
        assert!(sheets.len() > 50, "{}", sheets.len());
        let beam_power: f32 = beams.iter().map(|b| b.power.x).sum();
        let sheet_power: f32 = sheets.iter().map(|s| s.density.x * s.angle()).sum();
        assert!(sheet_power > beam_power, "{sheet_power} {beam_power}");
    }

    #[test]
    fn an_even_sweep_is_an_even_sheet() {
        // 0.02 of the field a point, the planner's pace for a lit line; back
        // in black, held still at either end, as the planner plays it.
        let mut points = vec![dot(-0.6, false); 10];
        points.extend((0..60).map(|i| dot(i as f32 * 0.02 - 0.6, true)));
        points.extend(vec![dot(0.6, false); 10]);
        points.extend((0..30).map(|i| dot(0.56 - i as f32 * 0.04, false)));
        let (_, sheets) = light(&scan(points));
        // A stripe is a piece brighter or dimmer than the pieces beside it.
        // The mirrors still speeding up out of the turn change the light
        // gradually, which is no stripe.
        let middle = &sheets[sheets.len() / 4..sheets.len() * 3 / 4];
        // Over a point's worth of pieces, as an eye sees a fan: no stripes.
        let mean: Vec<f32> = middle
            .windows(GALVO_STEPS)
            .map(|w| w.iter().map(|s| s.density.x).sum::<f32>())
            .collect();
        for pair in mean.windows(2) {
            let ratio = pair[1] / pair[0];
            assert!((ratio - 1.0).abs() < 0.005, "{ratio}");
        }
        // Within a point the mirrors chase it and ease off: a ripple at the
        // point rate, a few percent of a 30 kHz staircase through a 4 kHz
        // mirror, and a fraction of a degree across.
        for pair in middle.windows(2) {
            let ratio = pair[1].density.x / pair[0].density.x;
            assert!((ratio - 1.0).abs() < 0.05, "{ratio}");
        }
    }

    #[test]
    fn the_window_holds_the_lit_share() {
        let mut points = vec![dot(0.0, true); 50];
        points.extend(vec![dot(0.0, false); 50]);
        let (beams, _) = light(&scan(points));
        let total: f32 = beams.iter().map(|b| b.power.x).sum();
        assert!((total - 0.5).abs() < 0.05, "{total}");
    }

    #[test]
    fn a_short_scan_holds_steady_across_phases() {
        let mut points = Vec::new();
        for x in [-0.5, 0.0, 0.5] {
            points.extend(std::iter::repeat_n(dot(x, false), 24));
            points.extend(std::iter::repeat_n(dot(x, true), 100));
        }
        let n = points.len();
        let mut s = scan(points);
        let powers = |s: &LaserScan| -> Vec<i32> {
            let mut by_x = [0.0f32; 3];
            for beam in light(s).0 {
                let i = ((beam.direction.x * 4.0).round() as i32 + 1) as usize;
                by_x[i] += beam.power.x;
            }
            by_x.iter().map(|p| (p * 1000.0).round() as i32).collect()
        };
        s.phase = 0.0;
        let first = powers(&s);
        for phase in (0..n).step_by(37) {
            s.phase = phase as f32;
            assert_eq!(powers(&s), first, "phase {phase}");
        }
    }

    #[test]
    fn a_long_scan_changes_smoothly_with_phase() {
        let mut points = Vec::new();
        for x in [-0.5, 0.5] {
            points.extend(std::iter::repeat_n(dot(x, false), 24));
            points.extend(std::iter::repeat_n(dot(x, true), 1500));
        }
        let mut s = scan(points);
        let left = |s: &LaserScan| -> f32 {
            light(s)
                .0
                .iter()
                .filter(|b| b.direction.x < 0.0)
                .map(|b| b.power.x)
                .sum()
        };
        let mut previous = left(&s);
        for phase in 1..3048 {
            s.phase = phase as f32;
            let now = left(&s);
            assert!(
                (now - previous).abs() < 0.01,
                "phase {phase}: {previous} to {now}"
            );
            previous = now;
        }
    }

    #[test]
    fn a_step_settles() {
        let mut galvo = Galvo::new(-0.5, 0.0);
        let path: Vec<f32> = (0..300).map(|_| galvo.follow(dot(0.5, true))[0]).collect();
        let most = path.iter().copied().fold(f32::MIN, f32::max);
        assert!(most > 0.5 && most < 0.5 + 0.1, "overshoots to {most}");
        let end = path.last().copied().unwrap_or(0.0);
        assert!((end - 0.5).abs() < 1e-4, "ends at {end}");
    }

    fn galvo_of(direction: Vec3) -> [f32; 2] {
        let angle = |c: f32| c.atan2(direction.y).to_degrees() / 30.0;
        [angle(direction.x), angle(direction.z)]
    }

    fn square(side: usize) -> Vec<LaserPoint> {
        let corners = [[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]];
        (0..4)
            .flat_map(|edge| {
                let [a, b] = [corners[edge], corners[(edge + 1) % 4]];
                (0..side).map(move |i| {
                    let t = i as f32 / side as f32;
                    LaserPoint {
                        x: a[0] + (b[0] - a[0]) * t,
                        y: a[1] + (b[1] - a[1]) * t,
                        rgb: [1.0; 3],
                    }
                })
            })
            .collect()
    }

    fn off(sheet: &Sheet, at: [f32; 2]) -> f32 {
        let [x, y] = galvo_of(sheet.to);
        ((x - at[0]).powi(2) + (y - at[1]).powi(2)).sqrt()
    }

    #[test]
    fn a_fast_square_has_round_bright_corners() {
        let corner = [0.5, 0.5];
        let miss = |sheets: &[Sheet]| {
            sheets
                .iter()
                .map(|s| off(s, corner))
                .fold(f32::MAX, f32::min)
        };
        let (_, fast) = light(&scan(square(10)));
        let (_, slow) = light(&scan(square(200)));
        let (fast_miss, slow_miss) = (miss(&fast), miss(&slow));
        assert!(fast_miss > 10.0 * slow_miss, "{fast_miss} vs {slow_miss}");
        let brightest = |at: [f32; 2]| {
            fast.iter()
                .filter(|s| off(s, at) < 0.15)
                .map(|s| s.density.x)
                .fold(0.0, f32::max)
        };
        let (round, middle) = (brightest(corner), brightest([0.0, 0.5]));
        assert!(round > 1.2 * middle, "{round} vs {middle}");
    }

    #[test]
    fn galvo_coordinates_follow_the_field() {
        let s = scan(vec![]);
        assert!(s.direction(0.0, 0.0).abs_diff_eq(Vec3::Y, 1e-6));
        let edge = s.direction(1.0, 0.0);
        assert!((edge.angle_between(Vec3::Y).to_degrees() - 30.0).abs() < 1e-3);
        assert!(s.direction(0.0, 1.0).z > 0.0);
    }

    #[test]
    fn no_points_no_light() {
        let (beams, sheets) = light(&scan(vec![]));
        assert!(beams.is_empty() && sheets.is_empty());
    }
}
