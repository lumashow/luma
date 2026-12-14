//! The TTFs are rsms/inter v4.1. Shipping the Medium and SemiBold
//! faces draws them on every machine.

use rune::{Family, TextStyle};

pub const FILES: &[&[u8]] = &[
    include_bytes!("../../../../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../../../../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../../../../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../../../../assets/fonts/Inter-Bold.ttf"),
];

pub const FAMILIES: (&str, &str) = ("Inter", "ui-monospace");

pub const FAMILY: Family = Family::Sans;

/// The stack a missing family falls back through: the first one installed is
/// drawn.
macro_rules! fallback_stack {
    () => {
        "Lilex, IBM Plex Sans, Helvetica, Segoe UI, Ubuntu, Adwaita Sans, Cantarell, Noto Sans, \
         DejaVu Sans, Arial"
    };
}

/// Menlo by name, because SF Mono cannot be asked for. Where Menlo is
/// missing, the first of `fallback_stack` installed: Ubuntu on the reference
/// machine, Segoe UI on Windows. Readouts keep that face.
pub const MONO: Family = Family::Named(concat!("Menlo, ", fallback_stack!()));

/// Markdown code names a monospace that each platform has, so code stays
/// monospaced where readouts do not.
#[cfg(target_os = "macos")]
pub const CODE: Family = Family::Named(concat!("Menlo, ", fallback_stack!()));
#[cfg(target_os = "windows")]
pub const CODE: Family = Family::Named(concat!("Consolas, ", fallback_stack!()));
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub const CODE: Family = Family::Named(concat!("DejaVu Sans Mono, ", fallback_stack!()));

pub const REGULAR: f32 = 400.0;
pub const MEDIUM: f32 = 500.0;
pub const SEMIBOLD: f32 = 600.0;
pub const BOLD: f32 = 700.0;

/// The golden ratio times the text size. Rune's default is 1.25, which would
/// make every line of text in the app 22% shorter.
pub const LINE_HEIGHT: f32 = std::f32::consts::GOLDEN_RATIO;

/// `size` is already through [`crate::rpx`].
pub fn sans(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(size * LINE_HEIGHT)
}

pub fn mono(size: f32, weight: f32) -> TextStyle {
    sans(size, weight).family(MONO)
}

pub fn code(size: f32, weight: f32) -> TextStyle {
    sans(size, weight).family(CODE)
}
