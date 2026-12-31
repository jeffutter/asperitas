# Echo

Reverse echoes with octaves: what was just played comes back backwards, with copies an octave up and an
octave down mixed in.

`Echo` in `crates/asperitas-dsp/src/echo.rs` is the effect. `DroneEcho` in `drone_echo.rs` runs it
beside the [pedal drone](pedal-drone.md) on the same input: the output is input plus pad plus echoes,
and the echo never hears the pad. The pedal holds both ([below](#the-pedal)). Both are `no_std` and allocation-free, behind the cargo feature
`echo` (`DroneEcho` also needs `pedal-drone`; `std` implies both; off by default so firmware images
that do not use it do not shift). The firmware does not use it yet.

## Controls

| key | range | taper | default | |
|---|---|---|--:|---|
| `echo_on` | 0 or 1 | step only | 1 | 0 stops recording and feedback; what is in the line plays out |
| `echo_mix` | 0 to 1 | linear | 0.5 | level of the echoes; the dry signal is always at unity |
| `echo_length_ms` | 100 to 1600 ms | log | 1000 | length of one reversed grain |
| `echo_feedback` | 0 to 0.95 | linear | 0.6 | how much of the echoes is recorded again |
| `echo_width` | 0 to 1 | linear | 0.7 | how far from the centre the echoes land |
| `echo_octaves` | 0 to 1 | linear | 1 | how much of the echo is its octaves |
| `echo_smear` | 0 to 1 | linear | 1 | how far attacks are blurred in time |
| `echo_soften` | 0 to 1 | linear | 0.7 | how much the attack is ducked before it is recorded |
| `echo_drift` | 0 to 1 | linear | 0.7 | how far the echo and its octaves drift in pitch |

At `echo_octaves` 0 there is only the echo itself; at 1 there are only the octaves, each at 0.5; in
between the three share, so the sum of their levels stays 1.

A change of length takes effect in the grain that is playing. A change of width counts from the next
grain on. The filter corners, crossfade, flutter and defaults are first guesses that have not
been judged by ear.

## The reverb

In `drone-echo` a plate reverb (Dattorro, "Effect Design, Part 1", 1997) hears the pad and the
echoes, never the dry signal, so what is played with the pedal up stays dry. Its method, guarantees
and buffer (`REVERB_BUFFER_SAMPLES`, 128 KiB) are in the module docs of `reverb.rs`.

| key | range | taper | default | |
|---|---|---|--:|---|
| `reverb_mix` | 0 to 1 | linear | 0.5 | level of the reverberation, added to the pad and echoes |
| `reverb_decay` | 0 to 0.95 | linear | 0.75 | how much of the tail goes round the tank again |

The defaults have not been judged by ear.

## The pedal

In `drone-echo` the drone's `gate` is the pedal for the echo too:

- **Up:** playing is not recorded, so it gets no echo.
- **Pressed:** what was just played, up to one echo length of it from before the press, comes back
  reversed. It starts after the smear's length, about 0.3 s at `echo_smear` 1 (at once at 0), and
  after half an echo length at the latest. The smear holds part of a note back that long, and taking
  it in brings a note caught right after it was played back at its full level; at short echo lengths
  the rest of it comes with the echoes that follow. A release during the smear's length ends it, so a
  quick tap still brings the note back.
- **Pressed again** within one echo length of the last press: what is playing goes on, and what was
  played in between comes with the next echo, along with what the first press caught. A catch still
  waiting to start waits again from the new press.
- **Held:** what is played is recorded.
- **Released:** recording stops. The feedback goes on, so the tail rings out beside the fading pad.

`echo` alone has no pedal and always records. In code this is `Echo::set_held`.

## How it works

The echo and the reverb both run at half the sample rate, on the mean of each pair of samples, and
their output is interpolated back. The dry signal is untouched.

1. **Recording.** While held, the mono input, high-passed at 80 Hz and with its attacks ducked by
   `echo_soften` (the gain is how far an envelope that takes 60 ms to rise is behind the peaks), plus the echoes times the feedback, is high-passed at 80 Hz again, goes
   through a soft saturation and a low-pass (two one-poles at 3 kHz) into a ring buffer.
2. **Reverse grains.** A grain starts at the newest sample and moves back at the speed of the
   playback, while the write head moves on. It ends in a 20 ms crossfade to the next grain, which
   starts at the newest sample again. The rest plays at full level, because the attack of a reversed
   note is at the end.
3. **Octaves.** Two more readers in each grain move back at twice and half the speed.
4. **Smear.** What is recorded first goes through six all-pass delays (8 to 107 ms), mixed in by
   `echo_smear`. It is in the loop, so every repeat is blurred further, and reversed it swells into
   each attack.
5. **Flutter and drift.** A random walk moves the read position by up to 0.3 ms either way, at
   most about 9 cents. A slower one (0.6 Hz) for each of the three readers moves it by up to 6 ms
   times `echo_drift`, at most about 19 cents at 1, so the echo and its octaves never hold still.
6. **Stereo.** Each grain gets its place when it starts, from a golden-ratio sequence, so successive
   ones are far apart and every render is the same. The octaves sit opposite the echo.

The echo of a note is late by design: it comes once the grain it was recorded in has ended.

## Guarantees

The proofs are in the module docs, the tests in `echo.rs` and `tests/property_tests.rs`.

- No output exceeds its input by more than 1, at any feedback.
- With a silent input the echoes die away. At
  feedback 0.95 and a long length that can still be many minutes. `echo_on=0` ends them within three
  lengths, and a few seconds later the output is the input bit for bit.
- Grain edges and control changes do not click.

## The buffer

The caller provides it, so that the firmware can put it in SDRAM. `ECHO_BUFFER_SAMPLES` is 278528
`f32`, a little over 1 MiB. The last 16384 hold the delays of the smear; of the rest half is the line
and half the history a press reads from (it takes the share of the input the line does not), 5.46 s each at 48 kHz. The octave up reaches back three
lengths, 4.8 s at the longest. A shorter buffer or a higher sample rate caps the length at about a
third of the buffer, and with less than two crossfades of room (about 7300 samples at 48 kHz) there
is no echo. It needs no clearing.

## Command line

```
asperitas-cli process in.wav out.wav --processor echo --params echo_length_ms=800 echo_feedback=0.4
asperitas-cli process in.wav out.wav --processor drone-echo --automation knobs.txt
```

`drone-echo` takes the [pedal drone's keys](pedal-drone.md#controls) as well and prints the same line
per press. The output is as long as the clip, so add silence to the clip to hear the tail. In real
time: [asperitas-live.md](asperitas-live.md#drone-and-echo).

A page of rendered takes across length, feedback and mix, for listening:
[review.md](review.md#echo-review).

## Cost

On the board, worst of 6000 blocks with the buffers in cached SDRAM: echo 101 us and reverb 94 us of
the 667 us block ([`captures/ASP-191/`](../../captures/ASP-191/README.md)). On a development machine:
`cargo run --release -p asperitas-dsp --features std --example echo_cost`.
