// The ground a crowd stands on, in square cells: `CrowdGround` in `crowd.rs`.
struct CrowdGround {
    corner: vec2<f32>,
    // World Z.
    height: f32,
    // Cells a metre; zero with no crowd.
    per_metre: f32,
};
// Cells along each side, and steps to a W/m2 in what they hold.
const CROWD_CELLS: u32 = 64u;
const CROWD_SENT_STEPS: f32 = 256.0;
