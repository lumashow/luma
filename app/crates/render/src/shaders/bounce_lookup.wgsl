// The bounced light at a point on a big surface: the discs round it that
// lie on it, blended (`bounce.rs`). Shared by the low pictures
// (`bounce_low.wgsl`) and the scene pass (`bounce_sample.wgsl`), each of
// which binds `bounce_field`, `bounce_discs`, `bounce_cells`,
// `bounce_landed` and `bounce_air` in its own group first.
//
// `bounce_cells` is the grid that finds discs: each cell's start in the
// list, one more than the cells, then the list. `bounce_landed` holds two
// values a disc: the bounced light landing on it, W/m2, and the bounced
// light it mirrors toward the eye.

struct BounceFound {
    // a: how much of the sky's light is in it already (`bounce_spread.wgsl`).
    matte: vec4<f32>,
    mirror: vec3<f32>,
    // How sure the discs are of the surface, 0 to 1: nothing where none
    // speaks for it (a thin thing, an edge). The rest of its light is the
    // air's, so a surface the discs cover in part shows no line where they
    // end.
    weight: f32,
};

// A disc speaks for its own surface: points that face as it does, as the
// bake joins discs into one surface (`neighbours` in `bounce/bake.rs`). A
// small face with no discs of its own, a wedge on the deck or a mixer on a
// table, takes the air's light. Lit by the deck's discs, which face the
// sky, it drew as a black square as far as they reach.
const BOUNCE_SAME_FACING: f32 = 0.9;

/// The discs' say, over a whole disc's at its middle, that makes them sure.
const BOUNCE_SURE: f32 = 0.5;

/// The bounced light on a face turned along the unit direction `d`, at the
/// air-grid position `g`, W/m2; a: how much of the sky's is in it.
fn bounce_air_light(g: vec3<f32>, d: vec3<f32>) -> vec4<f32> {
    let dims = vec3<i32>(bounce_field.air_dims.xyz);
    let c = clamp(g, vec3<f32>(0.0), vec3<f32>(dims - 1));
    let low = min(vec3<i32>(floor(c)), max(dims - 2, vec3<i32>(0)));
    let f = c - vec3<f32>(low);
    let w = d * d;
    let faces = vec3<i32>(select(1, 0, d.x >= 0.0), select(3, 2, d.y >= 0.0), select(5, 4, d.z >= 0.0));
    var out = vec4<f32>(0.0);
    for (var corner = 0; corner < 8; corner++) {
        let o = vec3<i32>(corner & 1, (corner >> 1) & 1, (corner >> 2) & 1);
        let at = min(low + o, dims - 1);
        let share = mix(1.0 - f, f, vec3<f32>(o));
        let weight = share.x * share.y * share.z;
        if weight <= 0.0 { continue; }
        out += weight * (w.x * textureLoad(bounce_air, vec3<i32>(at.xy, at.z + faces.x * dims.z), 0)
            + w.y * textureLoad(bounce_air, vec3<i32>(at.xy, at.z + faces.y * dims.z), 0)
            + w.z * textureLoad(bounce_air, vec3<i32>(at.xy, at.z + faces.z * dims.z), 0));
    }
    return out * bounce_air_fade(g);
}

/// Whether `p` is on the disc's side of everything that stands by it.
fn bounce_same_side(disc: BounceDisc, p: vec3<f32>) -> bool {
    return dot(disc.clip0.xyz, p) - disc.clip0.w >= -0.01
        && dot(disc.clip1.xyz, p) - disc.clip1.w >= -0.01;
}

fn bounce_at(p: vec3<f32>, n: vec3<f32>) -> BounceFound {
    var found: BounceFound;
    found.matte = vec4<f32>(0.0);
    found.mirror = vec3<f32>(0.0);
    found.weight = 0.0;
    let dims = vec3<i32>(bounce_field.dims.xyz);
    let cell = vec3<i32>(floor((p - bounce_field.origin.xyz) / bounce_field.origin.w));
    if bounce_field.dims.w < 0.5 || any(cell < vec3<i32>(0)) || any(cell >= dims) {
        return found;
    }
    let index = u32(cell.x + dims.x * (cell.y + dims.y * cell.z));
    let list = u32(dims.x * dims.y * dims.z) + 1u;
    let lifted = p + n * 0.05;
    var total = 0.0;
    for (var k = bounce_cells[index]; k < bounce_cells[index + 1u]; k++) {
        let j = bounce_cells[list + k];
        let disc = bounce_discs[j];
        let d = p - disc.pos;
        let t = 1.0 - dot(d, d) / (disc.reach * disc.reach);
        let facing = dot(n, disc.normal);
        if t <= 0.0 || facing < BOUNCE_SAME_FACING || !bounce_same_side(disc, lifted) { continue; }
        let plane = saturate(1.0 - abs(dot(d, disc.normal)) / max(0.35 * disc.reach, 0.05));
        let say = t * t * facing * facing * facing * facing * plane;
        // Small discs speak louder where they are.
        let w = say / (disc.reach * disc.reach);
        found.matte += w * bounce_landed[j * 2u];
        found.mirror += w * bounce_landed[j * 2u + 1u].rgb;
        total += w;
        found.weight += say;
    }
    if found.weight > 1e-3 {
        found.matte /= total;
        found.mirror /= total;
        found.weight = smoothstep(0.0, BOUNCE_SURE, found.weight);
    } else {
        found.weight = 0.0;
    }
    return found;
}

/// The air points end where the stage does, and its light dies away past
/// them: an e-fold every four metres.
fn bounce_air_fade(g: vec3<f32>) -> f32 {
    let past = max(max(-g, g - (bounce_field.air_dims.xyz - 1.0)), vec3<f32>(0.0));
    return exp(-0.25 * max(length(past) - 1.0, 0.0) * bounce_field.air_origin.w);
}

fn bounce_air_place(p: vec3<f32>) -> vec3<f32> {
    return (p - bounce_field.air_origin.xyz) / bounce_field.air_origin.w;
}
