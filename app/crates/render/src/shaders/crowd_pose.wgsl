// Bends every person in view: blends their clips joint by joint, walks the
// skeleton from the hips out, and leaves the matrices the crowd's vertex
// shader skins with. JOINTS, HAIR, PROPS, HEAD_CHAIN and BACK come from `crowd.rs`.

struct Joint {
    // xyz: where it turns on a body at rest. w: 1 above the hips, where a
    // person's size applies; the feet keep to where they were captured.
    pivot: vec4<f32>,
    parent: i32,
    // The same joint on the other side.
    mirror: u32,
    // 1 left arm, 2 right arm.
    limbs: u32,
    pad: u32,
    // How a finger turns round each thing it could hold; zero for any other
    // joint.
    grips: array<vec4<f32>, PROPS>,
};

struct Params {
    people: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> people: array<Person>;
@group(0) @binding(2) var<storage, read> joints: array<Joint>;
@group(0) @binding(3) var<storage, read> rotations: array<vec2<u32>>;
@group(0) @binding(4) var<storage, read> hips: array<vec4<f32>>;
// Three rows a joint, JOINTS + HAIR joints a person.
@group(0) @binding(5) var<storage, read_write> skin: array<vec4<f32>>;

fn times(a: vec4<f32>, b: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(a.w * b.xyz + b.w * a.xyz + cross(a.xyz, b.xyz), a.w * b.w - dot(a.xyz, b.xyz));
}

fn turned(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    let t = 2.0 * cross(q.xyz, v);
    return v + q.w * t + cross(q.xyz, t);
}

fn between(a: vec4<f32>, b: vec4<f32>, k: f32) -> vec4<f32> {
    return normalize(mix(a, select(b, -b, dot(a, b) < 0.0), k));
}

fn stored(frame: u32, joint: u32) -> vec4<f32> {
    let packed = rotations[frame * JOINTS + joint];
    return vec4<f32>(unpack2x16snorm(packed.x), unpack2x16snorm(packed.y));
}

// Frames either side of now, and how far between them.
struct Moment {
    a: u32,
    b: u32,
    k: f32,
};

fn moment(motion: vec4<u32>, lag: f32) -> Moment {
    let count = f32(motion.y);
    let frame = bitcast<f32>(motion.w) - lag;
    let t = frame - floor(frame / count) * count;
    let i = min(u32(t), motion.y - 1u);
    return Moment(motion.x + i, motion.x + (i + 1u) % motion.y, t - f32(i));
}

fn sampled(motion: vec4<u32>, at: Moment, joint: u32, size: f32) -> vec4<f32> {
    let mirrored = (motion.z & 1u) != 0u;
    let j = select(joint, joints[joint].mirror, mirrored);
    var q = between(stored(at.a, j), stored(at.b, j), at.k);
    if joints[joint].pivot.w > 0.5 {
        // Bigger or smaller about the clip's mean pose, which follows it.
        q = between(stored(motion.x + motion.y, j), q, size);
    }
    return select(q, vec4<f32>(q.x, -q.y, -q.z, q.w), mirrored);
}

fn hip_position(motion: vec4<u32>, at: Moment) -> vec3<f32> {
    let p = mix(hips[at.a].xyz, hips[at.b].xyz, at.k);
    return select(p, vec3<f32>(-p.x, p.yz), (motion.z & 1u) != 0u);
}

// A joint's turn and place as the three rows that take a point at rest there.
fn rows(q: vec4<f32>, position: vec3<f32>, pivot: vec3<f32>) -> array<vec4<f32>, 3> {
    let x = turned(q, vec3<f32>(1.0, 0.0, 0.0));
    let y = turned(q, vec3<f32>(0.0, 1.0, 0.0));
    let z = turned(q, vec3<f32>(0.0, 0.0, 1.0));
    let t = position - (x * pivot.x + y * pivot.y + z * pivot.z);
    return array<vec4<f32>, 3>(
        vec4<f32>(x.x, y.x, z.x, t.x),
        vec4<f32>(x.y, y.y, z.y, t.y),
        vec4<f32>(x.z, y.z, z.z, t.z),
    );
}

@compute @workgroup_size(32)
fn pose(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= params.people {
        return;
    }
    let person = people[id.x];
    let base = id.x * (JOINTS + HAIR) * 3u;
    let changing = person.mix.x > 0.0;
    let size = person.mix.z;
    let now = moment(person.dance, 0.0);
    let then = moment(person.next, 0.0);
    let limb = moment(person.limbs, 0.0);
    let taken = person.limbs.z >> 1u;
    let held = u32(person.more.y);

    var turns: array<vec4<f32>, JOINTS>;
    var places: array<vec3<f32>, JOINTS>;
    for (var j = 0u; j < JOINTS; j++) {
        let joint = joints[j];
        var q = sampled(person.dance, now, j, size);
        if changing {
            q = between(q, sampled(person.next, then, j, size), person.mix.x);
        }
        if (joint.limbs & taken) != 0u {
            q = between(q, sampled(person.limbs, limb, j, 1.0), person.mix.y);
        }
        if held > 0u && any(joint.grips[held - 1u] != vec4<f32>(0.0)) {
            q = joint.grips[held - 1u];
        }
        if joint.parent < 0 {
            var hip = hip_position(person.dance, now);
            if changing {
                hip = mix(hip, hip_position(person.next, then), person.mix.x);
            }
            turns[j] = q;
            places[j] = hip;
        } else {
            let p = u32(joint.parent);
            turns[j] = times(turns[p], q);
            places[j] = places[p] + turned(turns[p], joint.pivot.xyz - joints[p].pivot.xyz);
        }
        let row = rows(turns[j], places[j], joint.pivot.xyz);
        let slot = base + j * 3u;
        skin[slot] = row[0];
        skin[slot + 1u] = row[1];
        skin[slot + 2u] = row[2];
    }

    // Loose hair hangs from where the head was a moment ago, longer ago the
    // further down it is, turns part of the way back to hanging straight, and
    // comes to rest on the back.
    let head = HEAD_CHAIN[HEAD_LENGTH - 1u];
    for (var h = 1u; h <= HAIR; h++) {
        let lag = person.mix.w * f32(h);
        let past = moment(person.dance, lag);
        let past_next = moment(person.next, lag);
        var q = vec4<f32>(0.0, 0.0, 0.0, 1.0);
        var place = vec3<f32>(0.0);
        var back = array<vec4<f32>, 3>();
        for (var c = 0u; c < HEAD_LENGTH; c++) {
            let j = HEAD_CHAIN[c];
            var turn = sampled(person.dance, past, j, size);
            if changing {
                turn = between(turn, sampled(person.next, past_next, j, size), person.mix.x);
            }
            if c == 0u {
                place = hip_position(person.dance, past);
                if changing {
                    place = mix(place, hip_position(person.next, past_next), person.mix.x);
                }
                q = turn;
            } else {
                place += turned(q, joints[j].pivot.xyz - joints[HEAD_CHAIN[c - 1u]].pivot.xyz);
                q = times(q, turn);
            }
            if j == BACK {
                back = rows(q, place, joints[j].pivot.xyz);
            }
        }
        // Its turn about the vertical alone.
        let upright = normalize(vec4<f32>(0.0, 0.0, q.z, q.w) + vec4<f32>(0.0, 0.0, 0.0, 1e-4));
        q = between(q, upright, 0.2 * f32(h));
        let trail = place - places[head];
        let reach = 0.05 * f32(h);
        place = places[head] + trail * min(1.0, reach / max(length(trail), 1e-4));
        let hung = rows(q, place, joints[head].pivot.xyz);
        let resting = 1.0 - pow(0.5, f32(h));
        let slot = base + (JOINTS + h - 1u) * 3u;
        for (var r = 0u; r < 3u; r++) {
            skin[slot + r] = mix(hung[r], back[r], resting);
        }
    }
}
