// Everything expensive already happened in the tables; this is two texture
// samples and a disc test. Group 2 is bound with 1x1 placeholders and
// `sun.w = 0` whenever a frame has no sky, so the composite has one pipeline.

@group(2) @binding(0) var sky_transmittance_lut: texture_2d<f32>;
@group(2) @binding(1) var sky_skyview_lut: texture_2d<f32>;
@group(2) @binding(2) var sky_sampler: sampler;
@group(2) @binding(3) var<uniform> sky: SkyUniform;
// The cloud layer as the camera sees it this frame, over the whole output
// (`atmosphere_cloud_view.wgsl`): a clear texel is (0, 0, 0, 1), and a sky
// without clouds binds exactly that.
@group(2) @binding(4) var sky_clouds: texture_2d<f32>;
@group(2) @binding(5) var sky_clouds_sampler: sampler;
// The layer's shadow map, for the sun in the air (`cloud_shadow.wgsl`).
@group(2) @binding(6) var sky_cloud_shadow: texture_2d<f32>;

fn sky_cloud_shadow_at(world: vec3<f32>) -> f32 {
    return cloud_shadow_at(sky_cloud_shadow, sky_sampler, sky.shadow, sky.sun.xyz, world);
}

/// The solar disc's radiance, in the same solar-irradiance units the tables
/// use: unit irradiance spread over the disc's solid angle.
const SUN_DISC_RADIANCE: f32 = 1.0 / 6.807e-5;
/// Limb darkening at 550 nm, the usual quadratic fit. Without it the disc is a
/// flat sticker; with it the rim falls off the way a photograph's does.
const SUN_LIMB: f32 = 0.6;

//
// Stars, and the faint glow of the upper air (airglow) behind them, at their
// own brightness: by day the sky is four orders brighter and hides them, at
// night they are what is left. A star is a point: its light is spread over
// the pixel it falls in, so its brightness does not depend on the view.
//
// One star a cell of a cube-mapped grid, STAR_CELLS on a face's side, with
// a magnitude drawn so that as many are brighter than m as in the real sky:
// N(< m) = 10^(0.5 m + 0.7), about 16 brighter than 1 and 5000 than 6.
const STAR_CELLS: u32 = 100u;
/// A magnitude-0 star's irradiance, 2.54e-6 lx, in the tables' units: the
/// sun's 1.27e5 lx above the air.
const STAR_ZERO_MAGNITUDE: f32 = 2.0e-11;
/// The brightest a star is drawn: Sirius.
const STAR_BRIGHTEST: f32 = -1.46;
/// The moonless night sky away from towns, about 2e-4 cd/m², in the
/// tables' units, slightly green (the oxygen line at 558 nm).
const AIRGLOW: vec3<f32> = vec3<f32>(1.3e-9, 1.6e-9, 1.4e-9);

fn star_hash(v_in: vec3<u32>) -> vec4<f32> {
    // PCG 3D (Jarzynski & Olano 2020), and a fourth lane from it.
    var v = v_in * 1664525u + 1013904223u;
    v.x += v.y * v.z;
    v.y += v.z * v.x;
    v.z += v.x * v.y;
    v ^= v >> vec3<u32>(16u);
    v.x += v.y * v.z;
    v.y += v.z * v.x;
    v.z += v.x * v.y;
    let w = (v.x ^ (v.y >> 7u)) * 747796405u + v.z;
    return vec4<f32>(vec4<u32>(v, w) >> vec4<u32>(8u)) / 16777216.0;
}

/// The cube face `dir` points through (0..5) and where on it, -1 to 1.
fn star_face(dir: vec3<f32>) -> vec3<f32> {
    let a = abs(dir);
    if a.x >= a.y && a.x >= a.z {
        return vec3<f32>(select(1.0, 0.0, dir.x > 0.0), dir.yz / a.x);
    }
    if a.y >= a.z {
        return vec3<f32>(select(3.0, 2.0, dir.y > 0.0), dir.xz / a.y);
    }
    return vec3<f32>(select(5.0, 4.0, dir.z > 0.0), dir.xy / a.z);
}
fn star_direction(face: u32, p: vec2<f32>) -> vec3<f32> {
    let s = select(-1.0, 1.0, (face & 1u) == 0u);
    switch face / 2u {
        case 0u: { return normalize(vec3<f32>(s, p)); }
        case 1u: { return normalize(vec3<f32>(p.x, s, p.y)); }
        default: { return normalize(vec3<f32>(p, s)); }
    }
}

/// The stars' radiance along `dir`, above the air, for a pixel `pixel`
/// radians across.
fn sky_stars(dir: vec3<f32>, pixel: f32) -> vec3<f32> {
    let at = star_face(dir);
    let face = u32(at.x);
    let cells = f32(STAR_CELLS);
    let cell = vec2<i32>(floor((at.yz * 0.5 + 0.5) * cells));
    let count = 6.0 * cells * cells;
    let sigma = 0.7 * max(pixel, 1e-5);
    var light = vec3<f32>(0.0);
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let c = cell + vec2<i32>(dx, dy);
            if any(c < vec2<i32>(0)) || any(c >= vec2<i32>(i32(STAR_CELLS))) {
                continue;
            }
            let h = star_hash(vec3<u32>(vec2<u32>(c), face));
            let star = star_direction(face, (vec2<f32>(c) + h.xy) / cells * 2.0 - 1.0);
            let offset = dir - star;
            let falloff = exp(-dot(offset, offset) / (2.0 * sigma * sigma));
            if falloff < 1e-4 {
                continue;
            }
            let magnitude = max((log2(max(h.z, 1e-9) * count) * 0.30103 - 0.7) / 0.5, STAR_BRIGHTEST);
            let irradiance = STAR_ZERO_MAGNITUDE * exp2(-1.328771 * magnitude);
            // Cool red giants to hot blue stars, luminance one.
            let colour = mix(vec3<f32>(1.25, 0.95, 0.72), vec3<f32>(0.82, 0.95, 1.25), h.w);
            let tint = colour / dot(colour, vec3<f32>(0.2126, 0.7152, 0.0722));
            light += tint * irradiance * falloff / (6.2831853 * sigma * sigma);
        }
    }
    return light;
}

/// Exposed sky radiance along a world-space view direction, disc included,
/// seen through this frame's clouds at output coordinate `uv`, for a pixel
/// `pixel` radians across.
fn sky_radiance(direction: vec3<f32>, uv: vec2<f32>, pixel: f32) -> vec3<f32> {
    let dir = normalize(direction);
    let sun_dir = normalize(sky.sun.xyz);
    let radius = sky_view_radius(sky);
    let coords = skyview_coords(sun_dir, dir);
    var radiance = table_load(textureSampleLevel(
        sky_skyview_lut,
        sky_sampler,
        skyview_uv(radius, coords.y, coords.x),
        0.0,
    ).rgb);

    let cos_sun = dot(dir, sun_dir);
    let cos_edge = sky.params.w;
    // A ray that meets the ground first sees no disc. The transmittance
    // table's parameterisation covers only rays that escape, so without this
    // the set sun comes back as a white dot on a dark ground.
    let clear = ray_sphere_distance(radius, dir.z, GROUND_RADIUS_KM) < 0.0;
    var disc = vec3<f32>(0.0);
    if cos_sun > cos_edge && clear {
        // One texel of the sky table is about a degree; softening the rim over
        // a tenth of the disc is what keeps it from aliasing into a polygon.
        let angle = acos(clamp(cos_sun, -1.0, 1.0));
        let edge = acos(clamp(cos_edge, -1.0, 1.0));
        let t = clamp(angle / max(edge, 1e-6), 0.0, 1.0);
        let limb = 1.0 - SUN_LIMB * (1.0 - sqrt(max(0.0, 1.0 - t * t)));
        let coverage = 1.0 - smoothstep(0.9, 1.0, t);
        // The disc is seen through the whole atmosphere above it, which is what
        // turns it orange at four degrees and red at zero.
        let transmittance =
            transmittance_to_top(sky_transmittance_lut, sky_sampler, radius, dir.z);
        disc = SUN_DISC_RADIANCE * limb * coverage * transmittance;
    }
    // The sky behind the clouds. The disc is four orders brighter than the
    // sky and smaller than a cloud texel, so an interpolated leak at a
    // cloud's edge would show it. It takes the lesser of the traced layer
    // and the shadow map at the camera — the sun the stage stands in — so
    // it shows only where both see it.
    let clouds = textureSampleLevel(sky_clouds, sky_clouds_sampler, uv, 0.0);
    let sun_through = min(clouds.a, sky_cloud_shadow_at(sky.camera.xyz * 1000.0));
    // `clouds.rgb` is below zero where cloud shadows cross the air in front
    // (`atmosphere_cloud_view.wgsl`); the sum is not.
    // The night sky, through the air above (none below the horizon) and
    // behind the clouds.
    let above = transmittance_to_top(sky_transmittance_lut, sky_sampler, radius, dir.z);
    let night = (sky_stars(dir, pixel) + AIRGLOW) * above * clouds.a;
    radiance = max(radiance * clouds.a + table_load(clouds.rgb), vec3<f32>(0.0)) + disc * sun_through + night;
    return radiance * sky_unit(sky);
}
