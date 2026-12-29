# Pedal drone on the board

Taken 2026-12-29 by an agent. The results are in
[daisy-pod.md](../../docs/reference/daisy-pod.md#drone-cost-and-timing-on-the-board).

**These captures hold no audio verdict.** The loopback carried no signal: every drone report here is a
FAIL for want of one, not a judgement of the pad. Two lines of evidence say it is not the drone:

- `no-signal-baseline-586b7ff` is firmware from before the drone stage, playing the same clip in bypass.
  It recorded noise too, under 1 LSB RMS.
- In every drone run `EXCPLAY` says the clip reached the DAC encoder intact (`clean=1`, CRCs equal).

What they do show is the timing, because the drone listens to the clip itself and not to the cable:
`CAPSTAT`, `EXCPLAY`, `DRONEPAD` and the `rig: root analysis` lines.

| Capture | Clip | Script |
|---|---|---|
| `rig-note-press` | `mandolin_single_note_soft` | `note-press.txt` |
| `rig-note-wait` | same | `note-wait.txt` |
| `rig-note-press-default-swell` | same | `note-press-default-swell.txt` |
| `rig-run-press` | `octave_mandolin_fast_run` | `run-press.txt` |
| `rig-strum-wait` | `chords/01_Gs_maj_p02` | `strum-wait.txt` |
| `rig-strum-press` | same | `strum-press.txt` |
| `rig-no-signal-baseline-586b7ff` | `mandolin_single_note_soft` | none, bypass |

The drone runs are firmware `4b7cf8c`, built with
`ASP_RIG_CAPTURE_SECONDS=10 ASP_RIG_EXCERPT_SLOT=<n> make build BINARY=rig LAYOUT=bootloaded FEATURES="seed3 stim-excerpt drone"`.
Slot 0 holds the single note, 2 the run and 3 the strum.

- `main-before`, `main-press`, `main-after`: `main` with `seed3 drone` at `4b7cf8c` plus
  `main-instrumentation.diff`, which logs `AUDIO_EXIT`, the LED 2 pins and the stack use. Between the
  first and the last, `asperitas-rig override --knob 3 --value 1 --duration 5` pressed the pedal.
- `rig-stack.txt.zst`: stack use of the drone `rig` build, logged the same way during `run-press.txt`.

`asperitas-measure analyze` works out its reference from the drone's current controls and defaults. The
drone runs here set seven knobs and used an earlier voicing, so it cannot judge them: retake them with
the firmware and the tool from the same commit.

The scripts name the envelope controls `swell_ms` and `fade_ms`. They are now `attack_ms` and
`release_ms`: rename them before a script is played again.

## Repeating them with a signal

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
