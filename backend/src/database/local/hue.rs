//! `hue_bridges`: the Hue bridges this machine is paired with, and their
//! keys. App-global and never synced, like the routes
//! ([`crate::database::local::outputs`]): pairing is a fact about this
//! machine and the box on its network.

use sqlx::SqlitePool;

use crate::output::hue::Bridge;

pub async fn bridges(pool: &SqlitePool) -> Result<Vec<Bridge>, String> {
    sqlx::query_as::<_, Bridge>(
        "SELECT bridge_id AS id, name, address, username, client_key
         FROM hue_bridges ORDER BY bridge_id ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to read the Hue bridges: {e}"))
}

/// Keep `bridge`'s keys, in place of any it had: pairing again replaces
/// them.
pub async fn pair(pool: &SqlitePool, bridge: &Bridge) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO hue_bridges (bridge_id, name, address, username, client_key)
         VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(bridge_id) DO UPDATE SET
             name = excluded.name,
             address = excluded.address,
             username = excluded.username,
             client_key = excluded.client_key,
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
    )
    .bind(&bridge.id)
    .bind(&bridge.name)
    .bind(&bridge.address)
    .bind(&bridge.username)
    .bind(&bridge.client_key)
    .execute(pool)
    .await
    .map_err(|e| format!("Failed to keep the Hue bridge: {e}"))?;
    Ok(())
}

/// Note where a paired bridge answers now. Whether it was paired.
pub async fn moved(pool: &SqlitePool, bridge_id: &str, address: &str) -> Result<bool, String> {
    let done = sqlx::query(
        "UPDATE hue_bridges
         SET address = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
         WHERE bridge_id = ? AND address <> ?",
    )
    .bind(address)
    .bind(bridge_id)
    .bind(address)
    .execute(pool)
    .await
    .map_err(|e| format!("Failed to move the Hue bridge: {e}"))?;
    Ok(done.rows_affected() > 0)
}

/// Forget a bridge's keys and every lamp of it a fixture is, together: a
/// route to a bridge with no keys could never play.
pub async fn forget(pool: &SqlitePool, bridge_id: &str) -> Result<(), String> {
    let failed = |e| format!("Failed to forget the Hue bridge: {e}");
    let mut tx = pool.begin().await.map_err(failed)?;
    sqlx::query("DELETE FROM fixture_routes WHERE device_kind = 'hue' AND device_id = ?")
        .bind(bridge_id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
    sqlx::query("DELETE FROM hue_bridges WHERE bridge_id = ?")
        .bind(bridge_id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
    tx.commit().await.map_err(failed)
}
