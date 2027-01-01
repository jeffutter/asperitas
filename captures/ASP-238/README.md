# Bit-exact performance changes, measured on the board

2026-12-31, Seed3 in the Pod, bootloaded layout, loopback cable in. Before is `795eb5d` (the commit
ahead of the first performance change), after is `866e8b8`. Other fixes landed between them too.
Microseconds per 32-frame block of 667 us.

## `FEATURES=drone scripts/cost-bench.sh` (mean / worst)

| Part | Before | After |
|---|---:|---:|
| `tracker` | 113 / 168 | 105 / 152 |
| `bank` | 191 / 300 | 190 / 299 |
| `excitation` | 20 / 21 | 11 / 12 |
| `total` (resonator callback) | 387 / 503 | 366 / 480 |
| `pad` | 153 / 155 | 123 / 124 |
| `echo` | 79 / 117 | 79 / 117 |
| `reverb` | 88 / 98 | 83 / 90 |
| `room` (pad, echo, reverb) | 319 / 361 | 285 / 327 |

## `rig` worst block (`max_block_us`)

| Run | Before | After |
|---|---:|---:|
| drone, echo, display: note-wait (slot 0) | 556 | 499 |
| drone, echo, display: run-press (slot 2) | 570 | 514 |
| drone, echo, display: strum-press (slot 3) | 555 | 503 |
| resonator, tracked (slot 2) | 504 | 490 |

The drone runs are built and driven as in [ASP-199](../ASP-199/README.md), whose worst blocks were
545 to 571 us. The resonator run is the automation in [ASP-218](../ASP-218/README.md). The `rig`
captures carry no audio verdict here. `main` was not measured.
