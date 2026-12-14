//! This is the only place that knows which launcher a platform gets. macOS gets
//! the Seatbelt profile in [`macos`]; other platforms still fall back to the
//! developer passthrough, because the Linux (Landlock) and Windows sandboxes
//! are not built yet.

#[cfg(target_os = "macos")]
pub mod macos;

use crate::agent_execution::worker_launcher::{PassthroughLauncher, WorkerLauncher};

/// The one spelling of the escape hatch that skips the sandbox. This module
/// owns the policy. Only macOS debug builds read it; other platforms run the
/// passthrough in every build.
pub const UNSANDBOXED_VAR: &str = "LUMA_UNSANDBOXED_PYTHON";

/// Returning `Err` is a hard stop for the Python tool — never a warn-and-
/// continue, and never a silent downgrade to the passthrough.
pub fn default_launcher() -> Result<Box<dyn WorkerLauncher>, String> {
    #[cfg(target_os = "macos")]
    {
        if cfg!(debug_assertions) && std::env::var(UNSANDBOXED_VAR).as_deref() == Ok("1") {
            log::warn!(
                "[agent-exec] {UNSANDBOXED_VAR}=1: running agent Python WITHOUT a sandbox. \
                 Agent code can read your home directory, your Luma databases and any \
                 credential this process can see. Debug builds only."
            );
            return Ok(Box::new(PassthroughLauncher::new()));
        }
        Ok(Box::new(macos::SeatbeltLauncher::new()?))
    }
    #[cfg(not(target_os = "macos"))]
    Ok(Box::new(PassthroughLauncher::new()))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn macos_gets_the_seatbelt_launcher_by_default() {
        // If the override were set, every sandboxed acceptance test in this
        // crate would silently be testing nothing.
        assert!(std::env::var(UNSANDBOXED_VAR).is_err());
        assert_eq!(default_launcher().unwrap().name(), "seatbelt");
    }
}
