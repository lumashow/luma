// Sun shafts in outdoor stage haze (`sun_shafts.rs`). The haze's sunlight is
// a closed form everywhere else (`haze_daylight.wgsl`): the air is lit as if
// nothing stood between it and the sun. This pass marches each view ray at
// low resolution and asks, where the ray's haze scatters, how much of it the
// sun reaches: past the truss and roof through the stage's shadow cascades,
// past the clouds through the cloud shadow map. The scene pass (for each
// surface's haze) and the composite (for the sky's) scale the closed form's
// sun term by the answer, so a roof casts a dark shaft into the haze and a
// gap in the clouds a bright one. Indoors the sky's light is scaled the
// same way, by how much of it reaches the air there (`light_fog` in
// `bounce_spread.wgsl`).
//
// Samples are placed where the scattered light comes from, not evenly in
// distance: each takes an equal share of `1 - T`, the fraction of the view
// ray's light that is scattered haze. Near haze in a dense field and haze a
// kilometre out on a thin one then get the samples they deserve.

struct Shafts {
    inv_view_proj: mat4x4<f32>,
    // x: samples per ray, y: offset of the jitter pattern, zw unused.
    params: vec4<f32>,
};

@group(1) @binding(0) var shaft_depth: texture_depth_2d;
@group(1) @binding(1) var shaft_out: texture_storage_2d<rgba32uint, write>;
@group(1) @binding(2) var<uniform> shafts: Shafts;
@group(1) @binding(3) var<uniform> bounce_field: BounceField;
// At each of the haze's points, rgb the share of the sky's light in the air
// there and a whether it is indoors.
@group(1) @binding(4) var air_sky: texture_3d<f32>;

/// `shaft_unpack`'s other half (`shaft_upsample.wgsl`).
fn shaft_pack(light: Shaft, depth: f32) -> vec4<u32> {
    return vec4<u32>(
        pack2x16float(light.sun.rg),
        pack2x16float(vec2<f32>(light.sun.b, depth)),
        pack2x16float(light.sky.rg),
        pack2x16float(vec2<f32>(light.sky.b, 0.0)),
    );
}

/// How much of the sky's light is in the air at `p`: all of it in the open.
fn shaft_sky(p: vec3<f32>) -> vec3<f32> {
    if bounce_field.dims.w < 0.5 {
        return vec3<f32>(1.0);
    }
    let g = (p - bounce_field.fog_origin.xyz) / bounce_field.fog_origin.w;
    let last = bounce_field.fog_dims.xyz - 1.0;
    if any(g < vec3<f32>(-0.5)) || any(g > last + 0.5) {
        return vec3<f32>(1.0);
    }
    let uv = (clamp(g, vec3<f32>(0.0), last) + 0.5) / vec3<f32>(textureDimensions(air_sky));
    let seen = textureSampleLevel(air_sky, haze_noise_sampler, uv, 0.0);
    return mix(vec3<f32>(1.0), seen.rgb, seen.a);
}

/// What of the sun reaches `p` past the stage: one tap of the cascade that
/// covers it. The haze between here and the eye blurs the edge anyway.
fn shaft_stage_sun(p: vec3<f32>) -> vec3<f32> {
    if globals.params.z < 0.5 || globals.dir_to_light.w < 0.5 {
        return vec3<f32>(1.0);
    }
    let view_depth = dot(p - globals.camera_pos.xyz, globals.camera_forward.xyz);
    if view_depth < 0.0 || view_depth > globals.cascade_splits.z {
        return vec3<f32>(1.0);
    }
    var cascade = 0u;
    if view_depth > globals.cascade_splits.x {
        cascade = 1u;
    }
    if view_depth > globals.cascade_splits.y {
        cascade = 2u;
    }
    let matrix = globals.light_view_proj[cascade];
    let clip = matrix * vec4<f32>(p, 1.0);
    let ndc = clip.xyz / clip.w;
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    if ndc.z > 1.0 || ndc.z < 0.0 || any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) {
        return vec3<f32>(1.0);
    }
    // Five centimetres along the light: the air has no surface to acne.
    let depth_per_metre = length(vec3<f32>(matrix[0].z, matrix[1].z, matrix[2].z));
    let lit = textureSampleCompareLevel(shadow_map, shadow_sampler, uv, i32(cascade), ndc.z + 0.05 * depth_per_metre);
    // Behind tinted glass (`glass.rs`) it is the glass's colour.
    if textureDimensions(sun_glass).x <= 1u {
        return vec3<f32>(lit);
    }
    return lit * glass_past(sun_glass, uv, i32(cascade), ndc.z);
}

/// Jimenez's interleaved gradient noise: a different offset for each of a
/// block's neighbours, so the upsample (`shaft_upsample.wgsl`) averages them.
fn shaft_jitter(pixel: vec2<u32>, frame: f32) -> f32 {
    let p = vec2<f32>(pixel) + 5.588238 * frame;
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(shaft_out);
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let full = textureDimensions(shaft_depth);
    let pixel = min(vec2<u32>((vec2<f32>(id.xy) + 0.5) * vec2<f32>(full) / vec2<f32>(size)), full - 1u);
    let raw = textureLoad(shaft_depth, pixel, 0);
    let uv = (vec2<f32>(pixel) + 0.5) / vec2<f32>(full);
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let origin = globals.camera_pos.xyz;
    let far_h = shafts.inv_view_proj * vec4<f32>(ndc, 0.0, 1.0);
    let direction = normalize(far_h.xyz / far_h.w - origin);
    // Reversed depth: zero is the sky. The stored depth stays inside half
    // float range.
    var distance = 1e7;
    var view_depth = 6e4;
    if raw > 0.0 {
        let hit_h = shafts.inv_view_proj * vec4<f32>(ndc, raw, 1.0);
        let hit = hit_h.xyz / hit_h.w;
        distance = length(hit - origin);
        view_depth = dot(hit - origin, globals.camera_forward.xyz);
    }

    // Outdoors the haze is the mean height field (`medium.wgsl`), whose
    // optical depth along a ray has a closed form and so does its inverse:
    // the distance at which a given optical depth is reached. The noise in
    // the field is left out; it moves the samples by a few metres.
    let m = globals.medium;
    var visible = Shaft(vec3<f32>(1.0), vec3<f32>(1.0));
    let samples = u32(shafts.params.x);
    let jitter = shaft_jitter(id.xy, shafts.params.y);
    if m.min.w <= 0.0 {
        // No haze, and still the clear air's own glow to keep out of a room:
        // even steps over the room.
        var sum = vec3<f32>(0.0);
        for (var i = 0u; i < samples; i = i + 1u) {
            sum += shaft_sky(origin + direction * min(distance, 100.0) * (f32(i) + jitter) / f32(samples));
        }
        visible.sky = sum / f32(samples);
    } else if m.max.w > 0.0 {
        let span = medium_detail_span(m, origin, direction, medium_span(m, origin, direction, distance));
        let total = medium_height_depth(m, origin, direction, span);
        if total > 1e-5 && span.y > span.x {
            let scattered = 1.0 - exp(-total);
            let slope = direction.z / m.max.w;
            let h0 = max(origin.z + direction.z * span.x, 0.0) / m.max.w;
            let length = span.y - span.x;
            var sum = Shaft(vec3<f32>(0.0), vec3<f32>(0.0));
            for (var i = 0u; i < samples; i = i + 1u) {
                // Optical depth at which this sample's share of `1 - T` ends.
                let u = (f32(i) + jitter) / f32(samples) * scattered;
                let tau = -log(max(1.0 - u, 1e-7));
                var t = span.y;
                if abs(slope * length) < 0.001 {
                    t = span.x + tau / (m.min.w * exp(-h0));
                } else {
                    let v = exp(-h0) - tau * slope / m.min.w;
                    if v > 0.0 {
                        t = span.x + (-log(v) - h0) / slope;
                    }
                }
                let p = origin + direction * clamp(t, span.x, span.y);
                sum.sky += shaft_sky(p);
                sum.sun += shaft_stage_sun(p)
                    * cloud_shadow_in_air(aerial_cloud_shadow, aerial_sampler, aerial_sky.shadow, aerial_sky.clouds.xw, aerial_sky.sun.xyz, p);
            }
            visible = Shaft(sum.sun / f32(samples), sum.sky / f32(samples));
        }
    }
    textureStore(shaft_out, vec2<i32>(id.xy), shaft_pack(visible, view_depth));
}
