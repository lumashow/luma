// One of the crowd (`GpuPerson` in `crowd.rs`), as every crowd shader reads
// them.

// Motions are x: first frame, y: frames, z: 1 mirrored (and, for the limbs',
// which limbs in the bits above), w: the frame now, a float.
struct Person {
    // Feet, and heading.
    place: vec4<f32>,
    dance: vec4<u32>,
    next: vec4<u32>,
    limbs: vec4<u32>,
    // x: how far into `next`, y: how much of `limbs`, z: size, w: frames
    // each length of hair trails the one above it.
    mix: vec4<f32>,
    // x: scale, y: which thing they hold or 0, z: body.
    more: vec4<f32>,
    // Linear, and which pattern is on it (`crowd_cloth.wgsl`).
    colors: array<vec4<f32>, 8>,
    // What the pattern is drawn in, and which of its many it is.
    inks: array<vec4<f32>, 8>,
};
