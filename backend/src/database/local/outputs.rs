//! `dmx_routes`: which device and port each DMX universe goes to, and
//! `fixture_routes`: which device plays each fixture that is not driven over
//! DMX. A laser projector's rows are the ones whose kind is a DAC.
//!
//! Rows in, rows out. App-global rather than venue-scoped — which box is
//! plugged in where is a property of the room, not of the venue document — so
//! this module takes a pool rather than a [`crate::database::local::venue_access::VenueAccess`].

use sqlx::SqlitePool;

use crate::models::fixtures::HUE_LIGHT_PATH;
use crate::models::hue::{HueRoute, AREA_LAMPS};
use crate::models::lasers::LaserRoute;
use crate::models::patch::{DeviceKind, DmxRoute};

pub async fn list(pool: &SqlitePool) -> Result<Vec<DmxRoute>, String> {
    sqlx::query_as::<_, DmxRoute>(
        "SELECT universe, device_kind, device_id, port, device_name, address
         FROM dmx_routes ORDER BY universe ASC, device_kind ASC, device_id ASC, port ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to read DMX routes: {e}"))
}

/// Send `route.universe` to `route`'s device and port, alongside whatever it
/// already goes to. Binding the same port twice refreshes its name and address.
///
/// # Errors
/// Fails if the row cannot be written — including a port outside 0..=32767,
/// which the table's own check refuses.
pub async fn bind(pool: &SqlitePool, route: &DmxRoute) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO dmx_routes (universe, device_kind, device_id, port, device_name, address)
         VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT(universe, device_kind, device_id, port) DO UPDATE SET
             device_name = excluded.device_name,
             address = excluded.address,
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
    )
    .bind(route.universe)
    .bind(route.device_kind.as_str())
    .bind(&route.device_id)
    .bind(route.port)
    .bind(&route.device_name)
    .bind(&route.address)
    .execute(pool)
    .await
    .map_err(|e| format!("Failed to bind universe {}: {e}", route.universe))?;
    Ok(())
}

/// Stop sending `universe` to one device port. Unbinding a route that was
/// never there is not an error: the caller wanted no route, and there is none.
pub async fn unbind(
    pool: &SqlitePool,
    universe: i64,
    device_kind: DeviceKind,
    device_id: &str,
    port: i64,
) -> Result<(), String> {
    sqlx::query(
        "DELETE FROM dmx_routes
         WHERE universe = ? AND device_kind = ? AND device_id = ? AND port = ?",
    )
    .bind(universe)
    .bind(device_kind.as_str())
    .bind(device_id)
    .bind(port)
    .execute(pool)
    .await
    .map_err(|e| format!("Failed to unbind universe {universe}: {e}"))?;
    Ok(())
}

// -- Laser DACs --

pub async fn laser_routes(pool: &SqlitePool) -> Result<Vec<LaserRoute>, String> {
    sqlx::query_as::<_, LaserRoute>(
        "SELECT fixture_id, device_kind, device_id, device_name, address
         FROM fixture_routes WHERE device_kind = 'ether-dream' ORDER BY fixture_id ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to read laser routes: {e}"))
}

pub async fn bind_laser(pool: &SqlitePool, route: &LaserRoute) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO fixture_routes (fixture_id, device_kind, device_id, device_name, address)
         VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(fixture_id) DO UPDATE SET
             device_kind = excluded.device_kind,
             device_id = excluded.device_id,
             target = NULL,
             device_name = excluded.device_name,
             address = excluded.address,
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
    )
    .bind(&route.fixture_id)
    .bind(route.device_kind.as_str())
    .bind(&route.device_id)
    .bind(&route.device_name)
    .bind(&route.address)
    .execute(pool)
    .await
    .map_err(|e| format!("Failed to bind the projector: {e}"))?;
    Ok(())
}

pub async fn unbind_fixture(pool: &SqlitePool, fixture_id: &str) -> Result<(), String> {
    sqlx::query("DELETE FROM fixture_routes WHERE fixture_id = ?")
        .bind(fixture_id)
        .execute(pool)
        .await
        .map_err(|e| format!("Failed to unbind the fixture: {e}"))?;
    Ok(())
}

// -- Hue lamps --

pub async fn hue_routes(pool: &SqlitePool) -> Result<Vec<HueRoute>, String> {
    sqlx::query_as::<_, HueRoute>(
        "SELECT fixture_id, device_id AS bridge_id, target AS light_id, device_name AS light_name,
                played
         FROM fixture_routes WHERE device_kind = 'hue' ORDER BY fixture_id ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to read the Hue routes: {e}"))
}

/// Make `route.fixture_id` the lamp `route` names, in place of whichever it
/// was. A lamp is one fixture of a venue: another fixture of the same venue
/// that was that lamp is unbound, in the same transaction. A fixture of
/// another venue keeps it, since a room may be drawn as several venues.
///
/// A fixture given its first lamp is played while its bridge has room
/// ([`AREA_LAMPS`]) and not played past that; one given another lamp keeps
/// whether it was. `route.played` is not read.
///
/// # Errors
/// `route.fixture_id` is not a Hue light, or the rows cannot be written.
pub async fn bind_hue(pool: &SqlitePool, route: &HueRoute) -> Result<(), String> {
    let failed = |e| format!("Failed to bind the lamp: {e}");
    let mut tx = pool.begin().await.map_err(failed)?;
    sqlx::query(
        "DELETE FROM fixture_routes
         WHERE device_kind = 'hue' AND device_id = ? AND target = ? AND fixture_id IN (
             SELECT id FROM fixtures
             WHERE venue_id = (SELECT venue_id FROM fixtures WHERE id = ?))",
    )
    .bind(&route.bridge_id)
    .bind(&route.light_id)
    .bind(&route.fixture_id)
    .execute(&mut *tx)
    .await
    .map_err(failed)?;
    // Played while the venue has fewer than the limit of this bridge's
    // lamps on, this fixture's own aside.
    let bound = sqlx::query(
        "INSERT INTO fixture_routes (fixture_id, device_kind, device_id, target, device_name, played)
         SELECT id, 'hue', ?1, ?2, ?3,
                (SELECT COUNT(*) FROM fixture_routes other
                 JOIN fixtures theirs ON theirs.id = other.fixture_id
                 WHERE other.device_kind = 'hue' AND other.played = 1 AND other.device_id = ?1
                   AND theirs.venue_id = fixtures.venue_id AND other.fixture_id <> ?4) < ?6
         FROM fixtures WHERE id = ?4 AND fixture_path = ?5
         ON CONFLICT(fixture_id) DO UPDATE SET
             device_kind = excluded.device_kind,
             device_id = excluded.device_id,
             target = excluded.target,
             device_name = excluded.device_name,
             address = NULL,
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
    )
    .bind(&route.bridge_id)
    .bind(&route.light_id)
    .bind(&route.light_name)
    .bind(&route.fixture_id)
    .bind(HUE_LIGHT_PATH)
    .bind(AREA_LAMPS as i64)
    .execute(&mut *tx)
    .await
    .map_err(failed)?;
    if bound.rows_affected() == 0 {
        return Err(format!("{} is not a Hue light", route.fixture_id));
    }
    tx.commit().await.map_err(failed)
}

/// Have a Hue light's bridge play its lamp, or leave it to the room. A
/// bridge plays [`AREA_LAMPS`] lamps of a venue at once: turning on one more
/// is refused, in the statement that would have written it.
///
/// # Errors
/// The fixture has no lamp, its bridge is already playing all it can, or
/// the row cannot be written.
pub async fn set_hue_played(
    pool: &SqlitePool,
    fixture_id: &str,
    played: bool,
) -> Result<(), String> {
    let done = sqlx::query(
        "UPDATE fixture_routes
         SET played = ?1, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
         WHERE fixture_id = ?2 AND device_kind = 'hue'
           AND (?1 = 0 OR (
               SELECT COUNT(*) FROM fixture_routes other
               JOIN fixtures theirs ON theirs.id = other.fixture_id
               WHERE other.device_kind = 'hue' AND other.played = 1
                 AND other.device_id = fixture_routes.device_id
                 AND theirs.venue_id = (SELECT venue_id FROM fixtures WHERE id = ?2)
                 AND other.fixture_id <> ?2) < ?3)",
    )
    .bind(played)
    .bind(fixture_id)
    .bind(AREA_LAMPS as i64)
    .execute(pool)
    .await
    .map_err(|e| format!("Failed to change the lamp: {e}"))?;
    if done.rows_affected() == 0 {
        return Err(if played {
            format!("A bridge plays {AREA_LAMPS} lamps at once. Turn another off first.")
        } else {
            "That light has no lamp".into()
        });
    }
    Ok(())
}
