## What this changes

<!-- One or two sentences. Link the issue if there is one. -->

## Type

- [ ] Bug fix (no change to the API)
- [ ] New platform adapter
- [ ] Docs only
- [ ] API change (`docs/openapi.json` changed; explain below)
- [ ] Other:

## API contract

- [ ] `docs/openapi.json` is **unchanged**, or
- [ ] it changed, and every change follows the Chipa Venue Protocol spec.
      Spec sections: <!-- e.g. §7.6, §10 -->

<!-- If the contract changed, list each change and why it is needed. -->

## Checklist

- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass locally
- [ ] New behaviour has tests; nothing that needs a network was added to unit tests
- [ ] No credential, token or SSID is logged, printed or included in an error message
- [ ] Logging uses `tracing` with fields (no `println!` / `eprintln!` outside `main.rs` / `cli.rs`)
- [ ] Docs updated (README, `docs/`) where behaviour changed
- [ ] Platform changes: tested against a **demo** account with the conformance checker
      (paste the summary below, with no credentials)

## Conformance checker output (platform changes only)

```text

```

By opening this pull request, I agree that my contribution is licensed under
the MIT License and is covered by [DISCLAIMER.md](../DISCLAIMER.md).
