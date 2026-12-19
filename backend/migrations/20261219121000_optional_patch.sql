-- A light may stand in the room without a DMX address: an imported rig has
-- lights its file gives none, or puts on channels another light has. Such a
-- row has a NULL `universe` and `address`; everything else about the light is
-- what it would be patched. `num_channels` is still what its mode takes.
--
-- The two are one address, so they are NULL together, and a pin is on an
-- address, so there is none without one. SQLite cannot drop a NOT NULL, so the
-- table is rebuilt. Every row keeps the address it has.
--
-- The server's half is supabase/migrations/20261219121000_optional_patch.sql.

CREATE TABLE fixtures_new (
    id TEXT PRIMARY KEY,
    uid TEXT,
    venue_id TEXT NOT NULL,
    universe INTEGER DEFAULT 1,
    address INTEGER,
    num_channels INTEGER NOT NULL,
    manufacturer TEXT NOT NULL,
    model TEXT NOT NULL,
    mode_name TEXT NOT NULL,
    fixture_path TEXT NOT NULL,
    label TEXT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    address_pinned INTEGER NOT NULL DEFAULT 0,
    CHECK ((universe IS NULL) = (address IS NULL)),
    CHECK (address IS NOT NULL OR address_pinned = 0),
    FOREIGN KEY (venue_id) REFERENCES venues(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
);

-- In rowid order, which breaks ties between rows made in one second.
INSERT INTO fixtures_new
    (id, uid, venue_id, universe, address, num_channels, manufacturer, model,
     mode_name, fixture_path, label, created_at, updated_at, address_pinned)
SELECT id, uid, venue_id, universe, address, num_channels, manufacturer, model,
       mode_name, fixture_path, label, created_at, updated_at, address_pinned
FROM fixtures ORDER BY rowid;

-- Migrations run with foreign keys off, so dropping the table takes no
-- memberships or limits with it, and they reference the new one by its name.
DROP TABLE fixtures;
ALTER TABLE fixtures_new RENAME TO fixtures;

CREATE INDEX idx_fixtures_venue ON fixtures(venue_id);
CREATE INDEX idx_fixtures_universe ON fixtures(universe);

-- As they were. A comparison with a NULL address is NULL, so a row without one
-- is held only to a channel count that is not negative.
CREATE TRIGGER fixtures_address_fits_universe_insert
BEFORE INSERT ON fixtures FOR EACH ROW
WHEN NEW.address < 1 OR NEW.num_channels < 0 OR NEW.address + NEW.num_channels - 1 > 512
BEGIN SELECT RAISE(ABORT, 'fixture footprint leaves its universe'); END;

CREATE TRIGGER fixtures_address_fits_universe_update
BEFORE UPDATE ON fixtures FOR EACH ROW
WHEN NEW.address < 1 OR NEW.num_channels < 0 OR NEW.address + NEW.num_channels - 1 > 512
BEGIN SELECT RAISE(ABORT, 'fixture footprint leaves its universe'); END;

CREATE TRIGGER fixtures_updated_at AFTER UPDATE ON fixtures FOR EACH ROW
BEGIN UPDATE fixtures SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = OLD.id; END;
