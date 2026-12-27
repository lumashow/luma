// A fixture's light through tinted glass (`glass.rs`), for the modules that
// shade by the fixtures' shadow maps.
@group(GLASS_GROUP) @binding(31) var fixture_glass: texture_2d_array<f32>;

/// What glass leaves of a fixture's light at `world`: `slot` is its shadow
/// map, whose projection the glass is drawn with, and `glass` one more than
/// its layer here, 0 for a light no glass stands before.
fn fixture_glass_tint(world: vec3<f32>, slot: f32, glass: f32) -> vec3<f32> {
    if glass < 0.5 {
        return vec3<f32>(1.0);
    }
    let clip = fixture_shadow_matrices[u32(slot)].view_proj * vec4<f32>(world, 1.0);
    let ndc = clip.xyz / clip.w;
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    if clip.w <= 0.0 || any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) {
        return vec3<f32>(1.0);
    }
    return glass_past(fixture_glass, uv, i32(glass) - 1, ndc.z);
}
