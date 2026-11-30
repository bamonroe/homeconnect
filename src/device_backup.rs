//! Device settings backups — everything personal on the comma that a reflash
//! (or a branch switch that won't reinstall cleanly) would wipe, kept on the
//! server so it can be put back.
//!
//! A snapshot holds:
//! - **settings**: every param the running build flags `BACKUP` in its own
//!   `common/params_keys.h` (sunnypilot maintains that list for its sunnylink
//!   backup, so it tracks each version), plus a few user settings it misses
//!   (`EXTRA_KEYS`). Learned values (`LiveDelay`) and the downloaded model
//!   catalog are left out (`SKIP_KEYS`).
//! - **the driving model**: by name (`ModelManager_ActiveBundle`), so a restore
//!   picks the same model from the new version's catalog.
//! - **homeconnect's setup files**: `continue.sh`, the device SSH key, and the
//!   tailscale bring-up script + node state (so the comma rejoins the tailnet as
//!   the same node, no new authkey). The tailscale state is a secret; it only
//!   leaves the server through a short-lived restore code (see `restore_codes`).
//!
//! Snapshots are taken on athena connect (at most hourly, and only stored when
//! something changed), before a software install/branch switch, before a
//! restore, and on demand.

use std::collections::BTreeMap;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::db::now_millis;
use crate::device_ssh;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

/// User settings sunnypilot doesn't flag `BACKUP` but that are still choices.
pub const EXTRA_KEYS: &[&str] = &["SunnylinkEnabled"];
/// `BACKUP`-flagged keys we don't keep: the model catalog is re-downloaded (and
/// is ~125 KB), and the learned steering delay should be relearned after a
/// reflash or version change.
pub const SKIP_KEYS: &[&str] = &["ModelManager_ModelsCache", "LiveDelay"];
/// Read separately: the active model, kept by name rather than restored raw.
const MODEL_KEY: &str = "ModelManager_ActiveBundle";
/// Tailscale node state. Changes on its own (key renewals), so it's left out of
/// the change hash; the newest backup just carries the latest copy.
pub const TS_STATE: &str = "/data/tailscale/state/tailscaled.state";
/// homeconnect-managed files captured (besides `TS_STATE`).
const FILES: &[&str] = &[
    "/data/continue.sh",
    "/data/homeconnect_authorized_key",
    "/data/tailscale/up.sh",
    "/data/tailscale/boot.sh",
];
/// Automatic snapshots: how often to re-check on connect, and how many to keep.
const AUTO_EVERY_MS: i64 = 60 * 60 * 1000;
const KEEP_PER_REASON: i64 = 30;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct ModelRef {
    pub short: String,
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// param key → base64 value (params can be binary).
    pub params: BTreeMap<String, String>,
    /// The chosen driving model; `None` = the build's default model.
    pub model: Option<ModelRef>,
    /// absolute path → base64 contents.
    pub files: BTreeMap<String, String>,
    /// sp_version, op_version, branch, commit, agnos, ts_version.
    pub meta: BTreeMap<String, String>,
    /// The `BACKUP` keys the running build knows (what a restore may write).
    pub known_keys: Vec<String>,
}

impl Snapshot {
    /// Content hash: settings + model + files, minus the tailscale state.
    pub fn hash(&self) -> String {
        let files: BTreeMap<&String, &String> =
            self.files.iter().filter(|(p, _)| p.as_str() != TS_STATE).collect();
        let canon = json!({ "params": self.params, "model": self.model, "files": files });
        hex::encode(Sha256::digest(canon.to_string().as_bytes()))
    }
}

/// One SSH round trip that dumps everything a snapshot needs as tab-separated
/// lines: `M name value` (meta), `K key` (a BACKUP key), `P key b64` (a param
/// value), `F path b64` (a file). Paths to the header files are searched for
/// because the repo layout moved between versions.
fn capture_script() -> String {
    let extra = EXTRA_KEYS.join(" ");
    let skip = SKIP_KEYS.join("|");
    let files = FILES.join(" ");
    format!(
        r#"P=/data/params/d
F=$(find /data/openpilot -maxdepth 3 -path '*common/params_keys.h' 2>/dev/null | head -1)
V=$(find /data/openpilot -maxdepth 4 -path '*sunnypilot/common/version.h' 2>/dev/null | head -1)
C=$(find /data/openpilot -maxdepth 3 -path '*common/version.h' -not -path '*sunnypilot*' 2>/dev/null | head -1)
m() {{ printf 'M\t%s\t%s\n' "$1" "$2"; }}
m sp_version "$(sed -nE 's/.*SUNNYPILOT_VERSION "([^"]*)".*/\1/p' "$V" 2>/dev/null)"
m op_version "$(sed -nE 's/.*COMMA_VERSION "([^"]*)".*/\1/p' "$C" 2>/dev/null)"
m branch "$(cat $P/GitBranch 2>/dev/null)"
m commit "$(head -c 12 $P/GitCommit 2>/dev/null)"
m agnos "$(cat /VERSION 2>/dev/null)"
m ts_version "$(/data/tailscale/tailscale version 2>/dev/null | head -1)"
KEYS=$([ -n "$F" ] && sed -nE 's/^[[:space:]]*\{{"([A-Za-z0-9_]+)",.*BACKUP.*/\1/p' "$F")
for k in $KEYS; do printf 'K\t%s\n' "$k"; done
for k in $KEYS {extra} {MODEL_KEY}; do
  case "$k" in {skip}) continue;; esac
  [ -f "$P/$k" ] && printf 'P\t%s\t%s\n' "$k" "$(base64 -w0 < "$P/$k")"
done
for f in {files}; do [ -f "$f" ] && printf 'F\t%s\t%s\n' "$f" "$(base64 -w0 < "$f")"; done
sudo -n test -f {TS_STATE} 2>/dev/null && printf 'F\t%s\t%s\n' {TS_STATE} "$(sudo -n cat {TS_STATE} | base64 -w0)"
true"#
    )
}

/// Parse `capture_script` output into a snapshot.
pub fn parse_capture(out: &str) -> Snapshot {
    let mut s = Snapshot::default();
    for line in out.lines() {
        let mut it = line.splitn(3, '\t');
        let (Some(kind), Some(a)) = (it.next(), it.next()) else { continue };
        let b = it.next().unwrap_or("").trim().to_string();
        match kind {
            "M" if !b.is_empty() => {
                s.meta.insert(a.to_string(), b);
            }
            "K" => s.known_keys.push(a.trim().to_string()),
            "P" if a == MODEL_KEY => s.model = parse_model(&b),
            "P" => {
                s.params.insert(a.to_string(), b);
            }
            "F" => {
                s.files.insert(a.to_string(), b);
            }
            _ => {}
        }
    }
    s
}

/// The active bundle (base64 JSON, camelCase) → its name. Empty/invalid ⇒ default model.
fn parse_model(b64: &str) -> Option<ModelRef> {
    let raw = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let v: Value = serde_json::from_slice(&raw).ok()?;
    let short = v.get("internalName").and_then(Value::as_str).unwrap_or("").to_string();
    let name = v.get("displayName").and_then(Value::as_str).unwrap_or("").to_string();
    (!short.is_empty() || !name.is_empty()).then_some(ModelRef { short, name })
}

/// Read the device's current state over SSH.
pub async fn capture(state: &AppState, addr: &str) -> AppResult<Snapshot> {
    let out = device_ssh::run(state, addr, &capture_script()).await?;
    let snap = parse_capture(&out);
    if snap.known_keys.is_empty() {
        return Err(AppError::Other(anyhow::anyhow!(
            "couldn't read the device's settings list (params_keys.h)"
        )));
    }
    Ok(snap)
}

/// Store a snapshot unless it matches the newest one, in which case that row is
/// just marked checked (and handed the latest tailscale state). Returns
/// `(id, created)`.
pub async fn store(state: &AppState, dongle: &str, snap: &Snapshot, reason: &str) -> AppResult<(i64, bool)> {
    let hash = snap.hash();
    let now = now_millis();
    let latest: Option<(i64, String, String)> = sqlx::query_as(
        "SELECT id, hash, data FROM device_backups WHERE dongle_id = ? ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(dongle)
    .fetch_optional(&state.pool)
    .await?;
    if let Some((id, h, data)) = latest {
        if h == hash {
            let mut kept: Snapshot = serde_json::from_str(&data).unwrap_or_default();
            if let Some(ts) = snap.files.get(TS_STATE) {
                kept.files.insert(TS_STATE.to_string(), ts.clone());
            }
            sqlx::query("UPDATE device_backups SET checked_at = ?, data = ? WHERE id = ?")
                .bind(now)
                .bind(serde_json::to_string(&kept).map_err(|e| AppError::Other(e.into()))?)
                .bind(id)
                .execute(&state.pool)
                .await?;
            return Ok((id, false));
        }
    }
    let data = serde_json::to_string(snap).map_err(|e| AppError::Other(e.into()))?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO device_backups (dongle_id, created_at, checked_at, reason, hash, version, branch, data) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(dongle)
    .bind(now)
    .bind(now)
    .bind(reason)
    .bind(&hash)
    .bind(snap.meta.get("sp_version").cloned().unwrap_or_default())
    .bind(snap.meta.get("branch").cloned().unwrap_or_default())
    .bind(data)
    .fetch_one(&state.pool)
    .await?;
    prune(state, dongle, reason).await?;
    tracing::info!(dongle, reason, id, "device backup stored");
    Ok((id, true))
}

/// Keep the newest `KEEP_PER_REASON` snapshots of each automatic kind; manual
/// ones are kept until deleted.
async fn prune(state: &AppState, dongle: &str, reason: &str) -> AppResult<()> {
    if reason == "manual" {
        return Ok(());
    }
    sqlx::query(
        "DELETE FROM device_backups WHERE dongle_id = ? AND reason = ? AND id NOT IN \
         (SELECT id FROM device_backups WHERE dongle_id = ? AND reason = ? ORDER BY created_at DESC, id DESC LIMIT ?)",
    )
    .bind(dongle)
    .bind(reason)
    .bind(dongle)
    .bind(reason)
    .bind(KEEP_PER_REASON)
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// Capture + store now.
pub async fn backup_now(state: &AppState, dongle: &str, addr: &str, reason: &str) -> AppResult<(i64, bool)> {
    let snap = capture(state, addr).await?;
    store(state, dongle, &snap, reason).await
}

/// Best-effort backup before something risky (software install, restore).
pub async fn backup_before(state: &AppState, dongle: &str, addr: &str, reason: &str) {
    if let Err(e) = backup_now(state, dongle, addr, reason).await {
        tracing::warn!(dongle, reason, "device backup failed: {e}");
    }
}

/// Load one backup, checking it belongs to `dongle`.
pub async fn load(state: &AppState, dongle: &str, id: i64) -> AppResult<(BackupRow, Snapshot)> {
    let row: Option<BackupRow> = sqlx::query_as(
        "SELECT id, created_at, checked_at, reason, version, branch, data FROM device_backups \
         WHERE dongle_id = ? AND id = ?",
    )
    .bind(dongle)
    .bind(id)
    .fetch_optional(&state.pool)
    .await?;
    let row = row.ok_or_else(|| AppError::NotFound("no such backup".into()))?;
    let snap = serde_json::from_str(&row.data).map_err(|e| AppError::Other(e.into()))?;
    Ok((row, snap))
}

#[derive(sqlx::FromRow)]
pub struct BackupRow {
    pub id: i64,
    pub created_at: i64,
    pub checked_at: i64,
    pub reason: String,
    pub version: String,
    pub branch: String,
    pub data: String,
}

/// Summary list for the UI, newest first.
pub async fn list(state: &AppState, dongle: &str) -> AppResult<Vec<Value>> {
    let rows: Vec<BackupRow> = sqlx::query_as(
        "SELECT id, created_at, checked_at, reason, version, branch, data FROM device_backups \
         WHERE dongle_id = ? ORDER BY created_at DESC, id DESC",
    )
    .bind(dongle)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let snap: Snapshot = serde_json::from_str(&r.data).unwrap_or_default();
            json!({
                "id": r.id,
                "created_at": r.created_at,
                "checked_at": r.checked_at,
                "reason": r.reason,
                "version": r.version,
                "branch": r.branch,
                "settings": snap.params.len(),
                "model": snap.model.as_ref().map(|m| m.name.clone()),
                "tailscale": snap.files.contains_key(TS_STATE),
            })
        })
        .collect())
}

/// Params whose values are never shown in the UI.
const SECRET_KEYS: &[&str] = &["SecOCKey"];

/// Full contents for the UI: settings decoded as text, secrets and the
/// tailscale state masked.
pub fn detail(row: &BackupRow, snap: &Snapshot) -> Value {
    let b64 = base64::engine::general_purpose::STANDARD;
    let show = |v: &str| -> String {
        match b64.decode(v) {
            Ok(raw) => match String::from_utf8(raw) {
                Ok(s) if s.len() <= 2000 => s,
                Ok(s) => format!("({} bytes)", s.len()),
                Err(e) => format!("({} bytes, binary)", e.into_bytes().len()),
            },
            Err(_) => "(unreadable)".into(),
        }
    };
    let params: BTreeMap<&String, String> = snap
        .params
        .iter()
        .map(|(k, v)| {
            let shown = if SECRET_KEYS.contains(&k.as_str()) { "(hidden)".to_string() } else { show(v) };
            (k, shown)
        })
        .collect();
    let files: BTreeMap<&String, String> = snap
        .files
        .iter()
        .map(|(p, v)| {
            let shown = if p == TS_STATE { "(tailscale node identity — hidden)".to_string() } else { show(v) };
            (p, shown)
        })
        .collect();
    json!({
        "id": row.id,
        "created_at": row.created_at,
        "checked_at": row.checked_at,
        "reason": row.reason,
        "meta": snap.meta,
        "model": snap.model,
        "settings": params,
        "files": files,
    })
}

pub async fn delete(state: &AppState, dongle: &str, id: i64) -> AppResult<()> {
    let r = sqlx::query("DELETE FROM device_backups WHERE dongle_id = ? AND id = ?")
        .bind(dongle)
        .bind(id)
        .execute(&state.pool)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound("no such backup".into()));
    }
    Ok(())
}

/// On athena connect: back up if the last check is over an hour old.
pub async fn on_connect(state: &AppState, dongle: &str) {
    let Ok(Some(d)) = crate::access::load_device(state, dongle).await else { return };
    if d.last_addr.is_empty() {
        return;
    }
    let last: Option<i64> =
        sqlx::query_scalar("SELECT MAX(checked_at) FROM device_backups WHERE dongle_id = ?")
            .bind(dongle)
            .fetch_one(&state.pool)
            .await
            .unwrap_or(None);
    if last.is_some_and(|t| now_millis() - t < AUTO_EVERY_MS) {
        return;
    }
    backup_before(state, dongle, &d.last_addr, "auto").await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(s: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(s)
    }

    #[test]
    fn parses_capture_output() {
        let bundle = r#"{"index": 53, "internalName": "WMIV12", "displayName": "WMI V12 (January 13, 2026)"}"#;
        let out = format!(
            "M\tsp_version\t2026.002.002\nM\tbranch\trelease-mici\nM\tts_version\t\n\
             K\tIsMetric\nK\tMads\n\
             P\tIsMetric\t{}\nP\tMads\t{}\nP\t{MODEL_KEY}\t{}\n\
             F\t/data/continue.sh\t{}\nF\t{TS_STATE}\t{}\n",
            b64("0"),
            b64("1"),
            b64(bundle),
            b64("#!/bin/bash\n"),
            b64("{}"),
        );
        let s = parse_capture(&out);
        assert_eq!(s.meta.get("sp_version").unwrap(), "2026.002.002");
        assert!(!s.meta.contains_key("ts_version"), "empty meta dropped");
        assert_eq!(s.known_keys, vec!["IsMetric", "Mads"]);
        assert_eq!(s.params.len(), 2, "model bundle isn't kept as a raw param");
        assert_eq!(s.model, Some(ModelRef { short: "WMIV12".into(), name: "WMI V12 (January 13, 2026)".into() }));
        assert_eq!(s.files.len(), 2);
    }

    #[test]
    fn hash_ignores_tailscale_state_only() {
        let mut a = Snapshot::default();
        a.params.insert("Mads".into(), b64("1"));
        a.files.insert(TS_STATE.into(), b64("one"));
        let mut b = a.clone();
        b.files.insert(TS_STATE.into(), b64("two"));
        b.meta.insert("commit".into(), "abc".into());
        assert_eq!(a.hash(), b.hash(), "tailscale state + meta don't count as a change");
        b.params.insert("Mads".into(), b64("0"));
        assert_ne!(a.hash(), b.hash(), "a setting change does");
        let mut c = a.clone();
        c.model = Some(ModelRef { short: "X".into(), name: "X".into() });
        assert_ne!(a.hash(), c.hash(), "so does a model change");
    }

    #[test]
    fn capture_script_skips_and_extras() {
        let s = capture_script();
        assert!(s.contains("ModelManager_ModelsCache|LiveDelay) continue"));
        assert!(s.contains("SunnylinkEnabled"));
        assert!(s.contains(TS_STATE));
    }
}
