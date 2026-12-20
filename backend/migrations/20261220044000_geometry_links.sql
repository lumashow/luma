-- A node held by a transform may be held by a part of its parent instead of by
-- the parent itself: `parent_geometry` is the geometry of the parent's GDTF
-- that `transform` is measured from, named as an MVR's `ChildPosition` names
-- it. What it names is found at every solve and not here: the parent's file
-- may still be on its way. Every row keeps the placement it has.
--
-- The server's half is supabase/migrations/20261220044000_geometry_links.sql.

ALTER TABLE venue_nodes ADD COLUMN parent_geometry TEXT
    CHECK (parent_geometry IS NULL OR (parent_geometry <> '' AND transform IS NOT NULL));
