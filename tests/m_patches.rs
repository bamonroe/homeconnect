//! Device code patches: the offline status view, owner-only access and input
//! validation. Checking and applying over SSH are exercised against a real
//! device (and the shell itself by `device_patch`'s inline tests), not here.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use homeconnect::config::Config;
use serde_json::{json, Value};
use tower::ServiceExt;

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
async fn call(app: &axum::Router, method: &str, uri: &str, jwt: &str, body: Option<Value>) -> axum::response::Response {
    let b = Request::builder().method(method).uri(uri).header("authorization", format!("JWT {jwt}"));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())),
        None => b.body(Body::empty()),
    };
    app.clone().oneshot(req.unwrap()).await.unwrap()
}

#[tokio::test]
async fn patches_status_and_access() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = Config::from_env();
    config.data_dir = tmp.path().to_path_buf();
    let state = homeconnect::build_state(config).await.unwrap();
    let app = homeconnect::router(state.clone());

    homeconnect::api::users::create_user_row(&state, "alice", "password1", None, false).await.unwrap();
    homeconnect::api::users::create_user_row(&state, "bob", "password1", None, false).await.unwrap();
    let alice_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username='alice'")
        .fetch_one(&state.pool).await.unwrap();
    sqlx::query("INSERT INTO devices (dongle_id, public_key, owner_id, device_type, created_at) VALUES ('dev_a','k',?,'mici',0)")
        .bind(alice_id).execute(&state.pool).await.unwrap();
    let alice = login(&app, "alice").await;
    let bob = login(&app, "bob").await;

    // Never checked: every known patch listed as unknown.
    let v = jbody(call(&app, "GET", "/v1/devices/dev_a/patches", &alice, None).await).await;
    assert_eq!(v["online"], json!(false));
    assert_eq!(v["patches"][0]["name"], json!("deleter-logs-last"));
    assert_eq!(v["patches"][0]["state"], json!("unknown"));

    // A recorded check (as on_connect leaves it) is shown while offline.
    sqlx::query("INSERT INTO device_patches (dongle_id, name, state, git_commit, checked_at) VALUES ('dev_a','deleter-logs-last','not_applied','2ee18a8',5)")
        .execute(&state.pool).await.unwrap();
    let v = jbody(call(&app, "GET", "/v1/devices/dev_a/patches", &alice, None).await).await;
    assert_eq!(v["patches"][0]["state"], json!("not_applied"));
    assert_eq!(v["patches"][0]["git_commit"], json!("2ee18a8"));
    assert_eq!(v["patches"][0]["checked_at"], json!(5));

    // Owner only; bad input and an offline device are refused before any SSH.
    assert_eq!(call(&app, "GET", "/v1/devices/dev_a/patches", &bob, None).await.status(), StatusCode::FORBIDDEN);
    let post = |b: Value| call(&app, "POST", "/v1/devices/dev_a/patches", &alice, Some(b));
    assert_eq!(post(json!({"name":"nope","action":"apply"})).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(post(json!({"name":"deleter-logs-last","action":"zap"})).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(post(json!({"name":"deleter-logs-last","action":"apply"})).await.status(), StatusCode::BAD_REQUEST);
}
