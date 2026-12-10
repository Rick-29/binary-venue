# Endpoint best practices

These are the rules a venue keeps, method by method, and why. Most exist
because breaking them costs money: a duplicated order, a backtest that does
not match live, a bot that waits forever on a dead feed.

Each rule names where this server keeps it, so you can read a working
example.

## General rules

### 1. Answer every request exactly once

Each request with an `id` gets one response, `result` or `error`, never
both and never none. A request that hangs is worse than one that fails:
wrap every upstream call in a timeout.

*Here:* `Session::handle` always returns one frame for a request with an
`id`. `pocket.rs` wraps sign-in, orders, the asset list and shutdown in
`tokio::time::timeout`.

### 2. A refusal is an answer, a failure is a path problem

The client treats the two families differently, so pick the code with care:

| Code | Meaning | The client… |
|---|---|---|
| `-32602` INVALID_PARAMS | the request is malformed | fixes its request |
| `1000` / `1001` | bad token / missing scope | stops; retrying is pointless |
| `1002` / `1003` | unknown broker / connection | stops or reconnects |
| `1004` REFUSED | the platform or venue said **no** | does not retry the same thing |
| `1005` UPSTREAM | the platform **could not be reached**, or did not answer | may retry; a `submit`'s fate is unknown |
| `1006` UNSUPPORTED | this venue cannot do that | does not retry |
| `1007` VERSION | protocol mismatch | stops |

*Here:* `pocket.rs`'s `rpc()` maps `InvalidAsset` to `1004`,
`InvalidPeriod` to `1006`, and everything else to `1005`.

### 3. Money is a decimal string

Stakes, balances, payouts, prices in settlements and P&L travel as strings
(`"12.50"`), never as floats. The engine does exact arithmetic, and
`0.1 + 0.2` must not leak into an account balance. Candle prices are the one
place floats are allowed.

*Here:* `rust_decimal::Decimal` is used throughout `pocket.rs`, and
`rate(92)` returns `"0.92"`.

### 4. Parse leniently, write exactly

Ignore unknown fields in requests (serde's default), so newer clients
still work. Write exactly the shapes the spec shows: omit optional fields
rather than sending `null`, unless the spec says `null`.

*Here:* `protocol.rs` uses `#[serde(default)]` on input and
`skip_serializing_if` on output. Its tests compare against the spec's
examples.

### 5. Report what was engaged, not what was asked

`connect.demo: true` is a request. The answer's `account` is the truth. If
you cannot tell, say `unknown`, which the engine treats like `real`.
**Never** echo `demo` back without checking.

*Here:* the SSID's `isDemo` decides. The session logs a warning when the
two differ.

### 6. Never log a secret

Tokens and credentials must not appear in logs, error messages or panic
output, at any level. Do not quote a parse error that could include the
input.

*Here:* `Credentials` has no `Debug`. A malformed SSID's parse error is not
echoed, because it could quote the SSID.

### 7. Validate locally before going upstream

Check what you can without the network: timeframe divides a day, stake
parses as a decimal, `expiry_seconds > 0`, credentials look well-formed.
A local check answers in microseconds with the right code. The platform
might answer in seconds with a vague one.

*Here:* `check_tf` in `session.rs`, `Ssid::parse` before sign-in in
`pocket.rs`.

## `hello`

- Must be the first request. Anything before it is `-32600`.
- Check `proto` first (`1007`), then the token (`1000`).
- List every broker with honest `auth`, `profiles`, `timeframes` and,
  if one exists, `max_assets`. The engine plans around these.

## `connect` / `disconnect`

- Credentials absent or empty means **public data**. Refuse with `1004` if
  the platform has none. Do not fail with a network error.
- Time-box sign-in. An expired session often means the platform never
  answers.
- Share one upstream session per account where the platform allows it, and
  close it only when the last user leaves.
- `disconnect` stops that connection's subscriptions before it releases the
  platform.

## `history`

- **Closed candles only.** Drop any candle with `time + tf > now`.
- Oldest first, no duplicate timestamps.
- At most `count`. Fewer is fine. Never pad or fabricate.
- Candle `time` is the window **start**, in seconds.
- Clamp `count` to what you are willing to fetch in one request.

*Here:* `closed_tail` and `MAX_HISTORY` in `pocket.rs`.

## `subscribe` / `unsubscribe` and `candle` pushes

- Push **one candle per closed window**, in increasing time, never before
  `time + tf` has passed. A forming candle must never be pushed. The engine
  acts on every candle it receives, so a forming one is a trade on data
  that later changes.
- Skip the window you joined part-way. Its open price is wrong.
- A window with no ticks is a gap. Do not fill it in.
- Late is allowed. Early or repeated is not.
- `unsubscribe` of an unknown id is **not** an error.
- If the upstream feed dies for good, **end the stream**. The server closes
  the socket and the client redials. A subscription that silently stops is
  the worst failure: the bot sits waiting while the market moves.
- Know the platform's concurrent-stream limit, advertise it as
  `max_assets`, and refuse past it with `1004` that names what is in use.
  Do not accept a subscription that will never deliver.

*Here:* `Pocket::candles`, `take_slot`, `stall_after`, `RECOVER_DEADLINE`,
and `push` in `session.rs`.

## `submit`

- **Idempotent by `key`.** The same key returns the same id and places
  nothing new. A client that retries after a dropped answer must never
  double an order.
- The platform said no: `{"accepted": false, "reason": "…"}`. That is a
  result, not an error.
- The platform did not answer in time: **`1005`**. The order's fate is
  unknown. Do not report it as accepted or rejected. The engine never
  resubmits such an order blind; `orders` lets it find out later.
- A kind your profile does not support (`market` on a binary venue) is
  `1006`, not a parse error. Read the `type` tag before the body.
- Return the platform's own order id, so it means the same after a restart.

*Here:* `Conn.keys`, `Placement`, `ORDER_TIMEOUT` and the raw `kind:
Value` in `protocol.rs`.

## `poll`

- Report each settlement **once**, then forget it.
- Report only what the platform says is closed, with the platform's own
  numbers. **Never infer an outcome from prices.** A bet whose result never
  arrives stays open.
- `pnl` is signed: positive won, negative lost, zero refunded.

## `orders` (optional, capability `orders`)

- Without `ids`: every bet open on the account, including ones placed
  by hand or by an earlier run.
- With `ids`: each one's state. If a bet sits in both the open and the
  closed list for a moment, report it closed. Leave out ids the platform
  no longer knows.

## `balance`, `payout`, `symbols`, `positions`

- `balance` is the **free** balance, as a decimal string. If the platform
  sends nothing, return `1005`. Do not return `0`.
- `payout` is `null` when unknown. The engine then uses its configured
  value.
- `symbols`: tradable first, best payout first. Use the exact spelling
  `subscribe` and `submit` accept.
- `positions` is always `[]` on a binary venue.

## Logging levels

Pick the level by **who must act**:

| Level | Use for | Example |
|---|---|---|
| `error` | the server cannot continue | cannot bind the port |
| `warn` | an operator should look | platform unreachable, stream ended, order unacknowledged |
| `info` | a state change worth an audit trail | connected, subscribed, order placed, settled |
| `debug` | detail for diagnosing | request latency, history sizes |
| `trace` | very chatty | keep-alive pings |

A client's own mistake (bad params, unknown method) is `info`, not `warn`:
it is not the operator's problem. Put values in **fields**
(`symbol = %s`), not in the message string, so the JSON output can be
filtered.
