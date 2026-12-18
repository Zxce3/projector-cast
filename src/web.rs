//! HTTP: the media server the projector pulls from, and the local control API + web remote.

use crate::app::App;
use crate::discover;
use crate::imagefx::ImageSettings;
use crate::screen::ScreenSettings;
use anyhow::Result;
use axum::{
    Json, Router,
    body::Body,
    extract::{Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tower_http::services::ServeDir;

// ------------------------------------------------------------------ media server

async fn fix_headers(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    tracing::debug!("media request {} {}", req.method(), path);
    let mut res = next.run(req).await;
    let ct = match path.rsplit('.').next() {
        Some("m3u8") => Some("application/vnd.apple.mpegurl"),
        Some("ts") => Some("video/mp2t"),
        Some("mp4") | Some("m4v") => Some("video/mp4"),
        _ => None,
    };
    if let Some(ct) = ct {
        res.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
    }
    if path.ends_with(".m3u8") {
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    }
    res
}

/// Live playlist with a valid target duration.
async fn live_playlist(State(app): State<Arc<App>>) -> Response {
    let path = app.www().join("live/live.m3u8");
    let Ok(mut text) = std::fs::read_to_string(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // ffmpeg rounds a 0.5 s target duration down to 0, which players reject: HLS wants a whole number >= 1
    let longest = text
        .lines()
        .filter_map(|l| l.strip_prefix("#EXTINF:"))
        .filter_map(|l| l.split(',').next()?.parse::<f64>().ok())
        .fold(0.0, f64::max);
    let target = (longest.ceil() as u32).max(1);
    text = text
        .lines()
        .map(|l| {
            if l.starts_with("#EXT-X-TARGETDURATION:") {
                format!("#EXT-X-TARGETDURATION:{target}")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    (
        [
            (header::CONTENT_TYPE, "application/vnd.apple.mpegurl"),
            (header::CACHE_CONTROL, "no-cache, no-store"),
        ],
        text,
    )
        .into_response()
}

pub async fn serve_media(app: Arc<App>) -> Result<()> {
    let router = Router::new()
        .route("/media/live/live.m3u8", get(live_playlist))
        .with_state(app.clone())
        .nest_service("/media", ServeDir::new(app.www()))
        .layer(middleware::from_fn(fix_headers));
    let l = tokio::net::TcpListener::bind(("0.0.0.0", app.media_port)).await?;
    axum::serve(l, router).await?;
    Ok(())
}

// ------------------------------------------------------------------ control API

struct ApiError(anyhow::Error);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{:#}", self.0) })),
        )
            .into_response()
    }
}
impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        ApiError(e.into())
    }
}
type Res = Result<Json<Value>, ApiError>;

fn ok() -> Res {
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PlayReq {
    src: String,
    #[serde(default, rename = "loop")]
    looping: bool,
    #[serde(default = "yes")]
    transcode: bool,
}
fn yes() -> bool {
    true
}
#[derive(Deserialize)]
struct SeekReq {
    seconds: f64,
}
#[derive(Deserialize)]
struct DeviceReq {
    host: String,
    #[serde(default)]
    name: Option<String>,
}

async fn ui() -> Html<&'static str> {
    Html(include_str!("ui/index.html"))
}
async fn logo() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/svg+xml")],
        include_str!("../assets/logo.svg"),
    )
}
async fn preview(Json(r): Json<ImageSettings>) -> Result<Response, ApiError> {
    let png = crate::imagefx::preview(&r).await?;
    Ok((
        [(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "no-store")],
        png,
    )
        .into_response())
}
async fn health() -> &'static str {
    "pcast"
}
async fn status(State(app): State<Arc<App>>) -> Json<Value> {
    let last = app.last_image().await;
    Json(json!({ "status": app.status(), "device_host": app.device_host(), "last_image": last }))
}
async fn devices() -> Res {
    let d = discover::discover(Duration::from_secs(3)).await?;
    Ok(Json(json!({ "devices": d })))
}
async fn set_device(State(app): State<Arc<App>>, Json(r): Json<DeviceReq>) -> Res {
    let d = discover::Device {
        name: r.name.unwrap_or_else(|| r.host.clone()),
        host: r.host,
        model: String::new(),
    };
    app.set_device(&d).await;
    ok()
}
async fn play(State(app): State<Arc<App>>, Json(r): Json<PlayReq>) -> Res {
    app.pick_device(None).await?;
    app.play(&r.src, r.looping, r.transcode).await?;
    ok()
}
async fn image(State(app): State<Arc<App>>, Json(r): Json<ImageSettings>) -> Res {
    app.pick_device(None).await?;
    app.show_image(r).await?;
    ok()
}
async fn screen(State(app): State<Arc<App>>, Json(r): Json<ScreenSettings>) -> Res {
    app.pick_device(None).await?;
    app.start_screen(r).await?;
    ok()
}
async fn pause(State(app): State<Arc<App>>) -> Res {
    app.pause().await?;
    ok()
}
async fn resume(State(app): State<Arc<App>>) -> Res {
    app.resume().await?;
    ok()
}
async fn stop(State(app): State<Arc<App>>) -> Res {
    app.stop().await?;
    ok()
}
async fn seek(State(app): State<Arc<App>>, Json(r): Json<SeekReq>) -> Res {
    app.seek(r.seconds).await?;
    ok()
}
/// Save an uploaded file (image or video) into the work folder. The body is streamed to disk, so
/// large videos do not have to fit in memory.
async fn upload(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>, body: Body) -> Res {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let name: String = q
        .get("name")
        .map(|n| {
            n.chars()
                .filter(|c| c.is_alphanumeric() || *c == '.' || *c == '-' || *c == '_')
                .collect()
        })
        .map(|n: String| n.trim_start_matches('.').to_string())
        .filter(|n: &String| !n.is_empty())
        .unwrap_or_else(|| "upload.png".into());
    let dir = app.workdir.join("uploads");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(&name);
    let part = dir.join(format!("{name}.part"));
    let mut f = tokio::fs::File::create(&part).await?;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                return Err(anyhow::anyhow!("upload interrupted: {e}").into());
            }
        };
        f.write_all(&chunk).await?;
    }
    f.flush().await?;
    drop(f);
    std::fs::rename(&part, &path)?;
    Ok(Json(json!({ "path": path })))
}

pub fn control_router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(ui))
        .route("/logo.svg", get(logo))
        .route("/favicon.svg", get(logo))
        .route("/api/preview", post(preview))
        .route("/api/health", get(health))
        .route("/api/status", get(status))
        .route("/api/devices", get(devices))
        .route("/api/device", post(set_device))
        .route("/api/play", post(play))
        .route("/api/image", post(image))
        .route("/api/screen", post(screen))
        .route("/api/pause", post(pause))
        .route("/api/resume", post(resume))
        .route("/api/stop", post(stop))
        .route("/api/seek", post(seek))
        .route(
            "/api/upload",
            post(upload).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .with_state(app)
}

pub async fn serve_control(app: Arc<App>, port: u16) -> Result<()> {
    let l = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    axum::serve(l, control_router(app)).await?;
    Ok(())
}

// ------------------------------------------------------------------ tiny client (CLI -> running instance)

pub async fn ctl(port: u16, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::TcpStream::connect(("127.0.0.1", port)),
    )
    .await??;
    let b = body.unwrap_or("");
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}",
        b.len()
    );
    s.write_all(req.as_bytes()).await?;
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(120), s.read_to_end(&mut out)).await??;
    let text = String::from_utf8_lossy(&out).to_string();
    let code = text.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map(|x| x.1.to_string()).unwrap_or_default();
    Ok((code, body))
}
