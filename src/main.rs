//! `binary-venue`: a Chipa Venue Protocol server for binary-options platforms.
//!
//! This crate is also a template for building a venue of your own. The
//! code is split so that each file has one job:
//!
//! | File | Job | Change it when |
//! |---|---|---|
//! | `main.rs` | settle the options, start logging and the listener | rarely |
//! | `cli.rs` | flags (clap), environment variables, the guided setup | you add a flag |
//! | `logging.rs` | the `tracing` subscriber | you want another log format |
//! | `server.rs` | HTTP routes, the WebSocket loop, the OpenAPI docs | rarely |
//! | `session.rs` | the protocol: one socket, method dispatch | rarely; it is platform-neutral |
//! | `protocol.rs` | the wire types, written from the spec | the protocol version changes |
//! | `auth.rs` | bearer tokens and scopes | rarely |
//! | `platform/mod.rs` | the [`Platform`](platform::Platform) enum | you add a platform |
//! | `platform/pocket.rs` | Pocket Option | the platform changes |
//!
//! See `docs/building-a-venue.md` for the walkthrough.
//!
//! ```text
//! binary-venue                                             # guided setup, in a terminal
//! binary-venue --no-auth                                   # ws://127.0.0.1:7474/v1, docs at /docs
//! binary-venue --bind 127.0.0.1:7474 --token secret        # every client must present `secret`
//! binary-venue --token ro:market:read --token me:market:read,account:read,trade
//! binary-venue --no-auth --log-level debug --log-format json
//! ```

mod auth;
mod cli;
mod logging;
mod platform;
mod protocol;
mod server;
mod session;

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use tracing::{error, info, warn};

use cli::{Cli, Settings};

/// Parsing and the guided setup are synchronous (they may wait on a person
/// at a keyboard), so they run before the async runtime starts.
fn main() -> ExitCode {
    let settings = match Cli::parse_args().settle() {
        Ok(settings) => settings,
        Err(e) => {
            // Logging is not set up yet: a usage error goes straight to stderr.
            eprintln!("binary-venue: {e}\n\nRun `binary-venue --help` for every option.");
            return ExitCode::from(2);
        }
    };
    logging::init(settings.log_level, settings.log_format);

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(e) => {
            error!("cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(settings)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(settings: Settings) -> Result<(), String> {
    let Settings { bind, tokens, .. } = settings;
    let listener = tokio::net::TcpListener::bind(&bind).await.map_err(|e| format!("cannot bind {bind}: {e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;

    if !addr.ip().is_loopback() {
        // The spec: ws:// is for loopback; anything off-host must be wss://.
        if tokens.open {
            return Err(format!("--no-auth on {addr} would let anyone trade: bind 127.0.0.1"));
        }
        warn!(%addr, "not a loopback address: put a TLS proxy in front, clients must use wss://");
    }

    let brokers: Vec<_> = platform::brokers().iter().map(|b| b.id).collect();
    info!(
        version = env!("CARGO_PKG_VERSION"),
        protocol = protocol::PROTO,
        ?brokers,
        auth = if tokens.open { "none (--no-auth)" } else { "bearer token" },
        tokens = tokens.count(),
        "venue server starting"
    );
    info!("protocol  ws://{addr}/v1");
    info!("api docs  http://{addr}/docs");
    info!("health    http://{addr}/health");

    // Upgraded WebSockets outlive axum's own graceful shutdown, so the
    // sockets get their own signal: on Ctrl-C each one closes its session
    // and releases its platform sessions before the process exits.
    let (trigger, shutdown) = server::shutdown_channel();
    let app = server::router(server::AppState::new(Arc::new(tokens), shutdown))
        .into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(trigger.on(shutdown_signal()))
        .await
        .map_err(|e| e.to_string())?;
    trigger.drain(SHUTDOWN_GRACE).await;
    info!("server stopped");
    Ok(())
}

/// How long open sockets get to release their platform sessions on exit.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// Resolves on Ctrl-C (and SIGTERM on Unix), so the server stops accepting
/// sockets and the ones open close cleanly, releasing their platform
/// sessions.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("shutdown requested; closing open sockets");
}
