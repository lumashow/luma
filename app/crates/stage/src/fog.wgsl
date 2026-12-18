// The completeness bar's fog (fog.rs): the sim's grid, one cell per device
// pixel, lit by the bar's own colours inside a tube whose ends are round at
// every length.
//
// - the fill: the whole bar, both ends round, from its first frame: what
//   shows in it is only the fog, clear where none has reached;
// - the fog: brighter and more opaque where it piles up, showing the track
//   behind it where it thins, and lit
//   from above like a surface, so each swirl's edge catches light on one
//   side and falls into shade on the other;
// - the tube: full in the middle, falling off to its top and bottom, with a
//   thin highlight along the top.

struct Place {
    // Window device pixels, relative to this pass's target.
    rect: vec4<f32>,
    viewport: vec2<f32>,
    dst_encoded: f32,
    opacity: f32,
    // Linear RGB at the start, the middle and the end; `w` unused.
    c0: vec4<f32>,
    c1: vec4<f32>,
    c2: vec4<f32>,
    // The grid's cells across and down.
    grid: vec4<f32>,
}
var<immediate> place: Place;

@group(0) @binding(0) var<storage, read> fog: array<f32>;

struct Out {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let at = (place.rect.xy + corner * place.rect.zw) / place.viewport * 2.0 - 1.0;
    return Out(vec4<f32>(at.x, -at.y, 0.0, 1.0), corner);
}

fn encode(c: vec3<f32>) -> vec3<f32> {
    let k = max(c, vec3<f32>(0.0));
    return select(1.055 * pow(k, vec3<f32>(1.0 / 2.4)) - 0.055, k * 12.92, k <= vec3<f32>(0.0031308));
}

fn cell(x: i32, y: i32) -> f32 {
    let w = i32(place.grid.x);
    let h = i32(place.grid.y);
    return fog[clamp(y, 0, h - 1) * w + clamp(x, 0, w - 1)];
}

// Bilinear, in cells, centres at half cells as the sim keeps them.
fn density(g: vec2<f32>) -> f32 {
    let q = g - vec2<f32>(0.5);
    let b = floor(q);
    let f = q - b;
    let x = i32(b.x);
    let y = i32(b.y);
    return mix(mix(cell(x, y), cell(x + 1, y), f.x), mix(cell(x, y + 1), cell(x + 1, y + 1), f.x), f.y);
}

fn ramp(x: f32) -> vec3<f32> {
    if x < 0.5 {
        return mix(place.c0.rgb, place.c1.rgb, x * 2.0);
    }
    return mix(place.c1.rgb, place.c2.rgb, (x - 0.5) * 2.0);
}

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let size = place.rect.zw;
    let p = in.uv * size;

    // A pill: shorter than it is tall, its corners shrink with it, so it is
    // round at any length.
    let r = size.y * 0.5;
    let round = min(r, size.x * 0.5);
    let dx = p.x - clamp(p.x, round, size.x - round);
    let dy = max(abs(p.y - r) - (r - round), 0.0);
    let edge = length(vec2<f32>(dx, dy)) - round;
    let inside = clamp(0.5 - edge, 0.0, 1.0);

    let g = in.uv * place.grid.xy;
    let d = density(g);
    // The fog as a soft surface lit from the upper left: its slope taken
    // across a few cells, so only its larger shapes catch the light.
    let slope = vec2<f32>(density(g + vec2<f32>(2.5, 0.0)) - density(g - vec2<f32>(2.5, 0.0)),
                          density(g + vec2<f32>(0.0, 2.5)) - density(g - vec2<f32>(0.0, 2.5)));
    let normal = normalize(vec3<f32>(-slope * 0.9, 1.0));
    let sun = dot(normal, normalize(vec3<f32>(-0.45, -0.7, 0.55)));
    let shade = clamp(sun - 0.55, -0.08, 0.2);

    let colour = ramp(in.uv.x);
    let across = in.uv.y * 2.0 - 1.0;
    let body = 1.0 - 0.18 * across * across - 0.06 * max(across, 0.0);
    let highlight = exp(-pow((in.uv.y - 0.26) / 0.11, 2.0));
    let lum = 0.18 + 1.2 * d;

    // Light inside the tube is the fog's own colour, paled: nothing in it
    // goes white.
    let tint = mix(colour, vec3<f32>(1.0), 0.35);
    let lit = colour * body * lum * (1.0 + shade)
        + tint * 0.14 * highlight;
    // Fog, not paint: where none has reached the bar is clear, and the
    // thinnest wisps let the track show.
    let alpha = inside * place.opacity * smoothstep(0.0, 0.2, d) * clamp(0.6 + 0.4 * d, 0.0, 0.95);
    let out = select(lit, encode(lit), place.dst_encoded > 0.5);
    return vec4<f32>(out * alpha, alpha);
}
