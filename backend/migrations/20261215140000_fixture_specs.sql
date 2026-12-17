-- A fixture a venue wrote for itself: one `luma-fixture/0` spec, the same
-- document the fixture library ships one of per fixture. A patch row names it
-- as `custom:<id>` in `fixture_path`, so everyone the venue syncs to can draw
-- and drive it without it being in their library.
--
-- Symmetric with supabase/migrations/20261215140000_fixture_specs.sql.
CREATE TABLE fixture_specs (
    id TEXT PRIMARY KEY NOT NULL,
    uid TEXT,
    venue_id TEXT NOT NULL,
    spec TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    FOREIGN KEY (venue_id) REFERENCES venues(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX idx_fixture_specs_venue ON fixture_specs(venue_id);
CREATE TRIGGER fixture_specs_updated_at AFTER UPDATE ON fixture_specs FOR EACH ROW
BEGIN UPDATE fixture_specs SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = OLD.id; END;
