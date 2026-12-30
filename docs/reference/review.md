# Review page

`asperitas-cli review <manifest.toml> <out.html>` renders a list of cases through the asperitas
effect, the resonator, the pedal drone or the echo and writes one self-contained HTML page: audio to listen to, plots that make a defect
visible, the settings used, and the objective checks. It exists so an agent, which cannot hear, can
hand the owner something to review when convenient. The code is `crates/asperitas-cli/src/review.rs`.

The page opens from a local file with no network and no server: audio is embedded as `data:`
URIs (WAV or FLAC), the waveform is inline SVG, the spectrogram an embedded PNG, and the only script is the small inline one for the A/B comparison below. The
command does not publish it. The person or agent that runs it publishes the file (for example as an
artifact page) when it wants the owner to see it. No device is needed.

## Manifest

TOML, one `[[case]]` table per case. Unknown keys are an error. Paths resolve relative to the
manifest's directory.

| Key | Required | Meaning |
|-----|----------|---------|
| `name` | yes | Shown on the page; must be unique. |
| `clip` | yes | Input WAV, 48 kHz, mono or stereo, 16-bit PCM or 32-bit float. |
| `processor` | no | `"asperitas"` (default), `"resonator"`, `"pedal-drone"`, `"echo"` or `"drone-echo"`, as `process --processor`. The knob keys in `params` and `automation` are that processor's. |
| `automation` | no | Knob automation file, grammar in [automation.md](automation.md). |
| `script` | no | The text of an automation file, inline. At most one of `automation`, `script` and `params` may be set. |
| `params` | no | List of `key=value` knob settings, as `process --params`. |
| `reference` | no | `"dry"` (the input clip) or the path of a 48 kHz WAV, such as a previous render. |
| `trace` | no | `true` draws the resonator stage's trace under the case (default `false`); needs `processor = "resonator"`. |
| `tail_s` | no | Seconds of silence appended to the clip (default 0, at most 30), so that a fade or ring longer than the clip is heard. A `"dry"` reference gets it too. |
| `note` | no | Plain text under the heading: what was played, what to listen for. |

Top-level keys, before the first table:

| Key | Meaning |
|-----|---------|
| `output_format` | `"float32"` (default) embeds each render exactly as `process` writes it. `"pcm16"` embeds it as 16-bit PCM, half the size; it is for listening only, and the checks always run on the float render. `"flac"` embeds the same 16-bit samples as FLAC, for the reference too; it is the smallest. |
| `attribution` | Plain text at the end of the page. **Required by licence on a page with clips from `audio/chords`**: copy it from [audio/README.md](../../audio/README.md#attribution). The command does not check for it. |

`[[response]]` tables add the resonator's impulse and frequency response, drawn as
[analyze.md](analyze.md) draws it: `name` (unique), `params` (`key=value` resonator settings, as
`process --params`) and optional `length_s`. The page shows each as an embedded PNG with its
settings and the peaks report, after the summary table.

A case with none of `automation`, `script` and `params` renders with every knob at its default. The example
manifest is [audio/review/example.toml](../../audio/review/example.toml) and runs on the committed
corpus:

```bash
cargo run -p asperitas-cli -- review audio/review/example.toml /private/tmp/review.html
```

The command exits 1 with a message naming the case and field on a manifest that is not valid TOML
or has an unknown key, a duplicate name, no cases, a missing clip, automation or reference, a clip
that is not 48 kHz, a `tail_s` out of range, or an automation or params error from `process`.

## What the page shows per case

- The note, if the case has one.
- Detected root, for the pedal drone, alone or with the echo: one line per press with the root the pad took, or why it stayed
  silent. The summary table gets a column with the roots.
- Settings: the params, or the automation text verbatim.
- Output: a player for the render (by default stereo 32-bit float WAV exactly as `process` writes it,
  not downmixed or quantised), its waveform and its spectrogram. The same for the reference when given.
- Checks on the output, each marked passed or FAILED. A case with any failed check is marked FAILED
  in its header and in the summary table at the top; nothing is hidden.

## A/B comparison

Under each case's Output player a "Compare at the same position" row switches what that player
plays, keeping the playback position and whether it was playing, so the same moment is heard on both
sides without restarting. The choices are:

- Output (the render), and the reference when the case has one (`reference = "dry"` or a path).
- A select of every other case's Output, for comparing two depths, rates or root sources.

The script reads the `src` of the page's own `<audio>` elements (ids `case-N-out`, `case-N-ref`)
and assigns it to the case's Output player, so no audio is duplicated and the page size is
unchanged. If the clips differ in length the position clamps to the shorter one. The row is hidden
until the script runs, so a viewer without script sees the page without it. The script is the
`COMPARE_SCRIPT` constant in `review.rs`; its playback behaviour is not covered by `cargo test`,
only that the page carries the row, the ids and the script.

## Checks and pass/fail rules

| Check | Source | Fails when |
|-------|--------|-----------|
| peak level | computed in `review.rs` | never (informational) |
| clipping | computed in `review.rs` | any sample in either channel has magnitude of 0.999 or more |
| parameter steps | `asperitas_measure::param_step::detect_param_steps_windowed` with the music window (7 ms), on the left channel | the render has more events than the dry input clip, not counting events at a scripted step (`Automation::step_frames`) |
| pad clicks (pedal drone, instead of parameter steps) | computed in `review.rs` on the pad alone, the output minus the dry clip | the largest second difference is over 5 times the 99th percentile |
| echo clicks (echo and drone-echo, instead of parameter steps) | computed in `review.rs` on what was added, the output minus the dry clip | the largest second difference is over 0.15 times that of the dry clip, or anything was added to a silent clip |

Not covered: `asperitas-measure` has no peak or clipping check for an offline f32 render, so those
two are computed inline (a max and a count, not an analysis algorithm). Its discontinuity metrics
need a loopback capture and its alignment, so they do not apply to a render. The step detector flags
musical attacks too (the corpus clips have over a hundred events each), so the rule compares the
render against the dry clip rather than against zero; an event within a few detector hops of a scripted
step (any non-ramp breakpoint after frame 0, with or without the `step` keyword) is exempt. The
exemption is by time only, since the detector measures level and cannot say which parameter moved;
it covers those events, not the rest of the script. The check therefore catches added steps only coarsely; treat it as a tripwire
and listen.

The pedal drone has its own check because the step detector's 7 ms window is shorter than a cycle of a
low root, so it flags clean pads, and a longer window flags the start of the swell. A click is one
sharp corner in an otherwise smooth pad: clean renders measure 2 to 3.5, and cutting a pad dead gives
10 or more at most phases. A cut near a zero crossing can stay under 5, so this too is a tripwire. The
real guard is `transitions_do_not_click` in the drone's property tests in `asperitas-dsp`.

The echoes need a third check: reversed attacks look like steps, and their corners stand far above
the 99th percentile in clean renders too. Echoes are low-passed copies of the clip, so the clip itself
is the measure. Over six corpus clips and nine settings clean echoes gave 0.01 to 0.11 times the clip's
sharpest corner, the most at mix 1, and echoes cut dead at their peak 0.05 to 1.85. It misses some cuts
at low mix or under a clip with a very sharp attack, so it is a tripwire as well. The real guard is `no_clicks_at_grain_edges_or_steps` in the
property tests in `asperitas-dsp`.

## Size

The whole page must stay under 14 MB (the artifact page limit is 16 MB); otherwise the command fails
and suggests shorter clips, fewer cases or `output_format = "flac"`. A 3 s corpus clip adds about 1.5 MB for its output
(stereo float WAV, base64) plus a few hundred KB of plots.

## Resonator review

[audio/review/resonator.toml](../../audio/review/resonator.toml) is the resonator's manifest: each
corpus clip dry and through the default voicing, a damping sweep and a structure sweep on each
family's chord clip (driven by `audio/review/resonator-*-sweep.txt`), and response plots for the
default voicing, damping 0 and 1, structure 0 and 1 and spread 0. It uses `output_format = "pcm16"`
to stay under the size limit. Regenerate and open it after a voicing change:

```bash
cargo run --release -p asperitas-cli -- review audio/review/resonator.toml /private/tmp/resonator-review.html
open /private/tmp/resonator-review.html
```

The build takes about 15 s in release and is deterministic: two runs give byte-identical pages.

## Modulation and tracking review

[audio/review/modulation.toml](../../audio/review/modulation.toml) holds the cases for the
envelope follower, the random walk and the tracked root, rendered for asynchronous listening. Every
case sets `trace = true`, so the page shows the trace plot ([analyze.md](analyze.md)) under the
audio: follower and walk, confidence against the 0.8 gate, and the tracker estimate with the
effective root. The follower drives damping and the random walk drives spread. Judging the
renders is the listening step, not part of this page.

- Follower to damping: the soft and hard single note and the fast run at depth 0.15 (the
  first-listen default), and the hard note and the fast run at depth 1, all with root 440 Hz.
- Random walk to spread: the mandolin chord at depth 0.5, at 0.1 Hz and at 5 Hz, root 196 Hz.
- Tracked root against manual root: the soft note, the fast run (note changes) and the chord, each
  as a `root_source=1` render and a `root_source=2` render. The chord is the case where the tracker
  is least sure of one pitch, so its parameter-steps check is the one to watch; with the stability
  guard it passes (2 events, the same as the manual-root chord render), though the root still settles
  on the chord's sub-harmonic, which is for the listener to judge.

The page uses `output_format = "pcm16"` and is about 11 MB. Build and open it:

```bash
cargo run --release -p asperitas-cli -- review audio/review/modulation.toml /private/tmp/modulation-review.html
open /private/tmp/modulation-review.html
```

Two builds give byte-identical pages. The regression goldens for the same renders are described in
[audio/README.md](../../audio/README.md).

## Drone review

[audio/review/drone.toml](../../audio/review/drone.toml) holds the cases for the
[pedal drone](pedal-drone.md): presses early, late and during a run over the instrument clips, labelled
strums from `audio/chords` including known misses, and six voicings of the pad on one chord clip with
the same press, for switching between them with the compare row. Each case says in its `note` what was
played. The roots are pinned by a test in `review.rs`, so a change to the root finder that makes a note
wrong fails `cargo test`.

```bash
cargo run --release -p asperitas-cli -- review audio/review/drone.toml /private/tmp/drone-review.html
open /private/tmp/drone-review.html
```

[audio/review/drone-tone.toml](../../audio/review/drone-tone.toml) compares voicings instead: a full
saw with a 1.5 s attack, the default voicing (named "DEFAULT"), more `saw`, and on the chord other
attacks and a darker full saw, with the same press on three takes. Build it the same way.

The first page is about 12 MB, close to the limit, and the second about 9 MB; both are deterministic. They
contain GuitarSet audio, so keep the attribution wherever they are published.

## Echo review

[audio/review/echo.toml](../../audio/review/echo.toml) holds the cases for the [echo](echo.md) under
the pedal: a take with two presses and playing between them (`echo-pedal-take.wav`, corpus clips on a
timeline) at the defaults, without the drone, at full mix and at the longest length, and a guitar
strum. The cases named "DEFAULT" set no echo knob. The roots are pinned by a test in `review.rs`.

```bash
cargo run --release -p asperitas-cli -- review audio/review/echo.toml /private/tmp/echo-review.html
open /private/tmp/echo-review.html
```

The page is about 6 MB and deterministic. It contains GuitarSet audio, so keep the attribution.
