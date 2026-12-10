//! The Chipa Venue Protocol, version 1: the wire types this server reads
//! and writes. Written from the spec on purpose, with no Chipa crate,
//! so this file shows everything a server in any language must produce.
//!
//! Every type derives `ToSchema`: the OpenAPI document at `/openapi.json`
//! is generated from these same structs, so the docs cannot drift from
//! what the server actually sends.
//!
//! Two rules shape every type here:
//! - **Parse leniently.** Unknown fields are ignored (serde's default), so
//!   a newer client with extra fields still talks to this server.
//! - **Money is a decimal string** (`"12.50"`), never a float: the engine's
//!   arithmetic is exact. Candle prices are the one place floats are fine.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;

/// The protocol version both ends must agree on in `hello`.
pub const PROTO: u64 = 1;

/// Error codes (spec §11). The client reads `REFUSED`, `UNSUPPORTED`,
/// `INVALID_PARAMS` and the auth family as *answers* (retrying is
/// pointless), and the rest as *path failures* (a `submit` that ends in
/// one is unknown and is never resubmitted blind).
pub mod code {
    pub const PARSE: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const UNAUTHORIZED: i64 = 1000;
    pub const FORBIDDEN: i64 = 1001;
    pub const UNKNOWN_BROKER: i64 = 1002;
    pub const UNKNOWN_CONNECTION: i64 = 1003;
    pub const REFUSED: i64 = 1004;
    pub const UPSTREAM: i64 = 1005;
    pub const UNSUPPORTED: i64 = 1006;
    pub const VERSION: i64 = 1007;
}

/// Token scopes (spec §5). Each method needs one; `hello`, `ping` and
/// `disconnect` need none.
pub mod scope {
    pub const MARKET: &str = "market:read";
    pub const ACCOUNT: &str = "account:read";
    pub const TRADE: &str = "trade";
    pub const ALL: [&str; 3] = [MARKET, ACCOUNT, TRADE];
}

/// A JSON-RPC error: `{"code": 1004, "message": "..."}`. Codes: -32700
/// parse, -32600 invalid request (or anything before `hello`), -32601
/// unknown method, -32602 bad params, 1000 unauthorized, 1001 forbidden,
/// 1002 unknown broker, 1003 unknown connection, 1004 refused, 1005
/// upstream, 1006 unsupported, 1007 version.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct RpcError {
    pub code: i64,
    /// For humans; quotes the platform's own text where there is one.
    pub message: String,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> RpcError {
        RpcError { code, message: message.into() }
    }
}

/// A request from the client: `{"jsonrpc":"2.0","id":7,"method":"history","params":{..}}`.
/// The server answers every request with an `id` exactly once, echoing
/// the `id`, with `result` or `error`.
#[derive(Deserialize, ToSchema)]
pub struct Frame {
    /// A positive integer, unique per connection. No `id` = a client
    /// notification, which this server ignores.
    #[serde(default)]
    #[schema(value_type = Option<u64>)]
    pub id: Option<Value>,
    #[serde(default)]
    pub method: Option<String>,
    /// Always an object; its shape is the method's `*Params` schema.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub params: Value,
}

/// The answer to one request: `result` or `error`, never both.
pub fn response(id: &Value, answer: Result<Value, RpcError>) -> String {
    match answer {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    }
    .to_string()
}

/// `[time_s, open, high, low, close, volume]`, `time_s` the window START.
pub type CandleRow = [f64; 6];

/// The only push in protocol 1: `{"jsonrpc":"2.0","method":"candle","params":{..}}`,
/// no `id`. One per CLOSED window per subscription, in increasing time,
/// never before `time_s + tf` has passed.
#[derive(Serialize, ToSchema)]
pub struct CandleNotification {
    /// Always `"2.0"`.
    pub jsonrpc: &'static str,
    /// Always `"candle"`.
    pub method: &'static str,
    pub params: CandleEvent,
}

#[derive(Serialize, ToSchema)]
pub struct CandleEvent {
    pub subscription: String,
    /// `[time_s, open, high, low, close, volume]`; `time_s` is the window start.
    #[schema(value_type = Vec<f64>)]
    pub candle: CandleRow,
}

pub fn candle_notification(subscription: &str, candle: &CandleRow) -> String {
    let event = CandleEvent { subscription: subscription.to_string(), candle: *candle };
    json!(CandleNotification { jsonrpc: "2.0", method: "candle", params: event }).to_string()
}

// ---------------------------------------------------------------- params

/// `hello` params. Must be the first request on a socket.
#[derive(Deserialize, ToSchema)]
pub struct HelloParams {
    /// The client's protocol version: `1`.
    pub proto: u64,
    /// `name/version`, for the server's log.
    #[serde(default)]
    pub client: String,
    /// The bearer token, for clients that cannot set an `Authorization` header.
    #[serde(default)]
    pub token: Option<String>,
}

/// Platform credentials. Deliberately no `Debug`: nothing can print them
/// by accident. They live in memory for the life of the connection only.
#[derive(Default, Deserialize, ToSchema)]
pub struct Credentials {
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default)]
    pub passphrase: Option<String>,
    /// A browser session string; for Pocket Option, the SSID.
    #[serde(default)]
    pub session: Option<String>,
}

impl Credentials {
    /// "Absent or empty = public data only" (spec §7.3).
    pub fn is_empty(&self) -> bool {
        [&self.key, &self.secret, &self.passphrase, &self.session]
            .iter()
            .all(|f| f.as_deref().is_none_or(str::is_empty))
    }
}

/// `connect` params: open a platform session.
#[derive(Deserialize, ToSchema)]
pub struct ConnectParams {
    /// A broker id from `hello` (`pocket`).
    pub broker: String,
    #[serde(default)]
    pub credentials: Credentials,
    /// Ask for play money. The answer's `account` says what was engaged.
    #[serde(default)]
    pub demo: bool,
}

/// `disconnect`, `poll`, `balance`, `positions` params.
#[derive(Deserialize, ToSchema)]
pub struct ConnectionParams {
    pub connection: String,
}

/// `instrument` and `payout` params.
#[derive(Deserialize, ToSchema)]
pub struct SymbolParams {
    pub connection: String,
    /// Platform-native spelling, e.g. `EURUSD_otc`.
    pub symbol: String,
}

/// `history` and `subscribe` params (`subscribe` has no `count`).
#[derive(Deserialize, ToSchema)]
pub struct CandleParams {
    pub connection: String,
    pub symbol: String,
    /// Timeframe in seconds; must divide a day.
    pub tf: u32,
    /// `history`: the last `count` CLOSED candles.
    #[serde(default)]
    pub count: usize,
}

/// `unsubscribe` params. Unknown ids are not an error.
#[derive(Deserialize, ToSchema)]
pub struct UnsubscribeParams {
    pub subscription: String,
}

/// `submit` params.
#[derive(Deserialize, ToSchema)]
pub struct SubmitParams {
    pub connection: String,
    pub order: Order,
}

#[derive(Deserialize, ToSchema)]
pub struct Order {
    /// Idempotency key, 16 lowercase hex digits: the same key is the same order.
    pub key: String,
    pub instrument: String,
    /// Kept raw: a `market` kind must answer `1006 UNSUPPORTED`, not a
    /// parse error, so the `type` tag is read before the body.
    #[schema(value_type = BinaryKind)]
    pub kind: Value,
}

/// `order.kind` for the binary profile.
#[derive(Deserialize, ToSchema)]
#[allow(dead_code)] // `type` and `expiry_candles` are read for the schema, not used
pub struct BinaryKind {
    /// Always `"binary"` on this server.
    #[serde(rename = "type")]
    pub kind: String,
    pub direction: Direction,
    /// Decimal string.
    pub stake: String,
    /// What the unit was backtested in.
    #[serde(default)]
    pub expiry_candles: u32,
    /// What platforms trade in; this server uses it.
    pub expiry_seconds: u32,
}

/// `up` = call, `down` = put.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Up,
    Down,
}

// --------------------------------------------------------------- results

/// An empty object: the result of `ping`, `disconnect`, `unsubscribe`.
#[derive(Serialize, ToSchema)]
pub struct Empty {}

/// `hello` result.
#[derive(Serialize, ToSchema)]
pub struct HelloResult {
    pub proto: u64,
    pub server: &'static str,
    pub version: &'static str,
    pub brokers: Vec<BrokerInfo>,
    /// What this session's token carries.
    pub scopes: Vec<&'static str>,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct BrokerInfo {
    /// What `connect.broker` names.
    pub id: &'static str,
    pub name: &'static str,
    /// `binary` and/or `margin`.
    pub profiles: Vec<&'static str>,
    /// `none`, `key_secret` and/or `session`.
    pub auth: Vec<&'static str>,
    /// `null` = any window that divides a day; otherwise the exact
    /// timeframes (in seconds) the platform serves.
    pub timeframes: Option<Vec<u32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<&'static str>,
    /// The most assets one account streams at the same time. Timeframes
    /// do not count: every timeframe of an asset is built from the same
    /// platform stream. Absent = no limit this server knows of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_assets: Option<u32>,
}

/// What `connect` ENGAGED: never what was asked. `unknown` is treated by
/// the engine like `real`, so a server that cannot tell says `unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Account {
    Demo,
    Real,
    #[allow(dead_code)] // for platforms that cannot tell demo from real
    Unknown,
}

#[derive(Serialize, ToSchema)]
pub struct Capabilities {
    pub binary: bool,
    pub spot: bool,
    pub margin: bool,
    pub server_side_stops: bool,
    pub partial_close: bool,
    /// The optional `orders` method is served: a restarted run can ask
    /// what became of the bets it left open.
    pub orders: bool,
}

/// A binary-options connection: bets only, no positions or stops.
pub const BINARY_CAPABILITIES: Capabilities = Capabilities {
    binary: true,
    spot: false,
    margin: false,
    server_side_stops: false,
    partial_close: false,
    orders: true,
};

/// `orders` params. With `ids`: those orders, each open or closed; one
/// the platform no longer knows is left out. Without: every bet open on
/// the account right now, whoever placed it.
#[derive(Deserialize, ToSchema)]
pub struct OrdersParams {
    pub connection: String,
    #[serde(default)]
    pub ids: Option<Vec<String>>,
}

#[derive(Serialize, ToSchema)]
pub struct OrdersResult {
    pub orders: Vec<OrderState>,
}

/// One bet as the platform has it now. `state` is `open` (with
/// `expires_at`) or `closed` (with `settlement`).
#[derive(Serialize, ToSchema)]
pub struct OrderState {
    pub id: String,
    pub instrument: String,
    pub direction: Direction,
    /// The stake.
    pub amount: String,
    pub opened_at: i64,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settlement: Option<Settlement>,
}

/// `connect` result.
#[derive(Serialize, ToSchema)]
pub struct ConnectResult {
    /// The handle every later call names.
    pub connection: String,
    /// `["binary"]`: the engine refuses a unit whose target does not match.
    pub profiles: Vec<&'static str>,
    pub capabilities: Capabilities,
    /// Absent when no credentials came; such a connection cannot submit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
}

/// `instrument` result. Absent fields mean "unconstrained".
#[derive(Serialize, ToSchema)]
pub struct InstrumentResult {
    pub symbol: String,
}

/// `history` result: CLOSED candles only, oldest first; short is honest.
#[derive(Serialize, ToSchema)]
pub struct HistoryResult {
    #[schema(value_type = Vec<Vec<f64>>)]
    pub candles: Vec<CandleRow>,
}

/// `subscribe` result: the id every `candle` push for this stream carries.
#[derive(Serialize, ToSchema)]
pub struct SubscribeResult {
    pub subscription: String,
}

/// `submit` result: `{"accepted": true, "id": ..}` or
/// `{"accepted": false, "reason": ..}`. A platform's "no" is an answer
/// like this, never an error.
#[derive(Debug, PartialEq, Serialize, ToSchema)]
pub struct SubmitResult {
    pub accepted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl SubmitResult {
    pub fn accepted(id: String) -> SubmitResult {
        SubmitResult { accepted: true, id: Some(id), reason: None }
    }
    pub fn rejected(reason: String) -> SubmitResult {
        SubmitResult { accepted: false, id: None, reason: Some(reason) }
    }
}

/// `poll` result: everything since the last poll, each event once.
#[derive(Serialize, ToSchema)]
pub struct PollResult {
    pub events: Vec<Event>,
}

/// A `poll` event. The binary profile only ever produces `settled`.
#[derive(Debug, Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Event {
    Settled { id: String, settlement: Settlement },
}

#[derive(Debug, Serialize, ToSchema)]
pub struct Settlement {
    pub direction: Direction,
    pub stake: String,
    pub entry: String,
    pub exit: String,
    /// Signed: positive won, negative lost, zero refunded.
    pub pnl: String,
    pub opened_at: i64,
    pub settled_at: i64,
}

/// `payout` result: `"0.92"` = a win pays 92 % of the stake; `null` when
/// the platform cannot say (the engine then uses its configured value).
#[derive(Serialize, ToSchema)]
pub struct PayoutResult {
    pub payout: Option<String>,
}

/// One tradable symbol of `symbols`, as a picker shows it.
#[derive(Serialize, ToSchema, Debug, Clone, PartialEq)]
pub struct SymbolRow {
    /// Exactly what `subscribe` and `submit` take (`EURUSD_otc`).
    pub symbol: String,
    /// A name for people (`EUR/USD OTC`).
    pub name: String,
    /// `otc`, `forex`, `crypto`, `stock`, `commodity` or `index`.
    pub kind: &'static str,
    /// What a win pays: `"0.92"` = 92 % of the stake.
    pub payout: String,
    /// Whether the platform takes trades on it right now.
    pub open: bool,
}

/// `symbols` result: everything the platform lists, open ones first and
/// the best payouts first among those.
#[derive(Serialize, ToSchema)]
pub struct SymbolsResult {
    pub symbols: Vec<SymbolRow>,
}

/// `balance` result: the FREE balance, a decimal string.
#[derive(Serialize, ToSchema)]
pub struct BalanceResult {
    pub balance: String,
}

/// `positions` result: always `[]` on a binary broker (bets, not positions).
#[derive(Serialize, ToSchema)]
pub struct PositionsResult {
    #[schema(value_type = Vec<Object>)]
    pub positions: Vec<Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // The examples below are copied from docs/reference/venue-protocol.md.

    #[test]
    fn requests_from_the_spec_parse() {
        let hello: Frame = serde_json::from_str(
            r#"{"jsonrpc":"2.0","id":1,"method":"hello","params":{"proto":1,"client":"chipa-engine/0.1.0"}}"#,
        )
        .unwrap();
        let p: HelloParams = serde_json::from_value(hello.params).unwrap();
        assert_eq!((p.proto, p.client.as_str(), p.token), (1, "chipa-engine/0.1.0", None));

        let c: ConnectParams = serde_json::from_str(
            r#"{"broker":"ccxt:bybit","credentials":{"key":"k","secret":"s"},"demo":true,"extra":1}"#,
        )
        .unwrap();
        assert!(c.demo && !c.credentials.is_empty() && c.broker == "ccxt:bybit");
        let empty: ConnectParams = serde_json::from_str(r#"{"broker":"pocket","credentials":{"session":""}}"#).unwrap();
        assert!(empty.credentials.is_empty() && !empty.demo);

        let s: SubmitParams = serde_json::from_str(
            r#"{"connection":"c1","order":{"key":"00000000c0ffee00","instrument":"EURUSD_otc",
                "kind":{"type":"binary","direction":"up","stake":"10","expiry_candles":1,"expiry_seconds":60}}}"#,
        )
        .unwrap();
        let k: BinaryKind = serde_json::from_value(s.order.kind).unwrap();
        assert_eq!((k.direction, k.stake.as_str(), k.expiry_seconds), (Direction::Up, "10", 60));
    }

    #[test]
    fn results_match_the_spec_shapes() {
        let ok = serde_json::to_value(SubmitResult::accepted("229".into())).unwrap();
        assert_eq!(ok, json!({"accepted": true, "id": "229"}));
        let no = serde_json::to_value(SubmitResult::rejected("InsufficientFunds".into())).unwrap();
        assert_eq!(no, json!({"accepted": false, "reason": "InsufficientFunds"}));

        let settled = Event::Settled {
            id: "d-77".into(),
            settlement: Settlement {
                direction: Direction::Up,
                stake: "10".into(),
                entry: "1.08512".into(),
                exit: "1.08530".into(),
                pnl: "9.2".into(),
                opened_at: 1700000220,
                settled_at: 1700000280,
            },
        };
        assert_eq!(
            serde_json::to_value(PollResult { events: vec![settled] }).unwrap(),
            json!({"events":[{"type":"settled","id":"d-77","settlement":{"direction":"up","stake":"10",
                   "entry":"1.08512","exit":"1.08530","pnl":"9.2","opened_at":1700000220,"settled_at":1700000280}}]})
        );

        let public = ConnectResult {
            connection: "c1".into(),
            profiles: vec!["binary"],
            capabilities: BINARY_CAPABILITIES,
            account: None,
        };
        let v = serde_json::to_value(public).unwrap();
        assert!(v.get("account").is_none(), "no credentials, no `account`");
        assert_eq!(v["capabilities"]["binary"], true);
        assert_eq!(serde_json::to_value(PayoutResult { payout: None }).unwrap(), json!({"payout": null}));
    }

    #[test]
    fn frames_are_jsonrpc() {
        let e: Value = serde_json::from_str(&response(&json!(7), Err(RpcError::new(code::REFUSED, "no")))).unwrap();
        assert_eq!(e, json!({"jsonrpc":"2.0","id":7,"error":{"code":1004,"message":"no"}}));
        let n: Value =
            serde_json::from_str(&candle_notification("s1", &[1700000220.0, 1.0, 2.0, 0.5, 1.5, 0.0])).unwrap();
        assert_eq!(
            n,
            json!({"jsonrpc":"2.0","method":"candle","params":{"subscription":"s1","candle":[1700000220.0,1.0,2.0,0.5,1.5,0.0]}})
        );
        assert!(n.get("id").is_none(), "a notification has no id");
    }
}
