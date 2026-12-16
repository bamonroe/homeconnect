//! Serve stored blobs (camera/log segments + coords/events/sprite) with HTTP
//! Range support so the browser's video player can seek. Auth: public routes are
//! open; otherwise the device-view rules apply.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::access;
use crate::auth::Auth;
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use serde::Deserialize;

use crate::storage::blob_key;

/// Route-serve authorization: a public route is open to anyone; otherwise the
/// caller must be logged in and pass the device-view rules. Shared by every
/// blob/transcode/audio/movie handler.
async fn check_route_access(
    state: &AppState,
    fullname: &str,
    dongle: &str,
    auth: Option<Auth>,
) -> AppResult<()> {
    let is_public: Option<(i64,)> = sqlx::query_as("SELECT is_public FROM routes WHERE fullname = ?")
        .bind(fullname)
        .fetch_optional(&state.pool)
        .await?;
    if matches!(is_public, Some((1,))) {
        return Ok(());
    }
    let auth = auth.ok_or_else(|| AppError::Unauthorized("login required".into()))?;
    if !access::can_view_route(state, &auth, dongle).await? {
        return Err(AppError::Forbidden("not authorized for this route".into()));
    }
    Ok(())
}

fn content_type(file: &str) -> &'static str {
    let lower = file.to_ascii_lowercase();
    if lower.ends_with(".ts") {
        "video/mp2t"
    } else if lower.ends_with(".m3u8") {
        "application/vnd.apple.mpegurl"
    } else if lower.ends_with(".mp4") || lower.ends_with(".m4s") {
        "video/mp4"
    } else if lower.ends_with(".hevc") {
        "video/h265"
    } else if lower.ends_with(".json") {
        "application/json"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".bz2") {
        "application/x-bzip2"
    } else if lower.ends_with(".zst") {
        "application/zstd"
    } else {
        "application/octet-stream"
    }
}

/// Parse a single-range `Range: bytes=start-end` header against a known length.
/// Returns (start, end_inclusive). Multi-range is not supported (returns None).
fn parse_range(headers: &HeaderMap, len: u64) -> Option<(u64, u64)> {
    let raw = headers.get(header::RANGE)?.to_str().ok()?;
    let spec = raw.strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (s, e) = spec.split_once('-')?;
    let (start, end) = match (s.trim(), e.trim()) {
        ("", "") => return None,
        ("", suffix) => {
            // last N bytes
            let n: u64 = suffix.parse().ok()?;
            let n = n.min(len);
            (len - n, len - 1)
        }
        (start, "") => (start.parse().ok()?, len - 1),
        (start, end) => (start.parse().ok()?, end.parse::<u64>().ok()?.min(len - 1)),
    };
    if start > end || start >= len {
        return None;
    }
    Some((start, end))
}

/// GET /connectdata/:type/:dongle/:timestamp/:segment/:file (type is cosmetic).
pub async fn connectdata(
    State(state): State<AppState>,
    Path((_ty, dongle, timestamp, segment, file)): Path<(String, String, String, i64, String)>,
    auth: Option<Auth>,
    headers: HeaderMap,
) -> AppResult<Response> {
    serve_blob(state, dongle, timestamp, segment, file, auth, headers).await
}

/// GET /connectdata/:dongle/:timestamp/:segment/:file (no type prefix; used for
/// coords.json / events.json / sprite.jpg).
pub async fn connectdata_notype(
    State(state): State<AppState>,
    Path((dongle, timestamp, segment, file)): Path<(String, String, i64, String)>,
    auth: Option<Auth>,
    headers: HeaderMap,
) -> AppResult<Response> {
    serve_blob(state, dongle, timestamp, segment, file, auth, headers).await
}

async fn serve_blob(
    state: AppState,
    dongle: String,
    timestamp: String,
    segment: i64,
    file: String,
    auth: Option<Auth>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let fullname = format!("{dongle}|{timestamp}");
    check_route_access(&state, &fullname, &dongle, auth).await?;

    let key = blob_key(&dongle, &timestamp, segment, &file);
    let path = state.blobs.path_for(&key);
    serve_file(&path, content_type(&file), &headers).await
}

/// GET /v1/transcode/:dongle/:timestamp/:segment/:file — serve an on-demand
/// H.264 transcode of a full-res/driver camera segment (cached on disk).
pub async fn transcode(
    State(state): State<AppState>,
    Path((dongle, timestamp, segment, file)): Path<(String, String, i64, String)>,
    auth: Option<Auth>,
    headers: HeaderMap,
) -> AppResult<Response> {
    // Same auth as blob serving.
    let fullname = format!("{dongle}|{timestamp}");
    check_route_access(&state, &fullname, &dongle, auth).await?;

    let cam = file.strip_suffix(".ts").unwrap_or(&file);
    let path = crate::transcode::ensure_transcode(&state, &dongle, &timestamp, segment, cam).await?;
    serve_file(&path, "video/mp2t", &headers).await
}

/// GET /v1/audio/:dongle/:timestamp/:segment/:file — extracted audio track.
pub async fn audio(
    State(state): State<AppState>,
    Path((dongle, timestamp, segment, _file)): Path<(String, String, i64, String)>,
    auth: Option<Auth>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let fullname = format!("{dongle}|{timestamp}");
    check_route_access(&state, &fullname, &dongle, auth).await?;
    let path = crate::transcode::ensure_audio(&state, &dongle, &timestamp, segment).await?;
    serve_file(&path, "video/mp2t", &headers).await
}

/// GET /v1/route/:fullname/movie/:cam — serve a pre-built, stitched, audio-muxed
/// MP4 for one camera of a drive (Range-capable). `cam` may be `qcamera.mp4` or
/// bare `qcamera`. 404 until the background builder has produced it.
pub async fn movie(
    State(state): State<AppState>,
    Path((fullname, cam)): Path<(String, String)>,
    auth: Option<Auth>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let (dongle, timestamp) = crate::storage::split_fullname(&fullname)?;
    check_route_access(&state, &fullname, dongle, auth).await?;

    let stem = cam.strip_suffix(".mp4").unwrap_or(&cam);
    if !crate::movie::MOVIE_CAMS.contains(&stem) {
        return Err(AppError::BadRequest("unknown camera".into()));
    }
    let key = crate::movie::movie_key(dongle, timestamp, stem);
    let path = state.blobs.path_for(&key);
    serve_file(&path, "video/mp4", &headers).await
}

/// GET /v1/route/:fullname/subs.vtt — the drive's whisper transcript, attached
/// to the movie as a `<track>`. Same access rules as the movie it captions, so a
/// public share link carries its subtitles. 404 until it's been transcribed.
pub async fn subs(
    State(state): State<AppState>,
    Path(fullname): Path<String>,
    auth: Option<Auth>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let (dongle, timestamp) = crate::storage::split_fullname(&fullname)?;
    check_route_access(&state, &fullname, dongle, auth).await?;
    let path = state.blobs.path_for(&crate::subs::subs_key(dongle, timestamp));
    serve_file(&path, "text/vtt; charset=utf-8", &headers).await
}

/// Query for the clip endpoint: which camera, and the time range (seconds from
/// the start of the drive).
#[derive(Deserialize)]
pub struct ClipQuery {
    pub cam: Option<String>,
    pub start: Option<f64>,
    pub end: Option<f64>,
}

/// GET /v1/route/:fullname/clip?cam=&start=&end= — cut a time range out of the
/// drive's stitched movie into a standalone MP4. Re-encoded so the cut is
/// frame-accurate (a stream copy would start at the previous keyframe) and the
/// file plays/seeks anywhere.
pub async fn clip(
    State(state): State<AppState>,
    Path(fullname): Path<String>,
    Query(q): Query<ClipQuery>,
    auth: Option<Auth>,
) -> AppResult<Response> {
    let (dongle, timestamp) = crate::storage::split_fullname(&fullname)?;
    check_route_access(&state, &fullname, dongle, auth).await?;

    let cam = q.cam.as_deref().unwrap_or("qcamera").to_string();
    if !crate::movie::MOVIE_CAMS.contains(&cam.as_str()) {
        return Err(AppError::BadRequest("unknown camera".into()));
    }
    let start = q.start.unwrap_or(0.0).max(0.0);
    let end = q.end.ok_or_else(|| AppError::BadRequest("end is required".into()))?;
    if !end.is_finite() || !start.is_finite() || end <= start + 0.1 {
        return Err(AppError::BadRequest("end must be after start".into()));
    }
    if end - start > 600.0 {
        return Err(AppError::BadRequest("clip too long (max 10 minutes)".into()));
    }

    let path = state
        .blobs
        .path_for(&crate::movie::movie_key(dongle, timestamp, &cam));
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return Err(AppError::NotFound(
            "no stitched movie for this camera yet — sync the drive and let it encode".into(),
        ));
    }

    // MP4 can't be written to a pipe (not seekable), so encode to a temp file
    // first and hand back the bytes. Small files, short clips.
    let tmp = std::env::temp_dir().join(format!("hc-clip-{}.mp4", uuid::Uuid::new_v4()));
    let tmp_s = tmp.to_string_lossy().to_string();
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(300),
        tokio::process::Command::new("ffmpeg")
            .args([
                "-nostdin", "-hide_banner", "-loglevel", "error", "-y",
                "-ss", &format!("{start:.3}"),
                "-i", &path.to_string_lossy(),
                "-t", &format!("{:.3}", end - start),
                "-map", "0:v:0",
                // Audio is optional: drives recorded without the mic have none.
                "-map", "0:a:0?",
                "-c:v", "libx264", "-crf", "20", "-preset", "veryfast",
                "-pix_fmt", "yuv420p",
                "-c:a", "aac", "-b:a", "160k",
                "-f", "mp4", &tmp_s,
            ])
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await
    .map_err(|_| AppError::Other(anyhow::anyhow!("ffmpeg clip timed out")))?
    .map_err(|e| AppError::Other(e.into()))?;

    if !out.status.success() {
        let _ = tokio::fs::remove_file(&tmp).await;
        let msg = String::from_utf8_lossy(&out.stderr);
        return Err(AppError::Other(anyhow::anyhow!(
            "ffmpeg clip failed: {}",
            msg.trim()
        )));
    }
    let bytes = tokio::fs::read(&tmp)
        .await
        .map_err(|e| AppError::Other(e.into()))?;
    let _ = tokio::fs::remove_file(&tmp).await;

    let filename = format!("{timestamp}--{cam}--{start:.0}s-{end:.0}s.mp4");
    Ok((
        [
            (header::CONTENT_TYPE, "video/mp4".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
        ],
        bytes,
    )
        .into_response())
}

/// Stream a file from disk with HTTP Range support (206 when requested).
async fn serve_file(path: &std::path::Path, ct: &str, headers: &HeaderMap) -> AppResult<Response> {
    let mut f = match tokio::fs::File::open(path).await {
        Ok(f) => f,
        Err(_) => return Err(AppError::NotFound("file not found".into())),
    };
    let len = f.metadata().await.map_err(|e| AppError::Other(e.into()))?.len();

    if let Some((start, end)) = parse_range(headers, len) {
        let chunk = end - start + 1;
        f.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(|e| AppError::Other(e.into()))?;
        let body = Body::from_stream(ReaderStream::new(f.take(chunk)));
        return Ok((
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_TYPE, ct.to_string()),
                (header::ACCEPT_RANGES, "bytes".to_string()),
                (header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}")),
                (header::CONTENT_LENGTH, chunk.to_string()),
            ],
            body,
        )
            .into_response());
    }

    let body = Body::from_stream(ReaderStream::new(f));
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, ct.to_string()),
            (header::ACCEPT_RANGES, "bytes".to_string()),
            (header::CONTENT_LENGTH, len.to_string()),
        ],
        body,
    )
        .into_response())
}
