use crate::database::local::venue_access::{Read, VenueAccess, VenueResource, Write};
use crate::database::local::venues as venues_db;
use crate::dispatch::AppServices;
use crate::error::CommandError;
use crate::models::venue_graph::VenueTemplate;
use crate::models::venues::{Venue, VenueMember};
use crate::services::{venue_sharing, venue_template};
use crate::usage::Event;
use luma_scene::environment::{VenueEnvironment, VenueHaze};

/// Every venue in the signed-in account's library, owned and joined alike.
/// Read-only and unscoped — the per-venue authorization gate (`VenueAccess`)
/// guards the *contents* of a venue, not its existence in this list.
pub async fn list_venues(services: &AppServices) -> Result<Vec<Venue>, CommandError> {
    services.require_session().await?;
    Ok(venues_db::list_venues(&services.db.0).await?)
}

/// Note the argument is `id`, not `venue_id` — the wire contract, inconsistent
/// with the rest of the surface but load-bearing.
pub async fn get_venue(services: &AppServices, id: String) -> Result<Venue, CommandError> {
    let mut access = VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&id)).await?;
    Ok(venues_db::get_venue(&mut access).await?)
}

/// The one venue write that does not open a `VenueAccess`: there is no venue
/// yet to take a lease on.
pub async fn create_venue(
    services: &AppServices,
    name: String,
    description: Option<String>,
) -> Result<Venue, CommandError> {
    let venue = venues_db::create_venue(&services.db.0, name, description).await?;
    services.usage.record(Event::venue_created(false));
    Ok(venue)
}

/// A new venue holding the demo rig: a stage, its lights and their groups,
/// ready to light. The venue is the signed-in account's own, like one it
/// built.
pub async fn create_demo_venue(services: &AppServices) -> Result<Venue, CommandError> {
    let template = venue_template::demo()?;
    let venue = venue_template::create(&services.db.0, template).await?;
    services.usage.record(Event::venue_created(true));
    Ok(venue)
}

/// The venue as a document a new venue can be made from: how the demo venue
/// shipped with the app is written.
pub async fn export_venue_template(
    services: &AppServices,
    venue_id: String,
) -> Result<VenueTemplate, CommandError> {
    let mut access =
        VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue_id)).await?;
    Ok(venue_template::of(&mut access).await?)
}

/// What kind of room this venue is, and how far up its one dial is.
///
/// Venue truth at the tier of the name, and synced with the venue since the
/// 20260905 migration: take the write lease, write the column, commit — the
/// ordinary venue dirtiness trigger carries the edit up. One write for both
/// modes because the value is one closed enum; see
/// [`venues_db::set_environment`].
pub async fn set_venue_environment(
    services: &AppServices,
    venue_id: String,
    environment: VenueEnvironment,
) -> Result<(), CommandError> {
    let mut access =
        VenueAccess::<Write>::write(&services.db.0, VenueResource::Venue(&venue_id)).await?;
    venues_db::set_environment(&mut access, environment).await?;
    Ok(access.commit().await?)
}

/// How hazy this venue is, and what its haze looks like.
///
/// Venue truth beside the environment, and synced the same way: write lease,
/// column, commit. One write for the whole look; see [`venues_db::set_haze`].
pub async fn set_venue_haze(
    services: &AppServices,
    venue_id: String,
    haze: VenueHaze,
) -> Result<(), CommandError> {
    let mut access =
        VenueAccess::<Write>::write(&services.db.0, VenueResource::Venue(&venue_id)).await?;
    venues_db::set_haze(&mut access, haze).await?;
    Ok(access.commit().await?)
}

/// Give the venue a new share code and return it. The previous code stops
/// working; nobody who already joined loses access. Owner only.
pub async fn rotate_share_code(
    services: &AppServices,
    venue_id: String,
) -> Result<String, CommandError> {
    services.require_session().await?;
    venue_sharing::rotate_share_code(&services.db.0, &venue_id).await
}

pub async fn revoke_share_code(
    services: &AppServices,
    venue_id: String,
) -> Result<(), CommandError> {
    venue_sharing::revoke_share_code(&services.db.0, &venue_id).await
}

pub async fn list_venue_members(
    services: &AppServices,
    venue_id: String,
) -> Result<Vec<VenueMember>, CommandError> {
    venue_sharing::members(&services.db.0, &venue_id).await
}

pub async fn remove_venue_member(
    services: &AppServices,
    venue_id: String,
    uid: String,
) -> Result<(), CommandError> {
    venue_sharing::remove_member(&services.db.0, &venue_id, &uid).await
}

/// Join the venue a share code names, and return its id. Its rows follow by
/// download — see [`joined_venue`].
pub async fn join_venue(services: &AppServices, code: String) -> Result<String, CommandError> {
    services.require_session().await?;
    venue_sharing::join(&services.db.0, services.share_codes.as_ref(), &code).await
}

/// A venue this account joined, once it has downloaded far enough to open;
/// `None` while its rows are still on their way.
pub async fn joined_venue(
    services: &AppServices,
    venue_id: String,
) -> Result<Option<Venue>, CommandError> {
    services.require_session().await?;
    Ok(venue_sharing::arrived(&services.db.0, &venue_id).await)
}
