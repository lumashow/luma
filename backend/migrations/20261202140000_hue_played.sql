-- Whether a route's device plays its fixture. A Hue bridge streams to ten
-- lamps at once (docs/design/hue.md), so a venue with more of its lamps
-- says which it plays: a lamp that is not played keeps its fixture, its
-- place and its route, and is left to the room.
ALTER TABLE fixture_routes ADD COLUMN played INTEGER NOT NULL DEFAULT 1 CHECK (played IN (0, 1));

-- Until now a bridge played the first ten of a venue's lamps by fixture id
-- and left the rest out. Those stay left out. The table is this machine's,
-- not a projection of the server, so a local migration may write it.
UPDATE fixture_routes SET played = 0
WHERE device_kind = 'hue' AND fixture_id IN (
    SELECT fixture_id FROM (
        SELECT r.fixture_id,
               ROW_NUMBER() OVER (PARTITION BY f.venue_id, r.device_id ORDER BY r.fixture_id) AS place
        FROM fixture_routes r JOIN fixtures f ON f.id = r.fixture_id
        WHERE r.device_kind = 'hue'
    ) WHERE place > 10
);
