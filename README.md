# PeerScreen

[![CI](https://github.com/juzorei/PeerScreen/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/juzorei/PeerScreen/actions/workflows/ci.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)

Browser-based remote screen viewer over WebSocket. A Rust server captures a monitor, encodes JPEG frames and streams them to a browser; optional `--allow-control` input is injected via `enigo`, and optional `--allow-clipboard` text clipboard sync is available between the host and the browser.

## Why PeerScreen

- View a remote screen from any modern browser without installing a client.
- One Rust binary and a built-in HTML viewer.
- Read-only by default; input control and clipboard sync are opt-in.
- Works over LAN, VPN or Tailscale without a cloud relay.

## Features

- Monitor capture via `xcap`.
- JPEG frames over WebSocket (`/ws`).
- Built-in viewer at `/`, no external CDN.
- Optional mouse click/move, scroll, Unicode characters, special keys (Enter, Backspace, arrows, F1–F12) and modifier shortcuts (Ctrl/Shift/Alt/Meta) via `enigo`.
- Optional text clipboard sync between the host and the browser via `/api/clipboard` and viewer buttons (`--allow-clipboard`).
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

## How it works

1. The browser opens `/` and connects to `/ws?token=...`.
2. The server captures the selected monitor and sends binary JPEG frames.
3. The browser updates an `<img>` element using blob URLs.
4. With control enabled, click, scroll and key events (including modifiers and special keys) are sent as JSON and injected using normalized coordinates.
5. With clipboard enabled, the viewer's **Get clipboard** button calls `GET /api/clipboard`, shows the text in the viewer textarea and tries to copy it to the browser clipboard. **Send clipboard** calls `POST /api/clipboard` with `{"text": "..."}` to update the host clipboard. Both endpoints accept the shared token as `?token=...` or `X-API-Token`, return `403` when `--allow-clipboard` is off, and reject clipboard text larger than 1 MiB with `413`.

## Security

- Read-only unless `--allow-control` is passed.
- Clipboard access is disabled unless `--allow-clipboard` is passed. Clipboard contents are sensitive and may include passwords, tokens or personal data; enable it only for trusted clients.
- The shared token is the only authentication and also protects `/api/clipboard`; use TLS/VPN and do not expose publicly without protection.
- Input injection and clipboard writes affect the host machine directly.

## Limitations

- No WebRTC, H.264/HEVC, audio, file transfer or virtual displays.
- Clipboard sync is text-only; images and files are not supported.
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
