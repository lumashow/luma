// The front tab's silhouette, cut from the element's own fill: a body with
// rounded top corners whose bottom corners flare out into the page below, as
// a browser's front tab does. The element reaches one radius past the tab on
// either side, for the flares.
//
// param 0: the radius, in points, of the top corners and of the flares.

fn rounded_box(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let q = abs(p) - half_size + radius;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

// The fillet left of x = r: inside the r-square at the bottom, outside the
// circle that rounds it.
fn flare(p: vec2<f32>, h: f32, r: f32) -> f32 {
    let square = rounded_box(p - vec2<f32>(r * 0.5, h - r * 0.5), vec2<f32>(r * 0.5), 0.0);
    let outside = r - length(p - vec2<f32>(0.0, h - r));
    return max(square, outside);
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let size = u_rune.size;
    let p = in.uv * size;
    let r = rune_param(0u);
    // A box twice the height, so only its top corners round.
    let body = rounded_box(p - vec2<f32>(size.x * 0.5, size.y), vec2<f32>(size.x * 0.5 - r, size.y), r);
    let left = flare(p, size.y, r);
    let right = flare(vec2<f32>(size.x - p.x, p.y), size.y, r);
    let d = min(body, min(left, right));
    let point = size.x / max(u_rune.pixel_size.x, 1.0);
    let coverage = clamp(0.5 - d / point, 0.0, 1.0);
    return rune_sample(in.uv) * coverage;
}
