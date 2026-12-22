// The fixture light on every one of the crowd, once a person instead of once
// a pixel. A rig has hundreds of cones and a person fills hundreds of pixels:
// walked at each pixel, the cones cost more than everything else about a
// crowd.
//
// The few cones that matter most to somebody stay theirs: `crowd.wgsl` lights
// each pixel by them exactly, with their edges and shadows. All the others
// become one light around them, taken at three heights, that knows how much
// comes from which side in each colour.
//
// The light that people send back out goes to the floor round their feet
// (`bounce_relight.wgsl`), which sends it on with its own.

struct CrowdLightParams {
    people: u32,
    // Every cone of the rig, in source order.
    cones: u32,
    pad0: u32,
    pad1: u32,
    ground: CrowdGround,
};

@group(1) @binding(0) var<uniform> params: CrowdLightParams;
@group(1) @binding(1) var<storage, read> people: array<Person>;
@group(1) @binding(2) var<storage, read> skin: array<vec4<f32>>;
@group(1) @binding(3) var<storage, read_write> lights: array<PersonLight>;
@group(1) @binding(4) var<storage, read_write> sent: array<atomic<u32>>;

// A body blocks its own light on its far side only, which its normals say
// already: look past it.
const PAST_BODY_M: f32 = 0.35;
// A cone this much brighter than the brightest one nobody keeps is lit
// exactly in full. Less, and part of it goes to the light around, so that
// one cone overtaking another is not a jump.
const CLEARLY: f32 = 1.5;
// Skin of an adult, square metres.
const BODY_M2: f32 = 1.7;

struct Arriving {
    light: vec3<f32>,
    from_where: vec3<f32>,
};

fn arriving(i: u32, at: vec3<f32>) -> Arriving {
    var out: Arriving;
    let core = fixture_cores[i];
    let rest = fixture_rests[i];
    let q = at - core.position;
    let distance = length(q);
    if distance <= 1e-4 || distance >= core.range {
        return out;
    }
    out.from_where = -q / distance;
    let gain = rest.intensity * surface_clusters.shadow.z;
    if rest.panel > 0.5 {
        let lit = panel_light(rest.panel, rest.direction, rest.cos_beam, rest.cos_field, q, out.from_where);
        out.light = lit.light.rgb * gain * distance_attenuation(distance, core.range) * max(distance * distance, 0.01);
        out.from_where = normalize(0.5 * (lit.first + lit.second) - q);
    } else {
        out.light = rest.color * gain * cone_profile(core, rest, q, distance);
    }
    if any(out.light > vec3<f32>(0.0)) {
        out.light *= crowd_shadow(core, rest, at + out.from_where * PAST_BODY_M);
    }
    return out;
}

fn add(around: ptr<function, array<LightAround, 3>>, height: u32, one: Arriving, share: f32) {
    let light = vec4<f32>(one.light * share, 0.0);
    (*around)[height].all += light;
    (*around)[height].x += light * one.from_where.x;
    (*around)[height].y += light * one.from_where.y;
    (*around)[height].z += light * one.from_where.z;
}

@compute @workgroup_size(32)
fn light_people(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= params.people {
        return;
    }
    let person = people[id.x];
    let base = id.x * (JOINTS + HAIR) * 3u;
    let c = cos(person.place.w);
    let s = sin(person.place.w);
    var points = array<vec3<f32>, 3>();
    for (var h = 0u; h < HEIGHTS; h++) {
        let joint = LIT_JOINTS[h];
        let pivot = vec4<f32>(LIT_PIVOTS[h], 1.0);
        let slot = base + joint * 3u;
        let p = vec3<f32>(dot(skin[slot], pivot), dot(skin[slot + 1u], pivot), dot(skin[slot + 2u], pivot));
        points[h] = person.place.xyz + person.more.x * vec3<f32>(c * p.x - s * p.y, s * p.x + c * p.y, p.z);
    }
    let middle = points[1];
    let reach = 1.2 * person.more.x;

    var around = array<LightAround, 3>();
    var own = array<u32, 4>();
    var strength = array<f32, 5>();
    if surface_clusters.flags.x > 0.5 {
        for (var i = 0u; i < params.cones; i++) {
            let core = fixture_cores[i];
            let rest = fixture_rests[i];
            if rest.intensity <= 0.0 || !cone_reaches(
                core.position - rest.direction * rest.lens_distance,
                rest.direction, rest.cos_field, core.range + rest.lens_distance, middle, reach) {
                continue;
            }
            var most = 0.0;
            for (var h = 0u; h < HEIGHTS; h++) {
                let one = arriving(i, points[h]);
                add(&around, h, one, 1.0);
                most = max(most, dot(one.light, vec3<f32>(0.3, 0.5, 0.2)));
            }
            // A face of cells is no single direction: it stays in the rest.
            if rest.panel > 0.5 || most <= strength[OWN_CONES - 1u] {
                strength[OWN_CONES] = max(strength[OWN_CONES], most);
                continue;
            }
            var k = OWN_CONES - 1u;
            strength[OWN_CONES] = strength[k];
            while k > 0u && strength[k - 1u] < most {
                strength[k] = strength[k - 1u];
                own[k] = own[k - 1u];
                k -= 1u;
            }
            strength[k] = most;
            own[k] = i;
        }
    }

    // What they send back out, to the ground they stand on.
    let landing = (around[0].all.rgb + around[1].all.rgb + around[2].all.rgb) / (3.0 * 4.0);
    let matte = 0.3 * person.colors[0].rgb + 0.35 * (person.colors[2].rgb + person.colors[3].rgb);
    let cell = vec2<i32>((person.place.xy - params.ground.corner) * params.ground.per_metre);
    let side = i32(CROWD_CELLS);
    if all(cell >= vec2<i32>(0)) && all(cell < vec2<i32>(side)) {
        let word = u32(cell.y * side + cell.x) * 3u;
        let much = BODY_M2 * person.more.x * person.more.x * params.ground.per_metre * params.ground.per_metre;
        let out = vec3<u32>(min(matte * landing * much * CROWD_SENT_STEPS, vec3<f32>(1e7)));
        atomicAdd(&sent[word], out.x);
        atomicAdd(&sent[word + 1u], out.y);
        atomicAdd(&sent[word + 2u], out.z);
    }

    for (var k = 0u; k < OWN_CONES; k++) {
        var share = 0.0;
        if strength[k] > 0.0 {
            share = smoothstep(1.0, CLEARLY, strength[k] / max(strength[OWN_CONES], 1e-9));
            for (var h = 0u; h < HEIGHTS; h++) {
                add(&around, h, arriving(own[k], points[h]), -share);
            }
        }
        lights[id.x].own[k].core = fixture_cores[own[k]];
        lights[id.x].own[k].rest = fixture_rests[own[k]];
        lights[id.x].own[k].share = share;
    }
    for (var h = 0u; h < HEIGHTS; h++) {
        around[h].all.w = points[h].z;
        lights[id.x].around[h] = around[h];
    }
}
