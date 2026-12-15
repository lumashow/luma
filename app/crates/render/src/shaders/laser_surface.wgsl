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
// Neither a beam's dot nor a sheet's line is its texels. A texel spans
// milliradians, many beams' widths over a wide scan, so a texel-sized dot
// is a soft square far larger than the light, and a row of texels a line
// as wide as a texel that steps where the row does. So each finest texel
// also holds where in it the light passes (`laser_place`): where its beams
// land, and where its sheets' lines run and which way. A beam's light is
// drawn there as a Gaussian as wide as the beam is where it lands (its
// radius at the aperture plus its spread over the distance); a sheet's as
// a ridge along its line, as wide across it as the beam.
//
// A dot or a line is a few centimetres across, often less than a pixel.
// Read at the pixel's middle it would be there or not by chance, and
// flicker as either moved. So the Gaussian is widened by the patch the
// surface stands for (a pixel's footprint, a bounce disc), keeping its
// light: round a dot, the patch's spread every way; across a line, only its
// spread across it, since along it the line is the same light and a patch
// that slants along it widens it no more.
//
// Once a dot is wider than a texel or so, the surface reads the map
// averaged over it instead, from the level whose texels are that wide: the
// light spread over the patch, all of it and no more. A line is read from
// the level whose texels are about as wide as its ridge, the same way as
// at the finest: each coarser texel holds where its lines pass too, so a
// wide ridge stays centred on its line rather than on the level's grid.
// Beams and sheets have their own layers, so each is read at its own scale.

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
@group(3) @binding(25) var laser_place: texture_2d_array<f32>;

// Below this Gaussian width, in finest texels, dots and lines are drawn as
// Gaussians; above twice it, from the averaged levels; between, a blend of
// the two.
const LASER_DOT_TEXELS: f32 = 0.75;

fn laser_luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// The light per finest texel's area at `at` (texels, middles at i + 0.5)
// from the beams of `layer`: Gaussians of width `sigma` texels at their own
// place.
fn laser_dots(layer: u32, at: vec2<f32>, sigma: f32) -> vec3<f32> {
    var total = vec3<f32>(0.0);
    let middle = vec2<i32>(floor(at));
    let spread = 2.0 * sigma * sigma;
    for (var dy = -2; dy <= 2; dy += 1) {
        for (var dx = -2; dx <= 2; dx += 1) {
            let texel = middle + vec2<i32>(dx, dy);
            if any(texel < vec2<i32>(0)) || any(texel >= vec2<i32>(i32(LASER_EMISSION_SIZE))) {
                continue;
            }
            let place = textureLoad(laser_place, texel, layer, 0);
            if place.z <= 0.0 {
                continue;
            }
            let light = textureLoad(laser_emission, texel, layer, 0).rgb;
            let d = vec2<f32>(texel) + 0.5 + place.xy / place.z - at;
            total += light * exp(-dot(d, d) / spread);
        }
    }
    return total / (3.14159265 * spread);
}

// The unit direction a sheet's lines run in, from their doubled direction.
fn laser_line_direction(doubled: vec2<f32>) -> vec2<f32> {
    let angle = 0.5 * atan2(doubled.y, doubled.x);
    return vec2<f32>(cos(angle), sin(angle));
}

// A patch spanning `across` and `down` texels, as a box's variance along
// the unit `normal`.
fn laser_patch_variance(across: vec2<f32>, down: vec2<f32>, normal: vec2<f32>) -> f32 {
    let a = dot(across, normal);
    let d = dot(down, normal);
    return (a * a + d * d) / 12.0;
}

// Below this ridge width, in a level's texels, its 5 × 5 search holds all
// of a line's ridge that matters; lines are read from the finest level
// where it is.
const LASER_LINE_TEXELS: f32 = 0.5;

// The light per finest texel's area at `uv` from the sheets of `layer`,
// read at `level`: each texel's line as a ridge, a Gaussian across it as
// wide as the beam (`beam` finest texels) and the patch's spread across it
// (`across` and `down` finest texels), over the one texel of its longer
// axis whose light the texel holds. Neighbours along the line hold the
// texels before and after, and their pieces add to the whole line.
fn laser_lines(
    layer: u32,
    level: u32,
    uv: vec2<f32>,
    across: vec2<f32>,
    down: vec2<f32>,
    beam: f32,
) -> vec3<f32> {
    let size = i32(LASER_EMISSION_SIZE >> level);
    let scale = 1.0 / f32(1u << level);
    let at = uv * f32(size);
    var total = vec3<f32>(0.0);
    let middle = vec2<i32>(floor(at));
    for (var dy = -2; dy <= 2; dy += 1) {
        for (var dx = -2; dx <= 2; dx += 1) {
            let texel = middle + vec2<i32>(dx, dy);
            if any(texel < vec2<i32>(0)) || any(texel >= vec2<i32>(size)) {
                continue;
            }
            let light = textureLoad(laser_emission, texel, layer, i32(level)).rgb;
            let l = laser_luminance(light);
            if l <= 0.0 {
                continue;
            }
            let place = textureLoad(laser_place, texel, layer, i32(level)) / l;
            let t = laser_line_direction(place.zw);
            let normal = vec2<f32>(-t.y, t.x);
            let d = dot(at - (vec2<f32>(texel) + 0.5 + place.xy), normal);
            let variance = (beam * beam + laser_patch_variance(across, down, normal)) * scale * scale;
            let ridge = exp(-0.5 * d * d / variance) * inverseSqrt(6.2831853 * variance);
            // The texel holds the line over one texel of its longer axis:
            // as much light per texel of that axis, the cosine of the angle
            // between them less per texel of the line's own length.
            let lengthwise = abs(t.x) >= abs(t.y);
            let start = f32(select(texel.y, texel.x, lengthwise));
            let along = select(at.y, at.x, lengthwise);
            let piece = smoothstep(-0.5, 0.5, along - start) - smoothstep(-0.5, 0.5, along - start - 1.0);
            total += light * max(abs(t.x), abs(t.y)) * ridge * piece;
        }
    }
    return total;
}

// Where `world` is in `projector`'s maps, 0 to 1 down from the top left.
fn laser_map_uv(projector: LaserProjector, world: vec3<f32>) -> vec2<f32> {
    let clip = projector.matrix * vec4<f32>(world, 1.0);
    let ndc = clip.xy / max(clip.w, 1e-4);
    return vec2<f32>(ndc.x, -ndc.y) * 0.5 + 0.5;
}

// `projector`'s depth map at `uv`, between its four nearest texels' middles.
// Reverse-Z depth runs straight across a flat surface in the map, so this
// is that surface's own depth however it slants; a texel's alone is the
// depth at its middle, and a surface seen at a slant is far off that.
fn laser_depth_at(projector: u32, uv: vec2<f32>) -> f32 {
    let at = uv * f32(LASER_DEPTH_SIZE) - 0.5;
    let low = vec2<i32>(floor(at));
    let f = at - floor(at);
    let last = vec2<i32>(i32(LASER_DEPTH_SIZE) - 1);
    let d00 = textureLoad(laser_depth, clamp(low, vec2<i32>(0), last), projector, 0);
    let d10 = textureLoad(laser_depth, clamp(low + vec2<i32>(1, 0), vec2<i32>(0), last), projector, 0);
    let d01 = textureLoad(laser_depth, clamp(low + vec2<i32>(0, 1), vec2<i32>(0), last), projector, 0);
    let d11 = textureLoad(laser_depth, clamp(low + vec2<i32>(1, 1), vec2<i32>(0), last), projector, 0);
    return mix(mix(d00, d10, f.x), mix(d01, d11, f.x), f.y);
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
        let stored = laser_depth_at(i, uv);
        // Reverse-Z depth back to distance along the axis (`laser.wgsl`).
        let r = LASER_DEPTH_NEAR / (LASER_DEPTH_FAR - LASER_DEPTH_NEAR);
        let first = r * LASER_DEPTH_FAR / (stored + r);
        // Off a flat surface's own plane, only by the map's precision and
        // where the plane bends within a texel.
        let slack = 0.05 + clip.w * 4.0 / f32(LASER_DEPTH_SIZE) / max(facing, 0.2);
        if clip.w > first + slack {
            continue;
        }
        // The patch in the map, in texels of its finest level.
        let at = uv * f32(LASER_EMISSION_SIZE);
        let across_patch = (laser_map_uv(projector, world + across) - uv) * f32(LASER_EMISSION_SIZE);
        let down_patch = (laser_map_uv(projector, world + down) - uv) * f32(LASER_EMISSION_SIZE);
        let wide = max(length(across_patch), length(down_patch));
        let side = 2.0 * projector.origin.w / f32(LASER_EMISSION_SIZE);
        // The beam where it lands, in texels: a 1/e² radius of `radius`
        // metres is a Gaussian of half that, `clip.w` metres down the axis.
        let radius = projector.beam.x + sqrt(squared) * projector.beam.y;
        let beam = 0.5 * radius / max(clip.w, 1e-4) / side;
        // The light through a finest texel's area at this point.
        var light = vec3<f32>(0.0);

        // Beams, in layer `i`: the patch as a box's spread every way, added
        // to the beam's.
        let sigma = sqrt(beam * beam + wide * wide / 12.0);
        let averaged = smoothstep(LASER_DOT_TEXELS, 2.0 * LASER_DOT_TEXELS, sigma);
        // Most of a wide scan is dark: one read of the level whose filtered
        // texel spans more than the dots' 5 × 5 search says whether any
        // light is near before the search runs.
        let near = textureSampleLevel(laser_emission, laser_sampler, uv, i, 3.0).rgb;
        if averaged < 1.0 && any(near != vec3<f32>(0.0)) {
            light += (1.0 - averaged) * laser_dots(i, at, sigma);
        }
        if averaged > 0.0 {
            let level = log2(max(max(wide, 2.0 * beam), 1.0));
            light += averaged * textureSampleLevel(laser_emission, laser_sampler, uv, i, level).rgb;
        }

        // Sheets, in layer `n + i`: which way the lines near here run, read
        // over a little more than the search and the patch, says how wide
        // the patch is across them.
        let sheets = arrayLength(&laser_projectors) + i;
        let reach = log2(max(wide, 1.0)) + 2.0;
        let near_lines = laser_luminance(
            textureSampleLevel(laser_emission, laser_sampler, uv, sheets, reach).rgb,
        );
        if near_lines > 0.0 {
            let doubled = textureSampleLevel(laser_place, laser_sampler, uv, sheets, reach).zw;
            let t = laser_line_direction(doubled / near_lines);
            let spread = laser_patch_variance(across_patch, down_patch, vec2<f32>(-t.y, t.x));
            let ridge = sqrt(beam * beam + spread);
            // Between two levels, a blend of both, so the ridge widens
            // smoothly as the patch does.
            let level = clamp(log2(ridge / LASER_LINE_TEXELS), 0.0, f32(LASER_EMISSION_LEVELS - 1u));
            let finer = u32(level);
            let coarser = min(finer + 1u, LASER_EMISSION_LEVELS - 1u);
            let blend = level - f32(finer);
            light += (1.0 - blend) * laser_lines(sheets, finer, uv, across_patch, down_patch, beam);
            if blend > 0.0 {
                light += blend * laser_lines(sheets, coarser, uv, across_patch, down_patch, beam);
            }
        }
        let tangents = ndc * projector.origin.w;
        let solid_angle = side * side / pow(1.0 + dot(tangents, tangents), 1.5);
        total += light / solid_angle * facing / squared;
    }
    return total * LASER_GAIN;
}
