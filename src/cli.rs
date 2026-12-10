//! The command line: [`clap`] for parsing, [`clap_couture`] for a guided setup.
//!
//! Every option can be given three ways, in this order of precedence:
//!
//! 1. a flag: `--bind 127.0.0.1:9000`;
//! 2. an environment variable: `BINARY_VENUE_BIND=127.0.0.1:9000`;
//! 3. the guided setup: started in a terminal with no way to authenticate
//!    clients chosen (`--no-auth`, `--token` or `--token-file`), the server
//!    **asks** instead of failing. It picks the auth mode, the token and its
//!    scopes, and the address with the user, then prints the command that
//!    skips the questions next time.
//!
//! The setup never runs without a terminal, nor with `NO_PROMPT` or `CI` set,
//! so scripts, services and CI keep failing fast with a clear error.

use std::path::PathBuf;

use clap::{Parser, ValueEnum};
use clap_couture::interactive::secrecy::ExposeSecret as _;
use clap_couture::interactive::{Backend, PromptError, Prompter};
use clap_couture::{Couture, CoutureParser as _};

use crate::auth::{self, Tokens};
use crate::logging::{LogFormat, LogLevel};
use crate::protocol::scope;

/// Where the server listens when nothing says otherwise.
pub const DEFAULT_BIND: &str = "127.0.0.1:7474";

const EXAMPLES: &str = "\
Examples:
  binary-venue                                  guided setup: asks what it needs
  binary-venue --no-auth                        this computer only, no token
  binary-venue --token s3cret                   clients must send `s3cret`
  binary-venue --token-file tokens.txt          tokens kept out of the process list
  binary-venue --no-auth --log-level debug --log-format json

Docs: http://127.0.0.1:7474/docs once running, and the docs/ folder.";

/// A Chipa Venue Protocol server for binary-options platforms.
///
/// Serves the protocol at ws://HOST:PORT/v1 and its API docs at http://HOST:PORT/docs.
/// Unofficial research software: read DISCLAIMER.md before connecting an account.
#[derive(Debug, Parser, Couture)]
#[command(name = "binary-venue", bin_name = "binary-venue", version, about, long_about, after_help = EXAMPLES)]
pub struct Cli {
    /// Where to listen; the protocol is served at ws://HOST:PORT/v1 [default: 127.0.0.1:7474]
    #[arg(long, value_name = "HOST:PORT", env = "BINARY_VENUE_BIND", help_heading = "Network")]
    pub bind: Option<String>,

    /// A bearer token clients must present, optionally with scopes (market:read, account:read,
    /// trade; default all three). Repeatable. Visible in the process list: prefer --token-file
    #[arg(long = "token", value_name = "TOKEN[:SCOPES]", help_heading = "Authentication")]
    pub tokens: Vec<String>,

    /// Read tokens from a file, one TOKEN[:SCOPES] per line (`#` starts a comment). Repeatable
    #[arg(long = "token-file", value_name = "PATH", env = "BINARY_VENUE_TOKEN_FILE", help_heading = "Authentication")]
    pub token_files: Vec<PathBuf>,

    /// Grant every scope to every client, with no token. Refused unless --bind is loopback
    #[arg(long, conflicts_with_all = ["tokens", "token_files"], help_heading = "Authentication")]
    pub no_auth: bool,

    /// How much to log; RUST_LOG overrides it
    #[arg(long, value_enum, default_value_t, env = "BINARY_VENUE_LOG_LEVEL", help_heading = "Logging")]
    pub log_level: LogLevel,

    /// How to write log lines (to stderr)
    #[arg(long, value_enum, default_value_t, env = "BINARY_VENUE_LOG_FORMAT", help_heading = "Logging")]
    pub log_format: LogFormat,
}

/// Everything the server needs, settled: flags, files and answers combined.
pub struct Settings {
    pub bind: String,
    pub tokens: Tokens,
    pub log_level: LogLevel,
    pub log_format: LogFormat,
}

impl Cli {
    /// Parses the command line, exiting on `--help`, `--version` or a usage error.
    pub fn parse_args() -> Cli {
        Cli::couture_parse()
    }

    /// Turns the flags into [`Settings`]: reads the token files, and runs
    /// the guided setup when no auth mode was chosen and a terminal can ask.
    pub fn settle(self) -> Result<Settings, String> {
        let mut specs = self.tokens;
        for path in &self.token_files {
            let text = std::fs::read_to_string(path).map_err(|e| format!("--token-file {}: {e}", path.display()))?;
            let found = auth::specs_from_file(&text);
            if found.is_empty() {
                return Err(format!("--token-file {}: no tokens in it", path.display()));
            }
            specs.extend(found);
        }

        let (bind, tokens) = if self.no_auth {
            (self.bind.unwrap_or_else(|| DEFAULT_BIND.into()), Tokens::open())
        } else if !specs.is_empty() {
            (self.bind.unwrap_or_else(|| DEFAULT_BIND.into()), Tokens::from_specs(&specs)?)
        } else {
            match Cli::prompter() {
                Some(prompter) => guided_setup(&prompter, self.bind).map_err(|e| match e {
                    PromptError::Cancelled | PromptError::Signalled(_) => "setup cancelled".to_string(),
                    other => format!("setup failed: {other}"),
                })?,
                None => {
                    return Err("no way to authenticate clients: pass --token, --token-file, or --no-auth \
                         (loopback only); or run in a terminal for the guided setup"
                        .into());
                }
            }
        };
        Ok(Settings { bind, tokens, log_level: self.log_level, log_format: self.log_format })
    }
}

// ---------------------------------------------------------- guided setup

/// The answers are whole sentences: the picker shows only the names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum AuthChoice {
    #[value(name = "No token - only programs on this computer can connect (simplest, for testing)")]
    Open,
    #[value(name = "Require a token - needed to accept connections from other machines")]
    Token,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum BindChoice {
    #[value(name = "This computer only (127.0.0.1:7474)")]
    Local,
    #[value(name = "Every network interface (0.0.0.0:7474) - put a TLS proxy in front")]
    Everywhere,
    #[value(name = "Another address...")]
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ScopeChoice {
    #[value(name = "market:read - candles, symbols, payouts")]
    Market,
    #[value(name = "account:read - sign in to the platform, balance, open orders")]
    Account,
    #[value(name = "trade - place bets and read their results")]
    Trade,
}

impl ScopeChoice {
    fn scope(self) -> &'static str {
        match self {
            ScopeChoice::Market => scope::MARKET,
            ScopeChoice::Account => scope::ACCOUNT,
            ScopeChoice::Trade => scope::TRADE,
        }
    }
}

/// Asks for what the flags left out, then shows the command that skips the
/// questions next time. The token is never echoed or printed.
fn guided_setup<B: Backend>(prompter: &Prompter<B>, bind: Option<String>) -> Result<(String, Tokens), PromptError> {
    eprintln!("binary-venue setup: no auth mode was given, so a few questions (Ctrl-C to quit).\n");

    match prompter.select::<AuthChoice>("How should clients authenticate?")? {
        AuthChoice::Open => {
            let bind = bind.unwrap_or_else(|| DEFAULT_BIND.into());
            eprintln!("\nNext time, skip these questions with:\n  binary-venue --no-auth{}\n", bind_flag(&bind));
            Ok((bind, Tokens::open()))
        }
        AuthChoice::Token => {
            let token = loop {
                let token = prompter.secret("Choose a token (clients send it as `Authorization: Bearer ...`)")?;
                match check_token(token.expose_secret()) {
                    Ok(()) => break token,
                    Err(why) => eprintln!("  {why}; try again."),
                }
            };
            let scopes: Vec<&str> = prompter
                .multi_select::<ScopeChoice>("What may it do? (space to pick, enter to confirm)")?
                .into_iter()
                .map(ScopeChoice::scope)
                .collect();
            let bind = match bind {
                Some(bind) => bind,
                None => match prompter.select::<BindChoice>("Where should the server listen?")? {
                    BindChoice::Local => DEFAULT_BIND.into(),
                    BindChoice::Everywhere => "0.0.0.0:7474".into(),
                    BindChoice::Custom => loop {
                        let answer = prompter.text("Address (HOST:PORT)")?;
                        match check_bind(answer.trim()) {
                            Ok(()) => break answer.trim().to_owned(),
                            Err(why) => eprintln!("  {why}; try again."),
                        }
                    },
                },
            };
            let spec = format!("{}:{}", token.expose_secret(), scopes.join(","));
            let tokens = Tokens::from_specs(&[spec]).map_err(|e| PromptError::Io(std::io::Error::other(e)))?;
            eprintln!(
                "\nNext time, skip these questions: save `TOKEN:{}` as one line in a file only you can read, then run\n  \
                 binary-venue --token-file <that file>{}\n",
                scopes.join(","),
                bind_flag(&bind)
            );
            Ok((bind, tokens))
        }
    }
}

/// ` --bind X`, or nothing for the default.
fn bind_flag(bind: &str) -> String {
    if bind == DEFAULT_BIND { String::new() } else { format!(" --bind {bind}") }
}

/// A token must survive the `TOKEN:SCOPES` syntax and an HTTP header.
fn check_token(token: &str) -> Result<(), &'static str> {
    if token.len() < 8 {
        return Err("use at least 8 characters");
    }
    if token.contains(':') || token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("no spaces or `:` in a token");
    }
    Ok(())
}

/// `HOST:PORT` with a numeric port; the host is resolved when binding.
fn check_bind(bind: &str) -> Result<(), &'static str> {
    match bind.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok() => Ok(()),
        _ => Err("expected HOST:PORT, for example 127.0.0.1:9000"),
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("binary-venue").chain(args.iter().copied()))
    }

    #[test]
    fn the_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn flags_parse_and_conflict() {
        let cli = parse(&["--no-auth", "--log-level", "debug", "--log-format", "json"]).unwrap();
        assert!(cli.no_auth && cli.log_level == LogLevel::Debug && cli.log_format == LogFormat::Json);
        assert_eq!(cli.bind, None);
        assert!(parse(&["--no-auth", "--token", "x"]).is_err(), "--no-auth excludes --token");
        assert!(parse(&["--log-level", "loud"]).is_err());
        assert!(parse(&["--frobnicate"]).is_err());
    }

    #[test]
    fn flags_settle_without_asking() {
        let s = parse(&["--token", "abcdefgh:trade", "--bind", "127.0.0.1:9000"]).unwrap().settle().unwrap();
        assert_eq!(s.bind, "127.0.0.1:9000");
        assert_eq!(s.tokens.scopes_for(Some("abcdefgh")), Some(vec!["trade"]));
        let s = parse(&["--no-auth"]).unwrap().settle().unwrap();
        assert!(s.tokens.open && s.bind == DEFAULT_BIND);
    }

    /// Plays a person at the keyboard: each prompt takes the next answer.
    struct Script(std::cell::RefCell<std::collections::VecDeque<Vec<String>>>);

    impl Script {
        fn new(answers: &[&[&str]]) -> Script {
            Script(std::cell::RefCell::new(answers.iter().map(|a| a.iter().map(|s| s.to_string()).collect()).collect()))
        }
        fn next(&self) -> Vec<String> {
            self.0.borrow_mut().pop_front().expect("the setup asked more questions than scripted")
        }
    }

    use clap_couture::interactive::secrecy::SecretString;
    use clap_couture::interactive::{ConfirmPrompt, MultiSelectPrompt, SecretPrompt, SelectPrompt, TextPrompt};

    impl Backend for Script {
        fn is_available(&self) -> bool {
            true
        }
        fn confirm(&self, _: &ConfirmPrompt<'_>) -> Result<bool, PromptError> {
            Ok(self.next()[0] == "yes")
        }
        fn multi_select(&self, _: &MultiSelectPrompt<'_>) -> Result<Vec<String>, PromptError> {
            Ok(self.next())
        }
        fn secret(&self, _: &SecretPrompt<'_>) -> Result<Option<SecretString>, PromptError> {
            Ok(Some(SecretString::from(self.next().remove(0))))
        }
        fn select(&self, _: &SelectPrompt<'_>) -> Result<Option<String>, PromptError> {
            Ok(Some(self.next().remove(0)))
        }
        fn text(&self, _: &TextPrompt<'_>) -> Result<Option<String>, PromptError> {
            Ok(Some(self.next().remove(0)))
        }
    }

    fn name<T: ValueEnum>(value: T) -> String {
        value.to_possible_value().unwrap().get_name().to_owned()
    }

    #[test]
    fn the_guided_setup_builds_settings_from_answers() {
        let (open, token) = (name(AuthChoice::Open), name(AuthChoice::Token));
        // No token: nothing else is asked.
        let script = Script::new(&[&[&open]]);
        let (bind, tokens) = guided_setup(&Cli::prompter_with(&script).unwrap(), None).unwrap();
        assert!(tokens.open && bind == DEFAULT_BIND);

        // A token: a too-short one is asked again, then scopes, then a custom address
        // (a malformed one is asked again too).
        let script = Script::new(&[
            &[&token],
            &["short"],
            &["s3cret-token"],
            &[&name(ScopeChoice::Market), &name(ScopeChoice::Trade)],
            &[&name(BindChoice::Custom)],
            &["nonsense"],
            &[" 127.0.0.1:9000 "],
        ]);
        let (bind, tokens) = guided_setup(&Cli::prompter_with(&script).unwrap(), None).unwrap();
        assert_eq!(bind, "127.0.0.1:9000");
        assert_eq!(tokens.scopes_for(Some("s3cret-token")), Some(vec!["market:read", "trade"]));
        assert!(tokens.scopes_for(Some("short")).is_none());
        assert!(script.0.borrow().is_empty(), "every scripted answer was used");

        // `--bind` given: the address is not asked.
        let script = Script::new(&[&[&token], &["s3cret-token"], &[&name(ScopeChoice::Account)]]);
        let (bind, _) = guided_setup(&Cli::prompter_with(&script).unwrap(), Some("0.0.0.0:1".into())).unwrap();
        assert_eq!(bind, "0.0.0.0:1");
    }

    #[test]
    fn answers_are_checked() {
        assert!(check_token("s3cret-token").is_ok());
        assert!(check_token("short").is_err());
        assert!(check_token("has:colon").is_err());
        assert!(check_token("has space here").is_err());
        assert!(check_bind("127.0.0.1:9000").is_ok() && check_bind("localhost:80").is_ok());
        assert!(check_bind("127.0.0.1").is_err() && check_bind(":80").is_err() && check_bind("h:99999").is_err());
        assert_eq!(bind_flag(DEFAULT_BIND), "");
        assert_eq!(bind_flag("0.0.0.0:7474"), " --bind 0.0.0.0:7474");
    }
}
