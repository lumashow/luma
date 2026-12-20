-- What an object is for, and the focus point a light is aimed at. Neither
-- says what the node looks like or where it hangs.
--
-- A light outlives its focus point, so the link is cleared and not cascaded.
-- `delete_nodes` clears it itself; the key's action is for a download.
ALTER TABLE venue_nodes ADD COLUMN role TEXT
    CHECK (role IS NULL OR (kind = 'piece' AND role IN ('truss', 'video_screen', 'focus_point')));
ALTER TABLE venue_nodes ADD COLUMN focus_id TEXT
    CHECK (focus_id IS NULL OR kind = 'fixture')
    REFERENCES venue_nodes(id) ON DELETE SET NULL DEFERRABLE INITIALLY DEFERRED;

CREATE INDEX idx_venue_nodes_focus ON venue_nodes(focus_id) WHERE focus_id IS NOT NULL;
