mod capture;
mod clipboard;
mod input;
mod web;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Instant;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "peerscreen",
    version,
    about = "Browser-based remote screen viewer over WebSocket"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the HTTP/WebSocket server.
    Serve(ServeArgs),
}

#[derive(Debug, Args)]
struct ServeArgs {
    #[arg(long, default_value = "127.0.0.1:8090")]
    listen: String,
    /// Optional shared token (query `?token=`, `X-API-Token` or `Authorization: Bearer`).
    #[arg(long, env = "PEERSCREEN_TOKEN")]
    token: Option<String>,
    /// Frames per second (1..=30).
    #[arg(long, default_value_t = 5)]
    fps: u32,
    /// JPEG quality (1..=100).
    #[arg(long, default_value_t = 70)]
    quality: u8,
    /// Monitor index to capture.
    #[arg(long, default_value_t = 0)]
    monitor: usize,
    /// Allow mouse/keyboard input injection from the browser (read-only by default).
    #[arg(long)]
    allow_control: bool,
    /// Allow reading and writing the host clipboard from the browser (disabled by default).
    #[arg(long)]
    allow_clipboard: bool,
    /// Allow listing, uploading, downloading and deleting files via /api/files (disabled by default).
    #[arg(long)]
    allow_files: bool,
    /// Directory used to store files when --allow-files is enabled.
    #[arg(long, default_value = "peerscreen-files")]
    files_dir: PathBuf,
    /// Allow binding to a non-loopback address without a token (insecure).
    #[arg(long)]
    allow_insecure: bool,
    /// Maximum number of concurrent WebSocket streams (1..=64).
    #[arg(
        long,
        default_value_t = 8,
        value_parser = clap::value_parser!(u16).range(1..=64)
    )]
    max_clients: u16,
}

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
    let cli = Cli::parse();
    match cli.command {
        Command::Serve(args) => {
            let token = args
                .token
                .map(|token| token.trim().to_string())
                .filter(|token| !token.is_empty());
            validate_bind_security(&args.listen, token.as_deref(), args.allow_insecure)?;
            if token.is_none() {
                if args.allow_insecure && !listen_is_loopback(&args.listen) {
                    warn!(
                        "authentication is disabled and --allow-insecure is set for non-loopback address {}",
                        args.listen
                    );
                } else if listen_is_loopback(&args.listen) {
                    warn!("authentication is disabled because no token is configured on a loopback address");
                }
            }
            if args.allow_files {
                std::fs::create_dir_all(&args.files_dir).with_context(|| {
                    format!(
                        "failed to create files directory {}",
                        args.files_dir.display()
                    )
                })?;
            }
            let state = web::AppState {
                token,
                allow_control: args.allow_control,
                allow_clipboard: args.allow_clipboard,
                clipboard: Arc::new(clipboard::SystemClipboard::new()),
                allow_files: args.allow_files,
                files_dir: args.files_dir,
                fps: args.fps.clamp(1, 30),
                quality: args.quality.clamp(1, 100),
                monitor: args.monitor,
                list_monitors: capture::list_monitors,
                max_clients: usize::from(args.max_clients),
                active_clients: Arc::new(AtomicUsize::new(0)),
                started: Instant::now(),
            };
            let listener = tokio::net::TcpListener::bind(&args.listen)
                .await
                .with_context(|| format!("failed to bind {}", args.listen))?;
            info!(
                "PeerScreen listening on http://{} (control={}, clipboard={}, files={})",
                listener.local_addr()?,
                state.allow_control,
                state.allow_clipboard,
                state.allow_files
            );
            axum::serve(listener, web::router(state))
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await
                .context("HTTP server failed")?;
        }
    }
    Ok(())
}

/// Extracts the host part from a `--listen` value such as `127.0.0.1:8090`,
/// `[::1]:8090`, `:8090` or `localhost:8090`.
fn listen_host(listen: &str) -> &str {
    let trimmed = listen.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("");
    }
    // A bare IPv6 literal such as `::1` has no port delimiter.
    if trimmed.parse::<std::net::Ipv6Addr>().is_ok() {
        return trimmed;
    }
    match trimmed.rsplit_once(':') {
        Some((host, _port)) => host,
        None => trimmed,
    }
}

fn listen_is_loopback(listen: &str) -> bool {
    let host = listen_host(listen).trim().trim_end_matches('.');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(address)) => address.is_loopback(),
        Ok(std::net::IpAddr::V6(address)) => address.is_loopback(),
        Err(_) => false,
    }
}

fn validate_bind_security(listen: &str, token: Option<&str>, allow_insecure: bool) -> Result<()> {
    if allow_insecure
        || token.is_some_and(|token| !token.trim().is_empty())
        || listen_is_loopback(listen)
    {
        return Ok(());
    }
    bail!(
        "refusing to bind to non-loopback address '{listen}' without a token; pass --token/PEERSCREEN_TOKEN or --allow-insecure"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_loopback_listen_addresses() {
        for address in [
            "127.0.0.1:8090",
            "127.1.2.3:9000",
            "localhost:8090",
            "localhost.:8090",
            "[::1]:8090",
            "[::1]",
            "::1",
            "0:0:0:0:0:0:0:1",
            "LOCALHOST:8090",
        ] {
            assert!(listen_is_loopback(address), "expected loopback: {address}");
        }
        for address in [
            "0.0.0.0:8090",
            "[::]:8090",
            "::",
            ":8090",
            "example.com:8090",
            "192.168.1.10:8090",
            "127.example.com:8090",
            "127.0.0.1.example.com:8090",
            "127.1:8090",
            "0.0.0.0",
            "",
        ] {
            assert!(
                !listen_is_loopback(address),
                "expected non-loopback: {address}"
            );
        }
    }

    #[test]
    fn refuses_non_loopback_without_token_unless_allow_insecure() {
        assert!(validate_bind_security("127.0.0.1:8090", None, false).is_ok());
        assert!(validate_bind_security("localhost:8090", None, false).is_ok());
        assert!(validate_bind_security("[::1]:8090", None, false).is_ok());
        assert!(validate_bind_security("0.0.0.0:8090", Some("secret"), false).is_ok());
        assert!(validate_bind_security("0.0.0.0:8090", None, true).is_ok());
        assert!(validate_bind_security("0.0.0.0:8090", Some("  "), false).is_err());

        for listen in ["0.0.0.0:8090", "[::]:8090", "192.168.1.10:8090"] {
            let err = validate_bind_security(listen, None, false)
                .unwrap_err()
                .to_string();
            assert!(err.contains("--token"), "missing --token hint: {err}");
            assert!(
                err.contains("--allow-insecure"),
                "missing --allow-insecure hint: {err}"
            );
        }
    }

    #[test]
    fn parses_serve_options_and_ranges() {
        let defaults = Cli::try_parse_from(["peerscreen", "serve"]).unwrap();
        match defaults.command {
            Command::Serve(args) => {
                assert_eq!(args.max_clients, 8);
                assert!(!args.allow_insecure);
                assert_eq!(args.listen, "127.0.0.1:8090");
            }
        }

        let cli = Cli::try_parse_from([
            "peerscreen",
            "serve",
            "--listen",
            "127.0.0.1:9000",
            "--max-clients",
            "4",
            "--allow-insecure",
        ])
        .unwrap();
        match cli.command {
            Command::Serve(args) => {
                assert_eq!(args.max_clients, 4);
                assert!(args.allow_insecure);
            }
        }
        for max_clients in ["1", "64"] {
            assert!(
                Cli::try_parse_from(["peerscreen", "serve", "--max-clients", max_clients]).is_ok()
            );
        }
        assert!(Cli::try_parse_from(["peerscreen", "serve", "--max-clients", "0"]).is_err());
        assert!(Cli::try_parse_from(["peerscreen", "serve", "--max-clients", "65"]).is_err());
    }
}
