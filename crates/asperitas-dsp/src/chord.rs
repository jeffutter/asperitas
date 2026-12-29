//! Chord root analyzer: which pitch class a strum is built on, with a confidence.
//!
//! [`chord_root`] takes one buffered window of a strum and answers once. It keeps no state, so it
//! is a function and not a [`crate::processor::Processor`]. [`crate::pitch::PitchTracker`] rejects
//! chords; this is its counterpart for them. A window holding a single note answers with that
//! note's own pitch class.
//!
//! The caller owns the window. [`Decimator`] streams 48 kHz audio down to the 6 kHz the analysis
//! needs, so [`CHORD_WINDOW`] samples cost 8 KB rather than 64 KB. One call is about 330 000
//! filter steps: run it outside the audio callback.
//!
//! # Method
//!
//! 1. The magnitude at every semitone from C2 to E6 under a Hann window, at three tunings a
//!    quarter tone apart in total, keeping the largest, so an instrument a little off A440 still
//!    lands on its notes.
//! 2. The tonality gate: the share of the energy held by the eight strongest semitones. A strum
//!    puts nearly all of it there and white noise spreads it out. The template match cannot do
//!    this job, because some template always fits noise well.
//! 3. Each semitone loses what the notes below it explain as harmonics 2 to 6, only local maxima
//!    stay, and the rest folds into twelve pitch classes.
//! 4. The cosine match of those against every [`ChordQuality`] on every root, less a little per
//!    template note so that a richer chord has to earn its extra notes, plus a little when the
//!    root is the lowest note. That bonus decides between chords made of the same notes, C6 and
//!    Am7. It is small because an inversion's lowest note is not its root.
//! 5. The margin over the best match on any other root sets the confidence.
//!
//! A strum whose root nobody plays cannot be answered: its notes usually spell another chord.
//!
//! # Why Goertzel
//!
//! The Goertzel recurrence evaluates one frequency with one multiply-add pair per sample and no
//! tables, exactly on the notes. An FFT would add twiddle tables to a nearly full flash and give
//! evenly spaced bins that still have to be mapped onto semitones.
//!
//! Measured accuracy, limits and the origin of the constants are in
//! `docs/reference/chord-root.md`.

use crate::pitch::Biquad;
use crate::smooth::sanitize;
use core::f32::consts::PI;
use libm::{cosf, exp2f, sinf, sqrtf};

/// Input samples per sample out of [`Decimator`].
pub const CHORD_DECIMATION: usize = 8;

/// The window length the constants were tuned at, in decimated samples: 341 ms at 48 kHz.
pub const CHORD_WINDOW: usize = 2048;

/// Lowest semitone analysed, as a MIDI note: C2, below a guitar's low E.
const LOW_NOTE: usize = 36;
/// Semitones analysed, up to E6.
const NOTES: usize = 53;
/// Offsets each semitone is measured at, in semitones.
const TUNINGS: [f32; 3] = [-0.25, 0.0, 0.25];
/// Shortest usable window in seconds. A shorter one cannot separate low semitones.
const MIN_WINDOW_S: f32 = 0.17;
/// RMS below which a window counts as silence (-80 dBFS).
const RMS_FLOOR: f32 = 1e-4;
/// Semitones counted by the tonality gate, and the least share of the energy they must hold.
const GATE_NOTES: usize = 8;
const GATE_SHARE: f32 = 0.6;
/// Semitones from a note to its harmonics 2 to 6, and how much weaker each is taken to be than
/// the one before.
const HARMONICS: [usize; 5] = [12, 19, 24, 28, 31];
const HARMONIC_DECAY: f32 = 0.3;
/// Fraction of the strongest note below which a note is ignored.
const NOTE_FLOOR: f32 = 0.06;
/// The same for the bass, which must also stand clear of its neighbours: they may reach at most
/// `BASS_NARROW` of it. An instrument's body resonance is broad and fails that.
const BASS_FLOOR: f32 = 0.15;
const BASS_NARROW: f32 = 0.65;
const BASS_BONUS: f32 = 0.05;
/// Match lost per template note.
const SIZE_PENALTY: f32 = 0.02;
/// Margin over the next root that counts as certain.
const FULL_MARGIN: f32 = 0.2;
/// Confidence below which two roots are as good as tied and none is given.
const MIN_CONFIDENCE: f32 = 0.05;

/// The chord shapes the analyzer knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChordQuality {
    /// One pitch class, in any octaves.
    Note,
    /// Root and fifth.
    Fifth,
    Major,
    Minor,
    Dominant7,
    Minor7,
    Major7,
    HalfDiminished7,
    /// The notes of the minor seventh a minor third below, so it is only heard when its root is
    /// the lowest note.
    Major6,
}

impl ChordQuality {
    pub const ALL: [ChordQuality; 9] = [
        ChordQuality::Note,
        ChordQuality::Fifth,
        ChordQuality::Major,
        ChordQuality::Minor,
        ChordQuality::Dominant7,
        ChordQuality::Minor7,
        ChordQuality::Major7,
        ChordQuality::HalfDiminished7,
        ChordQuality::Major6,
    ];

    /// Semitones above the root of each note, the root first.
    pub fn intervals(self) -> &'static [usize] {
        match self {
            ChordQuality::Note => &[0],
            ChordQuality::Fifth => &[0, 7],
            ChordQuality::Major => &[0, 4, 7],
            ChordQuality::Minor => &[0, 3, 7],
            ChordQuality::Dominant7 => &[0, 4, 7, 10],
            ChordQuality::Minor7 => &[0, 3, 7, 10],
            ChordQuality::Major7 => &[0, 4, 7, 11],
            ChordQuality::HalfDiminished7 => &[0, 3, 6, 10],
            ChordQuality::Major6 => &[0, 4, 7, 9],
        }
    }
}

/// What [`chord_root`] heard. Pitch classes count semitones up from C, 0 to 11.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChordEstimate {
    /// The root, or `None` for silence, noise, an unusable window or a tie between roots.
    pub root: Option<u8>,
    /// The best matching shape on that root. Much less reliable than the root: a weak third or
    /// seventh reads as a plainer chord. `None` when `root` is.
    pub quality: Option<ChordQuality>,
    /// The lowest note heard, if one stands out.
    pub bass: Option<u8>,
    /// How clearly the root beat every other root, 0 to 1.
    pub confidence: f32,
}

impl ChordEstimate {
    const NOTHING: Self = Self {
        root: None,
        quality: None,
        bass: None,
        confidence: 0.0,
    };
}

/// The root of the chord in `window`, sampled at `rate_hz`.
///
/// Meant for [`CHORD_WINDOW`] samples out of a [`Decimator`], starting at or after the strum. Other
/// lengths and rates work while the window lasts at least 0.17 s and the rate covers the highest
/// note; anything else has no root. Non-finite samples count as silence.
pub fn chord_root(window: &[f32], rate_hz: f32) -> ChordEstimate {
    let top_hz = note_hz((LOW_NOTE + NOTES) as f32);
    // Written so that a NaN rate fails too.
    let usable = rate_hz > 2.0 * top_hz && window.len() as f32 >= MIN_WINDOW_S * rate_hz;
    if !usable {
        return ChordEstimate::NOTHING;
    }

    // Everything below runs on the window scaled to a peak of 1, so no level can overflow. The
    // mean goes because a DC offset leaks into the low notes.
    let peak = window.iter().fold(0.0f32, |m, v| m.max(sanitize(*v).abs()));
    if peak < RMS_FLOOR {
        return ChordEstimate::NOTHING;
    }
    let scale = 1.0 / peak;
    let count = window.len() as f32;
    let mean = window.iter().map(|v| sanitize(*v) * scale).sum::<f32>() / count;
    let centred = || window.iter().map(|v| sanitize(*v) * scale - mean);
    let rms = sqrtf(centred().map(|v| v * v).sum::<f32>() / count);
    // The unscaled comparison catches the rounding left over from a large pure offset.
    if rms < RMS_FLOOR || rms * peak < RMS_FLOOR {
        return ChordEstimate::NOTHING;
    }

    let mut level = [0.0f32; NOTES];
    for (i, l) in level.iter_mut().enumerate() {
        let hz = TUNINGS.map(|t| note_hz((LOW_NOTE + i) as f32 + t));
        *l = strongest_tone(centred(), window.len(), rate_hz, hz);
    }

    let energy = |l: &[f32]| l.iter().map(|v| v * v).sum::<f32>();
    let mut sorted = level;
    sorted.sort_unstable_by(|a, b| b.total_cmp(a));
    let tonal = energy(&sorted[..GATE_NOTES]) >= GATE_SHARE * energy(&level);
    if !tonal || sorted[0] <= 0.0 {
        return ChordEstimate::NOTHING;
    }

    let neighbour = |i: usize| {
        let below = if i > 0 { level[i - 1] } else { 0.0 };
        let above = if i + 1 < NOTES { level[i + 1] } else { 0.0 };
        below.max(above)
    };
    // What each semitone holds once the notes below it have claimed their harmonics. Upwards, so
    // a harmonic that has been explained away does not claim harmonics of its own.
    let mut note = level;
    for i in 0..NOTES {
        let mut share = 1.0;
        for up in HARMONICS {
            share *= HARMONIC_DECAY;
            if i + up < NOTES {
                note[i + up] = (note[i + up] - share * note[i]).max(0.0);
            }
        }
    }
    for (i, n) in note.iter_mut().enumerate() {
        if level[i] < neighbour(i) {
            *n = 0.0;
        }
    }
    let loudest = note.iter().fold(0.0f32, |m, v| m.max(*v));

    let mut chroma = [0.0f32; 12];
    for (i, n) in note.iter().enumerate() {
        if *n > NOTE_FLOOR * loudest {
            // The square root keeps one loud string from drowning the others.
            chroma[(LOW_NOTE + i) % 12] += sqrtf(*n);
        }
    }
    let norm = sqrtf(energy(&chroma));
    let bass = (0..NOTES)
        .find(|&i| note[i] > BASS_FLOOR * loudest && neighbour(i) < BASS_NARROW * level[i])
        .map(|i| (LOW_NOTE + i) % 12);

    let best_on = |root: usize| {
        let mut best = (f32::MIN, ChordQuality::Note);
        for quality in ChordQuality::ALL {
            if quality == ChordQuality::Major6 && bass != Some(root) {
                continue;
            }
            let notes = quality.intervals();
            let size = notes.len() as f32;
            let sum: f32 = notes.iter().map(|k| chroma[(root + k) % 12]).sum();
            let score = sum / (norm * sqrtf(size)) - SIZE_PENALTY * size;
            if score > best.0 {
                best = (score, quality);
            }
        }
        if bass == Some(root) {
            best.0 += BASS_BONUS;
        }
        best
    };
    let (mut root, mut best, mut second) = (0, (f32::MIN, ChordQuality::Note), f32::MIN);
    for r in 0..12 {
        let candidate = best_on(r);
        if candidate.0 > best.0 {
            second = best.0;
            (root, best) = (r, candidate);
        } else {
            second = second.max(candidate.0);
        }
    }

    let confidence = best.0.clamp(0.0, 1.0) * ((best.0 - second) / FULL_MARGIN).clamp(0.0, 1.0);
    let clear = confidence >= MIN_CONFIDENCE;
    ChordEstimate {
        root: clear.then_some(root as u8),
        quality: clear.then_some(best.1),
        bass: bass.map(|b| b as u8),
        confidence,
    }
}

/// Frequency of a (fractional) MIDI note.
fn note_hz(note: f32) -> f32 {
    440.0 * exp2f((note - 69.0) / 12.0)
}

/// The largest amplitude `samples` (`len` of them) hold at any of `hz`, under a Hann window.
fn strongest_tone(
    samples: impl Iterator<Item = f32>,
    len: usize,
    rate_hz: f32,
    hz: [f32; 3],
) -> f32 {
    // The Hann window's cosine, by rotation: one sine and cosine per call and no table.
    let step = 2.0 * PI / len as f32;
    let (step_sin, step_cos) = (sinf(step), cosf(step));
    let (mut sin, mut cos) = (0.0f32, 1.0f32);
    let k = hz.map(|f| 2.0 * cosf(2.0 * PI * f / rate_hz));
    let (mut s1, mut s2) = ([0.0f32; 3], [0.0f32; 3]);
    for x in samples {
        let x = x * (1.0 - cos);
        (cos, sin) = (
            cos * step_cos - sin * step_sin,
            sin * step_cos + cos * step_sin,
        );
        for t in 0..3 {
            let s = x + k[t] * s1[t] - s2[t];
            s2[t] = s1[t];
            s1[t] = s;
        }
    }
    let power = (0..3).fold(0.0f32, |m, t| {
        m.max(s1[t] * s1[t] + s2[t] * s2[t] - k[t] * s1[t] * s2[t])
    });
    2.0 * sqrtf(power) / len as f32
}

/// Streams audio down to the analyzer's rate: a fourth-order Butterworth low-pass at 1.5 kHz,
/// then one sample in [`CHORD_DECIMATION`]. Designed for 48 kHz.
#[derive(Clone, Debug)]
pub struct Decimator {
    low_pass: [Biquad; 2],
    phase: usize,
}

impl Decimator {
    /// `sample_rate_hz` is the input rate; the output rate is that over [`CHORD_DECIMATION`].
    pub fn new(sample_rate_hz: f32) -> Self {
        // A cutoff at or above Nyquist would be unstable.
        let cutoff = 1500.0f32.min(0.45 * sample_rate_hz);
        Self {
            low_pass: [
                Biquad::low_pass(cutoff, 0.5412, sample_rate_hz),
                Biquad::low_pass(cutoff, 1.3066, sample_rate_hz),
            ],
            phase: 0,
        }
    }

    /// Feed one input sample; every [`CHORD_DECIMATION`]th call returns an output sample. A
    /// non-finite sample counts as silence.
    #[inline]
    pub fn tick(&mut self, x: f32) -> Option<f32> {
        let y = self.low_pass[0].tick(sanitize(x));
        let y = self.low_pass[1].tick(y);
        self.phase = (self.phase + 1) % CHORD_DECIMATION;
        (self.phase == 0).then_some(y)
    }

    /// Forget the input.
    pub fn reset(&mut self) {
        for section in &mut self.low_pass {
            section.reset();
        }
        self.phase = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 6_000.0;

    /// A strum of plucked strings, `cents` off A440: eight harmonics each, upper ones decaying
    /// faster.
    fn strum(notes: &[usize], cents: f32) -> [f32; CHORD_WINDOW] {
        core::array::from_fn(|n| {
            let t = n as f32 / RATE;
            let mut x = 0.0;
            for (j, note) in notes.iter().enumerate() {
                let f = note_hz(*note as f32 + cents / 100.0);
                for k in 1..=8 {
                    let k = k as f32;
                    if f * k < 0.45 * RATE {
                        let phase = 1.7 * j as f32 + 0.9 * k;
                        x += 0.1 / k
                            * libm::expf(-t * (1.5 + 0.8 * k))
                            * sinf(2.0 * PI * ((f * k * t) % 1.0) + phase);
                    }
                }
            }
            x
        })
    }

    /// White noise in -1 to 1.
    fn noise(seed: u32) -> impl FnMut() -> f32 {
        let mut state = u64::from(seed) * 2 + 1;
        move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u32 << 23) as f32 - 1.0
        }
    }

    #[test]
    fn every_shape_on_every_root_is_found() {
        for quality in ChordQuality::ALL {
            for low in 40..52 {
                for cents in [-20.0, 0.0, 12.5] {
                    let mut notes: Vec<usize> =
                        quality.intervals().iter().map(|k| low + k).collect();
                    notes.push(low + 12);
                    let got = chord_root(&strum(&notes, cents), RATE);
                    let want = Some((low % 12) as u8);
                    assert_eq!(got.root, want, "{quality:?} on {low} {cents} c: {got:?}");
                    assert_eq!(got.bass, want, "{quality:?} on {low} {cents} c: {got:?}");
                }
            }
        }
    }

    #[test]
    fn an_inverted_triad_keeps_its_root() {
        for third in [3, 4] {
            for root in 48..60 {
                for notes in [
                    [root + third, root + 7, root + 12],
                    [root + 7, root + 12, root + 12 + third],
                ] {
                    let got = chord_root(&strum(&notes, 0.0), RATE);
                    assert_eq!(got.root, Some((root % 12) as u8), "{notes:?}: {got:?}");
                    assert_eq!(got.bass, Some((notes[0] % 12) as u8), "{notes:?}: {got:?}");
                }
            }
        }
    }

    /// C6 and Am7 are the same four notes.
    #[test]
    fn the_lowest_note_decides_between_chords_of_the_same_notes() {
        let a_minor_7 = chord_root(&strum(&[45, 52, 55, 60], 0.0), RATE);
        assert_eq!(a_minor_7.root, Some(9), "{a_minor_7:?}");
        let c_6 = chord_root(&strum(&[48, 52, 55, 57], 0.0), RATE);
        assert_eq!(c_6.root, Some(0), "{c_6:?}");
    }

    #[test]
    fn a_single_note_answers_with_itself() {
        for note in 40..=84 {
            let got = chord_root(&strum(&[note], 5.0), RATE);
            assert_eq!(got.root, Some((note % 12) as u8), "{note}: {got:?}");
            assert_eq!(got.quality, Some(ChordQuality::Note), "{note}: {got:?}");
        }
    }

    #[test]
    fn silence_and_a_constant_have_no_root() {
        for level in [0.0, 1e-5, 0.3, -1.0, 1e30] {
            let got = chord_root(&[level; CHORD_WINDOW], RATE);
            assert_eq!(got, ChordEstimate::NOTHING, "{level}");
        }
        let faint = strum(&[45, 52, 57], 0.0).map(|v| v * 1e-4);
        assert_eq!(chord_root(&faint, RATE).root, None);
    }

    #[test]
    fn white_noise_has_no_root() {
        for seed in 0..500 {
            let mut noise = noise(seed);
            let level = [0.001, 0.05, 0.9][seed as usize % 3];
            let window: [f32; CHORD_WINDOW] = core::array::from_fn(|_| level * noise());
            assert_eq!(chord_root(&window, RATE).root, None, "seed {seed}");
        }
        // Through the decimator, whose low-pass takes the top off the spectrum.
        for seed in 500..700 {
            let mut noise = noise(seed);
            let mut decimator = Decimator::new(48_000.0);
            let window: Vec<f32> = (0..CHORD_WINDOW * CHORD_DECIMATION)
                .filter_map(|_| decimator.tick(0.5 * noise()))
                .collect();
            assert_eq!(chord_root(&window, RATE).root, None, "seed {seed}");
        }
    }

    #[test]
    fn unusable_windows_and_rates_have_no_root() {
        let x = strum(&[45, 52, 57], 0.0);
        assert_eq!(chord_root(&x, RATE).root, Some(9));
        for len in [0, 1, 2, 500] {
            assert_eq!(chord_root(&x[..len], RATE), ChordEstimate::NOTHING);
        }
        for rate in [0.0, -RATE, 1.0, 2_000.0, 1e30, f32::INFINITY, f32::NAN] {
            assert_eq!(chord_root(&x, rate), ChordEstimate::NOTHING, "{rate}");
        }
    }

    #[test]
    fn the_decimator_keeps_one_sample_in_eight_and_resets() {
        let mut d = Decimator::new(48_000.0);
        let run = |d: &mut Decimator| -> Vec<f32> {
            (0..803)
                .filter_map(|n| d.tick(sinf(2.0 * PI * 220.0 * n as f32 / 48_000.0)))
                .collect()
        };
        let first = run(&mut d);
        assert_eq!(first.len(), 100);
        assert!(first[50..].iter().any(|v| *v > 0.9));
        d.reset();
        assert_eq!(run(&mut d), first);
        // 7 kHz would fold onto 1 kHz.
        d.reset();
        let alias = (0..8_000)
            .filter_map(|n| d.tick(sinf(2.0 * PI * 7_000.0 * n as f32 / 48_000.0)))
            .skip(100)
            .fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(alias < 0.003, "{alias}");
    }
}
