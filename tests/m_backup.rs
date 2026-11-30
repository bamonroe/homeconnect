//! Device settings backups: store/dedupe/prune and the owner-only API. Capturing
//! and restoring go over SSH and are exercised against a real device, not here.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use homeconnect::config::Config;
use homeconnect::device_backup::{self as db, ModelRef, Snapshot, TS_STATE};
use serde_json::{json, Value};
use tower::ServiceExt;

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}
async fn jbody(r: axum::response::Response) -> Value {
    let b = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&b).unwrap_or(Value::Null)
}
async fn login(app: &axum::Router, user: &str) -> String {
    let r = app.clone().oneshot(
        Request::builder().method("POST").uri("/v1/auth/login")
            .header("content-type", "application/json")
            .body(Body::from(json!({"username":user,"password":"password1"}).to_string())).unwrap(),
    ).await.unwrap();
    jbody(r).await["access_token"].as_str().unwrap().to_string()
}
async fn call(app: &axum::Router, method: &str, uri: &str, jwt: &str) -> axum::response::Response {
    app.clone().oneshot(
        Request::builder().method(method).uri(uri)
            .header("authorization", format!("JWT {jwt}"))
            .body(Body::empty()).unwrap(),
    ).await.unwrap()
}

fn snap(mads: &str, ts: &str) -> Snapshot {
    let mut s = Snapshot::default();
    s.known_keys = vec!["Mads".into(), "SecOCKey".into()];
    s.params.insert("Mads".into(), b64(mads));
    s.params.insert("SecOCKey".into(), b64("deadbeef"));
    s.model = Some(ModelRef { short: "WMIV12".into(), name: "WMI V12".into() });
    s.files.insert("/data/continue.sh".into(), b64("#!/usr/bin/env bash\n"));
    s.files.insert(TS_STATE.into(), b64(ts));
    s.meta.insert("sp_version".into(), "2026.002.002".into());
    s.meta.insert("branch".into(), "release-mici".into());
    s
}

#[tokio::test]
async fn backups_dedupe_and_api() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = Config::from_env();
    config.data_dir = tmp.path().to_path_buf();
    let state = homeconnect::build_state(config).await.unwrap();
    let app = homeconnect::router(state.clone());

    let _ = homeconnect::api::users::create_user_row(&state, "alice", "password1", None, false).await.unwrap();
    let _ = homeconnect::api::users::create_user_row(&state, "bob", "password1", None, false).await.unwrap();
    let alice_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username='alice'")
        .fetch_one(&state.pool).await.unwrap();
    sqlx::query("INSERT INTO devices (dongle_id, public_key, owner_id, device_type, created_at) VALUES ('dev_a','k',?,'mici',0)")
        .bind(alice_id).execute(&state.pool).await.unwrap();

    // Same content (only the tailscale state moved) → one row, carrying the newest state.
    let (id1, new1) = db::store(&state, "dev_a", &snap("1", "ts-one"), "auto").await.unwrap();
    let (id2, new2) = db::store(&state, "dev_a", &snap("1", "ts-two"), "auto").await.unwrap();
    assert!(new1 && !new2);
    assert_eq!(id1, id2);
    let (_, kept) = db::load(&state, "dev_a", id1).await.unwrap();
    assert_eq!(kept.files.get(TS_STATE).unwrap(), &b64("ts-two"), "latest tailscale state kept");

    // A setting change → a new row.
    let (id3, new3) = db::store(&state, "dev_a", &snap("0", "ts-two"), "manual").await.unwrap();
    assert!(new3 && id3 != id1);

    let alice = login(&app, "alice").await;
    let bob = login(&app, "bob").await;

    let r = call(&app, "GET", "/v1/devices/dev_a/backups", &alice).await;
    assert_eq!(r.status(), StatusCode::OK);
    let v = jbody(r).await;
    let list = v["backups"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["id"], json!(id3), "newest first");
    assert_eq!(list[0]["reason"], json!("manual"));
    assert_eq!(list[0]["version"], json!("2026.002.002"));
    assert_eq!(list[0]["model"], json!("WMI V12"));
    assert_eq!(list[0]["tailscale"], json!(true));

    // Detail decodes settings but hides secrets + the tailscale identity.
    let v = jbody(call(&app, "GET", &format!("/v1/devices/dev_a/backups/{id3}"), &alice).await).await;
    assert_eq!(v["settings"]["Mads"], json!("0"));
    assert_eq!(v["settings"]["SecOCKey"], json!("(hidden)"));
    assert!(v["files"][TS_STATE].as_str().unwrap().contains("hidden"));
    assert!(!v.to_string().contains("ts-two") && !v.to_string().contains("deadbeef"));

    // Not bob's device; and manual backup needs the device online.
    assert_eq!(call(&app, "GET", "/v1/devices/dev_a/backups", &bob).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(call(&app, "POST", "/v1/devices/dev_a/backups", &alice).await.status(), StatusCode::BAD_REQUEST);

    // Delete.
    assert_eq!(call(&app, "DELETE", &format!("/v1/devices/dev_a/backups/{id1}"), &alice).await.status(), StatusCode::OK);
    assert_eq!(call(&app, "GET", &format!("/v1/devices/dev_a/backups/{id1}"), &alice).await.status(), StatusCode::NOT_FOUND);
}
