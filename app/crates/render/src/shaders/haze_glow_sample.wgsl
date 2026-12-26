// The haze's glow (`haze_glow.rs`): at a point, how much light the haze
// around it has scattered toward it, every way, per square metre: the
// fluence `haze_glow_gather.wgsl` gathered at each cell, past what blocks
// it. Declares no resources; each pass that prepends it binds
// `haze_glow_volume`, `haze_glow_sampler` and the `haze_glow` uniform
// itself.
//
// A cell is wide, and read straight a trilinear grid shows its cells as
// creases and lozenges on a surface where the glow fades. A surface reads
// it as a cubic B-spline instead, smooth across cells, in eight filtered
// taps; the haze along a camera ray adds up many reads, which smooths the
// creases away, and takes one.
//
// Either read would also blend the cells on both sides of a wall, and a lit
// room would glow through it. The volume's second slab says how open the way
// from each cell to the one before it is, and a cell past a wall counts for
// nothing.

struct HazeGlow {
    // xyz: the grid's low corner; w: mean extinction σ (1/m).
    min: vec4<f32>,
    // xyz: the grid's high corner; w: one with a glow, zero without.
    max: vec4<f32>,
};

fn haze_glow_uvw(world: vec3<f32>) -> vec3<f32> {
    return (world - haze_glow.min.xyz) / (haze_glow.max.xyz - haze_glow.min.xyz);
}

fn haze_glow_size() -> vec3<f32> {
    let slabs = textureDimensions(haze_glow_volume, 0);
    return vec3<f32>(vec3<u32>(slabs.xy, slabs.z / 2u));
}

// The volume at `x`, in cells from the first one's middle.
fn haze_glow_read(x: vec3<f32>, size: vec3<f32>) -> vec4<f32> {
    let at = clamp(x, vec3<f32>(0.0), size - 1.0) + 0.5;
    return textureSampleLevel(haze_glow_volume, haze_glow_sampler, at / (size * vec3<f32>(1.0, 1.0, 2.0)), 0.0);
}

// How open the way is into cell `at` from the one before it along `axis`,
// closed at the grid's ends.
fn haze_glow_open(at: vec3<f32>, axis: u32, size: vec3<f32>) -> f32 {
    if at[axis] < 0.0 || at[axis] >= size[axis] {
        return 0.0;
    }
    let cell = vec3<i32>(clamp(at, vec3<f32>(0.0), size - 1.0) + vec3<f32>(0.0, 0.0, size.z));
    return textureLoad(haze_glow_volume, cell, 0)[axis];
}

// One trilinear read, for the haze along a camera ray, and another beside a
// wall.
fn haze_glow_fluence_coarse(world: vec3<f32>) -> vec3<f32> {
    if haze_glow.max.w <= 0.0 {
        return vec3<f32>(0.0);
    }
    let size = haze_glow_size();
    let x = haze_glow_uvw(world) * size - 0.5;
    let straight = haze_glow_read(x, size);
    if straight.a > 0.999 {
        return straight.rgb;
    }
    let base = floor(x);
    let nearest = floor(x + 0.5);
    var at = x;
    for (var axis = 0u; axis < 3u; axis += 1u) {
        var face = nearest;
        face[axis] = base[axis] + 1.0;
        at[axis] = mix(nearest[axis], x[axis], haze_glow_open(face, axis, size));
    }
    return haze_glow_read(at, size).rgb;
}

// The smooth read, for a surface facing `n`: from the air in front of it, far
// enough that the cell there has its middle in front of it too.
fn haze_glow_fluence(world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    if haze_glow.max.w <= 0.0 {
        return vec3<f32>(0.0);
    }
    let size = haze_glow_size();
    let cell = (haze_glow.max.xyz - haze_glow.min.xyz) / size;
    let off = 0.6 * dot(abs(n), cell);
    let x = haze_glow_uvw(world + n * off) * size - 0.5;
    let base = floor(x);
    let f = x - base;
    let nearest = floor(x + 0.5);
    // The B-spline's four weights along each axis, less what a wall parts
    // from the nearest cell, folded into two filtered taps.
    let f2 = f * f;
    let f3 = f2 * f;
    var w0 = (1.0 - 3.0 * f + 3.0 * f2 - f3) / 6.0;
    var w1 = (4.0 - 6.0 * f2 + 3.0 * f3) / 6.0;
    var w3 = f3 / 6.0;
    var w2 = 1.0 - w0 - w1 - w3;
    for (var axis = 0u; axis < 3u; axis += 1u) {
        var face = nearest;
        face[axis] = base[axis];
        let first = haze_glow_open(face, axis, size);
        face[axis] = base[axis] + 1.0;
        let middle = haze_glow_open(face, axis, size);
        face[axis] = base[axis] + 2.0;
        let last = haze_glow_open(face, axis, size);
        let low = nearest[axis] == base[axis];
        w0[axis] *= first * select(middle, 1.0, low);
        w1[axis] *= select(middle, 1.0, low);
        w2[axis] *= select(1.0, middle, low);
        w3[axis] *= last * select(1.0, middle, low);
    }
    let whole = w0 + w1 + w2 + w3;
    let g0 = (w0 + w1) / whole;
    let g1 = (w2 + w3) / whole;
    let low = base - 1.0 + w1 / max(w0 + w1, vec3<f32>(1e-6));
    let high = base + 1.0 + w3 / max(w2 + w3, vec3<f32>(1e-6));
    var light = vec3<f32>(0.0);
    for (var i = 0u; i < 8u; i += 1u) {
        let pick = vec3<bool>((i & 1u) != 0u, (i & 2u) != 0u, (i & 4u) != 0u);
        let weight = select(g0, g1, pick);
        light += weight.x * weight.y * weight.z * haze_glow_read(select(low, high, pick), size).rgb;
    }
    return light;
}
