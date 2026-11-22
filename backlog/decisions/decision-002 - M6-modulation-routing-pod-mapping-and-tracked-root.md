# Decision 002: M6 modulation routing, Pod mapping, tracked-root behaviour, first-listen defaults

Status: accepted, 2026-11-21, decided live with the owner (ASP-157.5).

## Context

M6 adds an envelope follower and a smoothed random walk that modulate the resonator, and a pitch
tracker that drives the resonator's root. decision-001 spent every Pod control: knob 1 structure,
knob 2 damping, encoder root, click fine-tune, button 1 excitation preset, button 2 reserved for
the root source, LED 1 root colour, LED 2 input level.

## 1. Modulation targets, polarity, depth law

**Chosen: the follower modulates damping (unipolar); the random walk modulates spread (bipolar).
The routing is one constant table, so changing a target is a one-line edit, not a control.**

- Candidate targets: structure, damping, spread, root offset in cents, excitation drive. Each source
  names one target in the table; the default table is follower -> damping, random walk -> spread.
- Follower polarity is unipolar (depth only lengthens the ring from the knob value, so the knob
  stays the floor); random walk is bipolar around the knob value, clamped to the parameter range.
- Depth law is squared (`depth_eff = depth^2`), for fine control at low depth and a safe first
  listen.

| Alternative | Why not the default |
|---|---|
| Structure | Strongly colouring and fights knob 1, which already sets the base value. |
| Root offset (cents) | Reads as out of tune at larger depth and must be off while the root is tracked. Stays available through the table. |
| Excitation drive | Close to what the excitation stage already does. |
| Linear depth | Coarse at low depth. |

## 2. Pod mapping for depth, rate and on/off

**Chosen: no new controls. Depth and rate are fixed per excitation preset (button 1 recalls
them); button 2 is on/off for the tracked root as reserved in decision-001; modulation is on
whenever the preset's depth is above 0.**

- LED 2 shows modulation activity while modulation is on, and input level otherwise. LED 1 keeps
  the root colour and is tinted while the root is tracked.
- Alternatives: a shift layer on the click (knob positions stop matching values after a layer
  change, and the click already toggles fine-tune); an encoder page (slow, and two LEDs cannot show
  the page). Live depth control can be added after hardware use shows what is reached for.

## 3. Tracked-root behaviour

**Chosen, every value a named constant in one place:**

| Setting | Value | Alternative and cost |
|---|---|---|
| Confidence threshold | 0.8 (the tracker's own) | Lower catches weak notes but lets chords through as wrong roots. |
| Low confidence or unvoiced | Hold the last root | Return to the manual root jumps in pitch; fade needs a fade time. |
| Glide time | 20 ms | 0 ms clicks on estimate errors; long glides sound like portamento. |
| Semitone snapping | On | Off follows bends but leaves the bank a few cents out of tune. |
| Combination with the manual root | Encoder is a transposition offset (semitones and cents) added to the tracked root | Button 2 alone as a switch leaves the encoder dead while tracking. |

Known limits carried over from the tracker (docs/reference/pitch-tracker.md): a close chromatic
cluster reads as a confident wrong note and a major triad reads as no estimate.

## 4. Defaults after the first listen

Follower to damping depth 0.6 (squared law, so an effective 0.36): at 0.15 it was musical but
subtle, at 1 it was better but a little too strong, and 0.6 is the middle to start from. Follower
attack 5 ms and release 200 ms, glide 20 ms and confidence threshold 0.8 are accepted. The random
walk rate stays 0.3 Hz and is not judged. The walk to spread could not be heard at 0.1 Hz or 5 Hz
because of the review cases, not the DSP. On the 3 s chord at base spread 1.0 (the parameter
maximum) and depth 0.5, the walk is clamped away from the top: at 0.1 Hz it only reaches 0..0.06
(one 10 s segment, longer than the clip), so spread stays 1.000, and at 5 Hz spread spans
0.764..1.000. Side/mid level in 0.5 s windows differs by at most 1.4 dB between the two cases. The
chord is also quiet in the tail (follower mean 0.095 in the first 0.5 s, 0.019 at 1-2 s), so late
changes are hard to hear. The review cases now use base spread 0.5, depth 1 and rates 0.5 Hz and
5 Hz: spread spans 0.447..0.783 at 0.5 Hz and 0.000..1.000 at 5 Hz, side/mid -14.8..-10.8 dB against
-25.0..-12.1 dB. Defaults are unchanged; the walk's default rate and depth still wait on a listen. Tracking is off, manual root A2 as in
decision-001. The tracked root follows well enough to play but pops and scoops in places; the
tracker tickets carry that.
