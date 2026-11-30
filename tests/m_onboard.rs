//! /onboard.sh serves a host-templated setup script, publicly (no auth).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use homeconnect::config::Config;
use tower::ServiceExt;

#[tokio::test]
async fn onboard_script_is_templated_and_public() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = Config::from_env();
    config.data_dir = tmp.path().to_path_buf();
    config.public_url = "http://hc.bam".into();
    config.tailnet_login_server = "https://headscale.example.com".into();
    let state = homeconnect::build_state(config).await.unwrap();
    let app = homeconnect::router(state);

    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/onboard.sh").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "served without auth");
    let ct = resp.headers().get("content-type").unwrap().to_str().unwrap().to_string();
    assert!(ct.contains("shellscript"), "content-type {ct}");
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let s = String::from_utf8_lossy(&body);
    assert!(s.starts_with("#!/usr/bin/env bash"));
    assert!(s.contains("HOST=\"http://hc.bam\""), "host baked in");
    assert!(s.contains("API_HOST=") && s.contains("ATHENA_HOST=") && s.contains("MAPS_HOST="));
    assert!(s.contains("DongleId"), "clears cached dongle");
    assert!(!s.contains("__HC_HOST__"), "placeholder substituted");

    // Tailscale option: flag handling + login-server templated in, no leftover
    // placeholders, and crucially no authkey baked into the public script.
    assert!(s.contains("--tailscale"), "tailscale option present");
    assert!(s.contains("--authkey"), "registers with an authkey at runtime");
    assert!(s.contains("TS_LOGIN=\"https://headscale.example.com\""), "login server baked in");
    assert!(!s.contains("__HC_TS_LOGIN__") && !s.contains("__HC_TS_VERSION__"), "ts placeholders substituted");
    assert!(!s.contains("tskey-"), "no authkey baked into the public script");
    // Post-reflash restore option: redeems a code at /v1/restore/<code>.
    assert!(s.contains("--restore") && s.contains("/v1/restore/$RESTORE_CODE"), "restore option present");

    // The command-builder defaults endpoint requires a logged-in user.
    let resp = app
        .oneshot(Request::builder().uri("/v1/onboard/defaults").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "defaults endpoint needs auth");
}
