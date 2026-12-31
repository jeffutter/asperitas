# Vendored daisy-embassy

- Upstream: <https://github.com/daisy-embassy/daisy-embassy>
- Revision: `ca9bcc9ce93e70f85670e7ad066811c923ce1918`
- Copied: `Cargo.toml`, `build.rs`, `memory.x`, `LICENSE`, `src/`
- Used through the `[patch]` section of `firmware/Cargo.toml`

Differences from upstream:

- `Cargo.toml` has no `[workspace]`, `[[example]]`, `[dev-dependencies]` or `[profile.*]` sections.
- `src/flash.rs`: `write_async` and `erase_async` return `Err(FlashTimeout)` when the chip does not
  clear its write-in-progress bit in time. Upstream panics there.

This copy goes away once upstream returns that error. The write-up for upstream is
[docs/upstream/daisy-embassy-flash-timeout.md](../../docs/upstream/daisy-embassy-flash-timeout.md).
