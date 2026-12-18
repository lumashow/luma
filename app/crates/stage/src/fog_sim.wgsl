// The completeness bar's fog (fog.rs), stepped on the GPU: stable fluids on a
// grid of one cell per device pixel of the bar.
//
// A step, one dispatch each, in order:
// - `splat`: fog pouring in at the left end, pushed along by `bulk`, the
//   flow's slight drag, and the fog leaning back toward thick and thin
//   patches so it never mixes flat. The pour is all the motion there is: it
//   crashes into the far end, and the swirls that starts coast on;
// - `advect_velocity`: the flow carries itself (`velocity` into `carried`);
// - `curl` and `confine`: small swirls are pushed to keep spinning, which a
//   grid this coarse would otherwise smear away;
// - `divergence`, then `relax` many times over, red cells then black, and
//   `project`: what would pile fog up or thin it is taken out, all but the
//   air giving way ahead of the pour, the pressure kept from the last step
//   as the start of the next;
// - `advect_density`: the flow carries the fog, by a cubic clamped to the
//   cells around it, so it stays sharp without ringing (`fog` into
//   `carried_fog`, which the caller copies back).

struct Params {
    size: vec2<u32>,
    dt: f32,
    t: f32,
    // How hard the fog pours in, from 1 down to 0 once it has.
    pour: f32,
    still: f32,
    relax: f32,
    confine: f32,
    // How much of its speed the flow keeps this step: air's drag, so the
    // currents settle at a speed rather than gather without end.
    keep: f32,
    // Cells, and cells a second: the fog's front and how fast it moves, now
    // and a step ago.
    front: f32,
    push: f32,
    was_front: f32,
    was_push: f32,
    // Cells a second: how hard the fog rebounds off the far end.
    crash: f32,
    // From 0 to 1 over the second after the crash: how far gaps it left may
    // fill in.
    settle: f32,
    // From 0 to 1: how thick the fog has grown.
    fill: f32,
}

@group(0) @binding(0) var<uniform> P: Params;
@group(0) @binding(1) var<storage, read_write> velocity: array<vec2<f32>>;
@group(0) @binding(2) var<storage, read_write> carried: array<vec2<f32>>;
@group(0) @binding(3) var<storage, read_write> fog: array<f32>;
@group(0) @binding(4) var<storage, read_write> carried_fog: array<f32>;
@group(0) @binding(5) var<storage, read_write> pressure: array<f32>;
// The curl, then the divergence: never needed at once.
@group(0) @binding(6) var<storage, read_write> scratch: array<f32>;

// Which cells `relax` updates: (x + y) % 2.
var<immediate> parity: u32;

const BASE: f32 = 0.55;
const DENSEST: f32 = 1.6;
const PI: f32 = 3.14159265;

fn at(x: i32, y: i32) -> u32 {
    let w = i32(P.size.x);
    let h = i32(P.size.y);
    return u32(clamp(y, 0, h - 1) * w + clamp(x, 0, w - 1));
}

fn inside(id: vec3<u32>) -> bool {
    return id.x < P.size.x && id.y < P.size.y;
}

// Cell centres sit at half cells.
fn velocity_at(p: vec2<f32>) -> vec2<f32> {
    let q = p - 0.5;
    let b = floor(q);
    let f = q - b;
    let x = i32(b.x);
    let y = i32(b.y);
    let top = mix(velocity[at(x, y)], velocity[at(x + 1, y)], f.x);
    let bottom = mix(velocity[at(x, y + 1)], velocity[at(x + 1, y + 1)], f.x);
    return mix(top, bottom, f.y);
}

fn catmull(a: f32, b: f32, c: f32, d: f32, t: f32) -> f32 {
    return b + 0.5 * t * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a)));
}

// Catmull-Rom over the sixteen cells around `p`, held between the least and
// most of the four nearest so it never overshoots into rings.
fn fog_at(p: vec2<f32>) -> f32 {
    let q = p - 0.5;
    let b = floor(q);
    let f = q - b;
    let x = i32(b.x);
    let y = i32(b.y);
    var rows: array<f32, 4>;
    for (var j = 0; j < 4; j++) {
        let r = y - 1 + j;
        rows[j] = catmull(fog[at(x - 1, r)], fog[at(x, r)], fog[at(x + 1, r)], fog[at(x + 2, r)], f.x);
    }
    let v = catmull(rows[0], rows[1], rows[2], rows[3], f.y);
    let a = fog[at(x, y)];
    let c = fog[at(x + 1, y)];
    let d = fog[at(x, y + 1)];
    let e = fog[at(x + 1, y + 1)];
    return clamp(v, min(min(a, c), min(d, e)), max(max(a, c), max(d, e)));
}

fn hash3(p: vec3<f32>) -> f32 {
    return fract(sin(dot(p, vec3<f32>(127.1, 311.7, 74.7))) * 43758.5453);
}

// Value noise in space and time: it changes shape where it is, and does
// not travel.
fn noise3(p: vec3<f32>) -> f32 {
    let i = floor(p);
    let f = p - i;
    let u = f * f * (3.0 - 2.0 * f);
    let o = vec2<f32>(0.0, 1.0);
    let near = mix(mix(hash3(i), hash3(i + o.yxx), u.x),
                   mix(hash3(i + o.xyx), hash3(i + o.yyx), u.x), u.y);
    let far = mix(mix(hash3(i + o.xxy), hash3(i + o.yxy), u.x),
                  mix(hash3(i + o.xyy), hash3(i + o.yyy), u.x), u.y);
    return mix(near, far, u.z);
}

// The flow that pours the fog, at `c`: it speeds up across the left end
// where the fog comes in, runs at `push` to the front, quicker down the
// middle than along the sides so the front comes as a rounded nose, and
// dies away just ahead of it, where the air gives way.
fn bulk(c: vec2<f32>, front: f32, push: f32) -> f32 {
    let h = f32(P.size.y);
    let middle = 0.75 + 0.4 * sin(PI * clamp(c.y / h, 0.0, 1.0));
    let comes = clamp(c.x / (0.6 * h), 0.0, 1.0);
    let gives = clamp(1.0 - (c.x - front) / (0.5 * h), 0.0, 1.0);
    return push * middle * min(comes, gives);
}

@compute @workgroup_size(16, 4)
fn splat(@builtin(global_invocation_id) id: vec3<u32>) {
    if !inside(id) {
        return;
    }
    let k = at(i32(id.x), i32(id.y));
    let c = vec2<f32>(id.xy) + 0.5;
    let h = f32(P.size.y);
    if P.still > 0.5 {
        velocity[k] = vec2<f32>(0.0);
        fog[k] = BASE;
        return;
    }
    var v = velocity[k];
    var d = fog[k];

    v = v * P.keep;

    // Thick and thin in patches about the tube's size: fog arrives this
    // way, so the swirls have something to draw out into wisps, and leans
    // back toward it, so it never mixes flat.
    let q = c / (0.9 * h);
    let clump = 0.65 * noise3(vec3<f32>(q, 0.0)) + 0.35 * noise3(vec3<f32>(q * 2.3 + 17.0, 0.0));
    // It comes in thin and thickens as more comes in.
    let thick = mix(0.3, 1.0, P.fill);
    let rest = BASE * thick * (0.02 + 3.2 * clump * clump);

    // It pours in at the left end, pushed along by `bulk`: only its change
    // is added, so the swirls it has set going are kept. When the pour
    // stops the push is not taken back: the fog runs on into the far end,
    // and what of it cannot go on (the middle outrunning the sides) rolls
    // up and back. Where it comes in it gusts and wavers.
    if P.push > 0.0 {
        v.x += bulk(c, P.front, P.push) - bulk(c, P.was_front, P.was_push);
    }
    // Over at least what the pour carries off in a step, or it comes in
    // gaps.
    if P.pour > 0.0 && c.x < max(0.6 * h, 1.5 * P.push * P.dt) {
        let across = sin(PI * c.y / h);
        let gust = noise3(vec3<f32>(c / (0.5 * h), 6.0 * P.t)) - 0.5;
        let lift = noise3(vec3<f32>(c / (0.4 * h) + 9.0, 6.0 * P.t)) - 0.5;
        v += 0.12 * P.push * vec2<f32>(gust + across - 0.64, 0.5 * lift);
        // In streaks, thick and thin across the tube, that change as it
        // pours.
        let puff = noise3(vec3<f32>(0.0, c.y / (0.2 * h), 5.0 * P.t));
        d = clamp(BASE * thick * (0.25 + 2.6 * puff * puff), 0.0, DENSEST);
    }
    // At the far end it crashes: driven into the end through the middle and
    // back along the sides, it rolls up and back on itself.
    let w = f32(P.size.x);
    if P.crash > 0.0 && c.x > w - 1.5 * h {
        let across = sin(PI * c.y / h);
        let near = smoothstep(w - 1.5 * h, w, c.x);
        v.x += P.dt * P.crash * 12.0 * (across - 0.64) * near;
    }
    // Only fog that is there leans toward its patches: none grows from
    // nothing where it has not reached, until the crash is over and what
    // gaps it left fill in.
    let there = max(smoothstep(0.03, 0.3, d), P.settle);
    d = clamp(d + (rest - d) * P.relax * there, 0.0, DENSEST);
    let fastest = max(2.5 * h, 8.0 * w);
    velocity[k] = clamp(v, vec2<f32>(-fastest), vec2<f32>(fastest));
    fog[k] = d;
}

@compute @workgroup_size(16, 4)
fn advect_velocity(@builtin(global_invocation_id) id: vec3<u32>) {
    if !inside(id) {
        return;
    }
    let k = at(i32(id.x), i32(id.y));
    let c = vec2<f32>(id.xy) + 0.5;
    carried[k] = velocity_at(c - P.dt * velocity[k]);
}

@compute @workgroup_size(16, 4)
fn curl(@builtin(global_invocation_id) id: vec3<u32>) {
    if !inside(id) {
        return;
    }
    let x = i32(id.x);
    let y = i32(id.y);
    scratch[at(x, y)] = 0.5 * (carried[at(x + 1, y)].y - carried[at(x - 1, y)].y - carried[at(x, y + 1)].x + carried[at(x, y - 1)].x);
}

@compute @workgroup_size(16, 4)
fn confine(@builtin(global_invocation_id) id: vec3<u32>) {
    if !inside(id) {
        return;
    }
    let x = i32(id.x);
    let y = i32(id.y);
    let towards = 0.5 * vec2<f32>(
        abs(scratch[at(x + 1, y)]) - abs(scratch[at(x - 1, y)]),
        abs(scratch[at(x, y + 1)]) - abs(scratch[at(x, y - 1)]),
    );
    let n = towards / (length(towards) + 1e-5);
    let w = scratch[at(x, y)];
    carried[at(x, y)] += P.dt * P.confine * vec2<f32>(n.y * w, -n.x * w);
}

// Through the tube's walls nothing flows: a neighbour past a wall moves
// along it, never through it.
fn through(x: i32, y: i32) -> vec2<f32> {
    let w = i32(P.size.x);
    let h = i32(P.size.y);
    var v = carried[at(x, y)];
    if x < 0 || x >= w {
        v.x = 0.0;
    }
    if y < 0 || y >= h {
        v.y = 0.0;
    }
    return v;
}

@compute @workgroup_size(16, 4)
fn divergence(@builtin(global_invocation_id) id: vec3<u32>) {
    if !inside(id) {
        return;
    }
    let x = i32(id.x);
    let y = i32(id.y);
    // The air giving way ahead of the pour is all that may come or go.
    let c = vec2<f32>(f32(x), f32(y)) + 0.5;
    let step = vec2<f32>(1.0, 0.0);
    let gives = 0.5 * (bulk(c + step, P.front, P.push) - bulk(c - step, P.front, P.push));
    scratch[at(x, y)] = 0.5 * (through(x + 1, y).x - through(x - 1, y).x + through(x, y + 1).y - through(x, y - 1).y)
        - gives;
}

@compute @workgroup_size(16, 4)
fn relax(@builtin(global_invocation_id) id: vec3<u32>) {
    if !inside(id) || ((id.x + id.y) & 1u) != parity {
        return;
    }
    let x = i32(id.x);
    let y = i32(id.y);
    let k = at(x, y);
    // Past a wall the pressure is the cell's own, `at` clamping to it.
    let around = pressure[at(x - 1, y)] + pressure[at(x + 1, y)] + pressure[at(x, y - 1)] + pressure[at(x, y + 1)];
    let solved = (around - scratch[k]) * 0.25;
    pressure[k] += 1.85 * (solved - pressure[k]);
}

@compute @workgroup_size(16, 4)
fn project(@builtin(global_invocation_id) id: vec3<u32>) {
    if !inside(id) {
        return;
    }
    let x = i32(id.x);
    let y = i32(id.y);
    let k = at(x, y);
    var v = carried[k] - 0.5 * vec2<f32>(
        pressure[at(x + 1, y)] - pressure[at(x - 1, y)],
        pressure[at(x, y + 1)] - pressure[at(x, y - 1)],
    );
    if id.x == 0u || id.x + 1u == P.size.x {
        v.x = 0.0;
    }
    if id.y == 0u || id.y + 1u == P.size.y {
        v.y = 0.0;
    }
    velocity[k] = v;
}

@compute @workgroup_size(16, 4)
fn advect_density(@builtin(global_invocation_id) id: vec3<u32>) {
    if !inside(id) {
        return;
    }
    let k = at(i32(id.x), i32(id.y));
    let c = vec2<f32>(id.xy) + 0.5;
    carried_fog[k] = fog_at(c - P.dt * velocity[k]);
}
