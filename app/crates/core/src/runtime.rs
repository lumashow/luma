//! ui-base's: one thread-local for the app and its ui crates, so a knob the
//! host installs reaches motion in ui-float as well as the library here.
pub use luma_ui_base::runtime::Runtime;
