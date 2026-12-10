//! HTTP: one listener for the protocol and its documentation.
//!
//! - `GET /v1`: the WebSocket upgrade; the Chipa Venue Protocol runs on it.
//! - `GET /openapi.json`: an OpenAPI document generated from `protocol.rs`.
//! - `GET /docs`: the same document in a Scalar UI.
//! - `GET /health`: `{"ok": true, "brokers": [...]}`.
//!
//! OpenAPI cannot describe JSON-RPC over a WebSocket natively. It is still
//! worth shipping: `components.schemas` holds a schema for every message,
//! generated from the types the server uses, and `/v1`'s description maps
//! each method to its schemas. Someone writing a client starts there.
//!
//! **Logging.** Each socket runs inside a `socket{sid, peer}` span, so every
//! line it produces (and every line its requests produce) names the
//! client. A socket logs once when it opens and once when it closes, with
//! the reason it closed.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{Extensions, HeaderMap};
use axum::response::Response;
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tracing::{Instrument, debug, info, info_span, trace, warn};
use utoipa::{OpenApi, ToSchema};
use utoipa_scalar::{Scalar, Servable};

use crate::auth::{Tokens, bearer};
use crate::platform;
use crate::protocol::*;
use crate::session::Session;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "binary-venue",
        description = "A Chipa Venue Protocol server (protocol 1, binary profile) for binary-options platforms.

The protocol is JSON-RPC 2.0 over the WebSocket at `/v1`; see that path for the methods.

**Authentication.** A token authenticates the client to this server: send it as `Authorization: Bearer <token>` \
on the upgrade, or as `hello.token`. Each token carries scopes: `market:read` (public `connect`, `instrument`, \
`history`, `subscribe`, `unsubscribe`, `payout`, `symbols`), `account:read` (`connect` with credentials, `balance`, \
`positions`) and `trade` (`submit`, `poll`). `hello`, `ping` and `disconnect` need none. A bad token is `1000`, \
a missing scope `1001`. A server started with `--no-auth` (loopback only) grants every scope.

**Credentials are not tokens.** Platform credentials (`connect.credentials.session`, the Pocket Option SSID) \
authenticate this server to the platform. They travel once, inside `connect`, and are never logged or stored."
    ),
    paths(ws_upgrade, health),
    components(schemas(
        Frame,
        RpcError,
        CandleNotification,
        CandleEvent,
        HelloParams,
        HelloResult,
        BrokerInfo,
        Empty,
        ConnectParams,
        Credentials,
        ConnectResult,
        Capabilities,
        Account,
        ConnectionParams,
        SymbolParams,
        InstrumentResult,
        CandleParams,
        HistoryResult,
        SubscribeResult,
        UnsubscribeParams,
        SubmitParams,
        Order,
        BinaryKind,
        Direction,
        SubmitResult,
        PollResult,
        Event,
        Settlement,
        OrdersParams,
        OrdersResult,
        OrderState,
        PayoutResult,
        BalanceResult,
        PositionsResult,
        SymbolsResult,
        SymbolRow,
    ))
)]
struct ApiDoc;

/// The Chipa Venue Protocol (WebSocket upgrade)
///
/// `GET /v1` with `Upgrade: websocket` switches to a WebSocket; every frame is then one JSON-RPC 2.0
/// object ([Frame](#/components/schemas/Frame)). Each request gets exactly one answer, `result` or
/// `error` ([RpcError](#/components/schemas/RpcError)), with its `id` echoed. `hello` must come first;
/// anything before it is `-32600`.
///
/// | Method | Params | Result | Scope | Errors |
/// |---|---|---|---|---|
/// | `hello` | [HelloParams](#/components/schemas/HelloParams) | [HelloResult](#/components/schemas/HelloResult) | none | 1000, 1007 |
/// | `ping` | `{}` | [Empty](#/components/schemas/Empty) | none | |
/// | `connect` | [ConnectParams](#/components/schemas/ConnectParams) | [ConnectResult](#/components/schemas/ConnectResult) | market:read, or account:read with credentials | 1001, 1002, 1004, 1005 |
/// | `disconnect` | [ConnectionParams](#/components/schemas/ConnectionParams) | [Empty](#/components/schemas/Empty) | none | 1003 |
/// | `instrument` | [SymbolParams](#/components/schemas/SymbolParams) | [InstrumentResult](#/components/schemas/InstrumentResult) | market:read | 1003, 1004, 1005 |
/// | `history` | [CandleParams](#/components/schemas/CandleParams) | [HistoryResult](#/components/schemas/HistoryResult) | market:read | 1003, 1004, 1005, 1006 |
/// | `subscribe` | [CandleParams](#/components/schemas/CandleParams) (no `count`) | [SubscribeResult](#/components/schemas/SubscribeResult), then `candle` pushes | market:read | 1003, 1004, 1005, 1006 |
/// | `unsubscribe` | [UnsubscribeParams](#/components/schemas/UnsubscribeParams) | [Empty](#/components/schemas/Empty) | market:read | |
/// | `submit` | [SubmitParams](#/components/schemas/SubmitParams) | [SubmitResult](#/components/schemas/SubmitResult) | trade | 1003, 1005, 1006 |
/// | `poll` | [ConnectionParams](#/components/schemas/ConnectionParams) | [PollResult](#/components/schemas/PollResult) | trade | 1003 |
/// | `orders` (optional; capability `orders`) | [OrdersParams](#/components/schemas/OrdersParams) | [OrdersResult](#/components/schemas/OrdersResult) | account:read | 1003 |
/// | `payout` | [SymbolParams](#/components/schemas/SymbolParams) | [PayoutResult](#/components/schemas/PayoutResult) | market:read | 1003 |
/// | `balance` | [ConnectionParams](#/components/schemas/ConnectionParams) | [BalanceResult](#/components/schemas/BalanceResult) | account:read | 1003, 1005 |
/// | `symbols` | [ConnectionParams](#/components/schemas/ConnectionParams) | [SymbolsResult](#/components/schemas/SymbolsResult) | market:read | 1003, 1005 |
/// | `positions` | [ConnectionParams](#/components/schemas/ConnectionParams) | [PositionsResult](#/components/schemas/PositionsResult) | account:read | 1003 |
///
/// Every method can also answer `-32602` (bad params) and `1001` (scope missing).
///
/// **Push.** After `subscribe`, the server sends one [CandleNotification](#/components/schemas/CandleNotification)
/// per CLOSED window, in increasing time, never before the window has ended. It has no `id`.
///
/// **Orders.** A platform's refusal is a result (`accepted: false`), not an error. The same order `key`
/// returns the same `id` and places nothing new. Each `settled` event is delivered by `poll` once.
#[utoipa::path(
    get,
    path = "/v1",
    responses(
        (status = 101, description = "Switching Protocols: the socket now speaks JSON-RPC 2.0"),
        (status = 400, description = "Not a WebSocket upgrade request"),
    )
)]
async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
    extensions: Extensions,
) -> Response {
    let token = bearer(headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()));
    let peer = extensions.get::<ConnectInfo<SocketAddr>>().map(|ConnectInfo(addr)| *addr);
    let socket_id = NEXT_SOCKET.fetch_add(1, Ordering::Relaxed);
    let span = info_span!("socket", sid = socket_id, peer = peer.map(tracing::field::display));
    ws.on_upgrade(move |socket| serve(socket, state, token).instrument(span))
}

#[derive(Serialize, ToSchema)]
struct Health {
    ok: bool,
    /// The broker ids `connect` accepts.
    brokers: Vec<&'static str>,
}

/// Liveness and the broker list
#[utoipa::path(get, path = "/health", responses((status = 200, body = Health)))]
async fn health() -> Json<Health> {
    Json(Health { ok: true, brokers: platform::brokers().iter().map(|b| b.id).collect() })
}

/// What every route shares.
#[derive(Clone)]
pub struct AppState {
    tokens: Arc<Tokens>,
    shutdown: Shutdown,
}

impl AppState {
    pub fn new(tokens: Arc<Tokens>, shutdown: Shutdown) -> AppState {
        AppState { tokens, shutdown }
    }
}

/// The routes. Pair it with
/// `into_make_service_with_connect_info::<SocketAddr>()` so the logs carry
/// each client's address.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/v1", get(ws_upgrade))
        .route("/health", get(health))
        .route("/openapi.json", get(|| async { Json(ApiDoc::openapi()) }))
        .with_state(state)
        .merge(Scalar::with_url("/docs", ApiDoc::openapi()))
}

// ------------------------------------------------------------- shutdown

/// The sockets' side of a graceful shutdown. Each open socket holds a
/// clone: it watches `signal`, and its `_alive` sender tells
/// [`ShutdownTrigger::drain`] when the last socket has finished closing.
#[derive(Clone)]
pub struct Shutdown {
    signal: watch::Receiver<bool>,
    _alive: mpsc::Sender<()>,
}

/// `main`'s side of a graceful shutdown.
pub struct ShutdownTrigger {
    signal: watch::Sender<bool>,
    alive: mpsc::Receiver<()>,
}

pub fn shutdown_channel() -> (ShutdownTrigger, Shutdown) {
    let (signal_tx, signal_rx) = watch::channel(false);
    let (alive_tx, alive_rx) = mpsc::channel(1);
    (ShutdownTrigger { signal: signal_tx, alive: alive_rx }, Shutdown { signal: signal_rx, _alive: alive_tx })
}

impl ShutdownTrigger {
    /// A future that waits for `signal`, then tells every open socket to
    /// close. Give it to `axum::serve(..).with_graceful_shutdown`: the
    /// sockets must be told first, because axum does not track upgraded
    /// connections and would otherwise return with them still open.
    pub fn on(&self, signal: impl Future<Output = ()> + Send + 'static) -> impl Future<Output = ()> + Send + 'static {
        let tx = self.signal.clone();
        async move {
            signal.await;
            let _ = tx.send(true);
        }
    }

    /// Tells every open socket to close (if not told already), then waits
    /// at most `grace` for them to release their platform sessions.
    /// `Shutdown` clones held elsewhere (the router's state) must be
    /// dropped first, which returning from `axum::serve` does.
    pub async fn drain(mut self, grace: Duration) {
        let _ = self.signal.send(true);
        if tokio::time::timeout(grace, self.alive.recv()).await.is_err() {
            warn!(grace_s = grace.as_secs(), "some sockets did not close in time; exiting anyway");
        }
    }
}

// ---------------------------------------------------------- the socket

/// How often a connected client is pinged.
const PING_EVERY: Duration = Duration::from_secs(30);
/// A client silent for this long (three pings unanswered) has left.
const CLIENT_SILENT: Duration = Duration::from_secs(95);
/// Frames waiting for the socket writer. A client that stops reading
/// eventually blocks its own session, never anyone else's.
const OUTGOING_BUFFER: usize = 256;

/// Numbers sockets for the logs: `socket{sid=7 peer=127.0.0.1:52110}`.
static NEXT_SOCKET: AtomicU64 = AtomicU64::new(1);

/// One socket, from upgrade to close.
///
/// A writer task drains `out`, so answers and candle pushes interleave
/// without sharing the socket; the reader below dispatches requests in
/// order. The loop ends when the client closes, goes silent, a candle
/// stream is lost, or the server shuts down; every path ends in
/// [`Session::close`], which releases the platform sessions.
async fn serve(socket: WebSocket, state: AppState, header_token: Option<String>) {
    let AppState { tokens, shutdown } = state;
    let mut stop = shutdown.signal.clone();
    let opened = Instant::now();
    info!("client connected");

    let (mut sink, mut stream) = socket.split();
    let (out, mut outgoing) = mpsc::channel::<String>(OUTGOING_BUFFER);
    let (ping, mut pings) = mpsc::channel::<()>(1);
    let writer = tokio::spawn(
        async move {
            loop {
                let message = tokio::select! {
                    frame = outgoing.recv() => match frame {
                        Some(frame) => Message::Text(frame.into()),
                        None => break,
                    },
                    Some(()) = pings.recv() => Message::Ping(Vec::new().into()),
                };
                if let Err(e) = sink.send(message).await {
                    debug!(error = %e, "socket write failed; writer stopping");
                    break;
                }
            }
        }
        .in_current_span(),
    );

    let mut session = Session::new(tokens, header_token, out.clone());
    let lost = Arc::clone(&session.lost);
    // Keep-alive: a WebSocket ping every `PING_EVERY`, which every client
    // library answers by itself. A client that has sent nothing at all
    // (no frame, no pong) for `CLIENT_SILENT` is gone without saying so:
    // its socket is closed, so its streams and its place on the trading
    // account are given back instead of held for a peer that left.
    let mut tick = tokio::time::interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut heard = Instant::now();

    let reason = loop {
        let msg = tokio::select! {
            _ = stop.changed() => break "server shutting down",
            // A candle stream the platform gave up: a silent socket would
            // leave the client waiting, a closed one makes it redial.
            _ = lost.notified() => break "a candle stream lost its platform feed",
            _ = tick.tick() => {
                if heard.elapsed() >= CLIENT_SILENT {
                    break "client silent for too long";
                }
                trace!("ping");
                let _ = ping.try_send(());
                continue;
            }
            msg = stream.next() => match msg {
                Some(Ok(msg)) => msg,
                Some(Err(e)) => {
                    debug!(error = %e, "socket read failed");
                    break "socket error";
                }
                None => break "client went away",
            },
        };
        heard = Instant::now();
        let text = match msg {
            Message::Text(t) => t.to_string(),
            // Tolerated, as the spec asks: decoded as UTF-8 JSON.
            Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
            Message::Close(_) => break "client closed the socket",
            _ => continue, // pong (or ping, answered by axum): only proves the client is alive
        };
        if let Some(reply) = session.handle(&text).await
            && out.send(reply).await.is_err()
        {
            break "socket writer stopped";
        }
    };

    session.close().await;
    drop(out);
    let _ = writer.await;
    info!(reason, duration_s = opened.elapsed().as_secs(), "client disconnected");
    drop(shutdown); // last: tells `drain` this socket is done
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn get(path: &str) -> (StatusCode, Vec<u8>) {
        let (_trigger, shutdown) = shutdown_channel();
        let app = router(AppState::new(Arc::new(Tokens::open()), shutdown));
        let res = app.oneshot(Request::get(path).body(Body::empty()).unwrap()).await.unwrap();
        (res.status(), res.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    #[tokio::test]
    async fn openapi_documents_every_message() {
        let (status, body) = get("/openapi.json").await;
        assert_eq!(status, StatusCode::OK);
        let doc: serde_json::Value = serde_json::from_slice(&body).unwrap();
        for name in [
            "Frame",
            "RpcError",
            "HelloParams",
            "ConnectResult",
            "SubmitParams",
            "SubmitResult",
            "PollResult",
            "CandleNotification",
        ] {
            assert!(doc["components"]["schemas"][name].is_object(), "schema {name} missing");
        }
        assert!(doc["paths"]["/v1"]["get"]["description"].as_str().unwrap().contains("`submit`"));
    }

    /// The API contract is `docs/openapi.json`, committed to the repository.
    /// Any change to a wire type, a method or the docs text changes the
    /// generated document, and this test fails until the snapshot is
    /// regenerated on purpose:
    ///
    /// ```text
    /// UPDATE_OPENAPI=1 cargo test openapi_matches_the_committed_contract
    /// ```
    ///
    /// The regenerated file then shows up in the pull request's diff, where
    /// reviewers check it against the Venue Protocol spec.
    #[test]
    fn openapi_matches_the_committed_contract() {
        let live = serde_json::to_string_pretty(&ApiDoc::openapi()).unwrap() + "\n";
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/openapi.json");
        if std::env::var_os("UPDATE_OPENAPI").is_some() {
            std::fs::write(path, &live).unwrap();
            return;
        }
        let committed = std::fs::read_to_string(path).unwrap_or_default().replace("\r\n", "\n");
        assert!(
            committed == live,
            "the generated OpenAPI document differs from docs/openapi.json.\n\
             If the API change is intended and follows the Venue Protocol spec, run\n\
             `UPDATE_OPENAPI=1 cargo test openapi_matches_the_committed_contract` and commit the file.\n\
             Otherwise, undo the change to the wire types or the docs."
        );
    }

    #[tokio::test]
    async fn health_and_docs_answer() {
        let (status, body) = get("/health").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"ok": true, "brokers": ["pocket"]})
        );
        assert_eq!(get("/docs").await.0, StatusCode::OK);
    }

    /// End to end over a real socket: JSON-RPC works, and a shutdown
    /// closes a client that is still connected, then lets `drain` finish.
    #[tokio::test]
    async fn a_real_socket_speaks_json_rpc_and_closes_on_shutdown() {
        use tokio_tungstenite::tungstenite::Message as Ws;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (trigger, shutdown) = shutdown_channel();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let app = router(AppState::new(Arc::new(Tokens::open()), shutdown))
            .into_make_service_with_connect_info::<SocketAddr>();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(trigger.on(async {
                    let _ = stop_rx.await;
                }))
                .await
                .unwrap();
            trigger.drain(Duration::from_secs(5)).await;
        });

        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/v1")).await.unwrap();
        let hello = r#"{"jsonrpc":"2.0","id":1,"method":"hello","params":{"proto":1,"client":"test"}}"#;
        ws.send(Ws::text(hello)).await.unwrap();
        let reply = loop {
            match ws.next().await {
                Some(Ok(Ws::Text(text))) => break text,
                Some(Ok(_)) => continue, // control frames
                other => panic!("no reply to hello: {other:?}"),
            }
        };
        let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
        assert_eq!((reply["id"].as_i64(), reply["result"]["proto"].as_i64()), (Some(1), Some(1)));

        stop_tx.send(()).unwrap();
        let closed = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(Ok(msg)) = ws.next().await {
                if msg.is_close() {
                    break;
                }
            }
        });
        closed.await.expect("the client is closed on shutdown");
        tokio::time::timeout(Duration::from_secs(5), server).await.expect("the server stops").unwrap();
    }
}
