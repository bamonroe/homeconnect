//! The on-the-road sync profile settings: off by default, round-trip through
//! `/v1/admin/sync`, cleaned on save (unknown types dropped, duplicate or blank
//! Wi-Fi names removed, SSIDs with commas kept whole), and admin-only. Which
//! profile applies to a scan is covered by `devsync`'s inline unit tests.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use homeconnect::config::Config;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn body_json(resp: axum::response::Response) -> Value {
    let b = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&b).unwrap_or(Value::Null)
}

async fn login(app: &axum::Router, user: &str) -> String {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(json!({"username": user, "password": "password1"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    format!("JWT {}", body_json(resp).await["access_token"].as_str().unwrap())
}

#[tokio::test]
async fn road_profile_settings_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = Config::from_env();
    config.data_dir = tmp.path().to_path_buf();
    let state = homeconnect::build_state(config).await.unwrap();
    let app = homeconnect::router(state.clone());
    homeconnect::api::users::create_user_row(&state, "admin", "password1", None, true).await.unwrap();
    homeconnect::api::users::create_user_row(&state, "bob", "password1", None, false).await.unwrap();
    let admin = login(&app, "admin").await;
    let bob = login(&app, "bob").await;

    let get = |auth: String| {
        let app = app.clone();
        async move {
            app.oneshot(
                Request::builder().uri("/v1/admin/sync").header("Authorization", auth).body(Body::empty()).unwrap(),
            )
            .await
            .unwrap()
        }
    };

    // Off by default, with nothing configured.
    let s = body_json(get(admin.clone()).await).await;
    assert_eq!(s["road_enabled"], json!(false));
    assert_eq!(s["road_types"], json!([]));
    assert_eq!(s["home_networks"], json!([]));
    assert_eq!(s["hotspot_networks"], json!([]));
    assert_eq!(s["networks"], json!({}));

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/admin/sync")
                .header("Authorization", &admin)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "road_enabled": true,
                        "road_types": ["rlog", "bogus"],
                        "home_networks": ["conch", " conch ", "", "Garage, 5G"],
                        "hotspot_networks": ["Bamorang", "Bamorang"],
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let s = body_json(resp).await;
    assert_eq!(s["road_enabled"], json!(true));
    assert_eq!(s["road_types"], json!(["rlog"]));
    assert_eq!(s["home_networks"], json!(["conch", "Garage, 5G"]));
    assert_eq!(s["hotspot_networks"], json!(["Bamorang"]));

    // Persisted, and the normal (home) settings are untouched.
    let before_types = s["types"].clone();
    let s = body_json(get(admin.clone()).await).await;
    assert_eq!(s["road_types"], json!(["rlog"]));
    assert_eq!(s["home_networks"], json!(["conch", "Garage, 5G"]));
    assert_eq!(s["hotspot_networks"], json!(["Bamorang"]));
    assert_eq!(s["types"], before_types);

    // Admin-only.
    assert_eq!(get(bob).await.status(), StatusCode::FORBIDDEN);
}
