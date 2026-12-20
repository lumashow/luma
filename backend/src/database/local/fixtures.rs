use crate::database::local::deletes;
use crate::database::local::venue_access::{AuthorizedVenue, VenueAccess, Write};
use crate::fixtures::imported;
use crate::models::fixture_row::FixtureRow;
use crate::models::fixtures::PatchedFixture;

/// Write a patch row as it is, id and all: a new light, or an undo bringing a
/// deleted one back.
pub async fn insert_fixture(
    access: &mut VenueAccess<'_, Write>,
    fixture: &PatchedFixture,
) -> Result<(), String> {
    let venue_id = access.venue_id().to_owned();
    let uid = access.principal().to_owned();
    let row = FixtureRow::from(fixture.clone());
    sqlx::query(
        "INSERT INTO fixtures (id, uid, venue_id, universe, address, num_channels, manufacturer, model, mode_name, fixture_path, label, address_pinned, fixture_number, invert_pan, invert_tilt, multipatch_of, dmx_blocks)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(row.id)
    .bind(uid)
    .bind(venue_id)
    .bind(row.universe)
    .bind(row.address)
    .bind(row.num_channels)
    .bind(row.manufacturer)
    .bind(row.model)
    .bind(row.mode_name)
    .bind(row.fixture_path)
    .bind(row.label)
    .bind(row.address_pinned)
    .bind(row.fixture_number)
    .bind(row.invert_pan)
    .bind(row.invert_tilt)
    .bind(row.multipatch_of)
    .bind(row.dmx_blocks)
    .execute(&mut *access.connection())
    .await
    .map_err(|e| format!("Failed to insert fixture: {e}"))?;
    Ok(())
}

/// Write where a fixture is patched, with its mode.
///
/// The **only** writer of either after the insert, and one statement: the
/// mode is what decides how many channels its addresses take, and a pin is on
/// an address.
pub async fn update_fixture_patch(
    access: &mut VenueAccess<'_, Write>,
    fixture: &PatchedFixture,
) -> Result<(), String> {
    let venue_id = access.venue_id().to_owned();
    let row = FixtureRow::from(fixture.clone());
    sqlx::query(
        "UPDATE fixtures SET mode_name = ?, num_channels = ?, universe = ?, address = ?,
             dmx_blocks = ?, address_pinned = ?
         WHERE id = ? AND venue_id = ?",
    )
    .bind(row.mode_name)
    .bind(row.num_channels)
    .bind(row.universe)
    .bind(row.address)
    .bind(row.dmx_blocks)
    .bind(row.address_pinned)
    .bind(row.id)
    .bind(venue_id)
    .execute(&mut *access.connection())
    .await
    .map_err(|e| format!("Failed to patch fixture: {e}"))?;
    Ok(())
}

pub async fn update_fixture_label(
    access: &mut VenueAccess<'_, Write>,
    id: &str,
    label: &str,
) -> Result<u64, String> {
    let venue_id = access.venue_id().to_owned();
    let result = sqlx::query("UPDATE fixtures SET label = ? WHERE id = ? AND venue_id = ?")
        .bind(label)
        .bind(id)
        .bind(&venue_id)
        .execute(&mut *access.connection())
        .await
        .map_err(|e| format!("Failed to rename patched fixture: {}", e))?;
    // A light's patch row and its node are one fixture with one name.
    sqlx::query("UPDATE venue_nodes SET label = ? WHERE id = ? AND venue_id = ?")
        .bind(label)
        .bind(id)
        .bind(&venue_id)
        .execute(&mut *access.connection())
        .await
        .map_err(|e| format!("Failed to rename the fixture's node: {}", e))?;
    Ok(result.rows_affected())
}

pub async fn delete_fixture(access: &mut VenueAccess<'_, Write>, id: &str) -> Result<u64, String> {
    let venue_id = access.venue_id().to_owned();
    let deleted = deletes::delete_where(
        access.connection(),
        "fixtures",
        "id = ? AND venue_id = ?",
        &[id, &venue_id],
    )
    .await
    .map_err(|e| format!("Failed to remove patched fixture: {}", e))?;
    Ok(deleted as u64)
}

pub async fn get_patched_fixtures(
    access: &mut impl AuthorizedVenue,
) -> Result<Vec<PatchedFixture>, String> {
    sqlx::query_as::<_, FixtureRow>(
        "SELECT id, uid, venue_id, universe, address, num_channels, manufacturer, model, mode_name, fixture_path, label, address_pinned, fixture_number, invert_pan, invert_tilt, multipatch_of, dmx_blocks
         FROM fixtures WHERE venue_id = ? ORDER BY id ASC",
    )
    .bind(access.venue_id().to_owned())
    .fetch_all(&mut *access.connection())
    .await
    .map(|rows| {
        let mut fixtures: Vec<_> = rows.into_iter().map(FixtureRow::read).collect();
        for fixture in &mut fixtures {
            crate::fixtures::built_in::settle(fixture);
            // Another member's device wrote it, maybe: see `imported`.
            if !imported::belongs_to(&fixture.fixture_path, &fixture.venue_id) {
                fixture.fixture_path.clear();
            }
        }
        fixtures
    })
    .map_err(|e| format!("Failed to get patched fixtures: {}", e))
}
