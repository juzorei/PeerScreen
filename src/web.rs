use crate::capture::capture_jpeg;
use crate::clipboard::Clipboard;
use crate::input::{inject, InputEvent};
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Query, State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// Maximum clipboard text size accepted by `POST /api/clipboard`.
const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub token: Option<String>,
    pub allow_control: bool,
    pub allow_clipboard: bool,
    pub clipboard: Arc<dyn Clipboard>,
    pub fps: u32,
    pub quality: u8,
    pub monitor: usize,
}

#[derive(Debug, Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ClipboardRequest {
    text: String,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/health", get(health))
        .route("/ws", get(ws_handler))
        .route("/api/clipboard", get(get_clipboard).post(post_clipboard))
        .with_state(state)
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

fn token_ok(state: &AppState, query: &TokenQuery) -> bool {
    match &state.token {
        Some(expected) => query.token.as_deref() == Some(expected.as_str()),
        None => true,
    }
}

fn header_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("x-api-token")
        .and_then(|value| value.to_str().ok())
}

fn request_authorized(state: &AppState, query: &TokenQuery, headers: &HeaderMap) -> bool {
    match &state.token {
        Some(expected) => {
            query.token.as_deref() == Some(expected.as_str())
                || header_token(headers) == Some(expected.as_str())
        }
        None => true,
    }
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

async fn get_clipboard(
    Query(query): Query<TokenQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    if !request_authorized(&state, &query, &headers) {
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
    if !request_authorized(&state, &query, &headers) {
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

async fn ws_handler(
    Query(query): Query<TokenQuery>,
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> Response {
    if !token_ok(&state, &query) {
        return (StatusCode::UNAUTHORIZED, "invalid or missing token").into_response();
    }
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: AppState) {
    let (mut sender, mut receiver) = socket.split();
    let dims = Arc::new(Mutex::new((1u32, 1u32)));
    let dims_send = dims.clone();
    let dims_recv = dims.clone();
    let fps = state.fps.clamp(1, 30) as u64;
    let quality = state.quality;
    let monitor = state.monitor;
    let allow_control = state.allow_control;

    let send_task = tokio::spawn(async move {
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
            match capture {
                Ok(Ok(frame)) => {
                    *dims_send.lock().await = (frame.width, frame.height);
                    if sender
                        .send(Message::Binary(frame.jpeg.into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(Err(err)) => {
                    let _ = sender
                        .send(Message::Text(format!("capture error: {err}").into()))
                        .await;
                }
                Err(err) => {
                    let _ = sender
                        .send(Message::Text(format!("capture task failed: {err}").into()))
                        .await;
                    break;
                }
            }
        }
    });

    let recv_task = tokio::spawn(async move {
        while let Some(Ok(message)) = receiver.next().await {
            if let Message::Text(text) = message {
                if !allow_control {
                    continue;
                }
                match serde_json::from_str::<InputEvent>(&text) {
                    Ok(event) => {
                        let (width, height) = *dims_recv.lock().await;
                        if let Err(err) = inject(&event, width, height) {
                            tracing::warn!("input injection failed: {err:#}");
                        }
                    }
                    Err(err) => tracing::debug!("ignoring invalid input event: {err}"),
                }
            }
        }
    });

    tokio::select! {
        _ = send_task => {},
        _ = recv_task => {},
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
  main { flex: 1; display: flex; align-items: center; justify-content: center; padding: 12px; }
  img { max-width: 100%; max-height: calc(100vh - 200px); image-rendering: auto; border-radius: 8px; border: 1px solid #22304d; background: #000; outline: none; }
  #status { color: #93a4c3; font-size: 12px; }
  .pill { padding: 3px 8px; border-radius: 999px; background: #1f2937; }
</style>
</head>
<body>
<header>
  <strong>PeerScreen</strong>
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
<main>
  <img id="screen" alt="Remote screen" tabindex="0">
</main>
<script>
const params = new URLSearchParams(location.search);
const token = params.get('token') || '';
const img = document.getElementById('screen');
const statusEl = document.getElementById('status');
let lastUrl = null;
let wsUrl = (location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/ws';
if (token) wsUrl += '?token=' + encodeURIComponent(token);
const ws = new WebSocket(wsUrl);
ws.binaryType = 'blob';
ws.onopen = () => { statusEl.textContent = 'connected'; };
ws.onclose = () => { statusEl.textContent = 'disconnected'; };
ws.onerror = () => { statusEl.textContent = 'connection error'; };
ws.onmessage = (event) => {
  if (typeof event.data === 'string') { statusEl.textContent = event.data; return; }
  const url = URL.createObjectURL(event.data);
  const old = lastUrl;
  lastUrl = url;
  img.src = url;
  if (old) URL.revokeObjectURL(old);
};
function send(obj) { if (ws.readyState === 1) ws.send(JSON.stringify(obj)); }
function normalized(event) {
  const rect = img.getBoundingClientRect();
  return { x: (event.clientX - rect.left) / Math.max(rect.width, 1), y: (event.clientY - rect.top) / Math.max(rect.height, 1) };
}
img.addEventListener('click', (event) => { const p = normalized(event); send({ type: 'click', x: p.x, y: p.y, button: 'left' }); });
img.addEventListener('contextmenu', (event) => { event.preventDefault(); const p = normalized(event); send({ type: 'click', x: p.x, y: p.y, button: 'right' }); });
img.addEventListener('wheel', (event) => { event.preventDefault(); send({ type: 'scroll', dy: -event.deltaY / 100 }); }, { passive: false });
window.addEventListener('keydown', (event) => {
  if (event.target && event.target.closest && event.target.closest('#clipboard')) return;
  if (event.key.length === 1 || event.key.length > 1) {
    const modifiers = [];
    if (event.ctrlKey) modifiers.push('ctrl');
    if (event.shiftKey) modifiers.push('shift');
    if (event.altKey) modifiers.push('alt');
    if (event.metaKey) modifiers.push('meta');
    const key = event.key === ' ' ? 'Space' : event.key;
    send({ type: 'key', key: key, modifiers: modifiers });
    if (event.key.length > 1 || event.ctrlKey || event.metaKey || event.altKey) event.preventDefault();
  }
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
    use tower::ServiceExt;

    fn test_state() -> AppState {
        AppState {
            token: Some("secret".into()),
            allow_control: false,
            allow_clipboard: false,
            clipboard: Arc::new(MemoryClipboard::new()),
            fps: 1,
            quality: 50,
            monitor: 0,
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
            fps: 1,
            quality: 50,
            monitor: 0,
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
}
