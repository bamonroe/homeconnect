-- One-time codes for putting a backup back after a reflash. The onboarding
-- script redeems the code for the backup's tailscale node state (so the comma
-- rejoins the tailnet as the same node); once the device reconnects,
-- homeconnect restores the settings + model over SSH and records `report`.
CREATE TABLE IF NOT EXISTS restore_codes (
  code       TEXT    PRIMARY KEY,
  dongle_id  TEXT    NOT NULL,
  backup_id  INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  fetched_at INTEGER,
  applied_at INTEGER,
  report     TEXT
);
CREATE INDEX IF NOT EXISTS restore_codes_dongle ON restore_codes (dongle_id, created_at);
