//! The only place that knows how to make the application's SQLx pool and the
//! SDK's rusqlite pool agree — update hooks so the SDK sees SQLx writes,
//! blocking actor tasks so the SDK's synchronous calls cannot stall the app
//! runtime, and upload completion inside the caller's transaction.

pub mod powersync;
