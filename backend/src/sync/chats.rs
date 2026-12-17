//! An account may keep the agent conversations it starts off the server: the
//! server records the choice (`public.data_choices.sync_chats`) and every
//! device of the account follows it here.
//!
//! While an account holds its chats on this device (`held_chat_accounts`), a
//! conversation it starts is named in `held_threads`, for good, and nothing
//! it is made of ([`SyncedTable::chat`]) is queued for upload
//! ([`super::triggers`]). The server never hears of it, so no download
//! touches it, and a library cleared for a fresh download keeps it
//! ([`SyncedTable::clear`]).
//!
//! A conversation the server already has is not held. It syncs as it always
//! did, with whatever comes from it: holding part of one would leave the
//! server and this device each owning rows the other's depend on.
//!
//! [`SyncedTable::chat`]: super::schema::SyncedTable::chat
//! [`SyncedTable::clear`]: super::schema::SyncedTable::clear

use sqlx::SqlitePool;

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

/// What `uid` has chosen, after recording `change`: the arguments of
/// `public.data_choices`, none of them to only ask. This device follows the
/// chat choice before the answer is returned.
pub async fn choices(
    server: &Postgrest,
    pool: &SqlitePool,
    uid: &str,
    token: &str,
    change: &serde_json::Value,
) -> Result<DataChoices, String> {
    let _turn = ASKING.lock().await;
    let chosen: DataChoices = server
        .rpc("data_choices", change, token)
        .await
        .map_err(|error| error.to_string())?;
    follow(pool, uid, chosen.sync_chats).await?;
    Ok(chosen)
}

/// Hold the conversations `uid` starts on this device from now on, or stop.
async fn follow(pool: &SqlitePool, uid: &str, sync_chats: bool) -> Result<(), String> {
    let statement = if sync_chats {
        "DELETE FROM held_chat_accounts WHERE uid = ?"
    } else {
        "INSERT OR IGNORE INTO held_chat_accounts (uid) VALUES (?)"
    };
    sqlx::query(statement)
        .bind(uid)
        .execute(pool)
        .await
        .map_err(|error| format!("could not follow the chat choice: {error}"))?;
    Ok(())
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

    async fn run(pool: &SqlitePool, statement: &str) {
        sqlx::query(sqlx::AssertSqlSafe(statement.to_owned()))
            .execute(pool)
            .await
            .unwrap();
    }

    /// A thread of `uid`'s, with one message: a thread it starts, or one
    /// that comes from `origin` through `link`.
    async fn thread(pool: &SqlitePool, id: &str, uid: &str, origin: Option<(&str, &str)>) {
        let (link, from) = origin.map_or(("parent_thread_id", "NULL".into()), |(link, from)| {
            (link, format!("'{from}'"))
        });
        run(
            pool,
            &format!(
                "INSERT INTO agent_threads (id, uid, agent_kind, {link})
                 VALUES ('{id}', '{uid}', 'track_copilot', {from});
                 INSERT INTO agent_thread_messages
                     (id, uid, principal_key, created_in_thread_id, depth, role, parts_json)
                 VALUES ('{id}-said', '{uid}', 'signed-in:{uid}', '{id}', 0, 'user', '[]')"
            ),
        )
        .await;
    }

    /// Nothing of a conversation started while its account holds its chats
    /// is ever queued, nor of what comes from it, whatever is chosen later.
    #[tokio::test]
    async fn a_conversation_started_while_held_never_uploads() {
        let (_directory, pool) = library().await;
        follow(&pool, ALICE, false).await.unwrap();
        thread(&pool, "kept", ALICE, None).await;
        thread(&pool, "helper", ALICE, Some(("parent_thread_id", "kept"))).await;
        thread(&pool, "his", "bob", None).await;
        run(&pool, "DELETE FROM powersync_crud").await;

        follow(&pool, ALICE, true).await.unwrap();
        thread(
            &pool,
            "fork",
            ALICE,
            Some(("forked_from_thread_id", "kept")),
        )
        .await;
        run(
            &pool,
            "UPDATE agent_threads SET title = 'Renamed' WHERE id = 'kept'",
        )
        .await;
        run(
            &pool,
            "DELETE FROM agent_thread_messages WHERE id = 'helper-said'",
        )
        .await;
        run(
            &pool,
            "UPDATE agent_threads SET title = 'His' WHERE id = 'his'",
        )
        .await;

        assert_eq!(queued(&pool).await, ["PATCH agent_threads his"]);
    }

    #[tokio::test]
    async fn a_conversation_the_server_has_keeps_syncing_with_what_comes_from_it() {
        let (_directory, pool) = library().await;
        thread(&pool, "old", ALICE, None).await;
        follow(&pool, ALICE, false).await.unwrap();
        run(&pool, "DELETE FROM powersync_crud").await;

        thread(&pool, "fork", ALICE, Some(("forked_from_thread_id", "old"))).await;
        run(
            &pool,
            "UPDATE agent_threads SET title = 'Renamed' WHERE id = 'old'",
        )
        .await;

        let sent = queued(&pool).await;
        for entry in [
            "PUT agent_threads fork",
            "PUT agent_thread_messages fork-said",
            "PATCH agent_threads old",
        ] {
            assert!(
                sent.iter().any(|queued| queued == entry),
                "{entry}: {sent:?}"
            );
        }
    }

    /// The server cannot send a held conversation again, so a library
    /// cleared for a fresh download keeps it.
    #[tokio::test]
    async fn a_cleared_library_keeps_its_held_conversations() {
        let (_directory, pool) = library().await;
        thread(&pool, "synced", ALICE, None).await;
        follow(&pool, ALICE, false).await.unwrap();
        thread(&pool, "kept", ALICE, None).await;
        run(&pool, "DELETE FROM powersync_crud; PRAGMA user_version = 0").await;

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
        assert_eq!(left, ["kept", "kept-said", "kept"]);
        assert!(queued(&pool).await.is_empty());
    }
}
