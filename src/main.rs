//! `binary-venue`: a Chipa Venue Protocol server for binary-options platforms.
//!
//! This crate is also a template for building a venue of your own. The
//! code is split so that each file has one job:
//!
//! | File | Job | Change it when |
//! |---|---|---|
//! | `main.rs` | command line, logging, start the listener | you add a flag |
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
//! binary-venue --no-auth                                   # ws://127.0.0.1:7474/v1, docs at /docs
//! binary-venue --bind 127.0.0.1:7474 --token secret        # every client must present `secret`
//! binary-venue --token ro:market:read --token me:market:read,account:read,trade
//! binary-venue --no-auth --log-level debug --log-format json
//! ```

mod auth;
mod logging;
mod platform;
mod protocol;
mod server;
mod session;

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use tracing::{Level, error, info, warn};

use auth::Tokens;
use logging::LogFormat;

const USAGE: &str = "\
usage: binary-venue [--bind HOST:PORT] (--token TOKEN[:SCOPE,SCOPE]... | --token-file PATH | --no-auth)
              [--log-level LEVEL] [--log-format text|json]

  --bind        where to listen (default 127.0.0.1:7474); the protocol is at ws://HOST:PORT/v1
  --token       a bearer token clients must present; repeatable. Scopes: market:read,
                account:read, trade (default: all three)
  --token-file  read tokens from a file, one TOKEN[:SCOPES] per line (`#` starts a comment);
                keeps them out of the process list. Repeatable, combines with --token
  --no-auth     grant every scope to every client; refused unless --bind is a loopback address
  --log-level   error, warn, info (default), debug or trace; RUST_LOG overrides it
  --log-format  text (default) or json, one object per line
  --help        print this help
  --version     print the version";

/// The command line, parsed.
struct Args {
    bind: String,
    tokens: Vec<String>,
    token_files: Vec<String>,
    no_auth: bool,
    log_level: Level,
    log_format: LogFormat,
}

/// What the command line asks for.
enum Command {
    Serve(Args),
    Help,
    Version,
}

fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Command, String> {
    let mut args = Args {
        bind: "127.0.0.1:7474".into(),
        tokens: Vec::new(),
        token_files: Vec::new(),
        no_auth: false,
        log_level: Level::INFO,
        log_format: LogFormat::Text,
    };
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| it.next().ok_or_else(|| format!("{flag} needs a value"));
        match arg.as_str() {
            "--bind" => args.bind = value("--bind")?,
            "--token" => args.tokens.push(value("--token")?),
            "--token-file" => args.token_files.push(value("--token-file")?),
            "--no-auth" => args.no_auth = true,
            "--log-level" => args.log_level = logging::parse_level(&value("--log-level")?)?,
            "--log-format" => args.log_format = value("--log-format")?.parse()?,
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    Ok(Command::Serve(args))
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(Command::Serve(args)) => args,
        Ok(Command::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(Command::Version) => {
            println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            // Logging is not set up yet: a usage error goes straight to stderr.
            eprintln!("binary-venue: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    logging::init(args.log_level, args.log_format);

    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(mut args: Args) -> Result<(), String> {
    for path in &args.token_files {
        let text = std::fs::read_to_string(path).map_err(|e| format!("--token-file {path}: {e}"))?;
        let specs = auth::specs_from_file(&text);
        if specs.is_empty() {
            return Err(format!("--token-file {path}: no tokens in it"));
        }
        args.tokens.extend(specs);
    }
    let tokens = match (args.no_auth, args.tokens.is_empty()) {
        (true, true) => Tokens::open(),
        (false, false) => Tokens::from_specs(&args.tokens)?,
        (true, false) => return Err("--no-auth and --token / --token-file exclude each other".into()),
        (false, true) => return Err("refusing to start without --token (or --no-auth on loopback)".into()),
    };

    let listener =
        tokio::net::TcpListener::bind(&args.bind).await.map_err(|e| format!("cannot bind {}: {e}", args.bind))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command, String> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn the_command_line_parses() {
        let Ok(Command::Serve(a)) = parse(&["--no-auth", "--log-level", "debug", "--log-format", "json"]) else {
            panic!("expected serve");
        };
        assert!(a.no_auth && a.log_level == Level::DEBUG && a.log_format == LogFormat::Json);
        assert_eq!(a.bind, "127.0.0.1:7474");
        assert!(matches!(parse(&["--help"]), Ok(Command::Help)));
        assert!(parse(&["--bind"]).is_err());
        assert!(parse(&["--frobnicate"]).is_err());
    }
}
