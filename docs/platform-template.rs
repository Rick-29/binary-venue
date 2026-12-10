//! TEMPLATE: a platform adapter skeleton.
//!
//! Copy this file to `src/platform/<name>.rs`, rename `MyPlatform`, and
//! replace every `todo!()` with a call into your platform's SDK or API.
//! Then register it in `src/platform/mod.rs` (see
//! `docs/building-a-venue.md`, step 4).
//!
//! The comments say what the protocol requires of each method. Keep those
//! promises and the engine and the conformance checker will accept your
//! venue; break them and real money can be lost.

use std::sync::Arc;

use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use super::{Listed, Outcome, Placement};
use crate::protocol::{Account, CandleRow, Credentials, Direction, RpcError, SymbolRow, code};

/// How long an order may wait for the platform's acknowledgement. Past
/// this the order's fate is UNKNOWN and must be reported as `1005`, never
/// as accepted or rejected.
const ORDER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub struct MyPlatform {
    // Your SDK client, plus whatever bookkeeping the platform needs.
    // NEVER store credentials in a field that derives `Debug`.
}

impl MyPlatform {
    /// Signs in and reports the account the credentials ENGAGED.
    ///
    /// - No credentials and no public feed: `1004 REFUSED`.
    /// - Credentials the platform rejects: `1004 REFUSED`, with its reason.
    /// - Platform unreachable, or no answer in time: `1005 UPSTREAM`.
    /// - Report `Account::Demo` or `Account::Real` from what the platform
    ///   says, never from what `connect.demo` asked; `Account::Unknown`
    ///   when it cannot tell (the engine then treats it as real).
    pub async fn connect(credentials: &Credentials) -> Result<(Arc<MyPlatform>, Account), RpcError> {
        let Some(_session) = credentials.session.as_deref().filter(|s| !s.is_empty()) else {
            return Err(RpcError::new(code::REFUSED, "this platform has no public feed: send credentials.session"));
        };
        info!(platform = "my-platform", "signing in"); // never log the credential itself
        todo!("sign in with a timeout; map failures to 1004 / 1005")
    }

    /// `Ok(())` when `symbol` exists, else `1004 REFUSED`.
    pub async fn instrument(&self, symbol: &str) -> Result<(), RpcError> {
        todo!("look `{symbol}` up")
    }

    /// The last `count` CLOSED candles, oldest first, no duplicates.
    ///
    /// Drop a candle whose window has not ended (`time + tf > now`). A
    /// shorter answer than asked is honest and allowed; padding is not.
    pub async fn history(&self, symbol: &str, tf: u32, count: usize) -> Result<Vec<CandleRow>, RpcError> {
        debug!(%symbol, tf, count, "fetching history");
        todo!("fetch, convert to [time_s, o, h, l, c, volume], keep closed rows only")
    }

    /// A channel of CLOSED candles, each sent once its window has ended.
    ///
    /// - Never send a forming candle, and never send one twice.
    /// - The window you joined part-way is partial: skip it.
    /// - Watch `tx.closed()`: it fires when the client unsubscribes, and
    ///   that is your cue to unsubscribe upstream.
    /// - If the upstream feed dies for good, drop `tx`. The session then
    ///   closes the socket so the client redials, instead of waiting forever.
    pub async fn candles(&self, symbol: &str, tf: u32) -> Result<mpsc::Receiver<CandleRow>, RpcError> {
        let (tx, rx) = mpsc::channel::<CandleRow>(64);
        let symbol = symbol.to_owned();
        tokio::spawn(async move {
            // loop {
            //     tokio::select! {
            //         _ = tx.closed() => return,         // unsubscribed
            //         candle = upstream.next() => { ... tx.send(row).await ... }
            //     }
            // }
            let _ = (&tx, &symbol, tf);
            warn!(%symbol, "template stream: not implemented");
        });
        Ok(rx)
    }

    /// Places one bet.
    ///
    /// - The platform said no (stake too small, market closed, unknown
    ///   asset): `Ok(Placement::Rejected(reason))`. That is an ANSWER.
    /// - The platform said yes: `Ok(Placement::Accepted(id))`, the
    ///   platform's own id, so it survives a restart.
    /// - No answer within `ORDER_TIMEOUT`, or the connection broke
    ///   mid-request: `Err(1005)`. The engine will not resubmit blind.
    pub async fn place(
        &self,
        symbol: &str,
        direction: Direction,
        stake: &str,
        seconds: u32,
    ) -> Result<Placement, RpcError> {
        let _ = ORDER_TIMEOUT;
        todo!("parse `{stake}` as a decimal, place {direction:?} on `{symbol}` for {seconds}s")
    }

    /// `Some` once the platform reports bet `id` closed; `None` while it is
    /// open or unknown. Never guess an outcome from prices.
    pub async fn outcome(&self, id: &str) -> Option<Outcome> {
        todo!("look up closed bet `{id}`")
    }

    /// With `ids`: those bets the platform still knows, open or closed.
    /// Without: every bet open on the account now, whoever placed it.
    pub async fn orders(&self, ids: Option<&[String]>) -> Vec<Listed> {
        todo!("list bets ({:?})", ids.map(<[String]>::len))
    }

    /// What a win pays as a fraction of the stake (`"0.92"`), or `None`
    /// when the platform cannot say.
    pub async fn payout(&self, symbol: &str) -> Option<String> {
        todo!("payout for `{symbol}`")
    }

    /// The FREE balance, as a decimal string. Never a float.
    pub async fn balance(&self) -> Result<String, RpcError> {
        todo!()
    }

    /// Every symbol, open ones first, best payouts first among those.
    pub async fn symbols(&self) -> Result<Vec<SymbolRow>, RpcError> {
        todo!()
    }

    /// One protocol connection leaves. If the upstream session is shared,
    /// close it only when the last user is gone, and with a timeout.
    pub async fn release(self: Arc<Self>) {
        info!(platform = "my-platform", "signing out");
    }
}
