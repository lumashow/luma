//! Application settings: a string key/value table plus the live effects a
//! write has on the two subsystems that read it.

use crate::dispatch::AppServices;
use crate::error::CommandError;
use crate::settings::{load_settings, AppSettings};
use crate::usage::Event;

pub async fn get_settings(services: &AppServices) -> Result<AppSettings, CommandError> {
    let mut settings = load_settings(&services.db.0).await?;
    settings.usage_armed = services.usage.is_armed();
    Ok(settings)
}

/// Write one setting and apply it immediately.
///
/// Keys are open strings: the rows anything reads are
/// [`crate::settings::key`] and each provider's API-key row, and a key
/// outside them writes a row nothing ever reads. Applying is
/// [`AppServices::apply_persisted_settings`] — the same call a host makes at
/// startup, so a write and a fresh process put the subsystems in the same
/// state.
pub async fn set_setting(
    services: &AppServices,
    key: String,
    value: String,
) -> Result<(), CommandError> {
    crate::settings::write(&services.db.0, &key, &value).await?;
    let on = value == "true";
    match key.as_str() {
        crate::settings::key::USAGE_DATA => services.usage.answered(on).await,
        crate::settings::key::DMX_OUTPUT_ENABLED if on => {
            services.usage.record(Event::output_enabled("dmx"));
        }
        _ => {}
    }
    services.apply_persisted_settings().await
}
