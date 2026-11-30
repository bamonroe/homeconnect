//! The sync pull order: defaults (log, road video, raw log, then the full-res
//! cameras), round-trips through `/v1/admin/sync` cleaned and completed, and is
//! applied to the live queue at once (what's already queued is reordered). The
//! ordering itself is covered by `sync_queue`'s inline unit tests.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use homeconnect::config::Config;
use homeconnect::sync_queue::QueueItem;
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

fn item(ts: &str, file: &str) -> QueueItem {
    QueueItem {
        dongle: "d".into(),
        addr: "a".into(),
        ts: ts.into(),
        seg: 0,
        file: file.into(),
        key: format!("{ts}-{file}"),
    }
}

#[tokio::test]
async fn sync_order_round_trip_and_applies_to_queue() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = Config::from_env();
    config.data_dir = tmp.path().to_path_buf();
    let state = homeconnect::build_state(config).await.unwrap();
    let app = homeconnect::router(state.clone());
    homeconnect::api::users::create_user_row(&state, "admin", "password1", None, true).await.unwrap();
    let admin = login(&app, "admin").await;

    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/v1/admin/sync").header("Authorization", &admin).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let s = body_json(resp).await;
    assert_eq!(s["priority"], json!(["qlog", "qcamera", "rlog", "fcamera", "ecamera", "dcamera"]));
    assert_eq!(s["by_drive"], json!(false));

    state
        .sync_queue
        .enqueue(vec![
            item("00000001--a", "qlog.zst"),
            item("00000001--a", "fcamera.hevc"),
            item("00000002--b", "qcamera.ts"),
            item("00000002--b", "fcamera.hevc"),
        ])
        .await;

    let post = |body: Value| {
        let app = app.clone();
        let admin = admin.clone();
        async move {
            app.oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/admin/sync")
                    .header("Authorization", admin)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
        }
    };

    // Full-res front camera first; unknown/duplicate dropped, the rest appended.
    let resp = post(json!({"priority": ["fcamera", "bogus", "fcamera"]})).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let s = body_json(resp).await;
    assert_eq!(s["priority"], json!(["fcamera", "qlog", "qcamera", "rlog", "ecamera", "dcamera"]));
    let order: Vec<String> =
        state.sync_queue.detail().await.into_iter().map(|(ts, f, _)| format!("{ts}/{f}")).collect();
    assert_eq!(
        order,
        ["00000002--b/fcamera.hevc", "00000001--a/fcamera.hevc", "00000001--a/qlog.zst", "00000002--b/qcamera.ts"]
    );

    // Drive by drive: the newest drive is finished first.
    let s = body_json(post(json!({"by_drive": true})).await).await;
    assert_eq!(s["by_drive"], json!(true));
    let order: Vec<String> =
        state.sync_queue.detail().await.into_iter().map(|(ts, f, _)| format!("{ts}/{f}")).collect();
    assert_eq!(
        order,
        ["00000002--b/fcamera.hevc", "00000002--b/qcamera.ts", "00000001--a/fcamera.hevc", "00000001--a/qlog.zst"]
    );
}
