## Summary

<!-- What changed and why. -->

## Hardware

<!-- A green test run is not device acceptance. -->

- [ ] No device was flashed, reset, or rescued for this change
- [ ] A named hardware campaign was authorized, with evidence recorded

## Verification

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- [ ] `cargo test --workspace --all-targets`
- [ ] `swift test` (when Swift SDK or Rust/Swift wire behavior changes)
