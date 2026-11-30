//! Device settings backups (see `crate::device_backup`). Owner- or admin-only.

use axum::extract::{Path, State};
use axum::Json;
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
