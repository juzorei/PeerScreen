# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed

- Map clicks, moves and both ends of drags to the selected monitor's signed desktop origin and last valid pixel. Discard positions before a frame is sent or when capture or geometry is unavailable. `/api/monitors` now includes `x` and `y`.
- Use the physical XRandR output rectangle for X11 input at non-default DPI. Keep streaming JPEGs without positional control if the mapping is ambiguous, changes during capture or does not match the frame.
- Cancel pending clicks and drags on mapping changes or loss. WebSocket `click`, `mouse_move` and `drag` now require the current `geometry` version. Binary JPEGs, read-only viewing, keys and scrolling remain compatible.
- Ignore standalone modifiers and unsupported key names instead of typing their letters. Preserve shortcuts and single Unicode characters.
- Scroll down for positive wheel deltas, convert pixel, line and page units, and carry fractional steps between events.
- Keep the original file and name through a single confirmed `409` retry. Prevent overlapping uploads and preserve a newer selection.

## [1.0.0] - 2026-12-23

### Added

- Built-in browser viewer at `/` with monitor, FPS and JPEG quality controls, served without external CDN assets.
- JPEG screen streaming over WebSocket (`/ws`) with per-connection `monitor`, `fps` and `quality` overrides.
- Monitor discovery endpoint `GET /api/monitors` with server defaults.
- Authenticated server status endpoint `GET /api/status` returning `version`, `uptime_seconds`, `active_clients` and `max_clients`.
- Optional input injection behind `--allow-control`: mouse clicks (left, right, middle), click counts 1–3 for double-click support, drag events (`x1`,`y1`,`x2`,`y2`) injected as left press/move/release, mouse move, scroll, Unicode characters, special keys (Enter, Backspace, arrows, F1–F12) and modifier shortcuts (Ctrl/Shift/Alt/Meta).
- Optional text clipboard sync behind `--allow-clipboard` via `GET`/`POST /api/clipboard` and viewer controls.
- Optional file transfer behind `--allow-files` via `/api/files` and the viewer **Files** panel: list, raw-body upload up to 25 MiB, download, delete, overwrite confirmation and path validation inside `--files-dir`.
- Viewer **Fullscreen** button, pointer drag support with a 6 px threshold and click suppression, double-click handling with click debounce, and `draggable="false"` on the screen image.
- `--allow-insecure` flag to explicitly permit a non-loopback bind without a token.
- `--max-clients` option (default `8`, range 1–64) with an atomic active-client counter, `503` JSON rejection over the limit, RAII slot release and task cancellation when a stream ends.
- `Authorization: Bearer <token>` support in addition to `X-API-Token` and `?token=...`.
- Security headers on all responses: `X-Content-Type-Options`, `X-Frame-Options`, `Referrer-Policy`, `Cache-Control` and `Content-Security-Policy`.
- Release workflow for `v*` tags building Linux `x86_64` and Windows `x86_64` release archives and attaching them to a GitHub Release.

### Changed

- Bumped the package version to `1.0.0`.
- `/api/monitors` now requires the shared token when one is configured; the viewer sends it with header and query token.
- Binding to a non-loopback address without a token is refused at startup unless `--allow-insecure` is passed; loopback addresses (`127.x`, `localhost`, `::1`) remain allowed.
- Shared tokens are compared in constant time, and any valid token source authorizes a request.
- Single clicks in the viewer are debounced to distinguish them from double-clicks.
- `/health` remains public and unauthenticated.

### Security

- Startup bind safeguard prevents accidentally exposing an unauthenticated server on a non-loopback interface.
- Constant-time token comparison reduces timing side channels.
- Security headers middleware adds clickjacking, MIME-sniffing, referrer and caching protections plus a restrictive CSP for the inline viewer.
- Concurrent WebSocket streams are bounded by `--max-clients`.
