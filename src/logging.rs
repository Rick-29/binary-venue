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
use std::str::FromStr;

use tracing::Level;
use tracing_subscriber::EnvFilter;

/// How log lines are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    Text,
    Json,
}

impl FromStr for LogFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "text" => Ok(LogFormat::Text),
            "json" => Ok(LogFormat::Json),
            other => Err(format!("--log-format: unknown format `{other}` (known: text, json)")),
        }
    }
}

/// Parses a `--log-level` value.
pub fn parse_level(s: &str) -> Result<Level, String> {
    Level::from_str(s).map_err(|_| format!("--log-level: unknown level `{s}` (known: error, warn, info, debug, trace)"))
}

/// Installs the global subscriber. Call once, first thing in `main`.
pub fn init(level: Level, format: LogFormat) {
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
    fn flags_parse() {
        assert_eq!("json".parse::<LogFormat>(), Ok(LogFormat::Json));
        assert!("xml".parse::<LogFormat>().is_err());
        assert_eq!(parse_level("debug"), Ok(Level::DEBUG));
        assert!(parse_level("loud").is_err());
    }
}
