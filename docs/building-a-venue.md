# Building a venue

This tutorial takes you from this repository to a venue for **your**
platform. There are two paths:

- **Add a platform to this server.** Your platform is binary-options
  (bets with a fixed expiry). Follow steps 1 to 6.
- **Start a new venue from this one.** Your platform is spot or margin, or
  you want a separate project. Copy the repository, rename it, then follow
  the same steps. Where `binary` differs from your profile, notes marked
  **Other profiles** say what to change.

Before you start, read [Architecture](architecture.md) (10 minutes). Keep
[Endpoint best practices](best-practices.md) open while you write code.

## What a venue is

A venue is a small server that speaks the **Chipa Venue Protocol**:
JSON-RPC 2.0 over a WebSocket. The engine connects to it and calls methods:

| Group | Methods | What your adapter does |
|---|---|---|
| Session | `hello`, `ping`, `connect`, `disconnect` | sign in and out of the platform |
| Market data | `instrument`, `history`, `subscribe`, `unsubscribe`, `symbols`, `payout` | candles and symbol info |
| Account | `balance`, `positions`, `orders` | read account state |
| Trading | `submit`, `poll` | place bets, report settlements |

`hello`, `ping`, scopes, ids, idempotency and keep-alive are already done
in `session.rs` and `server.rs`. **You write only the platform adapter**:
about ten methods that turn protocol needs into SDK calls.

## Step 1: Get the template running

```console
cargo test
cargo run -- --no-auth --log-level debug
```

Open <http://127.0.0.1:7474/docs>. Every request and result you will
produce is described there.

## Step 2: Learn your platform's SDK

Before you write the adapter, answer these questions. Each one maps to a
method, and the answers decide the hard parts.

| Question | Decides |
|---|---|
| How does a client sign in? API key, session token, OAuth? | `connect`, and `hello`'s `auth` list |
| Does it serve market data without signing in? | whether a public `connect` works or is `1004` |
| Can you tell demo from real after sign-in? | `Account::Demo` / `Real` / `Unknown` |
| Does it serve historical candles, or only ticks? | `history`; whether you must build candles yourself |
| Does live data come as closed candles, forming candles, or ticks? | `candles`, and how you decide a window has closed |
| Does an order have a client-supplied id? | how idempotency is kept across restarts |
| How do you learn that a bet settled: a push, a list, a query? | `outcome`, `orders` |
| Rate limits, or limits on concurrent streams? | `max_assets`, refusals |
| Which errors mean "no" and which mean "could not reach"? | the `1004` vs `1005` mapping |

Write the answers down. They also make good notes for the
`BrokerInfo.notes` field.

## Step 3: Write the adapter

Copy the skeleton:

```console
cp docs/platform-template.rs src/platform/acme.rs
```

Rename `MyPlatform` to `Acme`, and fill in each method. The skeleton's
comments state each method's contract. The usual order:

1. **`connect`.** Validate credentials locally first, so a malformed token
   is a `1004` and not a network error. Sign in with a timeout
   (`tokio::time::timeout`). Report the account the platform says was
   engaged.
2. **`symbols` and `instrument`.** Easy wins that prove the session works.
3. **`history`.** Convert to `[time_s, open, high, low, close, volume]`,
   sort, dedupe, and **drop the forming candle**. `pocket.rs`'s
   `closed_tail` does all four; copy it.
4. **`candles`.** The hardest method. Start simple: a task that forwards
   closed candles and exits on `tx.closed()`. Add stall handling later
   (see `pocket.rs`).
5. **`place`, `outcome`, `orders`.** Map the platform's refusals to
   `Placement::Rejected` and its silences to `1005`.
6. **`balance`, `payout`, `release`.**

Log with `tracing`, never `println!`:

```rust
use tracing::{debug, info, warn};

info!(platform = "acme", account = ?account, "signed in");
warn!(platform = "acme", %symbol, error = %e, "stream stopped; resubscribing");
debug!(%symbol, tf, got = rows.len(), "history");
```

Use `%` for `Display` values and `?` for `Debug` values. Field names
become JSON keys in `--log-format json`, so keep them short and
consistent: `symbol`, `tf`, `id`, `error`. **Never log a credential**,
not even part of one.

**Other profiles.** A spot or margin venue also implements positions,
stops and fills, and reports `profiles: ["margin"]` and its
`Capabilities`. Add those methods to `Platform` the same way, and add
their arms to `session.rs`'s `dispatch`.

## Step 4: Register the platform

All the wiring lives in `src/platform/mod.rs`:

```rust
mod acme;     // 1. declare the module
mod pocket;

pub fn brokers() -> Vec<BrokerInfo> {
    vec![
        BrokerInfo { max_assets: Some(pocket::MAX_ASSETS as u32), ..binary_broker("pocket", /* … */) },
        // 2. advertise it in `hello`
        binary_broker("acme", "Acme Options", "credentials.session = your Acme API token"),
    ]
}

pub enum Platform {
    Pocket(std::sync::Arc<pocket::Pocket>),
    Acme(std::sync::Arc<acme::Acme>),    // 3. a variant
}

impl Platform {
    pub async fn connect(broker: &str, credentials: &Credentials) -> Result<(Platform, Account), RpcError> {
        match broker {
            "pocket" => { /* … */ }
            "acme" => {                            // 4. its broker id
                let (p, account) = acme::Acme::connect(credentials).await?;
                Ok((Platform::Acme(p), account))
            }
            other => Err(RpcError::new(code::UNKNOWN_BROKER, format!("no broker `{other}`"))),
        }
    }

    pub async fn history(&self, symbol: &str, tf: u32, count: usize) -> Result<Vec<CandleRow>, RpcError> {
        match self {
            Platform::Pocket(p) => p.history(symbol, tf, count).await,
            Platform::Acme(p) => p.history(symbol, tf, count).await,   // 5. one arm per method
        }
    }
    // …
}
```

After step 3, the compiler lists every `match` that still needs an arm:
`cargo build` shows "non-exhaustive patterns" for each one.

If your platform uses API keys rather than a session string, use
`auth: vec!["key_secret"]` in its `BrokerInfo` and read `credentials.key`
and `credentials.secret`. If it serves public data, add `"none"`.

## Step 5: Test it

**Unit tests.** Test the pure parts with no network: candle conversion,
the closed-candle filter, error mapping, sorting. `pocket.rs`'s tests are
the model:

```rust
#[test]
fn history_drops_the_forming_candle() {
    let r = |t: f64| [t, 1.0, 1.0, 1.0, 1.0, 0.0];
    assert_eq!(closed_tail(vec![r(0.0), r(60.0)], 60, 5, 100.0), vec![r(0.0)]);
}
```

Extend `server::tests::health_and_docs_answer` to expect your broker id.

**Live tests**, in this order, always on a demo account:

1. `cargo run -- --no-auth --log-level debug`, and watch the log.
2. The conformance checker (see the [README](../README.md#testing)) with
   `--broker acme`. Every line should be `PASS` or `SKIP`.
3. `chipa-venue-speedtest` with `--broker acme`.
4. `chipa-engine run … --venue remote:acme@ws://127.0.0.1:7474/v1`, in
   paper mode first, then with `--execute` on demo.

## Step 6: Ship it

- [ ] `cargo fmt --check`, `cargo clippy --all-targets`, and `cargo test` are clean.
- [ ] `docs/openapi.json` is unchanged. Adding a platform never changes the
      wire format. If it did, see [CONTRIBUTING.md](../CONTRIBUTING.md).
- [ ] The conformance checker passes against a demo account.
- [ ] `BrokerInfo.notes` tells users what to put in `credentials`.
- [ ] The README has a disclaimer if the platform has no official API.
- [ ] No credential appears in any log line at `trace` level
      (`RUST_LOG=trace`, then search the output for your token).
- [ ] An order the platform never acknowledges returns `1005`.
- [ ] Unplugging the network for 5 minutes ends live streams and closes
      the socket, and does not leave them hanging.

## Worked example: ExpertOption

`binary_options_tools` has `binary_options_tools::expertoptions`, with a
constructor `ExpertOptions::new(token, demo)`. Its 0.2.17 client only
connects and switches between demo and real. Once the library adds candle,
trade and result calls, the adapter is:

- `connect`: read the token from `credentials.session`, call
  `ExpertOptions::new(token, demo)` inside `tokio::time::timeout`.
- `hello`: `binary_broker("expert", "ExpertOption (unofficial)", "credentials.session = the token")`.
- the other methods: as in `pocket.rs`, mapping the library's types.

The library's `closeoption` module could be added the same way.
