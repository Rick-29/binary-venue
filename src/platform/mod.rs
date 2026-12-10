//! The platforms this server fronts, one enum variant each.
//!
//! The session (`session.rs`) speaks the protocol and knows nothing about
//! any platform; everything platform-specific sits behind [`Platform`].
//! To add one (say ExpertOption):
//!
//! 1. copy `docs/platform-template.rs` to `platform/expert.rs` and fill it in;
//! 2. add a variant to [`Platform`] and an arm to each `match` below;
//! 3. add its [`BrokerInfo`] to [`brokers`] and its id to [`Platform::connect`].
//!
//! The full walkthrough is `docs/building-a-venue.md`.
//!
//! An enum rather than a trait object because async methods on a `dyn`
//! trait need boxing machinery, and a `match` is easier to read.

mod pocket;

use tokio::sync::mpsc;

use crate::protocol::{Account, BrokerInfo, CandleRow, Credentials, Direction, RpcError, SymbolRow, code};

/// What every broker shares: the binary profile, closed candles only.
fn binary_broker(id: &'static str, name: &'static str, notes: &'static str) -> BrokerInfo {
    BrokerInfo {
        id,
        name,
        profiles: vec!["binary"],
        auth: vec!["session"],
        timeframes: None,
        notes: Some(notes),
        max_assets: None,
    }
}

/// The brokers `hello` lists.
pub fn brokers() -> Vec<BrokerInfo> {
    vec![BrokerInfo {
        max_assets: Some(pocket::MAX_ASSETS as u32),
        ..binary_broker(
            "pocket",
            "Pocket Option (unofficial, via binary_options_tools)",
            "credentials.session = the SSID; demo or real follows the SSID's isDemo flag",
        )
    }]
}

/// The platform's answer to an order: an id, or its own "no".
pub enum Placement {
    Accepted(String),
    Rejected(String),
}

/// A bet as the platform lists it: still open (`outcome` empty) or closed.
pub struct Listed {
    pub id: String,
    pub symbol: String,
    pub direction: Direction,
    pub stake: String,
    pub opened_at: i64,
    /// When an open bet settles.
    pub expires_at: i64,
    pub outcome: Option<Outcome>,
}

/// A settled bet, in the platform's own numbers (decimal strings).
pub struct Outcome {
    pub stake: String,
    pub entry: String,
    pub exit: String,
    pub pnl: String,
    pub opened_at: i64,
    pub settled_at: i64,
}

pub enum Platform {
    /// Shared: every connection made with one SSID uses one platform session.
    Pocket(std::sync::Arc<pocket::Pocket>),
}

impl Platform {
    /// Opens a platform session and reports the account it ENGAGED.
    pub async fn connect(broker: &str, credentials: &Credentials) -> Result<(Platform, Account), RpcError> {
        match broker {
            "pocket" => {
                let (p, account) = pocket::Pocket::connect(credentials).await?;
                Ok((Platform::Pocket(p), account))
            }
            other => Err(RpcError::new(code::UNKNOWN_BROKER, format!("no broker `{other}`"))),
        }
    }

    /// `Ok` when the symbol exists on the platform.
    pub async fn instrument(&self, symbol: &str) -> Result<(), RpcError> {
        match self {
            Platform::Pocket(p) => p.instrument(symbol).await,
        }
    }

    /// The last `count` CLOSED candles, oldest first.
    pub async fn history(&self, symbol: &str, tf: u32, count: usize) -> Result<Vec<CandleRow>, RpcError> {
        match self {
            Platform::Pocket(p) => p.history(symbol, tf, count).await,
        }
    }

    /// Live CLOSED candles, each sent once its window has passed; dropping
    /// the receiver ends the platform subscription.
    pub async fn candles(&self, symbol: &str, tf: u32) -> Result<mpsc::Receiver<CandleRow>, RpcError> {
        match self {
            Platform::Pocket(p) => p.candles(symbol, tf).await,
        }
    }

    pub async fn place(
        &self,
        symbol: &str,
        direction: Direction,
        stake: &str,
        seconds: u32,
    ) -> Result<Placement, RpcError> {
        match self {
            Platform::Pocket(p) => p.place(symbol, direction, stake, seconds).await,
        }
    }

    /// `Some` once the platform reports the bet closed; `None` while open
    /// or unknown. Never guessed.
    pub async fn outcome(&self, id: &str) -> Option<Outcome> {
        match self {
            Platform::Pocket(p) => p.outcome(id).await,
        }
    }

    /// The account's bets, whichever connection placed them. With `ids`:
    /// those the platform still knows, open or closed. Without: every bet
    /// open right now.
    pub async fn orders(&self, ids: Option<&[String]>) -> Vec<Listed> {
        match self {
            Platform::Pocket(p) => p.orders(ids).await,
        }
    }

    pub async fn payout(&self, symbol: &str) -> Option<String> {
        match self {
            Platform::Pocket(p) => p.payout(symbol).await,
        }
    }

    pub async fn balance(&self) -> Result<String, RpcError> {
        match self {
            Platform::Pocket(p) => p.balance().await,
        }
    }

    /// Everything the platform lists, the tradable and best-paying first.
    pub async fn symbols(&self) -> Result<Vec<SymbolRow>, RpcError> {
        match self {
            Platform::Pocket(p) => p.symbols().await,
        }
    }

    /// Leave the platform session; it is closed when nobody else uses it.
    pub async fn close(self) {
        match self {
            Platform::Pocket(p) => p.release().await,
        }
    }
}
