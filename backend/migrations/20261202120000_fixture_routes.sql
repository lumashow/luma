-- Which device plays a fixture that is not driven over DMX: a laser
-- projector's DAC, a Hue light's bridge (docs/design/hue.md). This machine's
-- wiring, like `dmx_routes`: never synced. `laser_routes` held the first
-- kind alone; its rows move here. They are local, not a projection of the
-- server, so a local migration may carry them.
CREATE TABLE fixture_routes (
    -- A fixture is played by one device.
    fixture_id TEXT PRIMARY KEY NOT NULL,
    device_kind TEXT NOT NULL CHECK (device_kind IN ('ether-dream', 'hue')),
    -- Ether Dream: the MAC address it broadcasts. Hue: the bridge's id.
    device_id TEXT NOT NULL,
    -- Which thing on the device, when it holds several: a Hue light's
    -- entertainment service id. A DAC plays one projector and has none.
    target TEXT,
    device_name TEXT,
    -- Ether Dream: the `ip:port` to connect to until the DAC is heard on the
    -- network.
    address TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    CHECK ((device_kind = 'hue') = (target IS NOT NULL))
);

INSERT INTO fixture_routes (fixture_id, device_kind, device_id, device_name, address, created_at, updated_at)
SELECT fixture_id, device_kind, device_id, device_name, address, created_at, updated_at
FROM laser_routes;

DROP TABLE laser_routes;
