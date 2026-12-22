// What is on the crowd's clothes: prints and weaves, drawn from where a point
// is on the body at rest (metres, facing -Y, Z up). The numbers are
// `Pattern`'s in `luma-crowd`.

const CLOTH_LOGO: u32 = 1u;
const CLOTH_PRINT: u32 = 2u;
const CLOTH_GRAPHIC: u32 = 3u;
const CLOTH_STRIPES: u32 = 4u;
const CLOTH_CHECK: u32 = 5u;
const CLOTH_TIE_DYE: u32 = 6u;
const CLOTH_CAMO: u32 = 7u;
const CLOTH_JERSEY: u32 = 8u;
const CLOTH_WASHED: u32 = 9u;
const CLOTH_FLORAL: u32 = 10u;
const CLOTH_DENIM: u32 = 11u;

fn cloth_hash(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(0.1031, 0.1137) + 0.071);
    let r = q + dot(q, q.yx + 33.33);
    return fract((r.x + r.y) * (r.x * 1.7 + 0.31));
}

/// 1 inside a shape, 0 outside, by the distance to its edge.
fn cloth_in(distance: f32, soft: f32) -> f32 {
    return 1.0 - smoothstep(-soft, soft, distance);
}

fn cloth_box(p: vec2<f32>, half: vec2<f32>) -> f32 {
    let q = abs(p) - half;
    return max(q.x, q.y);
}

/// Lines of what could be words.
fn cloth_words(p: vec2<f32>, half: vec2<f32>, lines: f32, seed: f32, soft: f32) -> f32 {
    let line = (p.y + half.y) / (2.0 * half.y) * lines;
    let row = floor(line);
    if row < 0.0 || row >= lines {
        return 0.0;
    }
    let tall = 2.0 * half.y / lines;
    let wide = half.x * (0.6 + 0.4 * cloth_hash(vec2<f32>(row, seed * 71.0)));
    let letter = tall * 0.62;
    let at = p.x / letter;
    let there = step(0.16, cloth_hash(vec2<f32>(floor(at) + 40.0, row + seed * 37.0)));
    let gap = cloth_box(vec2<f32>((fract(at) - 0.5) * letter, (fract(line) - 0.5) * tall), vec2<f32>(0.40 * letter, 0.34 * tall));
    // Too small to read as letters, they are a bar.
    let ink = mix(there * cloth_in(gap, soft), 0.55, smoothstep(0.25 * letter, 0.8 * letter, soft));
    return ink * cloth_in(abs(p.x) - wide, soft);
}

/// A picture about a hand's width in a square from -1 to 1.
fn cloth_emblem(p: vec2<f32>, seed: f32, soft: f32) -> f32 {
    let r = length(p);
    let turn = atan2(p.y, p.x) / 6.2831853;
    let kind = u32(seed * 7.0);
    let variety = fract(seed * 7.0);
    switch kind {
        // An eclipse.
        case 0u: {
            return max(cloth_in(abs(r - 0.93) - 0.05, soft), cloth_in(r - 0.72, soft) * (1.0 - cloth_in(length(p - vec2<f32>(0.24, 0.2)) - 0.62, soft)));
        }
        // Rays round a disc.
        case 1u: {
            let rays = floor(9.0 + 9.0 * variety);
            let ray = (abs(fract(turn * rays) - 0.5) - 0.23) * 6.2831853 / rays * max(r, 0.1);
            return max(cloth_in(r - 0.42, soft), cloth_in(ray, soft) * cloth_in(abs(r - 0.76) - 0.22, soft));
        }
        // A sun going down, cut into bars.
        case 2u: {
            let bar = 0.13 * saturate(-p.y + 0.25);
            let cuts = select(0.0, cloth_in(abs(fract(p.y * 4.0) - 0.5) * 0.25 - bar, soft), p.y < 0.2);
            return cloth_in(r - 0.95, soft) * (1.0 - cuts);
        }
        // A bolt.
        case 3u: {
            let q = vec2<f32>(p.x + 0.35 * p.y, p.y);
            let upper = max(abs(q.x + 0.12) - 0.24 * (1.1 - q.y * 0.4), -q.y - 0.12);
            let lower = max(abs(q.x - 0.14) - 0.26 * (1.0 + q.y), q.y - 0.12);
            return cloth_in(max(min(upper, lower), abs(p.y) - 1.0), soft);
        }
        // A globe.
        case 4u: {
            let bulge = p.x / sqrt(max(1.0 - p.y * p.y, 0.04));
            let across = abs(fract(p.y * 2.5) - 0.5) * 0.4 - 0.16;
            let along = abs(fract(bulge * 1.75 + 0.5) - 0.5) * 0.57 - 0.24;
            return cloth_in(r - 0.95, soft) * max(cloth_in(0.87 - r, soft), 1.0 - max(cloth_in(across, soft), 0.0) * cloth_in(along, soft));
        }
        // Rings pulled out of true.
        case 5u: {
            let q = length(p + 0.13 * vec2<f32>(sin(p.y * 7.0 + 6.0 * variety), sin(p.x * 5.0)));
            return cloth_in(abs(fract(q * 4.0) - 0.5) * 0.25 - 0.06, soft) * cloth_in(q - 1.0, soft);
        }
        // Arrows upward.
        default: {
            let q = p.y - 0.7 * (0.6 - abs(p.x));
            return cloth_in(abs(fract(q * 2.2) - 0.5) * 0.45 - 0.11, soft) * cloth_in(cloth_box(p, vec2<f32>(0.75, 0.95)), soft);
        }
    }
}

/// A numeral as a scoreboard draws it, in a box one wide and two high.
fn cloth_numeral(p: vec2<f32>, numeral: u32, soft: f32) -> f32 {
    // Seven segments: top, upper right, lower right, bottom, lower left,
    // upper left, middle.
    var lit = array<u32, 10>(63u, 6u, 91u, 79u, 102u, 109u, 125u, 7u, 127u, 111u);
    let on = lit[numeral % 10u];
    var ink = 0.0;
    let wide = vec2<f32>(0.5, 0.15);
    let tall = vec2<f32>(0.15, 0.5);
    if (on & 1u) != 0u { ink = max(ink, cloth_in(cloth_box(p - vec2<f32>(0.0, 0.85), wide), soft)); }
    if (on & 2u) != 0u { ink = max(ink, cloth_in(cloth_box(p - vec2<f32>(0.35, 0.5), tall), soft)); }
    if (on & 4u) != 0u { ink = max(ink, cloth_in(cloth_box(p - vec2<f32>(0.35, -0.5), tall), soft)); }
    if (on & 8u) != 0u { ink = max(ink, cloth_in(cloth_box(p - vec2<f32>(0.0, -0.85), wide), soft)); }
    if (on & 16u) != 0u { ink = max(ink, cloth_in(cloth_box(p - vec2<f32>(-0.35, -0.5), tall), soft)); }
    if (on & 32u) != 0u { ink = max(ink, cloth_in(cloth_box(p - vec2<f32>(-0.35, 0.5), tall), soft)); }
    if (on & 64u) != 0u { ink = max(ink, cloth_in(cloth_box(p, wide), soft)); }
    return ink;
}

/// The colour of a cloth at `rest`, where a pixel is `across` metres wide.
fn cloth_color(base: vec3<f32>, ink: vec3<f32>, pattern: u32, cut: f32, rest: vec3<f32>, across: f32) -> vec3<f32> {
    let front = rest.y < 0.0;
    // As the person looking at it sees it.
    let p = vec2<f32>(select(-rest.x, rest.x, front), rest.z);
    let grain = skin_noise(rest * 9.0 + cut * 50.0);
    switch pattern {
        case CLOTH_LOGO, CLOTH_PRINT: {
            if front {
                let q = (p - vec2<f32>(0.075, 1.325)) / 0.032;
                return mix(base, ink, 0.9 * cloth_emblem(q, cut, across / 0.032));
            }
            if pattern == CLOTH_LOGO {
                return base;
            }
            let picture = cloth_emblem((p - vec2<f32>(0.0, 1.21)) / 0.115, cut, across / 0.115);
            let above = cloth_words(p - vec2<f32>(0.0, 1.36), vec2<f32>(0.13, 0.017), 1.0, cut, across);
            let below = cloth_words(p - vec2<f32>(0.0, 1.045), vec2<f32>(0.10, 0.028), 4.0, cut + 0.3, across);
            return mix(base, ink, 0.88 * max(picture, max(above, below)));
        }
        case CLOTH_GRAPHIC: {
            if !front {
                return base;
            }
            let picture = cloth_emblem((p - vec2<f32>(0.0, 1.215)) / 0.095, cut, across / 0.095);
            let name = cloth_words(p - vec2<f32>(0.0, 1.09), vec2<f32>(0.105, 0.016), 1.0, cut, across);
            return mix(base, ink, 0.88 * max(picture, name));
        }
        case CLOTH_STRIPES: {
            let tall = mix(0.028, 0.06, cut);
            let stripe = cloth_in((abs(fract(rest.z / tall) - 0.5) - 0.17) * tall, across);
            return mix(base, ink, mix(stripe, 0.34, smoothstep(0.3 * tall, 0.8 * tall, across)));
        }
        case CLOTH_CHECK: {
            let size = mix(0.05, 0.085, cut);
            let seen = 1.0 - smoothstep(0.3 * size, size, across);
            let bands = vec2<f32>(
                cloth_in((abs(fract(rest.x / size) - 0.5) - 0.25) * size, across),
                cloth_in((abs(fract(rest.z / size) - 0.5) - 0.25) * size, across),
            );
            let lines = max(
                cloth_in(abs(fract(rest.x / size + 0.25) - 0.5) * size - 0.0018, across),
                cloth_in(abs(fract(rest.z / size + 0.25) - 0.5) * size - 0.0018, across),
            );
            let woven = mix(base, base * 0.22, mix(0.5, 0.5 * (bands.x + bands.y), seen));
            return mix(woven, ink, 0.5 * lines * seen);
        }
        case CLOTH_TIE_DYE: {
            let q = p - vec2<f32>(0.03, 1.2);
            let r = length(q);
            let wave = sin(3.0 * atan2(q.y, q.x) + r * 38.0 + 14.0 * grain.x);
            let pale = max(base, ink) * 0.7 + 0.18;
            let dyed = mix(base, ink, smoothstep(-0.5, 0.6, wave));
            return mix(dyed, pale, 0.55 * smoothstep(0.55, 1.0, abs(wave)) * (0.6 + 2.0 * abs(grain.y)));
        }
        case CLOTH_CAMO: {
            let olive = mix(base, vec3<f32>(0.075, 0.083, 0.045), 0.7);
            let dark = smoothstep(0.02, 0.05, grain.x);
            let pale = smoothstep(0.05, 0.08, skin_noise(rest * 12.0 + 9.0 + cut * 50.0).y);
            return mix(mix(olive, olive * 0.28, dark), olive * 2.1 + vec3<f32>(0.03, 0.022, 0.0), pale);
        }
        case CLOTH_JERSEY: {
            // Sides and sleeve ends in the team's colour, and a number.
            let side = cloth_in(0.285 - abs(rest.x), across) * step(1.18, rest.z)
                + cloth_in(abs(abs(rest.x) - 0.262) - 0.006, across) * step(1.18, rest.z);
            let first = u32(cut * 9.0) + 1u;
            let second = u32(fract(cut * 9.0) * 10.0);
            let size = select(0.075, 0.055, front);
            let q = (p - vec2<f32>(0.0, select(1.18, 1.215, front))) / size;
            let soft = across / size;
            let number = max(cloth_numeral(q + vec2<f32>(0.66, 0.0), first, soft), cloth_numeral(q - vec2<f32>(0.66, 0.0), second, soft));
            let name = select(cloth_words(p - vec2<f32>(0.0, 1.352), vec2<f32>(0.10, 0.018), 1.0, cut, across), 0.0, front);
            return mix(base, ink, 0.92 * saturate(max(side, max(number, name))));
        }
        case CLOTH_WASHED: {
            let fine = skin_noise(rest * 34.0).x;
            let worn = saturate(0.35 + 3.2 * grain.x + 1.4 * fine);
            return mix(base, base * 1.5 + 0.035, worn);
        }
        case CLOTH_FLORAL: {
            // Leaves, one to a cell, each its own way round.
            let size = mix(0.055, 0.09, cut);
            let at = vec2<f32>(rest.x + 0.31 * rest.y, rest.z) / size;
            var leaves = 0.0;
            for (var k = 0u; k < 2u; k++) {
                let q = at + 0.5 * f32(k);
                let cell = floor(q);
                let angle = 6.2831853 * cloth_hash(cell + 19.0 * f32(k) + 40.0);
                let local = fract(q) - 0.5;
                let turned = vec2<f32>(cos(angle) * local.x + sin(angle) * local.y, cos(angle) * local.y - sin(angle) * local.x);
                let leaf = abs(turned.y) - 0.17 * (1.0 - pow(abs(turned.x) / 0.48, 2.0));
                let vein = abs(turned.y) - 0.015;
                leaves = max(leaves, cloth_in(leaf, across / size) * (1.0 - 0.6 * cloth_in(vein, across / size)));
            }
            return mix(base, ink, 0.8 * mix(leaves, 0.4, smoothstep(0.2 * size, 0.7 * size, across)));
        }
        case CLOTH_DENIM: {
            // Pale down the front of the thighs and at the seat.
            let thigh = smoothstep(0.25, 0.0, abs(rest.z - 0.68)) * smoothstep(0.02, -0.06, rest.y);
            let seat = smoothstep(0.12, 0.0, abs(rest.z - 0.86)) * smoothstep(0.04, 0.10, rest.y);
            let weave = 1.0 + 0.35 * skin_noise(rest * 22.0).x + 0.5 * skin_noise(rest * vec3<f32>(260.0, 260.0, 60.0)).x;
            return base * weave * (1.0 + (0.4 + 0.5 * cut) * max(thigh, 0.7 * seat));
        }
        default: {
            return base;
        }
    }
}
