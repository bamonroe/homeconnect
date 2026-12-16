//! homeconnect — a home-first, self-hosted comma connect server.
//!
//! Library crate: exposes the modules and the router builder so both the binary
//! and integration tests share one definition of the app.

pub mod access;
pub mod api;
pub mod athena;
pub mod auth;
pub mod cereal;
pub mod config;
pub mod db;
pub mod device_backup;
pub mod device_params;
pub mod device_patch;
pub mod device_update;
pub mod device_ssh;
pub mod denoise;
pub mod devsync;
pub mod error;
pub mod ignore;
pub mod ingest;
pub mod model_select;
pub mod models;
pub mod movie;
pub mod parse;
pub mod retention;
pub mod serve;
pub mod settings;
pub mod state;
pub mod storage;
pub mod subs;
pub mod sync_queue;
pub mod transcode;

use axum::routing::{get, post, put};
use axum::Router;
use std::sync::Arc;

use crate::config::Config;
use crate::state::AppState;

/// Build the application state from a config: open the DB (running migrations),
/// create the blob store, and initialise the athena connection manager.
pub async fn build_state(config: Config) -> anyhow::Result<AppState> {
    std::fs::create_dir_all(&config.data_dir)?;
    let pool = db::init(&config.db_url()).await?;
    let blobs = storage::BlobStore::new(config.blobs_dir());
    std::fs::create_dir_all(blobs.root())?;
    Ok(AppState {
        config: Arc::new(config),
        pool,
        blobs,
        athena: athena::ConnectionManager::default(),
        sync_queue: sync_queue::SyncQueue::default(),
        movie_queue: movie::MovieQueue::default(),
    })
}

/// The full HTTP router (all device + browse + auth routes).
pub fn router(state: AppState) -> Router {
    use tower_http::services::{ServeDir, ServeFile};
    use tower_http::trace::TraceLayer;

    // SPA: serve built assets from web_dir, falling back to index.html so
    // client-side routes resolve.
    let index = state.config.web_dir.join("index.html");
    let spa = ServeDir::new(&state.config.web_dir).fallback(ServeFile::new(index));

    Router::new()
        .route("/health", get(health))
        .route("/onboard.sh", get(api::onboard::onboard_script))
        .route("/v1/onboard/defaults", get(api::onboard::onboard_defaults))
        // local user auth
        .route("/v1/auth/login", post(api::users::login))
        .route("/v1/me", get(api::users::me))
        .route("/v1/me/password", post(api::users::change_my_password))
        .route("/v1/admin/users", get(api::users::list_users).post(api::users::create_user))
        .route(
            "/v1/admin/users/{identity}",
            post(api::users::update_user).delete(api::users::delete_user),
        )
        .route("/v1/admin/users/{identity}/password", post(api::users::admin_set_password))
        // device registration + pairing
        // openpilot's api_get() builds "<host>/<endpoint>" and registration
        // passes a trailing slash ("v2/pilotauth/"), so accept both spellings.
        .route("/v2/pilotauth", post(api::v2::pilotauth))
        .route("/v2/pilotauth/", post(api::v2::pilotauth))
        .route("/v2/pilotpair", post(api::v2::pilotpair))
        .route("/v2/pilotpair/", post(api::v2::pilotpair))
        // upload URL issuance
        .route("/v1.4/{dongle_id}/upload_url", get(api::v1::upload_url))
        .route("/v1.4/{dongle_id}/upload_url/", get(api::v1::upload_url))
        .route("/v1/{dongle_id}/upload_urls", post(api::v1::upload_urls))
        .route("/v1/{dongle_id}/upload_urls/", post(api::v1::upload_urls))
        // device info
        .route("/v1.1/devices/{dongle_id}", get(api::v1::device_info))
        .route("/v1.1/devices/{dongle_id}/stats", get(api::v1::device_stats))
        .route("/v1/devices/{dongle_id}/location", get(api::v1::device_location))
        // user browse
        .route("/v1/me/devices", get(api::v1::my_devices))
        .route("/v1/me/stats", get(api::v1::my_stats))
        .route("/v1/me/paths", get(api::v1::my_paths))
        .route("/v1/me/unpaired_devices", get(api::v1::unpaired_devices))
        .route("/v1/devices/{dongle_id}/claim", post(api::v1::claim_device))
        .route("/v1/devices/{dongle_id}/sync", post(api::devsync::sync_now))
        .route("/v1/devices/{dongle_id}/params", get(api::device_params::get_params).post(api::device_params::set_param))
        .route("/v1/devices/{dongle_id}/update", get(api::device_update::get_update).post(api::device_update::post_update))
        .route("/v1/devices/{dongle_id}/patches", get(api::device_patch::get_patches).post(api::device_patch::post_patch))
        .route("/v1/devices/{dongle_id}/model", get(api::device_params::get_model).post(api::device_params::set_model))
        .route("/v1/devices/{dongle_id}/backups", get(api::device_backup::list).post(api::device_backup::create))
        .route("/v1/devices/{dongle_id}/backups/{id}", get(api::device_backup::detail).delete(api::device_backup::delete))
        .route("/v1/devices/{dongle_id}/backups/{id}/restore", post(api::device_backup::restore))
        .route("/v1/devices/{dongle_id}/backups/{id}/restore-code", post(api::device_backup::restore_code))
        .route("/v1/restore/{code}", get(api::device_backup::redeem))
        .route("/v1/sync/queue", get(api::devsync::queue_stats))
        .route("/v1/movies/queue", get(api::v1::movie_queue))
        .route("/v1/route/{fullname}/sync", get(api::devsync::get_route_sync).post(api::devsync::set_route_sync))
        // admin: retention policy
        .route("/v1/admin/retention", get(api::settings::get_retention).post(api::settings::set_retention))
        .route("/v1/admin/retention/run", post(api::settings::run_retention))
        .route("/v1/admin/transcode", get(api::settings::get_transcode).post(api::settings::set_transcode))
        .route("/v1/admin/sync", get(api::settings::get_sync).post(api::settings::set_sync))
        .route("/v1/admin/encoding", get(api::settings::get_encoding).post(api::settings::set_encoding))
        .route("/v1/admin/encoding/reencode", post(api::settings::reencode_movies))
        .route("/v1/admin/subs", get(api::settings::get_subs).post(api::settings::set_subs))
        .route("/v1/admin/denoise", get(api::settings::get_denoise).post(api::settings::set_denoise))
        .route("/v1/admin/subs/rebuild", post(api::settings::rebuild_subs))
        .route("/v1/admin/cam-calib", get(api::settings::get_cam_calib).post(api::settings::set_cam_calib))
        .route("/v1/admin/ignore-rules", get(api::settings::get_ignore_rules).post(api::settings::set_ignore_rules))
        .route("/v1/devices/{dongle_id}/routes_segments", get(api::v1::routes_segments))
        .route("/v1/route/{fullname}/download", get(api::manage::download))
        .route("/v1/route/{fullname}/delete", post(api::manage::delete))
        .route("/v1/route/{fullname}/info", get(api::v1::route_info))
        .route("/v1/route/{fullname}/public", post(api::v1::set_route_public))
        .route("/v1/route/{fullname}/movies", get(api::v1::route_movies))
        .route("/v1/route/{fullname}/subs", get(api::v1::route_subs).post(api::v1::route_subs_action))
        .route("/v1/route/{fullname}/subs.vtt", get(serve::subs))
        .route("/v1/route/{fullname}/movie/{cam}", get(serve::movie).post(api::v1::route_movie_action))
        .route("/v1/route/{fullname}/{cam}", get(api::v1::camera_m3u8))
        .route("/v1/transcode/{dongle}/{timestamp}/{segment}/{file}", get(serve::transcode))
        .route("/v1/audio/{dongle}/{timestamp}/{segment}/{file}", get(serve::audio))
        // blob serving (Range-capable): 5-part (with type) and 4-part variants
        .route("/connectdata/{type}/{dongle}/{timestamp}/{segment}/{file}", get(serve::connectdata))
        .route("/connectdata/{dongle}/{timestamp}/{segment}/{file}", get(serve::connectdata_notype))
        // ingest (device PUTs uploads here)
        .route("/connectincoming/{dongle}/{timestamp}/{segment}/{file}", put(ingest::upload_driving))
        .route("/connectincoming/{dongle}/boot/{file}", put(ingest::upload_boot))
        .route("/connectincoming/{dongle}/crash/{log_id}/{commit}/{name}", put(ingest::upload_crash))
        // athena outbound websocket
        .route("/ws/v2/{dongle_id}", get(athena::ws_handler))
        .route("/ws/{dongle_id}", get(athena::ws_handler))
        // uploaded segments are large; the 2 MB default body cap would reject them.
        .layer(axum::extract::DefaultBodyLimit::disable())
        .layer(TraceLayer::new_for_http())
        // everything not matched above → the SPA (assets + index.html fallback).
        .fallback_service(spa)
        .with_state(state)
}

async fn health() -> &'static str {
    "ok"
}
