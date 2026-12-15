//! PostHog analytics: one client per process, built once at startup by
//! [`init`] and reached everywhere else through [`capture`].
//!
//! The app has no async runtime of its own on the main thread, so the SDK's
//! async client lives on a small dedicated tokio runtime owned by this module.
//! The client is the SDK's process-global one (`posthog::init_global`), which
//! is what lets the SDK's panic hook report uncaught panics as `$exception`
//! events. Capture through [`capture`]: it is fire-and-forget and safe to call
//! from any thread.

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use posthog::{ClientOptionsBuilder, ErrorTrackingOptionsBuilder, Event};
use tokio::runtime::{Builder, Runtime};

pub(crate) const DEFAULT_HOST: &str = "https://us.i.posthog.com";

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// Read a setting from the environment at run time, falling back to the value
/// baked in at compile time (release builds have no environment to read).
pub(crate) fn setting(runtime: Option<String>, baked: Option<&'static str>) -> Option<String> {
    runtime
        .or_else(|| baked.map(str::to_owned))
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// Build the process-wide PostHog client. A missing token never breaks the
/// app: the client is simply not built and [`capture`] does nothing.
pub fn init() {
    let token = setting(
        std::env::var("POSTHOG_PROJECT_TOKEN").ok(),
        option_env!("POSTHOG_PROJECT_TOKEN"),
    );
    let host = setting(
        std::env::var("POSTHOG_HOST").ok(),
        option_env!("POSTHOG_HOST"),
    )
    .unwrap_or_else(|| DEFAULT_HOST.to_owned());

    let Some(token) = token else {
        if cfg!(debug_assertions) {
            log::error!(
                "POSTHOG_PROJECT_TOKEN variable required by PostHog is missing or un-configured, this causes events to be silently missed. This error stops appearing once POSTHOG_PROJECT_TOKEN is configured"
            );
        }
        return;
    };

    let runtime = match Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("posthog")
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            log::warn!("PostHog disabled, could not start its runtime: {error}");
            return;
        }
    };
    // Uncaught panics are the app's uncaught errors: `capture_panics` makes
    // the SDK install a process-wide panic hook that reports each one as an
    // `$exception` event (the previously installed hook still runs).
    let options = ErrorTrackingOptionsBuilder::default()
        .capture_panics(true)
        .build()
        .map_err(|error| error.to_string())
        .and_then(|error_tracking| {
            ClientOptionsBuilder::default()
                .api_key(token)
                .host(host)
                .error_tracking(error_tracking)
                .build()
                .map_err(|error| error.to_string())
        });
    let options = match options {
        Ok(options) => options,
        Err(error) => {
            log::warn!("PostHog disabled, invalid options: {error}");
            return;
        }
    };
    if let Err(error) = runtime.block_on(posthog::init_global(options)) {
        log::warn!("PostHog disabled, could not start: {error}");
        return;
    }
    let _ = RUNTIME.set(runtime);
}

/// Queue an event on the shared PostHog client. A no-op when PostHog is not
/// configured; never blocks and never fails the caller.
pub fn capture(event: Event) {
    posthog::capture(event);
}

/// The signed-in account's stable id (the library's principal, a Supabase
/// user uuid), or `None` while nobody is signed in. Set by [`identify`], cleared
/// by [`reset`].
static USER: Mutex<Option<String>> = Mutex::new(None);

/// Who the app is acting for right now: the distinct id every capture made on
/// the user's behalf (events and exceptions alike) must carry.
pub fn distinct_id() -> Option<String> {
    USER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// A new event attributed to the signed-in user, or `None` when nobody is
/// signed in. Build every user-attributed event with this rather than looking
/// the id up again.
pub fn event(name: &str) -> Option<Event> {
    distinct_id().map(|id| Event::new(name, &id))
}

/// Capture a user action under the signed-in user's id, with properties that
/// vary per call. A no-op while nobody is signed in. Properties must never
/// carry personal information.
pub fn track(name: &str, properties: &[(&str, serde_json::Value)]) {
    let Some(mut event) = event(name) else {
        return;
    };
    for (key, value) in properties {
        let _ = event.insert_prop(*key, value.clone());
    }
    capture(event);
}

/// The user became known (launch with a stored session, refresh, or sign-in).
/// The Rust SDK has no `identify`, so the person's properties go out as `$set`
/// on a `$identify` event under the stable id. The email is a person property
/// only, never part of an event's properties or the distinct id. Repeats for
/// the same user are ignored, so this is safe to call on every `SignedIn`.
pub fn identify(user_id: &str, email: Option<&str>) {
    if user_id.is_empty() {
        return;
    }
    {
        let mut current = USER.lock().unwrap_or_else(|e| e.into_inner());
        if current.as_deref() == Some(user_id) {
            return;
        }
        *current = Some(user_id.to_owned());
    }
    let mut properties = serde_json::Map::new();
    if let Some(email) = email.filter(|email| !email.is_empty()) {
        properties.insert("email".to_owned(), serde_json::Value::from(email));
    }
    let mut event = Event::new("$identify", user_id);
    let _ = event.insert_prop("$set", serde_json::Value::Object(properties));
    capture(event);
}

/// The user signed out or their session ended: nothing reported from here on
/// is attributed to them until the next [`identify`].
pub fn reset() {
    *USER.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Deliver queued events and stop the client's worker. Call once before the
/// process exits; it waits briefly and never fails the caller.
pub fn shutdown() {
    let Some(runtime) = RUNTIME.get() else {
        return;
    };
    let _ = runtime.block_on(tokio::time::timeout(Duration::from_secs(3), async {
        posthog::flush().await;
        posthog::shutdown().await;
    }));
}
