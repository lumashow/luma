-- Local-only recovery record. Keep the ordered transaction and attribution
-- when an atomic server upload is refused, independently of dismissed notices.
CREATE TABLE sync_rejected_transactions (
    id TEXT PRIMARY KEY,
    operations_json TEXT NOT NULL,
    status INTEGER NOT NULL,
    body TEXT NOT NULL,
    at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
