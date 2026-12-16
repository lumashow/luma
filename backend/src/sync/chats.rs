//! An account may keep its agent conversations off the server: the server
//! records the choice (`public.data_choices.sync_chats`) and every device of
//! the account follows it here.
//!
//! While the account keeps them, an insert or update of one of its chat rows
//! ([`SyncedTable::chat`]) is named in `held_chat_rows` in place of an entry
//! in the upload queue ([`super::triggers`]), so the row stays on the device
//! that wrote it. A delete still uploads: it takes away a copy the server
//! was given before the account chose.
//!
//! When the account lets them sync again, [`follow`] uploads each held row
//! whole. The rows a conversation is made of point at each other, and a
//! device refuses a download with a parent missing, so they go parents
//! first, and nothing a later write hangs off is left behind.
//!
//! Downloads are untouched: what the server already holds still arrives.

use sqlx::SqlitePool;

use super::schema::{SyncedTable, SYNCED_TABLES};
use crate::database::local::settings as db;

/// The setting holding the id of the account whose chats stay on this
/// device. One account's, because a library is one account's.
const KEPT_BY: &str = "chats_kept_by";

/// How many held rows one upload carries. A transcript's rows are large, and
/// one request is one server transaction.
const RELEASE_BATCH: usize = 50;

/// SQL for "the owner of `row` keeps its chats on this device".
pub(super) fn kept(table: &SyncedTable, row: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM main.settings WHERE key = '{KEPT_BY}' AND value = {row}.{})",
        table.uid
    )
}

/// Whether `uid`'s chats stay on this device.
pub async fn kept_by(pool: &SqlitePool, uid: &str) -> Result<bool, String> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM settings WHERE key = ? AND value = ?)")
        .bind(KEPT_BY)
        .bind(uid)
        .fetch_one(pool)
        .await
        .map_err(|error| format!("could not read whether chats sync: {error}"))
}

/// Make this device do what `uid` chose: hold its chats, or send the ones it
/// held and go back to uploading them.
pub async fn follow(pool: &SqlitePool, uid: &str, sync_chats: bool) -> Result<(), String> {
    if sync_chats {
        release(pool, uid).await
    } else {
        db::update_setting(pool, KEPT_BY, uid).await
    }
}

/// Queue `uid`'s held rows for upload, a batch a transaction, and stop
/// holding in the transaction that finds none left: a row written while the
/// batches go out is held and sent like the rest, and the first row to upload
/// as an edit again does so after everything it could refer to.
async fn release(pool: &SqlitePool, uid: &str) -> Result<(), String> {
    let failed =
        |error: sqlx::Error| format!("could not send the chats kept on this device: {error}");
    loop {
        let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await.map_err(failed)?;
        let keeping: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM settings WHERE key = ? AND value = ?)")
                .bind(KEPT_BY)
                .bind(uid)
                .fetch_one(&mut *transaction)
                .await
                .map_err(failed)?;
        if !keeping {
            return Ok(());
        }
        let mut sent = false;
        for table in SYNCED_TABLES.iter().filter(|table| table.chat) {
            let name = table.name;
            let id = table.id_of("sent");
            // A message's parent is the one a level above it.
            let order = if table.columns.contains(&"depth") {
                "sent.depth"
            } else {
                id.as_str()
            };
            let ids: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT held.row_id FROM held_chat_rows held
                 JOIN {name} sent ON {id} = held.row_id
                 WHERE held.table_name = '{name}' AND sent.{} = ?
                 ORDER BY {order} LIMIT {RELEASE_BATCH}",
                table.uid
            )))
            .bind(uid)
            .fetch_all(&mut *transaction)
            .await
            .map_err(failed)?;
            if ids.is_empty() {
                continue;
            }
            let ids = serde_json::Value::from(ids).to_string();
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "INSERT INTO powersync_crud(op, id, type, data, metadata)
                 SELECT 'PUT', {id}, '{name}', {}, NULL FROM {name} AS sent
                 WHERE {id} IN (SELECT value FROM json_each(?))
                 ORDER BY {order}",
                table.json_object("sent")
            )))
            .bind(&ids)
            .execute(&mut *transaction)
            .await
            .map_err(failed)?;
            sqlx::query(
                "DELETE FROM held_chat_rows
                 WHERE table_name = ? AND row_id IN (SELECT value FROM json_each(?))",
            )
            .bind(name)
            .bind(&ids)
            .execute(&mut *transaction)
            .await
            .map_err(failed)?;
            sent = true;
            break;
        }
        if !sent {
            sqlx::query("DELETE FROM settings WHERE key = ? AND value = ?")
                .bind(KEPT_BY)
                .bind(uid)
                .execute(&mut *transaction)
                .await
                .map_err(failed)?;
        }
        transaction.commit().await.map_err(failed)?;
        if !sent {
            return Ok(());
        }
    }
}

/// Ask the server what `uid` chose and [`follow`] it. A device that cannot
/// ask goes on doing what it was last told.
pub(super) async fn refresh(
    server: &super::supabase::Postgrest,
    pool: &SqlitePool,
    uid: &str,
    token: &str,
) {
    #[derive(serde::Deserialize)]
    struct Chosen {
        sync_chats: bool,
    }
    let chosen: Chosen = match server
        .rpc("data_choices", &serde_json::json!({}), token)
        .await
    {
        Ok(chosen) => chosen,
        Err(error) => {
            log::debug!("[sync] could not ask whether chats sync: {error}");
            return;
        }
    };
    if let Err(error) = follow(pool, uid, chosen.sync_chats).await {
        log::warn!("[sync] {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::triggers::installed;

    const ALICE: &str = "alice";

    async fn queued(pool: &SqlitePool) -> Vec<String> {
        sqlx::query_scalar("SELECT op || ' ' || type || ' ' || id FROM powersync_crud ORDER BY seq")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    async fn held(pool: &SqlitePool) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT table_name || ' ' || row_id FROM held_chat_rows ORDER BY table_name, row_id",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    async fn thread(pool: &SqlitePool, id: &str, uid: &str) {
        sqlx::query(
            "INSERT INTO agent_threads (id, uid, agent_kind) VALUES (?, ?, 'track_copilot')",
        )
        .bind(id)
        .bind(uid)
        .execute(pool)
        .await
        .unwrap();
    }

    /// One message under `parent`, and the thread's head moved onto it.
    async fn say(pool: &SqlitePool, thread: &str, id: &str, parent: Option<&str>, depth: i64) {
        sqlx::query(
            "INSERT INTO agent_thread_messages
                 (id, uid, principal_key, created_in_thread_id, parent_message_id, depth, role,
                  parts_json)
             VALUES (?, ?, 'signed-in:alice', ?, ?, ?, 'user', '[]')",
        )
        .bind(id)
        .bind(ALICE)
        .bind(thread)
        .bind(parent)
        .bind(depth)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE agent_thread_transcript_heads
             SET head_message_id = ?, message_count = ? WHERE thread_id = ?",
        )
        .bind(id)
        .bind(depth + 1)
        .bind(thread)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn library() -> (tempfile::TempDir, SqlitePool) {
        let (directory, pool) = installed::database_of("chats.db", 1).await;
        installed::on_the_only_connection(&pool).await;
        (directory, pool)
    }

    #[tokio::test]
    async fn a_kept_chat_is_held_and_everything_else_still_uploads() {
        let (_directory, pool) = library().await;
        follow(&pool, ALICE, false).await.unwrap();

        thread(&pool, "t1", ALICE).await;
        say(&pool, "t1", "m1", None, 0).await;
        sqlx::query("INSERT INTO venues (id, uid, name) VALUES ('v1', ?, 'Hall')")
            .bind(ALICE)
            .execute(&pool)
            .await
            .unwrap();

        assert_eq!(queued(&pool).await, ["PUT venues v1"]);
        let head: String = sqlx::query_scalar(
            "SELECT id FROM agent_thread_transcript_heads WHERE thread_id = 't1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            held(&pool).await,
            [
                "agent_thread_messages m1".to_owned(),
                format!("agent_thread_transcript_heads {head}"),
                "agent_threads t1".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn another_accounts_chats_upload() {
        let (_directory, pool) = library().await;
        follow(&pool, "bob", false).await.unwrap();

        thread(&pool, "t1", ALICE).await;

        assert!(queued(&pool)
            .await
            .contains(&"PUT agent_threads t1".to_owned()));
        assert!(held(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn deleting_a_kept_chat_uploads_the_delete_and_owes_nothing() {
        let (_directory, pool) = library().await;
        thread(&pool, "old", ALICE).await;
        sqlx::query("DELETE FROM powersync_crud")
            .execute(&pool)
            .await
            .unwrap();
        follow(&pool, ALICE, false).await.unwrap();
        sqlx::query("UPDATE agent_threads SET title = 'Renamed' WHERE id = 'old'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(held(&pool).await.contains(&"agent_threads old".to_owned()));

        sqlx::query("DELETE FROM agent_threads WHERE id = 'old'")
            .execute(&pool)
            .await
            .unwrap();

        assert!(queued(&pool)
            .await
            .contains(&"DELETE agent_threads old".to_owned()));
        assert!(held(&pool).await.is_empty());
    }

    /// Letting chats sync again sends what was held, each row after the rows
    /// it points at, and the next edit uploads as an edit.
    #[tokio::test]
    async fn released_chats_upload_parents_first_and_then_sync_as_before() {
        let (_directory, pool) = library().await;
        follow(&pool, ALICE, false).await.unwrap();
        thread(&pool, "t1", ALICE).await;
        // Written child first is impossible; held in an order that is not
        // the tree's is not, since a hold is found by its id.
        say(&pool, "t1", "m-root", None, 0).await;
        say(&pool, "t1", "a-child", Some("m-root"), 1).await;
        let more = RELEASE_BATCH + 5;
        for index in 0..more {
            thread(&pool, &format!("bulk-{index}"), ALICE).await;
        }

        follow(&pool, ALICE, true).await.unwrap();

        assert!(held(&pool).await.is_empty());
        assert!(!kept_by(&pool, ALICE).await.unwrap());
        let sent = queued(&pool).await;
        let at = |entry: &str| {
            sent.iter()
                .position(|queued| queued == entry)
                .unwrap_or_else(|| panic!("{entry} was not sent: {sent:?}"))
        };
        assert!(sent.iter().all(|entry| entry.starts_with("PUT ")));
        assert!(at("PUT agent_threads t1") < at("PUT agent_thread_messages m-root"));
        assert!(at("PUT agent_thread_messages m-root") < at("PUT agent_thread_messages a-child"));
        let head = sent
            .iter()
            .position(|entry| entry.starts_with("PUT agent_thread_transcript_heads "))
            .unwrap();
        assert!(at("PUT agent_thread_messages a-child") < head);
        for index in 0..more {
            at(&format!("PUT agent_threads bulk-{index}"));
        }

        sqlx::query("UPDATE agent_threads SET title = 'Later' WHERE id = 't1'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            queued(&pool).await.last().unwrap(),
            "PATCH agent_threads t1"
        );
    }

    #[tokio::test]
    async fn a_released_row_uploads_as_it_is_now() {
        let (_directory, pool) = library().await;
        follow(&pool, ALICE, false).await.unwrap();
        thread(&pool, "t1", ALICE).await;
        sqlx::query("UPDATE agent_threads SET title = 'Second thoughts' WHERE id = 't1'")
            .execute(&pool)
            .await
            .unwrap();

        follow(&pool, ALICE, true).await.unwrap();

        let title: String = sqlx::query_scalar(
            "SELECT json_extract(data, '$.title') FROM powersync_crud
             WHERE type = 'agent_threads' AND id = 't1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(title, "Second thoughts");
    }

    #[tokio::test]
    async fn an_account_that_never_kept_its_chats_has_nothing_to_send() {
        let (_directory, pool) = library().await;
        thread(&pool, "t1", ALICE).await;
        let before = queued(&pool).await;

        follow(&pool, ALICE, true).await.unwrap();

        assert_eq!(queued(&pool).await, before);
    }
}
