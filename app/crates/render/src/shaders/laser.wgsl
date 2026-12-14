// A beam is a line from the projector: drawn as a strip that faces the
// camera, at least a pixel or so wide so it never flickers to nothing. The
// light a camera ray picks up crossing it is the beam's power times the
// haze's scattering, spread over the strip's width and divided by how
// sideways the ray crosses it.
//
// A sheet is a fan of light from the projector: drawn as its triangle,
// both faces. Its power per radian spreads over a distance `r` from the
// projector as power per metre `density / r`, and a ray crossing it at a
// grazing angle picks up more of it.
//
// Both lose light to the haze on the way out from the projector and on the
// way to the camera. What they scatter is the haze's own density where the
// light is (`medium.wgsl`), so a beam or sheet shows the clouds and wisps
// the fixtures' beams do, moving with the same wind.
//
// Haze has eddies down to centimetres. A cone metres wide averages them
// away; a beam millimetres wide samples one line through them, so it shows
// them: `medium_wisps`, the fine end of the haze's own field.
//
// A beam widens as it goes, and fades to nothing across its width, so its
// edges blend into the pixels they cross instead of stepping.
//
// A projector's exit window glows: its optics scatter some of the light out
// of the beams, and that leaves through the whole glass. Its radiance toward
// the camera is the intensity the aperture's glow has that way over the
// glass's area as the camera sees it, so its light at the camera is the
// light it sends there, however near or far.
//
// Light stops at the first thing it meets. Each projector has a depth map
// from its aperture (`laser.rs`, `Depth`), and a beam or sheet sends no
// light past what the map holds in its direction: a beam ends on the wall
// it hits, and a truss chord across a sheet leaves a shadow in it.

struct Uniform {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    // x: extinction σ (1/m); y unused; z: gain; w: range (m).
    haze: vec4<f32>,
    // Pixels across and down.
    viewport: vec4<f32>,
};

struct BeamInstance {
    // w: half its thickness at the projector, metres.
    origin: vec4<f32>,
    // w: half the angle it spreads by, radians.
    direction: vec4<f32>,
    power: vec4<f32>,
};

struct WindowInstance {
    centre: vec4<f32>,
    across: vec4<f32>,
    up: vec4<f32>,
    forward: vec4<f32>,
    intensity: vec4<f32>,
};

struct SheetVertex {
    position: vec4<f32>,
    normal: vec4<f32>,
    origin: vec4<f32>,
    density: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: Uniform;
@group(0) @binding(1) var<storage, read> beams: array<BeamInstance>;
@group(0) @binding(2) var<storage, read> sheets: array<SheetVertex>;
@group(0) @binding(3) var<uniform> medium: ProceduralMedium;
@group(0) @binding(4) var haze_noise_field: texture_3d<f32>;
@group(0) @binding(5) var haze_noise_sampler: sampler;
@group(0) @binding(6) var projector_depth: texture_depth_2d_array;
@group(0) @binding(7) var<storage, read> projector_matrices: array<mat4x4<f32>>;
@group(0) @binding(8) var<storage, read> windows: array<WindowInstance>;

// The strip is at least this many pixels wide: enough for its fade across
// to blend into the pixels rather than alias.
const MIN_PIXELS: f32 = 2.5;
// `PIECES`, the pieces a beam's strip is cut into along its length, comes
// from `laser.rs`.
// The most a grazing ray multiplies the light, so an edge-on sheet or a
// beam seen end-on stays finite.
const GRAZE: f32 = 0.05;

// How much of projector `projector`'s light reaches `world`: 1 short of the
// first surface in its direction, 0 past it, fading over a few centimetres
// so the end does not alias.
fn reaches(projector: u32, world: vec3<f32>) -> f32 {
    let clip = projector_matrices[projector] * vec4<f32>(world, 1.0);
    // Behind the aperture, or outside the scan: nothing in the map there.
    if clip.w <= DEPTH_NEAR { return 0.0; }
    let ndc = clip.xy / clip.w;
    if any(abs(ndc) >= vec2<f32>(1.0)) { return 1.0; }
    let uv = vec2<f32>(ndc.x, -ndc.y) * 0.5 + 0.5;
    let texel = min(vec2<u32>(uv * f32(DEPTH_SIZE)), vec2<u32>(DEPTH_SIZE - 1u));
    let stored = textureLoad(projector_depth, texel, projector, 0);
    // Reverse-Z: depth r·(far/d − 1) at distance d along the axis, with
    // r = near/(far − near). A cleared texel (0) is the far plane.
    let r = DEPTH_NEAR / (DEPTH_FAR - DEPTH_NEAR);
    let surface = r * DEPTH_FAR / (stored + r);
    // A texel's depth is its middle's: a surface seen at a slant is off by
    // about a texel's width there, which grows with distance.
    let slack = 0.03 + clip.w * 2.0 / f32(DEPTH_SIZE);
    return clamp((surface + slack - clip.w) / slack, 0.0, 1.0);
}

// The haze's light at `world`, for light travelling along `along` that
// left `origin`, scattered toward the camera; `footprint` is the metres of
// it one pixel spans.
fn scattered(world: vec3<f32>, origin: vec3<f32>, along: vec3<f32>, footprint: f32) -> f32 {
    let sigma = u.haze.x;
    let to_camera = u.camera_pos.xyz - world;
    let toward = normalize(to_camera);
    let density = medium_density(medium, world) * medium_wisps(medium, world, footprint);
    let optical = laser_optical_depth(origin, world) + laser_optical_depth(world, u.camera_pos.xyz);
    return sigma * density * u.haze.z * haze_phase(dot(along, toward)) * exp(-optical);
}

// The haze's optical depth between two points, as the fixtures' beams take
// it (`light_optical_depth` in `beam_transport.wgsl`): exact and free inside
// a uniform core, otherwise integrated through the medium, so light is lost
// only where there is haze: not through the clear air outside the room, the
// envelope's fade near its walls, or the thin parts of a cloudy field.
fn laser_optical_depth(a: vec3<f32>, b: vec3<f32>) -> f32 {
    let d = distance(a, b);
    if d <= 1e-4 { return 0.0; }
    if medium.shape.x <= 0.0 && medium_interior(medium, a) && medium_interior(medium, b) {
        return medium.min.w * d;
    }
    return medium_optical_depth(medium, a, (b - a) / d, d);
}

struct BeamOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) @interpolate(flat) instance: u32,
    @location(2) width: f32,
    // −1 to 1 across the strip.
    @location(3) across: f32,
};

@vertex
fn vs_beam(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> BeamOut {
    // Two triangles a piece: (along, side) at each corner.
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, -1.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    );
    let corner = corners[vertex % 6u];
    let along = (f32(vertex / 6u) + corner.x) / f32(PIECES);
    let beam = beams[instance];
    let direction = beam.direction.xyz;
    let r = along * u.haze.w;
    let world = beam.origin.xyz + direction * r;
    let half_width = beam.origin.w + r * beam.direction.w;
    let across = cross(direction, u.camera_pos.xyz - world);
    let reach = length(across);
    let side = select(vec3<f32>(0.0, 0.0, 1.0), across / max(reach, 1e-6), reach > 1e-5);
    let centre = u.view_proj * vec4<f32>(world, 1.0);
    let offset = (u.view_proj * vec4<f32>(side * half_width, 0.0)).xy;
    let pixels = length(offset * u.viewport.xy * 0.5) / max(centre.w, 1e-4);
    let widen = max(1.0, MIN_PIXELS * 0.5 / max(pixels, 1e-8));
    var out: BeamOut;
    out.clip = vec4<f32>(centre.xy + offset * corner.y * widen, centre.z, centre.w);
    out.world = world;
    out.instance = instance;
    out.width = 2.0 * half_width * widen;
    out.across = corner.y;
    return out;
}

@fragment
fn fs_beam(in: BeamOut) -> @location(0) vec4<f32> {
    let beam = beams[in.instance];
    let direction = beam.direction.xyz;
    let view = normalize(in.world - u.camera_pos.xyz);
    let sideways = max(length(cross(direction, view)), GRAZE);
    // A smooth bump across the strip whose mean is 1, so the beam's light
    // is the same however wide it is drawn.
    let edge = 1.0 - in.across * in.across;
    let profile = 1.875 * edge * edge;
    // `world` is the beam's middle all across the strip, so it changes
    // only along the beam.
    let footprint = length(fwidth(in.world));
    let light = beam.power.xyz * profile * scattered(in.world, beam.origin.xyz, direction, footprint)
        * reaches(u32(beam.power.w), in.world) / (sideways * in.width);
    return vec4<f32>(light, 0.0);
}

struct SheetOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) origin: vec3<f32>,
    @location(3) density: vec3<f32>,
    @location(4) @interpolate(flat) projector: u32,
};

@vertex
fn vs_sheet(@builtin(vertex_index) vertex: u32) -> SheetOut {
    let corner = sheets[vertex];
    var out: SheetOut;
    out.clip = u.view_proj * vec4<f32>(corner.position.xyz, 1.0);
    out.world = corner.position.xyz;
    out.normal = corner.normal.xyz;
    out.origin = corner.origin.xyz;
    out.density = corner.density.xyz;
    out.projector = u32(corner.density.w);
    return out;
}

@fragment
fn fs_sheet(in: SheetOut) -> @location(0) vec4<f32> {
    let out_from = in.world - in.origin;
    let r = max(length(out_from), 0.05);
    let view = normalize(in.world - u.camera_pos.xyz);
    let crossing = max(abs(dot(in.normal, view)), GRAZE);
    let footprint = length(fwidth(in.world));
    let light = in.density * scattered(in.world, in.origin, out_from / r, footprint)
        * reaches(in.projector, in.world) / (r * crossing);
    return vec4<f32>(light, 0.0);
}

struct WindowOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) @interpolate(flat) instance: u32,
    // How much larger than the glass it is drawn, so it never falls
    // between pixels.
    @location(2) @interpolate(flat) widen: f32,
};

// Pixels the window is drawn across at the least, each way.
const WINDOW_MIN_PIXELS: f32 = 1.5;

@vertex
fn vs_window(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> WindowOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, 1.0), vec2<f32>(-1.0, 1.0),
    );
    let corner = corners[vertex];
    let window = windows[instance];
    let centre = u.view_proj * vec4<f32>(window.centre.xyz, 1.0);
    let across_px = length((u.view_proj * vec4<f32>(window.across.xyz, 0.0)).xy * u.viewport.xy * 0.5)
        / max(centre.w, 1e-4);
    let up_px = length((u.view_proj * vec4<f32>(window.up.xyz, 0.0)).xy * u.viewport.xy * 0.5)
        / max(centre.w, 1e-4);
    let grow_across = max(1.0, WINDOW_MIN_PIXELS * 0.5 / max(across_px, 1e-8));
    let grow_up = max(1.0, WINDOW_MIN_PIXELS * 0.5 / max(up_px, 1e-8));
    let world = window.centre.xyz + window.across.xyz * corner.x * grow_across
        + window.up.xyz * corner.y * grow_up;
    var out: WindowOut;
    out.clip = u.view_proj * vec4<f32>(world, 1.0);
    out.world = world;
    out.instance = instance;
    out.widen = grow_across * grow_up;
    return out;
}

@fragment
fn fs_window(in: WindowOut) -> @location(0) vec4<f32> {
    let window = windows[in.instance];
    let to_camera = u.camera_pos.xyz - in.world;
    let distance = length(to_camera);
    let facing = dot(window.forward.xyz, to_camera) / max(distance, 1e-4);
    if facing <= 0.0 {
        return vec4<f32>(0.0);
    }
    let area = 4.0 * length(window.across.xyz) * length(window.up.xyz);
    let radiance = window.intensity.xyz / (area * facing * in.widen);
    return vec4<f32>(radiance * exp(-laser_optical_depth(in.world, u.camera_pos.xyz)), 0.0);
}
