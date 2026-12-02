//! sunnypilot driving-model selection over SSH.
//!
//! Unlike the curated param allowlist (`device_params`), the model list is
//! dynamic: sunnypilot's ModelManager caches the catalog in
//! `ModelManager_ModelsCache` and the active choice in `ModelManager_ActiveBundle`
//! (note: the cache uses snake_case keys, the active bundle camelCase). Selecting
//! a model = write the bundle's `ref` (a commit hash from the catalog) to
//! `ModelManager_DownloadRef` (sunnypilot v2026.003+); the on-device manager then
//! downloads it, activates it (sets ActiveBundle), and clears the param. Older
//! builds took the integer index in `ModelManager_DownloadIndex` instead, so both
//! are written (each build ignores the other's key). Both params are cleared on
//! manager start, so a reboot cancels a download in flight. Removing ActiveBundle
//! reverts to the built-in default model.
//!
//! Caveats surfaced to the UI: switching downloads in the background (needs the
//! device online + connectivity), takes effect after a reboot, and a
//! cross-generation switch warrants a calibration reset.

use serde_json::{json, Value};

use crate::device_ssh;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

/// Unlikely-to-collide delimiter between the three param dumps.
const SEP: &str = "__HCmodelsep__";

/// The bundle's display folder. The live cache stores `overrides` as an object
/// (`{"folder": "Legacy Models", …}`); older/other dumps use a `[{key,value}]`
/// list — accept both, else every model lands in one unnamed group.
fn overrides_folder(ov: &Value) -> Option<&str> {
    match ov {
        Value::Object(m) => m.get("folder").and_then(Value::as_str),
        Value::Array(arr) => arr
            .iter()
            .find(|e| e.get("key").and_then(Value::as_str) == Some("folder"))
            .and_then(|e| e.get("value").and_then(Value::as_str)),
        _ => None,
    }
}

/// `generation` is a JSON *string* ("12") in the cache — take either form.
fn as_loose_i64(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// Read the active model + the selectable catalog + any in-flight selection.
pub async fn get_models(state: &AppState, addr: &str) -> AppResult<Value> {
    let cmd = format!(
        "for k in ModelManager_ActiveBundle ModelManager_ModelsCache ModelManager_DownloadIndex ModelManager_DownloadRef; \
         do cat /data/params/d/$k 2>/dev/null; printf '\\n{SEP}\\n'; done"
    );
    let out = device_ssh::run(state, addr, &cmd).await?;
    let parts: Vec<&str> = out.split(&format!("\n{SEP}\n")).collect();
    let active = parts.first().and_then(|s| serde_json::from_str::<Value>(s.trim()).ok());
    let cache = parts.get(1).and_then(|s| serde_json::from_str::<Value>(s.trim()).ok());
    let download_index = parts
        .get(2)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<i64>().ok());
    let download_ref = parts.get(3).map(|s| s.trim()).filter(|s| !s.is_empty());

    // Current model (null ⇒ built-in default). ActiveBundle uses camelCase.
    let current = active.as_ref().filter(|v| v.is_object()).map(|v| {
        let name = v.get("displayName").or_else(|| v.get("display_name")).and_then(Value::as_str).unwrap_or("");
        let short = v.get("internalName").or_else(|| v.get("short_name")).and_then(Value::as_str).unwrap_or("");
        json!({ "index": v.get("index").and_then(Value::as_i64), "name": name, "short": short })
    });

    // Selectable catalog: bundles that have a display name (others are internal).
    let mut available: Vec<Value> = Vec::new();
    if let Some(bundles) = cache.as_ref().and_then(|c| c.get("bundles")).and_then(Value::as_array) {
        for b in bundles {
            let Some(name) = b.get("display_name").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                continue;
            };
            let folder = b.get("overrides").and_then(overrides_folder).unwrap_or("");
            available.push(json!({
                "index": b.get("index").and_then(Value::as_i64),
                "ref": b.get("ref").and_then(Value::as_str).unwrap_or(""),
                "name": name,
                "short": b.get("short_name").and_then(Value::as_str).unwrap_or(""),
                "folder": folder,
                "gen": b.get("generation").and_then(as_loose_i64),
            }));
        }
    }
    available.sort_by(|a, b| b["index"].as_i64().unwrap_or(0).cmp(&a["index"].as_i64().unwrap_or(0)));
    // In-flight selection, as a catalog index (newer builds queue it by ref).
    let downloading = download_index.or_else(|| {
        let r = download_ref?;
        available.iter().find(|m| m["ref"].as_str() == Some(r)).and_then(|m| m["index"].as_i64())
    });

    Ok(json!({ "current": current, "available": available, "downloading": downloading }))
}

/// A catalog ref is a commit hash; anything else never reaches the shell.
fn valid_ref(r: &str) -> bool {
    !r.is_empty() && r.len() <= 64 && r.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Shell that atomically writes one param (openpilot's temp file + flock'd rename).
/// `key` is a constant and `value` is validated by the caller.
fn write_param(key: &str, value: &str) -> String {
    format!(
        "T=$(mktemp /data/params/.tmp_value_XXXXXX) && printf '%s' '{value}' > \"$T\" && \
         flock /data/params/.lock mv \"$T\" /data/params/d/{key} && chmod 600 /data/params/d/{key}"
    )
}

/// Queue a model switch: the on-device manager downloads + activates this bundle.
/// `index` is a catalog index; its `ref` is looked up in the device's catalog.
pub async fn select(state: &AppState, addr: &str, index: i64) -> AppResult<()> {
    if index < 0 {
        return Err(AppError::BadRequest("bad model index".into()));
    }
    let models = get_models(state, addr).await?;
    let bundle = models["available"]
        .as_array()
        .and_then(|a| a.iter().find(|m| m["index"].as_i64() == Some(index)))
        .ok_or_else(|| AppError::BadRequest("model not in the device's catalog".into()))?;
    let r = bundle["ref"].as_str().unwrap_or("");
    let mut cmd = write_param("ModelManager_DownloadIndex", &index.to_string());
    if valid_ref(r) {
        cmd = format!("{} && {cmd}", write_param("ModelManager_DownloadRef", r));
    }
    device_ssh::run(state, addr, &cmd).await?;
    tracing::info!(index, model_ref = r, "device model: switch queued");
    Ok(())
}

/// Revert to the built-in default model (remove the active bundle).
pub async fn use_default(state: &AppState, addr: &str) -> AppResult<()> {
    device_ssh::run(state, addr, "flock /data/params/.lock rm -f /data/params/d/ModelManager_ActiveBundle")
        .await?;
    tracing::info!("device model: reset to default");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_are_validated() {
        assert!(valid_ref("a95e2c25cae5fbf1afba7628bfb7acc4af59e0cc"));
        assert!(!valid_ref(""));
        assert!(!valid_ref("abc'; rm -rf /"));
        assert!(!valid_ref(&"a".repeat(65)));
    }

    #[test]
    fn param_write_targets_the_key() {
        let c = write_param("ModelManager_DownloadRef", "abc123");
        assert!(c.contains("printf '%s' 'abc123'"));
        assert!(c.contains("mv \"$T\" /data/params/d/ModelManager_DownloadRef &&"));
    }
}
