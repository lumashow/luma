/// The brightest the window's display shows, as a multiple of SDR white,
/// when it shows more than SDR white.
///
/// Rune owns the
/// window's `wgpu::Surface` and does not lend it out, so there is nothing to
/// ask yet, and the stage draws SDR everywhere.
pub fn headroom() -> Option<f32> {
    None
}
