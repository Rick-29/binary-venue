//! Pocket Option through `binary_options_tools`.
//!
//! Each method maps one protocol need onto one library call. The library
//! is the user's own crate; Pocket Option publishes no API for automation,
//! so read the disclaimer in `README.md` before using this.
//!
//! This is the file to read next to `docs/building-a-venue.md`: it shows
//! the hard parts of a real platform adapter: a shared upstream session,
//! a per-account stream limit, closed-candle-only streaming, stall
//! detection and redials, and mapping the library's errors onto the
//! protocol's codes.
//!
//! **Logging.** Events are tagged `platform = "pocket"`. A live stream runs
//! in a `stream{symbol, tf}` span, so its stalls and redials name the
//! asset. The SSID is never logged, though the session pool is keyed by it.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use binary_options_tools::pocketoption::PocketOption;
use binary_options_tools::pocketoption::candle::{Candle, SubscriptionType};
use binary_options_tools::pocketoption::error::PocketError;
use binary_options_tools::pocketoption::ssid::Ssid;
use binary_options_tools::pocketoption::types::{Action, Asset, AssetType, Deal};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use tokio::sync::mpsc;
use tracing::{Instrument, debug, info, info_span, warn};
use uuid::Uuid;

use super::{Listed, Outcome, Placement};
use crate::protocol::{Account, CandleRow, Credentials, Direction, RpcError, SymbolRow, code};

/// One request, no paging: the library documents no depth for a platform
/// window, so this only bounds how much is asked. A short answer is legal
/// (spec §7.6); the engine warms on the stream.
const MAX_HISTORY: usize = 1000;
/// The library waits for an order ack without a deadline. Past this the
/// order's fate is unknown, and is reported as such (`1005`).
const ORDER_TIMEOUT: Duration = Duration::from_secs(30);
/// The library waits for the platform's sign-in answer; a session the
/// platform never answers must not hold a client forever.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a shutdown may take before the session is simply dropped.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// The asset list arrives soon after sign-in; past this there is none.
const ASSETS_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the platform may stay unreachable before a candle stream
/// gives up. Giving up ends the client's socket, so the client learns the
/// feed is gone and redials, instead of waiting on a stream that is dead.
const RECOVER_DEADLINE: Duration = Duration::from_secs(180);
/// Streams on one session share the platform socket: a redial asked for
/// by one of them is not asked for again by the next within this long.
const REDIAL_SPACING: Duration = Duration::from_secs(30);
/// A silent stream on a socket that looks up is redialled at once, then
/// (a closed market is silent too) no more often than this, doubling.
const REDIAL_GAP: Duration = Duration::from_secs(300);
/// A session that has produced no candle for this long is redialled
/// before a new subscription is made on it.
const QUIET_BEFORE_REDIAL: Duration = Duration::from_secs(90);
const REDIAL_GAP_MAX: Duration = Duration::from_secs(1800);

/// Assets Pocket Option streams at the same time on one session, as the
/// library measured it (`OBSERVED_CONCURRENT_STREAM_LIMIT`): past it the
/// extra subscriptions are accepted and never receive a tick. Timeframes
/// do not count, the library builds every timeframe of an asset from one
/// platform stream.
pub const MAX_ASSETS: usize = 2;

/// One platform session per SSID, shared by every protocol connection
/// that presents it: several runs on one account are one sign-in, and
/// one platform stream per asset however many of them watch it. Weak, so
/// a session nobody holds is gone.
static POOL: LazyLock<tokio::sync::Mutex<HashMap<String, Weak<Pocket>>>> = LazyLock::new(Default::default);

/// Silence longer than this means the stream stalled. A time-aligned
/// candle arrives with the first tick of the next window, so a healthy
/// stream is never quiet for much more than one candle.
fn stall_after(tf: u32) -> Duration {
    Duration::from_secs(u64::from(tf) * 2 + 15).max(Duration::from_secs(45))
}

/// The platform's whole percent as the protocol's rate: 92 -> "0.92".
fn rate(percent: i32) -> String {
    Decimal::new(i64::from(percent), 2).normalize().to_string()
}

/// A library asset as the protocol lists it.
fn symbol_row(a: &Asset) -> SymbolRow {
    let kind = if a.is_otc {
        "otc"
    } else {
        match a.asset_type {
            AssetType::Currency => "forex",
            AssetType::Cryptocurrency => "crypto",
            AssetType::Stock => "stock",
            AssetType::Commodity => "commodity",
            AssetType::Index => "index",
        }
    };
    SymbolRow { symbol: a.symbol.clone(), name: a.name.clone(), kind, payout: rate(a.payout), open: a.is_active }
}

/// Open first, then the best payout, then by symbol: the order a person
/// choosing what to trade wants.
fn listed(mut rows: Vec<(SymbolRow, i32)>) -> Vec<SymbolRow> {
    rows.sort_by(|(a, pa), (b, pb)| b.open.cmp(&a.open).then(pb.cmp(pa)).then_with(|| a.symbol.cmp(&b.symbol)));
    rows.into_iter().map(|(row, _)| row).collect()
}

pub struct Pocket {
    client: PocketOption,
    /// When the platform socket was last redialled on purpose.
    redialled: Arc<Mutex<Option<Instant>>>,
    /// When any stream of this session last produced a candle.
    heard: Arc<Mutex<Instant>>,
    /// The pool key (the SSID). Never logged.
    key: String,
    /// The assets being streamed, each with how many streams watch it.
    assets: Arc<Mutex<HashMap<String, usize>>>,
}

/// One stream's hold on its asset; dropping it gives the place back.
struct Slot {
    assets: Arc<Mutex<HashMap<String, usize>>>,
    symbol: String,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut assets = self.assets.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = assets.get_mut(&self.symbol) {
            *n -= 1;
            if *n == 0 {
                assets.remove(&self.symbol);
            }
        }
    }
}

/// A place for one more stream of `symbol`, or why there is none: an
/// asset already streamed is free, a new one needs room under `limit`.
fn take_slot(assets: &Arc<Mutex<HashMap<String, usize>>>, symbol: &str, limit: usize) -> Result<Slot, RpcError> {
    let mut held = assets.lock().unwrap_or_else(|e| e.into_inner());
    if !held.contains_key(symbol) && held.len() >= limit {
        let mut names: Vec<&str> = held.keys().map(String::as_str).collect();
        names.sort_unstable();
        return Err(RpcError::new(
            code::REFUSED,
            format!(
                "Pocket Option streams {limit} assets at a time on one account, and {} are in use: stop one to add `{symbol}`",
                names.join(" and ")
            ),
        ));
    }
    *held.entry(symbol.to_owned()).or_insert(0) += 1;
    Ok(Slot { assets: Arc::clone(assets), symbol: symbol.to_owned() })
}

/// Asks the library for a fresh platform socket, unless another stream of
/// this session just did. A machine that slept leaves a socket that looks
/// connected and carries nothing; only a redial finds that out quickly.
async fn redial(client: &PocketOption, redialled: &Mutex<Option<Instant>>) {
    {
        let mut last = redialled.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|at| at.elapsed() < REDIAL_SPACING) {
            return;
        }
        *last = Some(Instant::now());
    }
    info!(platform = "pocket", "redialling the platform");
    // `disconnect` is the library's "drop the socket and dial again"; its
    // `reconnect` does nothing while the socket still looks up.
    let _ = tokio::time::timeout(Duration::from_secs(5), client.disconnect()).await;
    // Give the library a moment to drop the old socket before it is polled.
    tokio::time::sleep(Duration::from_secs(1)).await;
}

/// Waits until the library reports the platform connected; `false` when
/// `deadline` passes first.
async fn connected_by(client: &PocketOption, deadline: Instant) -> bool {
    while !client.is_connected() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    true
}

/// Errors that name the request become `1004 REFUSED`; the rest are path
/// failures (`1005 UPSTREAM`).
fn rpc(e: PocketError) -> RpcError {
    match e {
        PocketError::InvalidAsset(m) => RpcError::new(code::REFUSED, m),
        PocketError::InvalidPeriod(p) => RpcError::new(code::UNSUPPORTED, format!("timeframe {p}s")),
        other => RpcError::new(code::UPSTREAM, other.to_string()),
    }
}

/// A closed deal as the protocol's settlement numbers.
fn outcome_of(deal: &Deal) -> Outcome {
    Outcome {
        stake: deal.amount.to_string(),
        entry: deal.open_price.to_string(),
        exit: deal.close_price.to_string(),
        // The library documents `profit` as the net result: positive
        // won, negative lost, zero refunded. Exactly the protocol's pnl.
        pnl: deal.profit.to_string(),
        opened_at: deal.open_timestamp.timestamp(),
        settled_at: deal.close_timestamp.timestamp(),
    }
}

fn bet_of(deal: &Deal, closed: bool) -> Listed {
    Listed {
        id: deal.id.to_string(),
        symbol: deal.asset.clone(),
        // The platform's `command`: 0 = call, 1 = put.
        direction: if deal.command == 0 { Direction::Up } else { Direction::Down },
        stake: deal.amount.to_string(),
        opened_at: deal.open_timestamp.timestamp(),
        expires_at: deal.close_timestamp.timestamp(),
        outcome: closed.then(|| outcome_of(deal)),
    }
}

/// Unix time in (fractional) seconds.
fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// A library candle as a protocol row. Volume passes through when the
/// platform sent one, else `0`. `None` when a number is not finite.
fn row(c: &Candle) -> Option<CandleRow> {
    let f = |d: Decimal| d.to_f64().unwrap_or(f64::NAN);
    let volume = c.volume.map_or(0.0, f);
    let r = [c.timestamp as f64, f(c.open), f(c.high), f(c.low), f(c.close), volume];
    r.iter().all(|v| v.is_finite()).then_some(r)
}

/// The last `count` rows whose window has closed by `now`, oldest first.
/// History may end in a forming candle; it is dropped here (spec §9).
fn closed_tail(mut rows: Vec<CandleRow>, tf: u32, count: usize, now: f64) -> Vec<CandleRow> {
    rows.retain(|r| r[0] + f64::from(tf) <= now);
    rows.sort_by(|a, b| a[0].total_cmp(&b[0]));
    rows.dedup_by(|a, b| a[0] == b[0]);
    let skip = rows.len().saturating_sub(count);
    rows.split_off(skip)
}

impl Pocket {
    pub async fn connect(credentials: &Credentials) -> Result<(Arc<Pocket>, Account), RpcError> {
        let Some(ssid) = credentials.session.as_deref().filter(|s| !s.is_empty()) else {
            return Err(RpcError::new(
                code::REFUSED,
                "Pocket Option has no public feed: connect with credentials.session (the SSID)",
            ));
        };
        // Checked first so a malformed SSID is a refusal, not a network
        // error. The parse error is not echoed: it could quote the SSID.
        if Ssid::parse(ssid).is_err() {
            // The usual cause is the shell, not the user: Windows PowerShell 5.1
            // drops embedded `"` when passing arguments to native programs,
            // turning `42["auth",{"session":…}]` into `42[auth,{session:…}]`.
            let hint = if ssid.starts_with("42[auth") {
                "; its double quotes were stripped, most likely by the shell: \
                 pass it through the CHIPA_VENUE_SESSION environment variable instead"
            } else {
                ""
            };
            return Err(RpcError::new(
                code::REFUSED,
                format!(
                    r#"credentials.session is not a Pocket Option SSID (expected the 42["auth",{{...}}] frame){hint}"#
                ),
            ));
        }
        // Held across the sign-in, so two connections arriving together
        // with one SSID still make one session.
        let mut pool = POOL.lock().await;
        if let Some(shared) = pool.get(ssid).and_then(Weak::upgrade) {
            if !connected_by(&shared.client, Instant::now() + CONNECT_TIMEOUT).await {
                return Err(RpcError::new(
                    code::UPSTREAM,
                    "this account's Pocket Option session is down and has not reconnected within 30 s",
                ));
            }
            let account = if shared.client.is_demo() { Account::Demo } else { Account::Real };
            debug!(
                platform = "pocket",
                users = Arc::strong_count(&shared) - 1,
                "joined the account's existing session"
            );
            return Ok((shared, account));
        }
        info!(platform = "pocket", "signing in");
        let started = Instant::now();
        let Ok(opened) = tokio::time::timeout(CONNECT_TIMEOUT, PocketOption::new(ssid)).await else {
            return Err(RpcError::new(
                code::UPSTREAM,
                "Pocket Option did not answer the sign-in within 30 s: the session may have expired (copy a fresh SSID), \
                 or the platform is unreachable",
            ));
        };
        let client = opened.map_err(|e| match e {
            PocketError::NotAuthorized(m) => RpcError::new(code::REFUSED, m),
            other => rpc(other),
        })?;
        // The SSID's `isDemo` flag picks the demo or the real server, so it
        // is what was engaged, whatever `connect.demo` asked for.
        let account = if client.is_demo() { Account::Demo } else { Account::Real };
        info!(platform = "pocket", account = ?account, ms = started.elapsed().as_millis() as u64, "signed in");
        let pocket = Arc::new(Pocket {
            client,
            redialled: Arc::new(Mutex::new(None)),
            heard: Arc::new(Mutex::new(Instant::now())),
            key: ssid.to_owned(),
            assets: Arc::default(),
        });
        pool.insert(ssid.to_owned(), Arc::downgrade(&pocket));
        Ok((pocket, account))
    }

    pub async fn instrument(&self, symbol: &str) -> Result<(), RpcError> {
        match self.client.assets().await {
            Some(assets) if assets.get(symbol).is_none() => {
                Err(RpcError::new(code::REFUSED, format!("unknown symbol `{symbol}`")))
            }
            _ => Ok(()),
        }
    }

    pub async fn history(&self, symbol: &str, tf: u32, count: usize) -> Result<Vec<CandleRow>, RpcError> {
        let count = count.min(MAX_HISTORY);
        if count == 0 {
            return Ok(Vec::new());
        }
        // The platform's own candles over a window of `(count + 1)` periods
        // (the library takes the window in seconds). The last one may still
        // be forming, which `closed_tail` drops.
        let window = i64::from(tf) * (count as i64 + 1);
        let candles = self.client.get_candles(symbol, i64::from(tf), window).await.map_err(rpc)?;
        Ok(closed_tail(candles.iter().filter_map(row).collect(), tf, count, now()))
    }

    /// Closed candles, pushed as the library completes them. A time-aligned
    /// subscription buckets ticks on `tf` boundaries and yields a candle only
    /// when the first tick of the NEXT window arrives, stamped with its
    /// open time. The window we joined in the middle of is partial: dropped.
    ///
    /// The platform stream can end, or go silent while the socket stays up
    /// (a laptop that slept leaves exactly that). The task then redials the
    /// platform, waits for it, and subscribes again. Candles missed in
    /// between are not backfilled here. If the platform stays unreachable
    /// for [`RECOVER_DEADLINE`] the stream ENDS (the receiver sees `None`),
    /// which the session turns into a closed socket: the client is told,
    /// rather than left waiting on a subscription that will never push.
    pub async fn candles(&self, symbol: &str, tf: u32) -> Result<mpsc::Receiver<CandleRow>, RpcError> {
        let window = SubscriptionType::time_aligned(Duration::from_secs(u64::from(tf))).map_err(rpc)?;
        // Before the platform is asked: past its limit it would accept the
        // subscription and then never send a tick.
        // A stream is asked for on a session that has produced nothing for
        // a while: often a client that lost patience with a dead socket and
        // is subscribing again. Redial before subscribing on it. (A session
        // that is simply idle is redialled too; that costs a second.)
        let quiet = self.heard.lock().unwrap_or_else(|e| e.into_inner()).elapsed();
        if quiet >= QUIET_BEFORE_REDIAL {
            redial(&self.client, &self.redialled).await;
            if !connected_by(&self.client, Instant::now() + CONNECT_TIMEOUT).await {
                return Err(RpcError::new(code::UPSTREAM, "Pocket Option did not reconnect within 30 s"));
            }
            *self.heard.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        }
        let slot = take_slot(&self.assets, symbol, MAX_ASSETS)?;
        let mut stream = self.client.subscribe(symbol, window.clone()).await.map_err(rpc)?;
        let mut started = now();
        let stall = stall_after(tf);
        let (client, symbol) = (self.client.clone(), symbol.to_owned());
        let redialled = Arc::clone(&self.redialled);
        let heard = Arc::clone(&self.heard);
        let (tx, rx) = mpsc::channel(64);
        let span = info_span!("stream", platform = "pocket", %symbol, tf);
        tokio::spawn(
            async move {
                let _slot = slot; // held for as long as this stream runs
                let mut backoff = Duration::from_secs(1);
                // Since when no candle could be had; `None` while healthy.
                let mut down_since: Option<Instant> = None;
                let (mut redial_gap, mut last_redial) = (Duration::ZERO, None::<Instant>);
                loop {
                    let tick = tokio::select! {
                        _ = tx.closed() => return, // unsubscribed: dropping `stream` unsubscribes upstream
                        tick = stream.receive_with_timeout(stall) => tick,
                    };
                    match tick {
                        Ok(c) => {
                            backoff = Duration::from_secs(1);
                            (down_since, redial_gap, last_redial) = (None, Duration::ZERO, None);
                            *heard.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                            if let Some(r) = row(&c).filter(|r| r[0] >= started)
                                && tx.send(r).await.is_err()
                            {
                                return;
                            }
                        }
                        Err(e) => {
                            warn!(error = %e, retry_in_s = backoff.as_secs(), "stream stopped; subscribing again");
                            tokio::select! {
                                _ = tx.closed() => return,
                                _ = tokio::time::sleep(backoff) => {}
                            }
                            backoff = (backoff * 2).min(Duration::from_secs(60));
                            if client.is_connected() {
                                // Up, yet silent: a dead socket nobody noticed, or
                                // a closed market. Redial to tell them apart, but
                                // not on every quiet round of a closed market.
                                if last_redial.is_none_or(|at| at.elapsed() >= redial_gap) {
                                    redial(&client, &redialled).await;
                                    last_redial = Some(Instant::now());
                                    redial_gap = (redial_gap * 2).clamp(REDIAL_GAP, REDIAL_GAP_MAX);
                                }
                            }
                            if !client.is_connected() {
                                let since = *down_since.get_or_insert_with(Instant::now);
                                let reached = tokio::select! {
                                    _ = tx.closed() => return,
                                    up = connected_by(&client, since + RECOVER_DEADLINE) => up,
                                };
                                if !reached {
                                    warn!(
                                        down_s = since.elapsed().as_secs(),
                                        "platform unreachable for too long; ending the stream"
                                    );
                                    return; // dropping `tx` tells the session the feed is gone
                                }
                                info!(down_s = since.elapsed().as_secs(), "platform reconnected");
                            }
                            match client.subscribe(&symbol, window.clone()).await {
                                Ok(fresh) => {
                                    debug!("subscribed again");
                                    stream = fresh;
                                    started = now(); // its first window is partial again
                                    down_since = None;
                                }
                                Err(e) => {
                                    warn!(error = %e, "subscribing again failed");
                                    let since = *down_since.get_or_insert_with(Instant::now);
                                    if since.elapsed() >= RECOVER_DEADLINE {
                                        warn!(down_s = since.elapsed().as_secs(), "no stream for too long; ending it");
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            .instrument(span),
        );
        Ok(rx)
    }

    pub async fn place(
        &self,
        symbol: &str,
        direction: Direction,
        stake: &str,
        seconds: u32,
    ) -> Result<Placement, RpcError> {
        let amount = Decimal::from_str(stake)
            .map_err(|_| RpcError::new(code::INVALID_PARAMS, format!("stake `{stake}` is not a decimal")))?;
        let action = match direction {
            Direction::Up => Action::Call,
            Direction::Down => Action::Put,
        };
        let Ok(placed) = tokio::time::timeout(ORDER_TIMEOUT, self.client.trade(symbol, action, seconds, amount)).await
        else {
            warn!(platform = "pocket", %symbol, timeout_s = ORDER_TIMEOUT.as_secs(), "no order acknowledgement: the order's fate is unknown");
            return Err(RpcError::new(
                code::UPSTREAM,
                "no answer from Pocket Option within 30 s: the order is unknown",
            ));
        };
        match placed {
            Ok((id, _deal)) => Ok(Placement::Accepted(id.to_string())),
            // The platform (or the library, before sending) said no.
            Err(PocketError::FailOpenOrder { error, .. }) => Ok(Placement::Rejected(error)),
            Err(PocketError::InvalidAsset(m)) => Ok(Placement::Rejected(m)),
            // The library's stake bounds check ("Amount must be at least 1").
            Err(PocketError::General(m)) if m.starts_with("Amount must") => Ok(Placement::Rejected(m)),
            Err(other) => Err(rpc(other)),
        }
    }

    pub async fn outcome(&self, id: &str) -> Option<Outcome> {
        let deal = self.client.get_closed_deal(Uuid::parse_str(id).ok()?).await?;
        Some(outcome_of(&deal))
    }

    /// The platform's own lists of opened and closed deals, which it sends
    /// for the ACCOUNT when a session starts and keeps current after: a
    /// bet placed by an earlier connection, or by hand in the browser, is
    /// in them like any other. Deal ids are the platform's, so they mean
    /// the same on every connection.
    pub async fn orders(&self, ids: Option<&[String]>) -> Vec<Listed> {
        let opened = self.client.get_opened_deals().await;
        let Some(ids) = ids else {
            return opened.values().map(|d| bet_of(d, false)).collect();
        };
        let closed = self.client.get_closed_deals().await;
        ids.iter()
            .filter_map(|id| {
                let id = Uuid::parse_str(id).ok()?;
                // Closed wins: a deal can sit in both lists for a moment.
                closed.get(&id).map(|d| bet_of(d, true)).or_else(|| opened.get(&id).map(|d| bet_of(d, false)))
            })
            .collect()
    }

    pub async fn payout(&self, symbol: &str) -> Option<String> {
        let assets = self.client.assets().await?;
        Some(rate(assets.get(symbol)?.payout))
    }

    pub async fn symbols(&self) -> Result<Vec<SymbolRow>, RpcError> {
        let assets = tokio::time::timeout(ASSETS_TIMEOUT, self.client.assets()).await.ok().flatten();
        let Some(assets) = assets else {
            return Err(RpcError::new(
                code::UPSTREAM,
                "Pocket Option has not sent its asset list yet: try again in a moment",
            ));
        };
        Ok(listed(assets.0.values().map(|a| (symbol_row(a), a.payout)).collect()))
    }

    pub async fn balance(&self) -> Result<String, RpcError> {
        // The library answers -1 when no balance frame arrived in 10 s.
        let balance = self.client.balance().await;
        if balance.is_sign_negative() {
            return Err(RpcError::new(code::UPSTREAM, "Pocket Option sent no balance"));
        }
        Ok(balance.to_string())
    }

    /// One connection leaves. The platform session is shut down only when
    /// it was the last one using it.
    pub async fn release(self: Arc<Self>) {
        let mut pool = POOL.lock().await;
        if Arc::strong_count(&self) > 1 {
            debug!(platform = "pocket", users = Arc::strong_count(&self) - 1, "connection left a shared session");
            return;
        }
        pool.remove(&self.key);
        drop(pool);
        info!(platform = "pocket", "last user left; signing out");
        // A shutdown the platform never acknowledges must not hold the
        // client's `disconnect`: past the deadline the session is dropped.
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, self.client.shutdown()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_drops_the_forming_candle_and_keeps_the_tail() {
        let r = |t: f64| [t, 1.0, 1.0, 1.0, 1.0, 0.0];
        let rows = vec![r(180.0), r(0.0), r(60.0), r(120.0)];
        let got = closed_tail(rows, 60, 2, 200.0);
        assert_eq!(got, vec![r(60.0), r(120.0)], "180 is forming at t=200; oldest first");
        assert!(closed_tail(vec![r(0.0)], 60, 0, 999.0).is_empty());
    }

    #[test]
    fn an_account_streams_two_assets_and_any_number_of_timeframes() {
        let assets = Arc::default();
        let eur_1m = take_slot(&assets, "EURUSD", 2).unwrap();
        let eur_5m = take_slot(&assets, "EURUSD", 2).unwrap();
        let _gbp = take_slot(&assets, "GBPUSD", 2).unwrap();
        // A second timeframe of an asset is free; a third asset is not.
        let refused = take_slot(&assets, "AUDUSD", 2).err().expect("a third asset is refused");
        assert_eq!(refused.code, code::REFUSED);
        assert!(refused.message.contains("EURUSD and GBPUSD"), "{}", refused.message);
        // The asset is given back only when its last stream ends.
        drop(eur_1m);
        assert!(take_slot(&assets, "AUDUSD", 2).is_err());
        drop(eur_5m);
        assert!(take_slot(&assets, "AUDUSD", 2).is_ok());
    }

    #[test]
    fn a_stream_is_stalled_after_two_quiet_candles() {
        assert_eq!(stall_after(60), Duration::from_secs(135));
        assert_eq!(stall_after(5), Duration::from_secs(45));
        assert_eq!(stall_after(300), Duration::from_secs(615));
    }

    #[test]
    fn symbols_list_open_and_best_paying_first() {
        let row = |symbol: &str, open: bool| SymbolRow {
            symbol: symbol.into(),
            name: symbol.into(),
            kind: "otc",
            payout: "0".into(),
            open,
        };
        let got = listed(vec![
            (row("B", true), 80),
            (row("CLOSED", false), 95),
            (row("A", true), 80),
            (row("TOP", true), 92),
        ]);
        assert_eq!(got.iter().map(|r| r.symbol.as_str()).collect::<Vec<_>>(), ["TOP", "A", "B", "CLOSED"]);
        assert_eq!((rate(92), rate(100), rate(5)), ("0.92".to_string(), "1".to_string(), "0.05".to_string()));
    }

    #[test]
    fn volume_passes_through_or_is_zero() {
        let c = Candle { timestamp: 60, volume: Decimal::from_str("12.5").ok(), ..Default::default() };
        assert_eq!(row(&c).map(|r| r[5]), Some(12.5));
        let c = Candle { timestamp: 60, volume: None, ..Default::default() };
        assert_eq!(row(&c).map(|r| r[5]), Some(0.0));
    }
}
