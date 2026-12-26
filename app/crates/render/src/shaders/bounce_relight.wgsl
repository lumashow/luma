// Bounced light, first step of a frame: the light landing on every disc
// (`bounce/bake.rs`) from this frame's sun, sky and fixtures, and what the
// disc sends back out of it.
//
// Appended to the scene module, so a disc is lit by the same functions as
// the surface it stands for: the sun past the stage and the cloud layer's
// shadow, the sky probe, and each fixture cone with its gobo
// and its shadow map, and the laser projectors through their maps,
// averaged over the disc so a dot that lands on it lights it by its share.
// A fixture that turns red sends red off the floor in the frame it turns.
// Beams and haze are left out: discs are surfaces.
//
// A disc sends out its own glow and its matte colour times the direct light
// found here: the
// light bounces once, and nothing of one frame's light is left in the next.
//
// Each workgroup is 64 discs that lie together. It first lists, in
// workgroup memory, the fixtures whose cone can reach the ball round them,
// so a disc walks tens of cones, not the rig.

const BOUNCE_LIGHTS: u32 = 127u;

// The ball round each workgroup's discs: xyz its centre, w its radius.
@group(1) @binding(17) var<storage, read> bounce_balls: array<vec4<f32>>;
@group(1) @binding(19) var<storage, read_write> bounce_radiosity: array<vec4<f32>>;
// x: fixture cones in `fixture_cores`. y: discs. The relight's group 3 binds
// every cone of the rig in source order, not the camera's light index's
// in-view subset, so a pool behind the camera still bounces.
@group(1) @binding(20) var<uniform> bounce_total: vec4<u32>;
// The light the crowd sends back out, in cells over the ground it stands on
// (`crowd_light.wgsl`).
@group(1) @binding(21) var<storage, read> bounce_crowd: array<u32>;
@group(1) @binding(22) var<uniform> bounce_crowd_ground: CrowdGround;

// The sky's light landing on each disc, W/m2, which the spread adds to the
// bounce indoors.
// The share of the sun that reaches each disc past the stage, traced when
// the sun or the stage moves (`sun_on_discs` in `bounce/bake.rs`). The
// scene's cascades cover only what the camera sees.
@group(1) @binding(24) var<storage, read> bounce_sun: array<vec4<f32>>;
@group(1) @binding(23) var<storage, read_write> bounce_daylight: array<vec4<f32>>;

var<workgroup> bounce_light_count: atomic<u32>;
var<workgroup> bounce_light_list: array<u32, BOUNCE_LIGHTS>;

/// List, in workgroup memory, the cones that can reach `ball`. Every
/// invocation of the workgroup calls it: it holds two barriers.
fn bounce_cull(ball: vec4<f32>, lane: u32) -> u32 {
    if lane == 0u {
        atomicStore(&bounce_light_count, 0u);
    }
    workgroupBarrier();
    if surface_clusters.flags.x > 0.5 {
        let count = bounce_total.x;
        for (var i = lane; i < count; i += 64u) {
            let core = fixture_cores[i];
            let rest = fixture_rests[i];
            if rest.intensity <= 0.0 || core.range <= 0.0 {
                continue;
            }
            let apex = core.position - rest.direction * rest.lens_distance;
            if !cone_reaches(apex, rest.direction, rest.cos_field, core.range + rest.lens_distance, ball.xyz, ball.w) {
                continue;
            }
            let slot = atomicAdd(&bounce_light_count, 1u);
            if slot < BOUNCE_LIGHTS {
                bounce_light_list[slot] = i;
            }
        }
    }
    workgroupBarrier();
    return min(atomicLoad(&bounce_light_count), BOUNCE_LIGHTS);
}

/// The listed fixtures' light landing on a disc, W/m2. The cone's shape is
/// taken at four points across the disc, so a pool's edge crossing it
/// lights a share of it; the shadow is taken once, at its middle.
fn bounce_fixture_light(disc: BounceDisc, lights: u32) -> vec3<f32> {
    var out = vec3<f32>(0.0);
    if surface_clusters.flags.x < 0.5 {
        return out;
    }
    let n = disc.normal;
    let helper = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(n.x) > 0.9);
    let t = normalize(cross(helper, n)) * disc.radius * 0.5;
    let b = cross(n, t);
    let beam_gain = surface_clusters.shadow.z;
    for (var k = 0u; k < lights; k++) {
        let light_index = bounce_light_list[k];
        let core = fixture_cores[light_index];
        let rest = fixture_rests[light_index];
        var landed = 0.0;
        for (var corner = 0u; corner < 4u; corner++) {
            let world = disc.pos
                + t * select(-1.0, 1.0, (corner & 1u) == 1u)
                + b * select(-1.0, 1.0, corner >= 2u);
            let q = world - core.position;
            let distance = length(q);
            if distance <= 1e-4 || distance >= core.range {
                continue;
            }
            let from_light = q / distance;
            let dot_nl = saturate(dot(n, -from_light));
            if dot_nl <= 0.0 {
                continue;
            }
            landed += 0.25 * dot_nl * cone_profile(core, rest, q, distance);
        }
        if landed <= 0.0 {
            continue;
        }
        let visibility = fixture_shadow_visibility(disc.pos, n, light_index);
        out += rest.color * rest.intensity * beam_gain * landed * visibility
            * fixture_glass_tint(disc.pos, rest.shadow_slot, rest.glass);
    }
    return out;
}

/// The lasers' light landing on a disc, averaged over it
/// (`laser_surface.wgsl`).
fn bounce_laser_light(disc: BounceDisc) -> vec3<f32> {
    let n = disc.normal;
    let helper = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(n.x) > 0.9);
    let across = normalize(cross(helper, n)) * 2.0 * disc.radius;
    return laser_irradiance(disc.pos, n, across, cross(n, across));
}

/// The sky probe's light landing on a disc, W/m2: the mean of the probe
/// round what the disc sees of it. In the open that is the light on its face.
fn bounce_sky_light(disc: BounceDisc) -> vec3<f32> {
    if environment_params.enabled < 0.5 {
        return vec3<f32>(0.0);
    }
    let toward = bounce_unpack_direction(disc.sky_toward);
    // The irradiance cube holds E / pi.
    return disc.sky * textureSampleLevel(environment_irradiance, environment_sampler, environment_direction(toward), 0.0).rgb
        * environment_params.intensity * 3.14159265;
}

/// The sun's light landing on a disc, W/m2.
fn bounce_sun_light(disc: BounceDisc, index: u32) -> vec3<f32> {
    var out = vec3<f32>(0.0);
    let n = disc.normal;
    if globals.dir_to_light.w > 0.5 {
        let dot_nl = saturate(dot(n, globals.dir_to_light.xyz));
        if dot_nl > 0.0 {
            var cloud = 1.0;
            if aerial_sky.shadow.z > 0.0 {
                cloud = cloud_shadow_at(aerial_cloud_shadow, aerial_sampler, aerial_sky.shadow, aerial_sky.sun.xyz, disc.pos);
            }
            out += dot_nl * globals.dir_color.rgb * cloud * room_glow(disc.pos)
                * bounce_sun[index].rgb;
        }
    }
    return out;
}

fn bounce_crowd_cell(cell: vec2<i32>) -> vec3<f32> {
    let side = i32(CROWD_CELLS);
    if any(cell < vec2<i32>(0)) || any(cell >= vec2<i32>(side)) {
        return vec3<f32>(0.0);
    }
    let word = u32(cell.y * side + cell.x) * 3u;
    return vec3<f32>(vec3<u32>(bounce_crowd[word], bounce_crowd[word + 1u], bounce_crowd[word + 2u])) / CROWD_SENT_STEPS;
}

/// What the people standing on a disc send out, W/m2 of it, as if the floor
/// under them did.
fn bounce_crowd_light(disc: BounceDisc) -> vec3<f32> {
    let ground = bounce_crowd_ground;
    if ground.per_metre <= 0.0 || disc.normal.z < 0.7 || abs(disc.pos.z - ground.height) > 0.3 {
        return vec3<f32>(0.0);
    }
    let at = (disc.pos.xy - ground.corner) * ground.per_metre - 0.5;
    let cell = vec2<i32>(floor(at));
    let f = fract(at);
    return mix(
        mix(bounce_crowd_cell(cell), bounce_crowd_cell(cell + vec2<i32>(1, 0)), f.x),
        mix(bounce_crowd_cell(cell + vec2<i32>(0, 1)), bounce_crowd_cell(cell + vec2<i32>(1, 1)), f.x),
        f.y,
    );
}

/// A disc's own light, radiance: `pack_glow` (`bounce/bake.rs`).
fn bounce_glow(packed: u32) -> vec3<f32> {
    let mantissa = vec3<u32>(packed, packed >> 9u, packed >> 18u) & vec3<u32>(511u);
    return vec3<f32>(mantissa) * exp2(f32(packed >> 27u) - 24.0);
}

@compute @workgroup_size(64)
fn bounce_relight(
    @builtin(global_invocation_id) id: vec3<u32>,
    @builtin(workgroup_id) group: vec3<u32>,
    @builtin(local_invocation_index) lane: u32,
) {
    let lights = bounce_cull(bounce_balls[group.x], lane);
    if id.x >= bounce_total.y {
        return;
    }
    let disc = bounce_discs[id.x];
    let daylight = bounce_sky_light(disc);
    bounce_daylight[id.x] = vec4<f32>(daylight, 0.0);
    let day = daylight + bounce_sun_light(disc, id.x);
    let landing = day + bounce_fixture_light(disc, lights) + bounce_laser_light(disc);
    // The sky probe's lower half is open ground, lit by the sky and the sun,
    // and the scene pass takes it from there wherever it takes the sky from
    // there. So what of a disc's light is that is told apart, for the
    // spread to leave out.
    var known = 0.0;
    if disc.ground > 0.5 && aerial_sky.sun.w > 0.5 {
        let share = vec3<f32>(0.2126, 0.7152, 0.0722);
        known = (1.0 - disc.indoors) * dot(day, share) / max(dot(landing, share), 1e-9);
    }
    bounce_radiosity[id.x] = vec4<f32>(disc.matte * landing + bounce_crowd_light(disc) + 3.14159265 * bounce_glow(disc.glow), known);
}
