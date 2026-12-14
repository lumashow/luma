-- The Hue bridges this machine is paired with (docs/design/hue.md). Pairing
-- is this machine's: the keys are what the bridge gave it when its link
-- button was pressed, so the table is never synced.
CREATE TABLE hue_bridges (
    -- The bridge's own id, lowercase, as it announces it.
    bridge_id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    -- Where it last answered. It may move; finding it again updates this.
    address TEXT NOT NULL,
    -- The application key every request carries.
    username TEXT NOT NULL,
    -- The pre-shared key of the entertainment stream, hex.
    client_key TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);
