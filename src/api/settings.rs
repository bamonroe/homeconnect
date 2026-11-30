//! Admin settings: view/edit the retention policy and storage stats.

use std::collections::BTreeMap;

use axum::extract::State;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::{AppError, AppResult};
use crate::retention::{self, Limits};
use crate::state::AppState;
use crate::transcode;

fn require_admin(user: &crate::models::User) -> AppResult<()> {
    if user.is_admin == 0 {
        return Err(AppError::Forbidden("admin required".into()));
    }
    Ok(())
}

/// Distinguish "field absent" (leave alone) from an explicit `null` (clear it):
/// plain `Option` collapses both to `None`, so nesting one keeps them apart.
fn double_option<'de, D, T>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Deserialize::deserialize(de).map(Some)
}

/// GET /v1/admin/retention — per-type policy + storage usage (total and per type).
pub async fn get_retention(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    let p = retention::load_policy(&state).await;
    let bytes = retention::storage_bytes(&state).await;
    let type_bytes = retention::type_bytes(&state).await;
    let (routes,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM routes")
        .fetch_one(&state.pool)
        .await
        .unwrap_or((0,));
    Ok(Json(json!({
        "max_gb": p.max_gb,
        "types": p.types,
        "type_bytes": type_bytes,
        "storage_bytes": bytes,
        "storage_gb": (bytes as f64) / 1_000_000_000.0,
        "route_count": routes,
    })))
}

#[derive(Deserialize)]
pub struct RetentionReq {
    pub max_gb: Option<f64>,
    /// Limits for some or all types; omitted types are left as they are.
    pub types: Option<BTreeMap<String, Limits>>,
}

/// POST /v1/admin/retention — update the whole-store cap and/or per-type limits
/// (0 = unlimited). Partial: only the fields/types given change.
pub async fn set_retention(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(req): Json<RetentionReq>,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    let mut p = retention::load_policy(&state).await;
    if let Some(gb) = req.max_gb {
        if !(gb >= 0.0 && gb.is_finite()) {
            return Err(AppError::BadRequest("max_gb must be >= 0".into()));
        }
        p.max_gb = gb;
    }
    for (t, lim) in req.types.unwrap_or_default() {
        if !crate::storage::DATA_TYPES.contains(&t.as_str()) {
            return Err(AppError::BadRequest(format!("unknown data type: {t}")));
        }
        if !lim.is_valid() {
            return Err(AppError::BadRequest(format!("{t}: values must be >= 0")));
        }
        p.types.insert(t, lim);
    }
    retention::save_policy(&state, &p).await?;
    Ok(Json(json!({ "ok": true, "max_gb": p.max_gb, "types": p.types })))
}

/// POST /v1/admin/retention/run — run a retention pass now.
pub async fn run_retention(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    let r = retention::run_once(&state).await?;
    Ok(Json(json!(r)))
}

/// GET /v1/admin/sync — automatic-sync on/off + loop interval.
pub async fn get_sync(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    Ok(Json(sync_json(&state).await))
}

/// The drive-sync settings, plus the network each device was last seen on.
async fn sync_json(state: &AppState) -> Value {
    json!({
        "enabled": crate::devsync::is_enabled(state).await,
        "interval_secs": crate::devsync::get_interval(state).await,
        "types": crate::devsync::get_sync_types(state).await,
        "all_types": crate::devsync::all_types(),
        "autoprune": crate::devsync::is_autoprune_enabled(state).await,
        "road_enabled": crate::devsync::is_road_enabled(state).await,
        "road_types": crate::devsync::get_road_types(state).await,
        "home_networks": crate::devsync::get_home_networks(state).await,
        "hotspot_networks": crate::devsync::get_hotspot_networks(state).await,
        "networks": crate::devsync::networks_seen(),
        "priority": crate::devsync::get_priority(state).await,
        "by_drive": crate::devsync::is_by_drive(state).await,
    })
}

#[derive(Deserialize)]
pub struct SyncSettings {
    pub enabled: Option<bool>,
    pub interval_secs: Option<u64>,
    pub types: Option<Vec<String>>,
    pub autoprune: Option<bool>,
    /// On-the-road profile: on/off, the types it syncs, and the home Wi-Fi names.
    pub road_enabled: Option<bool>,
    pub road_types: Option<Vec<String>>,
    pub home_networks: Option<Vec<String>>,
    pub hotspot_networks: Option<Vec<String>>,
    /// Pull order: data types most wanted first, and/or drive by drive.
    pub priority: Option<Vec<String>>,
    pub by_drive: Option<bool>,
}

/// POST /v1/admin/sync — update the on/off toggle and/or loop interval (runtime;
/// persists). Either field may be omitted.
pub async fn set_sync(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(req): Json<SyncSettings>,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    if let Some(on) = req.enabled {
        crate::devsync::set_enabled(&state, on).await?;
        tracing::info!(user = %user.username, "sync {}", if on { "enabled" } else { "disabled" });
    }
    if let Some(secs) = req.interval_secs {
        crate::devsync::set_interval(&state, secs).await?;
        tracing::info!(user = %user.username, "sync interval set to {secs}s");
    }
    if let Some(types) = &req.types {
        crate::devsync::set_sync_types(&state, types).await?;
        tracing::info!(user = %user.username, "sync types set to {:?}", types);
    }
    if let Some(on) = req.autoprune {
        crate::devsync::set_autoprune(&state, on).await?;
        tracing::info!(user = %user.username, "device autoprune {}", if on { "on" } else { "off" });
    }
    if let Some(on) = req.road_enabled {
        crate::devsync::set_road_enabled(&state, on).await?;
        tracing::info!(user = %user.username, "on-the-road sync profile {}", if on { "on" } else { "off" });
    }
    if let Some(types) = &req.road_types {
        crate::devsync::set_road_types(&state, types).await?;
        tracing::info!(user = %user.username, "on-the-road sync types set to {:?}", types);
    }
    if let Some(nets) = &req.home_networks {
        crate::devsync::set_home_networks(&state, nets).await?;
        tracing::info!(user = %user.username, count = nets.len(), "home networks set");
    }
    if let Some(nets) = &req.hotspot_networks {
        crate::devsync::set_hotspot_networks(&state, nets).await?;
        tracing::info!(user = %user.username, count = nets.len(), "hotspot networks set");
    }
    if req.priority.is_some() || req.by_drive.is_some() {
        crate::devsync::set_priority(&state, req.priority.as_deref(), req.by_drive).await?;
        tracing::info!(user = %user.username, "sync order set to {:?} by_drive={:?}", req.priority, req.by_drive);
    }
    let mut out = sync_json(&state).await;
    out["ok"] = json!(true);
    Ok(Json(out))
}

/// GET /v1/admin/encoding — background movie-encoder on/off + sweep interval +
/// how movies are encoded (resolution/quality/preset).
pub async fn get_encoding(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    let mut out = crate::movie::encode_settings_json(&state).await;
    if let Some(o) = out.as_object_mut() {
        o.insert("enabled".into(), json!(crate::movie::is_enabled(&state).await));
        o.insert("interval_secs".into(), json!(crate::movie::get_interval(&state).await));
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct EncodingSettings {
    pub enabled: Option<bool>,
    pub interval_secs: Option<u64>,
    pub scale: Option<String>,
    pub crf: Option<u32>,
    pub preset: Option<String>,
}

/// POST /v1/admin/encoding — update the encoder toggle, sweep interval, and/or the
/// encode settings (runtime; the builder reads them each build). Any field may be
/// omitted. Changing encode settings affects future builds — use the re-encode
/// endpoint to rebuild existing movies.
pub async fn set_encoding(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(req): Json<EncodingSettings>,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    if let Some(on) = req.enabled {
        crate::movie::set_enabled(&state, on).await?;
        tracing::info!(user = %user.username, "movie encoding {}", if on { "enabled" } else { "disabled" });
    }
    if let Some(secs) = req.interval_secs {
        crate::movie::set_interval(&state, secs).await?;
        tracing::info!(user = %user.username, "movie sweep interval set to {secs}s");
    }
    if req.scale.is_some() || req.crf.is_some() || req.preset.is_some() {
        crate::movie::set_encode_settings(&state, req.scale.as_deref(), req.crf, req.preset.as_deref()).await?;
        tracing::info!(user = %user.username, "movie encode settings updated");
    }
    get_encoding(State(state), AuthUser(user)).await
}

/// POST /v1/admin/encoding/reencode — rebuild all (non-disabled) movies with the
/// current settings.
pub async fn reencode_movies(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    let cleared = crate::movie::reencode_all(&state).await;
    tracing::info!(user = %user.username, cleared, "movie re-encode all");
    Ok(Json(json!({ "ok": true, "cleared": cleared })))
}

/// GET /v1/admin/subs — subtitle generation settings (+ whether the configured
/// whisper server answers) and how many drives are transcribed so far.
pub async fn get_subs(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    let mut out = crate::subs::settings_json(&state).await;
    let (done,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM subs WHERE bytes > 0")
        .fetch_one(&state.pool)
        .await
        .unwrap_or((0,));
    out["transcribed"] = json!(done);
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct SubsReq {
    pub enabled: Option<bool>,
    pub whisper_url: Option<String>,
}

/// POST /v1/admin/subs — toggle subtitle generation / point at a whisper server.
pub async fn set_subs(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(req): Json<SubsReq>,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    if let Some(url) = req.whisper_url.as_deref() {
        crate::subs::set_whisper_url(&state, url).await?;
    }
    if let Some(on) = req.enabled {
        crate::subs::set_enabled(&state, on).await?;
    }
    tracing::info!(user = %user.username, ?req.enabled, "subtitles settings updated");
    Ok(Json(crate::subs::settings_json(&state).await))
}

/// POST /v1/admin/subs/rebuild — drop every transcript so they're regenerated
/// (e.g. after switching the whisper model). User-deleted ones stay deleted.
pub async fn rebuild_subs(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    let cleared = crate::subs::rebuild_all(&state).await;
    tracing::info!(user = %user.username, cleared, "subtitles rebuild all");
    Ok(Json(json!({ "ok": true, "cleared": cleared })))
}

/// GET /v1/admin/ignore-rules — the drive ignore rules (DNF: OR of AND-conditions).
pub async fn get_ignore_rules(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    Ok(Json(json!({ "rules": crate::ignore::rules_json(&state).await })))
}

#[derive(Deserialize)]
pub struct IgnoreRulesReq {
    pub rules: Vec<crate::ignore::Rule>,
}

/// POST /v1/admin/ignore-rules — replace the ignore rules.
pub async fn set_ignore_rules(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(req): Json<IgnoreRulesReq>,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    crate::ignore::save_rules(&state, &req.rules).await?;
    tracing::info!(user = %user.username, rules = req.rules.len(), "ignore rules updated");
    Ok(Json(json!({ "ok": true, "rules": crate::ignore::rules_json(&state).await })))
}

/// GET /v1/admin/cam-calib — saved road-camera calibration for the model overlay
/// (effective qcamera intrinsics + small rpy offsets). Defaults if unset.
pub async fn get_cam_calib(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    let v = crate::settings::get(&state, "cam_calib").await;
    // Per-camera calibration. `h` = camera height above the road (m), added to the
    // path/lead z so they sit on the road. qcamera/fcamera pinhole; ecamera fisheye
    // (equidistant). qcamera is a uniform downscale of the 1928x1208 sensor (f 2648).
    let mut out = json!({
        "qcamera": {"fisheye": false, "fx": 722.4, "fy": 722.4, "cx": 263.0, "cy": 165.0, "pitch": 0.0, "yaw": 0.0, "roll": 0.0, "h": 1.2},
        "fcamera": {"fisheye": false, "fx": 1846.0, "fy": 1846.0, "cx": 672.0, "cy": 380.0, "pitch": 0.0, "yaw": 0.0, "roll": 0.0, "h": 1.2},
        "ecamera": {"fisheye": true, "fx": 395.0, "fy": 395.0, "cx": 672.0, "cy": 380.0, "pitch": 0.0, "yaw": 0.0, "roll": 0.0, "h": 1.2}
    });
    if let Some(mut saved) = v.and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
        // Legacy flat format (pre per-camera) → treat as the qcamera profile.
        if saved.get("qcamera").is_none() && saved.get("fx").is_some() {
            saved = json!({ "qcamera": saved });
        }
        if let (Some(o), Some(s)) = (out.as_object_mut(), saved.as_object()) {
            for (cam, cv) in s {
                let entry = o.entry(cam.clone()).or_insert_with(|| json!({}));
                if let (Some(eo), Some(so)) = (entry.as_object_mut(), cv.as_object()) {
                    for (k, val) in so {
                        eo.insert(k.clone(), val.clone());
                    }
                }
            }
        }
    }
    Ok(Json(out))
}

/// POST /v1/admin/cam-calib — save the calibration (stored verbatim as JSON).
pub async fn set_cam_calib(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(body): Json<Value>,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    let s = serde_json::to_string(&body).unwrap_or_else(|_| "{}".into());
    crate::settings::set(&state, "cam_calib", &s).await?;
    Ok(Json(json!({ "ok": true })))
}

/// GET /v1/admin/transcode — current device + the selectable list.
pub async fn get_transcode(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    let current = match transcode::current_device(&state).await {
        Some(d) => d,
        None => "cpu".to_string(),
    };
    let devices = transcode::list_devices().await;
    Ok(Json(json!({ "current": current, "devices": devices })))
}

#[derive(Deserialize)]
pub struct TranscodeReq {
    pub device: String,
}

/// POST /v1/admin/transcode — set the encode/decode device.
pub async fn set_transcode(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(req): Json<TranscodeReq>,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    // Only accept "cpu" or a device the server actually enumerated.
    let valid = req.device == "cpu"
        || transcode::list_devices()
            .await
            .iter()
            .any(|d| d.value == req.device);
    if !valid {
        return Err(AppError::BadRequest("unknown transcode device".into()));
    }
    transcode::set_device(&state, &req.device).await?;
    Ok(Json(json!({ "ok": true, "device": req.device })))
}

/// GET /v1/admin/denoise — speech-enhancement settings (+ whether the configured
/// DeepFilterNet server answers).
pub async fn get_denoise(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    Ok(Json(crate::denoise::settings_json(&state).await))
}

#[derive(Deserialize)]
pub struct DenoiseReq {
    pub enabled: Option<bool>,
    pub denoise_url: Option<String>,
    /// Denoise strength cap in dB; `Some(None)` clears it (full enhancement).
    #[serde(default, deserialize_with = "crate::api::settings::double_option")]
    pub atten_db: Option<Option<f64>>,
}

/// POST /v1/admin/denoise — toggle enhancement / point at a denoise server.
/// Existing movies keep the audio they were built with; re-encode them to pick
/// the change up.
pub async fn set_denoise(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(req): Json<DenoiseReq>,
) -> AppResult<Json<Value>> {
    require_admin(&user)?;
    if let Some(url) = req.denoise_url.as_deref() {
        crate::denoise::set_denoise_url(&state, url).await?;
    }
    if let Some(on) = req.enabled {
        crate::denoise::set_enabled(&state, on).await?;
    }
    if let Some(atten) = req.atten_db {
        crate::denoise::set_atten_db(&state, atten).await?;
    }
    tracing::info!(user = %user.username, ?req.enabled, "denoise settings updated");
    Ok(Json(crate::denoise::settings_json(&state).await))
}
