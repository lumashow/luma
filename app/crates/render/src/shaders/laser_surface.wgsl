// A projector is a point that sends its light out in a few directions at a
// time. Over the eye's window, the light it sends through each texel of its
// emission map is known, and so is the first thing its light meets in each
// direction (its depth map). A surface lit by it is the one its depth map
// holds there, and its irradiance is the light through that texel over the
// texel's solid angle, times the cosine at the surface, over the distance
// squared. So a beam's texel is the dot where it lands, a sheet's line of
// texels the line it draws across a wall, and both stop at what stands in
// front: a surface behind a truss chord is in its shadow.
//
// A texel of the square map, `side` wide in tangents, spans
// side² / (1 + u² + v²)^(3/2) steradians at tangents (u, v) off the middle.
//
// A beam's dot is not its texel. A texel spans milliradians, many beams'
// widths over a wide scan, so a texel-sized dot is a soft square far larger
// than the light. Each finest texel also holds where in it its beams land
// (`laser_centre`), and a beam's light is drawn there as a Gaussian as wide
// as the beam is where it lands: its radius at the aperture plus its spread
// over the distance. A sheet's light runs along its line and stays in its
// texels, read bilinearly.
//
// A dot is a few centimetres across, often less than a pixel. Read at the
// pixel's middle it would be there or not by chance, and flicker as either
// moved. So the Gaussian is widened by the patch the surface stands for (a
// pixel's footprint, a bounce disc), keeping its light. Once the patch or
// the dot is wider than a texel or so, the surface reads the map averaged
// over it instead, from the level whose texels are that wide: the dot's
// light spread over the patch, all of it and no more.

struct LaserProjector {
    matrix: mat4x4<f32>,
    // xyz: the aperture; w: how far off the middle the maps reach, as a
    // tangent.
    origin: vec4<f32>,
    // x: the beam's radius where it leaves, metres; y: half the angle it
    // spreads by, radians.
    beam: vec4<f32>,
};

@group(3) @binding(21) var laser_emission: texture_2d_array<f32>;
@group(3) @binding(22) var laser_depth: texture_depth_2d_array;
@group(3) @binding(23) var<storage, read> laser_projectors: array<LaserProjector>;
@group(3) @binding(24) var laser_sampler: sampler;
@group(3) @binding(25) var laser_centre: texture_2d_array<f32>;

// Below this Gaussian width, in finest texels, dots are drawn as Gaussians;
// above twice it, from the averaged levels; between, a blend of the two.
const LASER_DOT_TEXELS: f32 = 0.75;

fn laser_luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// A finest texel's light, split into the share its beams carry (rgb) and
// their luminance-weighted offset in the texel (centre). Clamped to the map.
struct LaserTexel {
    light: vec3<f32>,
    beams: f32,
    centre: vec4<f32>,
};

fn laser_texel(layer: u32, texel: vec2<i32>) -> LaserTexel {
    let q = clamp(texel, vec2<i32>(0), vec2<i32>(i32(LASER_EMISSION_SIZE) - 1));
    let light = textureLoad(laser_emission, q, layer, 0).rgb;
    let centre = textureLoad(laser_centre, q, layer, 0);
    let beams = clamp(centre.z / max(laser_luminance(light), 1e-6), 0.0, 1.0);
    return LaserTexel(light, beams, centre);
}

// The light per finest texel's area at `at` (texels, middles at i + 0.5):
// sheets bilinear from their texels, beams as Gaussians of width `sigma`
// texels at their own place.
fn laser_dots(layer: u32, at: vec2<f32>, sigma: f32) -> vec3<f32> {
    let p = at - 0.5;
    let low = vec2<i32>(floor(p));
    let f = p - floor(p);
    var sheets = vec3<f32>(0.0);
    for (var k = 0u; k < 4u; k += 1u) {
        let step = vec2<i32>(i32(k & 1u), i32(k >> 1u));
        let t = laser_texel(layer, low + step);
        let w = select(1.0 - f.x, f.x, step.x == 1) * select(1.0 - f.y, f.y, step.y == 1);
        sheets += t.light * (1.0 - t.beams) * w;
    }
    var beams = vec3<f32>(0.0);
    let middle = vec2<i32>(floor(at));
    let spread = 2.0 * sigma * sigma;
    for (var dy = -2; dy <= 2; dy += 1) {
        for (var dx = -2; dx <= 2; dx += 1) {
            let texel = middle + vec2<i32>(dx, dy);
            if any(texel < vec2<i32>(0)) || any(texel >= vec2<i32>(i32(LASER_EMISSION_SIZE))) {
                continue;
            }
            let t = laser_texel(layer, texel);
            if t.centre.z <= 0.0 {
                continue;
            }
            let d = vec2<f32>(texel) + 0.5 + t.centre.xy / t.centre.z - at;
            beams += t.light * t.beams * exp(-dot(d, d) / spread);
        }
    }
    return sheets + beams / (3.14159265 * spread);
}

// Where `world` is in `projector`'s maps, 0 to 1 down from the top left.
fn laser_map_uv(projector: LaserProjector, world: vec3<f32>) -> vec2<f32> {
    let clip = projector.matrix * vec4<f32>(world, 1.0);
    let ndc = clip.xy / max(clip.w, 1e-4);
    return vec2<f32>(ndc.x, -ndc.y) * 0.5 + 0.5;
}

// The lasers' irradiance on a surface at `world` facing `n`, in the
// renderer's units, averaged over the patch `across` and `down` span from
// it.
fn laser_irradiance(world: vec3<f32>, n: vec3<f32>, across: vec3<f32>, down: vec3<f32>) -> vec3<f32> {
    var total = vec3<f32>(0.0);
    // With no projector the buffer holds one of zeros, behind every point.
    for (var i = 0u; i < arrayLength(&laser_projectors); i += 1u) {
        let projector = laser_projectors[i];
        let clip = projector.matrix * vec4<f32>(world, 1.0);
        if clip.w <= LASER_DEPTH_NEAR {
            continue;
        }
        let ndc = clip.xy / clip.w;
        if any(abs(ndc) >= vec2<f32>(1.0)) {
            continue;
        }
        let toward = projector.origin.xyz - world;
        let squared = dot(toward, toward);
        let facing = dot(n, toward) * inverseSqrt(squared);
        if facing <= 0.0 {
            continue;
        }
        let uv = vec2<f32>(ndc.x, -ndc.y) * 0.5 + 0.5;
        let depth_texel = min(vec2<u32>(uv * f32(LASER_DEPTH_SIZE)), vec2<u32>(LASER_DEPTH_SIZE - 1u));
        let stored = textureLoad(laser_depth, depth_texel, i, 0);
        // Reverse-Z depth back to distance along the axis (`laser.wgsl`).
        let r = LASER_DEPTH_NEAR / (LASER_DEPTH_FAR - LASER_DEPTH_NEAR);
        let first = r * LASER_DEPTH_FAR / (stored + r);
        // The map holds a texel's middle: a surface seen at a slant is
        // further off it the more it slants.
        let slack = 0.05 + clip.w * 4.0 / f32(LASER_DEPTH_SIZE) / max(facing, 0.2);
        if clip.w > first + slack {
            continue;
        }
        // The patch in the map, in texels of its finest level.
        let wide = max(
            length(laser_map_uv(projector, world + across) - uv),
            length(laser_map_uv(projector, world + down) - uv),
        ) * f32(LASER_EMISSION_SIZE);
        let side = 2.0 * projector.origin.w / f32(LASER_EMISSION_SIZE);
        // The beam where it lands, in texels: a 1/e² radius of `radius`
        // metres is a Gaussian of half that, `clip.w` metres down the axis.
        let radius = projector.beam.x + sqrt(squared) * projector.beam.y;
        let beam = 0.5 * radius / max(clip.w, 1e-4) / side;
        // The patch as a box's spread, added to the beam's.
        let sigma = sqrt(beam * beam + wide * wide / 12.0);
        let averaged = smoothstep(LASER_DOT_TEXELS, 2.0 * LASER_DOT_TEXELS, sigma);
        // The light through a finest texel's area at this point.
        var light = vec3<f32>(0.0);
        // Most of a wide scan is dark: one read of the level whose filtered
        // texel spans more than the dots' 5 × 5 search says whether any
        // light is near before the search runs.
        let near = textureSampleLevel(laser_emission, laser_sampler, uv, i, 3.0).rgb;
        if averaged < 1.0 && any(near != vec3<f32>(0.0)) {
            light += (1.0 - averaged) * laser_dots(i, uv * f32(LASER_EMISSION_SIZE), sigma);
        }
        if averaged > 0.0 {
            let level = log2(max(max(wide, 2.0 * beam), 1.0));
            light += averaged * textureSampleLevel(laser_emission, laser_sampler, uv, i, level).rgb;
        }
        let tangents = ndc * projector.origin.w;
        let solid_angle = side * side / pow(1.0 + dot(tangents, tangents), 1.5);
        total += light / solid_angle * facing / squared;
    }
    return total * LASER_GAIN;
}
