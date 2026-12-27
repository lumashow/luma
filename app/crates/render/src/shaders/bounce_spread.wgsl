// Bounced light, every frame after the discs are lit (`bounce_relight.wgsl`):
// each patch and group takes its discs' mean, then what it sends on of every
// bounce after the first (`bounce/further.rs`), and then every receiver adds
// up what its links bring. Prefixed by `bounce_common.wgsl`.
//
// `radiosity` holds what each emitter sends out, W/m2, and in `a` the share
// of it that is open ground's daylight: discs, then patches, then groups. Past
// them it holds what each patch sends on of the further bounces. `landed` holds two values a disc: the bounced light landing
// on it, and the bounced light it mirrors toward the eye. Indoors both
// hold the sky's light too, past whatever opening it comes by: the first's
// `a` is how much of it is here, and the scene pass leaves that share out.

/// The mean of emitters' light, each weighed by its area, and the share of
/// it that is open ground's daylight.
struct Mean { light: vec3<f32>, known: f32 };

fn mean_add(mean: ptr<function, Mean>, sent: vec4<f32>, area: f32) {
    (*mean).light += area * sent.rgb;
    (*mean).known += area * sent.a * (sent.r + sent.g + sent.b);
}

fn mean_of(mean: Mean, area: f32) -> vec4<f32> {
    let light = mean.light;
    return vec4<f32>(light / max(area, 1e-9), mean.known / max(light.r + light.g + light.b, 1e-9));
}

struct BouncePatch { start: u32, count: u32, group: u32, area: f32 };
struct BounceGroup { start: u32, count: u32, area: f32, pad: f32 };
struct BounceAirSky { faces: array<vec4<f32>, 6> };
// The low twenty bits of `node` are the emitter's, the rest what glass on the
// way takes (`link_tint`).
struct BounceLink { node: u32, weight: f32, size: f32, dir: u32 };

@group(0) @binding(0) var<uniform> field: BounceField;
@group(0) @binding(1) var<storage, read> discs: array<BounceDisc>;
@group(0) @binding(2) var<storage, read> patches: array<BouncePatch>;
@group(0) @binding(3) var<storage, read> groups: array<BounceGroup>;
@group(0) @binding(4) var<storage, read_write> radiosity: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> starts: array<u32>;
@group(0) @binding(6) var<storage, read> links: array<BounceLink>;
@group(0) @binding(7) var<storage, read_write> landed: array<vec4<f32>>;
@group(0) @binding(8) var air_out: texture_storage_3d<rgba16float, write>;
@group(0) @binding(9) var<storage, read> daylight: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read> air_sky: array<BounceAirSky>;
// The sky probe's mean, then its lobes on +x -x +y -y +z -z
// (`environment_ambient.wgsl`): E / pi.
@group(0) @binding(11) var<uniform> probe: array<vec4<f32>, 7>;
// What the haze sees of the sky at each of its points, as `air_sky`, and the
// share of an open sky's light it comes to this frame (`sun_shafts.wgsl`).
@group(0) @binding(12) var<storage, read> fog_sky: array<BounceAirSky>;
@group(0) @binding(13) var fog_out: texture_storage_3d<rgba16float, write>;

/// The surface's own shine of a light `size` big in its sky, toward `l`,
/// widened by that size so neighbouring lights join up.
fn shine_of(disc: BounceDisc, v: vec3<f32>, l: vec3<f32>, size: f32) -> vec3<f32> {
    let nol = dot(disc.normal, l);
    if nol <= 0.0 { return vec3<f32>(0.0); }
    let nov = max(dot(disc.normal, v), 1e-3);
    let a = disc.roughness * disc.roughness;
    let wide = min(a + field.eye.w * sqrt(size), 1.0);
    let h = normalize(v + l);
    let noh = max(dot(disc.normal, h), 0.0);
    let lobe = noh * noh * (wide * wide - 1.0) + 1.0;
    let d = wide * wide / (3.14159265 * lobe * lobe);
    let k2 = wide * 0.5;
    let visible = 1.0 / (4.0 * (nov * (1.0 - k2) + k2) * (nol * (1.0 - k2) + k2));
    let fresnel = disc.f0 + (vec3<f32>(1.0) - disc.f0) * pow(1.0 - max(dot(v, h), 0.0), 5.0);
    return size * nol * d * visible * fresnel;
}

/// What glass leaves of a link's light: `pack_tint` (`bounce/bake.rs`).
fn link_tint(taken: u32) -> vec3<f32> {
    let left = 1.0 - vec3<f32>(vec3<u32>(taken & 15u, (taken >> 4u) & 15u, taken >> 8u)) / 15.0;
    return left * left;
}

/// What a node sends a receiver that is `indoors`, 0 to 1. Outdoors the
/// scene pass has open ground's daylight already, from the sky probe.
fn sent_to(node: u32, indoors: f32) -> vec3<f32> {
    let sent = radiosity[node & 0xfffffu];
    return link_tint(node >> 20u) * sent.rgb * (1.0 - sent.a * (1.0 - indoors));
}

@compute @workgroup_size(64)
fn pull_patches(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= field.counts.y { return; }
    let run = patches[id.x];
    var mean = Mean(vec3<f32>(0.0), 0.0);
    for (var k = run.start; k < run.start + run.count; k++) {
        mean_add(&mean, radiosity[k], discs[k].area);
    }
    radiosity[field.counts.x + id.x] = mean_of(mean, run.area);
}

@compute @workgroup_size(64)
fn pull_groups(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= field.counts.z { return; }
    let group = groups[id.x];
    let first = field.counts.x;
    var mean = Mean(vec3<f32>(0.0), 0.0);
    for (var k = group.start; k < group.start + group.count; k++) {
        mean_add(&mean, radiosity[first + k], patches[k].area);
    }
    radiosity[first + field.counts.y + id.x] = mean_of(mean, group.area);
}

/// Where the further bounces' light starts in `radiosity`.
fn further_first() -> u32 {
    return field.counts.x + field.counts.y + field.counts.z;
}

// Each patch: what it sends on of every bounce after the first landing. A
// patch's links are the last receivers'.
@compute @workgroup_size(64)
fn gather_further(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= field.counts.y { return; }
    let receiver = field.counts.x + field.counts.w + id.x;
    var sum = vec3<f32>(0.0);
    for (var k = starts[receiver]; k < starts[receiver + 1u]; k++) {
        let link = links[k];
        sum += link.weight * link_tint(link.node >> 20u) * radiosity[link.node & 0xfffffu].rgb;
    }
    radiosity[further_first() + id.x] = vec4<f32>(sum, 0.0);
}

// Each emitter: its patch's further light over its own. None of that is open
// ground's daylight as the sky probe has it.
@compute @workgroup_size(64)
fn take_further(@builtin(global_invocation_id) id: vec3<u32>) {
    let node = id.x;
    let first = further_first();
    if node >= first { return; }
    var more = vec3<f32>(0.0);
    if node < field.counts.x {
        more = radiosity[first + discs[node].patch_index].rgb;
    } else if node < field.counts.x + field.counts.y {
        more = radiosity[first + node - field.counts.x].rgb;
    } else {
        let group = groups[node - field.counts.x - field.counts.y];
        for (var k = group.start; k < group.start + group.count; k++) {
            more += patches[k].area * radiosity[first + k].rgb;
        }
        more /= max(group.area, 1e-9);
    }
    let own = radiosity[node];
    let light = own.rgb + more;
    let known = own.a * (own.r + own.g + own.b) / max(light.r + light.g + light.b, 1e-9);
    radiosity[node] = vec4<f32>(light, known);
}

// Each disc: the bounced light on its face, and the bounced light it
// mirrors toward the eye. Each link is a small light in the disc's sky, and
// what it sees of the real one is another.
@compute @workgroup_size(64)
fn gather_discs(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= field.counts.x { return; }
    let disc = discs[id.x];
    let v = normalize(field.eye.xyz - disc.pos);
    var sum = vec3<f32>(0.0);
    var shine = vec3<f32>(0.0);
    for (var k = starts[id.x]; k < starts[id.x + 1u]; k++) {
        let link = links[k];
        let sent = sent_to(link.node, disc.indoors);
        sum += link.weight * sent;
        shine += sent * shine_of(disc, v, bounce_unpack_direction(link.dir), link.size);
    }
    let sky = max(max(disc.sky.r, disc.sky.g), disc.sky.b);
    if disc.indoors > 0.0 && sky > 0.0 {
        let light = daylight[id.x].rgb * disc.indoors;
        sum += light;
        shine += light / sky * shine_of(disc, v, bounce_unpack_direction(disc.sky_toward), sky);
    }
    landed[id.x * 2u] = vec4<f32>(sum, disc.indoors);
    landed[id.x * 2u + 1u] = vec4<f32>(shine, 0.0);
}

// Each point in the air: the bounced light on six faces, +x -x +y -y +z -z,
// each a slab of the air texture along z. A point has one list of links,
// and each face takes of a link what comes from its side. `a` is whether
// it is indoors, as a disc's is. A seventh slab holds the surfaces' light
// from every side at once, the mean radiance, for the haze: the sky's it has
// from `light_fog`.
@compute @workgroup_size(64)
fn gather_air(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= field.counts.w { return; }
    let receiver = field.counts.x + id.x;
    let sky = air_sky[id.x];
    let indoors = sky.faces[0].w;
    var plus = mat3x3<f32>(vec3<f32>(0.0), vec3<f32>(0.0), vec3<f32>(0.0));
    var minus = mat3x3<f32>(vec3<f32>(0.0), vec3<f32>(0.0), vec3<f32>(0.0));
    for (var k = starts[receiver]; k < starts[receiver + 1u]; k++) {
        let link = links[k];
        let sent = link.size * sent_to(link.node, indoors);
        let l = bounce_unpack_direction(link.dir);
        plus[0] += sent * max(l.x, 0.0);
        plus[1] += sent * max(l.y, 0.0);
        plus[2] += sent * max(l.z, 0.0);
        minus[0] += sent * max(-l.x, 0.0);
        minus[1] += sent * max(-l.y, 0.0);
        minus[2] += sent * max(-l.z, 0.0);
    }
    // A light all round puts pi of itself on each of six faces.
    let around = (plus[0] + plus[1] + plus[2] + minus[0] + minus[1] + minus[2]) / (6.0 * 3.14159265);
    for (var axis = 0u; axis < 3u; axis++) {
        plus[axis] += indoors * 3.14159265 * sky.faces[axis * 2u].rgb * probe[1u + axis * 2u].rgb;
        minus[axis] += indoors * 3.14159265 * sky.faces[axis * 2u + 1u].rgb * probe[2u + axis * 2u].rgb;
    }
    let dims = vec3<u32>(field.air_dims.xyz);
    let at = vec3<u32>(id.x % dims.x, (id.x / dims.x) % dims.y, id.x / (dims.x * dims.y));
    textureStore(air_out, vec3<u32>(at.xy, at.z + 6u * dims.z), vec4<f32>(around, 1.0));
    for (var axis = 0u; axis < 3u; axis++) {
        textureStore(air_out, vec3<u32>(at.xy, at.z + (axis * 2u) * dims.z), vec4<f32>(plus[axis], indoors));
        textureStore(air_out, vec3<u32>(at.xy, at.z + (axis * 2u + 1u) * dims.z), vec4<f32>(minus[axis], indoors));
    }
}

// Each of the haze's points: the share of an open sky's light that reaches
// it, side by side, so a window to the sunset brings its colour. `a` is
// whether it is indoors.
@compute @workgroup_size(64)
fn light_fog(@builtin(global_invocation_id) id: vec3<u32>) {
    let dims = vec3<u32>(field.fog_dims.xyz);
    if id.x >= dims.x * dims.y * dims.z { return; }
    let sky = fog_sky[id.x];
    var light = vec3<f32>(0.0);
    var open = vec3<f32>(0.0);
    for (var face = 0u; face < 6u; face++) {
        let lobe = probe[1u + face].rgb;
        light += sky.faces[face].rgb * lobe;
        open += lobe;
    }
    let at = vec3<u32>(id.x % dims.x, (id.x / dims.x) % dims.y, id.x / (dims.x * dims.y));
    textureStore(fog_out, at, vec4<f32>(light / max(open, vec3<f32>(1e-9)), sky.faces[0].w));
}
