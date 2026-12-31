# The drone's display on the board

Taken 2026-12-30 by an agent, loopback cable in, no display panel known to be connected (the link only
transmits, so the firmware cannot tell). Results in
[daisy-pod.md](../../docs/reference/daisy-pod.md#echo-cost-on-the-board).

- `main-gate`: `main` with `seed3 drone display`, `asperitas-rig override --knob 3 --value 1
  --duration 45`, which holds the pedal. The screen is still but for the load line.
- `main-redraw`: the same with `main-redraw-instrumentation.diff`, which changes the load line at every
  snapshot, so the screen is drawn 20 times a second, and logs the frames. The runner discarded about a hundred
  bytes at attach, so its own verdict is `fail` on that count; the load lines themselves are whole.
- `rig-note-wait`, `rig-run-press`, `rig-strum-press`: `rig` built with
  `ASP_RIG_CAPTURE_SECONDS=10 ASP_RIG_EXCERPT_SLOT=<0|2|3> make build BINARY=rig LAYOUT=bootloaded FEATURES="seed3 stim-excerpt rig-echo display"`,
  each run with `asperitas-rig session --probe-reset --fx-f 3` and the script of the same name in
  [`../ASP-178.2/`](../ASP-178.2/README.md). The display load draws the drone's home screen every 50 ms.
- `rig-run-press-5ms`: slot 2 with `ASP_RIG_DISPLAY_PERIOD_MS=5` as well, which draws about 200 frames a second.

The `rig` captures carry no audio verdict: the offline render has no echo.
