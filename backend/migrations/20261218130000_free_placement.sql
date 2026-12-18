-- A node may hang on its parent by a transform instead of by a socket: a
-- piece or a light of an imported rig stands exactly where its file says,
-- and a piece with no sockets has a place at all.
--
-- `transform` is a JSON array, `[x, y, z, qx, qy, qz, qw]`: metres and a unit
-- quaternion in the parent's frame (`luma_scene::venue::LocalTransform`). One
-- column, so a placement changes as one value. A node is placed by a socket
-- pair and a roll or by a transform, never both; the CHECK says so, and
-- SQLite cannot alter a CHECK, so the table is rebuilt. Every row keeps the
-- placement it has.
--
-- The server's half is
-- supabase/migrations/20261218130000_free_placement.sql. It also holds the
-- numbers to a real place and a real rotation: a device takes what the server
-- admitted.

CREATE TABLE venue_nodes_new (
    id TEXT PRIMARY KEY,
    uid TEXT,
    venue_id TEXT NOT NULL,

    -- 'venue' (root) | 'stage' | 'run' | 'tower' | 'piece' | 'fixture' | 'array'.
    -- The closed alphabet of `luma_scene::venue::NodeKind`; a new set object is
    -- a 'piece', never a new kind.
    kind TEXT NOT NULL CHECK (kind IN ('venue', 'stage', 'run', 'tower', 'piece', 'fixture', 'array')),

    -- What geometry this node has: a catalog piece id ('truss/straight',
    -- 'stage_lab/….glb') for structure, a fixture's bundle path for a light.
    -- NULL on the root, which is the venue frame and has no geometry.
    catalog_ref TEXT,

    label TEXT,

    -- Where it hangs. NULL on the root and only there.
    parent_id TEXT,
    -- By a socket: the parent's, by which of its own, and its turn about the
    -- shared normal.
    my_socket TEXT,
    their_socket TEXT,
    roll REAL,
    -- Or by a transform.
    transform TEXT,

    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),

    CHECK (CASE WHEN kind = 'venue'
                THEN parent_id IS NULL AND my_socket IS NULL
                     AND their_socket IS NULL AND roll IS NULL AND transform IS NULL
                WHEN transform IS NULL
                THEN parent_id IS NOT NULL AND my_socket IS NOT NULL
                     AND their_socket IS NOT NULL AND roll IS NOT NULL
                ELSE parent_id IS NOT NULL AND my_socket IS NULL
                     AND their_socket IS NULL AND roll IS NULL
           END),
    -- Seven numbers. A CHECK passes on NULL, which is what a missing element's
    -- type is, hence the length.
    CHECK (transform IS NULL OR (CASE WHEN json_valid(transform)
                THEN json_type(transform) = 'array' AND json_array_length(transform) = 7
                     AND json_type(transform, '$[0]') IN ('integer', 'real')
                     AND json_type(transform, '$[1]') IN ('integer', 'real')
                     AND json_type(transform, '$[2]') IN ('integer', 'real')
                     AND json_type(transform, '$[3]') IN ('integer', 'real')
                     AND json_type(transform, '$[4]') IN ('integer', 'real')
                     AND json_type(transform, '$[5]') IN ('integer', 'real')
                     AND json_type(transform, '$[6]') IN ('integer', 'real')
                ELSE 0 END)),
    CHECK (parent_id <> id),
    FOREIGN KEY (venue_id) REFERENCES venues(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY (parent_id) REFERENCES venue_nodes(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
);

INSERT INTO venue_nodes_new
    (id, uid, venue_id, kind, catalog_ref, label,
     parent_id, my_socket, their_socket, roll, created_at, updated_at)
SELECT id, uid, venue_id, kind, catalog_ref, label,
       parent_id, my_socket, their_socket, roll, created_at, updated_at
FROM venue_nodes;

-- Migrations run with foreign keys off, so dropping the table takes no params
-- or constraints with it, and they reference the new one by its name.
DROP TABLE venue_nodes;
ALTER TABLE venue_nodes_new RENAME TO venue_nodes;

CREATE INDEX idx_venue_nodes_venue ON venue_nodes(venue_id);
CREATE INDEX idx_venue_nodes_parent ON venue_nodes(parent_id);
CREATE UNIQUE INDEX idx_venue_nodes_root ON venue_nodes(venue_id) WHERE kind = 'venue';

CREATE TRIGGER venue_nodes_updated_at AFTER UPDATE ON venue_nodes FOR EACH ROW
BEGIN UPDATE venue_nodes SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = OLD.id; END;
