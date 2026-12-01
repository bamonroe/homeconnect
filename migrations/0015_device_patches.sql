-- Last-seen state of each homeconnect patch to the sunnypilot checkout on a
-- device (see src/device_patch.rs), re-checked whenever the device connects so
-- a software update that wiped a patch shows up. `state` is applied |
-- not_applied (applies cleanly) | conflict (the code changed; needs porting).
CREATE TABLE IF NOT EXISTS device_patches (
  dongle_id  TEXT    NOT NULL,
  name       TEXT    NOT NULL,
  state      TEXT    NOT NULL,
  git_commit TEXT    NOT NULL DEFAULT '',
  checked_at INTEGER NOT NULL,
  PRIMARY KEY (dongle_id, name)
);
