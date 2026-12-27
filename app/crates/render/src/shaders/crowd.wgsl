// Draws the crowd: skins each person with the matrices `crowd_pose.wgsl` left
// and lights them as any other surface (`shade`, in `scene.wgsl`, which this
// follows), but by the fixture light `crowd_light.wgsl` found for them. JOINTS
// and HAIR come from `crowd.rs`.

@group(1) @binding(0) var<storage, read> people: array<Person>;
@group(1) @binding(1) var<storage, read> skin: array<vec4<f32>>;
// A layer for each body: a normal's x and y, the shade in the folds, and the
// square root of the tint.
@group(1) @binding(2) var sheets: texture_2d_array<f32>;
@group(1) @binding(3) var sheet_sampler: sampler;
@group(1) @binding(4) var<storage, read> lights: array<PersonLight>;
// What hair lies on, BULKS for each body: a round part's two ends on a body
// at rest, its radius and the joint it moves with (`Bulk` in `library.rs`).
struct Bulk {
    a: vec4<f32>,
    b: vec4<f32>,
};
@group(1) @binding(5) var<storage, read> bulks: array<Bulk>;

struct CrowdVertex {
    @location(0) position: vec3<f32>,
    // w: how open to the sky the point is.
    @location(1) normal: vec4<f32>,
    @location(2) joints: vec4<u32>,
    @location(3) weights: vec4<f32>,
    // Colour slot, roughness, glow, and the thing it is part of: 0 for the
    // person themselves.
    @location(4) material: vec4<u32>,
    @location(5) uv: vec2<f32>,
    @builtin(instance_index) person: u32,
};

struct CrowdOut {
    // The same in the two passes that draw them on top of each other.
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    // As in `VsOut`: taken inside the triangle.
    @location(1) @interpolate(perspective, centroid) normal: vec3<f32>,
    @location(2) @interpolate(perspective, centroid) on_surface: vec3<f32>,
    // Which of the person's colours.
    @location(3) @interpolate(flat) slot: u32,
    // x: openness, y: roughness, z: glow.
    @location(4) material: vec3<f32>,
    @location(5) @interpolate(perspective, centroid) uv: vec2<f32>,
    @location(6) @interpolate(flat) sheet: u32,
    // Made of cards with strands on them.
    @location(9) @interpolate(flat) strands: u32,
    @location(7) @interpolate(flat) person: u32,
    // Where it is on a body at rest, metres.
    @location(8) @interpolate(perspective, centroid) rest: vec3<f32>,
};

const SKIN_SLOT: u32 = 0u;
const HAIR_SLOT: u32 = 1u;
// What the rest of the room's light makes of hair, which has no one side to
// mirror it.
const HAIR_ROUGHNESS: f32 = 0.85;

// How deep a layer hair pressed to a body makes, metres: what was further in
// stays further in.
const PRESSED_M: f32 = 0.03;

/// Where `at`, a point of loose hair, ends up: outside everything it lies on.
fn laid_on(at: vec3<f32>, body: u32, base: u32) -> vec3<f32> {
    var p = at;
    for (var k = 0u; k < BULKS; k++) {
        let bulk = bulks[body * BULKS + k];
        let slot = base + u32(bulk.b.w) * 3u;
        let a4 = vec4<f32>(bulk.a.xyz, 1.0);
        let b4 = vec4<f32>(bulk.b.xyz, 1.0);
        let a = vec3<f32>(dot(skin[slot], a4), dot(skin[slot + 1u], a4), dot(skin[slot + 2u], a4));
        let along = vec3<f32>(dot(skin[slot], b4), dot(skin[slot + 1u], b4), dot(skin[slot + 2u], b4)) - a;
        let off = p - a - along * saturate(dot(p - a, along) / max(dot(along, along), 1e-9));
        let d = length(off);
        let outer = bulk.a.w + PRESSED_M;
        if d < outer {
            p += off / max(d, 1e-4) * (bulk.a.w + d * PRESSED_M / outer - d);
        }
    }
    return p;
}

struct Bent {
    world: vec3<f32>,
    normal: vec3<f32>,
    // Everything anyone could hold is in every hand; what this person does
    // not hold shrinks to nothing.
    held: bool,
};

fn bend(vertex: CrowdVertex, who: u32) -> Bent {
    let person = people[who];
    let base = who * (JOINTS + HAIR) * 3u;
    var rows = array<vec4<f32>, 3>();
    for (var i = 0u; i < 4u; i++) {
        let slot = base + vertex.joints[i] * 3u;
        let weight = vertex.weights[i];
        rows[0] += skin[slot] * weight;
        rows[1] += skin[slot + 1u] * weight;
        rows[2] += skin[slot + 2u] * weight;
    }
    let point = vec4<f32>(vertex.position, 1.0);
    var bent = vec3<f32>(dot(rows[0], point), dot(rows[1], point), dot(rows[2], point));
    // Only loose hair hangs on joints of its own.
    if any(vertex.joints >= vec4<u32>(JOINTS) & vertex.weights > vec4<f32>(0.0)) {
        bent = laid_on(bent, u32(person.more.z), base);
    }
    let leaning = vec3<f32>(
        dot(rows[0].xyz, vertex.normal.xyz),
        dot(rows[1].xyz, vertex.normal.xyz),
        dot(rows[2].xyz, vertex.normal.xyz),
    );
    let c = cos(person.place.w);
    let s = sin(person.place.w);
    let world = person.place.xyz + person.more.x * vec3<f32>(c * bent.x - s * bent.y, s * bent.x + c * bent.y, bent.z);
    let normal = vec3<f32>(c * leaning.x - s * leaning.y, s * leaning.x + c * leaning.y, leaning.z);
    return Bent(world, normal, vertex.material.w == 0u || vertex.material.w == u32(person.more.y));
}

/// Into a fixture's shadow map: the instances are places in a list of people.
@vertex
fn vs_crowd_shadow(vertex: CrowdVertex) -> @builtin(position) vec4<f32> {
    let bent = bend(vertex, caster_instances[vertex.person]);
    if !bent.held {
        return vec4<f32>(0.0);
    }
    return globals.light_view_proj[0] * vec4<f32>(bent.world, 1.0);
}

@vertex
fn vs_crowd(vertex: CrowdVertex) -> CrowdOut {
    let person = people[vertex.person];
    let bent = bend(vertex, vertex.person);
    if !bent.held {
        return CrowdOut();
    }
    var out: CrowdOut;
    out.clip = globals.view_proj * vec4<f32>(bent.world, 1.0);
    out.world = bent.world;
    out.on_surface = bent.world;
    out.normal = bent.normal;
    out.slot = vertex.material.x;
    out.material = vec3<f32>(vertex.normal.w, vec2<f32>(vertex.material.yz) / 255.0);
    out.uv = vertex.uv;
    out.strands = u32(vertex.material.x == HAIR_SLOT && person.more.w > 0.0);
    out.sheet = u32(select(person.more.z, person.more.w, out.strands == 1u));
    out.person = vertex.person;
    out.rest = vertex.position;
    return out;
}

fn crowd_surface(in: CrowdOut) -> VsOut {
    return VsOut(in.clip, in.world, in.normal, 0u, vec2<f32>(0.0), vec4<f32>(0.0), in.on_surface);
}

// `n` with the sheet's relief on it, in the frame the sheet lies in there.
fn relief(n: vec3<f32>, slope: vec2<f32>, world: vec3<f32>, uv: vec2<f32>) -> vec3<f32> {
    let across = cross(dpdy(world), n);
    let down = cross(n, dpdx(world));
    let u = across * dpdx(uv.x) + down * dpdy(uv.x);
    let v = across * dpdx(uv.y) + down * dpdy(uv.y);
    let longest = max(dot(u, u), dot(v, v));
    if longest == 0.0 {
        return n;
    }
    let bump = (slope * 2.0 - 1.0) * inverseSqrt(longest);
    return normalize(u * bump.x + v * bump.y + n * sqrt(max(1.0 - dot(slope * 2.0 - 1.0, slope * 2.0 - 1.0), 0.01)));
}

/// The light landing on a face turned to `n`, W/m2, out of the light passing
/// a point in one colour: `all` of it, and its first `moment`. All from one
/// side it lights that side, and from every side it lights evenly (Geomerics'
/// reconstruction).
fn landing_on(n: vec3<f32>, all: f32, moment: vec3<f32>) -> f32 {
    let long = length(moment);
    let ratio = min(long / max(all, 1e-9), 1.0);
    let q = 0.5 + 0.5 * dot(n, moment) / max(long, 1e-9);
    let p = 1.0 + 2.0 * ratio;
    let even = (1.0 - ratio) / (1.0 + ratio);
    return 0.25 * all * (even + (1.0 - even) * (p + 1.0) * pow(max(q, 0.0), p));
}

// How far light spreads in skin before it leaves again, as how far round a
// curve of a body it is still seen: red furthest.
const SKIN_WRAP: vec3<f32> = vec3<f32>(0.34, 0.12, 0.06);
const SKIN_F0: f32 = 0.028;

/// The diffuse light of skin lit at `dot_nl`: it bleeds red past the edge of
/// the light. The same light in all as from a matte surface.
fn skin_wrap(dot_nl: f32) -> vec3<f32> {
    let t = max((vec3<f32>(dot_nl) + SKIN_WRAP) / (1.0 + SKIN_WRAP), vec3<f32>(0.0));
    return t * t * (1.5 / (1.0 + 0.5 * (1.0 - SKIN_WRAP)));
}

/// Skin shines twice: a broad sheen from its rough outside, and a tighter one
/// from the oil and sweat on it.
fn skin_shine(v: vec3<f32>, l: vec3<f32>, surface: Surface) -> vec3<f32> {
    var oil = surface;
    oil.roughness = max(surface.roughness * 0.65, 0.0525);
    let f0 = vec3<f32>(SKIN_F0);
    return 0.85 * brdf_ggx(v, l, f0, surface, surface.n) + 0.15 * brdf_ggx(v, l, f0, oil, oil.n);
}

// Hair is a fibre, not a surface: what shines is the outside of thousands of
// thin cylinders, which throw a light into a cone round themselves. The three
// ways through one (Marschner et al. 2003, as d'Eon's and Karis's lobes): off
// its outside (R), white; in, off the far side and out (TRT), in the hair's
// own colour; and straight through (TT), which lights its edge from behind.
// The scales of the cuticle tilt each off the mirror's angle.
const HAIR_F0: f32 = 0.046;
const HAIR_TILT: vec3<f32> = vec3<f32>(-0.07, 0.035, 0.14);
// How far along the fibre each lobe spreads, as the spread of a sine. Measured
// on living hair, the first is five to ten degrees, the light that went
// through half that, and the light that came back out twice it; the wide end,
// for hair that has been danced in.
const HAIR_SPREAD: vec3<f32> = vec3<f32>(0.17, 0.085, 0.34);

/// The way the hair lies at a place turned to `n`: down, and off the crown.
fn hair_fibre(n: vec3<f32>) -> vec3<f32> {
    let down = vec3<f32>(n.x * n.z, n.y * n.z, n.z * n.z - 1.0);
    return down / max(length(down), 1e-3);
}

fn hair_lobe(spread: f32, off: f32) -> f32 {
    return exp(-0.5 * off * off / (spread * spread)) / (sqrt(6.2831853) * spread);
}

fn hair_fresnel(cosine: f32) -> f32 {
    return HAIR_F0 + (1.0 - HAIR_F0) * pow(1.0 - cosine, 5.0);
}

/// What hair of `surface`'s colour sends toward `v` of the light that crosses
/// it from `l`, spread `wider` than a point's. In place of a cosine, how much
/// of the light reaches a fibre among the others is in it.
fn hair_shine(v: vec3<f32>, l: vec3<f32>, surface: Surface, wider: f32) -> vec3<f32> {
    let fibre = hair_fibre(surface.n);
    let along_v = dot(fibre, v);
    let along_l = dot(fibre, l);
    let turn = 0.5 * (asin(clamp(along_v, -1.0, 1.0)) - asin(clamp(along_l, -1.0, 1.0)));
    let cos_turn = max(cos(turn), 0.1);
    let v_round = v - along_v * fibre;
    let l_round = l - along_l * fibre;
    let cos_round = dot(v_round, l_round)
        / sqrt(max(dot(v_round, v_round) * dot(l_round, l_round), 1e-6));
    let half_round = sqrt(saturate(0.5 + 0.5 * cos_round));
    let off = vec3<f32>(along_v + along_l) - HAIR_TILT;
    let spread = HAIR_SPREAD + wider;
    let lobes = vec3<f32>(
        hair_lobe(spread.x, off.x),
        hair_lobe(spread.y, off.y),
        hair_lobe(spread.z, off.z),
    );
    let outside = hair_fresnel(sqrt(saturate(0.5 + 0.5 * dot(v, l))));
    let back = hair_fresnel(0.5 * cos_turn);
    let own = max(surface.base_color, vec3<f32>(1e-3));
    let lit = max(dot(surface.n, l), 0.0);
    // Only the thin edge of a head of hair lets light through.
    let edge = pow(saturate(1.0 - abs(dot(surface.n, v))), 3.0);
    let through = exp(-3.65 * cos_round - 3.98) * pow(own, vec3<f32>(0.5 / cos_turn));
    let twice = exp(17.0 * cos_round - 16.78) * pow(own, vec3<f32>(0.8 / cos_turn));
    return lit * (0.25 * half_round * outside * lobes.x + back * (1.0 - back) * (1.0 - back) * lobes.z * twice)
        + edge * (1.0 - HAIR_F0) * (1.0 - HAIR_F0) * lobes.y * through;
}

/// The skin's own unevenness at `rest`, drawn from the haze's noise field:
/// blotches a few centimetres across, and its grain where a pixel is fine
/// enough to see it.
struct SkinDetail {
    blotch: f32,
    oil: f32,
    grain: vec3<f32>,
};

fn skin_noise(q: vec3<f32>) -> vec2<f32> {
    return textureSampleLevel(haze_noise_field, haze_noise_sampler, q * FIELD_INV_CELLS, 0.0).xy;
}

fn skin_detail(rest: vec3<f32>, footprint: f32) -> SkinDetail {
    let wide = skin_noise(rest * 28.0);
    let fine = skin_noise(rest * 95.0);
    var out: SkinDetail;
    out.blotch = clamp(2.6 * wide.x + 1.2 * fine.x, -1.0, 1.0);
    out.oil = clamp(3.0 * wide.y, -1.0, 1.0);
    let seen = 1.0 - smoothstep(0.0006, 0.002, footprint);
    if seen > 0.0 {
        let a = skin_noise(rest * 700.0);
        let b = skin_noise(rest * 700.0 + 17.0);
        out.grain = vec3<f32>(a.x, a.y, b.x) * seen;
    }
    return out;
}

fn light_around(who: u32, z: f32) -> LightAround {
    let low = lights[who].around[0];
    let middle = lights[who].around[1];
    let high = lights[who].around[2];
    let upper = z > middle.all.w;
    let t = saturate(select(
        (z - low.all.w) / max(middle.all.w - low.all.w, 0.1),
        (z - middle.all.w) / max(high.all.w - middle.all.w, 0.1),
        upper,
    ));
    var a = low;
    var b = middle;
    if upper {
        a = middle;
        b = high;
    }
    return LightAround(mix(a.all, b.all, t), mix(a.x, b.x, t), mix(a.y, b.y, t), mix(a.z, b.z, t));
}

/// What the fixtures' light makes of a person's surface.
fn crowd_fixtures(who: u32, world: vec3<f32>, surface: Surface, slot: u32) -> vec3<f32> {
    let skin = slot == SKIN_SLOT;
    let hair = slot == HAIR_SLOT;
    let v = normalize(globals.camera_pos.xyz - world);
    let n = surface.n;
    let f0 = vec3<f32>(0.04);
    let matte = surface.base_color * RECIPROCAL_PI;
    var out = vec3<f32>(0.0);
    for (var k = 0u; k < OWN_CONES; k++) {
        let share = lights[who].own[k].share;
        if share <= 0.0 {
            continue;
        }
        let core = lights[who].own[k].core;
        let rest = lights[who].own[k].rest;
        let q = world - core.position;
        let distance = max(length(q), 1e-4);
        let l = -q / distance;
        let dot_nl = dot(n, l);
        if dot_nl <= select(select(0.0, -SKIN_WRAP.r, skin), -1.0, hair) || distance >= core.range {
            continue;
        }
        let profile = cone_profile(core, rest, q, distance);
        if profile <= 0.0 {
            continue;
        }
        let passing = rest.color * (rest.intensity * surface_clusters.shadow.z * profile * share
            * crowd_shadow(core, rest, world + l * PERSON_NEARER_M));
        if skin {
            out += passing * (skin_wrap(dot_nl) * matte + max(dot_nl, 0.0) * skin_shine(v, l, surface));
        } else if hair {
            out += passing * (max(dot_nl, 0.0) * matte + hair_shine(v, l, surface, 0.0));
        } else {
            out += passing * dot_nl * (matte + brdf_ggx(v, l, f0, surface, surface.n));
        }
    }
    let around = light_around(who, world.z);
    let landing = vec3<f32>(
        landing_on(n, around.all.r, vec3<f32>(around.x.r, around.y.r, around.z.r)),
        landing_on(n, around.all.g, vec3<f32>(around.x.g, around.y.g, around.z.g)),
        landing_on(n, around.all.b, vec3<f32>(around.x.b, around.y.b, around.z.b)),
    ) * surface.ao;
    out += landing * matte;
    // It shines as if it all came from its middle, spread as wide as it is.
    let white = vec3<f32>(1.0 / 3.0);
    let moment = vec3<f32>(dot(around.x.rgb, white), dot(around.y.rgb, white), dot(around.z.rgb, white));
    let long = length(moment);
    let dot_nl = dot(n, moment);
    // Light that comes evenly from every side, or none at all, has no middle:
    // so little is left of it that its length squared is zero, and it is not.
    if hair && long > 1e-9 {
        let ratio = min(long / max(dot(around.all.rgb, white), 1e-9), 1.0);
        out += around.all.rgb * (ratio * surface.ao) * hair_shine(v, moment / long, surface, 1.0 - ratio);
    } else if dot_nl > 0.0 && long > 1e-9 {
        var wide = surface;
        let ratio = min(long / max(dot(around.all.rgb, white), 1e-9), 1.0);
        wide.roughness = mix(1.0, surface.roughness, ratio);
        let l = moment / long;
        var shine: vec3<f32>;
        if skin {
            shine = skin_shine(v, l, wide);
        } else {
            shine = brdf_ggx(v, l, f0, wide, wide.n);
        }
        out += around.all.rgb * (ratio * surface.ao * dot_nl / long) * shine;
    }
    return out;
}

@fragment
fn fs_crowd(in: CrowdOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let sheet = textureSample(sheets, sheet_sampler, in.uv, in.sheet);
    var n = relief(normalize(in.normal), sheet.xy, in.world, in.uv);
    let across = fwidth(in.rest);
    let skin = in.slot == SKIN_SLOT;
    let paint = people[in.person].colors[in.slot];
    var color = paint.rgb;
    if paint.w > 0.0 {
        let ink = people[in.person].inks[in.slot];
        color = cloth_color(color, ink.rgb, u32(paint.w), ink.w, in.rest, 0.7 * max(across.x, max(across.y, across.z)));
    }
    // Hair is lit as the shape it makes, whichever side of a card is seen.
    if !front && in.strands == 0u {
        n = -n;
    }
    let open = saturate(in.material.x) * select(sheet.z, 1.0, in.strands == 1u);
    var surface: Surface;
    // Folds and gaps between limbs, which no shadow map of a cone draws.
    surface.base_color = color * sheet.w * sheet.w * mix(0.45, 1.0, open);
    var roughness = in.material.y;
    if skin {
        let detail = skin_detail(in.rest, max(across.x, max(across.y, across.z)));
        n = normalize(n + 0.35 * detail.grain);
        // Blood shows in blotches, and light that gets into a crease comes
        // out redder.
        surface.base_color = color * pow(vec3<f32>(mix(0.45, 1.0, open)), vec3<f32>(0.6, 1.0, 1.1))
            * mix(vec3<f32>(0.96, 1.05, 1.06), vec3<f32>(1.05, 0.90, 0.87), 0.5 + 0.5 * detail.blotch);
        roughness = 0.5 - 0.09 * detail.oil;
    }
    if in.slot == HAIR_SLOT {
        roughness = HAIR_ROUGHNESS;
    }
    surface.metallic = 0.0;
    surface.roughness = specular_aa(n, max(roughness, 0.0525), 1.0);
    surface.ao = open;
    surface.n = n;
    surface.unevenness = 0.0;
    surface.emissive = color * in.material.z * 10.0;
    if surface_clusters.flags.x > 0.5 {
        surface.emissive += crowd_fixtures(in.person, in.world, surface, in.slot);
    }
    surface.person = true;
    return shade(crowd_surface(in), surface, false, dpdx(in.world), dpdy(in.world), 1.0);
}

/// How much of a pixel somebody covers: between strands, none of it.
fn covers(in: CrowdOut) -> f32 {
    let hair = textureSample(sheets, sheet_sampler, in.uv, in.sheet).z;
    let across = fwidth(in.uv) * vec2<f32>(textureDimensions(sheets));
    let sharp = saturate((hair - 0.45) / max(fwidth(hair), 0.05) + 0.5);
    // Strands too far off to tell apart make one mass.
    let far = saturate(log2(max(across.x, across.y)) * 0.5 - 0.5);
    return select(1.0, mix(sharp, 1.0, far * step(0.2, hair)), in.strands == 1u);
}

/// Depth alone: whoever is behind somebody is not lit at all.
@fragment
fn fs_crowd_nearest(in: CrowdOut) -> @location(0) vec4<f32> {
    let covered = covers(in);
    // With several samples the alpha says which of them.
    if covered < 0.1 {
        discard;
    }
    return vec4<f32>(0.0, 0.0, 0.0, covered);
}

@fragment
fn fs_crowd_depth(in: CrowdOut) {
    if covers(in) < 0.5 {
        discard;
    }
}
