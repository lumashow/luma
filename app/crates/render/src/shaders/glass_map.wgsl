/// What tinted glass leaves of a light at a point behind it (`glass.rs`):
/// `uv` and `depth` are where the light's map has the point. The map holds the
/// colour of the glass in front of the light, and in `a` the depth of the pane
/// nearest it: reverse-Z, so what stands behind a pane is less deep by number.
///
/// Texels with no glass in them say nothing: blended in, they drew a bright
/// line round every pane, inside the shadow of its frame. A point beside a
/// pane by a texel or two takes the pane's colour too, since the soft edge of
/// the frame's shadow lets the sun out that far.
fn glass_past(map: texture_2d_array<f32>, uv: vec2<f32>, layer: i32, depth: f32) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(map));
    let at = uv * vec2<f32>(size) - 0.5;
    let corner = vec2<i32>(floor(at));
    let f = at - floor(at);
    var sum = vec4<f32>(0.0);
    for (var k = 0; k < 4; k++) {
        let o = vec2<i32>(k & 1, k >> 1);
        let share = mix(1.0 - f.x, f.x, f32(o.x)) * mix(1.0 - f.y, f.y, f32(o.y)) + 1e-3;
        sum += share * glass_texel(map, corner + o, layer, depth);
    }
    if sum.a <= 0.0 {
        for (var k = 0; k < 16; k++) {
            sum += glass_texel(map, corner + vec2<i32>(k & 3, k >> 2) - 1, layer, depth);
        }
    }
    return select(vec3<f32>(1.0), sum.rgb / max(sum.a, 1e-6), sum.a > 0.0);
}

/// One texel's colour and a weight of one, or nothing if no glass there
/// stands before `depth`.
fn glass_texel(map: texture_2d_array<f32>, at: vec2<i32>, layer: i32, depth: f32) -> vec4<f32> {
    let texel = textureLoad(map, clamp(at, vec2<i32>(0), vec2<i32>(textureDimensions(map)) - 1), layer, 0);
    return select(vec4<f32>(0.0), vec4<f32>(texel.rgb, 1.0), depth < texel.a * 0.999);
}
