// Where a point in front of a face of cells lies in the face's brick of the
// haze's volume (`panel_volume.rs`): the bake and the march share these, so
// a voxel is read back where it was baked. Voxels sit on the brick's nodes:
// the first slice on the face, the last `depth` metres in front of it, and
// across each slice from one side of its extent to the other.

/// How far across the face, either side of its cone, the brick reaches `h`
/// metres in front of it: the lit cells' half extent, `reach`, opened by
/// `widen` a metre, and never past the light's own reach, `depth`.
fn panel_brick_extent(reach: vec2<f32>, widen: f32, depth: f32, h: f32) -> vec2<f32> {
    return min(reach + vec2<f32>(widen * h), vec2<f32>(depth));
}

// The slices' spacing: even for the first `PANEL_NEAR_SHARE` of the depth,
// growing in proportion past it.
fn panel_brick_growth() -> f32 {
    return log2(1.0 + 1.0 / PANEL_NEAR_SHARE);
}

/// The slice, 0 at the face and 1 at the back, `h` metres in front of a face
/// whose brick is `depth` metres deep.
fn panel_brick_slice(h: f32, depth: f32) -> f32 {
    return log2(1.0 + h / (PANEL_NEAR_SHARE * depth)) / panel_brick_growth();
}

/// How far in front of the face slice `w` lies: `panel_brick_slice` undone.
fn panel_brick_height(w: f32, depth: f32) -> f32 {
    return PANEL_NEAR_SHARE * depth * (exp2(w * panel_brick_growth()) - 1.0);
}

/// The atlas texel at the corner of brick `slot`.
fn panel_brick_corner(slot: u32) -> vec3<f32> {
    return vec3<f32>(
        f32(slot % PANEL_BRICK_COLUMNS) * PANEL_BRICK.x,
        f32(slot / PANEL_BRICK_COLUMNS) * PANEL_BRICK.y,
        0.0,
    );
}
