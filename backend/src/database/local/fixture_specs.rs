//! `fixture_specs`: the fixtures a venue wrote for itself
//! ([`crate::fixtures::custom`]).

use uuid::Uuid;

use crate::database::local::venue_access::{AuthorizedVenue, VenueAccess, Write};

/// Add `spec` to the venue, or with `replace` change the spec that row holds.
/// Returns the row's id.
///
/// # Errors
/// `replace` names no spec of this venue, or the write failed.
pub async fn save(
    access: &mut VenueAccess<'_, Write>,
    replace: Option<&str>,
    spec: &str,
) -> Result<String, String> {
    let venue_id = access.venue_id().to_owned();
    let Some(id) = replace else {
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO fixture_specs (id, uid, venue_id, spec) VALUES (?, ?, ?, ?)")
            .bind(&id)
            .bind(access.principal().to_owned())
            .bind(&venue_id)
            .bind(spec)
            .execute(&mut *access.connection())
            .await
            .map_err(|error| format!("Failed to save the fixture: {error}"))?;
        return Ok(id);
    };
    let done = sqlx::query("UPDATE fixture_specs SET spec = ? WHERE id = ? AND venue_id = ?")
        .bind(spec)
        .bind(id)
        .bind(&venue_id)
        .execute(&mut *access.connection())
        .await
        .map_err(|error| format!("Failed to save the fixture: {error}"))?;
    if done.rows_affected() == 0 {
        return Err("That fixture is not one this venue wrote".into());
    }
    Ok(id.to_owned())
}

/// The venue's specs as `(id, spec)`.
pub async fn list(access: &mut impl AuthorizedVenue) -> Result<Vec<(String, String)>, String> {
    let venue_id = access.venue_id().to_owned();
    sqlx::query_as("SELECT id, spec FROM fixture_specs WHERE venue_id = ? ORDER BY created_at, id")
        .bind(venue_id)
        .fetch_all(&mut *access.connection())
        .await
        .map_err(|error| format!("Failed to list the venue's fixtures: {error}"))
}
