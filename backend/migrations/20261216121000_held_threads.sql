-- An account may keep the agent conversations it starts on this device off
-- the server (`sync::chats`). `held_chat_accounts` names the accounts that
-- do, and `held_threads` the conversations started while one did: nothing a
-- held conversation is made of ever uploads. A row outlives its thread,
-- because a fork still stands on a deleted thread's messages.
--
-- Local only: there is no file in supabase/migrations.
CREATE TABLE held_chat_accounts (uid TEXT PRIMARY KEY) WITHOUT ROWID;
CREATE TABLE held_threads (thread_id TEXT PRIMARY KEY) WITHOUT ROWID;
