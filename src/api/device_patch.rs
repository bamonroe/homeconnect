//! homeconnect's patches to the device's sunnypilot checkout — see
//! `crate::device_patch`. Owner- or admin-only. Reading works offline (the
//! state recorded at the last connect); apply/revert need the device online
//! and the car off, and reboot the device.

use axum::extract::{Path, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::access::can_manage_device;
use crate::auth::AuthUser;
use crate::device_patch;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

/// GET /v1/devices/:dongle/patches — each patch's state: checked live when the
/// device is online, else the last recorded check.
pub async fn get_patches(
    State(state): State<AppState>,
    Path(dongle): Path<String>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    let device = can_manage_device(&state, &user, &dongle).await?;
    let online = device.online != 0 && !device.last_addr.is_empty();
    let patches = if online {
        match device_patch::check(&state, &dongle, &device.last_addr).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(%dongle, error = %e, "live patch check failed; showing the last one");
                device_patch::stored(&state, &dongle).await?
            }
        }
    } else {
        device_patch::stored(&state, &dongle).await?
    };
    Ok(Json(json!({ "online": online, "patches": patches })))
}

#[derive(Deserialize)]
pub struct PatchAction {
    pub name: String,
    /// `apply` | `revert`
    pub action: String,
    /// Reboot afterwards so the patched process restarts (default true).
    #[serde(default = "yes")]
    pub reboot: bool,
}
fn yes() -> bool {
    true
}

/// POST /v1/devices/:dongle/patches — apply or revert one patch.
pub async fn post_patch(
    State(state): State<AppState>,
    Path(dongle): Path<String>,
    AuthUser(user): AuthUser,
    Json(req): Json<PatchAction>,
) -> AppResult<Json<Value>> {
    let device = can_manage_device(&state, &user, &dongle).await?;
    let revert = match req.action.as_str() {
        "apply" => false,
        "revert" => true,
        _ => return Err(AppError::BadRequest("unknown patch action".into())),
    };
    if device_patch::find(&req.name).is_none() {
        return Err(AppError::BadRequest("unknown patch".into()));
    }
    if device.online == 0 || device.last_addr.is_empty() {
        return Err(AppError::BadRequest("device must be online to change a patch".into()));
    }
    let patches =
        device_patch::set_applied(&state, &dongle, &device.last_addr, &req.name, revert, req.reboot).await?;
    tracing::info!(user = %user.username, %dongle, patch = %req.name, action = %req.action, "device patch action");
    Ok(Json(json!({ "ok": true, "rebooting": req.reboot, "patches": patches })))
}
