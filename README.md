# binary-venue: a Chipa venue for binary-options platforms

A Chipa **Venue Protocol** server (protocol 1,
`binary` profile). It puts binary-options platforms behind one JSON-RPC
WebSocket API, so the Chipa engine can stream candles from them, place bets
on them and settle those bets.

It is also a **reference template** for building your own venue. The
protocol layer is platform-neutral. A platform is one file. The docs walk
through every design decision.

| Broker id | Platform | Credentials |
|---|---|---|
| `pocket` | Pocket Option, via [`binary_options_tools`](https://crates.io/crates/binary_options_tools) 0.2.17 | `session` = the SSID |

[![CI](https://github.com/Rick-29/binary-venue/actions/workflows/ci.yml/badge.svg)](https://github.com/Rick-29/binary-venue/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

> [!WARNING]
> **Unofficial research software. Use it entirely at your own risk.**
> It drives trading platforms through private, reverse-engineered
> protocols. You can lose money, and platforms can ban accounts that use
> automation. The authors accept no responsibility for either. Read the
> [DISCLAIMER](DISCLAIMER.md) before you connect any account.

## Contents

- [Features](#features)
- [Quick start](#quick-start)
- [Configuration](#configuration)
- [Logging](#logging)
- [Project layout](#project-layout)
- [Documentation](#documentation)
- [Pocket Option](#pocket-option)
- [Testing](#testing)
- [Contributing](#contributing)
- [Disclaimer](#disclaimer)
- [License](#license)

## Features

- **Spec-first wire types.** `protocol.rs` is written straight from the
  spec, with no Chipa crate, so you can port it to any language.
- **Self-documenting.** `/docs` serves an OpenAPI/Scalar UI generated from
  the same structs the server sends, so the docs cannot drift from the code.
- **Bearer-token auth with scopes**: `market:read`, `account:read`, `trade`.
- **Order safety.** Idempotent `submit` keys. A platform's "no" is a result,
  not an error. An order with no answer is reported as *unknown*, never as
  guessed.
- **Closed candles only**, from both `history` and live `subscribe`.
- **Resilient streams.** Stall detection, redials with backoff, and a
  closed socket (so the client redials) when the platform is gone for good.
- **Structured logging** with `tracing`, in text or JSON. Every line
  names its socket and request. Credentials are never logged.
- **Friendly CLI.** Built on `clap`, with every option also settable through an
  environment variable. A guided setup (clap-couture) asks for missing
  settings, for people who don't live in a terminal.
- **Graceful shutdown.** On Ctrl-C, open sockets close and release
  their platform sessions.

## Quick start

You need Rust 1.88 or newer (edition 2024, with let-chains).

**New to the terminal?** Run it with no options. In a terminal it asks what
it needs: whether clients need a token (and which one), what that token may
do, and where to listen. Then it prints the command that skips the
questions next time:

```console
cargo run --release
```

```text
binary-venue setup: no auth mode was given, so a few questions (Ctrl-C to quit).

> How should clients authenticate? No token - only programs on this computer can connect (simplest, for testing)

Next time, skip these questions with:
  binary-venue --no-auth
```

**Know what you want?** Pass it as flags:

```console
cargo run --release -- --no-auth
```

```text
2026-12-10T22:25:56Z  INFO binary_venue: venue server starting version="0.1.0" protocol=1 brokers=["pocket"] auth="none (--no-auth)" tokens=0
2026-12-10T22:25:56Z  INFO binary_venue: protocol  ws://127.0.0.1:7474/v1
2026-12-10T22:25:56Z  INFO binary_venue: api docs  http://127.0.0.1:7474/docs
2026-12-10T22:25:56Z  INFO binary_venue: health    http://127.0.0.1:7474/health
```

Open <http://127.0.0.1:7474/docs> to browse every message, or call the
health check:

```console
$ curl -s http://127.0.0.1:7474/health
{"ok":true,"brokers":["pocket"]}
```

## Configuration

```console
cargo run --release -- --no-auth                    # loopback only, every scope
cargo run --release -- --token s3cret               # clients must present the token
cargo run --release -- --bind 127.0.0.1:9000 \
    --token ro:market:read \
    --token me:market:read,account:read,trade       # two tokens, different scopes
cargo run --release -- --no-auth --log-level debug --log-format json
```

| Flag | Meaning |
|---|---|
| `--bind HOST:PORT` | Where to listen. Default `127.0.0.1:7474`. |
| `--token T[:scopes]` | A bearer token, repeatable. Clients send it as `Authorization: Bearer T` or as `hello.token`. Scopes are comma-separated: `market:read`, `account:read`, `trade`. The default is all three. |
| `--token-file PATH` | Reads tokens from a file, one `T[:scopes]` per line (`#` starts a comment). This keeps them out of the process list. |
| `--no-auth` | Every client gets every scope. Refused on a non-loopback address. |
| `--log-level L` | `error`, `warn`, `info` (default), `debug` or `trace`. |
| `--log-format F` | `text` (default) or `json`. |
| `--help`, `--version` | What they say. `--help` shows every option, grouped, with its environment variable. |

With no auth mode chosen (none of `--no-auth`, `--token`, `--token-file`),
the server starts the **guided setup** described above, but only when it
runs in a terminal. Without a terminal, or with `NO_PROMPT` or `CI` set, it
exits with an error instead, so services and scripts never hang on a
question.

| Environment | Same as |
|---|---|
| `BINARY_VENUE_BIND` | `--bind` |
| `BINARY_VENUE_TOKEN_FILE` | `--token-file` |
| `BINARY_VENUE_LOG_LEVEL` | `--log-level` |
| `BINARY_VENUE_LOG_FORMAT` | `--log-format` |
| `RUST_LOG` | A full `tracing` filter. Overrides `--log-level`, for example `binary_venue=debug,binary_options_tools=info`. |
| `NO_PROMPT` | When set, never ask questions: fail instead. |

A flag beats its environment variable.

One listener serves four routes:

| Route | What |
|---|---|
| `ws://HOST:PORT/v1` | The protocol: JSON-RPC 2.0 over WebSocket. |
| `http://HOST:PORT/docs` | API docs (Scalar UI). |
| `http://HOST:PORT/openapi.json` | The raw OpenAPI document. |
| `http://HOST:PORT/health` | `{"ok":true,"brokers":[...]}`. |

When you bind a non-loopback address, put a TLS proxy (Caddy, nginx) in
front of the server. Clients off the machine must use `wss://`. See
[docs/operations.md](docs/operations.md).

## Logging

Logs go to **stderr**. Each socket runs in a `socket{sid, peer}` span, and
each request in an `rpc{req, method}` span inside it, so every line can be
traced to its client:

```text
INFO  socket{sid=1 peer=127.0.0.1:58076}: binary_venue::server: client connected
INFO  socket{sid=1 peer=127.0.0.1:58076}:rpc{req=2 method=hello}: binary_venue::session: hello client=chipa-engine/0.1.0 scopes=["market:read", "account:read", "trade"]
INFO  socket{sid=1 peer=127.0.0.1:58076}:rpc{req=3 method=connect}: binary_venue::session: connected connection=c1 broker=pocket demo_asked=true engaged=Demo
INFO  socket{sid=1 peer=127.0.0.1:58076}:rpc{req=5 method=subscribe}: binary_venue::session: subscribed subscription=s2 connection=c1 symbol=EURUSD_otc tf=60
INFO  socket{sid=1 peer=127.0.0.1:58076}:rpc{req=9 method=submit}: binary_venue::session: order placed id=… key=00000000c0ffee00 symbol=EURUSD_otc direction=Up stake=1 expiry_s=60
INFO  socket{sid=1 peer=127.0.0.1:58076}:rpc{req=14 method=poll}: binary_venue::session: order settled id=… pnl=0.92 entry=1.08512 exit=1.08530
INFO  socket{sid=1 peer=127.0.0.1:58076}: binary_venue::server: client disconnected reason="client closed the socket" duration_s=184
```

| Level | What you see |
|---|---|
| `info` | Startup, sockets opening and closing, `hello`, `connect`, subscriptions, orders, settlements, refused requests. |
| `warn` | Platform failures (`1005`), stalled streams, redials, orders with no acknowledgement. |
| `debug` | Every successful request with its latency, history sizes, shared-session bookkeeping. |
| `trace` | Keep-alive pings. |

Neither tokens nor platform credentials are ever logged. See
[docs/operations.md](docs/operations.md#logging) for JSON output and filters.

## Project layout

```text
src/
├── main.rs             settle options, logging setup, listener, graceful shutdown
├── cli.rs              flags (clap), environment variables, guided setup (clap-couture)
├── logging.rs          tracing subscriber (text / JSON)
├── server.rs           HTTP routes, the WebSocket loop, keep-alive, OpenAPI
├── session.rs          the protocol: one socket, method dispatch (platform-neutral)
├── protocol.rs         wire types, error codes, scopes, written from the spec
├── auth.rs             bearer tokens and scopes
└── platform/
    ├── mod.rs          the Platform enum: the only place platforms are listed
    └── pocket.rs       Pocket Option adapter
docs/
├── architecture.md     how a request flows, and why it is built that way
├── building-a-venue.md tutorial: add your own platform, step by step
├── best-practices.md   the rules each endpoint must keep
├── operations.md       running, logging, deployment, shutdown
├── platform-template.rs  a skeleton adapter to copy
└── openapi.json        the API contract, generated and checked by CI
```

## Documentation

| Read | When |
|---|---|
| [Architecture](docs/architecture.md) | You want to understand the moving parts. |
| [Building a venue](docs/building-a-venue.md) | You want to add a platform or start your own venue from this one. |
| [Endpoint best practices](docs/best-practices.md) | You are implementing or reviewing a method. |
| [Operations](docs/operations.md) | You are running it for real. |
| `/docs` on a running server | You are writing a client. |

## Pocket Option

### Getting the SSID

Pocket Option has no API keys. The library authenticates with the browser
session's auth frame, called the **SSID**.

1. Log in at pocketoption.com in a desktop browser, and open the trading
   room. Use the **demo** room for testing.
2. Open the developer tools (F12), then the **Network** tab, filtered to
   **WS**. Reload the page.
3. Select the WebSocket connection, then open its **Messages** tab. Find the
   message the browser **sent** that starts with `42["auth",`.
4. Copy that whole message, for example
   `42["auth",{"session":"…","isDemo":1,"uid":…,"platform":2}]`.

The SSID decides **demo or real**. `"isDemo":1` is the demo account and
`"isDemo":0` is the real one. The server reports the account the SSID
engaged, whatever `connect.demo` asked for, and logs a warning when the two
differ. The engine refuses a `real` answer when it asked for demo.

The SSID reaches the server only inside the protocol's `connect`, as
`credentials.session`. The engine sends it from `--session` or from
`CHIPA_VENUE_SESSION`. When neither is set and a terminal is attached,
`chipa-engine` asks for it with a masked prompt.

Treat the SSID like a password: anyone holding it can trade your account.
Keep it out of shell history:

```bash
export CHIPA_VENUE_SESSION="$(cat ~/pocket-demo.ssid)"                     # bash
```

```powershell
$env:CHIPA_VENUE_SESSION = (Get-Content ~\pocket-demo.ssid -Raw).Trim()   # PowerShell
```

> [!IMPORTANT]
> **Do not pass the SSID as `--session 42["auth",…]` in Windows PowerShell 5.1.**
> It drops the embedded `"` when it passes arguments to native programs.
> The server then refuses the SSID and says the quotes were stripped. Use the
> environment variable or the prompt. PowerShell 7.3+ and bash pass it intact.

### Behaviour worth knowing

- **No public data.** Pocket Option has no public feed, so a `connect`
  without a session is refused with `1004`, as the spec allows.
- **One session per account.** Every `connect` with the same SSID shares one
  Pocket Option session. The session closes when its last connection leaves.
- **Two assets at a time.** Pocket Option streams about two assets per
  session (the library's `OBSERVED_CONCURRENT_STREAM_LIMIT`). Past that it
  accepts a subscription and never sends a tick. So `hello` reports
  `max_assets: 2`, and a `subscribe` for a third asset is refused (`1004`)
  with the two in use named. A second timeframe of a streamed asset is
  always accepted.
- **Candles.**
  - Any timeframe that divides a day works (`timeframes: null`).
  - Live candles come from the library's time-aligned subscription. A
    candle is pushed when the first tick of the next window arrives, so a
    forming candle is never pushed. In a quiet market a candle can arrive
    late, which the spec allows.
  - The window joined part-way is dropped. A window with no ticks is a gap.
  - `history` asks the platform for its own candles (one request, at most
    1000) and drops the forming one.
  - Volume passes through from history when present, else `0`. Live candles
    always have volume `0`.
- **Orders.**
  - `up` places a call, `down` a put.
  - A platform refusal (bad asset, stake out of range) is
    `accepted: false`.
  - No answer within 30 s is error `1005`: the order's fate is **unknown**.
  - The same `key` returns the same id.
- **Settlement.** `poll` reports a bet once Pocket Option reports it
  closed, with the platform's own numbers. A bet whose result never arrives
  stays open. The server never invents an outcome.
- **Open bets across a restart.** The optional `orders` method reads the
  platform's deal lists. The ids are the platform's own, so they stay valid
  after a restart.
- **Keep-alive.** The server pings every 30 s, and closes a client that
  has sent nothing for 95 s.

**ExpertOption.** `binary_options_tools` 0.2.17 has an ExpertOption client,
but it only connects and switches between demo and real. It has no candle,
trade or result calls, so ExpertOption is not offered yet. See
[docs/building-a-venue.md](docs/building-a-venue.md) for how to add it once
those calls exist.

## Testing

```console
cargo test            # protocol shapes, auth, error codes, routes, candle rules
cargo clippy --all-targets
cargo fmt --check
```

The unit tests need no credentials. Live checks need a **demo** SSID in
`CHIPA_VENUE_SESSION`. The commands are bash. In PowerShell, use
`$env:CHIPA_VENUE_SESSION`.

**1. Start the server**, in its own terminal:

```console
cargo run --release -- --no-auth --log-level debug
```

**2. Run the conformance checker** from a Chipa checkout. It needs
`pip install -r examples/venue-conformance/requirements.txt`.

```console
python -I examples/venue-conformance/check.py live ws://127.0.0.1:7474/v1 \
  --broker pocket --symbol EURUSD_otc --tf 60 --history 50 --candles 2 \
  --session "$CHIPA_VENUE_SESSION" --orders 2 --stake 1
```

Expect exactly one `FAIL`, `connect — error 1004: Pocket Option has no
public feed`. That is by design: the checker's first step is a public
connect. Every other line should be `PASS` or `SKIP`.

**3. Run the speed test.** `chipa-venue-speedtest` ships next to
`chipa-engine`. You need `--orders 1`, because Pocket Option refuses a
connect without credentials.

```console
chipa-venue-speedtest ws://127.0.0.1:7474/v1 --broker pocket --symbol EURUSD_otc --tf 60 \
  --history 200 --candles 2 --orders 1 --stake 1
```

**4. Run the engine on the demo account.** Start in paper mode, then add
`--execute` to place real orders on the demo account:

```console
chipa-engine run --unit my_unit.cu --venue remote:pocket@ws://127.0.0.1:7474/v1 \
  --symbol EURUSD_otc --tf 1m --session "$CHIPA_VENUE_SESSION" --demo
```

The unit needs the `binary` target. Symbols use Pocket Option's own
spelling, for example `EURUSD_otc`.

## Contributing

Pull requests and updates are welcome, and reviewed strictly. The API is
pinned by [`docs/openapi.json`](docs/openapi.json), the generated OpenAPI
document. CI fails if a change alters it, and a change that does alter it
is accepted only when it follows the Chipa Venue Protocol spec. Read
[CONTRIBUTING.md](CONTRIBUTING.md) before you open a pull request.

## Disclaimer

The full text is in [DISCLAIMER.md](DISCLAIMER.md). In short:

- This server is **unofficial**, published for **research and education**. It is not affiliated with, endorsed by or
  supported by Pocket Option or any other platform.
- Pocket Option publishes no API for automated trading. **Its terms of
  service may forbid automation.** Accounts found automating can be
  restricted or closed, and their balances withheld.
- You use this software **entirely at your own risk**, with your own
  account. You are responsible for the platform's terms, for your
  credentials, and for any money they can move.
- **Test on a demo account first**, and keep doing so until you understand
  what every command does. Nothing here is financial advice.
- The authors and contributors are **not responsible** for money lost,
  accounts banned or closed, leaked credentials, or any use beyond research.

## License

[MIT](LICENSE): free to use, copy, modify and distribute, with no warranty
and no liability. See also [DISCLAIMER.md](DISCLAIMER.md).
