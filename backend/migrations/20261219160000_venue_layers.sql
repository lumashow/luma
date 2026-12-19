-- Preserve existing placements while extending the closed kind check.
-- As on the server, equal sibling positions are allowed and ordered by id.
CREATE TABLE venue_nodes_new (
    id TEXT PRIMARY KEY,
    uid TEXT,
    venue_id TEXT NOT NULL,

    kind TEXT NOT NULL CHECK (kind IN ('venue', 'layer', 'group', 'stage', 'run', 'tower', 'piece', 'fixture', 'array')),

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
    sibling_order INTEGER,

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
    CHECK (sibling_order IS NULL OR (parent_id IS NOT NULL AND
           typeof(sibling_order) = 'integer' AND sibling_order BETWEEN 0 AND 4294967295)),
    CHECK (kind NOT IN ('layer', 'group') OR (transform IS NOT NULL AND catalog_ref IS NULL)),
    CHECK (parent_id <> id),
    FOREIGN KEY (venue_id) REFERENCES venues(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY (parent_id) REFERENCES venue_nodes(id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
);

INSERT INTO venue_nodes_new
    (id, uid, venue_id, kind, catalog_ref, label,
     parent_id, my_socket, their_socket, roll, transform, created_at, updated_at)
SELECT id, uid, venue_id, kind, catalog_ref, label,
       parent_id, my_socket, their_socket, roll, transform, created_at, updated_at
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
