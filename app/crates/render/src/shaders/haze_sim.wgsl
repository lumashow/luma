// Stable fluids on a staggered grid: semi-Lagrangian MacCormack advection
// with Selle's limiter (Selle et al. 2008), Boussinesq buoyancy, vorticity
// confinement (Fedkiw, Stam & Jensen 2001) and a pressure projection solved
// by a geometric multigrid V-cycle, warm-started from the step before. The
// haze rides on a grid twice as fine as the air.
//
// The air: each cell holds the velocity on its -x, -y and -z faces and the
// temperature above ambient at its middle, all in one vec4. A face on the
// domain's boundary is a wall and always 0, and so is one a surface closes
// (`haze_walls.rs`). The haze: one density per fine cell, in units of the
// room's mean (1 = what the Haze control describes).
//
// Every pass reads one region and writes another (or only its own cells),
// so no thread reads what another writes in the same dispatch. The haze
// ping-pongs between two slots by the step's parity.

struct Step {
    // Air cells per axis and in all.
    air: vec4<u32>,
    // Haze cells per axis and in all.
    fine: vec4<u32>,
    // xyz: the domain's low corner, metres; w: the air cell, metres.
    origin: vec4<f32>,
    // x: parity of this step; y: time, s; z: dt, s; w: 1 to seed the field.
    clock: vec4<f32>,
    // x: swirl (vorticity confinement); y: drafts and the house air; z:
    // heat scale; w: unused.
    controls: vec4<f32>,
    // x: seconds a cloud takes to settle out; y: hazer count; z: the seed's
    // cloud size, metres; w: the seed's contrast.
    haze: vec4<f32>,
    // xyz: tiles of 8 air cells per axis; w: heat sources.
    tiles: vec4<u32>,
    // x: haze cells in the room; y: the haze of the open air round it.
    room: vec4<f32>,
    // xyz: where each vent is: 0 and 1 supply, 2 and 3 extract.
    vents: array<vec4<f32>, 4>,
};

struct Level {
    level: u32,
    color: u32,
    omega: f32,
    pad: u32,
};

struct Hazer {
    // xyz: the nozzle; w: haze it makes a second at output 1, mean-units m³.
    at: vec4<f32>,
    // xyz: the way it throws; w: the period of its puffs, s.
    aim: vec4<f32>,
    // x: where in its period it starts, s.
    cycle: vec4<f32>,
};

@group(0) @binding(0) var<uniform> sim: Step;
@group(0) @binding(1) var<uniform> pass_level: Level;
// U, HAT, NEW, CURL: four regions of `sim.air.w` cells.
@group(0) @binding(2) var<storage, read_write> air: array<vec4<f32>>;
// Two haze slots and the forward estimate: three regions of `sim.fine.w`.
@group(0) @binding(3) var<storage, read_write> haze: array<f32>;
@group(0) @binding(4) var<storage, read> hazers: array<Hazer>;
// xyz: where, w: watts of heat.
@group(0) @binding(5) var<storage, read> heat: array<vec4<f32>>;
// The heat sources each tile reaches: a start per tile and one past the
// last, then the lists.
@group(0) @binding(6) var<storage, read> tiles: array<u32>;
// The multigrid: x pressure, y right-hand side, for every level.
@group(0) @binding(7) var<storage, read_write> mg: array<vec2<f32>>;
// The haze in the whole domain, by the parity of the step that summed it,
// in 1/TOTAL_SCALE mean units. Integers, so the order the workgroups add in
// cannot change the sum.
@group(0) @binding(8) var<storage, read_write> totals: array<atomic<u32>, 2>;

// For every level: how open a cell's -x, -y and -z faces are, a byte each,
// and the flags below.
@group(0) @binding(9) var<storage, read> walls: array<u32>;
const ROOM: u32 = 1u << 24u;
const OUTSIDE: u32 = 1u << 25u;
const EDGE: u32 = 1u << 26u;
const NEAR: u32 = 1u << 27u;
// Each cell's own low faces, as a share of them open.
fn openness(wall: u32) -> vec3<f32> {
    return unpack4x8unorm(wall).xyz;
}
fn wall_of(c: vec3<i32>) -> u32 {
    return walls[air_index(c)];
}

// Read by the passes that trace.
@group(1) @binding(0) var velocity: texture_3d<f32>;
@group(1) @binding(1) var velocity_sampler: sampler;
@group(1) @binding(2) var noise_field: texture_3d<f32>;
@group(1) @binding(3) var noise_sampler: sampler;
// Written by the packing passes.
@group(1) @binding(4) var velocity_out: texture_storage_3d<rgba16float, write>;
@group(1) @binding(5) var field_out: texture_storage_3d<rgba16float, write>;

const AMBIENT_K: f32 = 293.0;
// Boussinesq buoyancy per kelvin, m/s².
const BETA: f32 = 9.81 / AMBIENT_K;
// Air: 1.2 kg/m³ × 1005 J/(kg K).
const RHO_CP: f32 = 1206.0;
const PI_3_2: f32 = 5.568328;
const PEAK_HAZE: f32 = 40.0;
const TOTAL_SCALE: f32 = 64.0;
// How fast the house brings the room's mean back to the Haze control's,
// seconds.
const HOLD_S: f32 = 20.0;
// How long haze that leaves the room lasts in the open air, seconds.
const CLEARS_S: f32 = 4.0;

// ---- the house air: supply low in the room's back corners, blowing toward
// the stage, and extract in its roof (`haze_walls::vents`).
struct Vent {
    at: vec3<f32>,
    aim: vec3<f32>,
};
const SUPPLY_SPEED: f32 = 1.2;
const EXTRACT_SPEED: f32 = 1.0;
const VENT_RADIUS: f32 = 1.2;
const VENT_DEPTH: f32 = 0.6;
fn domain_hi() -> vec3<f32> {
    return sim.origin.xyz + vec3<f32>(air_dims()) * sim.origin.w;
}
fn vent(k: u32) -> Vent {
    return Vent(sim.vents[k].xyz, select(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, -1.0, 0.0), k < 2u));
}
// How much of vent `k`'s outflow `x`, in the room, is in, 0 to 1.
fn vent_weight(k: u32, x: vec3<f32>) -> f32 {
    let v = vent(k);
    let r = x - v.at;
    let along = dot(r, v.aim);
    let across = r - v.aim * along;
    return exp(-dot(across, across) / (VENT_RADIUS * VENT_RADIUS)) * exp(-along * along / (VENT_DEPTH * VENT_DEPTH));
}
// A vent's outflow's volume, cubic metres: its weight's integral.
const VENT_VOLUME: f32 = PI_3_2 * VENT_RADIUS * VENT_RADIUS * VENT_DEPTH;

fn finite(x: f32) -> f32 {
    return select(0.0, x, abs(x) < 1e30);
}
fn finite4(v: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(finite(v.x), finite(v.y), finite(v.z), finite(v.w));
}

fn air_dims() -> vec3<i32> {
    return vec3<i32>(sim.air.xyz);
}
fn air_index(c: vec3<i32>) -> u32 {
    let d = sim.air.xyz;
    return (u32(c.z) * d.y + u32(c.y)) * d.x + u32(c.x);
}
fn air_coord(i: u32) -> vec3<i32> {
    let d = sim.air.xyz;
    return vec3<i32>(vec3<u32>(i % d.x, (i / d.x) % d.y, i / (d.x * d.y)));
}
fn inside(c: vec3<i32>, d: vec3<i32>) -> bool {
    return all(c >= vec3<i32>(0)) && all(c < d);
}
fn cell_middle(c: vec3<i32>) -> vec3<f32> {
    return sim.origin.xyz + (vec3<f32>(c) + 0.5) * sim.origin.w;
}
fn fine_dims() -> vec3<i32> {
    return vec3<i32>(sim.fine.xyz);
}
fn fine_index(c: vec3<i32>) -> u32 {
    let d = sim.fine.xyz;
    return (u32(c.z) * d.y + u32(c.y)) * d.x + u32(c.x);
}
fn fine_coord(i: u32) -> vec3<i32> {
    let d = sim.fine.xyz;
    return vec3<i32>(vec3<u32>(i % d.x, (i / d.x) % d.y, i / (d.x * d.y)));
}
fn fine_middle(c: vec3<i32>) -> vec3<f32> {
    return sim.origin.xyz + (vec3<f32>(c) + 0.5) * (0.5 * sim.origin.w);
}

const REGION_U: u32 = 0u;
fn region_hat() -> u32 { return sim.air.w; }
fn region_new() -> u32 { return 2u * sim.air.w; }
fn region_curl() -> u32 { return 3u * sim.air.w; }

fn hash(p_in: vec3<f32>) -> f32 {
    var p = fract(p_in * 0.1031);
    p += dot(p, p.zyx + 31.32);
    return fract((p.x + p.y) * p.z);
}
fn value_noise(p: vec3<f32>) -> f32 {
    let i = floor(p);
    var f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    let a = mix(mix(hash(i), hash(i + vec3<f32>(1.0, 0.0, 0.0)), f.x),
        mix(hash(i + vec3<f32>(0.0, 1.0, 0.0)), hash(i + vec3<f32>(1.0, 1.0, 0.0)), f.x), f.y);
    let b = mix(mix(hash(i + vec3<f32>(0.0, 0.0, 1.0)), hash(i + vec3<f32>(1.0, 0.0, 1.0)), f.x),
        mix(hash(i + vec3<f32>(0.0, 1.0, 1.0)), hash(i + vec3<f32>(1.0, 1.0, 1.0)), f.x), f.y);
    return mix(a, b, f.z);
}

// ---- the hazers: each puffs for about two seconds every six to twelve over
// a low trickle, on its own cycle.
fn hazer_output(h: Hazer, t: f32) -> f32 {
    let period = h.aim.w;
    let local = (t + h.cycle.x) - floor((t + h.cycle.x) / period) * period;
    let burst = smoothstep(0.0, 0.35, local) * (1.0 - smoothstep(1.6, 2.4, local));
    return 0.08 + burst;
}
fn hazer_count() -> u32 {
    return u32(sim.haze.y);
}

// The air's velocity at `x`, from the cell-centred copy (`pack_velocity`).
fn velocity_at(x: vec3<f32>) -> vec3<f32> {
    let uvw = (x - sim.origin.xyz) / (sim.origin.w * vec3<f32>(sim.air.xyz));
    return textureSampleLevel(velocity, velocity_sampler, uvw, 0.0).xyz;
}
// Where the air at `p` came from `dt` ago (midpoint rule).
fn trace(p: vec3<f32>, dt: f32) -> vec3<f32> {
    let middle = p - 0.5 * dt * velocity_at(p);
    return p - dt * velocity_at(middle);
}

struct Sample {
    value: f32,
    low: f32,
    high: f32,
};

fn sample_of(s: array<f32, 8>, f: vec3<f32>) -> Sample {
    let low = min(min(min(s[0], s[1]), min(s[2], s[3])), min(min(s[4], s[5]), min(s[6], s[7])));
    let high = max(max(max(s[0], s[1]), max(s[2], s[3])), max(max(s[4], s[5]), max(s[6], s[7])));
    let value = mix(mix(mix(s[0], s[1], f.x), mix(s[2], s[3], f.x), f.y),
        mix(mix(s[4], s[5], f.x), mix(s[6], s[7], f.x), f.y), f.z);
    return Sample(value, low, high);
}

// One stored quantity of the air region at `base` at `x`: a velocity
// component (0 to 2) on its faces or the temperature (3) at the middles,
// trilinear, with the range of the eight it was blended from.
fn air_component(base: u32, x: vec3<f32>, component: u32) -> Sample {
    let axis = vec3<f32>(vec3<bool>(component == 0u, component == 1u, component == 2u));
    let d = air_dims();
    let g_raw = (x - sim.origin.xyz) / sim.origin.w - (0.5 - 0.5 * axis);
    // Faces run 0 to N along their own axis.
    let high = vec3<f32>(d - 1) + axis;
    let g = clamp(g_raw, vec3<f32>(0.0), high);
    let c0 = min(vec3<i32>(floor(g)), vec3<i32>(high) - 1);
    let f = g - vec3<f32>(c0);
    var s: array<f32, 8>;
    for (var k = 0u; k < 8u; k++) {
        let c = c0 + vec3<i32>(i32(k & 1u), i32((k >> 1u) & 1u), i32(k >> 2u));
        let stored = air[base + air_index(min(c, d - 1))];
        if component < 3u {
            let along = c[component];
            let wall = along <= 0 || along >= d[component];
            s[k] = select(stored[component], 0.0, wall);
        } else {
            s[k] = stored.w;
        }
    }
    return sample_of(s, f);
}

// The haze of the region at `base` at `x`, trilinear from exact loads.
fn haze_at(base: u32, x: vec3<f32>) -> Sample {
    let d = fine_dims();
    let g = clamp((x - sim.origin.xyz) / (0.5 * sim.origin.w) - 0.5, vec3<f32>(0.0), vec3<f32>(d - 1) - 1e-3);
    let c0 = min(vec3<i32>(floor(g)), d - 2);
    let f = g - vec3<f32>(c0);
    var s: array<f32, 8>;
    for (var k = 0u; k < 8u; k++) {
        s[k] = haze[base + fine_index(c0 + vec3<i32>(i32(k & 1u), i32((k >> 1u) & 1u), i32(k >> 2u)))];
    }
    return sample_of(s, f);
}

// Whether the way from air cell `from_c` to `to`, a cell or less off on each
// axis, goes through open faces.
fn reaches(from_c: vec3<i32>, to: vec3<i32>) -> bool {
    var c = from_c;
    for (var axis = 0u; axis < 3u; axis++) {
        if c[axis] == to[axis] { continue; }
        let own = max(c[axis], to[axis]);
        c[axis] = own;
        if openness(wall_of(c))[axis] <= 0.0 { return false; }
        c[axis] = to[axis];
    }
    return true;
}
fn air_cell_at(x: vec3<f32>) -> vec3<i32> {
    return clamp(vec3<i32>(floor((x - sim.origin.xyz) / sim.origin.w)), vec3<i32>(0), air_dims() - 1);
}
// The haze as `haze_at` reads it, by a wall: a trace from `home` stops at a
// closed face, and only haze on its side of one is blended.
fn haze_beside(base: u32, x_in: vec3<f32>, home: vec3<i32>) -> Sample {
    var x = x_in;
    var c = home;
    let cell = sim.origin.w;
    for (var axis = 0u; axis < 3u; axis++) {
        let end = air_cell_at(x)[axis];
        let by = clamp(end - c[axis], -1, 1);
        if by == 0 { continue; }
        var face = c;
        face[axis] += max(by, 0);
        if openness(wall_of(face))[axis] > 0.0 {
            c[axis] += by;
        } else {
            let side = sim.origin[axis] + f32(face[axis]) * cell;
            x[axis] = side - f32(by) * 0.01 * cell;
        }
    }
    let own = air_cell_at(x);
    let d = fine_dims();
    let g = clamp((x - sim.origin.xyz) / (0.5 * cell) - 0.5, vec3<f32>(0.0), vec3<f32>(d - 1) - 1e-3);
    let c0 = min(vec3<i32>(floor(g)), d - 2);
    let f = g - vec3<f32>(c0);
    var out = Sample(0.0, 1e30, 0.0);
    var weight = 0.0;
    for (var k = 0u; k < 8u; k++) {
        let step = vec3<i32>(i32(k & 1u), i32((k >> 1u) & 1u), i32(k >> 2u));
        let q = c0 + step;
        if !reaches(own, q / 2) { continue; }
        let s = haze[base + fine_index(q)];
        let w3 = mix(1.0 - f, f, vec3<f32>(step));
        let w = w3.x * w3.y * w3.z;
        out.value += w * s;
        weight += w;
        out.low = min(out.low, s);
        out.high = max(out.high, s);
    }
    out.value /= max(weight, 1e-6);
    return out;
}
fn haze_from(base: u32, x: vec3<f32>, home: vec3<i32>, near: bool) -> Sample {
    if near { return haze_beside(base, x, home); }
    return haze_at(base, x);
}

// Where a stored air quantity of cell `c` sits.
fn component_place(c: vec3<i32>, component: u32) -> vec3<f32> {
    let axis = vec3<f32>(vec3<bool>(component == 0u, component == 1u, component == 2u));
    return cell_middle(c) - 0.5 * sim.origin.w * axis;
}

// ---- seeding: still air, and haze in the clouds the procedural field has
// (`medium.wgsl`), so a seek starts from haze that looks like the room's.

@compute @workgroup_size(256)
fn seed_air(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x < sim.air.w {
        air[REGION_U + id.x] = vec4<f32>(0.0);
    }
    let levels = arrayLength(&mg);
    if id.x < levels {
        mg[id.x] = vec2<f32>(0.0);
    }
}

@compute @workgroup_size(256)
fn seed_haze(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= sim.fine.w {
        return;
    }
    let x = fine_middle(fine_coord(i));
    let q = x / sim.haze.z * 2.0;
    let field = textureSampleLevel(noise_field, noise_sampler, q * FIELD_INV_CELLS, 0.0).x;
    let contrast = 2.0 * smoothstep(-0.22, 0.22, field) - 1.0;
    // A room the hazers have worked for a while: lumps of haze, thicker up
    // under the roof, where the warm air carries it, and toward the stage,
    // where the machines are. Both average about one over the room.
    let span = domain_hi() - sim.origin.xyz;
    let up = (x.z - sim.origin.z) / max(span.z, 1.0);
    let back = (x.y - sim.origin.y) / max(span.y, 1.0);
    let layer = mix(0.6, 1.4, smoothstep(0.06, 0.95, up)) * mix(1.2, 0.8, back);
    let outside = (wall_of(fine_coord(i) / 2) & OUTSIDE) != 0u;
    let seeded = select(max(layer * (1.0 + sim.haze.w * contrast), 0.0), sim.room.y, outside);
    let parity = u32(sim.clock.x);
    haze[(1u - parity) * sim.fine.w + i] = seeded;
    haze[parity * sim.fine.w + i] = seeded;
    if i == 0u {
        // The first step takes the room as at the mean it is held to.
        let mean = u32(sim.room.x * TOTAL_SCALE);
        atomicStore(&totals[0], mean);
        atomicStore(&totals[1], mean);
    }
}

// The air's velocity at each cell's middle and its temperature, for the
// traces to filter.
@compute @workgroup_size(4, 4, 4)
fn pack_velocity(@builtin(global_invocation_id) id: vec3<u32>) {
    let c = vec3<i32>(id);
    let d = air_dims();
    if !inside(c, d) {
        return;
    }
    let a = air[REGION_U + air_index(c)];
    let x = select(0.0, air[REGION_U + air_index(c + vec3<i32>(1, 0, 0))].x, c.x + 1 < d.x);
    let y = select(0.0, air[REGION_U + air_index(c + vec3<i32>(0, 1, 0))].y, c.y + 1 < d.y);
    let z = select(0.0, air[REGION_U + air_index(c + vec3<i32>(0, 0, 1))].z, c.z + 1 < d.z);
    textureStore(velocity_out, id, vec4<f32>(0.5 * (a.xyz + vec3<f32>(x, y, z)), a.w));
}

// MacCormack, forward: HAT(x) = U(x − dt u).
@compute @workgroup_size(256)
fn advect_forward(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= sim.air.w {
        return;
    }
    let c = air_coord(i);
    var out = vec4<f32>(0.0);
    for (var component = 0u; component < 4u; component++) {
        if component < 3u && c[component] == 0 {
            continue;
        }
        let origin_p = trace(component_place(c, component), sim.clock.z);
        out[component] = air_component(REGION_U, origin_p, component).value;
    }
    air[region_hat() + i] = finite4(out);
}

// MacCormack, corrected: NEW = HAT + (U − HAT run backwards) / 2, or HAT
// where that leaves the range it was traced from.
@compute @workgroup_size(256)
fn advect_correct(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= sim.air.w {
        return;
    }
    let c = air_coord(i);
    let hat = air[region_hat() + i];
    let now = air[REGION_U + i];
    var out = vec4<f32>(0.0);
    for (var component = 0u; component < 4u; component++) {
        if component < 3u && c[component] == 0 {
            continue;
        }
        let p = component_place(c, component);
        let range = air_component(REGION_U, trace(p, sim.clock.z), component);
        let back = air_component(region_hat(), trace(p, -sim.clock.z), component).value;
        let corrected = hat[component] + 0.5 * (now[component] - back);
        out[component] = select(corrected, hat[component], corrected < range.low || corrected > range.high);
    }
    air[region_new() + i] = finite4(out);
}

fn centred(c_in: vec3<i32>) -> vec3<f32> {
    let d = air_dims();
    let c = clamp(c_in, vec3<i32>(0), d - 1);
    let a = air[region_new() + air_index(c)];
    let x = select(0.0, air[region_new() + air_index(c + vec3<i32>(1, 0, 0))].x, c.x + 1 < d.x);
    let y = select(0.0, air[region_new() + air_index(c + vec3<i32>(0, 1, 0))].y, c.y + 1 < d.y);
    let z = select(0.0, air[region_new() + air_index(c + vec3<i32>(0, 0, 1))].z, c.z + 1 < d.z);
    return 0.5 * (a.xyz + vec3<f32>(x, y, z));
}

// The advected air's vorticity at each middle: xyz ω, w |ω|.
@compute @workgroup_size(256)
fn curl(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= sim.air.w {
        return;
    }
    let c = air_coord(i);
    let dx = centred(c + vec3<i32>(1, 0, 0)) - centred(c - vec3<i32>(1, 0, 0));
    let dy = centred(c + vec3<i32>(0, 1, 0)) - centred(c - vec3<i32>(0, 1, 0));
    let dz = centred(c + vec3<i32>(0, 0, 1)) - centred(c - vec3<i32>(0, 0, 1));
    let w = vec3<f32>(dy.z - dz.y, dz.x - dx.z, dx.y - dy.x) / (2.0 * sim.origin.w);
    air[region_curl() + i] = finite4(vec4<f32>(w, length(w)));
}

// Each middle's vorticity confinement, once, into the HAT region, which the
// advection is done with. CURL → HAT.
@compute @workgroup_size(256)
fn confine(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= sim.air.w {
        return;
    }
    air[region_hat() + i] = finite4(vec4<f32>(confinement_at(air_coord(i)), 0.0));
}
fn confinement(c: vec3<i32>) -> vec3<f32> {
    return air[region_hat() + air_index(c)].xyz;
}

fn curl_at(c: vec3<i32>) -> vec4<f32> {
    return air[region_curl() + air_index(clamp(c, vec3<i32>(0), air_dims() - 1))];
}

// Vorticity confinement at a middle: h (N × ω), N up the gradient of |ω|.
fn confinement_at(c: vec3<i32>) -> vec3<f32> {
    let g = vec3<f32>(
        curl_at(c + vec3<i32>(1, 0, 0)).w - curl_at(c - vec3<i32>(1, 0, 0)).w,
        curl_at(c + vec3<i32>(0, 1, 0)).w - curl_at(c - vec3<i32>(0, 1, 0)).w,
        curl_at(c + vec3<i32>(0, 0, 1)).w - curl_at(c - vec3<i32>(0, 0, 1)).w,
    );
    let length_g = length(g);
    if length_g < 1e-5 {
        return vec3<f32>(0.0);
    }
    return cross(g / length_g, curl_at(c).xyz) * sim.origin.w;
}

// The heat put into the air at `x`, kelvin a second: each source's watts in
// a Gaussian about a cell wide, over the air's heat capacity.
fn heating(c: vec3<i32>, x: vec3<f32>) -> f32 {
    let tile_c = c / 8;
    let tile = (u32(tile_c.z) * sim.tiles.y + u32(tile_c.y)) * sim.tiles.x + u32(tile_c.x);
    let s = heat_width();
    var q = 0.0;
    for (var k = tiles[tile]; k < tiles[tile + 1u]; k++) {
        let source = heat[tiles[k]];
        let r = x - source.xyz;
        q += source.w * exp(-dot(r, r) / (s * s)) / (PI_3_2 * s * s * s);
    }
    return q / RHO_CP;
}
fn heat_width() -> f32 {
    return max(0.35, 0.75 * sim.origin.w);
}

// A jet pulls the air in a disc in front of it toward its own speed.
struct Jets {
    velocity: vec3<f32>,
    weight: f32,
};
fn jet(jets: ptr<function, Jets>, x: vec3<f32>, at: vec3<f32>, aim: vec3<f32>, speed: f32, radius: f32, depth: f32) {
    let r = x - at;
    let along = dot(r, aim);
    let across = r - aim * along;
    let w = exp(-dot(across, across) / (radius * radius)) * exp(-along * along / (depth * depth));
    if w < 1e-3 {
        return;
    }
    (*jets).velocity += aim * speed * w;
    (*jets).weight += w;
}

// Everything that pushes the air, and the heat in it. NEW → U.
@compute @workgroup_size(256)
fn forces(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= sim.air.w {
        return;
    }
    let dt = sim.clock.z;
    let t = sim.clock.y;
    let c = air_coord(i);
    let d = air_dims();
    let v = air[region_new() + i];
    let middle = cell_middle(c);

    // Temperature: the rig's heat and the hazers' warm vapour, then the
    // slow loss to the room.
    var kelvin = v.w + dt * heating(c, middle) * sim.controls.z;
    for (var m = 0u; m < hazer_count(); m++) {
        let h = hazers[m];
        let r = middle - (h.at.xyz + h.aim.xyz * 0.25);
        kelvin += dt * 12.0 * hazer_output(h, t) * exp(-dot(r, r) / 0.09);
    }
    kelvin = clamp(kelvin * exp(-dt / 40.0), -60.0, 60.0);

    var faces = v.xyz;
    let wall = wall_of(c);
    let open = openness(wall);
    let reach = max(sim.origin.w, 0.25);
    for (var axis = 0u; axis < 3u; axis++) {
        let e = vec3<i32>(vec3<bool>(axis == 0u, axis == 1u, axis == 2u));
        if open[axis] <= 0.0 {
            faces[axis] = 0.0;
            continue;
        }
        let x = middle - 0.5 * sim.origin.w * vec3<f32>(e);
        var f = 0.0;
        // Buoyancy, on the vertical faces.
        if axis == 2u {
            f += BETA * 0.5 * (kelvin + air[region_new() + air_index(c - e)].w);
        }
        f += sim.controls.x * 0.3 * 0.5 * (confinement(c)[axis] + confinement(c - e)[axis]);
        // Drafts: a slowly turning noise force; the projection keeps only
        // its divergence-free part.
        let q = x / 3.0 + vec3<f32>(t * 0.021, -t * 0.013, t * 0.017) + f32(axis) * 17.3;
        f += (value_noise(q) - 0.5) * 0.05 * sim.controls.y;
        var u = faces[axis] + dt * f;
        // The hazers' jets.
        var jets = Jets(vec3<f32>(0.0), 0.0);
        for (var m = 0u; m < hazer_count(); m++) {
            let h = hazers[m];
            let o = hazer_output(h, t);
            jet(&jets, x, h.at.xyz + h.aim.xyz * 0.3, h.aim.xyz, 4.5 * min(o, 2.0), max(0.22, reach), max(0.25, reach));
        }
        // The house air.
        for (var k = 0u; k < 4u && (wall & ROOM) != 0u; k++) {
            let v = vent(k);
            let speed = select(EXTRACT_SPEED, SUPPLY_SPEED, k < 2u) * sim.controls.y;
            jet(&jets, x, v.at, v.aim, speed, VENT_RADIUS, VENT_DEPTH);
        }
        if jets.weight > 1e-3 {
            let target_speed = jets.velocity[axis] / jets.weight;
            u = mix(u, target_speed, 1.0 - exp(-dt * 25.0 * saturate(jets.weight)));
        }
        // A little drag: a closed room must not slosh forever.
        faces[axis] = clamp(u * exp(-0.12 * dt), -30.0, 30.0);
    }
    air[REGION_U + i] = finite4(vec4<f32>(faces, kelvin));
}

fn level_dims(l: u32) -> vec3<i32> {
    return air_dims() >> vec3<u32>(l);
}
fn level_count(l: u32) -> u32 {
    let d = level_dims(l);
    return u32(d.x * d.y * d.z);
}
fn level_offset(l: u32) -> u32 {
    var offset = 0u;
    for (var k = 0u; k < l; k++) {
        offset += level_count(k);
    }
    return offset;
}
fn level_index(l: u32, offset: u32, c: vec3<i32>) -> u32 {
    let d = level_dims(l);
    return offset + (u32(c.z) * u32(d.y) + u32(c.y)) * u32(d.x) + u32(c.x);
}
fn level_coord(l: u32, i: u32) -> vec3<i32> {
    let d = vec3<u32>(level_dims(l));
    return vec3<i32>(vec3<u32>(i % d.x, (i / d.x) % d.y, i / (d.x * d.y)));
}

// How open the face from cell `c` of a level to its neighbour `k` is, 0 off
// the grid.
fn way(l: u32, offset: u32, c: vec3<i32>, k: u32) -> f32 {
    let axis = k >> 1u;
    // The high neighbour's own low face, or this cell's.
    var q = c;
    if (k & 1u) == 0u {
        q[axis] += 1;
        if q[axis] >= level_dims(l)[axis] { return 0.0; }
    }
    return openness(walls[level_index(l, offset, q)])[axis];
}

// A closed room fixes pressure only up to a constant, and a warm-started
// solve lets it drift until differences drown in rounding; (L − ε) p = f
// pins it.
fn epsilon(l: u32) -> f32 {
    return 1e-4 * f32(1u << (2u * l));
}

const NEIGHBOURS: array<vec3<i32>, 6> = array<vec3<i32>, 6>(
    vec3<i32>(1, 0, 0), vec3<i32>(-1, 0, 0), vec3<i32>(0, 1, 0),
    vec3<i32>(0, -1, 0), vec3<i32>(0, 0, 1), vec3<i32>(0, 0, -1),
);

struct Around {
    sum: f32,
    count: f32,
};
fn around(l: u32, offset: u32, c: vec3<i32>) -> Around {
    var a = Around(0.0, 0.0);
    for (var k = 0u; k < 6u; k++) {
        let open = way(l, offset, c, k);
        if open > 0.0 {
            a.sum += open * mg[level_index(l, offset, c + NEIGHBOURS[k])].x;
            a.count += open;
        }
    }
    return a;
}
// Whether the pressure at `j` is the weather's: the open air at the grid's
// edge, which takes and gives whatever the room does.
fn held(j: u32) -> bool {
    return (walls[j] & EDGE) != 0u;
}
fn residual(l: u32, offset: u32, c: vec3<i32>) -> f32 {
    let j = level_index(l, offset, c);
    if held(j) { return 0.0; }
    let m = mg[j];
    let a = around(l, offset, c);
    return m.y - (a.sum - (a.count + epsilon(l)) * m.x);
}

// Each cell's net outflow, the pressure equation's right-hand side. The
// pressure is kept from the step before: the warm start.
@compute @workgroup_size(256)
fn divergence(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= sim.air.w {
        return;
    }
    let c = air_coord(i);
    let d = air_dims();
    // What goes through a face that is open in part is that part of it.
    let own = air[REGION_U + i].xyz * openness(walls[i]);
    var out = -(own.x + own.y + own.z);
    for (var axis = 0u; axis < 3u; axis++) {
        var q = c;
        q[axis] += 1;
        if q[axis] < d[axis] {
            let j = air_index(q);
            out += air[REGION_U + j][axis] * openness(walls[j])[axis];
        }
    }
    mg[i].y = finite(out);
}

// Red-black Gauss-Seidel on one level, a little over-relaxed.
@compute @workgroup_size(256)
fn relax(@builtin(global_invocation_id) id: vec3<u32>) {
    let l = pass_level.level;
    if id.x >= level_count(l) {
        return;
    }
    let c = level_coord(l, id.x);
    if u32((c.x + c.y + c.z) & 1) != pass_level.color {
        return;
    }
    let offset = level_offset(l);
    let j = offset + id.x;
    if held(j) {
        mg[j].x = 0.0;
        return;
    }
    let a = around(l, offset, c);
    let m = mg[j];
    mg[j].x = finite(mix(m.x, (a.sum - m.y) / (a.count + epsilon(l)), pass_level.omega));
}

// A cell of a coarser level takes the residual of its eight children.
@compute @workgroup_size(256)
fn restrict_residual(@builtin(global_invocation_id) id: vec3<u32>) {
    let l = pass_level.level;
    if id.x >= level_count(l) {
        return;
    }
    let c = level_coord(l, id.x);
    let finer = level_offset(l - 1u);
    var r = 0.0;
    for (var k = 0u; k < 8u; k++) {
        r += residual(l - 1u, finer, c * 2 + vec3<i32>(i32(k & 1u), i32((k >> 1u) & 1u), i32(k >> 2u)));
    }
    // The stencil carries h², and h doubles.
    mg[level_offset(l) + id.x] = vec2<f32>(0.0, finite(4.0 * r / 8.0));
}

// A level takes the coarser level's correction, trilinear between its
// middles.
@compute @workgroup_size(256)
fn prolong(@builtin(global_invocation_id) id: vec3<u32>) {
    let l = pass_level.level;
    if id.x >= level_count(l) {
        return;
    }
    let c = level_coord(l, id.x);
    let coarse = level_dims(l + 1u);
    let coarse_offset = level_offset(l + 1u);
    let g = clamp((vec3<f32>(c) + 0.5) * 0.5 - 0.5, vec3<f32>(0.0), vec3<f32>(coarse - 1));
    let c0 = max(min(vec3<i32>(floor(g)), coarse - 2), vec3<i32>(0));
    let f = saturate(g - vec3<f32>(c0));
    var s: array<f32, 8>;
    for (var k = 0u; k < 8u; k++) {
        let q = min(c0 + vec3<i32>(i32(k & 1u), i32((k >> 1u) & 1u), i32(k >> 2u)), coarse - 1);
        s[k] = mg[level_index(l + 1u, coarse_offset, q)].x;
    }
    let j = level_offset(l) + id.x;
    mg[j].x = finite(mg[j].x + finite(sample_of(s, f).value));
}

// The coarsest level, solved in one workgroup's memory. It is about ten
// cells across, where over-relaxed Gauss-Seidel at near the best ω,
// 2 / (1 + sin(π / 10)), takes the error down about 2.3 times a sweep: 24
// sweeps leave a billionth of it.
const COARSE_MAX: u32 = 1024u;
const COARSE_SWEEPS: u32 = 24u;
const COARSE_OMEGA: f32 = 1.55;
var<workgroup> coarse_p: array<f32, COARSE_MAX>;
var<workgroup> coarse_f: array<f32, COARSE_MAX>;

@compute @workgroup_size(256)
fn solve_coarse(@builtin(local_invocation_index) t: u32) {
    let l = 3u;
    let n = level_count(l);
    let offset = level_offset(l);
    let d = level_dims(l);
    for (var k = t; k < n; k += 256u) {
        coarse_p[k] = 0.0;
        coarse_f[k] = mg[offset + k].y;
    }
    workgroupBarrier();
    for (var sweep = 0u; sweep < COARSE_SWEEPS; sweep++) {
        for (var color = 0u; color < 2u; color++) {
            for (var k = t; k < n; k += 256u) {
                let c = level_coord(l, k);
                if u32((c.x + c.y + c.z) & 1) == color && !held(offset + k) {
                    var sum = 0.0;
                    var count = 0.0;
                    for (var q6 = 0u; q6 < 6u; q6++) {
                        let q = c + NEIGHBOURS[q6];
                        let open = way(l, offset, c, q6);
                        if open > 0.0 {
                            sum += open * coarse_p[(u32(q.z) * u32(d.y) + u32(q.y)) * u32(d.x) + u32(q.x)];
                            count += open;
                        }
                    }
                    coarse_p[k] = finite(mix(coarse_p[k], (sum - coarse_f[k]) / (count + epsilon(l)), COARSE_OMEGA));
                }
            }
            workgroupBarrier();
        }
    }
    for (var k = t; k < n; k += 256u) {
        mg[offset + k] = vec2<f32>(coarse_p[k], coarse_f[k]);
    }
}

// Subtract the pressure's gradient from every inner face: the air is left
// divergence free, and nothing flows through the walls.
@compute @workgroup_size(256)
fn project(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= sim.air.w {
        return;
    }
    let c = air_coord(i);
    var v = air[REGION_U + i];
    let p = mg[i].x;
    let open = openness(walls[i]);
    for (var axis = 0u; axis < 3u; axis++) {
        let e = vec3<i32>(vec3<bool>(axis == 0u, axis == 1u, axis == 2u));
        if open[axis] <= 0.0 {
            v[axis] = 0.0;
        } else {
            v[axis] -= p - mg[air_index(c - e)].x;
        }
    }
    air[REGION_U + i] = finite4(v);
}

fn haze_source() -> u32 {
    return u32(sim.clock.x) * sim.fine.w;
}
fn haze_destination() -> u32 {
    return (1u - u32(sim.clock.x)) * sim.fine.w;
}
fn haze_hat() -> u32 {
    return 2u * sim.fine.w;
}

@compute @workgroup_size(256)
fn haze_forward(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= sim.fine.w {
        return;
    }
    let c = fine_coord(i);
    let near = (wall_of(c / 2) & NEAR) != 0u;
    haze[haze_hat() + i] = haze_from(haze_source(), trace(fine_middle(c), sim.clock.z), c / 2, near).value;
}

// The haze corrected, the hazers' fresh haze added and what has settled
// out over the step taken away. The house holds the room's mean at the Haze
// control's: what the hazers do not make comes in with the supply air, and
// what they make too much of goes out the extract.
@compute @workgroup_size(256)
fn haze_correct(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= sim.fine.w {
        return;
    }
    let dt = sim.clock.z;
    let c = fine_coord(i);
    let home = c / 2;
    let wall = wall_of(home);
    let near = (wall & NEAR) != 0u;
    let x = fine_middle(c);
    let hat = haze[haze_hat() + i];
    let now = haze[haze_source() + i];
    let range = haze_from(haze_source(), trace(x, dt), home, near);
    let back = haze_from(haze_hat(), trace(x, -dt), home, near).value;
    var d = hat + 0.5 * (now - back);
    d = select(d, hat, d < range.low || d > range.high);
    // Each hazer's haze in a Gaussian at its nozzle, which its jet carries
    // off.
    let s = max(0.3, 0.5 * sim.origin.w);
    for (var m = 0u; m < hazer_count(); m++) {
        let h = hazers[m];
        let r = x - (h.at.xyz + h.aim.xyz * 0.3);
        d += dt * h.at.w * hazer_output(h, sim.clock.y) * exp(-dot(r, r) / (s * s)) / (PI_3_2 * s * s * s);
    }
    let life = sim.haze.x;
    d *= exp(-dt / life);
    // The room's mean after the step before, and the haze a second the
    // house must bring in (or take out) to hold it at one.
    let parity = u32(sim.clock.x);
    let mean = f32(atomicLoad(&totals[1u - parity])) / TOTAL_SCALE / sim.room.x;
    let volume = sim.room.x * pow(0.5 * sim.origin.w, 3.0);
    let rate = (mean / life + (1.0 - mean) / HOLD_S) * volume;
    if (wall & ROOM) == 0u {
        if (wall & OUTSIDE) != 0u {
            // The open air carries off what comes out of the room.
            d = mix(sim.room.y, d, exp(-dt / CLEARS_S));
        }
    } else if rate > 0.0 {
        let w = vent_weight(0u, x) + vent_weight(1u, x);
        d += dt * rate * w / (2.0 * VENT_VOLUME);
    } else {
        let w = vent_weight(2u, x) + vent_weight(3u, x);
        d = max(d + dt * rate * w / (2.0 * VENT_VOLUME), 0.0);
    }
    haze[haze_destination() + i] = clamp(finite(d), 0.0, PEAK_HAZE);
    if i == 0u {
        // This step's sum (`haze_total`) goes in the slot just read.
        atomicStore(&totals[parity], 0u);
    }
}

// The step's haze in the room, summed into its parity's total: a workgroup
// adds its cells in a fixed order, then the whole as an integer.
var<workgroup> partial: array<f32, 256>;
@compute @workgroup_size(256)
fn haze_total(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) t: u32) {
    var own = 0.0;
    if id.x < sim.fine.w && (wall_of(fine_coord(id.x) / 2) & ROOM) != 0u {
        own = haze[haze_destination() + id.x];
    }
    partial[t] = own;
    for (var stride = 128u; stride > 0u; stride >>= 1u) {
        workgroupBarrier();
        if t < stride {
            partial[t] += partial[t + stride];
        }
    }
    if t == 0u {
        atomicAdd(&totals[u32(sim.clock.x)], u32(round(partial[0] * TOTAL_SCALE)));
    }
}

// The haze the renderer reads: this step's slot, as a filterable texture, and
// in y where it is the open air's, which the procedural field shapes.
@compute @workgroup_size(4, 4, 4)
fn pack_haze(@builtin(global_invocation_id) id: vec3<u32>) {
    let c = vec3<i32>(id);
    if !inside(c, fine_dims()) {
        return;
    }
    // The last step wrote the slot its parity names as destination.
    let outside = f32((wall_of(c / 2) & OUTSIDE) != 0u);
    textureStore(field_out, id, vec4<f32>(haze[haze_destination() + fine_index(c)], outside, 0.0, 0.0));
}

