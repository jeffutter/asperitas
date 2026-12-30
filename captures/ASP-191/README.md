# Cost of the echo and reverb beside the drone

`FEATURES=drone scripts/cost-bench.sh` on the board, 2026-12-30: `costbench`, default controls, no
audio running. Per block of 667 us, mean / worst:

| Part | SDRAM uncached | SDRAM cached |
|---|---:|---:|
| `echo` | 264 / 373 us | 139 / 196 us |
| `reverb` | 336 / 345 us | 167 / 182 us |
| `pad` | 162 / 164 us | 162 / 162 us |
| the three in one block (`room`) | 761 / 879 us | 468 / 527 us |

It does not fit yet. The drone's whole callback was 352 to 360 us on its own
([daisy-pod.md](../../docs/reference/daisy-pod.md#drone-cost-and-timing-on-the-board)), so with the
cached figures the echo and reverb would take it to roughly 740 us (an estimate: a sum of
separate measurements).
