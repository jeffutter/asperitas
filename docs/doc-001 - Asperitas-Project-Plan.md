---
id: doc-001
title: Asperitas Project Plan
type: specification
created_date: '2026-08-01 05:43'
updated_date: '2026-12-28 20:00'
---
# Asperitas - Project Plan

A musically-interactive audio effect for acoustic and clean electric instruments
(mandolin, octave mandolin, upright bass, bass guitar, jazz guitar), built in Rust for
the Electro-Smith Daisy Seed3 hosted in a Daisy Pod.

Hardware and ecosystem facts live in `docs/reference/` and are linked from `CLAUDE.md`. How the
repo is built and gated lives in `docs/development.md`. This document is the *plan*: decisions,
architecture and milestones, kept short and updated as work lands.

---

## 1. Decisions

| Question | Decision | Status |
|---|---|---|
| v1 effect | **Sympathetic resonator** - a bank of tuned comb/bandpass resonators excited by the input, Rings-like | Built and running in firmware `main`; not yet played with an instrument (ASP-162) |
| DSP approach | **Hand-written in `asperitas-dsp`**, `no_std`, no DSP crate dependency. Transliterating specific Mutable Instruments algorithms stays an option where their exact character is wanted | Holds. (`dasp` was considered and is not used.) |
| Board bring-up | **Rust-only.** C++ is not a fallback: libDaisy has no Seed3 support | Done. `daisy-embassy` Seed3 support (PR #80) merged; the build tracks `master` with the `seed3` feature, no SHA pin |
| Control surface | **Daisy Pod** - 2 knobs, encoder + click, 2 buttons, 2 RGB LEDs | Done (`asperitas-pod`, firmware `main`) |
| Debug | Flash by DFU over the onboard USB-C, or by ST-Link on the SWD pads. Log over the framed USB console or `defmt`/RTT | Both routes work; see `docs/reference/daisy-seed3.md` |
| Desktop tooling | WAV CLI first, then a live `cpal` host with a thin `crossterm` knob view, then analysis, then CPU-cost harness | CLI done; analysis lives in `asperitas-measure`; live host done (M4); CPU cost is measured on the board by the `costbench` firmware binary |
| Test corpus | Real instrument recordings committed to git, alongside synthetic signals | Done (`audio/`) |
| CI | `lefthook` locally and GitHub Actions, all executing `scripts/gates.sh` at ascending tiers | Done; see `docs/development.md` |

### Assumptions

- **48 kHz, 32-sample blocks, `f32` internally** (`BLOCK_LENGTH` in `firmware/src/audio.rs`).
  The codec can do 192 kHz/32-bit; there is no musical reason to pay for it.
- **Mono in, stereo out.** The instruments are mono sources; a resonator bank wants stereo spread
  on the output. The frame type is stereo throughout, so this is a policy, not a constraint.
- **`proptest`, not `quickcheck`**, for property tests.
- **Two Cargo workspaces**, host and firmware (see section 2).

---

## 2. Architecture

The organising principle: **the DSP knows nothing about the hardware.**

### Crate map

```
asperitas/
├── crates/                      # host workspace; the no_std ones also build for firmware
│   ├── asperitas-dsp/           # no_std. Processor trait, filter, gain, smoothing, the Asperitas
│   │                            #   patch, replay effect stage, stimulus generators
│   ├── asperitas-wire/          # no_std wire protocol: framed console records, CTL commands
│   ├── asperitas-logging/       # device logging: backends, USB CDC console, panic handler, LEDs
│   ├── asperitas-pod/           # Pod control surface drivers and the pure ControlDecoder
│   ├── asperitas-replay/        # QSPI-to-callback ping-pong staging for replaying captured audio
│   ├── asperitas-host/          # host tooling for the wire protocol (std)
│   ├── asperitas-live/          # real-time desktop runner of the effect over cpal (`asperitas-live`)
│   ├── asperitas-rig/           # host capture runner: `asperitas-rig` binary, session sidecars
│   ├── asperitas-measure/       # host analysis of rig captures against limits
│   └── asperitas-cli/           # offline WAV processing through the dsp crate
├── firmware/                    # SEPARATE workspace, thumbv7em-none-eabihf: main plus rig,
│                                #   blinky, ledtest, podtest and panictest bins
├── audio/                       # instrument clips, goldens, committed rig captures
├── docs/reference/              # hardware and ecosystem findings
└── docs/development.md          # nix, gates, hooks, CI
```

**Two workspaces, deliberately.** A single workspace cannot cleanly hold both host and
`thumbv7em` targets: `forced-target` is unstable and a workspace-wide `[build] target` breaks the
host crates. `firmware/` is excluded from the root workspace and carries its own
`.cargo/config.toml`. Nothing reaches it by default, so `scripts/gates.sh` gives it its own fmt,
cross-clippy and cross-compile gates.

### The `Processor` boundary

Every other piece is organised around `Processor` in `crates/asperitas-dsp/src/processor.rs`:
`set_sample_rate`, `set_params`, per-sample `tick`, `reset`, and a provided in-place
`process_block`. The design notes still hold:

- **`tick` is the primitive; `process_block` is provided.** Implementers write the simple thing.
- **Parameters are an associated type, not a bag of floats.** The DSP owns parameter semantics
  (ranges and curves, `ParamSpec`); the caller owns the physical mapping.
- **No allocation, no `Result`.** Clamp, saturate, make degenerate values ordinary ones.
- **Smoothing lives inside processors**, so no host reimplements it.

---

## 3. Milestones

### M0 - Scaffold: done
Nix flake dev shell, two-workspace skeleton, lefthook, CI, all driven by `scripts/gates.sh`.

### M1 - First light on device: done
Blinky over DFU, audio passthrough with the `seed3` feature, USB CDC logging, plus the RTT route
through a probe.

### M2 - DSP spine and offline tooling: done
`Processor` trait, gain and one-pole filter, property and golden tests, the WAV CLI.

### M3 - Pod integration: done
Pod pin map, ADC knobs, encoder, buttons and LEDs; `Asperitas` wired into the firmware audio
callback with the knobs driving cutoff and gain. Hardware sign-off tracked in the tickets.

### Measurement rig and host control: done / ongoing
Not in the original plan. A framed USB console (`asperitas-wire`, `asperitas-logging`), a rig
firmware that plays stimuli or replays captured audio through the effect stage, the host capture
runner (`asperitas-rig`) and the analysis crate (`asperitas-measure`). This is how the device is
verified without ears; committed captures live in `audio/captures`. Open work is tracked as
tickets, notably the HUMAN bench runs.

### M4 - Live desktop iteration: done
A `cpal`-backed live host so sound design stops requiring a flash cycle. Scope:

- **Crate:** `asperitas-live`, in the root workspace: a `cpal` backend running `Asperitas`, with a
  looping WAV (the corpus clips) or live line-in as the source. Host-only; nothing reaches
  `firmware/`.
- **Live knob control:** a thin terminal view on `crossterm` alone (no `ratatui`): the two knobs on
  the keyboard, a value readout in normalised and real units, a quit key. No layout work. Startup
  flags set the initial `Controls` with the same `key=value` syntax as `asperitas-cli --params`.
  Revisit `ratatui` only if M5's extra controls make layout real work.
- **Shared parameter model:** three surfaces map to the same effect: the Pod knob mapping,
  `asperitas-cli --params`, and `CTL SET` (with `CTL FX` selecting the stage). "Same as the device"
  means exactly one definition: `asperitas-dsp`'s `Controls` (normalised knobs in `[0, 1]`) and the
  `ParamSpec` tables, with every host translating its own input into `Controls` and nothing else.
  The live host is the fourth surface and follows the same rule.
- **Block alignment:** the device applies `Controls` once per 32-frame block. The live host latches
  control changes on the same 32-frame grid counted from stream start, whatever buffer size the
  OS hands it, so a knob move lands on the sample it would on the device.
- **Exit criterion:** the live host and the device, given the same `Controls` and input, produce
  the same output within float tolerance. Shown in two halves: a host test that the live engine
  matches `asperitas-cli process` (and the no_std `ReplayFx` the rig firmware runs) bit for bit at
  any host buffer size, and a bench rerun of the rig excerpt comparison (`asperitas-measure analyze
  --excerpt`) at the same settings. The bench half is limited by the analog loopback, so its
  tolerance is the comparison's documented residual limit, not float precision; the float claim
  rests on the device and the host running the same `asperitas-dsp` code.
- **Outcome:** both halves shown (`captures/ASP-141.6/`, the live equivalence tests), and the
  corpus clips were listened to through `asperitas-live --record`. Not done: an instrument on a
  real line-in (the dev Mac has no line input) and a by-ear comparison against the Pod running
  `main`; neither is ticketed.

### M5 - The resonator: done on the board, not yet played with an instrument
A resonator `Processor` (comb/bandpass bank, excitation shaping, damping and structure controls,
stereo spread) with its own `Params`, added beside `Asperitas` rather than replacing it. Golden
regression tests against the committed corpus; impulse and frequency response output from the CLI
or `asperitas-measure` to see what the bank does. The tuning model, voice budget, Pod mapping and
default voicing are decided in
[decision-001](../backlog/decisions/decision-001%20-%20M5-resonator-tuning-voices-and-pod-mapping.md).

### M6 - Musical interactivity: done on the board, not yet played with an instrument
Envelope follower and the smoothed random-walk modulation source, modulating resonator
parameters. This is what separates the project from a static filter bank. Pitch tracking from the
input, driving the resonator's root note, is the owner's end goal for the tuning model and belongs
here (see decision-001). Routing, Pod mapping and tracked-root behaviour are in
[decision-002](../backlog/decisions/decision-002%20-%20M6-modulation-routing-pod-mapping-and-tracked-root.md).
- **Outcome (M5 and M6):** the rig captures on the Seed3 match the offline render (fixed settings,
  a damping and structure sweep, and tracked root with modulation; `captures/ASP-151.14/`). The worst
  block, 599 us, is within the 600 us budget of decision-001, which leaves no room for added load
  without cutting cost first (that cut
  has since been made, see M7). `main` with the resonator has been run on the board, but the full
  check of Pod controls, LEDs and tracking a live instrument is still open: ASP-162.

### M7 - Polish and hardware
CPU-cost harness and headroom work, preset save/recall to QSPI flash, and only then enclosure,
footswitch, jacks and true bypass.
- **Done:** the `costbench` harness and the cut to a 500 us worst block (ASP-163), and preset
  save/recall on the Pod (ASP-164, see
  [daisy-pod.md](reference/daisy-pod.md#presets)).
- **Open:** the pedal hardware (ASP-165).

---

## 4. Testing strategy

Four layers, each catching what the others cannot.

- **Property tests (`proptest`):** output finite and bounded for any legal parameters; silence in,
  silence out once tails decay; `reset()` idempotent and deterministic; `process_block` agrees
  with repeated `tick`; parameter changes never produce discontinuities above a threshold (the
  test that catches missing smoothing).
- **Golden-file regression:** frozen output for an input plus parameter set, regenerated
  deliberately and never automatically. A golden diff means "listen before accepting".
  Corpus clips are short (2-5 s), mono, 48 kHz.
- **Unit tests:** coefficient computation, parameter curves, wire framing, decoders.
- **Analysis output:** impulse, frequency, RMS and spectrogram dumps, because seeing a DSP bug is
  easier than hearing it.

**Device-free first.** New DSP work must be exercisable on the host before it touches the board:
runnable from `asperitas-cli` on a WAV, covered by host tests, and checkable by measurement
(`asperitas-measure`) without listening. The device and the rig then confirm the same code, not
discover it. Anything a person has to judge by ear is delivered as rendered clips and plots for
asynchronous review, not as a live bench session.

**Not automated:** anything needing a person at the board - hearing the result, pot jitter on a
real Pod, real instruments. Device behavior that can be measured goes through the rig instead;
`HUMAN:` acceptance criteria record the rest. Compiling is not evidence.

---

## 5. Risks

| Risk | Severity | Mitigation |
|---|---|---|
| Gain staging mistaken for DSP bugs | Medium | Pod input is line level, not hi-Z (`docs/reference/daisy-pod.md`). Use a DI/preamp; compare device against the CLI on identical source |
| No prior DSP experience | Medium | Analysis output makes behavior visible; a comb filter is a delay line plus feedback, so resonators are a gentle first algorithm |
| CPU headroom exhausted late | Medium | The CPU-cost harness is in M7; pull it forward if voice counts get ambitious |
| Committed audio corpus bloats the repo | Low | Short mono clips, deliberate regeneration only |
| Two-workspace friction | Low | Firmware has its own gates; residual gaps are listed in `docs/development.md` |

---

## 6. Deliberately deferred

- Enclosure, footswitch, true bypass, jacks, pedal versus desktop box - after M7.
- Transliterating Mutable Instruments algorithms versus staying hand-written.
- MIDI, SD card, and preset management beyond simple QSPI save/recall.
- Other effect directions in `idea.md` (call-and-response looper, chord-aware harmonizer, granular
  wash). The `Processor` boundary keeps these cheap: new implementations, not new architectures.
