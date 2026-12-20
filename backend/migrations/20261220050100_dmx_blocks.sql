-- A fixture may have an address for each of its DMX breaks.
--
-- Its whole patch is then in `dmx_blocks`, and `universe` and `address` are
-- NULL: a row has one address, or blocks, or neither, and never two answers.
-- Each block is `[break, universe, address, channels]`, with breaks numbered
-- from 0 as in MVR and ascending. A fixture whose whole mode is break 0 keeps
-- the plain address, which is what older builds read. `num_channels` is what
-- the mode takes over all its breaks, and a pin is on the whole patch.
--
-- A CHECK holds no subquery, so triggers check the blocks. They must refuse
-- nothing the server takes: one refused download stops a device's sync.
-- SQLite cannot change a CHECK, so the table is rebuilt. No row changes.
--
-- The server's half is supabase/migrations/20261220050100_dmx_blocks.sql.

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
    fixture_number TEXT,
    invert_pan INTEGER NOT NULL DEFAULT 0,
    invert_tilt INTEGER NOT NULL DEFAULT 0,
    multipatch_of TEXT,
    dmx_blocks TEXT,
    CHECK ((universe IS NULL) = (address IS NULL)),
    CHECK (address IS NULL OR dmx_blocks IS NULL),
    CHECK (address IS NOT NULL OR dmx_blocks IS NOT NULL OR address_pinned = 0),
    FOREIGN KEY (venue_id) REFERENCES venues(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
);

-- In rowid order, which breaks ties between rows made in one second.
INSERT INTO fixtures_new
    (id, uid, venue_id, universe, address, num_channels, manufacturer, model,
     mode_name, fixture_path, label, created_at, updated_at, address_pinned,
     fixture_number, invert_pan, invert_tilt, multipatch_of)
SELECT id, uid, venue_id, universe, address, num_channels, manufacturer, model,
       mode_name, fixture_path, label, created_at, updated_at, address_pinned,
       fixture_number, invert_pan, invert_tilt, multipatch_of
FROM fixtures ORDER BY rowid;

-- Migrations run with foreign keys off, so dropping the table takes no
-- memberships or limits with it, and they reference the new one by its name.
DROP TABLE fixtures;
ALTER TABLE fixtures_new RENAME TO fixtures;

CREATE INDEX idx_fixtures_venue ON fixtures(venue_id);
CREATE INDEX idx_fixtures_universe ON fixtures(universe);

-- As they were.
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

CREATE TRIGGER fixtures_dmx_blocks_insert
BEFORE INSERT ON fixtures FOR EACH ROW WHEN NEW.dmx_blocks IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'invalid DMX blocks') WHERE json_type(NEW.dmx_blocks) <> 'array' OR
  EXISTS (
    SELECT 1 FROM json_each(NEW.dmx_blocks) b
    WHERE b.type <> 'array' OR json_array_length(b.value) <> 4
       OR EXISTS (SELECT 1 FROM json_each(b.value) n
                  WHERE n.type <> 'integer' OR n.value NOT BETWEEN 0 AND 4294967295)
       OR b.value ->> 1 > 65535 OR b.value ->> 2 < 1 OR b.value ->> 3 < 1
       OR (b.value ->> 2) + (b.value ->> 3) - 1 > 512
  ) OR EXISTS (
    SELECT 1 FROM json_each(NEW.dmx_blocks) a JOIN json_each(NEW.dmx_blocks) b ON a.key < b.key
    WHERE a.value ->> 0 >= b.value ->> 0
       OR (a.value ->> 1 = b.value ->> 1
           AND a.value ->> 2 < (b.value ->> 2) + (b.value ->> 3)
           AND b.value ->> 2 < (a.value ->> 2) + (a.value ->> 3))
  ) OR (
    SELECT count(*) NOT BETWEEN 1 AND 64 OR sum(value ->> 3) > NEW.num_channels
        OR (count(*) = 1 AND min(value ->> 0) = 0 AND min(value ->> 3) = NEW.num_channels)
    FROM json_each(NEW.dmx_blocks)
  );
END;

CREATE TRIGGER fixtures_dmx_blocks_update
BEFORE UPDATE ON fixtures FOR EACH ROW WHEN NEW.dmx_blocks IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'invalid DMX blocks') WHERE json_type(NEW.dmx_blocks) <> 'array' OR
  EXISTS (
    SELECT 1 FROM json_each(NEW.dmx_blocks) b
    WHERE b.type <> 'array' OR json_array_length(b.value) <> 4
       OR EXISTS (SELECT 1 FROM json_each(b.value) n
                  WHERE n.type <> 'integer' OR n.value NOT BETWEEN 0 AND 4294967295)
       OR b.value ->> 1 > 65535 OR b.value ->> 2 < 1 OR b.value ->> 3 < 1
       OR (b.value ->> 2) + (b.value ->> 3) - 1 > 512
  ) OR EXISTS (
    SELECT 1 FROM json_each(NEW.dmx_blocks) a JOIN json_each(NEW.dmx_blocks) b ON a.key < b.key
    WHERE a.value ->> 0 >= b.value ->> 0
       OR (a.value ->> 1 = b.value ->> 1
           AND a.value ->> 2 < (b.value ->> 2) + (b.value ->> 3)
           AND b.value ->> 2 < (a.value ->> 2) + (a.value ->> 3))
  ) OR (
    SELECT count(*) NOT BETWEEN 1 AND 64 OR sum(value ->> 3) > NEW.num_channels
        OR (count(*) = 1 AND min(value ->> 0) = 0 AND min(value ->> 3) = NEW.num_channels)
    FROM json_each(NEW.dmx_blocks)
  );
END;
