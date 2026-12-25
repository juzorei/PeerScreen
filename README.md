# PeerScreen

[![CI](https://github.com/juzorei/PeerScreen/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/juzorei/PeerScreen/actions/workflows/ci.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)

Browser-based remote screen viewer over WebSocket. A Rust server captures a monitor, encodes JPEG frames and streams them to a browser; optional `--allow-control` input is injected via `enigo`, optional `--allow-clipboard` text clipboard sync is available between the host and the browser, and optional `--allow-files` file transfer exposes a file list, upload, download and delete API with a matching viewer panel. Binding to a non-loopback address requires a shared token unless `--allow-insecure` is passed.

## Why PeerScreen

- View a remote screen from any modern browser without installing a client.
- One Rust binary and a built-in HTML viewer.
- Read-only by default; input control, clipboard sync and file transfer are opt-in.
- Safe defaults: token-less servers stay on loopback, non-loopback binds without a token are refused at startup, security headers are sent on every response, and concurrent streams are limited.
- Works over LAN, VPN or Tailscale without a cloud relay.

## Features

- Monitor capture via `xcap`.
- JPEG frames over WebSocket (`/ws`).
- Built-in viewer at `/`, no external CDN, with a **Fullscreen** button.
- Optional mouse click/move, double-click (`click` with `count` 1–3), drag (`drag` with start/end coordinates), scroll, Unicode characters, special keys (Enter, Backspace, arrows, F1–F12) and modifier shortcuts (Ctrl/Shift/Alt/Meta) via `enigo`.
- Optional text clipboard sync between the host and the browser via `/api/clipboard` and viewer buttons (`--allow-clipboard`).
- Optional file transfer via `/api/files` and the viewer **Files** panel: list, upload raw bytes up to 25 MiB, download and delete files inside a configurable directory (`--allow-files`, `--files-dir`).
- Monitor list via `/api/monitors`; per-connection `monitor`, `fps` and `quality` overrides with viewer controls.
- Shared token authentication via `?token=...`, `X-API-Token` or `Authorization: Bearer` with constant-time comparison; `/health` stays public.
- Authenticated `/api/status` endpoint reporting version, uptime and active/max clients.
- Security headers on all responses (`X-Content-Type-Options`, `X-Frame-Options`, `Referrer-Policy`, `Cache-Control`, `Content-Security-Policy`).
- Concurrent WebSocket client limit (`--max-clients`, default `8`, range 1–64); connections over the limit receive `503` JSON.

## Quick start

```bash
git clone https://github.com/juzorei/PeerScreen.git
cd PeerScreen
cargo build --release

./target/release/peerscreen serve --listen 127.0.0.1:8090 --token change-me --fps 5 --quality 70 --monitor 0
```

Open <http://127.0.0.1:8090/?token=change-me>.

The default `127.0.0.1:8090` listener is loopback-only and can run without a token for local read-only viewing:

```bash
./target/release/peerscreen serve
```

With input control:

```bash
./target/release/peerscreen serve --listen 0.0.0.0:8090 --token change-me --allow-control
```

With clipboard sync:

```bash
./target/release/peerscreen serve --listen 0.0.0.0:8090 --token change-me --allow-clipboard
```

With file transfer:

```bash
./target/release/peerscreen serve --listen 0.0.0.0:8090 --token change-me --allow-files --files-dir ./shared-files
```

Explicitly allow a non-loopback bind without a token (insecure; trusted networks only):

```bash
./target/release/peerscreen serve --listen 0.0.0.0:8090 --allow-insecure
```

## Options

| Option | Default | Description |
| --- | --- | --- |
| `--listen` | `127.0.0.1:8090` | Bind address. Non-loopback addresses require a token unless `--allow-insecure` is passed. |
| `--token` | env `PEERSCREEN_TOKEN` | Shared viewer token; accepted as `?token=...`, `X-API-Token` or `Authorization: Bearer <token>` |
| `--allow-insecure` | off | Allow binding to a non-loopback address without a token (insecure) |
| `--max-clients` | `8` | Maximum concurrent WebSocket streams (1–64); extra connections receive `503` JSON |
| `--fps` | `5` | Frames per second (1–30) |
| `--quality` | `70` | JPEG quality (1–100) |
| `--monitor` | `0` | Monitor index |
| `--allow-control` | off | Enable input injection |
| `--allow-clipboard` | off | Enable host clipboard read/write via `/api/clipboard` |
| `--allow-files` | off | Enable file list/upload/download/delete via `/api/files` and the viewer Files panel |
| `--files-dir` | `peerscreen-files` | Directory used for file transfer; created on startup when `--allow-files` is set |

## HTTP API

When a token is configured, `/api/status`, `/api/monitors`, `/api/clipboard`, `/api/files` and `/ws` require it. Send the token as `?token=...`, the `X-API-Token` header, or `Authorization: Bearer <token>`; tokens are compared in constant time. Requests without a valid token receive `401` JSON. `/health` and `/` are public so the viewer can load and connect with the token from its URL. Clipboard endpoints return `403` JSON unless `--allow-clipboard` is set; file endpoints return `403` JSON unless `--allow-files` is set. Errors use `{"error": "..."}`.

Every response includes `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Cache-Control: no-store` and `Content-Security-Policy: default-src 'self'; img-src 'self' blob: data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; connect-src 'self' ws: wss:; frame-ancestors 'none'`.

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/health` | Public health check: `{"status":"ok"}` |
| `GET` | `/api/status` | Authenticated server status: `{"version":"1.0.0","uptime_seconds":N,"active_clients":N,"max_clients":N}` |
| `GET` | `/api/monitors` | Monitor list and server defaults: `{"monitors":[{"index","name","x","y","width","height","primary"}],"defaults":{"monitor","fps","quality"}}`. Desktop offsets `x` and `y` can be negative or `null` if unavailable. |
| `GET` | `/api/clipboard` | Read the host clipboard: `{"text":"..."}` |
| `POST` | `/api/clipboard` | Set the host clipboard from `{"text":"..."}` (max 1 MiB) |
| `GET` | `/api/files` | List visible files sorted by name: `{"files":[{"name","size","modified"}]}`; `modified` is Unix time in seconds |
| `GET` | `/api/files/{name}` | Download a file as `application/octet-stream` with `Content-Disposition: attachment; filename="..."` |
| `POST` | `/api/files?name=FILE` | Upload the raw request body as `FILE` (max 25 MiB); returns `{"status":"ok","name":"FILE","size":N}` |
| `DELETE` | `/api/files/{name}` | Delete a file; returns `{"status":"deleted"}` |

File API details:

- Names are 1–128 characters and may contain only ASCII letters, digits, `.`, `_`, `-` and spaces. Leading dots, `..`, path separators, control characters and reserved Windows device names are rejected with `400`.
- Hidden files (names starting with `.`) are omitted from `GET /api/files` and cannot be accessed through the API.
- Uploading over an existing name returns `409` JSON unless `?overwrite=true` is passed. The viewer locks the picker and Upload button during the request. Confirmation retries once with the original `File` and name, without clearing a newer selection.
- Missing files return `404` JSON; uploads larger than 25 MiB return `413` JSON.

## How it works

1. The browser opens `/` and loads `/api/monitors` with the token (`X-API-Token` header and `?token=` query when present); the **Monitor / FPS / Quality** controls connect to `/ws?token=...&monitor=...&fps=...&quality=...` and reconnect on **Apply**. **Fullscreen** toggles fullscreen mode for the viewer.
2. The server validates the token and query (monitor >= 0, fps 1–30, quality 1–100; invalid values return `400`), enforces `--max-clients` (returning `503` JSON when full), and sends binary JPEG frames from the selected monitor. Each accepted connection reserves a client slot that is released when either the send or receive task ends and the other task is aborted.
3. The browser updates an `<img>` element using blob URLs. Native image dragging is disabled with `draggable="false"`.
4. With control enabled, the viewer sends JSON input events. Single clicks are debounced briefly so double-clicks can be sent as a single `click` with `count: 2`. Pointer drags past a 6 px threshold send a `drag` event (`x1`,`y1`,`x2`,`y2`), injected as a left press, move and release; the following click is suppressed.
5. With clipboard enabled, the viewer's **Get clipboard** button calls `GET /api/clipboard`, shows the text in the viewer textarea and tries to copy it to the browser clipboard. **Send clipboard** calls `POST /api/clipboard` with `{"text": "..."}` to update the host clipboard. Both endpoints accept the shared token as `?token=...`, `X-API-Token` or `Authorization: Bearer`, return `403` when `--allow-clipboard` is off, and reject clipboard text larger than 1 MiB with `413`.
6. With file transfer enabled, the viewer's **Files** panel loads `GET /api/files`. **Upload** sends the selected file as raw bytes to `POST /api/files?name=...` and asks for confirmation before retrying with `overwrite=true` on `409`. File names link to `GET /api/files/{name}` with the token included, and **Delete** calls `DELETE /api/files/{name}`. The list refreshes after each operation, and when the endpoints return `403` the panel shows the error message.

The `/ws` query parameters are optional; omitted values fall back to the server-wide `--monitor`, `--fps` and `--quality` defaults.

### Input mapping

- Clicks, moves and both drag points use normalized coordinates. The server rounds each local coordinate, clamps it to `0..size-1`, then adds the monitor's signed desktop offset. On Windows it moves the pointer in physical desktop coordinates rather than scaling against the primary display.
- On Linux/X11 the server looks up the selected output's physical rectangle in XRandR, not the rounded coordinates reported by `xcap` at high `Xft.dpi`. It requires a single X root and an unambiguous rectangle within XTest's coordinate range. Detected Wayland sessions have no position mapping.
- The output, origin and size must be stable across capture, and the captured pixel dimensions must match. Unverified frames remain viewable but cannot drive positional input.
- A `key` event carries one non-control Unicode character or a supported named key. `Ctrl`, `Shift`, `Alt` and `Meta` are modifiers on a shortcut, not text. Unknown multi-character names are ignored.
- Positive `scroll` `dy` means down. The viewer converts 100 CSS pixels or one line into one step; a page uses the displayed image height (at least one step). Fractional deltas accumulate within the stream.

### WebSocket position events

Binary messages are still plain JPEGs. With control enabled, a text message `geometry:N` announces a positive, connection-local version before the first JPEG with that mapping. It stays valid across ordinary frames. An output, origin or size change gets a new version. `geometry:off` invalidates the mapping, including on capture failure; recovery gets a new version even when the original layout returns.

Wait for a JPEG under the new version to decode before starting a gesture. Include its numeric `geometry` in every `click`, `mouse_move` and `drag`, for example `{"type":"click","x":0.5,"y":0.5,"geometry":1}`. Discard pending clicks and drags on a change, outage or reconnect. The server rejects missing or stale versions and only accepts positions once the corresponding JPEG has been sent.

Older clients can keep viewing JPEGs but must update to send positions. The built-in viewer also displays older streams without enabling positions. Read-only streams, `key` and `scroll` need no protocol changes.

## Security

- **Startup bind safeguard:** without a token, the server only binds loopback addresses (`127.0.0.0/8`, `localhost`, `::1`). Binding a non-loopback address without a token is refused at startup; pass `--token`/`PEERSCREEN_TOKEN` or explicitly opt in with `--allow-insecure`.
- **Token authentication:** the shared token is compared in constant time and accepted via `?token=...`, `X-API-Token` or `Authorization: Bearer <token>`. It protects `/ws`, `/api/status`, `/api/monitors`, `/api/clipboard` and `/api/files`; `/health` remains public. Prefer headers for programmatic clients and avoid exposing token-bearing URLs in logs or browser history.
- **Security headers:** every response includes `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Cache-Control: no-store` and a restrictive `Content-Security-Policy` allowing only the built-in viewer assets (`default-src 'self'; img-src 'self' blob: data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; connect-src 'self' ws: wss:; frame-ancestors 'none'`).
- **Resource limits:** `--max-clients` caps concurrent WebSocket streams at 1–64 (default 8). Connections over the limit receive `503` JSON, and slots are released automatically when a stream ends.
- Read-only unless `--allow-control` is passed.
- Clipboard access is disabled unless `--allow-clipboard` is passed. Clipboard contents are sensitive and may include passwords, tokens or personal data; enable it only for trusted clients.
- File transfer is disabled unless `--allow-files` is passed. File names are validated, and resolved paths are canonicalized and must remain inside `--files-dir`, so path traversal and symlink escapes are rejected. Hidden files and non-regular files are excluded from listings, uploads are capped at 25 MiB, and uploaded content is never logged.
- There is no built-in TLS. Use a VPN, Tailscale or a TLS-terminating reverse proxy on untrusted networks, and do not expose the server publicly without protection; this is especially important with `--allow-insecure`.
- Input injection, clipboard writes and file uploads/deletes affect the host machine directly.

## Limitations

- No built-in TLS, WebRTC, H.264/HEVC, audio or virtual displays.
- Clipboard sync is text-only; images are not supported.
- File transfer stores files flat in a single directory, accepts only raw request bodies (no multipart form uploads) and has no resumable, chunked or background transfers; the whole upload is buffered in memory up to 25 MiB.
- Input injection supports click counts 1–3 and drags as a single press, move and release between two points; there is no path interpolation or multi-step drag.
- Single shared token only, with no per-user accounts, rate limiting or audit log; concurrent streams are capped at 64.
- No Tailscale integration or NAT traversal; use LAN/VPN/TLS for remote access.
- Desktop capture, input injection and system clipboard access are platform-dependent.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo test --locked --workspace --all-features
node --test tests/viewer.test.mjs
cargo build --release --locked
```

The Node.js 22+ test runs the embedded viewer script with synthetic events, controlled frame loads and timers, an in-memory WebSocket and deferred upload responses. It needs no packages, browser, network or desktop control.

## License

AGPL-3.0-only. See [`LICENSE`](LICENSE).
