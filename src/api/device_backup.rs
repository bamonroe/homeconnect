//! Device settings backups (see `crate::device_backup`). Owner- or admin-only.

use axum::extract::{Path, State};
use axum::http::header;
use axum::response::IntoResponse;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::access::can_manage_device;
use crate::auth::AuthUser;
use crate::device_backup;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

/// GET /v1/devices/:dongle/backups — stored backups, newest first.
pub async fn list(
    State(state): State<AppState>,
    Path(dongle): Path<String>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    let device = can_manage_device(&state, &user, &dongle).await?;
    let online = device.online == 1 && !device.last_addr.is_empty();
    Ok(Json(json!({
        "online": online,
        "backups": device_backup::list(&state, &dongle).await?,
        "restore_code": device_backup::latest_code(&state, &dongle).await?,
    })))
}

/// POST /v1/devices/:dongle/backups — back up now (device must be online).
pub async fn create(
    State(state): State<AppState>,
    Path(dongle): Path<String>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    let device = can_manage_device(&state, &user, &dongle).await?;
    if device.online == 0 || device.last_addr.is_empty() {
        return Err(AppError::BadRequest("device must be online to back it up".into()));
    }
    let (id, created) = device_backup::backup_now(&state, &dongle, &device.last_addr, "manual").await?;
    tracing::info!(user = %user.username, %dongle, id, created, "device backup requested");
    Ok(Json(json!({ "ok": true, "id": id, "created": created })))
}

/// GET /v1/devices/:dongle/backups/:id — what's in one backup (secrets masked).
pub async fn detail(
    State(state): State<AppState>,
    Path((dongle, id)): Path<(String, i64)>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    can_manage_device(&state, &user, &dongle).await?;
    let (row, snap) = device_backup::load(&state, &dongle, id).await?;
    Ok(Json(device_backup::detail(&row, &snap)))
}

/// DELETE /v1/devices/:dongle/backups/:id
pub async fn delete(
    State(state): State<AppState>,
    Path((dongle, id)): Path<(String, i64)>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    can_manage_device(&state, &user, &dongle).await?;
    device_backup::delete(&state, &dongle, id).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct RestoreReq {
    /// Reboot the comma afterwards so the settings take effect (default on).
    #[serde(default = "yes")]
    pub reboot: bool,
    /// Only report what would change.
    #[serde(default)]
    pub preview: bool,
}
fn yes() -> bool {
    true
}

/// POST /v1/devices/:dongle/backups/:id/restore — put a backup's settings and
/// model back on the device (online, car off). Returns what changed; with
/// `preview` only what would change.
pub async fn restore(
    State(state): State<AppState>,
    Path((dongle, id)): Path<(String, i64)>,
    AuthUser(user): AuthUser,
    Json(req): Json<RestoreReq>,
) -> AppResult<Json<Value>> {
    let device = can_manage_device(&state, &user, &dongle).await?;
    if device.online == 0 || device.last_addr.is_empty() {
        return Err(AppError::BadRequest("device must be online to restore to it".into()));
    }
    if req.preview {
        return Ok(Json(device_backup::preview(&state, &dongle, &device.last_addr, id).await?));
    }
    let report = device_backup::restore(&state, &dongle, &device.last_addr, id, req.reboot).await?;
    tracing::info!(user = %user.username, %dongle, id, "device backup restore");
    Ok(Json(report))
}

/// POST /v1/devices/:dongle/backups/:id/restore-code — a one-time code (24 h)
/// and the onboarding command that restores this backup onto a reflashed comma.
pub async fn restore_code(
    State(state): State<AppState>,
    Path((dongle, id)): Path<(String, i64)>,
    AuthUser(user): AuthUser,
) -> AppResult<Json<Value>> {
    can_manage_device(&state, &user, &dongle).await?;
    let (code, expires_at) = device_backup::issue_code(&state, &dongle, id).await?;
    tracing::info!(user = %user.username, %dongle, id, "restore code issued");
    let command = format!(
        "curl -fsSL {}/onboard.sh | bash -s -- --restore {code} --reboot",
        state.config.public_url
    );
    Ok(Json(json!({ "code": code, "expires_at": expires_at, "command": command })))
}

/// GET /v1/restore/:code — public; the code is the credential. Returns the
/// backup's tailscale files for `onboard.sh --restore` and arms the settings
/// restore for the device's next connect.
pub async fn redeem(State(state): State<AppState>, Path(code): Path<String>) -> AppResult<impl IntoResponse> {
    let body = device_backup::bundle(&state, &code).await?;
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body))
}
