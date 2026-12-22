// The fixture light on one of the crowd: what `crowd_light.wgsl` finds and
// `crowd.wgsl` lights them by. Both have the scene module in front.

// Cones each person keeps for their own.
const OWN_CONES: u32 = 4u;
// Heights the light round a person is taken at: knees, chest and head.
const HEIGHTS: u32 = 3u;

struct OwnCone {
    core: FixtureLightCore,
    rest: FixtureLightRest,
    // How much of it is lit exactly; the rest of it is in the light around.
    share: f32,
    pad0: f32,
    pad1: f32,
    pad2: f32,
};

// The light passing a point, W/m2 on a face turned toward where it comes
// from.
struct LightAround {
    // w: the point's height, world Z.
    all: vec4<f32>,
    // Its first moment: each cone's light times where it comes from.
    x: vec4<f32>,
    y: vec4<f32>,
    z: vec4<f32>,
};

struct PersonLight {
    own: array<OwnCone, 4>,
    around: array<LightAround, 3>,
};

/// Whether a cone's light gets to `world`, by its shadow map. People are in
/// the maps, a few frames late and with their coarsest bodies, so ask a
/// little nearer the light than the skin is.
fn crowd_shadow(core: FixtureLightCore, rest: FixtureLightRest, world: vec3<f32>) -> f32 {
    if rest.shadow_slot < 0.0 {
        return 1.0;
    }
    let layer = i32(rest.shadow_slot);
    let clip = fixture_shadow_matrices[layer].view_proj * vec4<f32>(world, 1.0);
    let ndc = clip.xyz / clip.w;
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    if ndc.z < 0.0 || ndc.z > 1.0 || any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) {
        return 1.0;
    }
    let planes = fixture_shadow_matrices[layer].params;
    let reference = shadow_compare_reference(ndc.z, planes.x, planes.y, 0.02);
    let texel = surface_clusters.shadow.y;
    let at = uv / texel - 0.5;
    let f = fract(at);
    let open = vec4<f32>(vec4<f32>(reference) >= fixture_shadow_quad((floor(at) + 1.0) * texel, layer));
    return mix(mix(open.w, open.z, f.x), mix(open.x, open.y, f.x), f.y);
}
