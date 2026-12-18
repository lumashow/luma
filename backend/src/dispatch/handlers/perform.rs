//! Live follow: decks playing in DJ software drive the matching scores. The
//! session itself lives in `crate::perform`; these are its controls.

use crate::database::local::perform_set as db;
use crate::database::local::venue_access::{Read, VenueAccess, VenueResource};
use crate::dispatch::AppServices;
use crate::error::CommandError;
use crate::models::beat_grid::BeatGrid;
use crate::models::perform::{
    LightStyle, PerformLayout, PerformPattern, PerformSource, PerformState,
};
use crate::models::waveforms::WaveformSignal;
use crate::services::busk_page;
use crate::services::perform_set::PerformSet;

/// Follow `source`'s decks with `venue_id`'s scores, replacing whatever was
/// being followed.
pub async fn perform_start(
    services: &AppServices,
    venue_id: String,
    source: PerformSource,
) -> Result<(), CommandError> {
    Ok(services.perform.start(venue_id, source).await?)
}

/// Stop following and clear every deck's lights. Idempotent.
pub async fn perform_stop(services: &AppServices) -> Result<(), CommandError> {
    services.perform.stop().await;
    Ok(())
}

/// Live's page closed: stop following and take the Perform set off the
/// engine. Idempotent.
pub async fn perform_leave(services: &AppServices) -> Result<(), CommandError> {
    services.perform.leave().await;
    Ok(())
}

/// The source, its decks and their matches, positions extrapolated to now.
pub async fn perform_state(services: &AppServices) -> Result<PerformState, CommandError> {
    Ok(services.perform.state())
}

/// The filtered bands of the song with audio `hash` on a deck, for its GPU
/// waveform. Typed native dispatch, like a library track's.
pub async fn perform_media_signal(
    services: &AppServices,
    hash: String,
) -> Result<WaveformSignal, CommandError> {
    let media = deck_media(services, &hash)?;
    Ok(crate::services::waveforms::file_waveform_signal(media.audio.clone()).await?)
}

/// The beat grid the player keeps for the song with audio `hash` on a deck.
pub async fn perform_media_beats(
    services: &AppServices,
    hash: String,
) -> Result<Option<BeatGrid>, CommandError> {
    Ok(deck_media(services, &hash)?.beats.clone())
}

fn deck_media(
    services: &AppServices,
    hash: &str,
) -> Result<std::sync::Arc<crate::perform::deck_media::DeckMedia>, CommandError> {
    services
        .perform
        .deck_media(hash)
        .ok_or_else(|| CommandError::Internal("That song is no longer on a deck".into()))
}

/// Shift every deck's lights `latency_ms` earlier (negative: later), within
/// ±1 s, to cover the DJ software's and the source's output latency.
pub async fn perform_set_latency(
    services: &AppServices,
    latency_ms: f32,
) -> Result<(), CommandError> {
    services.perform.set_latency(latency_ms);
    Ok(())
}

/// Make Live's light from audio with light model `model`.
pub async fn perform_light_model(
    services: &AppServices,
    model: String,
) -> Result<(), CommandError> {
    services
        .perform
        .choose_light_model(&model)
        .map_err(CommandError::Invalid)
}

/// Make Live's light from audio in `style`, or as the model would: at once,
/// from each deck's next bar on.
pub async fn perform_light_style(
    services: &AppServices,
    style: Option<LightStyle>,
) -> Result<(), CommandError> {
    services.perform.style_light(style);
    Ok(())
}

pub async fn list_perform_patterns(
    services: &AppServices,
    venue_id: String,
) -> Result<Vec<PerformPattern>, CommandError> {
    let mut access =
        VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue_id)).await?;
    Ok(db::list(&mut access).await?)
}

/// Store a Perform pattern, new or changed, under the id the caller gave it.
/// It must pass the same checks a score's pattern does.
pub async fn save_perform_pattern(
    services: &AppServices,
    venue_id: String,
    pattern: PerformPattern,
) -> Result<PerformPattern, CommandError> {
    PerformSet::new(&services.db.0, &services.perform, &venue_id)
        .change(|set| {
            let pattern = PerformPattern {
                venue_id: venue_id.clone(),
                ..pattern
            };
            set.put(pattern.clone());
            Ok(pattern)
        })
        .await
}

pub async fn delete_perform_pattern(
    services: &AppServices,
    venue_id: String,
    pattern_id: String,
) -> Result<(), CommandError> {
    PerformSet::new(&services.db.0, &services.perform, &venue_id)
        .change(|set| set.remove(&pattern_id).map(drop))
        .await
}

pub async fn get_perform_layout(
    services: &AppServices,
    venue_id: String,
) -> Result<Option<PerformLayout>, CommandError> {
    let mut access =
        VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue_id)).await?;
    Ok(db::layout(&mut access).await?)
}

/// Replace the venue's Perform layout. Every cell must fit its page, over
/// no other.
pub async fn save_perform_layout(
    services: &AppServices,
    venue_id: String,
    layout: PerformLayout,
) -> Result<(), CommandError> {
    PerformSet::new(&services.db.0, &services.perform, &venue_id)
        .change(|set| {
            set.layout = layout;
            Ok(())
        })
        .await
}

/// Add a busk page made from the venue's rig, and its patterns, beside
/// what the set has. Answers the page's id.
pub async fn perform_add_busk_page(
    services: &AppServices,
    venue_id: String,
) -> Result<String, CommandError> {
    let rig = busk_page::read_rig(&services.db.0, &services.resources_root, &venue_id).await?;
    PerformSet::new(&services.db.0, &services.perform, &venue_id)
        .change(|set| Ok(busk_page::add(set, &rig)))
        .await
}

/// Open the venue's Perform set: compile every pattern of it, to play as
/// its controls (`controls::perform`: each pattern's level, its graph's
/// fader and button nodes, its pad among them, `perform_master`) say.
pub async fn perform_open_set(
    services: &AppServices,
    venue_id: String,
) -> Result<(), CommandError> {
    Ok(services.perform.open_set(venue_id).await?)
}

/// Set control `name` of the open Perform set's venue to `value`, 0–1, as
/// its faders do: a pattern's level, a fader node, a fader cell (which sets
/// its targets), the master, or one of the venue's own controls. A button
/// set this way gates on above ½ and off below; press it with
/// `perform_press` to play it by its mode.
pub async fn perform_control(
    services: &AppServices,
    name: String,
    value: f64,
) -> Result<(), CommandError> {
    if !luma_patterns::clip_graph::is_control_name(&name) {
        return Err(CommandError::Invalid(format!(
            "expected a control name in snake_case, such as drop or front_level; got \"{name}\""
        )));
    }
    Ok(services.perform.set_control(&name, value)?)
}

/// Press (`down`) or release button `name` of the open Perform set: a
/// button node of a pattern's graph (`controls::perform::node`), its pad
/// (`controls::perform::pad`) or another. It plays as the button says.
pub async fn perform_press(
    services: &AppServices,
    name: String,
    down: bool,
) -> Result<(), CommandError> {
    if !luma_patterns::clip_graph::is_control_name(&name) {
        return Err(CommandError::Invalid(format!(
            "expected a control name in snake_case; got \"{name}\""
        )));
    }
    Ok(services.perform.press(&name, down)?)
}

/// Let every effect of the venue's Perform set go, as Clear held does:
/// Live's Release all.
pub async fn perform_release_all(
    services: &AppServices,
    venue_id: String,
) -> Result<(), CommandError> {
    VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue_id)).await?;
    services.controls.venue(&venue_id).clear(true);
    Ok(())
}

/// Set the venue's tapped tempo outright, keeping its beat where it is.
pub async fn perform_set_bpm(
    services: &AppServices,
    venue_id: String,
    bpm: f64,
) -> Result<(), CommandError> {
    VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue_id)).await?;
    services.controls.venue(&venue_id).set_bpm(bpm);
    Ok(())
}
