// The filled part of the completeness bar, lit as a tube of liquid. Its own
// gradient is the liquid's colour; the shader only lights it, and lightly:
//
// - the tube: full in the middle, falling off toward its top and bottom
//   edges, with one thin highlight along the top;
// - the liquid: slow, broad swells of brightness drifting from the empty
//   end toward the value, too gentle to read as anything but alive;
// - a soft sheen that crosses the bar every few seconds;
// - the front: a little brighter, breathing, where the liquid has reached.
//
// The light is white leaning into the liquid's own colour, so the bar still
// reads as its gradient. With the clock off (reduced motion) it holds still.

fn hash(x: f32) -> f32 {
    return fract(sin(x * 127.1) * 43758.547);
}

// One-dimensional value noise, smooth enough to be a swell.
fn noise(x: f32) -> f32 {
    let i = floor(x);
    let f = fract(x);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(hash(i), hash(i + 1.0), u);
}

const SHEEN_PERIOD: f32 = 5.5;

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let size = u_rune.size;
    let t = u_rune.time;
    let p = in.uv * size;
    let y = in.uv.y;

    // The rounded ends come from the element's own coverage.
    let base = rune_sample_srgb(in.uv);
    let liquid = base.rgb;

    // Across the tube: -1 at the top, 1 at the bottom.
    let across = y * 2.0 - 1.0;
    let body = 1.0 - 0.16 * across * across - 0.06 * max(across, 0.0);
    let highlight = exp(-pow((y - 0.26) / 0.11, 2.0));

    let swell = noise(p.x / 38.0 - t * 0.22) * 0.6 + noise(p.x / 17.0 - t * 0.37 + 9.0) * 0.4;

    // Leaves the empty end, crosses, and rests off the far end until the next.
    let phase = fract(t / SHEEN_PERIOD);
    let sheen_at = mix(-30.0, size.x + 30.0, smoothstep(0.0, 0.45, phase));
    let sheen = exp(-pow((p.x - sheen_at + across * 4.0) / 14.0, 2.0));

    let breath = 0.85 + 0.15 * sin(t * 1.9);
    let front = exp(-max(size.x - p.x, 0.0) / 7.0) * breath;

    let light = 0.16 * highlight
        + 0.07 * (swell - 0.5)
        + 0.11 * sheen
        + 0.14 * front;
    let tint = mix(vec3<f32>(1.0), liquid, 0.4);
    let lit = liquid * body + tint * light;
    return rune_from_srgb(vec4<f32>(lit, base.a));
}
