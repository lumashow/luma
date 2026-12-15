pub const SUPABASE_URL: &str = "https://smuuycypmsutwrkpctws.supabase.co";
/// The anon key Supabase wants in `apikey`.
pub const SUPABASE_ANON_KEY: &str = "sb_publishable_V8JRQkGliRYDAiGghjUrmQ_w8fpfjRb";

/// The PowerSync Cloud instance URL, e.g. `https://<id>.powersync.journeyapps.com`.
///
/// The operator fills this in after creating the instance and pointing it at
/// the Supabase Postgres. Empty means cloud sync stays off.
const POWERSYNC_URL: &str = "https://6aa483d7a77ca1231d276892.powersync.journeyapps.com";

#[must_use]
pub fn powersync_url() -> String {
    POWERSYNC_URL.to_owned()
}

/// Where uploads go. Supabase exposes PostgREST under `/rest/v1`, so this is
/// derived rather than configured — a second constant could only ever disagree
/// with `SUPABASE_URL`.
#[must_use]
pub fn postgrest_url() -> String {
    format!("{}/rest/v1", SUPABASE_URL.trim_end_matches('/'))
}

/// The PostHog project anonymous usage data goes to ([`crate::usage`]). A
/// project key is public: it can only add events. Empty means nothing is
/// ever sent, whatever the switch says.
pub const POSTHOG_KEY: &str = "phc_qEEcr9an7VZUSoxTjWqPAdUnF6wDNyYzWc98nXCxdrVV";
pub const POSTHOG_HOST: &str = "https://us.i.posthog.com";
