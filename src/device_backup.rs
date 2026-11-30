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

// ── Restore ──────────────────────────────────────────────────────────────────

/// What a restore would change on the device.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// `(key, base64 value)` to write.
    pub writes: Vec<(String, String)>,
    /// Keys set now that weren't set when the backup was taken (back to default).
    pub resets: Vec<String>,
    pub unchanged: Vec<String>,
    /// `(key, why)` not restored.
    pub skipped: Vec<(String, String)>,
}

fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Diff a backup against the device's current state. Only keys the *running*
/// build still flags `BACKUP` (or `EXTRA_KEYS`) are touched, so settings a newer
/// version dropped or renamed are reported instead of written blind.
pub fn plan(saved: &Snapshot, current: &Snapshot) -> Plan {
    let b64 = base64::engine::general_purpose::STANDARD;
    let allowed = |k: &str| {
        !SKIP_KEYS.contains(&k)
            && (EXTRA_KEYS.contains(&k) || current.known_keys.iter().any(|x| x == k))
    };
    let mut p = Plan::default();
    for (k, v) in &saved.params {
        if !valid_key(k) || b64.decode(v).is_err() {
            p.skipped.push((k.clone(), "unreadable in the backup".into()));
        } else if !allowed(k) {
            p.skipped.push((k.clone(), "not a setting in this version".into()));
        } else if current.params.get(k) == Some(v) {
            p.unchanged.push(k.clone());
        } else {
            p.writes.push((k.clone(), v.clone()));
        }
    }
    for k in current.params.keys() {
        let known_then = saved.known_keys.iter().any(|x| x == k) || EXTRA_KEYS.contains(&k.as_str());
        if known_then && !saved.params.contains_key(k) && allowed(k) && valid_key(k) {
            p.resets.push(k.clone());
        }
    }
    p
}

/// Shell applying a plan with openpilot's atomic param write; prints `FAIL key`
/// for anything that didn't land. Keys are validated identifiers and values are
/// base64 (no quotes), so both are safe inside the quoting used here.
fn apply_script(p: &Plan) -> String {
    let mut s = String::from(
        "w() { T=$(mktemp /data/params/.tmp_value_XXXXXX) && printf '%s' \"$2\" | base64 -d > \"$T\" && \
         flock /data/params/.lock mv \"$T\" \"/data/params/d/$1\" && chmod 600 \"/data/params/d/$1\" || echo \"FAIL $1\"; }\n\
         r() { flock /data/params/.lock rm -f \"/data/params/d/$1\" || echo \"FAIL $1\"; }\n",
    );
    for (k, v) in &p.writes {
        s.push_str(&format!("w {k} '{v}'\n"));
    }
    for k in &p.resets {
        s.push_str(&format!("r {k}\n"));
    }
    s.push_str("true\n");
    s
}

/// What to do about the driving model.
#[derive(Debug, Clone, PartialEq)]
enum ModelStep {
    Unchanged,
    Default,
    /// Select catalog `index` (or look it up once the catalog has downloaded).
    Select(Option<i64>, ModelRef),
}

fn find_model(catalog: &Value, want: &ModelRef) -> Option<i64> {
    catalog.get("available")?.as_array()?.iter().find_map(|m| {
        let short = m.get("short").and_then(Value::as_str).unwrap_or("");
        let name = m.get("name").and_then(Value::as_str).unwrap_or("");
        ((!want.short.is_empty() && short == want.short) || (!want.name.is_empty() && name == want.name))
            .then(|| m.get("index").and_then(Value::as_i64))
            .flatten()
    })
}

fn catalog_empty(catalog: &Value) -> bool {
    catalog.get("available").and_then(Value::as_array).is_none_or(|a| a.is_empty())
}

/// What restoring backup `id` would change, without touching the device.
pub async fn preview(state: &AppState, dongle: &str, addr: &str, id: i64) -> AppResult<Value> {
    let (_, saved) = load(state, dongle, id).await?;
    let current = capture(state, addr).await?;
    let p = plan(&saved, &current);
    let b64 = base64::engine::general_purpose::STANDARD;
    let text = |v: Option<&String>| -> String {
        v.and_then(|v| b64.decode(v).ok())
            .map(|raw| String::from_utf8(raw).map(|s| if s.len() > 120 { format!("({} bytes)", s.len()) } else { s })
                .unwrap_or_else(|_| "(binary)".into()))
            .unwrap_or_else(|| "(default)".into())
    };
    let hide = |k: &str, v: String| if SECRET_KEYS.contains(&k) { "(hidden)".to_string() } else { v };
    let model_name = |m: &Option<ModelRef>| m.as_ref().map(|m| m.name.clone()).unwrap_or_else(|| "default model".into());
    Ok(json!({
        "changes": p.writes.iter().map(|(k, v)| json!({
            "key": k, "now": hide(k, text(current.params.get(k))), "backup": hide(k, text(Some(v))),
        })).chain(p.resets.iter().map(|k| json!({
            "key": k, "now": hide(k, text(current.params.get(k))), "backup": "(default)",
        }))).collect::<Vec<_>>(),
        "unchanged": p.unchanged.len(),
        "skipped": p.skipped.iter().map(|(k, why)| json!({ "key": k, "why": why })).collect::<Vec<_>>(),
        "model": { "now": model_name(&current.model), "backup": model_name(&saved.model) },
    }))
}

/// Put a backup back on the device: settings now (car must be off), then — in
/// the background — the driving model (waiting for the catalog and the
/// download, since a reboot cancels a model download) and, if asked, a reboot so
/// everything takes effect. A `pre-restore` backup is taken first, so a restore
/// can itself be undone.
pub async fn restore(state: &AppState, dongle: &str, addr: &str, id: i64, reboot: bool) -> AppResult<Value> {
    let (_, saved) = load(state, dongle, id).await?;
    crate::device_update::require_offroad(state, addr).await?;
    let current = capture(state, addr).await?;
    store(state, dongle, &current, "pre-restore").await?;

    let p = plan(&saved, &current);
    let mut failed: Vec<String> = Vec::new();
    if !p.writes.is_empty() || !p.resets.is_empty() {
        let out = device_ssh::run(state, addr, &apply_script(&p)).await?;
        failed = out.lines().filter_map(|l| l.strip_prefix("FAIL ")).map(str::to_string).collect();
    }

    let (step, model_note) = match (&saved.model, &current.model) {
        (None, None) => (ModelStep::Unchanged, "default model (unchanged)".to_string()),
        (None, Some(_)) => (ModelStep::Default, "switching back to the default model".to_string()),
        (Some(m), Some(c)) if c.short == m.short => (ModelStep::Unchanged, format!("{} (unchanged)", m.name)),
        (Some(m), _) => {
            let catalog = crate::model_select::get_models(state, addr).await.unwrap_or(Value::Null);
            match find_model(&catalog, m) {
                Some(i) => (ModelStep::Select(Some(i), m.clone()), format!("switching to {} (downloading)", m.name)),
                None if catalog_empty(&catalog) => (
                    ModelStep::Select(None, m.clone()),
                    format!("{}: waiting for the model list to download", m.name),
                ),
                None => (ModelStep::Unchanged, format!("{} isn't offered by this version — pick a model in Device settings", m.name)),
            }
        }
    };

    let _ = crate::device_params::refresh(state, dongle, addr).await;
    let changed = !p.writes.is_empty() || !p.resets.is_empty() || step != ModelStep::Unchanged;
    let will_reboot = reboot && changed;
    {
        let (st, a) = (state.clone(), addr.to_string());
        tokio::spawn(async move { finish(&st, &a, step, will_reboot).await });
    }
    tracing::info!(dongle, id, writes = p.writes.len(), resets = p.resets.len(), "device backup restored");
    Ok(json!({
        "written": p.writes.iter().map(|(k, _)| k.clone()).filter(|k| !failed.contains(k)).collect::<Vec<_>>(),
        "reset": p.resets,
        "unchanged": p.unchanged.len(),
        "skipped": p.skipped.iter().map(|(k, why)| json!({ "key": k, "why": why })).collect::<Vec<_>>(),
        "failed": failed,
        "model": model_note,
        "reboot": will_reboot,
    }))
}

/// Background tail of a restore: the model switch, then the reboot.
async fn finish(state: &AppState, addr: &str, step: ModelStep, reboot: bool) {
    use std::time::Duration;
    let tick = Duration::from_secs(10);
    match step {
        ModelStep::Unchanged => {}
        ModelStep::Default => {
            if let Err(e) = crate::model_select::use_default(state, addr).await {
                tracing::warn!("restore: default model: {e}");
            }
        }
        ModelStep::Select(index, want) => {
            // Wait (up to 5 min) for the catalog if it hasn't been fetched yet.
            let mut index = index;
            for _ in 0..30 {
                if index.is_some() {
                    break;
                }
                tokio::time::sleep(tick).await;
                if let Ok(c) = crate::model_select::get_models(state, addr).await {
                    index = find_model(&c, &want);
                    if index.is_none() && !catalog_empty(&c) {
                        break;
                    }
                }
            }
            let Some(i) = index else {
                tracing::warn!(model = %want.name, "restore: model not in the device's catalog");
                return finish_reboot(state, addr, reboot).await;
            };
            if let Err(e) = crate::model_select::select(state, addr, i).await {
                tracing::warn!("restore: model select: {e}");
                return finish_reboot(state, addr, reboot).await;
            }
            // A reboot clears the pending download, so wait (up to 15 min) for
            // the device to activate the model before rebooting.
            for _ in 0..90 {
                tokio::time::sleep(tick).await;
                let active = device_ssh::run(state, addr, &format!("cat /data/params/d/{MODEL_KEY} 2>/dev/null | base64 -w0"))
                    .await
                    .ok()
                    .and_then(|b| parse_model(b.trim()));
                if active.is_some_and(|m| m.short == want.short) {
                    tracing::info!(model = %want.name, "restore: model active");
                    break;
                }
            }
        }
    }
    finish_reboot(state, addr, reboot).await;
}

async fn finish_reboot(state: &AppState, addr: &str, reboot: bool) {
    if reboot {
        if let Err(e) = crate::device_update::reboot(state, addr).await {
            tracing::warn!("restore: reboot skipped: {e}");
        }
    }
}

// ── After a reflash: restore codes ───────────────────────────────────────────

/// How long a restore code can be redeemed, and how long after redeeming the
/// settings restore keeps waiting for the device to reconnect.
const CODE_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const APPLY_WINDOW_MS: i64 = 2 * 24 * 60 * 60 * 1000;

/// Issue a one-time code for restoring backup `id` onto a freshly flashed device.
pub async fn issue_code(state: &AppState, dongle: &str, id: i64) -> AppResult<(String, i64)> {
    load(state, dongle, id).await?;
    let code = uuid::Uuid::new_v4().simple().to_string();
    let now = now_millis();
    sqlx::query(
        "INSERT INTO restore_codes (code, dongle_id, backup_id, created_at, expires_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&code)
    .bind(dongle)
    .bind(id)
    .bind(now)
    .bind(now + CODE_TTL_MS)
    .execute(&state.pool)
    .await?;
    Ok((code, now + CODE_TTL_MS))
}

/// Redeem a code (from `onboard.sh --restore`): the tailscale files to put back,
/// as `V name value` / `F path base64` lines. Marks the code fetched, which arms
/// the settings restore for the device's next connect.
pub async fn bundle(state: &AppState, code: &str) -> AppResult<String> {
    let row: Option<(String, i64)> = sqlx::query_as(
        "SELECT dongle_id, backup_id FROM restore_codes WHERE code = ? AND expires_at > ? AND applied_at IS NULL",
    )
    .bind(code)
    .bind(now_millis())
    .fetch_optional(&state.pool)
    .await?;
    let (dongle, id) = row.ok_or_else(|| AppError::NotFound("unknown or expired restore code".into()))?;
    let (_, snap) = load(state, &dongle, id).await?;
    sqlx::query("UPDATE restore_codes SET fetched_at = ? WHERE code = ?")
        .bind(now_millis())
        .bind(code)
        .execute(&state.pool)
        .await?;
    tracing::info!(dongle, id, "restore code redeemed");
    Ok(render_bundle(&snap))
}

fn render_bundle(snap: &Snapshot) -> String {
    let mut out = String::new();
    if let Some(v) = snap.meta.get("ts_version") {
        out.push_str(&format!("V\tts_version\t{v}\n"));
    }
    for (path, b64) in &snap.files {
        if path == TS_STATE || path == "/data/tailscale/up.sh" {
            out.push_str(&format!("F\t{path}\t{b64}\n"));
        }
    }
    out
}

/// The newest restore code for a device, for the UI.
pub async fn latest_code(state: &AppState, dongle: &str) -> AppResult<Value> {
    let row: Option<(i64, i64, i64, Option<i64>, Option<i64>, Option<String>)> = sqlx::query_as(
        "SELECT backup_id, created_at, expires_at, fetched_at, applied_at, report FROM restore_codes \
         WHERE dongle_id = ? ORDER BY created_at DESC LIMIT 1",
    )
    .bind(dongle)
    .fetch_optional(&state.pool)
    .await?;
    Ok(match row {
        None => Value::Null,
        Some((backup_id, created_at, expires_at, fetched_at, applied_at, report)) => json!({
            "backup_id": backup_id,
            "created_at": created_at,
            "expires_at": expires_at,
            "fetched_at": fetched_at,
            "applied_at": applied_at,
            "report": report.and_then(|r| serde_json::from_str::<Value>(&r).ok()),
        }),
    })
}

/// A redeemed code whose settings restore hasn't run yet.
async fn pending_code(state: &AppState, dongle: &str) -> Option<(String, i64)> {
    sqlx::query_as(
        "SELECT code, backup_id FROM restore_codes WHERE dongle_id = ? AND fetched_at IS NOT NULL \
         AND applied_at IS NULL AND fetched_at > ? ORDER BY fetched_at DESC LIMIT 1",
    )
    .bind(dongle)
    .bind(now_millis() - APPLY_WINDOW_MS)
    .fetch_optional(&state.pool)
    .await
    .ok()
    .flatten()
}

/// The reflashed device is back: restore the settings + model and reboot. The
/// device may still be starting up (no `IsOffroad` yet), so retry for a while.
async fn apply_pending(state: &AppState, dongle: &str, addr: &str, code: &str, id: i64) {
    for attempt in 0..10 {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        match restore(state, dongle, addr, id, true).await {
            Ok(report) => {
                let _ = sqlx::query("UPDATE restore_codes SET applied_at = ?, report = ? WHERE code = ?")
                    .bind(now_millis())
                    .bind(report.to_string())
                    .bind(code)
                    .execute(&state.pool)
                    .await;
                tracing::info!(dongle, id, "post-reflash restore applied");
                return;
            }
            Err(e) => tracing::warn!(dongle, id, attempt, "post-reflash restore: {e}"),
        }
    }
}

/// On athena connect: finish a post-reflash restore if one is armed, else back
/// up if the last check is over an hour old.
pub async fn on_connect(state: &AppState, dongle: &str) {
    let Ok(Some(d)) = crate::access::load_device(state, dongle).await else { return };
    if d.last_addr.is_empty() {
        return;
    }
    if let Some((code, id)) = pending_code(state, dongle).await {
        // Not backing up first: the fresh install's defaults aren't worth a row.
        return apply_pending(state, dongle, &d.last_addr, &code, id).await;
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
    #[test]
    fn plan_respects_the_running_versions_keys() {
        let mut saved = Snapshot::default();
        saved.known_keys = vec!["Mads".into(), "IsMetric".into(), "OldThing".into(), "Brightness".into()];
        saved.params.insert("Mads".into(), b64("1"));
        saved.params.insert("IsMetric".into(), b64("0"));
        saved.params.insert("OldThing".into(), b64("1"));
        saved.params.insert("SunnylinkEnabled".into(), b64("1"));
        saved.params.insert("bad key".into(), b64("1"));
        let mut cur = Snapshot::default();
        cur.known_keys = vec!["Mads".into(), "IsMetric".into(), "Brightness".into(), "NewThing".into()];
        cur.params.insert("Mads".into(), b64("0"));
        cur.params.insert("IsMetric".into(), b64("0"));
        cur.params.insert("Brightness".into(), b64("50"));
        cur.params.insert("NewThing".into(), b64("1"));
        let p = plan(&saved, &cur);
        let w: Vec<&str> = p.writes.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(w, vec!["Mads", "SunnylinkEnabled"]);
        assert_eq!(p.unchanged, vec!["IsMetric"]);
        // Brightness was a known key but unset in the backup → back to default;
        // NewThing didn't exist then → left alone.
        assert_eq!(p.resets, vec!["Brightness"]);
        let sk: Vec<&str> = p.skipped.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(sk, vec!["OldThing", "bad key"]);
        let script = apply_script(&p);
        assert!(script.contains(&format!("w Mads '{}'", b64("1"))));
        assert!(script.contains("r Brightness"));
        assert!(!script.contains("bad key"));
    }

    #[test]
    fn finds_models_by_short_or_name() {
        let cat = json!({"available": [
            {"index": 53, "short": "WMIV12", "name": "WMI V12 (January 13, 2026)"},
            {"index": 80, "short": "SCM2", "name": "Smoked Cheddar Model (November 24, 2026)"},
        ]});
        let want = |s: &str, n: &str| ModelRef { short: s.into(), name: n.into() };
        assert_eq!(find_model(&cat, &want("WMIV12", "")), Some(53));
        assert_eq!(find_model(&cat, &want("RENAMED", "Smoked Cheddar Model (November 24, 2026)")), Some(80));
        assert_eq!(find_model(&cat, &want("NOPE", "Nope")), None);
        assert!(catalog_empty(&json!({"available": []})) && catalog_empty(&Value::Null));
    }
    #[test]
    fn bundle_only_carries_tailscale() {
        let mut s = Snapshot::default();
        s.meta.insert("ts_version".into(), "1.98.4".into());
        s.files.insert(TS_STATE.into(), b64("state"));
        s.files.insert("/data/tailscale/up.sh".into(), b64("up"));
        s.files.insert("/data/continue.sh".into(), b64("cont"));
        s.params.insert("SecOCKey".into(), b64("secret"));
        let out = render_bundle(&s);
        assert!(out.contains("V\tts_version\t1.98.4\n"));
        assert!(out.contains(&format!("F\t{TS_STATE}\t{}\n", b64("state"))));
        assert!(out.contains("/data/tailscale/up.sh"));
        assert!(!out.contains("continue.sh") && !out.contains(&b64("secret")));
    }
}
