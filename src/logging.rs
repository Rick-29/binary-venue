//! Structured logging with [`tracing`].
//!
//! Every log line goes to **stderr**, so stdout stays free for anything a
//! wrapper script wants to pipe. Two formats are offered:
//!
//! - `text` (default): one human-readable line per event, prefixed with
//!   its spans (`socket{sid=3 peer=..}:rpc{req=7 method=submit}:`), with
//!   ANSI colours when stderr is a terminal.
//! - `json`: one JSON object per line, for log shippers (Loki, Datadog,
//!   CloudWatch, `jq`).
//!
//! # Choosing what is logged
//!
//! `--log-level` sets this server's own level (`error`, `warn`, `info`,
//! `debug`, `trace`). The platform library is kept at `warn` so its
//! chatter does not drown the server's own events.
//!
//! For full control, set `RUST_LOG` with any
//! [`EnvFilter`](tracing_subscriber::EnvFilter) directive; it overrides
//! `--log-level` entirely:
//!
//! ```text
//! RUST_LOG=binary_venue=debug,binary_options_tools=info binary-venue --no-auth
//! ```
//!
//! # What is never logged
//!
//! Bearer tokens and platform credentials (the SSID). The types holding
//! them do not implement `Debug`, and no event in this crate records them.
//! Keep it that way when you add a platform: log ids, symbols and amounts,
//! never secrets.

use std::io::IsTerminal;

use clap::ValueEnum;
use tracing::Level;
use tracing_subscriber::EnvFilter;

/// How log lines are written (`--log-format`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum LogFormat {
    /// One human-readable line per event.
    #[default]
    Text,
    /// One JSON object per line, for log shippers.
    Json,
}

/// How much is logged (`--log-level`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

impl From<LogLevel> for Level {
    fn from(level: LogLevel) -> Level {
        match level {
            LogLevel::Error => Level::ERROR,
            LogLevel::Warn => Level::WARN,
            LogLevel::Info => Level::INFO,
            LogLevel::Debug => Level::DEBUG,
            LogLevel::Trace => Level::TRACE,
        }
    }
}

/// Installs the global subscriber. Call once, first thing in `main`.
pub fn init(level: LogLevel, format: LogFormat) {
    let level = Level::from(level);
    let filter = std::env::var("RUST_LOG")
        .ok()
        .and_then(|directives| EnvFilter::try_new(directives).ok())
        .unwrap_or_else(|| {
            let ours = level.as_str().to_ascii_lowercase();
            EnvFilter::new(format!("warn,{}={ours}", env!("CARGO_CRATE_NAME")))
        });

    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).with_target(true);

    match format {
        LogFormat::Text => builder.with_ansi(std::io::stderr().is_terminal()).init(),
        LogFormat::Json => builder.json().flatten_event(true).with_current_span(false).with_span_list(true).init(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_map_onto_tracing() {
        assert_eq!(Level::from(LogLevel::Debug), Level::DEBUG);
        assert_eq!(LogLevel::from_str("json", true).ok(), None);
        assert_eq!(LogFormat::from_str("json", true), Ok(LogFormat::Json));
        assert_eq!(LogLevel::default(), LogLevel::Info);
    }
}
