# Pedal drone on the board

Taken 2026-12-29 by an agent. The results are in
[daisy-pod.md](../../docs/reference/daisy-pod.md#drone-cost-and-timing-on-the-board).

Each `rig` capture has an `analyze` report against the offline render. The single note and strum runs
pass; the fast run misses one limit ([below](#the-fast-run)). `rig-no-signal-baseline-586b7ff` and the
`main-*` captures were taken without a loopback signal and carry no audio verdict.

| Capture | Clip | Script |
|---|---|---|
| `rig-note-press` | `mandolin_single_note_soft` | `note-press.txt` |
| `rig-note-wait` | same | `note-wait.txt` |
| `rig-note-press-default-swell` | same | `note-press-default-swell.txt` |
| `rig-run-press` | `octave_mandolin_fast_run` | `run-press.txt` |
| `rig-strum-wait` | `chords/01_Gs_maj_p02` | `strum-wait.txt` |
| `rig-strum-press` | same | `strum-press.txt` |
| `rig-run-patch-control` | `octave_mandolin_fast_run` | none, patch at full cutoff |
| `rig-no-signal-baseline-586b7ff` | `mandolin_single_note_soft` | none, bypass |

The `rig` runs are firmware `e213026`, built with
`ASP_RIG_CAPTURE_SECONDS=10 ASP_RIG_EXCERPT_SLOT=<n> make build BINARY=rig LAYOUT=bootloaded FEATURES="seed3 stim-excerpt drone"`.
Slot 0 holds the single note, 2 the run and 3 the strum.

- `main-before`, `main-press`, `main-after`: `main` with `seed3 drone` at `4b7cf8c` plus
  `main-instrumentation.diff`, which logs `AUDIO_EXIT`, the LED 2 pins and the stack use. Between the
  first and the last, `asperitas-rig override --knob 3 --value 1 --duration 5` pressed the pedal.
- `main-load`: the processor load of `main` with `seed3 drone` at `e213026` plus
  `main-load-instrumentation.diff`, which logs the load once a second, adds a quiet 220 Hz test note every
  8 s and holds the pedal from 9 s to 13 s of every 16 s. It was taken with the loopback connected.
- `rig-stack.txt.zst`: stack use of the drone `rig` build, logged the same way during `run-press.txt`.

The `main-*` captures are firmware `4b7cf8c`.

## The fast run

`rig-run-press` fails on residual peak, -10.2 dB against a -15 dB limit, at sample 10517 (219 ms in).
`rig-run-patch-control` plays the same clip with the drone switched out (patch effect, filter wide open) and
misses at the same sample (-10.4 dB), and the run without its filter sweep reads -10.3 dB. The miss is
therefore how the loop, or the comparison's model of it, treats that transient of this clip.

## Negative control

`analyze` of `rig-note-press` with `--reference-script never-press.txt` fails (alignment slip), as it should.

## Repeating them

Connect one Pod output jack to the input jack with a stereo 3.5 mm cable. For each slot, build as above,
flash, and run each script of that slot:

```sh
asperitas-rig session --device <console> --probe-reset --fx-f 3 --max-seconds 60 \
  --out <name>.console.zst automation captures/ASP-178.2/<script>.txt
asperitas-measure analyze <name>.console.zst --excerpt <clip>.wav
```

`analyze` must pass, and must fail with `--reference-script` naming a script that never presses.

## Attribution

`chords/01_Gs_maj_p02` is adapted from *GuitarSet* by Qingyang Xi, Rachel M. Bittner, Johan Pauwels,
Xuzhou Ye and Juan P. Bello, [doi:10.5281/zenodo.3371780](https://doi.org/10.5281/zenodo.3371780),
licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Changes made: see
[audio/README.md](../../audio/README.md#attribution); here the pedal drone was also added to it.
