# Tracked root scoop on the soft note and the fast run

Question: why does the tracked root climb and snap back on `mandolin_single_note_soft` and
`mandolin_fast_run`? Method: `asperitas-cli trace` of each clip with `root_source=2` (soft `root_hz=110`,
fast `root_hz=440`, as in `audio/review/modulation.toml`), then runs of consecutive voiced blocks
(confidence at least 0.8) with the same snapped semitone. The tracker estimate arrives once per four
32-frame blocks (2.67 ms at 48 kHz), so runs come in multiples of 4 blocks.

Result: the hypothesis is confirmed. Wrong estimates pass the 0.8 gate with high confidence and, before
the guard, each retargeted the root at once.

Soft note (A4, semitone 69, 4501 blocks):

| Blocks | Time | Estimate | Confidence | Run |
|---|---|---|---|---|
| 2515-2706 | 1.68 s | 81 (880 Hz, octave up) | 0.91 and up | 192 blocks, 128 ms |
| 2707-2714 | 1.81 s | 69, 81 alternating | 0.9 and up | 4 blocks each |
| 2951-2954, 3031-3038 | 1.97-2.02 s | 50, 57 | 0.81 | 4 and 8 blocks |
| 3771-4130 | 2.51-2.74 s | 81, 45, 41, 50 alternating with 69 | 0.8 to 0.96 | 4 to 36 blocks |

Unguarded, the root reached 80.98 semitones (880 Hz) and fell to 41.0 over the note.

Fast run (notes 57, 59, 60, 61, 62, 64, 66, 67, 68, 69): at blocks 495-562 (0.33 s) the estimate is 72, 13
semitones above its neighbours, for 68 blocks (45 ms) at confidence 0.81 and up, between the real notes 59
and 60. The root reached 70.65 semitones. The real notes last 32 to 192 blocks; the shortest are 61
(40 blocks, 27 ms) and 67 (32 blocks, 21 ms), and all steps between them are within 2 semitones.

Chord (G3, root 196 Hz): the estimate alternates between 50 and 38 (an octave apart) in runs of 4 to
1856 blocks; the root ranged 38 to 55 semitones unguarded.

Choice from the numbers: no single hold time separates the 45 ms spurious 72 from the 21 ms real note,
but the real steps are small and the spurious ones are leaps. Steps of at most 7 semitones need 10 ms
(15 blocks); leaps need 170 ms (255 blocks), above the 128 ms octave run. The first target after tracking
starts needs only 10 ms because the manual root is not a played note.

Guarded, same traces: the soft note root stays at 69 after the initial glide from 110 Hz (the 45 at the
start is the manual root); the fast run root ranges 57 to 69 with no 72 excursion; the chord root ranges
50 to 55 (the manual root to the first confident note), with the 38 flips gone. The tracker output and
`pitch-corpus` are unchanged because the tracker is. The guard cannot reject a wrong estimate that holds
longer than its time.
