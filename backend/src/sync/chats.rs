//! An account may keep the agent conversations it starts off the server: the
//! server records the choice (`public.data_choices.sync_chats`) and every
//! device of the account follows it here.
//!
//! While an account holds its chats on this device (`held_chat_accounts`), a
//! conversation it starts is named in `held_threads`, and nothing the
//! conversation is made of ([`SyncedTable::chat`]) is queued for upload
//! ([`super::triggers`]). The server never hears of it, so nothing a download
//! brings can touch it, and a library cleared for a fresh download keeps it
//! ([`SyncedTable::clear`]).
//!
//! A conversation the server already has is not held. It syncs as it always
//! did, with whatever comes from it: holding part of one would leave the
//! server and this device each owning rows the other's depend on.
//!
//! When the account lets its chats sync again, each held conversation
//! uploads whole, oldest first, one upload each.
//!
//! [`SyncedTable::chat`]: super::schema::SyncedTable::chat
//! [`SyncedTable::clear`]: super::schema::SyncedTable::clear

use sqlx::SqlitePool;

use super::schema::SYNCED_TABLES;
use super::supabase::Postgrest;

/// What an account lets Luma do with what it makes, as the server records it
/// (`supabase/migrations/20261216120000_data_choices.sql`). Both are the
/// account's, on every device it signs in to.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataChoices {
    /// Whether the agent conversations it starts sync.
    pub sync_chats: bool,
    /// Whether its scores and venues may be used to train models.
    pub train_on_shows: bool,
}

/// One exchange with the server at a time, so an answer read before another
/// exchange's write is never followed after it.
static ASKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What `uid` has chosen, after recording `change` (an argument of
/// `public.set_data_choices` and its value) if there is one. This device
/// follows the chat choice before the answer is returned.
pub async fn choices(
    server: &Postgrest,
    pool: &SqlitePool,
    uid: &str,
    token: &str,
    change: Option<(&str, bool)>,
) -> Result<DataChoices, String> {
    let _turn = ASKING.lock().await;
    let (function, arguments) = match change {
        Some((choice, allowed)) => ("set_data_choices", serde_json::json!({ choice: allowed })),
        None => ("data_choices", serde_json::json!({})),
    };
    let chosen: DataChoices = server
        .rpc(function, &arguments, token)
        .await
        .map_err(|error| error.to_string())?;
    follow(pool, uid, chosen.sync_chats).await?;
    Ok(chosen)
}

/// Make this device do what `uid` chose: hold the conversations it starts
/// from now on, or send the ones it held and stop holding.
async fn follow(pool: &SqlitePool, uid: &str, sync_chats: bool) -> Result<(), String> {
    let failed = |error: sqlx::Error| format!("could not follow the chat choice: {error}");
    if !sync_chats {
        sqlx::query("INSERT OR IGNORE INTO held_chat_accounts (uid) VALUES (?)")
            .bind(uid)
            .execute(pool)
            .await
            .map_err(failed)?;
        return Ok(());
    }
    // Only a holding account has anything held, and most never held.
    let holding: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM held_chat_accounts WHERE uid = ?)")
            .bind(uid)
            .fetch_one(pool)
            .await
            .map_err(failed)?;
    if !holding {
        return Ok(());
    }
    // A conversation a transaction, so a refusal is one conversation's. The
    // account stops holding in the transaction that finds none left: one
    // started while the others go out is held and sent like them.
    loop {
        let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await.map_err(failed)?;
        let thread: Option<String> = sqlx::query_scalar(
            "SELECT thread_id FROM held_threads WHERE uid = ? ORDER BY rowid LIMIT 1",
        )
        .bind(uid)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(failed)?;
        let Some(thread) = thread else {
            sqlx::query("DELETE FROM held_chat_accounts WHERE uid = ?")
                .bind(uid)
                .execute(&mut *transaction)
                .await
                .map_err(failed)?;
            return transaction.commit().await.map_err(failed);
        };
        for table in SYNCED_TABLES {
            let Some(column) = table.chat else { continue };
            // A message's parent is the one a level above it.
            let order = if table.columns.contains(&"depth") {
                "ORDER BY sent.depth"
            } else {
                ""
            };
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "INSERT INTO powersync_crud(op, id, type, data, metadata)
                 SELECT 'PUT', {}, '{}', {}, NULL FROM {} AS sent
                 WHERE sent.{column} = ? {order}",
                table.id_of("sent"),
                table.name,
                table.json_object("sent"),
                table.name,
            )))
            .bind(&thread)
            .execute(&mut *transaction)
            .await
            .map_err(failed)?;
        }
        sqlx::query("DELETE FROM held_threads WHERE thread_id = ?")
            .bind(&thread)
            .execute(&mut *transaction)
            .await
            .map_err(failed)?;
        transaction.commit().await.map_err(failed)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::triggers::installed;

    const ALICE: &str = "alice";

    async fn library() -> (tempfile::TempDir, SqlitePool) {
        let (directory, pool) = installed::database_of("chats.db", 1).await;
        installed::on_the_only_connection(&pool).await;
        (directory, pool)
    }

    async fn queued(pool: &SqlitePool) -> Vec<String> {
        sqlx::query_scalar("SELECT op || ' ' || type || ' ' || id FROM powersync_crud ORDER BY seq")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    async fn held(pool: &SqlitePool) -> Vec<String> {
        sqlx::query_scalar("SELECT thread_id FROM held_threads ORDER BY rowid")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// A thread of `uid`'s: one it starts, or one that comes from `origin`
    /// through `link`.
    async fn thread(pool: &SqlitePool, id: &str, uid: &str, origin: Option<(&str, &str)>) {
        let link = origin.map_or("parent_thread_id", |(link, _)| link);
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO agent_threads (id, uid, agent_kind, {link})
             VALUES (?, ?, 'track_copilot', ?)"
        )))
        .bind(id)
        .bind(uid)
        .bind(origin.map(|(_, thread)| thread))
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

    async fn run(pool: &SqlitePool, statement: &str) {
        sqlx::query(sqlx::AssertSqlSafe(statement.to_owned()))
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_conversation_started_while_held_never_reaches_the_queue() {
        let (_directory, pool) = library().await;
        follow(&pool, ALICE, false).await.unwrap();

        thread(&pool, "t1", ALICE, None).await;
        say(&pool, "t1", "m1", None, 0).await;
        thread(&pool, "helper", ALICE, Some(("parent_thread_id", "t1"))).await;
        thread(&pool, "fork", ALICE, Some(("forked_from_thread_id", "t1"))).await;
        run(
            &pool,
            "UPDATE agent_threads SET title = 'Renamed' WHERE id = 't1'",
        )
        .await;
        run(&pool, "DELETE FROM agent_threads WHERE id = 'helper'").await;
        run(
            &pool,
            "INSERT INTO venues (id, uid, name) VALUES ('v1', 'alice', 'Hall')",
        )
        .await;

        assert_eq!(queued(&pool).await, ["PUT venues v1"]);
    }

    #[tokio::test]
    async fn a_conversation_the_server_has_keeps_syncing_with_what_comes_from_it() {
        let (_directory, pool) = library().await;
        thread(&pool, "old", ALICE, None).await;
        follow(&pool, ALICE, false).await.unwrap();

        say(&pool, "old", "m1", None, 0).await;
        thread(&pool, "helper", ALICE, Some(("parent_thread_id", "old"))).await;
        thread(&pool, "fork", ALICE, Some(("forked_from_thread_id", "old"))).await;

        let sent = queued(&pool).await;
        for entry in [
            "PUT agent_thread_messages m1",
            "PUT agent_threads helper",
            "PUT agent_threads fork",
        ] {
            assert!(
                sent.iter().any(|queued| queued == entry),
                "{entry}: {sent:?}"
            );
        }
        assert!(sent
            .iter()
            .any(|entry| entry.starts_with("PATCH agent_thread_transcript_heads ")));
        assert!(held(&pool).await.is_empty());
    }

    /// Letting chats sync again sends each held conversation whole, a row
    /// after the rows it points at, and then they sync like any other.
    #[tokio::test]
    async fn released_conversations_upload_whole_and_parents_first() {
        let (_directory, pool) = library().await;
        follow(&pool, ALICE, false).await.unwrap();
        thread(&pool, "t1", ALICE, None).await;
        say(&pool, "t1", "m-root", None, 0).await;
        say(&pool, "t1", "a-child", Some("m-root"), 1).await;
        thread(&pool, "fork", ALICE, Some(("forked_from_thread_id", "t1"))).await;
        say(&pool, "fork", "b-leaf", Some("a-child"), 2).await;
        // The fork still stands on the messages of the thread it came from.
        run(
            &pool,
            "DELETE FROM agent_thread_transcript_heads WHERE thread_id = 't1'",
        )
        .await;
        run(&pool, "DELETE FROM agent_threads WHERE id = 't1'").await;

        follow(&pool, ALICE, true).await.unwrap();

        assert!(held(&pool).await.is_empty());
        let sent = queued(&pool).await;
        assert!(
            sent.iter().all(|entry| entry.starts_with("PUT ")),
            "{sent:?}"
        );
        let at = |entry: &str| {
            sent.iter()
                .position(|queued| queued.starts_with(entry))
                .unwrap_or_else(|| panic!("{entry} was not sent: {sent:?}"))
        };
        assert!(at("PUT agent_thread_messages m-root") < at("PUT agent_thread_messages a-child"));
        assert!(at("PUT agent_thread_messages a-child") < at("PUT agent_threads fork"));
        assert!(at("PUT agent_threads fork") < at("PUT agent_thread_messages b-leaf"));
        assert!(at("PUT agent_thread_messages b-leaf") < at("PUT agent_thread_transcript_heads "));

        run(
            &pool,
            "UPDATE agent_threads SET title = 'Later' WHERE id = 'fork'",
        )
        .await;
        thread(&pool, "next", ALICE, None).await;
        let sent = queued(&pool).await;
        // A new thread brings its head along.
        assert_eq!(
            sent[sent.len() - 3..sent.len() - 1],
            ["PATCH agent_threads fork", "PUT agent_threads next"]
        );
    }

    #[tokio::test]
    async fn each_account_holds_and_releases_its_own() {
        let (_directory, pool) = library().await;
        follow(&pool, ALICE, false).await.unwrap();
        follow(&pool, "bob", false).await.unwrap();
        thread(&pool, "hers", ALICE, None).await;
        thread(&pool, "his", "bob", None).await;

        follow(&pool, ALICE, true).await.unwrap();
        thread(&pool, "his-next", "bob", None).await;

        assert_eq!(held(&pool).await, ["his", "his-next"]);
        let sent = queued(&pool).await;
        assert!(sent.contains(&"PUT agent_threads hers".to_owned()));
        assert!(!sent.iter().any(|entry| entry.contains(" his")), "{sent:?}");
    }

    /// The server cannot send a held conversation again, so a library
    /// cleared for a fresh download keeps it, and it can still be let go.
    #[tokio::test]
    async fn a_cleared_library_keeps_its_held_conversations() {
        let (_directory, pool) = library().await;
        thread(&pool, "synced", ALICE, None).await;
        say(&pool, "synced", "s1", None, 0).await;
        follow(&pool, ALICE, false).await.unwrap();
        thread(&pool, "t1", ALICE, None).await;
        say(&pool, "t1", "m1", None, 0).await;
        run(&pool, "DELETE FROM powersync_crud").await;
        run(&pool, "PRAGMA user_version = 0").await;

        crate::database::local::database::reset_stale_projection(&pool)
            .await
            .unwrap();

        let left: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM agent_threads UNION ALL SELECT id FROM agent_thread_messages
             UNION ALL SELECT thread_id FROM agent_thread_transcript_heads",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(left, ["t1", "m1", "t1"]);
        assert!(queued(&pool).await.is_empty());

        follow(&pool, ALICE, true).await.unwrap();
        assert!(queued(&pool)
            .await
            .contains(&"PUT agent_thread_messages m1".to_owned()));
    }

    #[tokio::test]
    async fn an_account_that_holds_nothing_has_nothing_to_send() {
        let (_directory, pool) = library().await;
        thread(&pool, "t1", ALICE, None).await;
        let before = queued(&pool).await;

        follow(&pool, ALICE, true).await.unwrap();

        assert_eq!(queued(&pool).await, before);
    }
}
