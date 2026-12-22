// The scene pass's view of the bounced light (`bounce.rs`): what the lit
// stage sends on to a surface, added to the sky probe's light.
//
// A pixel on a big surface takes it from the low pictures
// (`bounce_low.wgsl`), from the texels round it that saw the same surface.
// One that no texel saw (an edge, a narrow face) looks its own discs up
// (`bounce_lookup.wgsl`). Anything no disc speaks for (a truss, a fixture)
// takes it from the nearest points in the air, each of which holds the
// light landing on six faces. At a level that does not search, a pixel the
// low pictures miss takes the air's at once.

@group(2) @binding(6) var bounce_matte: texture_2d<f32>;
@group(2) @binding(7) var<uniform> bounce_field: BounceField;
@group(2) @binding(8) var bounce_mirror: texture_2d<f32>;
@group(2) @binding(9) var bounce_air: texture_3d<f32>;
@group(2) @binding(10) var<storage, read> bounce_discs: array<BounceDisc>;
@group(2) @binding(11) var<storage, read> bounce_cells: array<u32>;
@group(2) @binding(12) var<storage, read> bounce_landed: array<vec4<f32>>;

struct BounceLight {
    // Radiance along the reflection, for the split sum.
    specular: vec3<f32>,
    // Mean radiance over the normal's side: E / pi, as the sky probe's
    // irradiance cube stores it.
    diffuse: vec3<f32>,
    // Bounced light the surface mirrors toward the eye, its own highlight
    // already taken.
    mirror: vec3<f32>,
    // Whether there is bounced light here at all, 0 or 1.
    weight: f32,
};

/// `bounce_air_light` with the texture unit blending the eight points: three
/// filtered reads in place of twenty-four loads, for a level that does not
/// search. Each read is held half a texel inside its face's slab, so the
/// filter never blends two faces.
fn bounce_air_filtered(g: vec3<f32>, d: vec3<f32>) -> vec3<f32> {
    let dims = bounce_field.air_dims.xyz;
    let size = vec3<f32>(textureDimensions(bounce_air));
    let at = clamp(g, vec3<f32>(0.0), dims - 1.0) + 0.5;
    let w = d * d;
    let faces = vec3<f32>(select(1.0, 0.0, d.x >= 0.0), select(3.0, 2.0, d.y >= 0.0), select(5.0, 4.0, d.z >= 0.0));
    let uv = at.xy / size.xy;
    let z = (at.z + faces * dims.z) / size.z;
    return w.x * textureSampleLevel(bounce_air, environment_sampler, vec3<f32>(uv, z.x), 0.0).rgb
        + w.y * textureSampleLevel(bounce_air, environment_sampler, vec3<f32>(uv, z.y), 0.0).rgb
        + w.z * textureSampleLevel(bounce_air, environment_sampler, vec3<f32>(uv, z.z), 0.0).rgb;
}

/// One texel of the low pictures, weighed by whether it saw the surface
/// through `world`: rgb the light on the surface, and the weight.
struct BounceTap { matte: vec3<f32>, mirror: vec3<f32>, weight: f32 };

fn bounce_tap(
    texel: vec2<i32>,
    world: vec3<f32>,
    n: vec3<f32>,
    pixel: vec2<f32>,
    dx: vec3<f32>,
    dy: vec3<f32>,
) -> BounceTap {
    var tap: BounceTap;
    tap.weight = 0.0;
    let seen = textureLoad(bounce_matte, texel, 0);
    if seen.a < 0.0 {
        return tap;
    }
    // Where this surface would be at that texel, had it gone on flat: the
    // texel saw the same surface if it is that far away.
    let forward = globals.camera_forward.xyz;
    let away = (vec2<f32>(texel) + 0.5) * bounce_field.air_dims.w - pixel;
    let there = dot(world + dx * away.x + dy * away.y - globals.camera_pos.xyz, forward);
    let depth = dot(world - globals.camera_pos.xyz, forward);
    let shine = textureLoad(bounce_mirror, texel, 0);
    // And if it faces the same way: a case against a wall is as far away
    // as the wall.
    let facing = step(0.8, dot(bounce_unpack_facing(shine.a), n));
    tap.weight = facing * saturate(1.0 - abs(seen.a - there) / (0.005 * depth + 0.03));
    tap.matte = seen.rgb;
    tap.mirror = shine.rgb;
    return tap;
}

/// The bounced light at `world`, which draws at `pixel`. `dx` and `dy` are
/// the point's screen derivatives. `built` is a surface of the venue: the
/// discs are cut from those, and one beside a person says nothing of them.
fn bounce_light(
    world: vec3<f32>,
    n: vec3<f32>,
    r: vec3<f32>,
    pixel: vec2<f32>,
    dx: vec3<f32>,
    dy: vec3<f32>,
    built: bool,
) -> BounceLight {
    var result: BounceLight;
    result.specular = vec3<f32>(0.0);
    result.diffuse = vec3<f32>(0.0);
    result.mirror = vec3<f32>(0.0);
    result.weight = 0.0;
    if bounce_field.dims.w < 0.5 {
        return result;
    }
    result.weight = 1.0;
    let search = bounce_field.dims.w < 1.5;
    let g = bounce_air_place(world);
    if !built {
        result.diffuse = bounce_air_light(g, n) * RECIPROCAL_PI;
        result.specular = bounce_air_light(g, r) * RECIPROCAL_PI;
        return result;
    }
    let step = bounce_field.air_dims.w;
    let last = vec2<i32>(ceil(globals.viewport.xy / step)) - 1;
    let at = pixel / step - 0.5;
    let corner = vec2<i32>(floor(at));
    let f = at - floor(at);
    var matte = vec3<f32>(0.0);
    var mirror = vec3<f32>(0.0);
    var total = 0.0;
    for (var k = 0; k < 4; k++) {
        let o = vec2<i32>(k & 1, k >> 1);
        let tap = bounce_tap(clamp(corner + o, vec2<i32>(0), last), world, n, pixel, dx, dy);
        let share = (mix(1.0 - f.x, f.x, f32(o.x)) * mix(1.0 - f.y, f.y, f32(o.y)) + 0.01) * tap.weight;
        matte += share * tap.matte;
        mirror += share * tap.mirror;
        total += share;
    }
    if total <= 0.05 && search {
        // A thin face: its own texels may be a step further out.
        matte = vec3<f32>(0.0);
        mirror = vec3<f32>(0.0);
        total = 0.0;
        for (var k = 0; k < 16; k++) {
            let o = vec2<i32>(k & 3, k >> 2) - 1;
            if (o.x == 0 || o.x == 1) && (o.y == 0 || o.y == 1) { continue; }
            let tap = bounce_tap(clamp(corner + o, vec2<i32>(0), last), world, n, pixel, dx, dy);
            matte += tap.weight * tap.matte;
            mirror += tap.weight * tap.mirror;
            total += tap.weight;
        }
    }
    if total > 0.05 {
        result.diffuse = matte / total * RECIPROCAL_PI;
        result.mirror = mirror / total;
        return result;
    }
    if !search {
        result.diffuse = bounce_air_filtered(g, n) * RECIPROCAL_PI;
        result.specular = bounce_air_filtered(g, r) * RECIPROCAL_PI;
        return result;
    }
    let found = bounce_at(world, n);
    result.diffuse = found.matte * (found.weight * RECIPROCAL_PI);
    result.mirror = found.mirror * found.weight;
    if found.weight < 1.0 {
        let rest = (1.0 - found.weight) * RECIPROCAL_PI;
        result.diffuse += bounce_air_light(g, n) * rest;
        result.specular = bounce_air_light(g, r) * rest;
    }
    return result;
}
