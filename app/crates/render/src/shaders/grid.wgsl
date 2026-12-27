// What is painted on the floor for whoever is building: the grid and the
// downstage arrow, on one quad over it. Appended to `overlay.wgsl`, so a
// marking looks the same whatever the lights and the exposure do, and no
// light meter reads it.

const CELL_SIZE: f32 = 0.5;
const SECTION_SIZE: f32 = 3.0;
const FADE_DISTANCE: f32 = 50.0;
const FADE_STRENGTH: f32 = 2.0;

// Downstage compass: an arrow on the floor pointing at the house (world −y),
// drawn analytically like the grid lines so it needs no mesh and fades with
// them. Painted by `fs_compass` below, on its own draw of the same quad, so
// `RenderSettings::show_gizmos` can withhold it without taking the grid.
// Sized and placed to survive both foreshortening from standing views and a
// stage parked over the origin: it starts 8 m out on the open house floor.
const ARROW_SHAFT_START_Y: f32 = -8.0;
const ARROW_SHAFT_END_Y: f32 = -13.5;
const ARROW_TIP_Y: f32 = -16.0;
const ARROW_SHAFT_HALF_WIDTH: f32 = 0.3;
const ARROW_HEAD_HALF_WIDTH: f32 = 1.5;
const ARROW_STROKE_HALF_WIDTH: f32 = 0.01;

fn arrow_mask(world_coord: vec2<f32>) -> f32 {
    // House = world +y (facade +v, through the data mirror — see coords.rs).
    // Mirror y for direction and fold x onto the outline's symmetric right half.
    let coord = vec2<f32>(abs(world_coord.x), -world_coord.y);
    // Intersect straight edge half-planes for sharp, mitered corners. The shaft
    // overlaps the head's base half-plane, leaving no internal seam to stroke.
    let shaft = min(ARROW_SHAFT_HALF_WIDTH - coord.x, ARROW_SHAFT_START_Y - coord.y);
    let base = ARROW_SHAFT_END_Y - coord.y;
    let slope = ARROW_HEAD_HALF_WIDTH / (ARROW_SHAFT_END_Y - ARROW_TIP_Y);
    let sides = (slope * (coord.y - ARROW_TIP_Y) - coord.x) / sqrt(1.0 + slope * slope);
    let distance = min(max(shaft, base), sides);
    let fw = max(fwidth(distance) * 0.5, 0.00001);
    // Preserve the coverage of a fine stroke even when it is narrower than a pixel.
    return smoothstep(-fw, fw, distance + ARROW_STROKE_HALF_WIDTH)
        - smoothstep(-fw, fw, distance - ARROW_STROKE_HALF_WIDTH);
}

fn grid_line(coord: vec2<f32>, size: f32, thickness: f32) -> f32 {
    let scaled = coord / size;
    let fw = fwidth(scaled);
    let grid = abs(fract(scaled - 0.5) - 0.5);
    let line = smoothstep(fw * (thickness + 0.5), fw * 0.5, grid);
    return max(line.x, line.y);
}

@fragment
fn fs_grid(in: VsOut) -> @location(0) vec4<f32> {
    let coord = in.world.xy;
    let away = 1.0 / in.clip.w;
    let fade = pow(1.0 - smoothstep(FADE_DISTANCE * 0.3, FADE_DISTANCE, away), FADE_STRENGTH);
    let minor = grid_line(coord, CELL_SIZE, 0.25);
    let major = grid_line(coord, SECTION_SIZE, 0.25);
    let color = instances[in.instance].color;
    return painted(color.rgb, max(minor * 0.25, major) * fade * color.a);
}

@fragment
fn fs_compass(in: VsOut) -> @location(0) vec4<f32> {
    // The compass is exempt from the grid's short fade: it must read from a
    // camera framing the whole rig, which stands well past FADE_DISTANCE.
    let fade = 1.0 - smoothstep(FADE_DISTANCE * 2.0, FADE_DISTANCE * 4.0, 1.0 / in.clip.w);
    let color = instances[in.instance].color;
    return painted(color.rgb, arrow_mask(in.world.xy) * fade * color.a);
}
