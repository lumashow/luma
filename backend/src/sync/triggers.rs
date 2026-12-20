//! The set is `TEMP`, so it lives on the connection that created it and nowhere
//! else. That is the distinction sync needs: a write made by this app is
//! uploaded, while a row the SDK's own connection writes is not, because a
//! download is not an edit anybody made. A migration connection is in the same
//! position.
//!
//! `uid` travels in every upload entry. An RLS `with check` on an `UPDATE` is
//! evaluated against the row as it will be, and a PATCH that never mentions
//! `uid` gives the policy nothing to check against.
//!
//! An update whose only difference is `updated_at` is not a change: the
//! schema's `*_updated_at` triggers perform their own `UPDATE`, so without the
//! guard below every edit would upload twice.
//!
//! History is the server's: a Postgres trigger records every change to a
//! source row. What it cannot see is *who* on this device made one — a person
//! or a model — or which conversation, message and group of changes it belongs
//! to. So each entry carries its [`Attribution`], read off
//! [`ATTRIBUTION_TABLE`], as its metadata: one JSON object with the keys
//! `actor`, `thread`, `message` and `group`, each a string or `null`. The
//! connector sends them with the request. An empty table is the signed-in
//! person acting alone, and the entry's metadata is NULL.
//!
//! A write this device makes to its own copy and to nobody else's — evicting a
//! signed-out account's cache — is not an edit either, and must never reach
//! the server. [`local_only`] marks the open transaction so, and every trigger
//! stands down while the mark is there. A cascade a local delete sets off runs
//! in the same transaction, so it stands down too.

use sqlx::SqliteConnection;

use super::schema::{SyncedTable, SYNCED_TABLES, TOUCH_COLUMN};

const TOUCH_VALUE: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";

/// The connection-local table naming who the open transaction writes for and
/// what its writes belong to. It holds at most one row, and only inside a
/// transaction: [`attribute`] writes it and [`unattribute`] clears it before
/// commit, so a rollback clears it too.
const ATTRIBUTION_TABLE: &str = "CREATE TEMP TABLE IF NOT EXISTS luma_attribution \
     (actor TEXT, thread TEXT, message TEXT, change_group TEXT)";

/// Who a transaction's writes are for and what they belong to, as the
/// server's history records them. Every part is optional: a person's own
/// action has no actor and may still name its group. An actor that starts
/// `app:` is the app acting on its own, and the server records it so.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attribution<'a> {
    /// A model id or an MCP client's label. `None` is the signed-in person.
    pub actor: Option<&'a str>,
    pub thread: Option<&'a str>,
    pub message: Option<&'a str>,
    /// The changes made together with this one: one agent turn, or one user
    /// action. Without one the server groups by its own transaction.
    pub group: Option<&'a str>,
}

impl<'a> Attribution<'a> {
    /// The signed-in person acting alone: the write carries no metadata.
    pub const PERSON: Self = Self {
        actor: None,
        thread: None,
        message: None,
        group: None,
    };

    /// What analysis computed from a track's audio.
    pub const ANALYSIS: Self = Self::actor("app:analysis");
    /// A track brought into the library, and what its file says about it.
    pub const IMPORT: Self = Self::actor("app:import");
    /// Where a track's files went in Storage.
    pub const MEDIA_SYNC: Self = Self::actor("app:media-sync");

    #[must_use]
    pub const fn actor(actor: &'a str) -> Self {
        Self {
            actor: Some(actor),
            thread: None,
            message: None,
            group: None,
        }
    }
}

/// An [`Attribution`] that owns its parts, for a host that outlives the call
/// that named them: an agent turn's writes, wherever in the turn they are
/// made.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnAttribution {
    pub actor: Option<String>,
    pub thread: Option<String>,
    pub message: Option<String>,
    pub group: Option<String>,
}

impl TurnAttribution {
    /// What a turn of `thread` writes. `actor` is the thread's, `message` is
    /// the one that started the turn, and that message names the group too,
    /// so everything the turn writes is one change group.
    #[must_use]
    pub fn turn(actor: Option<&str>, thread: &str, message: Option<&str>) -> Self {
        Self {
            actor: actor.map(str::to_owned),
            thread: Some(thread.to_owned()),
            message: message.map(str::to_owned),
            group: message.map(str::to_owned),
        }
    }

    #[must_use]
    pub fn get(&self) -> Attribution<'_> {
        Attribution {
            actor: self.actor.as_deref(),
            thread: self.thread.as_deref(),
            message: self.message.as_deref(),
            group: self.group.as_deref(),
        }
    }
}

/// A write transaction on a pooled connection whose every write carries one
/// [`Attribution`]. For the writes no venue guard admits: the app's own.
///
/// The attribution is a row in a connection-local table, written inside the
/// transaction. [`Self::commit`] deletes it first, and dropping this
/// uncommitted rolls it back with everything else. Either way the connection
/// returns to the pool unattributed, so the person's next write on it is the
/// person's.
pub struct AttributedWrite<'a> {
    transaction: sqlx::Transaction<'a, sqlx::Sqlite>,
}

impl<'a> AttributedWrite<'a> {
    pub async fn begin(
        pool: &'a sqlx::SqlitePool,
        attribution: Attribution<'_>,
    ) -> Result<Self, String> {
        let mut transaction = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| format!("failed to begin an attributed write: {error}"))?;
        attribute(&mut transaction, attribution).await?;
        Ok(Self { transaction })
    }

    pub fn connection(&mut self) -> &mut SqliteConnection {
        &mut self.transaction
    }

    pub async fn commit(mut self) -> Result<(), String> {
        unattribute(&mut self.transaction).await?;
        self.transaction
            .commit()
            .await
            .map_err(|error| format!("failed to commit an attributed write: {error}"))
    }
}

/// The connection-local mark that the open transaction's writes are this
/// device's alone. Like [`ATTRIBUTION_TABLE`] it holds a row only inside a
/// transaction: [`local_only`] writes it, [`uploading`] clears it before
/// commit, and a rollback clears it with everything else.
const LOCAL_ONLY_TABLE: &str =
    "CREATE TEMP TABLE IF NOT EXISTS luma_local_only (mark INTEGER PRIMARY KEY CHECK (mark = 1))";

const UPLOADING: &str = "NOT EXISTS (SELECT 1 FROM temp.luma_local_only)";

/// Call this from the app
/// pool's `after_connect` hook.
///
/// A trigger that cannot be created means the table is missing, i.e. the
/// migration and [`SYNCED_TABLES`] have drifted.
pub async fn install(connection: &mut SqliteConnection) -> Result<(), String> {
    run(
        &mut *connection,
        ATTRIBUTION_TABLE,
        "the attribution table",
        "luma_attribution",
    )
    .await?;
    run(
        &mut *connection,
        LOCAL_ONLY_TABLE,
        "the local-only mark",
        "luma_local_only",
    )
    .await?;
    for table in SYNCED_TABLES {
        for statement in upload_queue(table) {
            run(&mut *connection, &statement, "the upload queue", table.name).await?;
        }
    }
    run(
        connection,
        &hold_new_threads(),
        "the hold on new conversations",
        "agent_threads",
    )
    .await
}

/// Call inside a
/// transaction, and call [`unattribute`] before its commit.
pub async fn attribute(
    connection: &mut SqliteConnection,
    attribution: Attribution<'_>,
) -> Result<(), String> {
    run(
        &mut *connection,
        ATTRIBUTION_TABLE,
        "the attribution table",
        "luma_attribution",
    )
    .await?;
    sqlx::query(
        "INSERT INTO temp.luma_attribution (actor, thread, message, change_group)
         VALUES (?, ?, ?, ?)",
    )
    .bind(attribution.actor)
    .bind(attribution.thread)
    .bind(attribution.message)
    .bind(attribution.group)
    .execute(&mut *connection)
    .await
    .map(|_| ())
    .map_err(|error| format!("failed to attribute the write: {error}"))
}

/// Call inside a transaction, and call [`uploading`] before its commit.
///
/// On a connection without the queue — a host that does not sync — the mark
/// is made and nothing reads it.
pub async fn local_only(connection: &mut SqliteConnection) -> Result<(), String> {
    run(
        &mut *connection,
        LOCAL_ONLY_TABLE,
        "the local-only mark",
        "luma_local_only",
    )
    .await?;
    sqlx::query("INSERT OR IGNORE INTO temp.luma_local_only (mark) VALUES (1)")
        .execute(connection)
        .await
        .map(|_| ())
        .map_err(|error| format!("failed to keep the write local: {error}"))
}

pub async fn uploading(connection: &mut SqliteConnection) -> Result<(), String> {
    sqlx::query("DELETE FROM temp.luma_local_only")
        .execute(connection)
        .await
        .map(|_| ())
        .map_err(|error| format!("failed to resume uploading: {error}"))
}

/// Have the next checkpoint write these rows as the server has them. For a
/// change made here under [`local_only`] because the server makes it too: if
/// it does not, the rows go back to what they were. Nothing to do in a library
/// that does not sync, which has none of PowerSync's tables.
pub async fn leave_to_server(
    connection: &mut SqliteConnection,
    table: &str,
    rows: &[String],
) -> Result<(), String> {
    let failed = |error| format!("failed to leave {table} to the server: {error}");
    let syncs: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'ps_updated_rows')",
    )
    .fetch_one(&mut *connection)
    .await
    .map_err(failed)?;
    for row in rows.iter().filter(|_| syncs) {
        sqlx::query("INSERT OR IGNORE INTO ps_updated_rows (row_type, row_id) VALUES (?, ?)")
            .bind(table)
            .bind(row)
            .execute(&mut *connection)
            .await
            .map_err(failed)?;
    }
    Ok(())
}

pub async fn unattribute(connection: &mut SqliteConnection) -> Result<(), String> {
    sqlx::query("DELETE FROM temp.luma_attribution")
        .execute(connection)
        .await
        .map(|_| ())
        .map_err(|error| format!("failed to clear the write's attribution: {error}"))
}

async fn run(
    connection: &mut SqliteConnection,
    statement: &str,
    what: &str,
    table: &str,
) -> Result<(), String> {
    sqlx::query(sqlx::AssertSqlSafe(statement.to_owned()))
        .execute(connection)
        .await
        .map(|_| ())
        .map_err(|error| format!("failed to install {what} on {table}: {error}"))
}

/// `json_object(...)` of the row as an update leaves it: every column as it is,
/// except `updated_at`, which is the value the schema's touch trigger is about
/// to write.
fn updated_object(table: &SyncedTable, row: &str) -> String {
    table.json_object(row).replace(
        &format!("'{TOUCH_COLUMN}', {row}.{TOUCH_COLUMN}"),
        &format!("'{TOUCH_COLUMN}', {TOUCH_VALUE}"),
    )
}

/// The `WHEN` guard that fires only when a column other than `updated_at`
/// differs. Comparing two `json_object`s with `IS NOT` treats NULL as a value
/// rather than as unknown, which is what a column comparison has to do.
fn changed_beyond_the_timestamp(table: &SyncedTable) -> String {
    let strip = |row: &str| {
        let object = table.json_object(row);
        let pair = format!(", '{TOUCH_COLUMN}', {row}.{TOUCH_COLUMN}");
        object.replace(&pair, "")
    };
    format!("{} IS NOT {}", strip("NEW"), strip("OLD"))
}

/// Whether the column joined as `n` and `o` goes in a `PATCH`: its value
/// changed, or that of a column it travels [`SyncedTable::together`] with.
fn patched(table: &SyncedTable) -> String {
    const CHANGED: &str = "n.value IS NOT o.value";
    if table.together.is_empty() {
        return CHANGED.to_owned();
    }
    let row = |row: &str| {
        let columns = table
            .together
            .iter()
            .map(|column| format!("{row}.{column}"));
        columns.collect::<Vec<_>>().join(", ")
    };
    format!(
        "{CHANGED} OR (n.key IN ('{}') AND ({}) IS NOT ({}))",
        table.together.join("', '"),
        row("NEW"),
        row("OLD")
    )
}

/// The entry's metadata: the transaction's attribution as one JSON object,
/// or NULL when it has none. An absent part is a JSON `null`, never a missing
/// key, so two entries attributed alike carry the same text.
const ATTRIBUTION: &str = "(SELECT json_object('actor', actor, 'thread', thread, \
     'message', message, 'group', change_group) FROM temp.luma_attribution LIMIT 1)";

/// An INSERT uploads the whole row as a `PUT`. An UPDATE uploads only the
/// columns whose value actually changed as a `PATCH` — the two row objects are
/// decomposed with `json_each` and joined on key, so "changed" is decided by
/// SQLite's own `IS NOT` — and the columns that travel with them ([`patched`]).
/// A DELETE uploads the id alone.
///
/// Nothing a held conversation is made of uploads ([`super::chats`]).
#[must_use]
pub fn upload_queue(table: &SyncedTable) -> [String; 3] {
    let name = table.name;
    let insert_id = table.id_of("NEW");
    let delete_id = table.id_of("OLD");
    let new = updated_object(table, "NEW");
    let old = table.json_object("OLD");
    let guard = changed_beyond_the_timestamp(table);
    let patched = patched(table);
    let written = uploads(table, "NEW");
    let deleted = uploads(table, "OLD");
    [
        format!(
            "CREATE TEMP TRIGGER IF NOT EXISTS ps_crud_{name}_insert
             AFTER INSERT ON main.{name}
             WHEN {written}
             BEGIN
               INSERT INTO powersync_crud(op, id, type, data, metadata)
               VALUES ('PUT', {insert_id}, '{name}', {}, {ATTRIBUTION});
             END;",
            table.json_object("NEW")
        ),
        // The `HAVING` guard is load-bearing: `json_group_object` is an
        // aggregate, so the SELECT yields one row even when nothing changed,
        // and an empty PATCH would be an upload with no content.
        format!(
            "CREATE TEMP TRIGGER IF NOT EXISTS ps_crud_{name}_update
             AFTER UPDATE ON main.{name}
             WHEN {written} AND {guard}
             BEGIN
               INSERT INTO powersync_crud(op, id, type, data, metadata)
               SELECT 'PATCH', {insert_id}, '{name}', json_group_object(n.key, CASE n.type
                        WHEN 'true' THEN json('true') WHEN 'false' THEN json('false')
                        ELSE n.value END), {ATTRIBUTION}
                 FROM json_each({new}) AS n
                 JOIN json_each({old}) AS o ON o.key = n.key
                WHERE {patched}
               HAVING COUNT(*) > 0;
             END;"
        ),
        format!(
            "CREATE TEMP TRIGGER IF NOT EXISTS ps_crud_{name}_delete
             AFTER DELETE ON main.{name}
             WHEN {deleted}
             BEGIN
               INSERT INTO powersync_crud(op, id, type, data, metadata)
               VALUES ('DELETE', {delete_id}, '{name}', NULL, {ATTRIBUTION});
             END;"
        ),
    ]
}

/// `WHEN` a write to `row` uploads: it is this app's, and `row` is not part
/// of a conversation held on this device.
fn uploads(table: &SyncedTable, row: &str) -> String {
    match table.chat {
        Some(thread) => format!(
            "{UPLOADING} AND NOT EXISTS \
             (SELECT 1 FROM main.held_threads WHERE thread_id = {row}.{thread})"
        ),
        None => UPLOADING.to_owned(),
    }
}

/// A conversation started while its account holds its chats is held. One
/// that comes from another, a subagent's or a fork, goes the way of the one
/// it comes from, because it stands on that one's messages. `BEFORE`, so the
/// thread is held by the time its own row would be queued.
fn hold_new_threads() -> String {
    const ORIGIN: &str = "COALESCE(NEW.parent_thread_id, NEW.forked_from_thread_id)";
    format!(
        "CREATE TEMP TRIGGER IF NOT EXISTS hold_new_threads
         BEFORE INSERT ON main.agent_threads
         WHEN {UPLOADING} AND CASE
             WHEN {ORIGIN} IS NULL
             THEN EXISTS (SELECT 1 FROM main.held_chat_accounts WHERE uid = NEW.uid)
             ELSE EXISTS (SELECT 1 FROM main.held_threads WHERE thread_id = {ORIGIN})
         END
         BEGIN
           INSERT INTO held_threads (thread_id) VALUES (NEW.id);
         END;"
    )
}

#[cfg(test)]
pub(crate) mod installed {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
    use sqlx::SqlitePool;

    pub(crate) async fn on_the_only_connection(pool: &SqlitePool) {
        let mut connection = pool.acquire().await.unwrap();
        crud_queue(&mut connection).await;
        install(&mut connection).await.unwrap();
    }

    pub(crate) async fn attributions(
        pool: &SqlitePool,
        table: &str,
    ) -> Vec<(String, Option<serde_json::Value>)> {
        let queued: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT op, metadata FROM powersync_crud WHERE type = ? ORDER BY seq")
                .bind(table)
                .fetch_all(pool)
                .await
                .unwrap();
        queued
            .into_iter()
            .map(|(op, metadata)| {
                let metadata =
                    metadata.map(|text| serde_json::from_str(&text).expect("metadata is JSON"));
                (op, metadata)
            })
            .collect()
    }

    fn app(what: &str) -> Option<serde_json::Value> {
        Some(serde_json::json!({
            "actor": what, "thread": null, "message": null, "group": null,
        }))
    }

    /// A stand-in for the core extension's `powersync_crud` view. The app's
    /// real pool has the extension loaded; these tests only need somewhere for
    /// the upload triggers to write.
    async fn crud_queue(connection: &mut sqlx::SqliteConnection) {
        sqlx::query(
            "CREATE TEMP TABLE IF NOT EXISTS powersync_crud
                 (seq INTEGER PRIMARY KEY AUTOINCREMENT, op TEXT, id TEXT, type TEXT, data TEXT,
                  metadata TEXT)",
        )
        .execute(connection)
        .await
        .unwrap();
    }

    async fn database(name: &str) -> (tempfile::TempDir, SqlitePool) {
        database_of(name, 2).await
    }

    pub(crate) async fn database_of(
        name: &str,
        connections: u32,
    ) -> (tempfile::TempDir, SqlitePool) {
        let directory = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(connections)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(directory.path().join(name))
                    .journal_mode(SqliteJournalMode::Wal)
                    .create_if_missing(true)
                    .foreign_keys(false),
            )
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        crate::database::local::auth::arm_write_admission(&pool, Some("alice"))
            .await
            .unwrap();
        (directory, pool)
    }

    /// The timestamp the edit uploads is the one the row ends up with — the
    /// touch trigger and the upload payload read the same `now`.
    #[tokio::test]
    async fn the_uploaded_timestamp_is_the_one_the_row_keeps() {
        let (_directory, pool) = database("timestamp.db").await;
        let mut connection = pool.acquire().await.unwrap();
        crud_queue(&mut connection).await;
        install(&mut connection).await.unwrap();
        sqlx::query("INSERT INTO venues (id, uid, name) VALUES ('v', 'alice', 'Basement')")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("UPDATE venues SET name = 'Cellar' WHERE id = 'v'")
            .execute(&mut *connection)
            .await
            .unwrap();

        let queued: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT op, json_extract(data, '$.updated_at') FROM powersync_crud
                 WHERE type = 'venues' ORDER BY rowid",
        )
        .fetch_all(&mut *connection)
        .await
        .unwrap();
        assert_eq!(queued.len(), 2, "one PUT and one PATCH, not three");
        assert_eq!(queued[0].0, "PUT");
        assert_eq!(queued[1].0, "PATCH");
        let stored: String = sqlx::query_scalar("SELECT updated_at FROM venues WHERE id = 'v'")
            .fetch_one(&mut *connection)
            .await
            .unwrap();
        assert_eq!(queued[1].1.as_deref(), Some(stored.as_str()));
    }

    /// An attributed transaction stamps every entry it enqueues, deletes
    /// included, and the next transaction on the same connection is the
    /// person's again — whether the attributed one committed or rolled back.
    #[tokio::test]
    async fn an_attributed_write_carries_its_attribution_and_only_it_does() {
        let (_directory, pool) = database("actor.db").await;
        let mut connection = pool.acquire().await.unwrap();
        crud_queue(&mut connection).await;
        install(&mut connection).await.unwrap();

        let turn = Attribution {
            actor: Some("claude-opus-5-5"),
            thread: Some("thread-1"),
            message: Some("message-1"),
            group: Some("group-1"),
        };
        let mut model = sqlx::Connection::begin(&mut *connection).await.unwrap();
        attribute(&mut model, turn).await.unwrap();
        for statement in [
            "INSERT INTO venues (id, uid, name) VALUES ('v', 'alice', 'Basement')",
            "UPDATE venues SET name = 'Cellar' WHERE id = 'v'",
            "DELETE FROM venues WHERE id = 'v'",
        ] {
            sqlx::query(statement).execute(&mut *model).await.unwrap();
        }
        unattribute(&mut model).await.unwrap();
        model.commit().await.unwrap();

        let mut abandoned = sqlx::Connection::begin(&mut *connection).await.unwrap();
        attribute(&mut abandoned, turn).await.unwrap();
        abandoned.rollback().await.unwrap();

        sqlx::query("INSERT INTO venues (id, uid, name) VALUES ('w', 'alice', 'Attic')")
            .execute(&mut *connection)
            .await
            .unwrap();

        let queued: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT op, id, metadata FROM powersync_crud WHERE type = 'venues' ORDER BY seq",
        )
        .fetch_all(&mut *connection)
        .await
        .unwrap();
        let stamped: Vec<(&str, &str, Option<serde_json::Value>)> = queued
            .iter()
            .map(|(op, id, metadata)| {
                let metadata = metadata
                    .as_deref()
                    .map(|text| serde_json::from_str(text).expect("metadata is JSON"));
                (op.as_str(), id.as_str(), metadata)
            })
            .collect();
        let turn = Some(serde_json::json!({
            "actor": "claude-opus-5-5",
            "thread": "thread-1",
            "message": "message-1",
            "group": "group-1",
        }));
        assert_eq!(
            stamped,
            vec![
                ("PUT", "v", turn.clone()),
                ("PATCH", "v", turn.clone()),
                ("DELETE", "v", turn),
                ("PUT", "w", None),
            ]
        );
    }

    /// What the app does on its own is labelled with what it was doing,
    /// through the paths that do it, and the label never outlives its
    /// transaction: committed or abandoned, the pool's connection comes back
    /// the person's.
    #[tokio::test]
    async fn the_apps_own_writes_say_so_and_the_next_write_is_the_persons() {
        use crate::database::local::tracks;

        let (_directory, pool) = database_of("app.db", 1).await;
        on_the_only_connection(&pool).await;

        let (track, _) = tracks::insert_track_record(
            &pool,
            "hash",
            &Some("Song".into()),
            &None,
            &None,
            None,
            None,
            Some(180.0),
            "/audio/song.ogg",
            &None,
            &None,
            "alice",
            Some("file"),
            None,
            None,
        )
        .await
        .unwrap();
        tracks::fill_track_metadata_gaps(&pool, &track, &None, &Some("Artist".into()), &None, None)
            .await
            .unwrap();

        let mut analysis = AttributedWrite::begin(&pool, Attribution::ANALYSIS)
            .await
            .unwrap();
        tracks::upsert_track_roots(analysis.connection(), &track, "[]", None, 1)
            .await
            .unwrap();
        analysis.commit().await.unwrap();

        crate::sync::files::record_upload(
            &pool,
            sqlx::query("UPDATE tracks SET storage_path = 'track-audio/song' WHERE id = ?")
                .bind(&track),
        )
        .await
        .unwrap();

        let mut abandoned = AttributedWrite::begin(&pool, Attribution::ANALYSIS)
            .await
            .unwrap();
        tracks::upsert_track_drum_onsets(abandoned.connection(), &track, "[]", 1)
            .await
            .unwrap();
        drop(abandoned);

        sqlx::query("UPDATE tracks SET title = 'Renamed' WHERE id = ?")
            .bind(&track)
            .execute(&pool)
            .await
            .unwrap();

        assert_eq!(
            attributions(&pool, "tracks").await,
            vec![
                ("PUT".to_owned(), app("app:import")),
                ("PATCH".to_owned(), app("app:import")),
                ("PATCH".to_owned(), app("app:media-sync")),
                ("PATCH".to_owned(), None),
            ]
        );
        assert_eq!(
            attributions(&pool, "track_roots").await,
            vec![("PUT".to_owned(), app("app:analysis"))]
        );
        assert_eq!(attributions(&pool, "track_drum_onsets").await, vec![]);
    }

    /// A part the write does not have is a `null`, not a missing key: an
    /// actor alone and a group alone are both whole objects.
    #[tokio::test]
    async fn an_absent_part_of_the_attribution_is_null() {
        let (_directory, pool) = database("parts.db").await;
        let mut connection = pool.acquire().await.unwrap();
        crud_queue(&mut connection).await;
        install(&mut connection).await.unwrap();

        let action = Attribution {
            group: Some("group-1"),
            ..Attribution::default()
        };
        for (id, attribution) in [("v", Attribution::actor("codex")), ("w", action)] {
            let mut write = sqlx::Connection::begin(&mut *connection).await.unwrap();
            attribute(&mut write, attribution).await.unwrap();
            sqlx::query("INSERT INTO venues (id, uid, name) VALUES (?, 'alice', 'Room')")
                .bind(id)
                .execute(&mut *write)
                .await
                .unwrap();
            unattribute(&mut write).await.unwrap();
            write.commit().await.unwrap();
        }

        let queued: Vec<String> = sqlx::query_scalar(
            "SELECT metadata FROM powersync_crud WHERE type = 'venues' ORDER BY seq",
        )
        .fetch_all(&mut *connection)
        .await
        .unwrap();
        let queued: Vec<serde_json::Value> = queued
            .iter()
            .map(|text| serde_json::from_str(text).expect("metadata is JSON"))
            .collect();
        assert_eq!(
            queued,
            vec![
                serde_json::json!({"actor": "codex", "thread": null, "message": null, "group": null}),
                serde_json::json!({"actor": null, "thread": null, "message": null, "group": "group-1"}),
            ]
        );
    }

    /// A source row is queued under the id its writer gave it, and a derived
    /// one under the id its key spells, because a generated column is not
    /// readable from a trigger.
    #[tokio::test]
    async fn a_row_is_queued_under_its_own_id() {
        let (_directory, pool) = database("ids.db").await;
        let mut connection = pool.acquire().await.unwrap();
        crud_queue(&mut connection).await;
        install(&mut connection).await.unwrap();
        for statement in [
            "INSERT INTO venue_node_params (id, node_id, uid, key, value)
             VALUES ('0b9f', 'n', 'alice', 'yaw', 1.0)",
            "INSERT INTO track_stems (track_id, uid, stem_name, file_path)
             VALUES ('t', 'alice', 'drums', '/tmp/drums.flac')",
        ] {
            sqlx::query(statement)
                .execute(&mut *connection)
                .await
                .unwrap();
        }
        let queued: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT type, id, json_extract(data, '$.id') FROM powersync_crud ORDER BY seq",
        )
        .fetch_all(&mut *connection)
        .await
        .unwrap();
        assert_eq!(
            queued,
            vec![
                ("venue_node_params".into(), "0b9f".into(), "0b9f".into()),
                ("track_stems".into(), "t:drums".into(), "t:drums".into()),
            ]
        );
        let generated: String =
            sqlx::query_scalar("SELECT id FROM track_stems WHERE track_id = 't'")
                .fetch_one(&mut *connection)
                .await
                .unwrap();
        assert_eq!(generated, "t:drums");
    }
}
