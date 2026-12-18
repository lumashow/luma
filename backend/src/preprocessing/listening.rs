//! Whether a track can be listened to yet: everything its chat hears it with
//! has been made once.
//!
//! Not the same as having no analysis in flight. A newer version of a step
//! runs on every track in the library again, and until it does a track keeps
//! what it had: such a track is worked on as before.

use std::collections::HashSet;

use sqlx::SqlitePool;

use crate::preprocessing::artifact::Artifact;
use crate::preprocessing::registry;

/// What a track's chat cannot do without. Named one by one, so a step added
/// later does not hold up every track already in the library.
const HEARD_WITH: [Artifact; 5] = [
    Artifact::BeatGrid,
    Artifact::Stems,
    Artifact::Mert,
    Artifact::DrumOnsets,
    Artifact::BarClassifications,
];

/// Those of `track_ids` still missing some of it, at any version.
pub async fn unheard(pool: &SqlitePool, track_ids: &[&str]) -> Result<HashSet<String>, String> {
    if track_ids.is_empty() {
        return Ok(HashSet::new());
    }
    // Every interpolated fragment is a `&'static str` or a number from the
    // registry, never user input.
    let heard: Vec<String> = registry::dag()
        .preprocessors()
        .filter(|step| HEARD_WITH.contains(&step.output()))
        .map(|step| {
            format!(
                "(SELECT COUNT(*) FROM {} a WHERE a.track_id = wanted.value) >= {}",
                step.artifact_table(),
                step.rows_per_track()
            )
        })
        .collect();
    let sql = format!(
        "SELECT wanted.value FROM json_each(?) wanted WHERE NOT ({})",
        heard.join(" AND ")
    );
    let ids = serde_json::to_string(track_ids).map_err(|error| error.to_string())?;
    sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .fetch_all(pool)
        .await
        .map(|ids| ids.into_iter().collect())
        .map_err(|error| format!("Failed to read what tracks are analysed: {error}"))
}
