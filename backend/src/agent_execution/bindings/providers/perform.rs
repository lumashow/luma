//! `luma.perform` — the venue's Perform set, from any page: its
//! patterns, the top of the set first, its layout and the controls they play
//! under, as of the cell's start. `luma.perform`'s verbs answer it as it
//! stands after every change.

use super::{inline, unavailable, ProviderCtx};
use crate::agent_execution::bindings::assembler::BindingBuilder;
use crate::agent_execution::spoken_groups::SpokenGroups;
use crate::database::local::venue_access::{Read, VenueAccess, VenueResource};
use crate::services::perform_set;

pub async fn provide(b: &mut BindingBuilder, ctx: &ProviderCtx<'_>) -> Result<(), String> {
    let Some(venue_id) = ctx.scope.venue_id.as_deref() else {
        return unavailable(b, "perform", super::NO_VENUE);
    };
    let read = async {
        let mut access =
            VenueAccess::<Read>::read(ctx.pool, VenueResource::Venue(venue_id)).await?;
        let set = perform_set::read(&mut access).await?;
        let groups = SpokenGroups::read(ctx.resources_root, &mut access).await?;
        Ok::<_, String>(groups.spoken(set.described()))
    };
    match read.await {
        Ok(set) => {
            inline(b, "perform.venue_id", venue_id)?;
            inline(b, "perform.set", set)
        }
        Err(error) => unavailable(
            b,
            "perform",
            format!("the Perform set is not available: {error}"),
        ),
    }
}
