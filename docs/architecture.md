# Architecture

This page explains how the server is put together and why. Read it before
[Building a venue](building-a-venue.md). The design choices here are the
ones worth copying.

## The big picture

```text
 chipa-engine / any client
          │  JSON-RPC 2.0 over WebSocket  (ws://…/v1)
          ▼
┌──────────────────────── server.rs ────────────────────────┐
│  axum router:  /v1   /health   /openapi.json   /docs      │
│                                                           │
│  one task per socket ─────────┐                           │
│    reader: frames in, in order│        writer task        │
│    keep-alive pings           ├──► out (mpsc) ──► socket  │
│    shutdown / lost signals    │         ▲                 │
└───────────────┬───────────────┘         │                 │
                ▼                         │ candle pushes    │
┌──────────────────────── session.rs ───────────────────────┐
│  hello → scopes → dispatch(method)                        │
│  connections (c1, c2, …)  subscriptions (s3, …)           │
│  idempotency keys, open bets                              │
└───────────────┬───────────────────────────────────────────┘
                ▼
┌──────────────────────── platform/mod.rs ──────────────────┐
│  enum Platform { Pocket(..), /* yours */ }                │
└───────────────┬───────────────────────────────────────────┘
                ▼
┌──────────────────────── platform/pocket.rs ───────────────┐
│  binary_options_tools client, shared per SSID             │
│  stream supervision: stall → redial → resubscribe         │
└───────────────────────────────────────────────────────────┘
```

## Layers, and the one rule between them

| Layer | Knows about | Does not know about |
|---|---|---|
| `server.rs` | HTTP, WebSocket frames, keep-alive, shutdown | methods, platforms |
| `session.rs` | the protocol: methods, scopes, ids, idempotency | any specific platform |
| `protocol.rs` | wire shapes and error codes | anything else |
| `platform/*` | one platform's SDK | JSON-RPC, sockets, scopes |

**The rule:** platform code never touches JSON-RPC, and protocol code
never names a platform. So adding a platform never changes `session.rs`,
and a protocol fix never changes an adapter.

## A request's life

1. **Upgrade.** `ws_upgrade` reads the `Authorization` header (if any),
   numbers the socket (`sid`), and opens a `socket{sid, peer}` log span.
2. **Read.** `serve` reads one frame at a time. Requests are handled
   **strictly in order**: a `submit` and the `poll` after it can never
   swap.
3. **Parse.** `Session::handle` parses the frame. A frame without an `id`
   is a client notification and is ignored. A request without a `method`
   is `-32600`.
4. **Gate.** Every method except `hello` needs a prior successful
   `hello`. Each method checks its scope (`need(scope::…)`).
5. **Dispatch.** The method parses its own params (`-32602` on failure),
   finds its connection (`1003` if unknown), and calls the platform.
6. **Answer.** Exactly one response per request, `result` or `error`,
   with the `id` echoed. The outcome and latency are logged in an
   `rpc{req, method}` span.

## Why a writer task and an `mpsc` channel

A WebSocket sink cannot be shared between tasks. Candle pushes come from
subscription tasks, and answers come from the reader. Both write into one
`mpsc::Sender<String>`, and a single writer task drains it into the
socket. So:

- a slow `history` request never delays a candle push;
- pushes and answers never interleave mid-frame;
- the buffer (`OUTGOING_BUFFER`) bounds memory. A client that stops reading
  slows only its own session.

## Why an enum and not `dyn Trait`

`platform/mod.rs` wraps adapters in `enum Platform` and forwards each
method with a `match`. Async methods on a `dyn Trait` need boxing
(`async-trait` or `Pin<Box<dyn Future>>`). With a handful of platforms, a
`match` is simpler to read and to step through in a debugger, and the
compiler tells you every place to update when you add a variant.

If you expect dozens of platforms, or plugins loaded at runtime, switch to
a trait. The method list in `platform/mod.rs` is already the trait's shape.

## Shared upstream sessions

Several engine runs on one account should not mean several sign-ins.
`pocket.rs` keeps a pool `SSID → Weak<Pocket>`:

- `connect` with a known SSID reuses the live session.
- Each protocol connection holds an `Arc`. `release` signs out only when
  the last one leaves.
- The pool lock is held across sign-in, so two connects that arrive together
  still make one session.

Per-account limits live on the shared session too. Pocket Option's
two-asset streaming limit is a counter of `Slot`s, and dropping a `Slot`
gives its place back.

## Streams that heal, or end loudly

A live candle stream can fail in three ways: it ends, it errors, or it goes
**silent** while the socket looks healthy (a laptop that slept leaves
exactly that). The stream task in `pocket.rs`:

1. treats silence longer than `stall_after(tf)` (two candles plus slack) as
   a stall;
2. redials the platform, spaced so several streams do not stampede, with a
   doubling gap so a closed market is not redialled forever;
3. waits for the platform up to `RECOVER_DEADLINE`, then subscribes again
   and drops the first, partial window;
4. if the platform stays unreachable, **ends the stream**. The session
   sees the channel close, raises `lost`, and the server closes the socket.

Step 4 matters most. A subscription that will never push again, on a socket
that stays open, leaves the client waiting forever. A closed socket makes
it redial.

## Keep-alive and shutdown

- The server pings every 30 s. A client that has sent nothing for 95 s
  (no frame, no pong) is gone, and its socket is closed so its streams and
  its share of the account are released.
- On Ctrl-C (or SIGTERM), `main` signals every socket through a `watch`
  channel. Each socket closes its session, which releases its platform
  sessions. `main` waits up to 10 s for them before it exits. Upgraded
  WebSockets are not tracked by axum's own graceful shutdown, which is
  why this is done by hand.

## Security boundaries

| Secret | Travels | Stored | Logged |
|---|---|---|---|
| Bearer token | `Authorization` header or `hello.token` | in memory, from `--token` | never (only the count) |
| Platform credentials | once, in `connect.credentials` | in memory, for the connection's life | never |

`Credentials` deliberately does not implement `Debug`, so it cannot be
printed with `{:?}` by accident. `--no-auth` is refused on any address that
is not loopback.
