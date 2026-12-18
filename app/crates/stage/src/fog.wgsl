// The completeness bar's fog (fog.rs): the sim's grid lit by the bar's own
// colours, inside a tube whose ends are round at every length.
//
// - the fill: a capsule as long as the fog has poured, both ends round;
// - the fog: brighter where it piles up and thinner where it thins, its
//   densest swirls catching light as wisps;
// - the tube: full in the middle, falling off to its top and bottom, with a
//   thin highlight along the top;
// - motes: soft points of light the flow carries;
// - the front: a little brighter where the fog has reached.

struct Place {
    // Window device pixels, relative to this pass's target.
    rect: vec4<f32>,
    viewport: vec2<f32>,
    dst_encoded: f32,
    opacity: f32,
    // Linear RGB at the start, the middle and the end, each carrying one
    // more value in `w`: how far it has poured, the sim's seconds, and
    // device pixels per point.
    c0: vec4<f32>,
    c1: vec4<f32>,
    c2: vec4<f32>,
}
var<immediate> place: Place;

// NX * NY cells (density, u, v, curl), row by row, then the motes (x and y
// as fractions of the bar, how lit, unused).
@group(0) @binding(0) var<storage, read> grid: array<vec4<f32>>;

const NX: i32 = 96;
const NY: i32 = 8;
const MOTES: i32 = 16;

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

fn cell(i: i32, j: i32) -> vec4<f32> {
    return grid[clamp(j, 0, NY - 1) * NX + clamp(i, 0, NX - 1)];
}

// Bilinear, in cells, centres at half cells as the sim keeps them.
fn field(g: vec2<f32>) -> vec4<f32> {
    let q = g - vec2<f32>(0.5);
    let base = floor(q);
    let f = q - base;
    let i = i32(base.x);
    let j = i32(base.y);
    let top = mix(cell(i, j), cell(i + 1, j), f.x);
    let bottom = mix(cell(i, j + 1), cell(i + 1, j + 1), f.x);
    return mix(top, bottom, f.y);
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
    let poured = place.c0.w * size.x;
    let scale = max(place.c2.w, 1.0);
    if poured <= 0.0 {
        return vec4<f32>(0.0);
    }

    // A pill as long as what has poured: while it is shorter than it is
    // tall, its corners shrink with it, so it is round from its first pixel.
    let r = size.y * 0.5;
    let round = min(r, poured * 0.5);
    let dx = p.x - clamp(p.x, round, poured - round);
    let dy = max(abs(p.y - r) - (r - round), 0.0);
    let edge = length(vec2<f32>(dx, dy)) - round;
    let inside = clamp(0.5 - edge, 0.0, 1.0);

    let fog = field(vec2<f32>(in.uv.x * f32(NX), in.uv.y * f32(NY)));
    let density = fog.x;
    let colour = ramp(in.uv.x);

    let across = in.uv.y * 2.0 - 1.0;
    let body = 1.0 - 0.18 * across * across - 0.06 * max(across, 0.0);
    let highlight = exp(-pow((in.uv.y - 0.26) / 0.11, 2.0));
    let lum = 0.3 + 0.95 * density;
    let wisp = smoothstep(0.75, 1.3, density) * (0.6 + 0.4 * smoothstep(0.0, 2.5, abs(fog.w)));

    var glints = 0.0;
    let reach = 0.75 * scale;
    for (var k = 0; k < MOTES; k++) {
        let mote = grid[NX * NY + k];
        let d = p - mote.xy * size;
        glints += mote.z * exp(-dot(d, d) / (reach * reach));
    }
    let front = exp(-max(poured - p.x, 0.0) / (size.y * 0.8));

    // Light inside the tube is the fog's own colour, paled: nothing in it
    // goes white.
    let tint = mix(colour, vec3<f32>(1.0), 0.35);
    let lit = colour * body * lum
        + tint * (0.14 * highlight + 0.14 * wisp + 0.35 * min(glints, 1.0) + 0.12 * front);
    let alpha = inside * place.opacity;
    let out = select(lit, encode(lit), place.dst_encoded > 0.5);
    return vec4<f32>(out * alpha, alpha);
}
