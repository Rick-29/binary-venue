# Contributing

Pull requests and updates are welcome: bug fixes, new platform adapters,
better docs. **Reviews are strict.** This server is a reference
implementation, and other people build venues by copying it. A change that
bends the protocol here gets copied everywhere.

Before you contribute, read the [DISCLAIMER](DISCLAIMER.md). By opening a
pull request, you agree that your contribution is released under the
[MIT License](LICENSE).

## The one rule: the API contract

The API this server exposes is documented by the OpenAPI document it
serves at `/openapi.json` and `/docs`. That document is committed as
**[`docs/openapi.json`](docs/openapi.json)**, and it is the contract.

- The document is **generated** from the Rust types in `src/protocol.rs`
  and the docs in `src/server.rs`. Never edit `docs/openapi.json` by hand.
- The test `openapi_matches_the_committed_contract` fails whenever the
  generated document differs from the committed one. CI runs it on every
  pull request.
- **Most pull requests must leave `docs/openapi.json` unchanged.** Bug
  fixes, refactors, logging, and new platform adapters do not change the
  wire format.
- If your change *does* need to change the contract:
  1. it must follow the **Chipa Venue Protocol spec**
     (`docs/reference/venue-protocol.md` in the Chipa repository), and you
     must cite the section;
  2. regenerate the snapshot on purpose:
     ```console
     UPDATE_OPENAPI=1 cargo test openapi_matches_the_committed_contract
     ```
  3. commit the regenerated file, and explain each change in the pull
     request.

A change that breaks existing clients (renames or removes a field, changes
a type, changes an error code's meaning) is rejected unless the spec itself
changed.

## What gets a pull request rejected

- The contract changed without a reason grounded in the spec.
- Money sent as a float, a forming candle pushed, an outcome guessed, or a
  platform refusal returned as an error (see
  [Endpoint best practices](docs/best-practices.md)).
- A credential, token or SSID that can reach a log line, an error message or
  `Debug` output.
- `println!` / `eprintln!` for diagnostics. Use `tracing` with fields. (Only
  `main.rs` and `cli.rs` may print, before logging starts: usage errors and
  the guided setup.)
- Platform-specific code in `session.rs`, `server.rs` or `protocol.rs`.
  It belongs in `src/platform/`.
- Upstream calls without a timeout.
- Failing CI, or new behaviour without tests.
- Unrelated changes bundled together. Send one concern per pull request.

## Workflow

1. **Open an issue first** for anything bigger than a small fix (a new
   platform, a new method, a behaviour change), so we can agree on the
   approach before you write it.
2. Fork, then create a branch from `master`.
3. Make the change. For a new platform, follow
   [Building a venue](docs/building-a-venue.md).
4. Run the same checks CI runs:
   ```console
   cargo fmt --all --check
   cargo clippy --all-targets -- -D warnings
   cargo test
   ```
5. If you touched a platform adapter, run the conformance checker against a
   **demo** account (see the [README](README.md#testing)) and paste the
   summary into the pull request. **Remove any credential first.**
6. Open the pull request and fill in the template.

## Code style

- `rustfmt.toml` is the style. Run `cargo fmt`.
- Doc comments say **why**, not only what. Each protocol rule should name
  the spec section it comes from.
- Name things after the protocol (`history`, `settlement`, `subscription`),
  not after a platform's own vocabulary.
- Log levels follow the table in
  [best-practices.md](docs/best-practices.md#logging-levels).
- Keep dependencies few. Discuss any new one in the issue first.

## Commit messages

Use the imperative mood, with a short subject line and an optional body
that explains why:

```text
pocket: end a stream after 3 minutes without the platform

A silent stream left the client waiting forever. Ending it closes the
socket, so the client redials.
```

## Security

If you find a way to leak credentials or tokens, or to bypass scopes,
**do not open a public issue**. Report it privately through GitHub's
"Report a vulnerability" on the repository's Security tab.
