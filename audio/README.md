# Audio assets

```
audio/
├── instruments/   recorded test corpus — the reference material for golden tests and ear checks
├── chords/        labelled strummed chords, the test set for finding a chord's root
├── goldens/       frozen processor output, regenerated only on purpose
└── tools/         one-off asset preparation
```

## `instruments/` — the recorded corpus

Eight clips, **mono 48 kHz 16-bit PCM**, recorded on real instruments (ASP-8.2).
These are what golden tests and ear checks run against for the rest of the project.

| File | Material | Length | Peak | RMS |
|------|----------|-------:|-----:|----:|
| `mandolin_single_note_soft.wav` | Open A, gentle pick, let ring | 3.00 s | −10.3 dBFS | −30.7 dB |
| `mandolin_single_note_hard.wav` | Open A, aggressive attack | 3.00 s | −3.4 dBFS | −26.3 dB |
| `mandolin_fast_run.wav` | Fast scale run | 2.16 s | −7.4 dBFS | −23.1 dB |
| `mandolin_chord.wav` | Strummed chord, let decay | 3.00 s | −11.4 dBFS | −30.7 dB |
| `octave_mandolin_single_note_soft.wav` | Open A, gentle pick, let ring | 3.00 s | −7.2 dBFS | −28.2 dB |
| `octave_mandolin_single_note_hard.wav` | Open A, aggressive attack | 3.00 s | −3.0 dBFS | −23.5 dB |
| `octave_mandolin_fast_run.wav` | Fast scale run | 1.98 s | −10.2 dBFS | −25.3 dB |
| `octave_mandolin_chord.wav` | Strummed chord, let decay | 3.00 s | −9.0 dBFS | −28.9 dB |

The two fast runs are shorter than 3 s because a fast run is inherently short; they were
not padded.

### Levels are uniformly scaled, not normalized per clip

One global gain (+5.56 dB) was applied to the whole corpus, placing the loudest peak at
−3 dBFS. Every relative level is therefore preserved — both within each soft/hard pair
and between clips.

**Do not normalize these individually.** The soft/hard pairs exist to give the effect
dynamic contrast to react to, and per-clip normalization would erase exactly the property
they were recorded for. Note the ~7 dB peak gap between the soft and hard mandolin plucks:
that gap is the signal.

The eight clips are also the input of the pitch tracker accuracy harness (`asperitas-cli pitch-corpus`,
[docs/reference/pitch-accuracy.md](../docs/reference/pitch-accuracy.md)); it reads `chord` and
`single_note` out of the file names, so a rename needs the harness changed too.

### Provenance

The originals were recorded at 44.1 kHz stereo (one take mono) at varying length, then
converted by [`tools/prepare_corpus.py`](tools/prepare_corpus.py) — downmix to mono,
resample to 48 kHz, trim, and the single global gain above. That script documents each
step and its reasoning.

**The conversion is lossy and one-way, and the original takes are not in this repo.**
Keep them archived elsewhere; they cannot be recovered from these files.

## `chords/` - labelled strums

43 clips, **mono 48 kHz 16-bit PCM**, up to 2 s each, with their truth in `chords/labels.csv`.
33 are cut from GuitarSet (six players, hexaphonic-pickup guitar recorded with a microphone) and
10 are synthesized open-position shapes that GuitarSet has too few of. They live apart from
`instruments/` because the pitch tracker harness reads every file there.

| Label | dev | holdout |
|-------|----:|--------:|
| `maj` | 3 + 5 synthetic | 3 |
| `min` | 2 + 2 synthetic | 2 |
| `5` (root and fifth only) | 2 + 1 synthetic | 3 |
| `7` | 1 + 1 synthetic | 2 |
| `min7` | 2 | 2 |
| `maj7` | 1 | 2 |
| `hdim7` | 1 + 1 synthetic | 1 |
| rootless (`min7`, `hdim7`, `7`, `maj7`) | 3 | 3 |

Columns of `labels.csv` (some `performed` values contain commas and are quoted):

- `root`, `quality`: the chord, named with sharps. For a clip with its root played, `quality` is
  the exact set of struck pitch classes, not the lead sheet's chord, and `root` agrees with
  GuitarSet's own transcription of the performance.
- `bass`, `inverted`: the lowest struck note, and whether it differs from the root.
- `root_played`: `false` means no string plays the root. **The root cannot be found from such a
  strum**: the notes often spell another chord outright (`28_As_min7_rootless_p03` is a C# major
  triad). Root and quality then come from the transcription alone. Score these clips separately.
- `split`: `dev` clips are for tuning, `holdout` clips only for reporting. The split is by
  player (dev 02, 03, 04; holdout 00, 01, 05), so no player is in both. Synthetic clips are `dev`.
- `player`, `source`, `start`, `length`: where the clip was cut, in seconds; `source` is the
  GuitarSet take, or `synthetic`.
- `notes`: the struck notes as MIDI numbers. `performed`: GuitarSet's transcription, verbatim. It
  can cover several strums, so its quality may differ from this strum's.

A strum qualifies only if nothing else is struck for 0.8 s, no foreign note rings into it, and the
audio carries the annotated notes. The thresholds and reasons are in
[`tools/prepare_chords.py`](tools/prepare_chords.py). The recorded clips share one global gain, so
quiet players stay quiet; do not normalize them one by one.

`asperitas-cli chord-corpus` scores the chord root analyzer on them; the results are in
[docs/reference/chord-root.md](../docs/reference/chord-root.md).

**Size policy.** The directory is about 5.5 MB. Keep it under 8 MB; `--check` fails above that.

```bash
python3 audio/tools/prepare_chords.py --check   # verify clips against labels, no download
python3 audio/tools/prepare_chords.py           # rebuild; downloads about 700 MB to ~/.cache once
```

### Attribution

The recorded clips are adapted from *GuitarSet* by Qingyang Xi, Rachel M. Bittner, Johan Pauwels,
Xuzhou Ye and Juan P. Bello, [doi:10.5281/zenodo.3371780](https://doi.org/10.5281/zenodo.3371780),
licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Changes made: cut to
single strums, resampled from 44.1 to 48 kHz, one gain applied, short fades added, chords
relabelled. **Anything that republishes these clips, or audio rendered from them, must carry this
attribution.**

## `goldens/` — frozen processor output

Twenty-seven files: `gain`, `filter`, `asperitas` (the full effect chain), `resonator` and `drone` at
default and non-default parameters, over synthetic signals and a few instrument clips. Naming is
`{processor}_{variant}_{input}.wav`, where the variant is `default` or a tag for the
parameters (`cutoff500`, `boost12`, `damping0`, `structure1`, ...). **32-bit float stereo**, so
levels above full scale are kept and quiet tails are not quantised away.

The `resonator` goldens cover the default voicing (`default`, with the impulse one being the
bank's own impulse response) and the extremes of damping (`damping0` rings longest, `damping1`
is shortest) and structure (`structure1`), plus one mono-spread extreme
(`structure1_damping0_spread0`). Their `root_hz` is set near the input's pitch. Two more cover
modulation and tracking over the 440 Hz pluck: `modulated` (`follower_depth=0.5`,
`walk_depth=0.5`, `walk_rate_hz=2`, root 440) and `tracked` (`root_source=2`, manual root 110,
which the tracker overrides to about 440).

The one `drone` golden is its default voicing held from the start with a 200 ms attack. The drone
ignores its input, so the pluck only sets the length.

**Size policy.** The goldens total about 15.1 MB (`du -sk audio/goldens`). Keep them under about
15 MB; each case adds 0.4 to 1.2 MB to git history for good, so prefer 1 s synthetic inputs and
add a clip case only when a synthetic one cannot show the change. Going past the cap is a
decision to review, not a side effect of adding a case.

Generated and checked by `crates/asperitas-cli/tests/golden_tests.rs`:

```bash
cargo test -p asperitas-cli               # verify against the goldens
UPDATE_GOLDENS=1 cargo test -p asperitas-cli   # regenerate them
```

Regeneration is deliberately opt-in. **A golden diff means "listen to this before
accepting it", not "run the update command"** — that distinction is the entire value of
the mechanism. Goldens are listenable WAVs precisely so you can.

Each case runs through `asperitas_cli::process::run_process`, the same entry point as the
CLI, and is compared sample by sample at an absolute tolerance of 1e-6 (last-bit float
variation only).

Two caveats worth knowing before reading a diff:

- `GainParams::default()` is 0 dB, an identity, so there is only one default-parameter gain
  golden (`gain_default_pluck`); it guards the read/process/write chain. The gain maths is
  covered by the `cut12`, `boost6` and `boost12` cases, the last of which exceeds full scale.
- `FilterParams::default()` is 20 kHz, which at 48 kHz is a mild low-pass rather than a
  true pass-through (alpha about 0.93). The `cutoff500` impulse golden is the one to read for
  the filter's slope and decaying tail.

## `captures/` (repo root) - on-device evidence

Rig evidence lives in one tree at the repository root, one directory per hardware verification
ticket:

```
captures/ASP-x/<date>-rig-<what>.console.zst   raw framed-console capture, zstd
captures/ASP-x/<date>-rig-<what>.report.json    its `asperitas-measure analyze` verdict
captures/ASP-x/<name>.txt.zst                   text output of other bench tools, zstd
```

The console capture is the artifact, not the PCM: it carries the device's own `CAPSTAT`,
`DUMPEND` and gate lines beside the audio, and the PCM is re-derived from it, refusing any block
it cannot prove and any dump that is not whole (no matching `DUMPEND`, a gap in block ids, or a
ring overrun):

```sh
zstd -dc captures/ASP-x/<name>.console.zst \
  | cargo run -p asperitas-host --release --bin dump_reassemble -- --out capture.pcm
```

A report's `capture` field is the capture's path relative to the repository root, so a report
names its raw capture in any checkout. It is the path as given when the capture lies outside the
repository, and `null` in the two `exploratory-*` reports, whose raw captures were never
committed. A capture that a test names as a fixture stays in its ticket directory; the test
points there.

Size policy: plain git, no LFS. Captures are already compressed, so every text capture is
zstd-compressed (`zstd -19`) and JSON reports stay uncompressed because they are small and
diffable. Growth is about 3 MB a day in hardware weeks and the tree is about 32 MB. Review it
when `captures/` passes about 100 MB, and then consider archiving the older evidence outside the
repository. Purging old blobs from history needs the owner.

## `tools/`

`prepare_corpus.py` (for `instruments/`) and `prepare_chords.py` (for `chords/`) are one-off asset
tools, not part of the build or the Nix dev shell. They need `python3` and `numpy` only.

## `review/` - review page manifests

`review/example.toml` is the example manifest for `asperitas-cli review`, run on the corpus clips above; format in [docs/reference/review.md](../docs/reference/review.md). `resonator.toml`, `modulation.toml`, `drone.toml`, `drone-tone.toml` and `echo.toml` are the listening pages described there. `review/echo-pedal-take.wav` is the echo page's own clip: corpus clips from `instruments/` placed on a timeline. The two drone pages and the echo page use clips from `chords/`, so they carry the [attribution](#attribution). [`captures/ASP-178.2/`](../captures/ASP-178.2/README.md) replays one of the drone pages and carries it too.
