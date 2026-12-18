// The filled part of the completeness bar, drawn as liquid in a tube: slow
// light drifting through its colour, a sheen along the top and a brighter
// front where it ends. It changes brightness only, never hue, so the bar
// still reads as its gradient.

fn drift(p: vec2<f32>, t: f32) -> f32 {
    let warp = 0.6 * sin(p.y * 0.45 + t * 0.5) + 1.2 * sin(p.x * 0.035 - t * 0.3);
    let near = sin(p.x * 0.085 - t * 0.8 + warp);
    let far = sin(p.x * 0.04 + p.y * 0.2 - t * 0.45 - 0.6 * warp);
    return 0.5 + 0.25 * (near + far);
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let colour = rune_sample_srgb(in.uv);
    let p = in.uv * u_rune.size;
    let light = drift(p, u_rune.time);
    let glint = smoothstep(0.55, 1.0, light);
    let sheen = (1.0 - in.uv.y) * (1.0 - in.uv.y);
    let front = smoothstep(u_rune.size.x - 12.0, u_rune.size.x, p.x);
    let lit = colour.rgb * (0.93 + 0.12 * light)
        + vec3<f32>(0.11 * glint + 0.09 * sheen + 0.08 * front);
    return rune_from_srgb(vec4<f32>(lit, colour.a));
}
