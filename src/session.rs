//! One WebSocket = one session: the protocol's dispatch over methods.
//!
//! Requests are served in order, one at a time, so a `submit` and the
//! `poll` after it can never swap. Candle pushes do not wait behind a slow
//! request: each subscription runs in its own task and writes into the
//! same outgoing channel as the answers.
//!
//! **Logging.** Each request runs in an `rpc{req, method}` span, inside the
//! socket's span. Its outcome is logged once, when it is answered:
//!
//! | Outcome | Level |
//! |---|---|
//! | success | `debug` (with the time it took) |
//! | the client's mistake or a refusal (`-326xx`, `1000`-`1004`, `1006`, `1007`) | `info` |
//! | the platform failed (`1005 UPSTREAM`) | `warn` |
//!
//! State changes worth an operator's attention (`hello`, `connect`,
//! `subscribe`, `submit`, settlements, `disconnect`) are logged at `info`
//! as they happen. Params are never logged whole: `connect` carries the
//! platform credentials.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tracing::{debug, info, info_span, warn};

use crate::auth::Tokens;
use crate::platform::{self, Placement, Platform};
use crate::protocol::*;

/// One `connect`: a platform session plus the bookkeeping the protocol
/// asks the SERVER to keep.
struct Conn {
    platform: Platform,
    /// Idempotency (spec §10): order key -> platform order id. The
    /// platform has no client-order-id, so this table is the guarantee.
    keys: HashMap<String, String>,
    /// Bets not yet reported settled, with the direction we placed.
    open: HashMap<String, Direction>,
}

pub struct Session {
    tokens: Arc<Tokens>,
    header_token: Option<String>,
    /// Set by a successful `hello`; `None` = not greeted yet.
    scopes: Option<Vec<&'static str>>,
    conns: HashMap<String, Conn>,
    /// subscription id -> (connection id, candle task).
    subs: HashMap<String, (String, JoinHandle<()>)>,
    out: mpsc::Sender<String>,
    next_id: u64,
    /// Raised when a candle stream ended by itself (the platform is gone).
    pub lost: Arc<Notify>,
}

fn ok<T: Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|e| RpcError::new(code::UPSTREAM, e.to_string()))
}

fn params<T: DeserializeOwned>(params: &Value) -> Result<T, RpcError> {
    serde_json::from_value(params.clone()).map_err(|e| RpcError::new(code::INVALID_PARAMS, format!("bad params: {e}")))
}

/// Candles are built from ticks, so any window dividing a day works and
/// nothing else does (spec §9.6, `timeframes: null`).
fn check_tf(tf: u32) -> Result<(), RpcError> {
    if tf == 0 || 86_400 % tf != 0 {
        return Err(RpcError::new(code::UNSUPPORTED, format!("timeframe {tf}s does not divide a day")));
    }
    Ok(())
}

/// Forwards one subscription's closed candles until the platform stream
/// ends or the socket's writer is gone. An unsubscribe aborts this task,
/// so the stream ending on its own means the platform gave it up: `lost`
/// is raised, and the socket is closed so the client knows to redial.
async fn push(mut rows: mpsc::Receiver<CandleRow>, subscription: String, out: mpsc::Sender<String>, lost: Arc<Notify>) {
    while let Some(row) = rows.recv().await {
        if out.send(candle_notification(&subscription, &row)).await.is_err() {
            return;
        }
    }
    warn!(%subscription, "the platform ended this candle stream; closing the socket so the client redials");
    lost.notify_one();
}

impl Session {
    pub fn new(tokens: Arc<Tokens>, header_token: Option<String>, out: mpsc::Sender<String>) -> Session {
        Session {
            tokens,
            header_token,
            scopes: None,
            conns: HashMap::new(),
            subs: HashMap::new(),
            out,
            next_id: 0,
            lost: Arc::new(Notify::new()),
        }
    }

    /// One frame in, at most one frame out.
    pub async fn handle(&mut self, text: &str) -> Option<String> {
        let frame: Frame = match serde_json::from_str(text) {
            Ok(f) => f,
            Err(e) => {
                info!(error = %e, "unparseable frame");
                return Some(response(&Value::Null, Err(RpcError::new(code::PARSE, format!("bad json: {e}")))));
            }
        };
        let Some(id) = frame.id else {
            debug!(method = frame.method.as_deref(), "client notification ignored");
            return None; // no id: nothing to answer
        };
        let Some(method) = frame.method else {
            info!(req = %id, "request without a method");
            return Some(response(&id, Err(RpcError::new(code::INVALID_REQUEST, "a request needs a method"))));
        };

        let span = info_span!("rpc", req = %id, %method);
        let started = Instant::now();
        // Called as a function: `Platform::instrument` (a protocol method) would
        // shadow the `tracing::Instrument` trait method.
        let answer = tracing::Instrument::instrument(self.dispatch(&method, &frame.params), span.clone()).await;
        let _entered = span.enter();
        let ms = (started.elapsed().as_secs_f64() * 10_000.0).round() / 10.0; // 0.1 ms resolution
        match &answer {
            Ok(_) => debug!(ms, "ok"),
            Err(e) if e.code == code::UPSTREAM => warn!(ms, code = e.code, reason = %e.message, "platform error"),
            Err(e) => info!(ms, code = e.code, reason = %e.message, "refused"),
        }
        Some(response(&id, answer))
    }

    fn need(&self, scope: &str) -> Result<(), RpcError> {
        match &self.scopes {
            Some(s) if s.contains(&scope) => Ok(()),
            _ => Err(RpcError::new(code::FORBIDDEN, format!("this token lacks the `{scope}` scope"))),
        }
    }

    fn conn(&mut self, id: &str) -> Result<&mut Conn, RpcError> {
        self.conns.get_mut(id).ok_or_else(|| RpcError::new(code::UNKNOWN_CONNECTION, format!("no connection `{id}`")))
    }

    fn fresh(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}{}", self.next_id)
    }

    async fn dispatch(&mut self, method: &str, p: &Value) -> Result<Value, RpcError> {
        if method != "hello" && self.scopes.is_none() {
            return Err(RpcError::new(code::INVALID_REQUEST, "`hello` must be the first request"));
        }
        match method {
            "hello" => {
                let h: HelloParams = params(p)?;
                if h.proto != PROTO {
                    return Err(RpcError::new(
                        code::VERSION,
                        format!("client speaks protocol {}, this server {PROTO}", h.proto),
                    ));
                }
                let token = h.token.as_deref().or(self.header_token.as_deref());
                let scopes =
                    self.tokens.scopes_for(token).ok_or_else(|| RpcError::new(code::UNAUTHORIZED, "no valid token"))?;
                info!(client = %h.client, ?scopes, "hello");
                self.scopes = Some(scopes.clone());
                ok(HelloResult {
                    proto: PROTO,
                    server: env!("CARGO_PKG_NAME"),
                    version: env!("CARGO_PKG_VERSION"),
                    brokers: platform::brokers(),
                    scopes,
                })
            }
            "ping" => ok(Empty {}),
            "connect" => {
                let c: ConnectParams = params(p)?;
                self.need(if c.credentials.is_empty() { scope::MARKET } else { scope::ACCOUNT })?;
                let (platform, account) = Platform::connect(&c.broker, &c.credentials).await?;
                let id = self.fresh("c");
                // Logs the account kind, never the credentials.
                info!(connection = %id, broker = %c.broker, demo_asked = c.demo, engaged = ?account, "connected");
                if c.demo && account != Account::Demo {
                    warn!(connection = %id, engaged = ?account, "demo was asked for but the credentials engaged another account");
                }
                let conn = Conn { platform, keys: HashMap::new(), open: HashMap::new() };
                self.conns.insert(id.clone(), conn);
                ok(ConnectResult {
                    connection: id,
                    profiles: vec!["binary"],
                    capabilities: BINARY_CAPABILITIES,
                    account: Some(account),
                })
            }
            "disconnect" => {
                let c: ConnectionParams = params(p)?;
                let conn = self.conns.remove(&c.connection);
                let conn = conn.ok_or_else(|| {
                    RpcError::new(code::UNKNOWN_CONNECTION, format!("no connection `{}`", c.connection))
                })?;
                self.subs.retain(|_, (cid, task)| {
                    *cid != c.connection || {
                        task.abort();
                        false
                    }
                });
                conn.platform.close().await;
                info!(connection = %c.connection, "disconnected");
                ok(Empty {})
            }
            "instrument" => {
                self.need(scope::MARKET)?;
                let s: SymbolParams = params(p)?;
                self.conn(&s.connection)?.platform.instrument(&s.symbol).await?;
                ok(InstrumentResult { symbol: s.symbol })
            }
            "history" => {
                self.need(scope::MARKET)?;
                let h: CandleParams = params(p)?;
                check_tf(h.tf)?;
                let candles = self.conn(&h.connection)?.platform.history(&h.symbol, h.tf, h.count).await?;
                debug!(symbol = %h.symbol, tf = h.tf, asked = h.count, got = candles.len(), "history");
                ok(HistoryResult { candles })
            }
            "subscribe" => {
                self.need(scope::MARKET)?;
                let s: CandleParams = params(p)?;
                check_tf(s.tf)?;
                let rows = self.conn(&s.connection)?.platform.candles(&s.symbol, s.tf).await?;
                let id = self.fresh("s");
                let task = tokio::spawn(tracing::Instrument::in_current_span(push(
                    rows,
                    id.clone(),
                    self.out.clone(),
                    Arc::clone(&self.lost),
                )));
                info!(subscription = %id, connection = %s.connection, symbol = %s.symbol, tf = s.tf, "subscribed");
                self.subs.insert(id.clone(), (s.connection, task));
                ok(SubscribeResult { subscription: id })
            }
            "unsubscribe" => {
                self.need(scope::MARKET)?;
                let u: UnsubscribeParams = params(p)?;
                if let Some((_, task)) = self.subs.remove(&u.subscription) {
                    task.abort();
                    info!(subscription = %u.subscription, "unsubscribed");
                }
                ok(Empty {})
            }
            "submit" => {
                self.need(scope::TRADE)?;
                let s: SubmitParams = params(p)?;
                let conn = self.conn(&s.connection)?;
                if let Some(id) = conn.keys.get(&s.order.key) {
                    info!(key = %s.order.key, %id, "duplicate submit: answering with the original order");
                    return ok(SubmitResult::accepted(id.clone())); // same key, same order
                }
                if s.order.kind.get("type").and_then(Value::as_str) != Some("binary") {
                    return Err(RpcError::new(code::UNSUPPORTED, "this broker speaks the binary profile only"));
                }
                let kind: BinaryKind = params(&s.order.kind)?;
                if kind.expiry_seconds == 0 {
                    return Err(RpcError::new(code::INVALID_PARAMS, "expiry_seconds must be positive"));
                }
                let order = &s.order;
                match conn.platform.place(&order.instrument, kind.direction, &kind.stake, kind.expiry_seconds).await? {
                    Placement::Accepted(id) => {
                        info!(
                            %id, key = %order.key, symbol = %order.instrument, direction = ?kind.direction,
                            stake = %kind.stake, expiry_s = kind.expiry_seconds, "order placed"
                        );
                        conn.keys.insert(s.order.key, id.clone());
                        conn.open.insert(id.clone(), kind.direction);
                        ok(SubmitResult::accepted(id))
                    }
                    Placement::Rejected(reason) => {
                        info!(key = %order.key, symbol = %order.instrument, %reason, "order rejected by the platform");
                        ok(SubmitResult::rejected(reason))
                    }
                }
            }
            "poll" => {
                self.need(scope::TRADE)?;
                let c: ConnectionParams = params(p)?;
                let conn = self.conn(&c.connection)?;
                let mut events = Vec::new();
                // Only bets the platform reports closed. A bet whose result
                // never arrives stays open: no outcome is ever invented.
                for (id, direction) in conn.open.clone() {
                    if let Some(o) = conn.platform.outcome(&id).await {
                        conn.open.remove(&id);
                        info!(%id, pnl = %o.pnl, entry = %o.entry, exit = %o.exit, "order settled");
                        let settlement = Settlement {
                            direction,
                            stake: o.stake,
                            entry: o.entry,
                            exit: o.exit,
                            pnl: o.pnl,
                            opened_at: o.opened_at,
                            settled_at: o.settled_at,
                        };
                        events.push(Event::Settled { id, settlement });
                    }
                }
                ok(PollResult { events })
            }
            "orders" => {
                self.need(scope::ACCOUNT)?;
                let o: OrdersParams = params(p)?;
                let listed = self.conn(&o.connection)?.platform.orders(o.ids.as_deref()).await;
                let orders = listed
                    .into_iter()
                    .map(|l| OrderState {
                        id: l.id,
                        instrument: l.symbol,
                        direction: l.direction,
                        amount: l.stake,
                        opened_at: l.opened_at,
                        state: if l.outcome.is_some() { "closed" } else { "open" },
                        expires_at: l.outcome.is_none().then_some(l.expires_at),
                        settlement: l.outcome.map(|o| Settlement {
                            direction: l.direction,
                            stake: o.stake,
                            entry: o.entry,
                            exit: o.exit,
                            pnl: o.pnl,
                            opened_at: o.opened_at,
                            settled_at: o.settled_at,
                        }),
                    })
                    .collect();
                ok(OrdersResult { orders })
            }
            "payout" => {
                self.need(scope::MARKET)?;
                let s: SymbolParams = params(p)?;
                let payout = self.conn(&s.connection)?.platform.payout(&s.symbol).await;
                ok(PayoutResult { payout })
            }
            "balance" => {
                self.need(scope::ACCOUNT)?;
                let c: ConnectionParams = params(p)?;
                let balance = self.conn(&c.connection)?.platform.balance().await?;
                ok(BalanceResult { balance })
            }
            "symbols" => {
                self.need(scope::MARKET)?;
                let c: ConnectionParams = params(p)?;
                let symbols = self.conn(&c.connection)?.platform.symbols().await?;
                ok(SymbolsResult { symbols })
            }
            "positions" => {
                self.need(scope::ACCOUNT)?;
                let c: ConnectionParams = params(p)?;
                self.conn(&c.connection)?;
                ok(PositionsResult { positions: Vec::new() })
            }
            other => Err(RpcError::new(code::METHOD_NOT_FOUND, format!("unknown method `{other}`"))),
        }
    }

    /// The socket closed: stop every stream, close every platform session.
    pub async fn close(self) {
        for (_, (_, task)) in self.subs {
            task.abort();
        }
        for (id, conn) in self.conns {
            if !conn.open.is_empty() {
                // Not lost: the bets settle on the platform, and `orders`
                // on a later connection reports them.
                info!(connection = %id, unsettled = conn.open.len(), "closing with bets still open");
            }
            conn.platform.close().await;
            debug!(connection = %id, "platform session released");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn call(s: &mut Session, method: &str, params: Value) -> Value {
        let frame = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
        serde_json::from_str(&s.handle(&frame).await.unwrap()).unwrap()
    }

    fn session(tokens: Tokens) -> Session {
        Session::new(Arc::new(tokens), None, mpsc::channel(1).0)
    }

    #[tokio::test]
    async fn a_stream_that_ends_by_itself_raises_lost() {
        let (rows_tx, rows) = mpsc::channel(4);
        let (out, mut frames) = mpsc::channel(4);
        let lost = Arc::new(Notify::new());
        rows_tx.send([60.0, 1.0, 2.0, 0.5, 1.5, 0.0]).await.unwrap();
        drop(rows_tx); // the platform task gave the stream up
        push(rows, "s1".into(), out, Arc::clone(&lost)).await;
        assert!(frames.recv().await.unwrap().contains(r#""subscription":"s1""#), "the candle still went out");
        tokio::time::timeout(std::time::Duration::from_secs(1), lost.notified()).await.expect("lost is raised");
    }

    #[tokio::test]
    async fn hello_first_then_the_broker_list() {
        let mut s = session(Tokens::open());
        assert_eq!(call(&mut s, "ping", json!({})).await["error"]["code"], code::INVALID_REQUEST);
        assert_eq!(call(&mut s, "hello", json!({"proto": 2, "client": "t"})).await["error"]["code"], code::VERSION);
        let hello = call(&mut s, "hello", json!({"proto": 1, "client": "t"})).await;
        assert_eq!(hello["result"]["brokers"][0]["id"], "pocket");
        assert_eq!(hello["result"]["brokers"][0]["profiles"], json!(["binary"]));
        assert_eq!(hello["result"]["scopes"].as_array().unwrap().len(), 3);
        assert_eq!(call(&mut s, "ping", json!({})).await["result"], json!({}));
    }

    #[tokio::test]
    async fn errors_carry_the_spec_codes() {
        let mut s = session(Tokens::from_specs(&["ro:market:read".into()]).unwrap());
        assert_eq!(call(&mut s, "hello", json!({"proto": 1})).await["error"]["code"], code::UNAUTHORIZED);
        assert_eq!(
            call(&mut s, "hello", json!({"proto": 1, "token": "ro"})).await["result"]["scopes"],
            json!(["market:read"])
        );
        let creds = json!({"broker": "pocket", "credentials": {"session": "x"}});
        assert_eq!(call(&mut s, "connect", creds).await["error"]["code"], code::FORBIDDEN);
        assert_eq!(call(&mut s, "connect", json!({"broker": "nope"})).await["error"]["code"], code::UNKNOWN_BROKER);
        // Pocket Option has no public feed: a public connect is refused.
        assert_eq!(call(&mut s, "connect", json!({"broker": "pocket"})).await["error"]["code"], code::REFUSED);
        let hist = json!({"connection": "c9", "symbol": "X", "tf": 60, "count": 1});
        assert_eq!(call(&mut s, "history", hist).await["error"]["code"], code::UNKNOWN_CONNECTION);
        let bad_tf = json!({"connection": "c9", "symbol": "X", "tf": 7});
        assert_eq!(call(&mut s, "subscribe", bad_tf).await["error"]["code"], code::UNSUPPORTED);
        assert_eq!(call(&mut s, "history", json!({})).await["error"]["code"], code::INVALID_PARAMS);
        assert_eq!(call(&mut s, "fly", json!({})).await["error"]["code"], code::METHOD_NOT_FOUND);
        assert_eq!(
            call(&mut s, "disconnect", json!({"connection": "c9"})).await["error"]["code"],
            code::UNKNOWN_CONNECTION
        );
        let parse: Value = serde_json::from_str(&s.handle("{nope").await.unwrap()).unwrap();
        assert_eq!(parse["error"]["code"], code::PARSE);
    }
}
