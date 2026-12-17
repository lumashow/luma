-- A file a venue owns, named by the SHA-256 of its bytes: a mesh, a texture,
-- an imported GDTF or MVR. The id is `<venue>:<sha256>`, so a venue holds a
-- file once whoever imports it. `storage_path` is null until a device that
-- holds the bytes has uploaded them.
--
-- The bytes are not rows: see `sync/venue_files.rs`, which also checks what a
-- row says before it trusts it. A constraint here would refuse a whole
-- download over one bad row.
--
-- Symmetric with supabase/migrations/20261218120000_venue_files.sql.
CREATE TABLE venue_files (
    id TEXT PRIMARY KEY NOT NULL,
    uid TEXT,
    venue_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    byte_size INTEGER NOT NULL,
    name TEXT NOT NULL,
    media_type TEXT NOT NULL,
    storage_path TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    FOREIGN KEY (venue_id) REFERENCES venues(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX idx_venue_files_venue ON venue_files(venue_id);
CREATE TRIGGER venue_files_updated_at AFTER UPDATE ON venue_files FOR EACH ROW
BEGIN UPDATE venue_files SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = OLD.id; END;
