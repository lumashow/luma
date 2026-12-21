// The light the grid's cells take in per unit of haze (`light_grid`).
@group(2) @binding(0) var fog_grid: texture_3d<f32>;

// The compute kernels integrate every beam deterministically and share each
// beam's light past its handover in a 3D grid (`fog_grid.rs`); only the part
// of a beam before it remains in the per-pixel candidate list, and the
// complementary smooth source/far windows sum to one. The grid holds only
// that light, which is smooth across its cells; the haze that scatters it is
// read along each pixel's own ray (`grid_scatter`), so the haze's own detail
// is drawn at the pixel and not at the grid's cells. The fragment pass is the exhaustive
// reference's MIS estimator.

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    // One oversized triangle; no vertex buffer.
    let xy = vec2<f32>(f32((vi << 1u) & 2u) * 2.0 - 1.0, f32(vi & 2u) * 2.0 - 1.0);
    return vec4<f32>(xy, 0.0, 1.0);
}

// Alpha carries linear view depth in metres so the composite's bilateral
// upsample has a distance-independent threshold. Each reference subframe is
// weighted by its sample count.
@fragment
fn fs_main(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    var ray = scene_ray(frag.xy);
    let weight = haze.tuning.y;
    if haze.params.y < 0.001 {
        return vec4<f32>(0.0, 0.0, 0.0, ray.view_depth * weight);
    }
    ray.medium = medium_ray(haze.medium, haze.camera_pos.xyz, ray.dir, ray.hit_dist);
    // This pass renders at a fraction of output resolution; the light index
    // is defined in full-resolution pixels, so scale the fragment coordinate
    // rather than rebuilding the index per consumer resolution.
    var cursor = lights_along(frag.xy * haze.tiles.xy);
    var li = 0u;
    var scattered = vec3<f32>(0.0);
    while light_index_next(&cursor, &li) {
        // The same local density governs scattering and optical depth on
        // both the camera path and the cached light path.
        scattered += beam_scatter(li, ray, haze.depth.z);
    }
    return vec4<f32>(scattered * weight, ray.view_depth * weight);
}

// The light list of the compute kernels: the second mask plane, which drops
// each light past its handover (the grid carries it there).
fn native_lights(frag: vec2<f32>) -> LightCursor {
    var cursor = lights_along(frag * haze.tiles.xy);
    cursor.base += light_index_params.grid.x * light_index_params.grid.y * LIGHT_INDEX_WORDS;
    cursor.bits = light_index_masks[cursor.base + cursor.word];
    return cursor;
}

// The grid's light scattered toward the camera along `ray` from `near` to
// what it hits: the grid's slices front to back (`integrate_grid`'s), from
// slice `first` on, every `step`th; the light of each read between the
// grid's columns at `uv`, the haze in it integrated along the ray
// (`medium_integral`), each slice scattering `1 - e^-τ` of its light, dimmed
// by the camera prefix in front of it.
fn grid_slices(uv_at: vec2<f32>, ray: SceneRay, near: f32, first: u32, step: u32) -> vec3<f32> {
    let size = vec3<f32>(textureDimensions(fog_grid));
    let uv = clamp(uv_at, 0.5 / size.xy, 1.0 - 0.5 / size.xy);
    let span = ray.fog_span;
    let end = min(ray.hit_dist, span.y);
    let near_t = max(span.x, near);
    if span.y <= span.x || end <= near_t { return vec3<f32>(0.0); }
    let depth = span.y - span.x;
    let last = min(u32(ceil(sqrt((end - span.x) / depth) * size.z)), u32(size.z));
    let begin = u32(sqrt((near_t - span.x) / depth) * size.z);
    let prefix = f32(textureDimensions(camera_fog).z);
    var scattered = vec3<f32>(0.0);
    for (var k = begin + first; k < last; k += step) {
        let light = textureSampleLevel(fog_grid, haze_noise_sampler, vec3<f32>(uv, (f32(k) + 0.5) / size.z), 0.0).rgb * 256.0;
        // A slice no handed-over beam reaches scatters nothing, and what it
        // dims behind it the camera prefix below already holds.
        if all(light <= vec3<f32>(0.0)) { continue; }
        let a = f32(k) / size.z;
        let b = f32(k + 1u) / size.z;
        let start = max(mix(span.x, span.y, a * a), near_t);
        let stop = min(mix(span.x, span.y, b * b), end);
        if stop <= start { continue; }
        let tau = haze.depth.z * medium_integral(haze.medium, haze.camera_pos.xyz, ray.dir, start, stop);
        // What reaches the slice's front from the camera (outdoors the air
        // before the grid too), as `integrate_grid` stores it: the same
        // prefix the beams before their handover are dimmed by
        // (`transport_transmittance`).
        let through = textureSampleLevel(camera_fog, haze_noise_sampler, vec3<f32>(uv, (f32(k) + 0.5) / prefix), 0.0).a;
        scattered += through * light * (1.0 - exp(-tau));
    }
    return scattered;
}

// `grid_slices` for this pixel. Sharing, as the beams do (`quad_scatter`),
// a 2x2 quad walks the quad-centre ray up to its nearest hit once, each lane
// a quarter of the slices, and each pixel adds its own ray behind that.
// Neither what the grid holds nor the haze varies across a quad: the light
// is in cells eight pixels wide and the haze's finest wisps (`haze_sim.rs`'s
// cells) are tens of pixels across wherever a camera stands.
fn grid_scatter(frag: vec2<f32>, ray: SceneRay, share: bool) -> vec3<f32> {
    let pixels = vec2<f32>(haze.transport.w, haze.transport.z);
    if !share { return grid_slices(frag / pixels, ray, 0.0, 0u, 1u); }
    var quad_sum = grid_slices(quad_ray.uv, quad_ray, 0.0, quad_j, 4u);
    quad_sum += subgroupShuffleXor(quad_sum, 1u);
    quad_sum += subgroupShuffleXor(quad_sum, 8u);
    var result = quad_interpolate_rgb(quad_sum);
    if ray.hit_dist - quad_hit_min > max(QUAD_GATE_M, quad_hit_min * QUAD_GATE_FRAC) {
        result += grid_slices(frag / pixels, ray, quad_hit_min, 0u, 1u);
    }
    return result;
}

// The compute kernels' output for one pixel: the per-light sum plus the
// far-field grid's share, with linear view depth in alpha. `share` must be
// block-uniform: whether the block shares the grid's walk by quads.
fn native_output(frag: vec2<f32>, ray: SceneRay, lights: vec3<f32>, share: bool) -> vec4<f32> {
    if haze.params.y < 0.001 {
        return vec4<f32>(0.0, 0.0, 0.0, ray.view_depth);
    }
    return vec4<f32>(lights + grid_scatter(frag, ray, share), ray.view_depth);
}

@group(2) @binding(1) var haze_out: texture_storage_2d<rgba16float, write>;

// The fused compute kernel: every light of every pixel in one dispatch, the
// lit-interval cache read and written in place. Lanes past the image edge
// run the light loop with empty spans, so every block exchange sees all 32.
@compute @workgroup_size(HAZE_BLOCK_LANES)
fn compute_haze(@builtin(workgroup_id) group: vec3<u32>,
                @builtin(local_invocation_index) local: u32,
                @builtin(subgroup_invocation_id) sub_lane: u32,
                @builtin(num_subgroups) subgroups: u32) {
    let pixel = block_locate(group.xy, local, sub_lane, subgroups);
    let frag = vec2<f32>(pixel) + 0.5;
    let ray = scene_ray(frag);
    if block_one_subgroup { quad_prepare(frag, ray); }
    var deterministic = vec3<f32>(0.0);
    if haze.params.y >= 0.001 {
        var cursor = native_lights(frag);
        var li = 0u;
        while light_index_next(&cursor, &li) {
            deterministic += beam_scatter_cached(li, ray);
        }
    }
    let share = grid_quad_share();
    if !cache_in_bounds { return; }
    textureStore(haze_out, vec2<i32>(pixel), native_output(frag, ray, deterministic, share));
}
