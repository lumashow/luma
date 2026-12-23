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

/// About how a face's light at `q` toward the camera, seen along `ray`,
/// changes from place to place: how it falls off in front of the face, and
/// the haze's phase for light from a little behind the face's middle, where
/// it is smooth up to the face. A voxel holds the light as a share of this.
/// The share changes little from one voxel to the next, however far apart
/// they are, where the light itself is no straight line between them.
fn panel_brick_shape(reach: vec2<f32>, direction: vec3<f32>, q: vec3<f32>, ray: vec3<f32>) -> f32 {
    let h = dot(q, direction);
    let v = q + direction * length(reach);
    let from_face = select(direction, normalize(v), dot(v, v) > 1e-12);
    return haze_phase(-dot(from_face, ray)) / max(dot(reach, reach) + h * h, 1e-6);
}
