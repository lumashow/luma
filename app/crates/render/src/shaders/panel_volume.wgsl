// The haze's light from each face of cells, baked for this frame's camera
// (`panel_volume.rs`): at each voxel of a face's brick, what the haze there
// scatters toward the camera per unit of haze, `panel_scatter` along the
// ray from the camera, tinted as the march tints it (`panel_tint`) and
// tapered by the range and by the shared grid's share as the march tapers
// it. Appended to `fixture_light.wgsl`, the haze's phase, the fog grid's and
// `panel_volume.rs`'s preludes and `panel.wgsl`.

struct PanelVolumeUniform {
    // xyz: the camera, w: the white leak.
    camera: vec4<f32>,
};

// `panel_volume::Brick`.
struct PanelBrick {
    position: vec3<f32>,
    depth: f32,
    direction: vec3<f32>,
    panel: f32,
    cos_beam: f32,
    cos_field: f32,
    range: f32,
    handover: f32,
    tangent: f32,
    slot: f32,
    pad: vec2<f32>,
};

@group(0) @binding(0) var<uniform> volume: PanelVolumeUniform;
@group(0) @binding(1) var<storage, read> bricks: array<PanelBrick>;
@group(0) @binding(2) var<storage, read> panel_data: array<vec4<f32>>;
@group(0) @binding(3) var panel_volume_out: texture_storage_3d<rgba16float, write>;

@compute @workgroup_size(4, 4, 4)
fn bake_panels(@builtin(global_invocation_id) id: vec3<u32>) {
    let layers = u32(PANEL_BRICK.z);
    let brick = bricks[id.z / layers];
    let voxel = vec3<u32>(id.xy, id.z % layers);
    let start = u32(brick.panel);
    let right = panel_data[start].xyz;
    let up = cross(brick.direction, right);
    let reach = panel_data[start + 2u].zw;
    // The face itself sends nothing in front of it (`panel_lit`): the first
    // slice takes the light just off it.
    let h = max(panel_brick_height(f32(voxel.z) / (PANEL_BRICK.z - 1.0), brick.depth), 1e-4 * brick.depth);
    let across = vec2<f32>(voxel.xy) / (PANEL_BRICK.xy - 1.0) * 2.0 - 1.0;
    let at = across * panel_brick_extent(reach, brick.tangent * PANEL_WIDEN, brick.depth, h);
    let q = right * at.x + up * at.y + brick.direction * h;
    let toward = brick.position + q - volume.camera.xyz;
    let ray = toward / max(length(toward), 1e-6);
    let light = panel_scatter(brick.panel, brick.direction, brick.cos_beam, brick.cos_field, q, ray);
    let distance = length(q);
    let taper = beam_range_falloff(distance, brick.range)
        * (1.0 - smoothstep(brick.handover, brick.handover * FOG_HANDOVER_BAND, distance));
    let tint = mix(light.rgb, vec3<f32>(light.a), volume.camera.w);
    textureStore(
        panel_volume_out,
        vec3<i32>(panel_brick_corner(u32(brick.slot))) + vec3<i32>(voxel),
        vec4<f32>(tint * (taper / panel_brick_shape(reach, brick.direction, q, ray)), 0.0),
    );
}
