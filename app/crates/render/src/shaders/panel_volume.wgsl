// The haze's light from each face of cells, baked for this frame's camera
// (`panel_volume.rs`): at each voxel of a face's brick, what the haze there
// scatters toward the camera per unit of haze, `panel_scatter` along the ray
// from the camera, tapered by the range, as it arrives: shadowed by the
// stage, where the march draws shadows, and dimmed by the haze it came
// through. Appended to `beam_transport.wgsl`.

// The light each brick is for, by the brick's place in the atlas.
@group(2) @binding(0) var<storage, read> bricks: array<u32>;
@group(2) @binding(1) var panel_volume_out: texture_storage_3d<rgba16float, write>;

// Where in front of the face `voxel` lies, from the cone's position; it may
// lie between voxels.
fn brick_point(view: PanelBrickView, direction: vec3<f32>, voxel: vec3<f32>) -> vec3<f32> {
    // The face itself sends nothing in front of it (`panel_lit`): the first
    // slice takes the light just off it.
    let h = max(panel_brick_height(voxel.z / (PANEL_BRICK.z - 1.0), view.depth, view.near), 0.01 * view.near);
    let across = voxel.xy / (PANEL_BRICK.xy - 1.0) * 2.0 - 1.0;
    let at = across * panel_brick_extent(view.reach, view.widen, view.depth, h);
    return view.right * at.x + view.up * at.y + direction * h;
}

// How much of a voxel the stage leaves lit: four points spread over it, two
// deep along each of its axes.
fn brick_visibility(li: u32, view: PanelBrickView, voxel: vec3<f32>) -> f32 {
    if haze.shadow.x <= 0.0 || (light_rest[li].shadow_slot < 0.0 && haze.shadow.z <= 0.0) { return 1.0; }
    let spread = array<vec3<f32>, 4>(
        vec3<f32>(0.25, 0.25, 0.25), vec3<f32>(0.25, -0.25, -0.25),
        vec3<f32>(-0.25, 0.25, -0.25), vec3<f32>(-0.25, -0.25, 0.25),
    );
    var lit = 0.0;
    for (var i = 0u; i < 4u; i += 1u) {
        let q = brick_point(view, light_rest[li].direction, voxel + spread[i]);
        lit += 0.25 * fixture_shadow_visibility(light_core[li].position + q, li);
    }
    return lit;
}

@compute @workgroup_size(4, 4, 4)
fn bake_panels(@builtin(global_invocation_id) id: vec3<u32>) {
    let layers = u32(PANEL_BRICK.z);
    let li = bricks[id.z / layers];
    let voxel = vec3<u32>(id.xy, id.z % layers);
    let core = light_core[li];
    let rest = light_rest[li];
    let view = panel_brick_view(li);
    let q = brick_point(view, rest.direction, vec3<f32>(voxel));
    let world = core.position + q;
    let to_world = world - haze.camera_pos.xyz;
    let ray = select(rest.direction, normalize(to_world), dot(to_world, to_world) > 1e-12);
    let distance = length(q);
    var arrives = beam_range_falloff(distance, core.range);
    if GRID_FOG {
        arrives *= exp(-light_optical_depth(li, world)) * brick_visibility(li, view, vec3<f32>(voxel));
    } else {
        arrives *= exp(-haze.depth.z * distance);
    }
    let light = panel_tint(panel_scatter(rest.panel, rest.direction, rest.cos_beam, rest.cos_field, q, ray));
    // Clamp below f16 max (65504): dividing bright near-face cells by a small
    // `panel_brick_shape` can overflow `rgba16float` to +inf, which poisons the
    // bloom pyramid and turns the whole frame white.
    let shape = max(panel_brick_shape(view.reach, rest.direction, q, ray), 1e-12);
    let stored = clamp(light * (arrives / shape), vec3<f32>(0.0), vec3<f32>(65000.0));
    textureStore(
        panel_volume_out,
        vec3<i32>(view.corner) + vec3<i32>(voxel),
        vec4<f32>(stored, 0.0),
    );
}
