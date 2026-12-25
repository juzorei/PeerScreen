use crate::capture::{capture_jpeg, MonitorGeometry, MonitorInfo};
use crate::clipboard::Clipboard;
use crate::input::{inject, InputEvent};
use axum::body::{Body, Bytes};
use axum::extract::rejection::BytesRejection;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{
    DefaultBodyLimit, Path as AxumPath, Query, Request as AxumRequest, State, WebSocketUpgrade,
};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::fs::OpenOptions;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

/// Maximum clipboard text size accepted by `POST /api/clipboard`.
const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;

/// Maximum file size accepted by `POST /api/files`.
const MAX_FILE_SIZE: usize = 25 * 1024 * 1024;

/// Maximum file name length (in characters) accepted by the file API.
const MAX_FILE_NAME_LEN: usize = 128;

#[derive(Clone)]
pub struct AppState {
    pub token: Option<String>,
    pub allow_control: bool,
    pub allow_clipboard: bool,
    pub clipboard: Arc<dyn Clipboard>,
    pub allow_files: bool,
    pub files_dir: PathBuf,
    pub fps: u32,
    pub quality: u8,
    pub monitor: usize,
    pub list_monitors: fn() -> anyhow::Result<Vec<MonitorInfo>>,
    pub max_clients: usize,
    pub active_clients: Arc<AtomicUsize>,
    pub started: Instant,
}

#[derive(Debug, Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WsQuery {
    token: Option<String>,
    monitor: Option<i64>,
    fps: Option<i64>,
    quality: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StreamSettings {
    monitor: usize,
    fps: u32,
    quality: u8,
}

fn resolve_settings(state: &AppState, query: &WsQuery) -> Result<StreamSettings, String> {
    let monitor = match query.monitor {
        Some(value) if value >= 0 => {
            usize::try_from(value).map_err(|_| "invalid monitor".to_string())?
        }
        Some(_) => return Err("monitor must be >= 0".to_string()),
        None => state.monitor,
    };
    let fps = match query.fps {
        Some(value) if (1..=30).contains(&value) => value as u32,
        Some(_) => return Err("fps must be between 1 and 30".to_string()),
        None => state.fps.clamp(1, 30),
    };
    let quality = match query.quality {
        Some(value) if (1..=100).contains(&value) => value as u8,
        Some(_) => return Err("quality must be between 1 and 100".to_string()),
        None => state.quality.clamp(1, 100),
    };
    Ok(StreamSettings {
        monitor,
        fps,
        quality,
    })
}

#[derive(Debug, Deserialize)]
struct FileUploadQuery {
    token: Option<String>,
    name: Option<String>,
    #[serde(default)]
    overwrite: bool,
}

#[derive(Debug, Deserialize)]
struct ClipboardRequest {
    text: String,
}

pub fn router(state: AppState) -> Router {
    let files_routes = Router::new()
        .route("/api/files", get(list_files).post(upload_file))
        .route("/api/files/{name}", get(download_file).delete(delete_file))
        .layer(DefaultBodyLimit::max(MAX_FILE_SIZE));

    Router::new()
        .route("/", get(index))
        .route("/health", get(health))
        .route("/api/status", get(get_status))
        .route("/api/monitors", get(get_monitors))
        .route("/ws", get(ws_handler))
        .route("/api/clipboard", get(get_clipboard).post(post_clipboard))
        .merge(files_routes)
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

async fn security_headers(request: AxumRequest, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; img-src 'self' blob: data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; connect-src 'self' ws: wss:; frame-ancestors 'none'",
        ),
    );
    response
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn get_status(
    Query(query): Query<TokenQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    if !request_authorized(&state, query.token.as_deref(), &headers) {
        return api_error(StatusCode::UNAUTHORIZED, "invalid or missing token");
    }
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_seconds": state.started.elapsed().as_secs(),
        "active_clients": state.active_clients.load(Ordering::SeqCst),
        "max_clients": state.max_clients,
    }))
    .into_response()
}

async fn get_monitors(
    Query(query): Query<TokenQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    if !request_authorized(&state, query.token.as_deref(), &headers) {
        return api_error(StatusCode::UNAUTHORIZED, "invalid or missing token");
    }
    match (state.list_monitors)() {
        Ok(monitors) => Json(json!({
            "monitors": monitors,
            "defaults": {
                "monitor": state.monitor,
                "fps": state.fps.clamp(1, 30),
                "quality": state.quality.clamp(1, 100),
            }
        }))
        .into_response(),
        Err(err) => Json(json!({
            "monitors": [],
            "defaults": {
                "monitor": state.monitor,
                "fps": state.fps.clamp(1, 30),
                "quality": state.quality.clamp(1, 100),
            },
            "error": err.to_string(),
        }))
        .into_response(),
    }
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    let mut diff = left.len() ^ right.len();
    let len = left.len().max(right.len());
    for index in 0..len {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        diff |= usize::from(a ^ b);
    }
    diff == 0
}

#[cfg(test)]
fn token_ok(state: &AppState, query: &TokenQuery) -> bool {
    request_authorized(state, query.token.as_deref(), &HeaderMap::new())
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

fn header_tokens(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    let api_token = headers
        .get("x-api-token")
        .and_then(|value| value.to_str().ok())
        .filter(|token| !token.is_empty());
    api_token.into_iter().chain(bearer_token(headers))
}

fn request_authorized(state: &AppState, query_token: Option<&str>, headers: &HeaderMap) -> bool {
    let Some(expected) = state.token.as_deref() else {
        return true;
    };
    query_token
        .into_iter()
        .chain(header_tokens(headers))
        .any(|candidate| constant_time_eq(candidate, expected))
}

fn api_error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn clipboard_disabled() -> Response {
    api_error(
        StatusCode::FORBIDDEN,
        "clipboard access is disabled; start the server with --allow-clipboard",
    )
}

fn files_disabled() -> Response {
    api_error(
        StatusCode::FORBIDDEN,
        "file transfer is disabled; start the server with --allow-files",
    )
}

fn authorize_files(
    state: &AppState,
    query_token: Option<&str>,
    headers: &HeaderMap,
) -> Result<(), Response> {
    if !request_authorized(state, query_token, headers) {
        return Err(api_error(
            StatusCode::UNAUTHORIZED,
            "invalid or missing token",
        ));
    }
    if !state.allow_files {
        return Err(files_disabled());
    }
    Ok(())
}

async fn get_clipboard(
    Query(query): Query<TokenQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    if !request_authorized(&state, query.token.as_deref(), &headers) {
        return api_error(StatusCode::UNAUTHORIZED, "invalid or missing token");
    }
    if !state.allow_clipboard {
        return clipboard_disabled();
    }
    let clipboard = state.clipboard.clone();
    match tokio::task::spawn_blocking(move || clipboard.get_text()).await {
        Ok(Ok(text)) => Json(json!({ "text": text })).into_response(),
        Ok(Err(err)) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to read clipboard: {err:#}"),
        ),
        Err(err) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("clipboard task failed: {err}"),
        ),
    }
}

async fn post_clipboard(
    Query(query): Query<TokenQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if !request_authorized(&state, query.token.as_deref(), &headers) {
        return api_error(StatusCode::UNAUTHORIZED, "invalid or missing token");
    }
    if !state.allow_clipboard {
        return clipboard_disabled();
    }
    let body = match body {
        Ok(body) => body,
        Err(rejection) => return api_error(rejection.status(), rejection.body_text()),
    };
    let payload: ClipboardRequest = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(err) => return api_error(StatusCode::BAD_REQUEST, format!("invalid JSON body: {err}")),
    };
    if payload.text.len() > MAX_CLIPBOARD_BYTES {
        return api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("clipboard text exceeds {MAX_CLIPBOARD_BYTES} bytes"),
        );
    }
    let clipboard = state.clipboard.clone();
    let text = payload.text;
    match tokio::task::spawn_blocking(move || clipboard.set_text(&text)).await {
        Ok(Ok(())) => Json(json!({ "status": "ok" })).into_response(),
        Ok(Err(err)) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to write clipboard: {err:#}"),
        ),
        Err(err) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("clipboard task failed: {err}"),
        ),
    }
}

fn is_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    upper.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && matches!(upper.as_bytes()[3], b'1'..=b'9')
}

/// Validates a user-supplied file name without touching the filesystem.
///
/// Only plain ASCII names are accepted. Path separators, traversal sequences,
/// leading dots (hidden files) and control characters are rejected.
fn validate_file_name(name: &str) -> Result<(), String> {
    let char_count = name.chars().count();
    if char_count == 0 || char_count > MAX_FILE_NAME_LEN {
        return Err(format!(
            "file name must be 1..={MAX_FILE_NAME_LEN} characters"
        ));
    }
    if name.starts_with('.') {
        return Err("file name must not start with '.'".to_owned());
    }
    if name.contains("..") {
        return Err("file name must not contain '..'".to_owned());
    }
    if name.trim() != name {
        return Err("file name must not start or end with whitespace".to_owned());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ' '))
    {
        return Err(
            "file name may contain only ASCII letters, digits, '.', '_', '-' and spaces".to_owned(),
        );
    }
    if is_reserved_device_name(name) {
        return Err("file name is reserved on this platform".to_owned());
    }
    Ok(())
}

/// Validates an upload name and payload size.
fn validate_upload(name: &str, size: usize) -> Result<(), (StatusCode, String)> {
    validate_file_name(name).map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    if size > MAX_FILE_SIZE {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("file exceeds {MAX_FILE_SIZE} bytes"),
        ));
    }
    Ok(())
}

/// Resolves an existing regular file inside the configured files directory.
///
/// The name is validated first, then both the directory and the file are
/// canonicalized and checked to ensure the target stays inside the directory.
async fn resolve_existing_file(state: &AppState, name: &str) -> Result<PathBuf, Response> {
    validate_file_name(name).map_err(|message| api_error(StatusCode::BAD_REQUEST, message))?;
    let dir = match tokio::fs::canonicalize(&state.files_dir).await {
        Ok(dir) => dir,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(api_error(StatusCode::NOT_FOUND, "file not found"));
        }
        Err(err) => {
            return Err(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to resolve files directory: {err}"),
            ));
        }
    };
    let target = match tokio::fs::canonicalize(dir.join(name)).await {
        Ok(target) => target,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(api_error(StatusCode::NOT_FOUND, "file not found"));
        }
        Err(err) => {
            return Err(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to resolve file: {err}"),
            ));
        }
    };
    if !target.starts_with(&dir) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid file name"));
    }
    let metadata = match tokio::fs::metadata(&target).await {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(api_error(StatusCode::NOT_FOUND, "file not found"));
        }
        Err(err) => {
            return Err(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to read file metadata: {err}"),
            ));
        }
    };
    if !metadata.is_file() {
        return Err(api_error(StatusCode::NOT_FOUND, "file not found"));
    }
    Ok(target)
}

async fn list_files(
    Query(query): Query<TokenQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    if let Err(response) = authorize_files(&state, query.token.as_deref(), &headers) {
        return response;
    }
    if let Err(err) = tokio::fs::create_dir_all(&state.files_dir).await {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to prepare files directory: {err}"),
        );
    }
    let dir = match tokio::fs::canonicalize(&state.files_dir).await {
        Ok(dir) => dir,
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to resolve files directory: {err}"),
            );
        }
    };
    let mut entries = match tokio::fs::read_dir(&dir).await {
        Ok(entries) => entries,
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to list files: {err}"),
            );
        }
    };
    let mut files: Vec<(String, u64, u64)> = Vec::new();
    loop {
        let entry = match entries.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(err) => {
                return api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("failed to list files: {err}"),
                );
            }
        };
        let name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(_) => continue,
        };
        if name.starts_with('.') || validate_file_name(&name).is_err() {
            continue;
        }
        let file_type = match entry.file_type().await {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if !file_type.is_file() {
            continue;
        }
        let metadata = match entry.metadata().await {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        files.push((name, metadata.len(), modified));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let files: Vec<Value> = files
        .into_iter()
        .map(|(name, size, modified)| {
            json!({
                "name": name,
                "size": size,
                "modified": modified,
            })
        })
        .collect();
    Json(json!({ "files": files })).into_response()
}

async fn download_file(
    Query(query): Query<TokenQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if let Err(response) = authorize_files(&state, query.token.as_deref(), &headers) {
        return response;
    }
    let path = match resolve_existing_file(&state, &name).await {
        Ok(path) => path,
        Err(response) => return response,
    };
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to read file: {err}"),
            );
        }
    };
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        )
        .body(Body::from(bytes));
    match response {
        Ok(response) => response,
        Err(_) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to build download response",
        ),
    }
}

async fn upload_file(
    Query(query): Query<FileUploadQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if let Err(response) = authorize_files(&state, query.token.as_deref(), &headers) {
        return response;
    }
    let body = match body {
        Ok(body) => body,
        Err(rejection) => {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                return api_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("file exceeds {MAX_FILE_SIZE} bytes"),
                );
            }
            return api_error(rejection.status(), rejection.body_text());
        }
    };
    let Some(name) = query.name.as_deref() else {
        return api_error(StatusCode::BAD_REQUEST, "missing 'name' query parameter");
    };
    if let Err((status, message)) = validate_upload(name, body.len()) {
        return api_error(status, message);
    }
    if let Err(err) = tokio::fs::create_dir_all(&state.files_dir).await {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to prepare files directory: {err}"),
        );
    }
    let dir = match tokio::fs::canonicalize(&state.files_dir).await {
        Ok(dir) => dir,
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to resolve files directory: {err}"),
            );
        }
    };
    let target = dir.join(name);
    if !target.starts_with(&dir) {
        return api_error(StatusCode::BAD_REQUEST, "invalid file name");
    }
    let exists = match tokio::fs::symlink_metadata(&target).await {
        Ok(metadata) => {
            if !metadata.is_file() {
                return api_error(StatusCode::BAD_REQUEST, "target is not a regular file");
            }
            match tokio::fs::canonicalize(&target).await {
                Ok(canonical) if canonical.starts_with(&dir) => true,
                Ok(_) => return api_error(StatusCode::BAD_REQUEST, "invalid file name"),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                Err(err) => {
                    return api_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("failed to resolve file: {err}"),
                    );
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to inspect target file: {err}"),
            );
        }
    };
    if exists && !query.overwrite {
        return api_error(
            StatusCode::CONFLICT,
            format!("file '{name}' already exists; pass overwrite=true to replace it"),
        );
    }
    let mut options = OpenOptions::new();
    options.write(true);
    if exists {
        options.create(true).truncate(true);
    } else {
        options.create_new(true);
    }
    let mut file = match options.open(&target).await {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            return api_error(
                StatusCode::CONFLICT,
                format!("file '{name}' already exists; pass overwrite=true to replace it"),
            );
        }
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to create file: {err}"),
            );
        }
    };
    if let Err(err) = file.write_all(&body).await {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to write file: {err}"),
        );
    }
    if let Err(err) = file.flush().await {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to flush file: {err}"),
        );
    }
    Json(json!({ "status": "ok", "name": name, "size": body.len() })).into_response()
}

async fn delete_file(
    Query(query): Query<TokenQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if let Err(response) = authorize_files(&state, query.token.as_deref(), &headers) {
        return response;
    }
    let path = match resolve_existing_file(&state, &name).await {
        Ok(path) => path,
        Err(response) => return response,
    };
    match tokio::fs::remove_file(&path).await {
        Ok(()) => Json(json!({ "status": "deleted" })).into_response(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            api_error(StatusCode::NOT_FOUND, "file not found")
        }
        Err(err) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to delete file: {err}"),
        ),
    }
}

#[derive(Debug)]
struct ClientGuard {
    active: Arc<AtomicUsize>,
}

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

fn try_acquire_client(state: &AppState) -> Option<ClientGuard> {
    let max = state.max_clients.max(1);
    loop {
        let current = state.active_clients.load(Ordering::SeqCst);
        if current >= max {
            return None;
        }
        if state
            .active_clients
            .compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return Some(ClientGuard {
                active: Arc::clone(&state.active_clients),
            });
        }
    }
}

/// Authorizes a WebSocket request, resolves stream settings and reserves a client slot.
fn prepare_ws(
    state: &AppState,
    query: &WsQuery,
    headers: &HeaderMap,
) -> Result<(StreamSettings, ClientGuard), Response> {
    if !request_authorized(state, query.token.as_deref(), headers) {
        return Err(api_error(
            StatusCode::UNAUTHORIZED,
            "invalid or missing token",
        ));
    }
    let settings = resolve_settings(state, query)
        .map_err(|message| api_error(StatusCode::BAD_REQUEST, message))?;
    let guard = try_acquire_client(state).ok_or_else(|| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "maximum number of concurrent clients reached",
        )
    })?;
    Ok((settings, guard))
}

async fn ws_handler(
    Query(query): Query<WsQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> Response {
    let (settings, guard) = match prepare_ws(&state, &query, &headers) {
        Ok(prepared) => prepared,
        Err(response) => return response,
    };
    ws.on_upgrade(move |socket| handle_socket(socket, state, settings, guard))
}

/// Per-connection version of the mapping, not a frame counter. A gesture can
/// span ordinary JPEGs, but never an outage, output change or desktop move.
#[derive(Clone, Copy, Default)]
struct GeometryState {
    epoch: u64,
    geometry: Option<MonitorGeometry>,
}

impl GeometryState {
    fn update(&mut self, next: Option<MonitorGeometry>) -> Option<String> {
        if self.epoch != 0 && self.geometry == next {
            return None;
        }
        self.epoch += 1;
        self.geometry = next;
        Some(if next.is_some() {
            format!("geometry:{}", self.epoch)
        } else {
            "geometry:off".into()
        })
    }

    fn accepts(&self, event: &InputEvent) -> bool {
        match event {
            InputEvent::Click { geometry, .. }
            | InputEvent::Drag { geometry, .. }
            | InputEvent::MouseMove { geometry, .. } => {
                self.geometry.is_some() && self.epoch == *geometry
            }
            InputEvent::Scroll { .. } | InputEvent::Key { .. } => true,
        }
    }
}

async fn handle_socket(
    socket: WebSocket,
    state: AppState,
    settings: StreamSettings,
    _guard: ClientGuard,
) {
    let (mut sender, mut receiver) = socket.split();
    let mut mapping = GeometryState::default();
    let (geometry_tx, geometry_rx) = watch::channel(mapping);
    let fps = settings.fps.clamp(1, 30) as u64;
    let quality = settings.quality;
    let monitor = settings.monitor;
    let allow_control = state.allow_control;

    let mut send_task = tokio::spawn(async move {
        let _ = sender
            .send(Message::Text(
                if allow_control {
                    "control:on"
                } else {
                    "control:read-only"
                }
                .into(),
            ))
            .await;
        let mut interval = tokio::time::interval(Duration::from_millis(1000 / fps));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let capture = tokio::task::spawn_blocking(move || capture_jpeg(monitor, quality)).await;
            let task_failed = capture.is_err();
            let (geometry, message) = match capture {
                Ok(Ok(frame)) => (frame.geometry, Message::Binary(frame.jpeg.into())),
                Ok(Err(err)) => (None, Message::Text(format!("capture error: {err}").into())),
                Err(err) => (
                    None,
                    Message::Text(format!("capture task failed: {err}").into()),
                ),
            };
            if let Some(notice) = mapping.update(geometry) {
                // Neither version is valid while the new mapping is in flight.
                geometry_tx.send_replace(GeometryState::default());
                if allow_control && sender.send(Message::Text(notice.into())).await.is_err() {
                    break;
                }
            }
            if sender.send(message).await.is_err() || task_failed {
                geometry_tx.send_replace(GeometryState::default());
                break;
            }
            geometry_tx.send_replace(mapping);
        }
    });

    let mut recv_task = tokio::spawn(async move {
        while let Some(Ok(message)) = receiver.next().await {
            if let Message::Text(text) = message {
                if !allow_control {
                    continue;
                }
                match serde_json::from_str::<InputEvent>(&text) {
                    Ok(event) => {
                        let mapping = *geometry_rx.borrow();
                        if !mapping.accepts(&event) {
                            continue;
                        }
                        if let Err(err) = inject(&event, mapping.geometry) {
                            tracing::warn!("input injection failed: {err:#}");
                        }
                    }
                    Err(err) => tracing::debug!("ignoring invalid input event: {err}"),
                }
            }
        }
    });

    tokio::select! {
        _ = &mut send_task => {
            recv_task.abort();
            let _ = recv_task.await;
        }
        _ = &mut recv_task => {
            send_task.abort();
            let _ = send_task.await;
        }
    }
}

const INDEX_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>PeerScreen</title>
<style>
  :root { color-scheme: dark; }
  * { box-sizing: border-box; }
  body { margin: 0; background: #0b1020; color: #e5edff; font: 14px/1.4 system-ui, sans-serif; display: flex; flex-direction: column; min-height: 100vh; }
  header { padding: 10px 16px; background: #121a2e; border-bottom: 1px solid #22304d; display: flex; justify-content: space-between; gap: 12px; align-items: center; }
  #clipboard { padding: 10px 16px; background: #0f1629; border-bottom: 1px solid #22304d; display: flex; gap: 10px; align-items: flex-start; flex-wrap: wrap; }
  #clipboard textarea { flex: 1 1 320px; min-height: 54px; resize: vertical; background: #0b1020; color: #e5edff; border: 1px solid #22304d; border-radius: 6px; padding: 8px; font: 13px/1.4 ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; }
  .clipboard-actions { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
  button { background: #1f2937; color: #e5edff; border: 1px solid #2f3d5c; border-radius: 6px; padding: 6px 10px; cursor: pointer; font: inherit; }
  button:hover { background: #27344a; }
  #clipboard-status { color: #93a4c3; font-size: 12px; }
  #files { padding: 10px 16px; background: #0d1526; border-bottom: 1px solid #22304d; display: flex; flex-direction: column; gap: 8px; }
  .files-actions { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
  #files input[type=file] { color: #93a4c3; max-width: 100%; }
  #files-list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 4px; max-height: 160px; overflow: auto; }
  #files-list li { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }
  #files-list a { color: #8ab4ff; overflow-wrap: anywhere; }
  .file-meta { color: #93a4c3; font-size: 12px; }
  .stream-controls { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
  .stream-controls label { color: #93a4c3; font-size: 12px; display: flex; gap: 4px; align-items: center; }
  .stream-controls select, .stream-controls input { background: #0b1020; color: #e5edff; border: 1px solid #22304d; border-radius: 6px; padding: 4px 6px; font: inherit; width: auto; }
  main { flex: 1; display: flex; align-items: center; justify-content: center; padding: 12px; }
  img { max-width: 100%; max-height: calc(100vh - 200px); image-rendering: auto; border-radius: 8px; border: 1px solid #22304d; background: #000; outline: none; user-select: none; touch-action: none; }
  #status { color: #93a4c3; font-size: 12px; }
  .pill { padding: 3px 8px; border-radius: 999px; background: #1f2937; }
</style>
</head>
<body>
<header>
  <strong>PeerScreen</strong>
  <div id="stream-controls" class="stream-controls">
    <label>Monitor <select id="monitor-select" aria-label="Monitor"></select></label>
    <label>FPS <input id="fps-input" type="number" min="1" max="30" step="1" value="5" aria-label="FPS"></label>
    <label>Quality <input id="quality-input" type="number" min="1" max="100" step="1" value="70" aria-label="JPEG quality"></label>
    <button id="apply-stream" type="button">Apply</button>
    <button id="fullscreen" type="button">Fullscreen</button>
  </div>
  <span id="status" class="pill">connecting…</span>
</header>
<section id="clipboard" aria-label="Clipboard">
  <textarea id="clipboard-text" rows="3" placeholder="Clipboard text" spellcheck="false" aria-label="Clipboard text"></textarea>
  <div class="clipboard-actions">
    <button id="clipboard-get" type="button">Get clipboard</button>
    <button id="clipboard-send" type="button">Send clipboard</button>
    <span id="clipboard-status" class="pill">clipboard idle</span>
  </div>
</section>
<section id="files" aria-label="Files">
  <div class="files-actions">
    <input id="file-input" type="file" aria-label="File to upload">
    <button id="file-upload" type="button">Upload</button>
    <button id="files-refresh" type="button">Refresh</button>
    <span id="files-status" class="pill">files idle</span>
  </div>
  <ul id="files-list"></ul>
</section>
<main>
  <img id="screen" alt="Remote screen" tabindex="0" draggable="false">
</main>
<script>
const params = new URLSearchParams(location.search);
const token = params.get('token') || '';
const img = document.getElementById('screen');
const statusEl = document.getElementById('status');
const monitorSelect = document.getElementById('monitor-select');
const fpsInput = document.getElementById('fps-input');
const qualityInput = document.getElementById('quality-input');
const applyStream = document.getElementById('apply-stream');
const fullscreenButton = document.getElementById('fullscreen');
let lastUrl = null;
let ws = null;
let settings = { monitor: 0, fps: 5, quality: 70 };
if (params.has('monitor')) settings.monitor = Number(params.get('monitor')) || 0;
if (params.has('fps')) settings.fps = Number(params.get('fps')) || 5;
if (params.has('quality')) settings.quality = Number(params.get('quality')) || 70;
function wsUrlFor(s) {
  const p = new URLSearchParams();
  if (token) p.set('token', token);
  p.set('monitor', String(s.monitor));
  p.set('fps', String(s.fps));
  p.set('quality', String(s.quality));
  return (location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/ws?' + p.toString();
}
let announcedGeometry = null;
let frameGeometry = null;
let clickTimer = null;
let firstClickGeometry = null;
let pointerStart = null;
let suppressClickUntilPress = false;
let wheelPixels = 0;
function resetFrame(geometry = null) {
  announcedGeometry = geometry;
  frameGeometry = null;
  if (lastUrl) { URL.revokeObjectURL(lastUrl); lastUrl = null; }
  if (clickTimer) { clearTimeout(clickTimer); clickTimer = null; }
  firstClickGeometry = null;
  // The browser can still emit a click after the cancelled pointer sequence.
  if (pointerStart) suppressClickUntilPress = true;
  pointerStart = null;
  wheelPixels = 0;
}
img.addEventListener('load', () => {
  if (lastUrl && img.currentSrc === lastUrl) frameGeometry = announcedGeometry;
});
img.addEventListener('error', () => resetFrame(announcedGeometry));
function connect() {
  if (ws) { try { ws.onclose = null; ws.close(); } catch (_) {} }
  resetFrame();
  statusEl.textContent = 'connecting…';
  const socket = new WebSocket(wsUrlFor(settings));
  ws = socket;
  socket.binaryType = 'blob';
  socket.onopen = () => { if (ws === socket) statusEl.textContent = 'connected'; };
  socket.onclose = () => {
    if (ws === socket) { resetFrame(); statusEl.textContent = 'disconnected'; }
  };
  socket.onerror = () => {
    if (ws === socket) { resetFrame(); statusEl.textContent = 'connection error'; }
  };
  socket.onmessage = (event) => {
    if (ws !== socket) return;
    if (typeof event.data === 'string') {
      if (event.data.startsWith('geometry:')) {
        const match = /^geometry:([1-9]\d*)$/.exec(event.data);
        const version = match ? Number(match[1]) : null;
        const next = Number.isSafeInteger(version) ? version : null;
        if (next !== announcedGeometry) resetFrame(next);
        return;
      }
      if (event.data.startsWith('capture ')) resetFrame();
      statusEl.textContent = event.data;
      return;
    }
    const url = URL.createObjectURL(event.data);
    const old = lastUrl;
    lastUrl = url;
    img.src = url;
    if (old) URL.revokeObjectURL(old);
  };
}
function send(obj) { if (ws && ws.readyState === 1) ws.send(JSON.stringify(obj)); }
async function loadMonitors() {
  try {
    const monitorUrl = '/api/monitors' + (token ? '?token=' + encodeURIComponent(token) : '');
    const monitorHeaders = token ? { 'X-API-Token': token } : {};
    const response = await fetch(monitorUrl, { headers: monitorHeaders });
    if (!response.ok) return;
    const data = await response.json();
    if (data.defaults) {
      if (!params.has('monitor') && typeof data.defaults.monitor === 'number') settings.monitor = data.defaults.monitor;
      if (!params.has('fps') && typeof data.defaults.fps === 'number') settings.fps = data.defaults.fps;
      if (!params.has('quality') && typeof data.defaults.quality === 'number') settings.quality = data.defaults.quality;
    }
    monitorSelect.textContent = '';
    const monitors = Array.isArray(data.monitors) ? data.monitors : [];
    if (!monitors.length) {
      const option = document.createElement('option');
      option.value = String(settings.monitor);
      option.textContent = 'Monitor ' + (settings.monitor + 1);
      monitorSelect.appendChild(option);
    } else {
      for (const monitor of monitors) {
        const option = document.createElement('option');
        option.value = String(monitor.index);
        const label = (monitor.name || ('Monitor ' + (monitor.index + 1))) + (monitor.width ? ' (' + monitor.width + '×' + monitor.height + ')' : '');
        option.textContent = label;
        if (monitor.index === settings.monitor) option.selected = true;
        monitorSelect.appendChild(option);
      }
    }
    fpsInput.value = String(settings.fps);
    qualityInput.value = String(settings.quality);
  } catch (_) {}
}
applyStream.addEventListener('click', () => {
  const monitor = Number(monitorSelect.value);
  const fps = Number(fpsInput.value);
  const quality = Number(qualityInput.value);
  if (!Number.isInteger(monitor) || monitor < 0) { statusEl.textContent = 'invalid monitor'; return; }
  if (!Number.isInteger(fps) || fps < 1 || fps > 30) { statusEl.textContent = 'fps must be 1..30'; return; }
  if (!Number.isInteger(quality) || quality < 1 || quality > 100) { statusEl.textContent = 'quality must be 1..100'; return; }
  settings = { monitor, fps, quality };
  connect();
});
fullscreenButton.addEventListener('click', async () => {
  try {
    if (document.fullscreenElement) await document.exitFullscreen();
    else await document.documentElement.requestFullscreen();
  } catch (_) {}
});
loadMonitors().then(connect);
function normalized(event) {
  const rect = img.getBoundingClientRect();
  return { x: (event.clientX - rect.left) / Math.max(rect.width, 1), y: (event.clientY - rect.top) / Math.max(rect.height, 1) };
}
function validClick(event) {
  // A browser may count a click on the old mapping as the first of a pair.
  return frameGeometry !== null && !suppressClickUntilPress &&
    (!(event.detail > 1) || firstClickGeometry === frameGeometry);
}
img.addEventListener('click', (event) => {
  pointerStart = null;
  if (!validClick(event)) { event.preventDefault(); return; }
  const p = normalized(event);
  const geometry = frameGeometry;
  firstClickGeometry = geometry;
  if (clickTimer) clearTimeout(clickTimer);
  clickTimer = setTimeout(() => {
    clickTimer = null;
    if (geometry === frameGeometry) send({ type: 'click', x: p.x, y: p.y, button: 'left', geometry });
  }, 180);
});
img.addEventListener('dblclick', (event) => {
  event.preventDefault();
  if (!validClick(event)) return;
  if (clickTimer) { clearTimeout(clickTimer); clickTimer = null; }
  const p = normalized(event);
  send({ type: 'click', x: p.x, y: p.y, button: 'left', count: 2, geometry: frameGeometry });
});
img.addEventListener('pointerdown', (event) => {
  if (event.button !== 0 && event.button !== 2) return;
  suppressClickUntilPress = frameGeometry === null;
  if (suppressClickUntilPress) return;
  pointerStart = { ...normalized(event), button: event.button, geometry: frameGeometry };
  if (img.setPointerCapture) { try { img.setPointerCapture(event.pointerId); } catch (_) {} }
});
img.addEventListener('pointerup', (event) => {
  const start = pointerStart;
  if (!start || start.released || start.button !== event.button) return;
  // Keep the press bound until the browser dispatches click or contextmenu.
  start.released = true;
  if (event.button !== 0 || start.geometry !== frameGeometry) return;
  const end = normalized(event);
  const rect = img.getBoundingClientRect();
  const distance = Math.hypot((end.x - start.x) * rect.width, (end.y - start.y) * rect.height);
  if (distance >= 6) {
    if (clickTimer) { clearTimeout(clickTimer); clickTimer = null; }
    suppressClickUntilPress = true;
    send({ type: 'drag', x1: start.x, y1: start.y, x2: end.x, y2: end.y, geometry: start.geometry });
  }
});
img.addEventListener('pointercancel', () => { pointerStart = null; suppressClickUntilPress = true; });
img.addEventListener('contextmenu', (event) => {
  event.preventDefault();
  pointerStart = null;
  if (frameGeometry === null || suppressClickUntilPress) return;
  const p = normalized(event);
  send({ type: 'click', x: p.x, y: p.y, button: 'right', geometry: frameGeometry });
});
const pixelsPerStep = 100;
img.addEventListener('wheel', (event) => {
  event.preventDefault();
  if (!ws || ws.readyState !== 1) return;
  // Read deltaMode first: some browsers choose deltaY units based on access order.
  const mode = event.deltaMode;
  const unit = mode === 0 ? 1 : mode === 1 ? pixelsPerStep :
    mode === 2 ? Math.max(pixelsPerStep, img.getBoundingClientRect().height) : 0;
  const pixels = event.deltaY * unit;
  if (!Number.isFinite(pixels) || !pixels) return;
  wheelPixels += pixels;
  const dy = Math.trunc(wheelPixels / pixelsPerStep);
  wheelPixels %= pixelsPerStep;
  if (dy) send({ type: 'scroll', dy });
}, { passive: false });
const namedKeys = new Set([
  'Enter', 'Return', 'Backspace', 'Tab', 'Escape', 'Esc', 'Delete', 'Del', 'Home', 'End',
  'PageUp', 'PageDown', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'Up', 'Down',
  'Left', 'Right', 'Space', 'F1', 'F2', 'F3', 'F4', 'F5', 'F6', 'F7', 'F8', 'F9', 'F10', 'F11', 'F12',
]);
window.addEventListener('keydown', (event) => {
  if (event.target && event.target.closest && event.target.closest('#clipboard, #files, #stream-controls')) return;
  const key = event.key === ' ' ? 'Space' : event.key;
  if (event.isComposing || (!namedKeys.has(key) && !/^[^\p{Cc}\p{Cs}]$/u.test(key))) return;
  const modifiers = [];
  if (event.ctrlKey) modifiers.push('ctrl');
  if (event.shiftKey) modifiers.push('shift');
  if (event.altKey) modifiers.push('alt');
  if (event.metaKey) modifiers.push('meta');
  send({ type: 'key', key, modifiers });
  if (namedKeys.has(key) || event.ctrlKey || event.metaKey || event.altKey) event.preventDefault();
});
const clipboardText = document.getElementById('clipboard-text');
const clipboardStatus = document.getElementById('clipboard-status');
const clipboardGet = document.getElementById('clipboard-get');
const clipboardSend = document.getElementById('clipboard-send');
function setClipboardStatus(text) { clipboardStatus.textContent = text; }
function clipboardUrl() {
  return '/api/clipboard' + (token ? '?token=' + encodeURIComponent(token) : '');
}
function clipboardHeaders(extra) {
  const headers = Object.assign({}, extra || {});
  if (token) headers['X-API-Token'] = token;
  return headers;
}
async function clipboardFailure(response) {
  let message = 'HTTP ' + response.status;
  try {
    const data = await response.json();
    if (data && typeof data.error === 'string') message = data.error;
  } catch (_) {}
  return message;
}
clipboardGet.addEventListener('click', async () => {
  setClipboardStatus('reading host clipboard...');
  try {
    const response = await fetch(clipboardUrl(), { headers: clipboardHeaders() });
    if (!response.ok) { setClipboardStatus('get failed: ' + await clipboardFailure(response)); return; }
    const data = await response.json();
    const text = typeof data.text === 'string' ? data.text : '';
    clipboardText.value = text;
    let copied = false;
    if (navigator.clipboard && navigator.clipboard.writeText) {
      try { await navigator.clipboard.writeText(text); copied = true; } catch (_) { copied = false; }
    }
    setClipboardStatus(copied ? 'host clipboard loaded and copied to this browser' : 'host clipboard loaded');
  } catch (err) {
    setClipboardStatus('get failed: ' + err.message);
  }
});
clipboardSend.addEventListener('click', async () => {
  setClipboardStatus('sending to host clipboard...');
  try {
    const response = await fetch(clipboardUrl(), {
      method: 'POST',
      headers: clipboardHeaders({ 'Content-Type': 'application/json' }),
      body: JSON.stringify({ text: clipboardText.value }),
    });
    if (!response.ok) { setClipboardStatus('send failed: ' + await clipboardFailure(response)); return; }
    setClipboardStatus('sent to host clipboard');
  } catch (err) {
    setClipboardStatus('send failed: ' + err.message);
  }
});
const fileInput = document.getElementById('file-input');
const fileUpload = document.getElementById('file-upload');
const filesRefresh = document.getElementById('files-refresh');
const filesStatus = document.getElementById('files-status');
const filesList = document.getElementById('files-list');
function setFilesStatus(text) { filesStatus.textContent = text; }
function fileHeaders(extra) {
  const headers = Object.assign({}, extra || {});
  if (token) headers['X-API-Token'] = token;
  return headers;
}
function filesUrl(path, query) {
  const params = new URLSearchParams();
  if (token) params.set('token', token);
  if (query) {
    for (const key of Object.keys(query)) params.set(key, query[key]);
  }
  const qs = params.toString();
  return '/api/files' + path + (qs ? '?' + qs : '');
}
async function filesFailure(response) {
  let message = 'HTTP ' + response.status;
  try {
    const data = await response.json();
    if (data && typeof data.error === 'string') message = data.error;
  } catch (_) {}
  return message;
}
function formatSize(bytes) {
  if (bytes < 1024) return bytes + ' B';
  if (bytes < 1024 * 1024) return (bytes / 1024).toFixed(1) + ' KiB';
  return (bytes / (1024 * 1024)).toFixed(1) + ' MiB';
}
function renderFiles(files) {
  filesList.textContent = '';
  if (!files.length) {
    const empty = document.createElement('li');
    empty.className = 'file-meta';
    empty.textContent = 'No files yet';
    filesList.appendChild(empty);
    return;
  }
  for (const file of files) {
    const item = document.createElement('li');
    const link = document.createElement('a');
    link.href = filesUrl('/' + encodeURIComponent(file.name));
    link.setAttribute('download', file.name);
    link.textContent = file.name;
    const meta = document.createElement('span');
    meta.className = 'file-meta';
    const modified = typeof file.modified === 'number' ? new Date(file.modified * 1000).toLocaleString() : '';
    meta.textContent = formatSize(file.size) + (modified ? ' · ' + modified : '');
    const del = document.createElement('button');
    del.type = 'button';
    del.textContent = 'Delete';
    del.addEventListener('click', () => deleteFile(file.name));
    item.appendChild(link);
    item.appendChild(meta);
    item.appendChild(del);
    filesList.appendChild(item);
  }
}
async function refreshFiles() {
  try {
    const response = await fetch(filesUrl(''), { headers: fileHeaders() });
    if (!response.ok) {
      filesList.textContent = '';
      setFilesStatus('files unavailable: ' + await filesFailure(response));
      return;
    }
    const data = await response.json();
    renderFiles(Array.isArray(data.files) ? data.files : []);
    setFilesStatus('files loaded');
  } catch (err) {
    setFilesStatus('list failed: ' + err.message);
  }
}
async function uploadFile() {
  if (fileUpload.disabled) return;
  const file = fileInput.files && fileInput.files[0];
  if (!file) { setFilesStatus('choose a file first'); return; }
  fileInput.disabled = fileUpload.disabled = true;
  setFilesStatus('uploading ' + file.name + '...');
  try {
    const post = (query) => fetch(filesUrl('', query), {
      method: 'POST',
      headers: fileHeaders({ 'Content-Type': 'application/octet-stream' }),
      body: file,
    });
    let response = await post({ name: file.name });
    if (response.status === 409) {
      if (!window.confirm('"' + file.name + '" already exists. Overwrite it?')) {
        setFilesStatus('upload cancelled: file exists');
        return;
      }
      response = await post({ name: file.name, overwrite: 'true' });
    }
    if (!response.ok) { setFilesStatus('upload failed: ' + await filesFailure(response)); return; }
    const data = await response.json();
    setFilesStatus('uploaded ' + (data.name || file.name));
    if (fileInput.files[0] === file) fileInput.value = '';
    await refreshFiles();
  } catch (err) {
    setFilesStatus('upload failed: ' + err.message);
  } finally {
    fileInput.disabled = fileUpload.disabled = false;
  }
}
async function deleteFile(name) {
  setFilesStatus('deleting ' + name + '...');
  try {
    const response = await fetch(filesUrl('/' + encodeURIComponent(name)), {
      method: 'DELETE',
      headers: fileHeaders(),
    });
    if (!response.ok) { setFilesStatus('delete failed: ' + await filesFailure(response)); return; }
    setFilesStatus('deleted ' + name);
    await refreshFiles();
  } catch (err) {
    setFilesStatus('delete failed: ' + err.message);
  }
}
fileUpload.addEventListener('click', uploadFile);
filesRefresh.addEventListener('click', () => refreshFiles());
refreshFiles();
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::testing::MemoryClipboard;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::path::Path as StdPath;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::SystemTime;
    use tower::ServiceExt;

    #[test]
    fn stale_position_events_do_not_follow_a_new_or_recovered_mapping() {
        use crate::capture::MonitorGeometry;
        let mut mapping = GeometryState::default();
        let a = MonitorGeometry::new(7, 1921, 240, 1920, 1080);
        let b = MonitorGeometry::new(7, 1920, 240, 1920, 1080);
        let events = [
            r#"{"type":"click","x":0.5,"y":0.5,"geometry":1}"#,
            r#"{"type":"mouse_move","x":0.5,"y":0.5,"geometry":1}"#,
            r#"{"type":"drag","x1":0.1,"y1":0.2,"x2":0.8,"y2":0.9,"geometry":1}"#,
        ]
        .map(|raw| serde_json::from_str::<InputEvent>(raw).unwrap());
        assert!(events.iter().all(|event| !mapping.accepts(event)));
        assert_eq!(mapping.update(a).as_deref(), Some("geometry:1"));
        assert_eq!(mapping.update(a), None);
        assert!(events.iter().all(|event| mapping.accepts(event)));
        assert_eq!(mapping.update(b).as_deref(), Some("geometry:2"));
        assert!(events.iter().all(|event| !mapping.accepts(event)));
        assert_eq!(mapping.update(None).as_deref(), Some("geometry:off"));
        assert!(events.iter().all(|event| !mapping.accepts(event)));
        assert_eq!(mapping.update(a).as_deref(), Some("geometry:4"));
        assert!(events.iter().all(|event| !mapping.accepts(event)));
        let fresh =
            serde_json::from_str(r#"{"type":"click","x":0.5,"y":0.5,"geometry":4}"#).unwrap();
        assert!(mapping.accepts(&fresh));
        let replacement = MonitorGeometry::new(8, 1921, 240, 1920, 1080);
        assert_eq!(mapping.update(replacement).as_deref(), Some("geometry:5"));
        assert!(!mapping.accepts(&fresh));
        assert_eq!(mapping.update(None).as_deref(), Some("geometry:off"));
        assert_eq!(mapping.update(None), None);
        for raw in [r#"{"type":"key","key":"a"}"#, r#"{"type":"scroll","dy":2}"#] {
            assert!(mapping.accepts(&serde_json::from_str(raw).unwrap()));
        }
    }

    fn fixture_monitors() -> anyhow::Result<Vec<MonitorInfo>> {
        Ok(vec![MonitorInfo {
            index: 0,
            name: "Fixture".into(),
            x: Some(-1920),
            y: Some(-100),
            width: 1920,
            height: 1080,
            primary: false,
        }])
    }

    fn test_state() -> AppState {
        AppState {
            token: Some("secret".into()),
            allow_control: false,
            allow_clipboard: false,
            clipboard: Arc::new(MemoryClipboard::new()),
            allow_files: false,
            files_dir: PathBuf::from("peerscreen-files"),
            fps: 1,
            quality: 50,
            monitor: 0,
            list_monitors: fixture_monitors,
            max_clients: 8,
            active_clients: Arc::new(AtomicUsize::new(0)),
            started: Instant::now(),
        }
    }

    fn clipboard_state(
        token: Option<&str>,
        allow_clipboard: bool,
        clipboard: &Arc<MemoryClipboard>,
    ) -> AppState {
        AppState {
            token: token.map(str::to_owned),
            allow_control: false,
            allow_clipboard,
            clipboard: clipboard.clone(),
            allow_files: false,
            files_dir: PathBuf::from("peerscreen-files"),
            fps: 1,
            quality: 50,
            monitor: 0,
            list_monitors: fixture_monitors,
            max_clients: 8,
            active_clients: Arc::new(AtomicUsize::new(0)),
            started: Instant::now(),
        }
    }

    fn clipboard_get_request(uri: &str, token_header: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder().uri(uri);
        if let Some(token) = token_header {
            builder = builder.header("X-API-Token", token);
        }
        builder.body(Body::empty()).unwrap()
    }

    fn clipboard_post_request(
        uri: &str,
        token_header: Option<&str>,
        body: impl Into<Body>,
    ) -> Request<Body> {
        let mut builder = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(token) = token_header {
            builder = builder.header("X-API-Token", token);
        }
        builder.body(body.into()).unwrap()
    }

    async fn json_body(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .expect("failed to read response body");
        serde_json::from_slice(&bytes).expect("response body is not JSON")
    }

    struct TestFilesDir {
        root: PathBuf,
        files: PathBuf,
    }

    impl TestFilesDir {
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let root = std::env::temp_dir().join(format!(
                "peerscreen-files-test-{}-{nanos}-{id}",
                std::process::id()
            ));
            let files = root.join("files");
            std::fs::create_dir_all(&files).expect("create temp files dir");
            Self { root, files }
        }

        fn root(&self) -> &StdPath {
            &self.root
        }

        fn files(&self) -> &StdPath {
            &self.files
        }
    }

    impl Drop for TestFilesDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn files_state(token: Option<&str>, allow_files: bool, files_dir: &StdPath) -> AppState {
        AppState {
            token: token.map(str::to_owned),
            allow_control: false,
            allow_clipboard: false,
            clipboard: Arc::new(MemoryClipboard::new()),
            allow_files,
            files_dir: files_dir.to_path_buf(),
            fps: 1,
            quality: 50,
            monitor: 0,
            list_monitors: fixture_monitors,
            max_clients: 8,
            active_clients: Arc::new(AtomicUsize::new(0)),
            started: Instant::now(),
        }
    }

    fn files_request(
        method: &str,
        uri: &str,
        token_header: Option<&str>,
        body: impl Into<Body>,
    ) -> Request<Body> {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(token) = token_header {
            builder = builder.header("X-API-Token", token);
        }
        builder.body(body.into()).unwrap()
    }

    fn bearer_request(
        method: &str,
        uri: &str,
        token: &str,
        body: impl Into<Body>,
    ) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("Authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(body.into())
            .unwrap()
    }

    #[tokio::test]
    async fn health_and_index_work() {
        let app = router(test_state());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1_000_000)
            .await
            .unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(body.contains("WebSocket"));
        assert!(body.contains("/ws"));
    }

    #[test]
    fn token_validation() {
        let state = test_state();
        assert!(!token_ok(&state, &TokenQuery { token: None }));
        assert!(!token_ok(
            &state,
            &TokenQuery {
                token: Some("wrong".into())
            }
        ));
        assert!(token_ok(
            &state,
            &TokenQuery {
                token: Some("secret".into())
            }
        ));
        let open = AppState {
            token: None,
            ..state
        };
        assert!(token_ok(&open, &TokenQuery { token: None }));
    }

    #[test]
    fn auth_helpers_compare_and_extract_tokens() {
        assert!(constant_time_eq("secret", "secret"));
        assert!(!constant_time_eq("secret", "secre"));
        assert!(!constant_time_eq("secret", "secreT"));
        assert!(!constant_time_eq("", "secret"));
        assert!(!constant_time_eq("secret", ""));
        assert!(constant_time_eq("", ""));
        assert!(constant_time_eq("tökén", "tökén"));

        let state = test_state();
        let mut headers = HeaderMap::new();
        assert!(!request_authorized(&state, None, &headers));
        assert!(request_authorized(&state, Some("secret"), &headers));
        assert!(!request_authorized(&state, Some("wrong"), &headers));

        headers.insert("x-api-token", HeaderValue::from_static("secret"));
        assert!(request_authorized(&state, None, &headers));
        headers.insert("x-api-token", HeaderValue::from_static("wrong"));
        assert!(!request_authorized(&state, None, &headers));

        headers.remove("x-api-token");
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        assert!(request_authorized(&state, None, &headers));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("bearer secret"),
        );
        assert!(request_authorized(&state, None, &headers));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer wrong"),
        );
        assert!(!request_authorized(&state, None, &headers));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Basic secret"),
        );
        assert!(!request_authorized(&state, None, &headers));
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer "));
        assert!(!request_authorized(&state, None, &headers));
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer"));
        assert!(!request_authorized(&state, None, &headers));

        // Either a valid X-API-Token or a valid Bearer token authorizes the request.
        headers.insert("x-api-token", HeaderValue::from_static("wrong"));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        assert!(request_authorized(&state, None, &headers));

        let open = AppState {
            token: None,
            ..test_state()
        };
        assert!(request_authorized(&open, None, &HeaderMap::new()));
    }

    fn assert_security_headers(headers: &HeaderMap, label: &str) {
        let expected = [
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'self'; img-src 'self' blob: data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; connect-src 'self' ws: wss:; frame-ancestors 'none'",
            ),
        ];
        for (name, value) in expected {
            assert_eq!(
                headers.get(&name).and_then(|value| value.to_str().ok()),
                Some(value),
                "{label}: unexpected {name}"
            );
        }
    }

    #[tokio::test]
    async fn security_headers_are_applied_to_responses() {
        let app = router(test_state());
        let cases = [
            ("GET", "/health", StatusCode::OK),
            ("GET", "/", StatusCode::OK),
            ("GET", "/api/status", StatusCode::UNAUTHORIZED),
            ("GET", "/api/monitors?token=secret", StatusCode::OK),
            ("GET", "/api/status?token=secret", StatusCode::OK),
            ("GET", "/api/does-not-exist", StatusCode::NOT_FOUND),
        ];
        for (method, uri, status) in cases {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), status, "{method} {uri}");
            assert_security_headers(response.headers(), &format!("{method} {uri}"));
        }
    }

    #[tokio::test]
    async fn status_endpoint_requires_token_and_reports_server_state() {
        let mut state = test_state();
        state.max_clients = 4;
        state.active_clients.store(2, Ordering::SeqCst);
        state.started = Instant::now() - Duration::from_secs(10);
        let app = router(state.clone());

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(json_body(response).await["error"].is_string());

        for uri in ["/api/status?token=wrong", "/api/status"] {
            let mut builder = Request::builder().uri(uri);
            if uri == "/api/status" {
                builder = builder.header("X-API-Token", "wrong");
            }
            let response = app
                .clone()
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }

        let cases = [
            ("/api/status?token=secret", None),
            ("/api/status", Some(("X-API-Token", "secret"))),
            ("/api/status", Some(("Authorization", "Bearer secret"))),
            ("/api/status", Some(("Authorization", "bearer secret"))),
        ];
        for (uri, header) in cases {
            let mut builder = Request::builder().uri(uri);
            if let Some((name, value)) = header {
                builder = builder.header(name, value);
            }
            let response = app
                .clone()
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{uri} {header:?}");
            let body = json_body(response).await;
            assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
            assert!(body["uptime_seconds"].as_u64().unwrap() >= 5);
            assert_eq!(body["active_clients"], 2);
            assert_eq!(body["max_clients"], 4);
        }

        // Health remains public even when a token is configured.
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(json_body(response).await, json!({ "status": "ok" }));
    }

    #[tokio::test]
    async fn bearer_authorization_works_across_protected_endpoints() {
        let dir = TestFilesDir::new();
        let memory = Arc::new(MemoryClipboard::with_text("host secret"));
        let state = AppState {
            token: Some("secret".into()),
            allow_clipboard: true,
            clipboard: memory.clone(),
            allow_files: true,
            files_dir: dir.files().to_path_buf(),
            ..test_state()
        };
        let app = router(state);

        let cases = [
            ("GET", "/api/status", Body::empty()),
            ("GET", "/api/monitors", Body::empty()),
            ("GET", "/api/clipboard", Body::empty()),
            (
                "POST",
                "/api/clipboard",
                Body::from(r#"{"text":"via bearer"}"#),
            ),
            ("GET", "/api/files", Body::empty()),
            (
                "POST",
                "/api/files?name=bearer.txt",
                Body::from("uploaded with bearer"),
            ),
            ("GET", "/api/files/bearer.txt", Body::empty()),
        ];
        for (method, uri, body) in cases {
            let response = app
                .clone()
                .oneshot(bearer_request(method, uri, "secret", body))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{method} {uri}");
        }
        assert_eq!(memory.current().as_deref(), Some("via bearer"));
        assert_eq!(
            std::fs::read_to_string(dir.files().join("bearer.txt")).unwrap(),
            "uploaded with bearer"
        );

        for auth in ["Bearer wrong", "Basic secret", "Bearer"] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/status")
                        .header("Authorization", auth)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{auth}");
        }
    }

    #[tokio::test]
    async fn clipboard_endpoints_require_token() {
        let memory = Arc::new(MemoryClipboard::with_text("host secret"));
        let app = router(clipboard_state(Some("secret"), true, &memory));

        let response = app
            .clone()
            .oneshot(clipboard_get_request("/api/clipboard", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(json_body(response).await["error"].is_string());

        let response = app
            .clone()
            .oneshot(clipboard_get_request("/api/clipboard?token=wrong", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(clipboard_get_request("/api/clipboard", Some("wrong")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(clipboard_post_request(
                "/api/clipboard",
                None,
                r#"{"text":"intruder"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(memory.current().as_deref(), Some("host secret"));

        let response = app
            .clone()
            .oneshot(clipboard_get_request("/api/clipboard?token=secret", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(clipboard_get_request("/api/clipboard", Some("secret")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(clipboard_post_request(
                "/api/clipboard",
                Some("secret"),
                r#"{"text":"via header"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let open = router(clipboard_state(None, true, &memory));
        let response = open
            .oneshot(clipboard_get_request("/api/clipboard", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn clipboard_disabled_returns_forbidden() {
        let memory = Arc::new(MemoryClipboard::with_text("host secret"));
        let app = router(clipboard_state(Some("secret"), false, &memory));

        let response = app
            .clone()
            .oneshot(clipboard_get_request("/api/clipboard?token=secret", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = json_body(response).await;
        assert!(body["error"].as_str().unwrap().contains("disabled"));

        let response = app
            .clone()
            .oneshot(clipboard_post_request(
                "/api/clipboard?token=secret",
                None,
                r#"{"text":"new"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(json_body(response).await["error"].is_string());
        assert_eq!(memory.current().as_deref(), Some("host secret"));

        // Authentication is still checked before the feature flag.
        let response = app
            .oneshot(clipboard_get_request("/api/clipboard", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn clipboard_roundtrip_with_memory_backend() {
        let memory = Arc::new(MemoryClipboard::with_text("hello from host"));
        let app = router(clipboard_state(Some("secret"), true, &memory));

        let response = app
            .clone()
            .oneshot(clipboard_get_request("/api/clipboard?token=secret", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            json_body(response).await,
            json!({ "text": "hello from host" })
        );

        let body = serde_json::to_vec(&json!({ "text": "from browser ✓" })).unwrap();
        let response = app
            .clone()
            .oneshot(clipboard_post_request(
                "/api/clipboard?token=secret",
                None,
                body,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(json_body(response).await, json!({ "status": "ok" }));
        assert_eq!(memory.current().as_deref(), Some("from browser ✓"));

        let response = app
            .oneshot(clipboard_get_request("/api/clipboard", Some("secret")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            json_body(response).await,
            json!({ "text": "from browser ✓" })
        );
    }

    #[tokio::test]
    async fn clipboard_enforces_size_limit() {
        let memory = Arc::new(MemoryClipboard::with_text("small"));
        let app = router(clipboard_state(None, true, &memory));

        let too_large = "a".repeat(MAX_CLIPBOARD_BYTES + 1);
        let body = serde_json::to_vec(&json!({ "text": too_large })).unwrap();
        let response = app
            .clone()
            .oneshot(clipboard_post_request("/api/clipboard", None, body))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(json_body(response).await["error"].is_string());
        assert_eq!(memory.current().as_deref(), Some("small"));

        let at_limit = "a".repeat(MAX_CLIPBOARD_BYTES);
        let body = serde_json::to_vec(&json!({ "text": at_limit })).unwrap();
        let response = app
            .oneshot(clipboard_post_request("/api/clipboard", None, body))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            memory.current().map(|text| text.len()),
            Some(MAX_CLIPBOARD_BYTES)
        );
    }

    #[tokio::test]
    async fn clipboard_rejects_invalid_json() {
        let memory = Arc::new(MemoryClipboard::with_text("keep"));
        let app = router(clipboard_state(None, true, &memory));

        for body in [
            "",
            "not json",
            "{",
            r#"{"text": 42}"#,
            r#"{"other": "value"}"#,
        ] {
            let response = app
                .clone()
                .oneshot(clipboard_post_request("/api/clipboard", None, body))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "body: {body:?}");
            assert!(json_body(response).await["error"].is_string());
        }
        assert_eq!(memory.current().as_deref(), Some("keep"));
    }

    #[tokio::test]
    async fn clipboard_backend_errors_return_500_json() {
        let memory = Arc::new(MemoryClipboard::with_text("seed"));
        let app = router(clipboard_state(None, true, &memory));

        memory.set_fail_get(true);
        let response = app
            .clone()
            .oneshot(clipboard_get_request("/api/clipboard", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(json_body(response).await["error"]
            .as_str()
            .unwrap()
            .contains("failed to read clipboard"));
        memory.set_fail_get(false);

        memory.set_fail_set(true);
        let response = app
            .clone()
            .oneshot(clipboard_post_request(
                "/api/clipboard",
                None,
                r#"{"text":"nope"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(json_body(response).await["error"]
            .as_str()
            .unwrap()
            .contains("failed to write clipboard"));
        memory.set_fail_set(false);

        let empty = Arc::new(MemoryClipboard::new());
        let empty_app = router(clipboard_state(None, true, &empty));
        let response = empty_app
            .oneshot(clipboard_get_request("/api/clipboard", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(json_body(response).await["error"].is_string());
    }

    #[test]
    fn index_has_clipboard_controls() {
        assert!(INDEX_HTML.contains("Get clipboard"));
        assert!(INDEX_HTML.contains("Send clipboard"));
        assert!(INDEX_HTML.contains("/api/clipboard"));
        assert!(INDEX_HTML.contains("X-API-Token"));
        assert!(INDEX_HTML.contains("navigator.clipboard.writeText"));
        assert!(INDEX_HTML.contains("id=\"clipboard-text\""));
        assert!(INDEX_HTML.contains("id=\"clipboard-status\""));
    }

    #[test]
    fn index_has_files_panel() {
        assert!(INDEX_HTML.contains("id=\"files\""));
        assert!(INDEX_HTML.contains("aria-label=\"Files\""));
        assert!(INDEX_HTML.contains("id=\"file-input\""));
        assert!(INDEX_HTML.contains("type=\"file\""));
        assert!(INDEX_HTML.contains("id=\"file-upload\""));
        assert!(INDEX_HTML.contains("id=\"files-refresh\""));
        assert!(INDEX_HTML.contains("id=\"files-status\""));
        assert!(INDEX_HTML.contains("id=\"files-list\""));
        assert!(INDEX_HTML.contains("Upload"));
        assert!(INDEX_HTML.contains("Delete"));
        assert!(INDEX_HTML.contains("/api/files"));
        assert!(INDEX_HTML.contains("overwrite"));
        assert!(INDEX_HTML.contains("params.set('token', token)"));
    }

    #[test]
    fn index_has_double_click_drag_and_fullscreen_controls() {
        assert!(INDEX_HTML.contains("id=\"fullscreen\""));
        assert!(INDEX_HTML.contains("Fullscreen"));
        assert!(INDEX_HTML.contains("requestFullscreen"));
        assert!(INDEX_HTML.contains("exitFullscreen"));
        assert!(INDEX_HTML.contains("draggable=\"false\""));
        assert!(INDEX_HTML.contains("touch-action: none"));
        assert!(INDEX_HTML.contains("addEventListener('dblclick'"));
        assert!(INDEX_HTML.contains("count: 2"));
        assert!(INDEX_HTML.contains("clickTimer"));
        assert!(INDEX_HTML.contains("setTimeout"));
        assert!(INDEX_HTML.contains("clearTimeout"));
        assert!(INDEX_HTML.contains("addEventListener('pointerdown'"));
        assert!(INDEX_HTML.contains("addEventListener('pointerup'"));
        assert!(INDEX_HTML.contains("addEventListener('pointercancel'"));
        assert!(INDEX_HTML.contains("setPointerCapture"));
        assert!(INDEX_HTML.contains("distance >= 6"));
        assert!(INDEX_HTML.contains("suppressClickUntil"));
        assert!(INDEX_HTML.contains("type: 'drag'"));
        assert!(INDEX_HTML.contains("x1: start.x, y1: start.y, x2: end.x, y2: end.y"));
        // Existing interactions remain wired up.
        assert!(INDEX_HTML.contains("button: 'right'"));
        assert!(INDEX_HTML.contains("addEventListener('wheel'"));
        assert!(INDEX_HTML.contains("addEventListener('keydown'"));
        assert!(INDEX_HTML.contains("type: 'key'"));
        assert!(INDEX_HTML.contains("type: 'scroll'"));
        // The viewer authenticates monitor discovery with the token.
        assert!(INDEX_HTML.contains("monitorHeaders"));
        assert!(INDEX_HTML.contains("'X-API-Token': token"));
    }

    #[test]
    fn validate_upload_checks_name_and_size() {
        assert!(validate_upload("report 2026-01.txt", 0).is_ok());
        assert!(validate_upload("archive.tar.gz", MAX_FILE_SIZE).is_ok());
        assert!(validate_upload(&"a".repeat(MAX_FILE_NAME_LEN), 1).is_ok());

        let err = validate_upload("report.txt", MAX_FILE_SIZE + 1).unwrap_err();
        assert_eq!(err.0, StatusCode::PAYLOAD_TOO_LARGE);

        let mut invalid = vec![
            String::new(),
            ".".to_owned(),
            "..".to_owned(),
            ".hidden".to_owned(),
            "a/b".to_owned(),
            "a\\b".to_owned(),
            "a..b".to_owned(),
            " lead".to_owned(),
            "trail ".to_owned(),
            "bad\nname".to_owned(),
            "bad\tname".to_owned(),
            "bad\u{0}name".to_owned(),
            "q?.txt".to_owned(),
            "caf\u{e9}.txt".to_owned(),
            "CON".to_owned(),
            "nul.txt".to_owned(),
            "COM1".to_owned(),
            "lpt9.log".to_owned(),
            "a".repeat(MAX_FILE_NAME_LEN + 1),
        ];
        invalid.push(format!("..{}", "a".repeat(10)));
        for name in invalid {
            let err = validate_upload(&name, 0).unwrap_err();
            assert_eq!(err.0, StatusCode::BAD_REQUEST, "name: {name:?}");
        }
    }

    #[tokio::test]
    async fn files_endpoints_disabled_return_forbidden() {
        let dir = TestFilesDir::new();
        let app = router(files_state(Some("secret"), false, dir.files()));

        let cases = [
            ("GET", "/api/files?token=secret", Body::empty()),
            (
                "POST",
                "/api/files?token=secret&name=test.txt",
                Body::from("data"),
            ),
            ("GET", "/api/files/test.txt?token=secret", Body::empty()),
            ("DELETE", "/api/files/test.txt?token=secret", Body::empty()),
        ];
        for (method, uri, body) in cases {
            let response = app
                .clone()
                .oneshot(files_request(method, uri, None, body))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {uri}");
            let body = json_body(response).await;
            assert!(body["error"].as_str().unwrap().contains("disabled"));
        }

        // Authentication is still checked before the feature flag.
        let response = app
            .clone()
            .oneshot(files_request("GET", "/api/files", None, Body::empty()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .oneshot(files_request(
                "POST",
                "/api/files?name=test.txt",
                None,
                Body::from("data"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(std::fs::read_dir(dir.files()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn files_endpoints_require_token() {
        let dir = TestFilesDir::new();
        let app = router(files_state(Some("secret"), true, dir.files()));

        let response = app
            .clone()
            .oneshot(files_request("GET", "/api/files", None, Body::empty()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(json_body(response).await["error"].is_string());

        let response = app
            .clone()
            .oneshot(files_request(
                "GET",
                "/api/files?token=wrong",
                None,
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(files_request(
                "GET",
                "/api/files",
                Some("wrong"),
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(files_request(
                "POST",
                "/api/files?name=secret.txt",
                None,
                Body::from("intruder"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(std::fs::read_dir(dir.files()).unwrap().count(), 0);

        let response = app
            .clone()
            .oneshot(files_request(
                "GET",
                "/api/files?token=secret",
                None,
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(files_request(
                "GET",
                "/api/files",
                Some("secret"),
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(files_request(
                "POST",
                "/api/files?token=secret&name=query.txt",
                None,
                Body::from("via query"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .oneshot(files_request(
                "POST",
                "/api/files?name=header.txt",
                Some("secret"),
                Body::from("via header"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(dir.files().join("header.txt")).unwrap(),
            "via header"
        );

        let open = router(files_state(None, true, dir.files()));
        let response = open
            .oneshot(files_request("GET", "/api/files", None, Body::empty()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn files_upload_list_download_delete_roundtrip() {
        let dir = TestFilesDir::new();
        std::fs::write(dir.files().join(".hidden"), "top secret").unwrap();
        std::fs::create_dir(dir.files().join("subdir")).unwrap();
        let app = router(files_state(Some("secret"), true, dir.files()));

        let response = app
            .clone()
            .oneshot(files_request(
                "POST",
                "/api/files?token=secret&name=b%20note.txt",
                None,
                Body::from("hello files"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            json_body(response).await,
            json!({ "status": "ok", "name": "b note.txt", "size": 11 })
        );

        let binary = vec![0u8, 255, 1, 2, 3, 128];
        let response = app
            .clone()
            .oneshot(files_request(
                "POST",
                "/api/files?token=secret&name=a.bin",
                None,
                Body::from(binary.clone()),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            json_body(response).await,
            json!({ "status": "ok", "name": "a.bin", "size": binary.len() })
        );

        let response = app
            .clone()
            .oneshot(files_request(
                "GET",
                "/api/files?token=secret",
                None,
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = json_body(response).await;
        let files = body["files"].as_array().expect("files array");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0]["name"], "a.bin");
        assert_eq!(files[0]["size"], binary.len());
        assert!(files[0]["modified"].is_u64());
        assert_eq!(files[1]["name"], "b note.txt");
        assert_eq!(files[1]["size"], 11);
        assert!(files[1]["modified"].is_u64());
        assert!(files.iter().all(|file| file["name"] != ".hidden"));
        assert!(files.iter().all(|file| file["name"] != "subdir"));

        let response = app
            .clone()
            .oneshot(files_request(
                "GET",
                "/api/files/a.bin?token=secret",
                None,
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap(),
            "application/octet-stream"
        );
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_DISPOSITION)
                .unwrap()
                .to_str()
                .unwrap(),
            "attachment; filename=\"a.bin\""
        );
        let bytes = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(bytes.as_ref(), binary.as_slice());

        let response = app
            .clone()
            .oneshot(files_request(
                "GET",
                "/api/files/b%20note.txt",
                Some("secret"),
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(bytes.as_ref(), b"hello files");

        let response = app
            .clone()
            .oneshot(files_request(
                "GET",
                "/api/files/missing.txt?token=secret",
                None,
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(json_body(response).await["error"].is_string());

        let response = app
            .clone()
            .oneshot(files_request(
                "DELETE",
                "/api/files/a.bin?token=secret",
                None,
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(json_body(response).await, json!({ "status": "deleted" }));
        assert!(!dir.files().join("a.bin").exists());

        let response = app
            .clone()
            .oneshot(files_request(
                "GET",
                "/api/files?token=secret",
                None,
                Body::empty(),
            ))
            .await
            .unwrap();
        let body = json_body(response).await;
        let files = body["files"].as_array().expect("files array");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["name"], "b note.txt");

        let response = app
            .clone()
            .oneshot(files_request(
                "DELETE",
                "/api/files/a.bin?token=secret",
                None,
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = app
            .oneshot(files_request(
                "GET",
                "/api/files/a.bin?token=secret",
                None,
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn files_upload_conflict_and_overwrite() {
        let dir = TestFilesDir::new();
        let app = router(files_state(Some("secret"), true, dir.files()));

        let response = app
            .clone()
            .oneshot(files_request(
                "POST",
                "/api/files?token=secret&name=dup.txt",
                None,
                Body::from("one"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(files_request(
                "POST",
                "/api/files?token=secret&name=dup.txt",
                None,
                Body::from("two-two"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert!(json_body(response).await["error"]
            .as_str()
            .unwrap()
            .contains("exists"));
        assert_eq!(
            std::fs::read_to_string(dir.files().join("dup.txt")).unwrap(),
            "one"
        );

        let response = app
            .clone()
            .oneshot(files_request(
                "POST",
                "/api/files?token=secret&name=dup.txt&overwrite=true",
                None,
                Body::from("two-two"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            json_body(response).await,
            json!({ "status": "ok", "name": "dup.txt", "size": 7 })
        );
        assert_eq!(
            std::fs::read_to_string(dir.files().join("dup.txt")).unwrap(),
            "two-two"
        );

        let response = app
            .clone()
            .oneshot(files_request(
                "POST",
                "/api/files?token=secret&name=new.txt&overwrite=true",
                None,
                Body::from("fresh"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(dir.files().join("new.txt")).unwrap(),
            "fresh"
        );

        let response = app
            .oneshot(files_request(
                "GET",
                "/api/files?token=secret",
                None,
                Body::empty(),
            ))
            .await
            .unwrap();
        let body = json_body(response).await;
        let files = body["files"].as_array().expect("files array");
        assert_eq!(files.len(), 2);
        let dup = files
            .iter()
            .find(|file| file["name"] == "dup.txt")
            .expect("dup.txt in list");
        assert_eq!(dup["size"], 7);
    }

    #[tokio::test]
    async fn files_reject_invalid_names_and_traversal() {
        let dir = TestFilesDir::new();
        let outside = dir.root().join("secret.txt");
        std::fs::write(&outside, "outside secret").unwrap();
        let app = router(files_state(Some("secret"), true, dir.files()));

        let post_names = [
            "",
            "..%2Fsecret.txt",
            "..%5Csecret.txt",
            "%2E%2E",
            ".hidden",
            "sub%2Ffile.txt",
            "bad%00name.txt",
            "bad%0Aname.txt",
            "CON",
            "com1.txt",
        ];
        for name in post_names {
            let response = app
                .clone()
                .oneshot(files_request(
                    "POST",
                    &format!("/api/files?token=secret&name={name}"),
                    None,
                    Body::from("pwned"),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "name: {name}");
            assert!(json_body(response).await["error"].is_string());
        }
        let long_name = "a".repeat(MAX_FILE_NAME_LEN + 1);
        let response = app
            .clone()
            .oneshot(files_request(
                "POST",
                &format!("/api/files?token=secret&name={long_name}"),
                None,
                Body::from("pwned"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = app
            .clone()
            .oneshot(files_request(
                "POST",
                "/api/files?token=secret",
                None,
                Body::from("pwned"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(json_body(response).await["error"]
            .as_str()
            .unwrap()
            .contains("name"));

        let traversal_paths = [
            "/api/files/..%2Fsecret.txt?token=secret",
            "/api/files/%2E%2E%2Fsecret.txt?token=secret",
            "/api/files/..%5Csecret.txt?token=secret",
        ];
        for uri in traversal_paths {
            let response = app
                .clone()
                .oneshot(files_request("GET", uri, None, Body::empty()))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "GET {uri}");

            let response = app
                .clone()
                .oneshot(files_request("DELETE", uri, None, Body::empty()))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "DELETE {uri}");
        }

        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside secret");
        assert_eq!(std::fs::read_dir(dir.files()).unwrap().count(), 0);

        let response = app
            .oneshot(files_request(
                "POST",
                "/api/files?token=secret&name=report%202026-01.txt",
                None,
                Body::from("valid"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(dir.files().join("report 2026-01.txt")).unwrap(),
            "valid"
        );
    }

    #[tokio::test]
    async fn files_upload_enforces_size_limit() {
        let dir = TestFilesDir::new();
        let app = router(files_state(Some("secret"), true, dir.files()));

        let too_large = vec![b'a'; MAX_FILE_SIZE + 1];
        let response = app
            .clone()
            .oneshot(files_request(
                "POST",
                "/api/files?token=secret&name=big.bin",
                None,
                Body::from(too_large),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(json_body(response).await["error"].is_string());
        assert_eq!(std::fs::read_dir(dir.files()).unwrap().count(), 0);

        // Authentication is still checked before the body limit rejection.
        let too_large = vec![b'a'; MAX_FILE_SIZE + 1];
        let response = app
            .oneshot(files_request(
                "POST",
                "/api/files?name=big.bin",
                None,
                Body::from(too_large),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn files_upload_accepts_empty_body() {
        let dir = TestFilesDir::new();
        let app = router(files_state(Some("secret"), true, dir.files()));

        let response = app
            .clone()
            .oneshot(files_request(
                "POST",
                "/api/files?token=secret&name=empty.txt",
                None,
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            json_body(response).await,
            json!({ "status": "ok", "name": "empty.txt", "size": 0 })
        );

        let response = app
            .oneshot(files_request(
                "GET",
                "/api/files/empty.txt?token=secret",
                None,
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert!(bytes.is_empty());
    }

    #[test]
    fn resolves_stream_settings_and_rejects_invalid_values() {
        let state = test_state();
        let defaults = resolve_settings(
            &state,
            &WsQuery {
                token: None,
                monitor: None,
                fps: None,
                quality: None,
            },
        )
        .unwrap();
        assert_eq!(
            defaults,
            StreamSettings {
                monitor: 0,
                fps: 1,
                quality: 50
            }
        );

        let custom = resolve_settings(
            &state,
            &WsQuery {
                token: None,
                monitor: Some(2),
                fps: Some(15),
                quality: Some(80),
            },
        )
        .unwrap();
        assert_eq!(
            custom,
            StreamSettings {
                monitor: 2,
                fps: 15,
                quality: 80
            }
        );

        for query in [
            WsQuery {
                token: None,
                monitor: Some(-1),
                fps: None,
                quality: None,
            },
            WsQuery {
                token: None,
                monitor: None,
                fps: Some(0),
                quality: None,
            },
            WsQuery {
                token: None,
                monitor: None,
                fps: Some(31),
                quality: None,
            },
            WsQuery {
                token: None,
                monitor: None,
                fps: None,
                quality: Some(0),
            },
            WsQuery {
                token: None,
                monitor: None,
                fps: None,
                quality: Some(101),
            },
        ] {
            assert!(resolve_settings(&state, &query).is_err());
        }
    }

    #[test]
    fn client_limiter_enforces_max_and_releases_on_drop() {
        let mut state = test_state();
        state.max_clients = 2;
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 0);

        let first = try_acquire_client(&state).expect("first client");
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 1);
        let second = try_acquire_client(&state).expect("second client");
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 2);
        assert!(try_acquire_client(&state).is_none());
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 2);

        drop(first);
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 1);
        let third = try_acquire_client(&state).expect("slot freed by drop");
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 2);

        drop(second);
        drop(third);
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn client_limiter_clamps_zero_to_one() {
        let mut state = test_state();
        state.max_clients = 0;
        let guard = try_acquire_client(&state).expect("first client within clamped limit");
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 1);
        assert!(try_acquire_client(&state).is_none());
        drop(guard);
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn websocket_preparation_rejects_unauthorized_and_over_limit_clients() {
        let mut state = test_state();
        state.max_clients = 1;
        let query = |token: Option<&str>, fps: Option<i64>| WsQuery {
            token: token.map(str::to_owned),
            monitor: None,
            fps,
            quality: None,
        };
        let no_headers = HeaderMap::new();

        let response = prepare_ws(&state, &query(None, None), &no_headers).unwrap_err();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(json_body(response).await["error"].is_string());

        let response = prepare_ws(&state, &query(Some("wrong"), None), &no_headers).unwrap_err();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let mut wrong_bearer = HeaderMap::new();
        wrong_bearer.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer wrong"),
        );
        let response = prepare_ws(&state, &query(None, None), &wrong_bearer).unwrap_err();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response =
            prepare_ws(&state, &query(Some("secret"), Some(99)), &no_headers).unwrap_err();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(json_body(response).await["error"].is_string());

        let (settings, guard) = prepare_ws(&state, &query(Some("secret"), Some(10)), &no_headers)
            .expect("first client should be accepted");
        assert_eq!(settings.fps, 10);
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 1);

        let response = prepare_ws(&state, &query(Some("secret"), None), &no_headers).unwrap_err();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = json_body(response).await;
        assert!(body["error"].as_str().unwrap().contains("concurrent"));
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 1);

        // Bearer auth is checked before the client limit and reaches the limiter.
        let mut bearer = HeaderMap::new();
        bearer.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        let response = prepare_ws(&state, &query(None, None), &bearer).unwrap_err();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

        drop(guard);
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 0);

        let (_, replacement) =
            prepare_ws(&state, &query(None, None), &bearer).expect("slot freed after guard drop");
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 1);
        drop(replacement);
        assert_eq!(state.active_clients.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn monitors_endpoint_requires_token_and_viewer_controls_work() {
        let app = router(test_state());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/monitors")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(json_body(response).await["error"].is_string());

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/monitors?token=wrong")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/monitors")
                    .header("X-API-Token", "wrong")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/monitors?token=secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = json_body(response).await;
        assert_eq!(body["monitors"][0]["x"], -1920);
        assert_eq!(body["monitors"][0]["y"], -100);
        assert_eq!(body["defaults"]["fps"], 1);
        assert_eq!(body["defaults"]["quality"], 50);
        assert_eq!(body["defaults"]["monitor"], 0);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/monitors")
                    .header("Authorization", "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/monitors")
                    .header("X-API-Token", "secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let open = router(AppState {
            token: None,
            ..test_state()
        });
        let response = open
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/monitors")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = open
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1_000_000)
            .await
            .unwrap();
        let html = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(html.contains("monitor-select"));
        assert!(html.contains("fps-input"));
        assert!(html.contains("quality-input"));
        assert!(html.contains("apply-stream"));
        assert!(html.contains("/api/monitors"));
        assert!(html.contains("'X-API-Token': token"));
    }
}
