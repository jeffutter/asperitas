# Rust Daisy Stack - Ecosystem Reference

Last reviewed 2026-10-18 against `firmware/Cargo.lock`. **This file describes a fast-moving
situation**, especially the Seed3 support status below. Re-check before relying on it. Stable hardware facts
live in [daisy-seed3.md](./daisy-seed3.md).

## Board support: use `daisy-embassy`

[`daisy-embassy`](https://github.com/daisy-embassy/daisy-embassy) is the primary BSP and
is linked from Electro-Smith's own software page. Built on the Embassy async runtime.
Provides a `new_daisy_board!` macro that moves `embassy_stm32::Peripherals` into typed
builders (`AudioPeripherals`, `FlashBuilder`, …).

Board selection is by Cargo feature:

| Feature | Board | Codec |
|---|---|---|
| `seed` | Seed Rev4 | AK4556 |
| `seed_1_1` | Seed Rev5 | WM8731 |
| `seed_1_2` | Seed Rev7 | PCM3060 |
| `patch_sm` | Patch SM | PCM3060 |
| `seed3` | Seed3 | TAC5242 |

The firmware builds a vendored copy, `vendor/daisy-embassy` (`0.2.3` at `ca9bcc9`), selected by the
`[patch]` section of `firmware/Cargo.toml`. It differs from upstream in one behaviour: the flash
driver's `write_async` / `erase_async` return `FlashTimeout` where upstream panics, so a slow chip
during a preset save does not take down `main`. Upstream master (`537f521`) still panics. See
[`vendor/daisy-embassy/VENDORED.md`](../../vendor/daisy-embassy/VENDORED.md) and the
[upstream write-up](../upstream/daisy-embassy-flash-timeout.md).

The audio API is a callback over a block:

```rust
interface.start_callback(|input, output| {
    output.copy_from_slice(input);
}).await
```

Useful examples in the repo: `blinky.rs`, `passthrough.rs`, `triangle_wave_tx.rs`,
`looper.rs`, `sdram.rs`, `flash.rs`, `usb_serial.rs`, `usb_midi.rs`, `usb_uac.rs`.

## Seed3 support status — PR #80 (merged)

**PR [#80](https://github.com/daisy-embassy/daisy-embassy/pull/80) — "Add Daisy
Seed3 TAC5242 support" — merged `2026-08-01T14:20:54Z`.**

The `seed3` feature is now on master, so the vendored revision needs no unmerged work.

Issue [#79](https://github.com/daisy-embassy/daisy-embassy/issues/79) tracks broader
Seed3 support. The author's own hardware verification — **on a Seed3 in a Daisy Pod**,
the same configuration as this project — confirmed:

- board boots and resets reliably
- Pod buttons, encoder, LEDs and both knobs work
- USB connects and reconnects correctly
- SDRAM passes a bounded destructive test (all 32 data bits, power-of-two offsets for
  address aliasing, 4096 values across the full 64 MiB, cache maintenance before
  readback)
- stereo in and out at 48 kHz with correct left/right channels
- line-out to line-in loopback passes stereo audio repeatably

**Block size is fixed at 32 samples, not 48.** `src/audio.rs` hardcodes `pub const BLOCK_LENGTH: usize = 32;`; it is not a field on `AudioConfig` (which only exposes `fs: Fs`), so a different block size needs a patch to daisy-embassy. This diverges from libDaisy's 48-sample default for the Pod and matters for tight feedback or delay paths.

## Alternative / superseded BSPs

- [`zlosynth/daisy`](https://github.com/zlosynth/daisy) — sync (non-async), `no_std`,
  `embedded_hal`-based. One of the foundations daisy-embassy was built from. Still
  maintained. Reasonable fallback if Embassy's async model proves a poor fit.
- [`electro-smith/libdaisy-rust`](https://github.com/electro-smith/libdaisy-rust) —
  last pushed 2025-03; effectively dormant.
- [`antoinevg/daisy_bsp`](https://github.com/antoinevg/daisy_bsp) — the ~2020–2022
  generation. Out of date; this is most likely the "old Rust project" already
  encountered.

## DSP libraries

**There is no Rust equivalent of DaisySP.** No 1:1 port exists, and none is in progress.

- [`dasp`](https://github.com/RustAudio/dasp) (RustAudio) — low-level PCM primitives:
  ring buffers, interpolation, signal combinators, frame/sample traits. A foundation
  rather than a module library. `no_std` capable. Not used here: `asperitas-dsp` is hand-written
  and depends only on `libm`.
- `fundsp` — general-purpose, combinator-based graph API with batteries included.
  Active community. `no_std` behaviour on a 480 MHz M7 with hard-float is unverified.
- `valib` — smaller, newer, musical-DSP-focused building blocks.
- `hexodsp` — fuller modular DSP / audio-graph library, built for the HexoSynth plugin;
  `no_std` compatibility not confirmed.
- [`mi-plaits-dsp-rs`](https://github.com/sourcebox/mi-plaits-dsp-rs) — a genuine native
  Rust port of Mutable Instruments Plaits, `no_std` compatible. Plaits is a synth voice,
  not a texture processor, so it does not cover Clouds/Rings-style effects.
- **No Rust port of Clouds or Rings exists.** Building either means writing it from
  scratch informed by the original C++ in
  [`pichenettes/eurorack`](https://github.com/pichenettes/eurorack), which is reportedly
  short and readable.

## Display crates

Used by the firmware's `display` feature (see [display.md](./display.md)):

- `ssd1306` 0.10 - panel driver on `embedded-hal` 1.0. It does not name the SSD1309, and sends the
  SSD1306 charge pump command (8Dh), which the SSD1309 datasheet v1.1 does not list. Not tried on a
  panel yet.
- `embedded-graphics` 0.8 - all drawing, in `asperitas-ui`.
- `embedded-hal-bus` 0.3 - wraps the SPI and its chip select as the device `ssd1306` takes.

## Host-side crates

Those the workspace `Cargo.toml` files actually depend on:

- `hound` - WAV read/write for the offline CLI and golden-file tests
- `proptest` - property testing
- `rustfft` - spectral analysis in `asperitas-measure`
- `ruzstd` - decoding zstd-compressed text captures
- `serde_json`, `tempfile` - sidecar files and test scratch space

## Toolchain

- Target: `thumbv7em-none-eabihf` (Cortex-M7F, hard float)
- `probe-rs` / `cargo-flash` — built by the flake from **probe-rs main** (commit `5214b96`,
  `0.32.0-unstable-2026-10-11`); nixpkgs' 0.32.0 is not used. Flashes over an ST-Link and streams `defmt`/RTT; drives the
  `probe-*` targets in `firmware/Makefile`. Takes the release **ELF** plus `--chip ASPERITAS_H750IB --chip-description-path asperitas-h750.yaml`,
  not the `.bin` that `dfu-util` uses, because frames and backtraces decode from the ELF's
  `.defmt` section and DWARF. That DWARF has to be full debug info for locations: at `false`, `1`
  or `line-tables-only` it decodes a `defmt` stream with no file or line attached and prints
  "Insufficient DWARF info; compile your program with `debug = 2` to enable location info.", so
  `firmware/Cargo.toml` ships `debug = 2` (measured 2026-09-12; the warning precedes probe
  discovery, which is why one boardless `probe-rs attach … --non-interactive --list-rtt` is the
  check). Verified on the bench: attach, flashing, RTT and `--connect-under-reset`. **Why main:** upstream PR #4441 is merged there; stock 0.32.0 never halts a
  Cortex-M under `--connect-under-reset` unless an earlier session left `DHCSR.C_DEBUGEN` set,
  and on this board's renamed chip entry that means it always fails. Switch back to nixpkgs'
  `probe-rs-tools` once a release containing #4441 reaches the pinned nixpkgs. Commands and caveats:
  [flashing.md](./flashing.md#st-link-probe)
- `dfu-util` — probe-free flashing over the Seed3's USB-C; see
  [flashing.md](./flashing.md#dfu)
- `cargo-binutils` / `llvm-tools` — `objcopy` to produce the raw `.bin` DFU needs
