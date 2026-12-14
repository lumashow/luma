struct Params {
    // Integer origin keeps subpixel precision late in long tracks.
    origin: u32, count: u32, atlas_width: u32, width: u32,
    fraction: f32, samples_per_pixel: f32, height: f32, padding: f32,
    ceilings: vec4<f32>,
    // x: the softening's sigma in pixels. y: sub-columns of padding either side.
    shape: vec4<f32>,
    colors: array<vec4<f32>, 4>,
    // Each hierarchy level begins on a texture row.
    rows: array<vec4<u32>, 32>,
};
// Sub-columns per pixel: `SUBCOLUMNS` in `waveform.rs`.
const SUB: u32 = 4u;
@group(0) @binding(0) var hierarchy: texture_2d<f32>;
@group(0) @binding(1) var<uniform> params: Params;
// One peak per sub-column, `shape.y` of them before the strip's first pixel.
@group(0) @binding(2) var<storage, read_write> peaks: array<vec4<f32>>;
// One height per pixel: what the draw reads.
@group(0) @binding(3) var<storage, read_write> heights: array<vec4<f32>>;
fn peak_at(level: u32, index: u32) -> vec4<f32> {
    return abs(textureLoad(hierarchy, vec2<u32>(index % params.atlas_width,
        params.rows[level].x + index / params.atlas_width), 0));
}
// The peak of one pixel's worth of audio, starting a quarter pixel after the
// last sub-column's. The windows overlap, so a transient keeps its height in
// every window that holds it, and where it is drawn follows the view to a
// quarter of a pixel.
@compute @workgroup_size(64)
fn sample_columns(@builtin(global_invocation_id) id: vec3<u32>) {
    let pad = u32(params.shape.y);
    if id.x >= params.width * SUB + 2u * pad { return; }
    let left = (f32(id.x) - f32(pad)) / f32(SUB);
    let a = params.fraction + left * params.samples_per_pixel;
    let b = params.fraction + (left + 1.0) * params.samples_per_pixel;
    let count = i32(params.count);
    var first = u32(clamp(i32(params.origin) + i32(floor(a)), 0, count));
    let end = u32(clamp(i32(params.origin) + i32(ceil(b)), 0, count));
    var peak = vec4<f32>(0.0);
    // Exact dyadic range decomposition, including partial intervals at either
    // edge. No LOD threshold or neighboring block can smear a transient.
    loop {
        if first >= end { break; }
        let remaining = end - first;
        let by_length = 31u - countLeadingZeros(remaining);
        let by_alignment = countTrailingZeros(first);
        let level = min(by_length, by_alignment);
        peak = max(peak, peak_at(level, first >> level));
        first += 1u << level;
    }
    let normalized = clamp(peak, vec4<f32>(0.0), vec4<f32>(1.0));
    let compressed = log2(vec4<f32>(1.0) + 9.0 * normalized) / log2(10.0);
    peaks[id.x] = compressed * params.ceilings * max(0.0, (params.height - params.padding) * 0.5);
}
// Each pixel's height: the peaks around it under a Gaussian. Neighbouring
// peaks jitter, and drawn as they are the shape reads as noise; softened, it
// is the music's outline. With no softening a pixel is its own peak.
@compute @workgroup_size(64)
fn soften(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= params.width { return; }
    let pad = i32(params.shape.y);
    let centre = i32(id.x * SUB) + pad;
    let sigma = params.shape.x * f32(SUB);
    if sigma <= 0.0 {
        heights[id.x] = peaks[centre];
        return;
    }
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var i = -pad; i <= pad; i++) {
        let weight = exp(-0.5 * f32(i * i) / (sigma * sigma));
        sum += weight * peaks[centre + i];
        total += weight;
    }
    heights[id.x] = sum / total;
}
