// Low quality's beams: no march. Each light's single scattering along a
// pixel's ray through uniform haze, in closed form.
//
// Along the ray the beam's radiance is `I · profile · phase · taper ·
// transmittance / d²`, where `d` is the distance from the cone's virtual
// apex. Substituting the equiangular angle `θ` about the apex,
// `t = δ + h·tan θ`, turns `dt / d²` into `dθ / h` exactly, so the
// inverse-square term — the part that varies fastest, and the reason the
// march needs many samples near the source — integrates to `(θ₁ − θ₀) / h`.
// What is left varies slowly in `θ` across the span `beam_span` clips to the
// cone: the angular profile, the phase, the range taper and the
// transmittance. A fixed three-point Gauss rule in `θ` carries them; there is
// no step loop, no texture read and no shadow walk. The haze is uniform at
// its mean extinction (inside the medium's envelope), and gobos and haze
// shadows are not drawn.
//
// The span is clipped to where the medium is lit (`SceneRay::fog_span`), and
// indoors the camera's path takes no extinction before it: a walled room's
// haze ends at its walls, an edge three nodes cannot place, and seen from
// outside the room a beam's glow stepped in bands where the nodes crossed
// it.

@group(2) @binding(0) var analytic_out: texture_storage_2d<rgba16float, write>;

// A face of cells (`panel.wgsl`) has no closed form: its light along the ray
// is whatever cells the ray passes, read from the face's brick
// (`panel_volume.rs`). The same Gauss rule in the equiangular angle about
// the face's middle, a piece per cell passed and no fewer than the angle the
// ray turns through about the face calls for. One piece for every ray the
// cells did not ask more of drew the edge of where they did, an arc around
// the face, across a strobe's glow.
fn analytic_panel(li: u32, ray: SceneRay, span: vec2<f32>, clear: f32) -> vec3<f32> {
    let rest = light_rest[li];
    let core = light_core[li];
    let sigma = haze.depth.z;
    let oc = haze.camera_pos.xyz - core.position;
    let delta = -dot(oc, ray.dir);
    let h = sqrt(max(dot(oc, oc) - delta * delta, 1e-4));
    let th0 = atan((span.x - delta) / h);
    let th1 = atan((span.y - delta) / h);
    let pieces = max(
        panel_pieces(rest.panel, rest.direction, oc + ray.dir * span.x, oc + ray.dir * span.y),
        clamp(u32(ceil(angular_pieces(th0, th1))), 1u, 32u),
    );
    let half = 0.5 * (th1 - th0) / f32(pieces);
    let brick = panel_brick_view(li);
    let nodes = array<f32, 3>(-0.7745966692, 0.0, 0.7745966692);
    let weights = array<f32, 3>(0.5555555556, 0.8888888889, 0.5555555556);
    var sum = vec3<f32>(0.0);
    for (var piece = 0u; piece < pieces; piece += 1u) {
        let centre = th0 + f32(2u * piece + 1u) * half;
        for (var j = 0u; j < 3u; j += 1u) {
            let tangent = tan(centre + nodes[j] * half);
            let t = delta + h * tangent;
            let q = oc + ray.dir * t;
            let distance = length(q);
            let density = medium_envelope(haze.medium, haze.camera_pos.xyz + ray.dir * t);
            var light: vec3<f32>;
            if brick.slot >= 0.0 {
                light = panel_brick_light(brick, rest.direction, q, ray.dir);
            } else {
                light = panel_cell_light(li, q, distance, ray.dir) * exp(-sigma * distance);
            }
            sum += light * fixture_glass_tint(haze.camera_pos.xyz + ray.dir * t, rest.shadow_slot, rest.glass) * (weights[j] * density * exp(-sigma * (t - clear)) * (1.0 + tangent * tangent));
        }
    }
    return sum * (half * h * rest.intensity * rest.haze_gain * haze.tuning.w * sigma);
}

fn analytic_beam(li: u32, ray: SceneRay) -> vec3<f32> {
    let rest = light_rest[li];
    if rest.haze_gain <= 0.0 { return vec3<f32>(0.0); }
    let cone = beam_span(li, ray);
    let span = vec2<f32>(max(cone.x, ray.fog_span.x), min(cone.y, ray.fog_span.y));
    if span.y <= span.x { return vec3<f32>(0.0); }
    // Clear air between the camera and an indoor medium; outdoors the haze
    // has no edge before the lit bounds.
    let clear = select(0.0, ray.fog_span.x, haze.medium.max.w <= 0.0);
    if rest.panel > 0.5 { return analytic_panel(li, ray, span, clear); }
    let core = light_core[li];
    let sigma = haze.depth.z;
    let oc = haze.camera_pos.xyz - core.position;
    // Apex-centred equiangular frame: the falloff's distance is the apex's.
    let oa = oc + rest.direction * rest.lens_distance;
    let delta = -dot(oa, ray.dir);
    let h = sqrt(max(dot(oa, oa) - delta * delta, haze.tuning.z));
    let th0 = atan((span.x - delta) / h);
    let th1 = atan((span.y - delta) / h);
    // Glass in front of a beam changes its colour along the ray.
    let pieces = select(1u, GLASS_PIECES, rest.glass > 0.5);
    let half = 0.5 * (th1 - th0) / f32(pieces);
    let nodes = array<f32, 3>(-0.7745966692, 0.0, 0.7745966692);
    let weights = array<f32, 3>(0.5555555556, 0.8888888889, 0.5555555556);
    var sum = vec3<f32>(0.0);
    for (var i = 0u; i < 3u * pieces; i += 1u) {
        let j = i % 3u;
        let t = delta + h * tan(th0 + f32(2u * (i / 3u) + 1u) * half + nodes[j] * half);
        let q = oc + ray.dir * t;
        let distance = length(q);
        let angular = angular_profile(lens_cos_angle(q, rest.direction, rest.lens_distance, distance, rest.cos_field), rest.cos_beam, rest.cos_field);
        let phase = haze_phase(-dot(q, ray.dir) / max(distance, 1e-4));
        let density = medium_envelope(haze.medium, haze.camera_pos.xyz + ray.dir * t);
        // Camera path and light path, both at the mean extinction.
        let transmittance = exp(-sigma * (t - clear + distance));
        sum += fixture_glass_tint(haze.camera_pos.xyz + ray.dir * t, rest.shadow_slot, rest.glass)
            * (weights[j] * angular * phase * beam_range_falloff(distance, core.range) * density * transmittance);
    }
    let tint = beam_tint(li);
    return tint * sum * (half / h * rest.intensity * rest.haze_gain * haze.tuning.w * sigma);
}

// A pixel whose ray crosses many beams is the dispatch's longest thread, and
// a quarter-size target has too few pixels for the GPU to hide it behind the
// others. So each pixel deals its lights out over `ANALYTIC_LANES` lanes,
// which add their sums. A workgroup is `ANALYTIC_TILE` (`pipelines.rs`)
// pixels a side.
const ANALYTIC_LANES: u32 = 4u;
var<workgroup> analytic_sums: array<vec3<f32>, ANALYTIC_TILE * ANALYTIC_TILE * ANALYTIC_LANES>;

// Linear view depth in alpha, as the marched kernels write it, so the
// composite's bilateral upsample reads this target the same way.
@compute @workgroup_size(ANALYTIC_TILE * ANALYTIC_TILE * ANALYTIC_LANES)
fn analytic_haze(@builtin(workgroup_id) group: vec3<u32>,
                 @builtin(local_invocation_index) local: u32) {
    let size = vec2<u32>(u32(haze.transport.w), u32(haze.transport.z));
    let deal = local % ANALYTIC_LANES;
    let cell = local / ANALYTIC_LANES;
    let id = group.xy * ANALYTIC_TILE + vec2<u32>(cell % ANALYTIC_TILE, cell / ANALYTIC_TILE);
    let inside = all(id < size);
    let frag = vec2<f32>(min(id, size - 1u)) + 0.5;
    let ray = scene_ray(frag);
    var scattered = vec3<f32>(0.0);
    if inside && haze.params.y >= 0.001 {
        // Lane `deal` takes lights deal, deal + LANES, …: the lanes of a pixel
        // each step to their own next light, so all of them integrate at once.
        var cursor = lights_along(frag * haze.tiles.xy);
        var li = 0u;
        var skip = deal;
        loop {
            var more = light_index_next(&cursor, &li);
            for (; more && skip > 0u; skip -= 1u) {
                more = light_index_next(&cursor, &li);
            }
            if !more { break; }
            scattered += analytic_beam(li, ray);
            skip = ANALYTIC_LANES - 1u;
        }
    }
    analytic_sums[local] = scattered;
    workgroupBarrier();
    if !inside || deal != 0u { return; }
    for (var lane = 1u; lane < ANALYTIC_LANES; lane += 1u) {
        scattered += analytic_sums[local + lane];
    }
    textureStore(analytic_out, vec2<i32>(id), vec4<f32>(scattered, ray.view_depth));
}
