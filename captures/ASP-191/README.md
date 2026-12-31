# Cost of the echo and reverb beside the drone

`FEATURES=drone scripts/cost-bench.sh` on the board, 2026-12-30: `costbench`, default controls, no
audio running. Per block of 667 us, mean / worst:

| Part | SDRAM uncached | SDRAM cached |
|---|---:|---:|
| `echo` | 264 / 373 us | 139 / 196 us |
| `reverb` | 336 / 345 us | 167 / 182 us |
| `pad` | 162 / 164 us | 162 / 162 us |
| the three in one block (`room`) | 761 / 879 us | 468 / 527 us |

With these it did not fit: the drone's whole callback was 352 to 360 us on its own
([daisy-pod.md](../../docs/reference/daisy-pod.md#drone-cost-and-timing-on-the-board)).

## After running the reverb and echo at half rate

Same build and settings, SDRAM cached, mean / worst:

| Part | Full rate | Half rate |
|---|---:|---:|
| `echo` | 139 / 196 us | 71 / 101 us |
| `reverb` | 167 / 182 us | 88 / 94 us |
| `pad` | 162 / 162 us | 162 / 162 us |
| `room` | 468 / 527 us | 320 / 352 us |

With the drone's callback the echo and reverb would now take it to about 555 us worst (an estimate:
a sum of separate measurements, not yet run together in `main`).

## Echo and reverb beside the drone

Taken 2026-12-30 by an agent; results in [daisy-pod.md](../../docs/reference/daisy-pod.md#echo-cost-on-the-board).

- `rig-note-wait`, `rig-run-press`, `rig-strum-press`: `rig` built with
  `ASP_RIG_CAPTURE_SECONDS=10 ASP_RIG_EXCERPT_SLOT=<0|2|3> make build BINARY=rig LAYOUT=bootloaded FEATURES="seed3 stim-excerpt rig-echo"`,
  each run with `asperitas-rig session --probe-reset --fx-f 3` and the script of the same name in
  [`../ASP-178.2/`](../ASP-178.2/README.md). They carry no audio verdict: the offline render has no echo.
- `main-gate`: `main` with `seed3 drone`, loopback connected, `asperitas-rig override --knob 3 --value 1
  --duration 45`.
  The runner discarded a few dozen bytes at attach, so its own verdict for this run is `fail` on that
  count; the load lines themselves are whole.
