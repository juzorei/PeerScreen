# PeerScreen

[![CI](https://github.com/juzorei/PeerScreen/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/juzorei/PeerScreen/actions/workflows/ci.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)

Browser-based remote screen viewer over WebSocket. A Rust server captures a monitor, encodes JPEG frames and streams them to a browser; optional `--allow-control` input is injected via `enigo`.

## Why PeerScreen

- View a remote screen from any modern browser without installing a client.
- One Rust binary and a built-in HTML viewer.
- Read-only by default; input control is opt-in.
- Works over LAN, VPN or Tailscale without a cloud relay.

## Features

- Monitor capture via `xcap`.
- JPEG frames over WebSocket (`/ws`).
- Built-in viewer at `/`, no external CDN.
- Optional mouse click/move, scroll, Unicode characters, special keys (Enter, Backspace, arrows, F1–F12) and modifier shortcuts (Ctrl/Shift/Alt/Meta) via `enigo`.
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

## Options

| Option | Default | Description |
| --- | --- | --- |
| `--listen` | `127.0.0.1:8090` | Bind address |
| `--token` | env `PEERSCREEN_TOKEN` | Shared viewer token |
| `--fps` | `5` | Frames per second (1–30) |
| `--quality` | `70` | JPEG quality (1–100) |
| `--monitor` | `0` | Monitor index |
| `--allow-control` | off | Enable input injection |

## How it works

1. The browser opens `/` and connects to `/ws?token=...`.
2. The server captures the selected monitor and sends binary JPEG frames.
3. The browser updates an `<img>` element using blob URLs.
4. With control enabled, click, scroll and key events (including modifiers and special keys) are sent as JSON and injected using normalized coordinates.

## Security

- Read-only unless `--allow-control` is passed.
- The shared token is the only authentication; use TLS/VPN and do not expose publicly without protection.
- Input injection affects the host machine directly.

## Limitations

- No WebRTC, H.264/HEVC, audio, clipboard, file transfer or virtual displays.
- No Tailscale integration or NAT traversal; use LAN/VPN/TLS for remote access.
- Desktop capture and input injection are platform-dependent.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

AGPL-3.0-only. See [`LICENSE`](LICENSE).
