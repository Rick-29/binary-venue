# Operations

Running the server for real: auth, logging, deployment and shutdown.

## Authentication

Run with `--no-auth` only on your own machine. Anywhere else, give each
client its own token with only the scopes it needs:

```console
binary-venue --bind 127.0.0.1:7474 \
  --token dashboard-7f3a:market:read \
  --token bot-c91e:market:read,account:read,trade
```

| Scope | Methods |
|---|---|
| `market:read` | public `connect`, `instrument`, `history`, `subscribe`, `unsubscribe`, `payout`, `symbols` |
| `account:read` | `connect` with credentials, `balance`, `positions`, `orders` |
| `trade` | `submit`, `poll` |
| (none) | `hello`, `ping`, `disconnect` |

Tokens given with `--token` are visible in the process list (`ps`). On a
shared host, put them in a file that only the server's user can read, and
use `--token-file`:

```text
# /etc/binary-venue/tokens: one TOKEN[:SCOPES] per line
dashboard-7f3a:market:read
bot-c91e:market:read,account:read,trade
```

```console
chmod 600 /etc/binary-venue/tokens
binary-venue --bind 127.0.0.1:7474 --token-file /etc/binary-venue/tokens
```

### Running unattended

A service has no terminal, so the guided setup never runs there. Always pass
an auth mode (`--token-file` or `--no-auth`). To be explicit, set
`NO_PROMPT=1`: the server then fails fast on a missing option instead of
asking. Options can also come from the environment (`BINARY_VENUE_BIND`,
`BINARY_VENUE_TOKEN_FILE`, `BINARY_VENUE_LOG_LEVEL`,
`BINARY_VENUE_LOG_FORMAT`), which suits container and systemd setups.

## Logging

Logs are written to **stderr**.

### Formats

`--log-format text` (the default) writes one line per event, prefixed with
its spans:

```text
2026-12-10T22:25:57.095178Z  INFO socket{sid=1 peer=127.0.0.1:58076}:rpc{req=2 method=hello}: binary_venue::session: hello client=chipa-engine/0.1.0 scopes=["market:read", "account:read", "trade"]
```

`--log-format json` writes one object per line, for log shippers:

```json
{"timestamp":"2026-12-10T22:30:27.722271Z","level":"INFO","message":"hello","client":"chipa-engine/0.1.0","scopes":"[\"market:read\", \"account:read\", \"trade\"]","target":"binary_venue::session","spans":[{"peer":"127.0.0.1:58919","sid":1,"name":"socket"},{"method":"hello","req":"2","name":"rpc"}]}
```

Some useful `jq` filters:

```console
binary-venue --no-auth --log-format json 2>&1 | jq -c 'select(.level=="WARN")'
binary-venue --no-auth --log-format json 2>&1 | jq -c 'select(.message=="order placed" or .message=="order settled")'
binary-venue --no-auth --log-format json 2>&1 | jq -c 'select(.spans[0].sid==4)'      # one client's socket
```

### Levels and filters

`--log-level` sets this server's level. The platform library stays at
`warn`. For anything finer, `RUST_LOG` takes a full
[`EnvFilter`](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html)
and overrides `--log-level`:

```console
RUST_LOG=binary_venue=debug                                   # this server, debug
RUST_LOG=binary_venue=info,binary_options_tools=debug         # also the Pocket Option library
RUST_LOG=binary_venue::session=debug,binary_venue=info  # request latencies only
RUST_LOG=trace                                          # everything, including pings
```

In PowerShell, set it first: `$env:RUST_LOG = "binary_venue=debug"`.

### What to watch

| Message | Level | Meaning |
|---|---|---|
| `client connected` / `client disconnected` | info | A socket opened or closed. `reason` says why it closed. |
| `connected` | info | A platform session is ready. Check `engaged`. |
| `demo was asked for but the credentials engaged another account` | warn | **The client asked for demo and got a real account.** |
| `order placed` / `order rejected by the platform` / `order settled` | info | The trading audit trail. |
| `no order acknowledgement: the order's fate is unknown` | warn | Check the platform by hand. |
| `stream stopped; subscribing again` | warn | A live feed stalled. Occasional is normal. Constant is not. |
| `platform unreachable for too long; ending the stream` | warn | The feed is gone, and clients will redial. |
| `platform error` | warn | A request failed upstream (`1005`). |
| `refused` | info | A request was answered with an error the client caused. |

## Deployment

### Behind TLS

The server speaks plain `ws://`. When clients are on another machine,
terminate TLS in a proxy and keep the server on loopback.

Caddy:

```caddyfile
venue.example.com {
    reverse_proxy 127.0.0.1:7474
}
```

nginx:

```nginx
location / {
    proxy_pass http://127.0.0.1:7474;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_read_timeout 120s;   # longer than the 30 s keep-alive ping
}
```

Clients then use `wss://venue.example.com/v1`. Behind a proxy, the `peer`
in the logs is the proxy's address.

### As a service (systemd)

```ini
[Unit]
Description=Chipa binary venue
After=network-online.target

[Service]
Environment=NO_PROMPT=1
ExecStart=/usr/local/bin/binary-venue --bind 127.0.0.1:7474 --token-file /etc/binary-venue/tokens --log-format json
Restart=on-failure
KillSignal=SIGTERM
TimeoutStopSec=15

[Install]
WantedBy=multi-user.target
```

Save it as `/etc/systemd/system/binary-venue.service`, then
`systemctl enable --now binary-venue`. `journalctl -u binary-venue -o cat | jq`
reads the JSON logs.

### Health checks

`GET /health` returns `200 {"ok":true,"brokers":[…]}` while the server is
up. It does not sign in to any platform, so it is cheap to poll.

## Shutdown

On Ctrl-C, or SIGTERM on Unix:

1. The server stops accepting new connections.
2. Every open socket is told to close. Each one stops its streams and
   releases its platform sessions. Bets already placed stay open on the
   platform, and `orders` reports them after a restart.
3. The process exits once every socket is done, or after 10 s.

```text
INFO binary_venue: shutdown requested; closing open sockets
INFO socket{sid=4 peer=127.0.0.1:61022}: binary_venue::server: client disconnected reason="server shutting down" duration_s=3127
INFO binary_venue: server stopped
```

## Troubleshooting

| Symptom | Likely cause |
|---|---|
| `1000 no valid token` | The token is missing or mistyped, or the server runs with `--token` and the client sends none. |
| `1001 this token lacks the … scope` | Give that token the scope, or use another token. |
| `connect` → `1004 … not a Pocket Option SSID … double quotes were stripped` | Windows PowerShell 5.1 ate the quotes. Use `CHIPA_VENUE_SESSION`. |
| `connect` → `1005 … did not answer the sign-in within 30 s` | The SSID expired. Copy a fresh one. |
| `subscribe` → `1004 … streams 2 assets at a time` | Pocket Option's per-account limit. Unsubscribe one asset first. |
| Candles stop, then the socket closes | The platform was unreachable for 3 minutes. The client should redial. |
| `cannot bind 127.0.0.1:7474` | Another instance is running. Pick another `--bind`. |
