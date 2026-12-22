# PeerScreen

Browser-based remote screen viewer over WebSocket. A Rust server captures a monitor, encodes JPEG frames and streams them to a browser; optional `--allow-control` input is injected via `enigo`.

## Build

```bash
cargo build --release
```

## Run

```bash
peerscreen serve --listen 127.0.0.1:8090 --token change-me --fps 5 --quality 70 --monitor 0
```

Open http://127.0.0.1:8090/?token=change-me.

With input control:

```bash
peerscreen serve --listen 0.0.0.0:8090 --token change-me --allow-control
```

## How it works

1. The browser opens `/` and connects to `/ws?token=...`.
2. The server captures the selected monitor and sends binary JPEG frames.
3. The browser updates an `<img>` element using blob URLs.
4. When control is enabled, click, wheel and Unicode key events are sent as JSON and injected on the host using normalized coordinates.

## Limitations

- No WebRTC, H.264/HEVC, audio, clipboard, file transfer or virtual displays.
- No Tailscale integration or NAT traversal; use LAN/VPN/TLS for remote access.
- Desktop capture and input injection are platform-dependent.
- The shared token is the only authentication.

## License

AGPL-3.0-only. See `LICENSE`.
