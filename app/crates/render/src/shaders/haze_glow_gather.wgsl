// The haze's glow gathered at each cell (`haze_glow.rs`): the light the haze
// round it has scattered toward it, past what stands in the way.
//
// Haze that scatters power `S` per cubic metre sends a point `r` away
// `S e^(−σr) / 4πr²` of it per square metre, every way: the fluence. Six
// cones, one along each way of each axis, each a sixth of the sphere, step
// out through shells r..2r. Over a shell a cone takes `S̄ r e^(−σr) / 6`,
// S̄ the shell's mean there: four reads across it, each from the level of the
// grid's averages as wide as its quarter, so each shell costs the same
// however far out.
//
// What stands between the cell and each read blocks it (`glow_occupancy.rs`):
// the mean of two ways there along the axes, one that turns at the far end
// and one at the near. A wall between the two ends stops both. The way starts
// at the cell's own middle, so a surface does not shadow the light on its own
// open side.
//
// A read near a wall narrows toward the space it is in, or it would take in
// the light behind the wall: a dark street, the lit room along it. It narrows
// to half at most: four reads narrower than that miss beams between them.
// The darker of the two counts, since a wall only takes light away.

struct Params {
    // xyz: the grid's low corner; w: mean extinction σ (1/m).
    min: vec4<f32>,
    // xyz: the grid's high corner; w: levels.
    max: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var cells: texture_3d<f32>;
@group(0) @binding(2) var cells_sampler: sampler;
// xyz: the optical depth along each axis from the grid's low side; w: cells
// to the nearest wall.
@group(0) @binding(3) var walls: texture_3d<f32>;
@group(0) @binding(4) var fluence: texture_storage_3d<rgba16float, write>;

fn walls_at(at: vec3<f32>) -> vec4<f32> {
    return textureSampleLevel(walls, cells_sampler, at, 0.0);
}

fn unit(axis: u32) -> vec3<f32> {
    return vec3<f32>(vec3<u32>(vec3<bool>(axis == 0u, axis == 1u, axis == 2u)));
}

@compute @workgroup_size(4, 4, 4)
fn gather(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(cells);
    if any(id >= size) {
        return;
    }
    let extent = params.max.xyz - params.min.xyz;
    let cell = extent / vec3<f32>(size);
    let sigma = params.min.w;
    let levels = u32(params.max.w);
    let here = (vec3<f32>(id) + 0.5) / vec3<f32>(size);
    // How open the way to the cell before and after this one is, along each
    // axis. Past the grid's end there is no cell to be open to.
    let stands = textureLoad(walls, vec3<i32>(id), 0).xyz;
    var before = vec3<f32>(0.0);
    var after = vec3<f32>(0.0);
    for (var axis = 0u; axis < 3u; axis += 1u) {
        var next = id;
        next[axis] += 1u;
        if next[axis] < size[axis] {
            after[axis] = exp(stands[axis] - textureLoad(walls, vec3<i32>(next), 0)[axis]);
        }
        if id[axis] > 0u {
            var last = id;
            last[axis] -= 1u;
            before[axis] = exp(textureLoad(walls, vec3<i32>(last), 0)[axis] - stands[axis]);
        }
    }
    // The cell itself: a ball half a cell wide round its middle, its haze
    // taken over the open cells round it too, weighted 1 2 1 along each axis
    // by eight reads between cells, so a narrow beam's cells read as one
    // smooth line rather than a string of cell-shaped lumps.
    var own = vec3<f32>(0.0);
    for (var i = 0u; i < 8u; i += 1u) {
        let high = vec3<bool>((i & 1u) != 0u, (i & 2u) != 0u, (i & 4u) != 0u);
        let corner = 0.5 * select(-before, after, high);
        own += textureSampleLevel(cells, cells_sampler, here + corner / vec3<f32>(size), 0.0).rgb;
    }
    var light = own * 0.125 * 0.5 * (cell.x + cell.y + cell.z) / 3.0;
    for (var cone = 0u; cone < 6u; cone += 1u) {
        let axis = cone / 2u;
        let u = (axis + 1u) % 3u;
        let v = (axis + 2u) % 3u;
        let back = (cone & 1u) == 1u;
        let way = unit(axis) * select(1.0, -1.0, back) / vec3<f32>(size);
        // The first shell is the next cell.
        let next = textureSampleLevel(cells, cells_sampler, here + way, 0.0).rgb;
        let r0 = 0.5 * cell[axis];
        light += next * r0 * exp(-sigma * 1.5 * r0) * select(after, before, back)[axis] / 6.0;
        // How deep the shell is, and how wide each read of it, in cells.
        var wide = 1.0;
        for (var level = 1u; level < levels; level += 1u) {
            let ahead = here + way * 1.5 * wide;
            // Past the grid there is no haze to glow.
            if any(ahead < vec3<f32>(0.0)) || any(ahead > vec3<f32>(1.0)) {
                break;
            }
            let across = 0.6 * wide * unit(u) / vec3<f32>(size);
            let up = 0.6 * wide * unit(v) / vec3<f32>(size);
            // The turns of the two ways: at the far end aside, at the near
            // end above.
            let turn = walls_at(ahead);
            let aside = array<vec4<f32>, 2>(walls_at(ahead + across), walls_at(ahead - across));
            let above = array<vec4<f32>, 2>(walls_at(here + up), walls_at(here - up));
            let out = abs(turn[axis] - stands[axis]);
            var scattered = vec3<f32>(0.0);
            for (var i = 0u; i < 4u; i += 1u) {
                let a = i & 1u;
                let b = i >> 1u;
                let off = select(across, -across, a == 1u) + select(up, -up, b == 1u);
                let at = ahead + off;
                if any(at < vec3<f32>(0.0)) || any(at > vec3<f32>(1.0)) {
                    continue;
                }
                let there = walls_at(at);
                let side = walls_at(here + off);
                let far = out + abs(aside[a][u] - turn[u]) + abs(there[v] - aside[a][v]);
                let near = abs(above[b][v] - stands[v])
                    + abs(side[u] - above[b][u])
                    + abs(there[axis] - side[axis]);
                let through = 0.5 * (exp(-far) + exp(-near));
                if through < 1e-3 {
                    continue;
                }
                var read = textureSampleLevel(cells, cells_sampler, at, log2(wide)).rgb;
                let width = max(1.4 * there.w, max(0.5 * wide, 1.0));
                if width < wide {
                    read = min(read, textureSampleLevel(cells, cells_sampler, at, log2(width)).rgb);
                }
                scattered += read * through;
            }
            let r = wide * cell[axis];
            light += 0.25 * scattered * r * exp(-sigma * 1.5 * r) / 6.0;
            wide *= 2.0;
        }
    }
    // Alpha: whether every way out of the cell is open.
    let clear = min(min(before, after), min(before.yzx, after.yzx));
    textureStore(fluence, vec3<i32>(id), vec4<f32>(light, min(clear.x, min(clear.y, clear.z))));
    textureStore(fluence, vec3<i32>(id + vec3<u32>(0u, 0u, size.z)), vec4<f32>(before, 0.0));
}
