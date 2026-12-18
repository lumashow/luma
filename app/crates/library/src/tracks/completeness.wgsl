// The filled part of the completeness bar, drawn as lit liquid in a glass
// tube. Its own gradient is the liquid's colour; the shader only lights it:
//
// - the tube: rounder at the edges, a little darker underneath, and a thin
//   highlight along the top that ripples as the liquid moves;
// - the liquid: what is behind it bends a little (it is sampled a few points
//   off along the flow), and caustic filaments drift through it;
// - specks: a few points of light carried along with the flow, each
//   twinkling once as it passes;
// - the front: a meniscus that sways down its height, brighter at its rim;
// - now and then a slow glint sweeps along the glass.
//
// The light is white leaning into the liquid's own colour, so the bar still
// reads as its gradient. With the clock off (reduced motion) it holds still
// and stays lit.

fn hash21(p: vec2<f32>) -> f32 {
    var q = fract(p * vec2<f32>(123.34, 456.21));
    q = q + dot(q, q + 45.32);
    return fract(q.x * q.y);
}

fn noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash21(i);
    let b = hash21(i + vec2<f32>(1.0, 0.0));
    let c = hash21(i + vec2<f32>(0.0, 1.0));
    let d = hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// Soft bands of light where a warped field crosses its middle, flowing right.
fn caustic(p: vec2<f32>, t: f32) -> f32 {
    let q = vec2<f32>(p.x * 0.045 - t * 0.28, p.y * 0.16);
    let warp = vec2<f32>(
        noise(q + vec2<f32>(0.0, t * 0.21)),
        noise(q * 1.3 + vec2<f32>(5.2, -t * 0.17)),
    );
    let n = noise(q * 1.7 + 1.9 * warp);
    return pow(1.0 - abs(n * 2.0 - 1.0), 3.5);
}

// Sparse soft points riding the flow; each twinkles on its own clock.
fn specks(p: vec2<f32>, t: f32) -> f32 {
    let cell = 9.0;
    let flowing = vec2<f32>(p.x - t * 7.0, p.y + 0.5 * sin(p.x * 0.2 + t));
    let id = floor(flowing / cell);
    let local = fract(flowing / cell) - vec2<f32>(0.5);
    let h = hash21(id);
    let at = vec2<f32>(hash21(id + vec2<f32>(3.1)), hash21(id + vec2<f32>(7.7))) - vec2<f32>(0.5);
    let d = length((local - at * 0.5) * cell);
    let twinkle = pow(0.5 + 0.5 * sin(t * (1.3 + 1.7 * h) + h * 6.283), 3.0);
    return step(0.66, h) * twinkle * smoothstep(1.1, 0.0, d);
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let size = u_rune.size;
    let t = u_rune.time;
    let p = in.uv * size;
    let y = in.uv.y;
    let px = 1.0 / max(u_rune.scale, 1.0);

    // The meniscus sways down its height and never past the fill's end.
    let sway = 0.55 * sin(t * 1.6 + y * 3.2) + 0.35 * sin(t * 2.7 - y * 5.1);
    let front = size.x - 1.4 + 0.6 * sway;
    let inside = 1.0 - smoothstep(front - px, front + px, p.x);

    // The rounded corners come from the element's own coverage.
    let base = rune_sample_srgb(in.uv);
    let bend = (noise(vec2<f32>(p.x * 0.11 - t * 0.55, y * 2.0 + t * 0.1)) - 0.5) * 2.0;
    let bent_uv = vec2<f32>(clamp(in.uv.x + bend * 2.0 / max(size.x, 1.0), 0.0, 1.0), in.uv.y);
    let bent = rune_sample_srgb(bent_uv);
    let liquid = select(base.rgb, bent.rgb, bent.a > 0.0);

    // Across the tube: -1 at the top, 1 at the bottom.
    let across = y * 2.0 - 1.0;
    let body = 1.0 - 0.20 * across * across - 0.08 * max(across, 0.0);
    let ridge = 0.27 + 0.035 * sin(p.x * 0.10 - t * 1.25);
    let highlight = exp(-pow((y - ridge) / 0.085, 2.0));
    let sweep_at = fract(t * 0.14) * (size.x + 80.0) - 40.0;
    let sweep = exp(-pow((p.x - sweep_at - across * 5.0) / 9.0, 2.0)) * smoothstep(0.0, 0.2, fract(t * 0.14));
    let rim = exp(-pow((p.x - front + 1.1) / 1.3, 2.0));
    let glow = exp(-max(front - p.x, 0.0) / 10.0);

    let light = 0.09 * caustic(p, t)
        + 0.17 * highlight
        + 0.09 * sweep
        + 0.20 * rim
        + 0.05 * glow
        + 0.38 * specks(p, t);
    let tint = mix(vec3<f32>(1.0), liquid, 0.35);
    let lit = liquid * body + tint * light;
    return rune_from_srgb(vec4<f32>(lit, base.a * inside));
}
