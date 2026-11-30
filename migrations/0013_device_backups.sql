-- Device settings backups: snapshots of everything personal on the comma that a
-- reflash would wipe — the sunnypilot settings it marks BACKUP, the chosen
-- driving model, and homeconnect's own setup files (continue.sh, the SSH key,
-- tailscale). `data` is the JSON snapshot (param and file contents base64).
-- A new row is only written when the content changes; `checked_at` records the
-- last time the device still matched it.
CREATE TABLE IF NOT EXISTS device_backups (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  dongle_id  TEXT    NOT NULL,
  created_at INTEGER NOT NULL,
  checked_at INTEGER NOT NULL,
  reason     TEXT    NOT NULL,
  hash       TEXT    NOT NULL,
  version    TEXT    NOT NULL DEFAULT '',
  branch     TEXT    NOT NULL DEFAULT '',
  data       TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS device_backups_dongle ON device_backups (dongle_id, created_at);
