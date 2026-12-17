-- An account may keep the agent conversations it starts on this device off
-- the server (`sync::chats`).
--
-- `held_chat_accounts` names the accounts that do. `held_threads` names the
-- conversations started while one did, oldest first: nothing a held
-- conversation is made of uploads until its account lets its conversations
-- sync again. A row outlives its thread, because a fork still stands on a
-- deleted thread's messages.
--
-- Local only: both describe this device's own unsent work, so neither syncs
-- and there is no file in supabase/migrations.
CREATE TABLE held_chat_accounts (
    uid TEXT PRIMARY KEY
) WITHOUT ROWID;

CREATE TABLE held_threads (
    thread_id TEXT PRIMARY KEY,
    uid       TEXT NOT NULL
);
