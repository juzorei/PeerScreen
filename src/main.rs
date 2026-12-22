mod capture;
mod clipboard;
mod input;
mod web;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use std::sync::Arc;
use tracing::info;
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
    /// Optional shared token. Clients append ?token=... to the viewer URL.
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
            let state = web::AppState {
                token: args.token.filter(|token| !token.is_empty()),
                allow_control: args.allow_control,
                allow_clipboard: args.allow_clipboard,
                clipboard: Arc::new(clipboard::SystemClipboard::new()),
                fps: args.fps.clamp(1, 30),
                quality: args.quality.clamp(1, 100),
                monitor: args.monitor,
            };
            let listener = tokio::net::TcpListener::bind(&args.listen)
                .await
                .with_context(|| format!("failed to bind {}", args.listen))?;
            info!(
                "PeerScreen listening on http://{} (control={}, clipboard={})",
                listener.local_addr()?,
                state.allow_control,
                state.allow_clipboard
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
