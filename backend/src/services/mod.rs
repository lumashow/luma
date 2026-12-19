//! One module per domain, and each one is `pub(crate)` unless something outside
//! the crate genuinely consumes it: the headless binaries (`luma-cli rpc`,
//! `luma-cli record`, `luma-cli render`) and the app host reach past
//! [`crate::dispatch`] for bootstrap and for the types dispatched commands
//! return. Those return types (`GraphDocument`, `GraphEditResult`,
//! `TrackEditResult`) belong in [`crate::models`] — until they move, the seam's
//! wire vocabulary is published out of an implementation module, which is why
//! `graph_documents` and `track_edits` are still `pub`.
//!
//! `groups` is `pub` for the same reason: the app's sheet turns a typed group
//! name into its id through [`groups::GroupNames`] rather than growing a
//! second rule for what a name is.

pub(crate) mod agent_execution;
pub mod artwork;
pub(crate) mod busk_page;
pub mod catalog;
pub mod composable_patterns;
pub mod distribute;
pub(crate) mod drafts;
pub mod fixture_create;
pub mod fixtures;
pub mod graph_scores;
pub mod group_derivation;
pub mod groups;
pub(crate) mod light_model;
pub mod mvr_export;
pub mod mvr_venue;
pub mod patch;
pub(crate) mod perform_set;
pub mod stage_ops;
pub mod tracks;
pub(crate) mod venue_sharing;
pub mod venue_template;
pub mod waveforms;
