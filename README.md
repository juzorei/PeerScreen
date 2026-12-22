# PeerScreen

[![CI](https://github.com/juzorei/PeerScreen/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/juzorei/PeerScreen/actions/workflows/ci.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)

Browser-based remote screen viewer over WebSocket. A Rust server captures a monitor, encodes JPEG frames and streams them to a browser; optional `--allow-control` input is injected via `enigo`, optional `--allow-clipboard` text clipboard sync is available between the host and the browser, and optional `--allow-files` file transfer exposes a file list, upload, download and delete API with a matching viewer panel.

## Why PeerScreen

- View a remote screen from any modern browser without installing a client.
- One Rust binary and a built-in HTML viewer.
- Read-only by default; input control, clipboard sync and file transfer are opt-in.
- Works over LAN, VPN or Tailscale without a cloud relay.

## Features

- Monitor capture via `xcap`.
- JPEG frames over WebSocket (`/ws`).
- Built-in viewer at `/`, no external CDN.
- Optional mouse click/move, scroll, Unicode characters, special keys (Enter, Backspace, arrows, F1–F12) and modifier shortcuts (Ctrl/Shift/Alt/Meta) via `enigo`.
- Optional text clipboard sync between the host and the browser via `/api/clipboard` and viewer buttons (`--allow-clipboard`).
- Optional file transfer via `/api/files` and the viewer **Files** panel: list, upload raw bytes up to 25 MiB, download and delete files inside a configurable directory (`--allow-files`, `--files-dir`).
- Monitor list via `/api/monitors`; per-connection `monitor`, `fps` and `quality` overrides with viewer controls.
- Shared token authentication and `/health` endpoint.

## Quick start

```bash
git clone https://github.com/juzorei/PeerScreen.git
cd PeerScreen
cargo build --release

./target/release/peerscreen serve --listen 127.0.0.1:8090 --token change-me --fps 5 --quality 70 --monitor 0
```

Open <http://127.0.0.1:8090/?token=change-me>.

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

## Options

| Option | Default | Description |
| --- | --- | --- |
| `--listen` | `127.0.0.1:8090` | Bind address |
| `--token` | env `PEERSCREEN_TOKEN` | Shared viewer token |
| `--fps` | `5` | Frames per second (1–30) |
| `--quality` | `70` | JPEG quality (1–100) |
| `--monitor` | `0` | Monitor index |
| `--allow-control` | off | Enable input injection |
| `--allow-clipboard` | off | Enable host clipboard read/write via `/api/clipboard` |
| `--allow-files` | off | Enable file list/upload/download/delete via `/api/files` and the viewer Files panel |
| `--files-dir` | `peerscreen-files` | Directory used for file transfer; created on startup when `--allow-files` is set |

## HTTP API

All `/api/*` endpoints accept the shared token as `?token=...` or the `X-API-Token` header. When a token is configured, requests without a valid token receive `401` JSON. Clipboard endpoints return `403` JSON unless `--allow-clipboard` is set; file endpoints return `403` JSON unless `--allow-files` is set. Errors use `{"error": "..."}`.

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/health` | Health check: `{"status":"ok"}` |
| `GET` | `/api/monitors` | Monitor list and server defaults: `{"monitors":[{"index","name","width","height","primary"}],"defaults":{"monitor","fps","quality"}}` (no token required) |
| `GET` | `/api/clipboard` | Read the host clipboard: `{"text":"..."}` |
| `POST` | `/api/clipboard` | Set the host clipboard from `{"text":"..."}` (max 1 MiB) |
| `GET` | `/api/files` | List visible files sorted by name: `{"files":[{"name","size","modified"}]}`; `modified` is Unix time in seconds |
| `GET` | `/api/files/{name}` | Download a file as `application/octet-stream` with `Content-Disposition: attachment; filename="..."` |
| `POST` | `/api/files?name=FILE` | Upload the raw request body as `FILE` (max 25 MiB); returns `{"status":"ok","name":"FILE","size":N}` |
| `DELETE` | `/api/files/{name}` | Delete a file; returns `{"status":"deleted"}` |

File API details:

- Names are 1–128 characters and may contain only ASCII letters, digits, `.`, `_`, `-` and spaces. Leading dots, `..`, path separators, control characters and reserved Windows device names are rejected with `400`.
- Hidden files (names starting with `.`) are omitted from `GET /api/files` and cannot be accessed through the API.
- Uploading over an existing name returns `409` JSON unless `?overwrite=true` is passed.
- Missing files return `404` JSON; uploads larger than 25 MiB return `413` JSON.

## How it works

1. The browser opens `/` and loads `/api/monitors`; the **Monitor / FPS / Quality** controls connect to `/ws?token=...&monitor=...&fps=...&quality=...` and reconnect on **Apply**.
2. The server validates the query (monitor >= 0, fps 1–30, quality 1–100; invalid values return `400`) and sends binary JPEG frames from the selected monitor.
3. The browser updates an `<img>` element using blob URLs.
4. With control enabled, click, scroll and key events (including modifiers and special keys) are sent as JSON and injected using normalized coordinates.
5. With clipboard enabled, the viewer's **Get clipboard** button calls `GET /api/clipboard`, shows the text in the viewer textarea and tries to copy it to the browser clipboard. **Send clipboard** calls `POST /api/clipboard` with `{"text": "..."}` to update the host clipboard. Both endpoints accept the shared token as `?token=...` or `X-API-Token`, return `403` when `--allow-clipboard` is off, and reject clipboard text larger than 1 MiB with `413`.
6. With file transfer enabled, the viewer's **Files** panel loads `GET /api/files`. **Upload** sends the selected file as raw bytes to `POST /api/files?name=...` and asks for confirmation before retrying with `overwrite=true` on `409`. File names link to `GET /api/files/{name}` with the token included, and **Delete** calls `DELETE /api/files/{name}`. The list refreshes after each operation, and when the endpoints return `403` the panel shows the error message.

The `/ws` query parameters are optional; omitted values fall back to the server-wide `--monitor`, `--fps` and `--quality` defaults.

## Security

- Read-only unless `--allow-control` is passed.
- Clipboard access is disabled unless `--allow-clipboard` is passed. Clipboard contents are sensitive and may include passwords, tokens or personal data; enable it only for trusted clients.
- File transfer is disabled unless `--allow-files` is passed. File names are validated, and resolved paths are canonicalized and must remain inside `--files-dir`, so path traversal and symlink escapes are rejected. Hidden files and non-regular files are excluded from listings, uploads are capped at 25 MiB, and uploaded content is never logged.
- The shared token is the only authentication and protects `/ws`, `/api/clipboard` and `/api/files`; use TLS/VPN and do not expose publicly without protection.
- Input injection, clipboard writes and file uploads/deletes affect the host machine directly.

## Limitations

- No WebRTC, H.264/HEVC, audio or virtual displays.
- Clipboard sync is text-only; images are not supported.
- File transfer stores files flat in a single directory, accepts only raw request bodies (no multipart form uploads) and has no resumable, chunked or background transfers; the whole upload is buffered in memory up to 25 MiB.
- No Tailscale integration or NAT traversal; use LAN/VPN/TLS for remote access.
- Desktop capture, input injection and system clipboard access are platform-dependent.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

AGPL-3.0-only. See [`LICENSE`](LICENSE).
