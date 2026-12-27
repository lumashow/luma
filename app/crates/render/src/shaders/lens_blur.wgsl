// What is out of focus, blurred as the lens blurs it (`lens_blur.rs`).
//
// A point the lens is not focused on lands on the sensor as a disc, the shape
// of the aperture. The disc's size on the picture goes by how far apart the
// point and the focus are in inverse metres (diopters), which is what the
// depth buffer holds, near enough: every size here is `lens.x` times that.
//
// The haze has no depth of its own to blur by. It takes the depth of the
// surface behind it, so a beam blurs with the wall it is seen against.

struct LensBlur {
    // x: the blur's radius, half-resolution pixels to the diopter,
    // yz: a raw depth's inverse metres are y + z * depth, w: the widest radius
    // drawn, half-resolution pixels.
    lens: vec4<f32>,
    // x: the inverse of the focus set by hand, or below zero to find it,
    // y: the share of the way the found focus goes this frame.
    focus: vec4<f32>,
};

// Taps over the disc a pixel gathers.
override TAPS: u32 = 64u;

const TILE: i32 = 16;
const MIPS: f32 = 2.0;
const PI: f32 = 3.14159265;
const GOLDEN: f32 = 2.39996323;

@group(0) @binding(0) var<uniform> blur: LensBlur;
@group(0) @binding(1) var<storage, read_write> found: vec4<f32>;
@group(0) @binding(2) var<storage, read> focused: vec4<f32>;
@group(0) @binding(3) var depth_tex: texture_depth_2d;
@group(0) @binding(4) var scene_tex: texture_2d<f32>;
// rgb: the scene at half resolution, a: its radius of blur, below zero in
// front of the focus.
@group(0) @binding(5) var half_tex: texture_2d<f32>;
// The widest blur in front of the focus in and around each tile.
@group(0) @binding(6) var tile_tex: texture_2d<f32>;
// rgb: the scene blurred, a: how much of it is something in front of the focus.
@group(0) @binding(7) var blurred_tex: texture_2d<f32>;
@group(0) @binding(8) var linear_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let xy = vec2<f32>(f32((vi << 1u) & 2u) * 2.0 - 1.0, f32(vi & 2u) * 2.0 - 1.0);
    return vec4<f32>(xy, 0.0, 1.0);
}

fn diopters(raw_depth: f32) -> f32 {
    return blur.lens.y + blur.lens.z * raw_depth;
}

/// A pixel's radius of blur. One on an edge has some of the nearer surface's
/// colour, whichever its depth is of, and goes with it.
fn radius_at(coord: vec2<i32>) -> f32 {
    let last = vec2<i32>(textureDimensions(depth_tex)) - 1;
    var depth = textureLoad(depth_tex, coord, 0);
    for (var i = 0; i < 4; i++) {
        let step = (1 - 2 * (i >> 1)) * vec2<i32>(i & 1, 1 - (i & 1));
        depth = max(depth, textureLoad(depth_tex, clamp(coord + step, vec2<i32>(0), last), 0));
    }
    let off = focused.x - diopters(depth);
    return clamp(off * blur.lens.x, -blur.lens.w, blur.lens.w);
}

// Focus is on the nearest thing that fills enough of the middle of the
// picture, as a camera's autofocus has it, and is pulled there, not jumped.
const SPOTS: u32 = 16u;
const SPOT_REACH: f32 = 0.12;
const ENOUGH: f32 = 0.15;
const STOPS: u32 = 64u;
// The nearest a lens here focuses, in diopters.
const NEAREST: f32 = 3.4;

@compute @workgroup_size(1)
fn find_focus() {
    if blur.focus.x >= 0.0 {
        found = vec4<f32>(blur.focus.x, 1.0, 0.0, 0.0);
        return;
    }
    let size = vec2<f32>(textureDimensions(depth_tex));
    var counts: array<f32, STOPS>;
    var sums: array<f32, STOPS>;
    for (var i = 0u; i < SPOTS * SPOTS; i++) {
        let spot = (vec2<f32>(vec2<u32>(i % SPOTS, i / SPOTS)) + 0.5) / f32(SPOTS) * 2.0 - 1.0;
        let at = 0.5 * size + spot * SPOT_REACH * size.y;
        let here = min(diopters(textureLoad(depth_tex, vec2<i32>(at), 0)), NEAREST);
        // Even steps of a square root: a quarter metre near, far apart far.
        let stop = u32(sqrt(here / NEAREST) * f32(STOPS - 1u) + 0.5);
        counts[stop] += 1.0;
        sums[stop] += here;
    }
    var focus = 0.0;
    for (var stop = i32(STOPS) - 1; stop >= 0; stop--) {
        // Three stops together, or a subject between two is missed.
        var count = 0.0;
        var sum = 0.0;
        for (var i = max(stop - 2, 0); i <= stop; i++) {
            count += counts[i];
            sum += sums[i];
        }
        if count >= ENOUGH * f32(SPOTS * SPOTS) {
            focus = sum / count;
            break;
        }
    }
    let pull = select(blur.focus.y, 1.0, found.y < 0.5);
    found = vec4<f32>(mix(found.x, focus, pull), 1.0, 0.0, 0.0);
}

/// Four texels of a finer level as one. What is blurred most speaks for all:
/// a sharp thing's light beside it is not part of its disc.
fn four(colors: array<vec4<f32>, 4>) -> vec4<f32> {
    var most = 0.0;
    for (var i = 0; i < 4; i++) {
        if abs(colors[i].a) > abs(most) { most = colors[i].a; }
    }
    if most == 0.0 {
        return vec4<f32>(0.25 * (colors[0].rgb + colors[1].rgb + colors[2].rgb + colors[3].rgb), 0.0);
    }
    var sum = vec4<f32>(0.0);
    for (var i = 0; i < 4; i++) {
        sum += vec4<f32>(colors[i].rgb, 1.0) * max(colors[i].a / most, 1e-3);
    }
    return vec4<f32>(sum.rgb / sum.w, most);
}

@fragment
fn fs_half(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let last = vec2<i32>(textureDimensions(scene_tex)) - 1;
    var texels: array<vec4<f32>, 4>;
    for (var i = 0; i < 4; i++) {
        let coord = min(vec2<i32>(at.xy) * 2 + vec2<i32>(i & 1, i >> 1), last);
        texels[i] = vec4<f32>(textureLoad(scene_tex, coord, 0).rgb, radius_at(coord));
    }
    return four(texels);
}

@fragment
fn fs_coarser(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let last = vec2<i32>(textureDimensions(half_tex)) - 1;
    var texels: array<vec4<f32>, 4>;
    for (var i = 0; i < 4; i++) {
        texels[i] = textureLoad(half_tex, min(vec2<i32>(at.xy) * 2 + vec2<i32>(i & 1, i >> 1), last), 0);
    }
    return four(texels);
}

@fragment
fn fs_tile(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let size = vec2<i32>(textureDimensions(half_tex));
    let first = vec2<i32>(at.xy) * TILE;
    var widest = 0.0;
    for (var y = first.y; y < min(first.y + TILE, size.y); y++) {
        for (var x = first.x; x < min(first.x + TILE, size.x); x++) {
            widest = max(widest, -textureLoad(half_tex, vec2<i32>(x, y), 0).a);
        }
    }
    return vec4<f32>(widest);
}

@fragment
fn fs_around(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let size = vec2<i32>(textureDimensions(tile_tex));
    var widest = 0.0;
    for (var y = -2; y <= 2; y++) {
        for (var x = -2; x <= 2; x++) {
            let tile = vec2<i32>(at.xy) + vec2<i32>(x, y);
            if any(tile < vec2<i32>(0)) || any(tile >= size) { continue; }
            let here = textureLoad(tile_tex, tile, 0).r;
            // Only as far as its disc reaches.
            let gap = f32(max(max(abs(x), abs(y)) - 1, 0) * TILE);
            if here > gap { widest = max(widest, here); }
        }
    }
    return vec4<f32>(widest);
}

struct Taps {
    count: u32,
    // How far they reach, half-resolution pixels.
    wide: f32,
    // Each stands for this much of the disc over pi, so it reads that much.
    area: f32,
    level: f32,
};

fn taps_over(count: u32, reach: f32) -> Taps {
    let wide = max(reach, 1.0) + 0.5;
    let area = wide * wide / f32(count);
    return Taps(count, wide, area, clamp(0.5 * log2(PI * area), 0.0, MIPS));
}

struct Tap {
    color: vec4<f32>,
    // From the pixel, half-resolution pixels.
    away: f32,
};

fn tap(taps: Taps, i: u32, at: vec2<f32>, size: vec2<f32>) -> Tap {
    let away = taps.wide * sqrt((f32(i) + 0.5) / f32(taps.count));
    let turn = f32(i) * GOLDEN;
    let uv = (at + away * vec2<f32>(cos(turn), sin(turn))) / size;
    return Tap(textureSampleLevel(half_tex, linear_sampler, uv, taps.level), away);
}

/// How far a tap is in front of a pixel's own surface, 0 to 1: a sloping
/// floor is not in front of itself.
fn in_front(own: f32, tap: f32) -> f32 {
    return smoothstep(0.1, 0.4, (own - tap) / max(max(abs(own), abs(tap)), 1.0));
}

/// How much of a pixel with this radius of blur is blurred.
fn blurs(radius: f32) -> f32 {
    return smoothstep(0.25, 1.0, abs(radius));
}

// Two layers: what is as deep as the pixel's own surface or deeper, and over
// it what is nearer, as much as its discs cover.
@fragment
fn fs_gather(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(half_tex));
    let own = textureLoad(half_tex, vec2<i32>(at.xy), 0);
    var back = own.rgb;
    if abs(own.a) >= 0.25 {
        let taps = taps_over(TAPS, abs(own.a));
        var sum = vec4<f32>(own.rgb, 1.0);
        for (var i = 0u; i < taps.count; i++) {
            let tap = tap(taps, i, at.xy, size);
            // Round something in front of the focus the lens sees past, to
            // whatever is behind. Behind the focus a tap is here only if its
            // own disc reaches, and one deeper still always does.
            var here = 1.0;
            if own.a > 0.0 && tap.color.a < own.a {
                here = saturate(abs(tap.color.a) - tap.away + 0.5);
            }
            here *= 1.0 - in_front(own.a, tap.color.a);
            sum += vec4<f32>(tap.color.rgb, 1.0) * here;
        }
        back = sum.rgb / sum.w;
    }
    var front = vec4<f32>(0.0);
    let nearest = textureLoad(tile_tex, vec2<i32>(at.xy) / TILE, 0).r;
    if nearest >= 0.25 && nearest > -own.a {
        let taps = taps_over(TAPS / 2u, nearest);
        for (var i = 0u; i < taps.count; i++) {
            let tap = tap(taps, i, at.xy, size);
            let radius = max(-tap.color.a, sqrt(taps.area));
            let covers = blurs(min(tap.color.a, 0.0)) * in_front(own.a, tap.color.a)
                * saturate(radius - tap.away + 0.5) * taps.area / (radius * radius);
            front += vec4<f32>(tap.color.rgb, 1.0) * covers;
        }
        front /= max(front.a, 1.0);
    }
    return vec4<f32>(
        back * (1.0 - front.a) + front.rgb,
        max(blurs(min(own.a, 0.0)), saturate(8.0 * front.a)),
    );
}

@fragment
fn fs_join(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(at.xy);
    let sharp = textureLoad(scene_tex, coord, 0).rgb;
    let uv = at.xy / vec2<f32>(textureDimensions(scene_tex));
    let blurred = textureSampleLevel(blurred_tex, linear_sampler, uv, 0.0);
    return vec4<f32>(mix(sharp, blurred.rgb, max(blurs(radius_at(coord)), blurred.a)), 1.0);
}
