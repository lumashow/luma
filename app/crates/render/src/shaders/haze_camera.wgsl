// How much light from each depth along a view ray reaches the camera through
// the haze: `fog_grid.rs`'s camera volume, read by every beam, by the grid's
// walk and by the surfaces. One workgroup a column and one lane a slice: each
// takes its slice's optical depth, then they add theirs up front to back.
// Appended to `beam_transport.wgsl`.
@group(2) @binding(0) var camera_fog_out: texture_storage_3d<rgba16float, write>;
var<workgroup> camera_depths: array<f32, CAMERA_SLICES>;

@compute @workgroup_size(CAMERA_SLICES)
fn camera_prefix(@builtin(workgroup_id) column: vec3<u32>,
                 @builtin(local_invocation_index) z: u32) {
    let size = vec2<f32>(textureDimensions(camera_fog_out).xy);
    let ray_dir = view_direction((vec2<f32>(column.xy) + 0.5) / size);
    let span = medium_lighting_span(haze.medium, haze.camera_pos.xyz, ray_dir, haze.shadow.w);
    let edges = vec2<f32>(f32(z), f32(z + 1u)) / f32(CAMERA_SLICES);
    let slice = mix(vec2<f32>(span.x), vec2<f32>(span.y), edges * edges);
    var density = 0.0;
    for (var tap = 0u; tap < 4u; tap += 1u) {
        let t = mix(slice.x, slice.y, (f32(tap) + 0.5) * 0.25);
        density += 0.25 * haze_density_at(haze.camera_pos.xyz + ray_dir * t);
    }
    var depth = haze.depth.z * density * (slice.y - slice.x);
    if z == 0u {
        // Outdoors, extinction begins at the camera, before the lit span:
        // that boundary schedules work, it is not where the air starts.
        var before = 0.0;
        if haze.medium.max.w > 0.0 {
            before = medium_optical_depth(haze.medium, haze.camera_pos.xyz, ray_dir, span.x);
        }
        textureStore(camera_fog_out, vec3<i32>(vec3<u32>(column.xy, 0u)), vec4<f32>(0.0, 0.0, 0.0, exp(-before)));
        depth += before;
    }
    camera_depths[z] = depth;
    workgroupBarrier();
    for (var stride = 1u; stride < CAMERA_SLICES; stride *= 2u) {
        var nearer = 0.0;
        if z >= stride { nearer = camera_depths[z - stride]; }
        workgroupBarrier();
        camera_depths[z] += nearer;
        workgroupBarrier();
    }
    textureStore(camera_fog_out, vec3<i32>(vec3<u32>(column.xy, z + 1u)), vec4<f32>(0.0, 0.0, 0.0, exp(-camera_depths[z])));
}
