-- The chat rows this device has written and not sent, because their account
-- keeps its conversations off the server (`sync::chats`). A row is named
-- here in place of an entry in the upload queue, and uploads whole if the
-- account lets its conversations sync again.
--
-- Local only: it describes this device's own unsent work, so it does not
-- sync and has no file in supabase/migrations.
CREATE TABLE held_chat_rows (
    table_name TEXT NOT NULL,
    row_id     TEXT NOT NULL,
    PRIMARY KEY (table_name, row_id)
) WITHOUT ROWID;
