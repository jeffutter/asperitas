#!/usr/bin/env python3
"""Build the labelled strummed-chord clips in audio/chords from GuitarSet.

    python3 audio/tools/prepare_chords.py [--cache DIR] [--out audio/chords]
    python3 audio/tools/prepare_chords.py --check [--out audio/chords]

A one-off asset tool like prepare_corpus.py, not part of the build. Requires only
numpy. The first form downloads two archives of Zenodo record 3371780 (about 700 MB,
kept in the cache and verified by md5) and writes the WAVs and labels.csv. The second
needs no download: it verifies the committed files against each other.

Where the labels come from:

GuitarSet carries the notes of each string and two chord tracks: the lead sheet the
player was given and a transcription of what was performed. The lead sheet is often not
what sounds, so it is ignored. `quality` is the exact pitch-class set of the struck
notes, and a clip is kept only if the root that set implies is also the root of the
performed track. Where the two disagree (C6 against Am7, say) there is no single right
answer to test against, so the strum is dropped. So is one whose audio does not carry
the annotated notes, such as a muted hit.

A strum whose performed root is not among its notes is a rootless voicing. Its root and
quality can only come from the performed track; it is labelled root_played=false.

GuitarSet has few plain open-position chords, so a set of those is synthesized with
Karplus-Strong strings and labelled source=synthetic.
"""

import argparse
import collections
import csv
import hashlib
import json
import os
import random
import urllib.request
import wave
import zipfile

import numpy as np

from prepare_corpus import DST_RATE, SRC_RATE, TARGET_PEAK_DBFS, resample, write_mono

URL = "https://zenodo.org/api/records/3371780/files/{}/content"
ANNOTATIONS = ("annotation.zip", "b39b78e63d3446f2e54ddb7a54df9b10")
AUDIO = ("audio_mono-mic.zip", "275966d6610ac34999b58426beb119c3")

SIZE_CAP_BYTES = 8 * 1000 * 1000

NAMES = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"]
QUALITIES = {
    "maj": {0, 4, 7},
    "min": {0, 3, 7},
    "5": {0, 7},
    "7": {0, 4, 7, 10},
    "min7": {0, 3, 7, 10},
    "maj7": {0, 4, 7, 11},
    "hdim7": {0, 3, 6, 10},
}

# Notes starting within this long of the first one belong to the same strum.
STRUM_SECONDS = 0.120
# A strum must stand alone for this long before the next note.
MIN_ALONE_SECONDS = 0.8
# An earlier note may outlast the onset by this much: annotated ends are not exact.
RING_TOLERANCE_SECONDS = 0.05
# Every pitch class of the label must sound for this long. Shorter notes are muted
# scrapes that are in the annotation but hardly in the audio.
MIN_NOTE_SECONDS = 0.15
# The annotation says what was fretted, not what can be heard. The struck notes must hold
# this share of the energy under 1 kHz, or the strum is mostly the knock of a muted hit.
MIN_CHORD_SHARE = 0.5
# The same for the played root alone: some are 40 dB under the rest of their chord.
MIN_ROOT_SHARE = 0.01

PRE_ROLL_SECONDS = 0.020
MAX_CLIP_SECONDS = 2.0
FADE_IN_SECONDS = 0.005
FADE_OUT_SECONDS = 0.030

# The split is by player, so a tuned analyzer meets new hands, guitar levels and takes in
# the holdout. These two groups leave recorded clips of every quality in both halves.
SPLIT_PLAYERS = {"dev": ("02", "03", "04"), "holdout": ("00", "01", "05")}

# Clips to take per label and split. Fewer are taken when fewer qualify.
QUOTAS = {
    "maj": {"dev": 3, "holdout": 3},
    "min": {"dev": 3, "holdout": 3},
    "5": {"dev": 2, "holdout": 3},
    "7": {"dev": 1, "holdout": 2},
    "min7": {"dev": 2, "holdout": 2},
    "maj7": {"dev": 1, "holdout": 2},
    "hdim7": {"dev": 1, "holdout": 1},
    "rootless": {"dev": 3, "holdout": 3},
}

# Open-position shapes as MIDI notes, low string first.
SYNTHETIC = [
    ("E", "maj", [40, 47, 52, 56, 59, 64]),
    ("A", "maj", [45, 52, 57, 61, 64]),
    ("D", "maj", [50, 57, 62, 66]),
    ("G", "maj", [43, 47, 50, 55, 59, 67]),
    ("C", "maj", [48, 52, 55, 60, 64]),
    ("E", "min", [40, 47, 52, 55, 59, 64]),
    ("A", "min", [45, 52, 57, 60, 64]),
    ("E", "5", [40, 47, 52]),
    ("E", "7", [40, 47, 50, 56, 59, 64]),
    ("B", "hdim7", [47, 53, 57, 62]),
]
STRING_DELAY_SECONDS = 0.012

FIELDS = [
    "file",
    "root",
    "quality",
    "bass",
    "inverted",
    "root_played",
    "split",
    "player",
    "source",
    "start",
    "length",
    "notes",
    "performed",
]


def fetch(cache, name, md5):
    """Return the path of a verified archive, downloading it if it is absent."""
    path = os.path.join(cache, name)
    if not os.path.exists(path):
        os.makedirs(cache, exist_ok=True)
        print(f"downloading {name}")
        partial = path + ".part"
        with urllib.request.urlopen(URL.format(name)) as src, open(partial, "wb") as dst:
            while block := src.read(1 << 20):
                dst.write(block)
        os.replace(partial, path)
    digest = hashlib.md5()
    with open(path, "rb") as fh:
        while block := fh.read(1 << 20):
            digest.update(block)
    if digest.hexdigest() != md5:
        raise SystemExit(f"{path}: md5 {digest.hexdigest()}, expected {md5}; delete it and rerun")
    return path


def pitch_classes(notes):
    return {n % 12 for n in notes}


def matches(notes, root, quality):
    return pitch_classes(notes) == {(root + i) % 12 for i in QUALITIES[quality]}


def make_label(root, quality, notes, split, player, source, performed, start, length):
    bass = min(notes) % 12
    return {
        "root": NAMES[root],
        "quality": quality,
        "bass": NAMES[bass],
        "inverted": str(bass != root).lower(),
        "root_played": str(root in pitch_classes(notes)).lower(),
        "split": split,
        "player": player,
        "source": source,
        "start": f"{start:.3f}",
        "length": f"{length:.3f}",
        "notes": " ".join(str(n) for n in sorted(notes)),
        "performed": performed,
    }


def strums(jams, stem):
    """Yield a label for every strum of one take whose chord is unambiguous."""
    performed = [a["data"] for a in jams["annotations"] if a["namespace"] == "chord"][1]
    notes = sorted(
        (o["time"], o["time"] + o["duration"], int(round(o["value"])))
        for a in jams["annotations"]
        if a["namespace"] == "note_midi"
        for o in a["data"]
    )
    take_end = jams["file_metadata"]["duration"]
    player = stem[:2]
    split = next(s for s, players in SPLIT_PLAYERS.items() if player in players)

    first = 0
    while first < len(notes):
        onset = notes[first][0]
        after = first
        while after < len(notes) and notes[after][0] < onset + STRUM_SECONDS:
            after += 1
        struck, earlier = notes[first:after], notes[:first]
        following = notes[after][0] if after < len(notes) else take_end
        first = after

        midi = [n for _, _, n in struck]
        sounding = pitch_classes(midi)
        if following - onset < MIN_ALONE_SECONDS or onset < PRE_ROLL_SECONDS:
            continue
        if any(
            end > onset + RING_TOLERANCE_SECONDS and n % 12 not in sounding
            for _, end, n in earlier
        ):
            continue
        if pitch_classes(n for start, end, n in struck if end - start >= MIN_NOTE_SECONDS) != sounding:
            continue
        chord = next(
            (
                c["value"]
                for c in performed
                if c["time"] <= onset + RING_TOLERANCE_SECONDS < c["time"] + c["duration"]
            ),
            "N",
        )
        name, _, rest = chord.partition(":")
        if name not in NAMES:
            continue
        root = NAMES.index(name)
        if root in sounding:
            quality = next((q for q in QUALITIES if matches(midi, root, q)), None)
        else:
            # Two notes without the root name no chord at all.
            quality = rest.split("/")[0].split("(")[0] if len(sounding) >= 3 else None
        if quality not in QUALITIES:
            continue
        start = onset - PRE_ROLL_SECONDS
        # Counted from the pre-roll, so this stops a pre-roll short of the next strum.
        length = min(MAX_CLIP_SECONDS, following - onset)
        yield make_label(root, quality, midi, split, player, stem, chord, start, length)


def group(label):
    return label["quality"] if label["root_played"] == "true" else "rootless"


def choose(candidates):
    """Fill the quotas, spreading over players, takes, roots and inversions."""
    chosen = []
    for name, quota in QUOTAS.items():
        for split, count in quota.items():
            pool = [c for c in candidates if group(c) == name and c["split"] == split]
            used = collections.Counter()

            def traits(c):
                return [
                    (3, "player", c["player"]),
                    (3, "source", c["source"]),
                    (2, "root", c["root"]),
                    (2, "inverted", c["inverted"]),
                    (2, "quality", c["quality"]),
                ]

            def cost(c):
                midi = [int(n) for n in c["notes"].split()]
                full_shape = len(midi) >= 5 and min(midi) < 52
                spread = sum(w * used[kind, value] for w, kind, value in traits(c))
                return (spread - 2 * full_shape, c["source"], float(c["start"]))

            for _ in range(min(count, len(pool))):
                best = min(pool, key=cost)
                pool.remove(best)
                chosen.append(best)
                used.update((kind, value) for _, kind, value in traits(best))
    return chosen


def fade(y):
    fade_in = int(FADE_IN_SECONDS * DST_RATE)
    fade_out = int(FADE_OUT_SECONDS * DST_RATE)
    y[:fade_in] *= np.linspace(0.0, 1.0, fade_in)
    y[-fade_out:] *= np.linspace(1.0, 0.0, fade_out)
    return y


def read_clip(archive, label):
    """Read the samples one label covers, at the source rate."""
    member = label["source"] + "_mic.wav"
    with archive.open(member) as raw, wave.open(raw) as w:
        if (w.getnchannels(), w.getsampwidth(), w.getframerate()) != (1, 2, SRC_RATE):
            raise SystemExit(f"{member}: expected mono 16-bit {SRC_RATE} Hz")
        w.setpos(round(float(label["start"]) * SRC_RATE))
        frames = w.readframes(round(float(label["length"]) * SRC_RATE))
    return np.frombuffer(frames, dtype="<i2") / 32768.0


def is_audible(x, label):
    """Whether the first second of a strum really sounds like its label."""
    x = x[:SRC_RATE]
    size = 1 << 18
    hz = np.arange(size // 2 + 1) * SRC_RATE / size
    band = (hz > 70.0) & (hz < 1000.0)
    power = np.abs(np.fft.rfft(x * np.hanning(len(x)), size))[band] ** 2
    semitone = 69 + 12 * np.log2(hz[band] / 440.0)

    def share(notes):
        partials = [n + 12 * np.log2(k) for n in notes for k in range(1, 5)]
        near = np.any([np.abs(semitone - p) < 0.3 for p in partials], axis=0)
        return power[near].sum() / power.sum()

    notes = [int(n) for n in label["notes"].split()]
    roots = [n for n in notes if NAMES[n % 12] == label["root"]]
    return share(notes) >= MIN_CHORD_SHARE and (not roots or share(roots) >= MIN_ROOT_SHARE)


def pluck(midi, samples, rng):
    """One Karplus-Strong string: a noise burst in a damped, tuned delay loop."""
    # The two-point average delays by half a sample; linear interpolation makes up the
    # rest of the period, so the string is in tune and not at the nearest whole sample.
    period = DST_RATE / (440.0 * 2.0 ** ((midi - 69) / 12.0)) - 0.5
    whole = int(period)
    part = period - whole
    taps = 0.998 * np.convolve([0.5, 0.5], [1.0 - part, part])

    burst = np.array([rng.uniform(-1.0, 1.0) for _ in range(whole + 2)])
    burst = np.convolve(burst, np.ones(8) / 8.0, mode="same")
    y = np.concatenate([burst - burst.mean(), np.zeros(samples)])
    for at in range(whole + 2, len(y), whole):
        end = min(at + whole, len(y))
        for lag, tap in enumerate(taps, start=whole):
            y[at:end] += tap * y[at - lag : end - lag]
    return y[:samples]


def synthesize(notes, seed):
    total = int(MAX_CLIP_SECONDS * DST_RATE)
    y = np.zeros(total)
    # random.Random's sequence for a seed is fixed by Python; numpy's may change.
    rng = random.Random(seed)
    for i, midi in enumerate(notes):
        at = int((PRE_ROLL_SECONDS + i * STRING_DELAY_SECONDS) * DST_RATE)
        y[at:] += pluck(midi, total - at, rng)
    return fade(y)


def rms(clips):
    return np.sqrt(np.mean(np.concatenate(clips) ** 2))


def build(cache, out):
    with zipfile.ZipFile(fetch(cache, *ANNOTATIONS)) as archive:
        takes = sorted(n for n in archive.namelist() if n.endswith("_comp.jams"))
        candidates = [
            label
            for take in takes
            for label in strums(json.loads(archive.read(take)), os.path.basename(take)[: -len(".jams")])
        ]
    with zipfile.ZipFile(fetch(cache, *AUDIO)) as archive:
        candidates = [c for c in candidates if is_audible(read_clip(archive, c), c)]
        print(f"{len(candidates)} usable strums: {dict(collections.Counter(map(group, candidates)))}")
        labels = choose(candidates)
        recorded = [fade(resample(read_clip(archive, c))) for c in labels]
    # One gain for all recorded clips keeps the players' own dynamics.
    ceiling = 10.0 ** (TARGET_PEAK_DBFS / 20.0)
    gain = ceiling / max(np.abs(y).max() for y in recorded)
    recorded = [y * gain for y in recorded]

    synthetic = []
    for root, quality, notes in SYNTHETIC:
        root = NAMES.index(root)
        labels.append(
            make_label(root, quality, notes, "dev", "", "synthetic", "", 0.0, MAX_CLIP_SECONDS)
        )
        synthetic.append(synthesize(notes, f"{root} {quality}"))
    # As loud as the recorded set on average, unless that would pass the same ceiling.
    gain = min(rms(recorded) / rms(synthetic), ceiling / max(np.abs(y).max() for y in synthetic))
    synthetic = [y * gain for y in synthetic]

    os.makedirs(out, exist_ok=True)
    for number, (label, y) in enumerate(zip(labels, recorded + synthetic), start=1):
        parts = [f"{number:02d}", label["root"].replace("#", "s"), label["quality"]]
        if label["root_played"] == "false":
            parts.append("rootless")
        parts.append(f"p{label['player']}" if label["player"] else "synthetic")
        label["file"] = "_".join(parts) + ".wav"
        write_mono(os.path.join(out, label["file"]), y)
    with open(os.path.join(out, "labels.csv"), "w", newline="") as fh:
        writer = csv.DictWriter(fh, FIELDS, lineterminator="\n")
        writer.writeheader()
        writer.writerows(labels)


def problems(out):
    """Yield every way the clips and labels.csv in `out` disagree or break the rules."""
    with open(os.path.join(out, "labels.csv"), newline="") as fh:
        labels = list(csv.DictReader(fh))
    listed = [c["file"] for c in labels]
    present = {n for n in os.listdir(out) if n != "labels.csv"}
    for name in sorted(present - set(listed)):
        yield f"{name}: not in labels.csv"
    for name, count in collections.Counter(listed).items():
        if count > 1:
            yield f"{name}: listed {count} times"

    for c in labels:
        name = c["file"]
        notes = [int(n) for n in c["notes"].split()]
        root = NAMES.index(c["root"])
        expected = make_label(
            root, c["quality"], notes, c["split"], c["player"], c["source"], c["performed"],
            float(c["start"]), float(c["length"]),
        )
        for field, value in expected.items():
            if c[field] != value:
                yield f"{name}: {field} is {c[field]!r}, the notes give {value!r}"
        if c["quality"] not in QUALITIES:
            yield f"{name}: unknown quality {c['quality']!r}"
        elif c["root_played"] == "true" and not matches(notes, root, c["quality"]):
            yield f"{name}: notes {c['notes']} are not {c['root']} {c['quality']}"
        if c["source"] == "synthetic":
            split_ok = c["split"] == "dev"
        else:
            split_ok = c["player"] in SPLIT_PLAYERS.get(c["split"], ())
        if not split_ok:
            yield f"{name}: player {c['player']!r} does not belong in split {c['split']!r}"
        if name not in present:
            yield f"{name}: missing"
            continue
        with wave.open(os.path.join(out, name)) as w:
            shape = (w.getnchannels(), w.getsampwidth(), w.getframerate())
            seconds = w.getnframes() / DST_RATE
        if shape != (1, 2, DST_RATE):
            yield f"{name}: channels, bytes, rate are {shape}, expected (1, 2, {DST_RATE})"
        if abs(seconds - float(c["length"])) > 0.001:
            yield f"{name}: {seconds:.3f} s long, labelled {c['length']}"

    for quality in ("maj", "min", "5"):
        if not any(c["quality"] == quality and c["root_played"] == "true" for c in labels):
            yield f"no {quality} clip"
    size = sum(os.path.getsize(os.path.join(out, n)) for n in present | {"labels.csv"})
    if size >= SIZE_CAP_BYTES:
        yield f"{size} bytes, cap is {SIZE_CAP_BYTES}"
    counts = collections.Counter((group(c), c["split"]) for c in labels)
    for name in QUOTAS:
        print(f"{name:9s} dev {counts[name, 'dev']:2d}  holdout {counts[name, 'holdout']:2d}")
    print(f"{len(labels)} clips, {size / 1e6:.2f} MB")


def main():
    default_cache = os.path.join(
        os.environ.get("XDG_CACHE_HOME") or os.path.expanduser("~/.cache"), "asperitas", "guitarset"
    )
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--cache", default=default_cache, help="where the GuitarSet archives are kept")
    parser.add_argument("--out", default="audio/chords", help="clip directory")
    parser.add_argument("--check", action="store_true", help="verify the clips, build nothing")
    args = parser.parse_args()

    if not args.check:
        build(args.cache, args.out)
    found = list(problems(args.out))
    for problem in found:
        print(problem)
    if found:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
