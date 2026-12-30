//! Property-based tests for any `Processor` implementation.
//!
//! Run with: `cargo test -p asperitas-dsp`

use asperitas_dsp::{
    EnvelopeFollower, EnvelopeParams, Excitation, ExcitationParams, FilterParams, Frame, Gain,
    GainParams, OnePoleLowPass, Processor, RandomWalk, RandomWalkParams, Resonator,
    ResonatorParams, ResonatorVoice, ResonatorVoiceParams, BANK_GAIN, ENVELOPE_PARAMS,
    EXCITATION_PARAMS, FILTER_PARAMS, GAIN_PARAMS, RANDOM_WALK_PARAMS, RESONATOR_PARAMS,
    RESONATOR_VOICE_PARAMS, VOICE_COUNT,
};
#[cfg(feature = "pitch")]
use asperitas_dsp::{PitchParams, PitchTracker};
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Generate a block of frames (power-of-2 lengths matching typical DMA sizes).
fn arb_block() -> impl Strategy<Value = Vec<Frame>> {
    let frame = (-1.0f32..=1.0).prop_flat_map(|l| (-1.0f32..=1.0).prop_map(move |r| [l, r]));
    prop_oneof![
        prop::collection::vec(frame.clone(), 4..64),
        prop::collection::vec(frame.clone(), 64..256),
        prop::collection::vec(frame.clone(), 256..512),
    ]
}

/// A small positive epsilon for float comparisons.
const EPSILON: f32 = 1e-6;

// ---------------------------------------------------------------------------
// Processor laws: one harness, instantiated per effect
// ---------------------------------------------------------------------------

/// Sample rate every law runs at.
const RATE: f32 = 48_000.0;

/// Longest smoothing time constant among the processors, in samples at `RATE` (Gain: 10 ms).
const SLOWEST_SMOOTHING_SAMPLES: usize = 480;

fn configured<P: Processor + Default>(params: &P::Params) -> P {
    let mut p = P::default();
    p.set_sample_rate(RATE);
    p.set_params(params);
    p
}

fn render_block<P: Processor>(p: &mut P, block: &[Frame]) -> Vec<Frame> {
    let mut out = block.to_vec();
    p.process_block(&mut out);
    out
}

fn peak_of(block: &[Frame]) -> f32 {
    block
        .iter()
        .flat_map(|f| f.iter())
        .fold(0.0f32, |m, v| m.max(v.abs()))
}

fn assert_same(a: &[Frame], b: &[Frame], tol: f32) -> Result<(), TestCaseError> {
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        prop_assert!(
            (x[0] - y[0]).abs() <= tol && (x[1] - y[1]).abs() <= tol,
            "mismatch at sample {}: {:?} != {:?}",
            i,
            x,
            y
        );
    }
    Ok(())
}

/// Finite output for any in-range-or-nearby params, and never louder than `bound` allows.
fn law_finite_and_bounded<P: Processor + Default>(
    params: &P::Params,
    block: &[Frame],
    bound: impl Fn(&P::Params, f32) -> f32,
) -> Result<(), TestCaseError> {
    let out = render_block(&mut configured::<P>(params), block);
    let limit = bound(params, peak_of(block)) * (1.0 + EPSILON) + EPSILON;
    for f in &out {
        prop_assert!(f[0].is_finite() && f[1].is_finite(), "not finite: {:?}", f);
        prop_assert!(
            f[0].abs() <= limit && f[1].abs() <= limit,
            "{:?} exceeds bound {}",
            f,
            limit
        );
    }
    Ok(())
}

/// After any signal, silence in settles to silence out.
fn law_silence<P: Processor + Default>(
    params: &P::Params,
    history: &[Frame],
    tail: impl Fn(&P::Params) -> usize,
) -> Result<(), TestCaseError> {
    let mut p = configured::<P>(params);
    render_block(&mut p, history);
    // Wait `tail` samples, then require silence over the next `tail`.
    let tail = tail(params);
    let out = render_block(&mut p, &vec![Frame::default(); 2 * tail]);
    for f in &out[tail..] {
        prop_assert!(
            f[0].abs() < 1e-6 && f[1].abs() < 1e-6,
            "not silent: {:?}",
            f
        );
    }
    Ok(())
}

/// `process_block` and a `tick` loop are the same function.
fn law_block_equals_tick<P: Processor + Default>(
    params: &P::Params,
    block: &[Frame],
) -> Result<(), TestCaseError> {
    let by_block = render_block(&mut configured::<P>(params), block);
    let mut t = configured::<P>(params);
    let by_tick: Vec<Frame> = block.iter().map(|f| t.tick(*f)).collect();
    assert_same(&by_block, &by_tick, EPSILON)
}

/// The `Processor::reset` contract: after reset, identical input gives identical output whatever
/// ran before. Two instances take different histories under different params, are brought to
/// the same params, reset, and must then agree bit for bit.
fn law_reset_forgets_history<P: Processor + Default>(
    params: &P::Params,
    other_params: &P::Params,
    history_a: &[Frame],
    history_b: &[Frame],
    probe: &[Frame],
) -> Result<(), TestCaseError> {
    let mut a = configured::<P>(other_params);
    render_block(&mut a, history_a);
    let mut b = configured::<P>(params);
    render_block(&mut b, history_b);
    for p in [&mut a, &mut b] {
        p.set_params(params);
        p.reset();
    }
    let (oa, ob) = (render_block(&mut a, probe), render_block(&mut b, probe));
    for (i, (x, y)) in oa.iter().zip(&ob).enumerate() {
        prop_assert!(
            x[0].to_bits() == y[0].to_bits() && x[1].to_bits() == y[1].to_bits(),
            "histories leaked through reset at sample {}: {:?} != {:?}",
            i,
            x,
            y
        );
    }
    Ok(())
}

/// A parameter step must not click. Over the whole block after the step, the largest sample to
/// sample change may exceed neither what the signal does under either setting held steady (with
/// a little headroom for a transition passing between them) nor a small fraction of the largest
/// instantaneous gap between the two steady outputs. An unsmoothed step puts that whole gap into
/// one sample; the smoothers' time constants are at least 240 samples, so a tenth of it is
/// generous. The fraction is not smaller because a transition can legitimately be steeper than
/// either steady state: sweeping a high-pass cut away from a tone makes the level rise, which the
/// excitation stage reads as an attack and emphasises, so the transition's slope passes about
/// 40 percent above the steeper steady one.
fn law_param_step_is_smooth<P: Processor + Default>(
    a: &P::Params,
    b: &P::Params,
) -> Result<(), TestCaseError> {
    const SETTLE: usize = 8 * SLOWEST_SMOOTHING_SAMPLES;
    const WINDOW: usize = 4 * SLOWEST_SMOOTHING_SAMPLES;
    let sine: Vec<Frame> = (0..SETTLE + WINDOW)
        .map(|n| {
            let v = 0.5 * libm::sinf(2.0 * core::f32::consts::PI * 997.0 * n as f32 / RATE);
            [v, -v]
        })
        .collect();
    let max_delta = |out: &[Frame]| {
        out.windows(2)
            .flat_map(|w| [(w[1][0] - w[0][0]).abs(), (w[1][1] - w[0][1]).abs()])
            .fold(0.0f32, f32::max)
    };
    let steady = |params: &P::Params| {
        let mut p = configured::<P>(params);
        p.reset();
        render_block(&mut p, &sine)[SETTLE - 1..].to_vec()
    };
    let (ya, yb) = (steady(a), steady(b));

    let mut p = configured::<P>(a);
    p.reset();
    let mut before = render_block(&mut p, &sine[..SETTLE]);
    p.set_params(b);
    let after = render_block(&mut p, &sine[SETTLE..]);
    before.drain(..SETTLE - 1);
    before.extend(after);

    let gap = ya
        .iter()
        .zip(&yb)
        .flat_map(|(x, y)| [(x[0] - y[0]).abs(), (x[1] - y[1]).abs()])
        .fold(0.0f32, f32::max);
    let allowed = 1.1 * max_delta(&ya).max(max_delta(&yb)) + gap / 10.0 + EPSILON;
    prop_assert!(
        max_delta(&before) <= allowed,
        "step clicked: max delta {} > {} (gap {})",
        max_delta(&before),
        allowed,
        gap
    );
    Ok(())
}

/// Hostile params and non-finite or huge input never produce NaN, and the processor recovers to
/// finite output once sane params return.
fn law_survives_hostile_input<P: Processor + Default>(
    hostile: &P::Params,
    bad: Frame,
    block: &[Frame],
) -> Result<(), TestCaseError> {
    let mut p = configured::<P>(hostile);
    for _ in 0..64 {
        // A huge finite input times the gain ceiling may overflow to infinity, as the output is
        // unclamped; a NaN would mean bad input leaked into arithmetic.
        let f = p.tick(bad);
        prop_assert!(!f[0].is_nan() && !f[1].is_nan(), "NaN out: {:?}", f);
    }
    p.set_params(&P::Params::default());
    let out = render_block(&mut p, block);
    for f in &out {
        prop_assert!(f[0].is_finite() && f[1].is_finite(), "no recovery: {:?}", f);
    }
    Ok(())
}

/// A frame that is a number, an infinity, a NaN or just huge.
fn arb_hostile_frame() -> impl Strategy<Value = Frame> {
    let v = prop_oneof![
        any::<f32>(),
        Just(f32::NAN),
        Just(f32::INFINITY),
        Just(f32::NEG_INFINITY),
        Just(f32::MAX),
    ];
    (v.clone(), v).prop_map(|(l, r)| [l, r])
}

/// Instantiate every law for processor `$ty`, as module `$m`.
///
/// - `params`: strategy for params in and a little beyond the knob range.
/// - `hostile`: strategy for params that include NaN, infinities and extremes.
/// - `bound`: `|params, input_peak| -> f32`, the largest output magnitude the processor may make.
/// - `tail`: `|params| -> usize`, samples after which a decayed tail must be silent.
macro_rules! processor_laws {
    ($m:ident, $ty:ty, params: $params:expr, hostile: $hostile:expr, bound: $bound:expr, tail: $tail:expr $(,)?) => {
        mod $m {
            use super::*;

            proptest! {
                #[test]
                fn finite_and_bounded(params in $params, block in arb_block()) {
                    law_finite_and_bounded::<$ty>(&params, &block, $bound)?;
                }

                #[test]
                fn silence_in_silence_out(params in $params, history in arb_block()) {
                    law_silence::<$ty>(&params, &history, $tail)?;
                }

                #[test]
                fn block_equals_tick(params in $params, block in arb_block()) {
                    law_block_equals_tick::<$ty>(&params, &block)?;
                }

                #[test]
                fn reset_forgets_history(
                    params in $params,
                    other_params in $params,
                    history_a in arb_block(),
                    history_b in arb_block(),
                    probe in arb_block(),
                ) {
                    law_reset_forgets_history::<$ty>(
                        &params, &other_params, &history_a, &history_b, &probe,
                    )?;
                }

                #[test]
                fn param_step_is_smooth(a in $params, b in $params) {
                    law_param_step_is_smooth::<$ty>(&a, &b)?;
                }

                #[test]
                fn survives_hostile_input(
                    hostile in $hostile,
                    bad in arb_hostile_frame(),
                    block in arb_block(),
                ) {
                    law_survives_hostile_input::<$ty>(&hostile, bad, &block)?;
                }
            }
        }
    };
}

/// An f32 that is arbitrary, NaN, infinite or extreme.
fn arb_hostile_f32() -> impl Strategy<Value = f32> {
    prop_oneof![
        any::<f32>(),
        Just(f32::NAN),
        Just(f32::INFINITY),
        Just(f32::NEG_INFINITY),
        Just(0.0),
        Just(f32::MAX),
        Just(f32::MIN),
    ]
}

processor_laws!(
    gain_laws,
    Gain,
    params: (GAIN_PARAMS[0].min - 20.0..=GAIN_PARAMS[0].max + 10.0)
        .prop_map(|gain_db| GainParams { gain_db }),
    hostile: arb_hostile_f32().prop_map(|gain_db| GainParams { gain_db }),
    // The smoother ramps from unity to the target, so the gain never exceeds the larger of
    // the two; the linear gain is clamped at the ceiling `Gain` applies.
    bound: |p: &GainParams, peak: f32| {
        peak * libm::powf(10.0, p.gain_db / 20.0).clamp(0.0, 8192.0).max(1.0)
    },
    tail: |_: &GainParams| 10_000,
);

processor_laws!(
    filter_laws,
    OnePoleLowPass,
    // 0 Hz is left out: it freezes the filter state, so it is a hostile value, not a silent one.
    params: (FILTER_PARAMS[0].min..=FILTER_PARAMS[0].max * 1.5)
        .prop_map(|cutoff_hz| FilterParams { cutoff_hz }),
    hostile: arb_hostile_f32().prop_map(|cutoff_hz| FilterParams { cutoff_hz }),
    // A one-pole low-pass is a convex average of past inputs, so it cannot exceed the largest
    // input magnitude.
    bound: |_: &FilterParams, peak: f32| peak,
    // The slowest tail is a 20 Hz one-pole (about 380 samples per time constant); 10k samples is
    // over 25 of them.
    tail: |_: &FilterParams| 10_000,
);

processor_laws!(
    resonator_laws,
    ResonatorVoice,
    // Decay 0 and pitch above Nyquist are included: they are sanitised, not hostile.
    params: (
        RESONATOR_VOICE_PARAMS[0].min..=RESONATOR_VOICE_PARAMS[0].max * 1.5,
        0.0f32..=RESONATOR_VOICE_PARAMS[1].max * 1.5,
    )
        .prop_map(|(pitch_hz, decay_s)| ResonatorVoiceParams { pitch_hz, decay_s }),
    hostile: (arb_hostile_f32(), arb_hostile_f32())
        .prop_map(|(pitch_hz, decay_s)| ResonatorVoiceParams { pitch_hz, decay_s }),
    // The state is a contraction by r < 1 plus (1 - r) times the input, so it never exceeds the
    // input peak.
    bound: |_: &ResonatorVoiceParams, peak: f32| peak,
    // Silent after two decay times (-120 dB), with margin. A decay under the 1 ms floor is held
    // at the floor.
    tail: |p: &ResonatorVoiceParams| {
        (2.5 * p.decay_s.max(0.001) * RATE) as usize + 10_000
    },
);

processor_laws!(
    excitation_laws,
    Excitation,
    params: (
        EXCITATION_PARAMS[0].min - 5.0..=EXCITATION_PARAMS[0].max * 1.5,
        -0.2f32..=1.2,
        EXCITATION_PARAMS[2].min - 0.1..=EXCITATION_PARAMS[2].max * 1.5,
    )
        .prop_map(|(low_cut_hz, transient, drive_limit)| ExcitationParams {
            low_cut_hz,
            transient,
            drive_limit,
        }),
    hostile: (arb_hostile_f32(), arb_hostile_f32(), arb_hostile_f32()).prop_map(
        |(low_cut_hz, transient, drive_limit)| ExcitationParams {
            low_cut_hz,
            transient,
            drive_limit,
        }
    ),
    // The limiter is last, so output stays under its ceiling. The ceiling starts at the default
    // (the maximum of its range) and glides to a target clamped into the range, so it never
    // exceeds the default ceiling. Independently, the high-pass output is at most twice the
    // input peak (input minus a convex average of past inputs) and the transient stage at most
    // triples it, and the limiter never raises a magnitude, so 6 x peak also bounds the output.
    bound: |_: &ExcitationParams, peak: f32| (6.0 * peak).min(EXCITATION_PARAMS[2].max),
    // The slowest tail is the 10 Hz high-pass state (about 764 samples per time constant); 20k
    // samples is over 26 of them.
    tail: |_: &ExcitationParams| 20_000,
);

/// Bank params in and a little beyond the table range, the root past the pitch ceiling included.
fn arb_bank_params() -> impl Strategy<Value = ResonatorParams> {
    (
        RESONATOR_PARAMS[0].min - 5.0..=RESONATOR_PARAMS[0].max * 4.0,
        -0.2f32..=1.2,
        -0.2f32..=1.2,
        -0.2f32..=1.2,
        (
            EXCITATION_PARAMS[0].min - 5.0..=EXCITATION_PARAMS[0].max * 1.5,
            -0.2f32..=1.2,
            EXCITATION_PARAMS[2].min - 0.1..=EXCITATION_PARAMS[2].max * 1.5,
        ),
    )
        .prop_map(
            |(root_hz, structure, damping, spread, (low_cut_hz, transient, drive_limit))| {
                ResonatorParams {
                    root_hz,
                    structure,
                    damping,
                    spread,
                    excitation: ExcitationParams {
                        low_cut_hz,
                        transient,
                        drive_limit,
                    },
                }
            },
        )
}

/// Bank params that are NaN, infinite or extreme in every field.
fn arb_hostile_bank_params() -> impl Strategy<Value = ResonatorParams> {
    (
        arb_hostile_f32(),
        arb_hostile_f32(),
        arb_hostile_f32(),
        arb_hostile_f32(),
        (arb_hostile_f32(), arb_hostile_f32(), arb_hostile_f32()),
    )
        .prop_map(
            |(root_hz, structure, damping, spread, (low_cut_hz, transient, drive_limit))| {
                ResonatorParams {
                    root_hz,
                    structure,
                    damping,
                    spread,
                    excitation: ExcitationParams {
                        low_cut_hz,
                        transient,
                        drive_limit,
                    },
                }
            },
        )
}

/// The documented bank bound: every voice is bounded by its input, an equal-power gain is at most
/// one, and the excitation output is at most `min(drive_limit_max, 6 * peak)`.
fn bank_bound(peak: f32) -> f32 {
    BANK_GAIN * VOICE_COUNT as f32 * (6.0 * peak).min(EXCITATION_PARAMS[2].max)
}

processor_laws!(
    resonator_bank_laws,
    Resonator,
    params: arb_bank_params(),
    hostile: arb_hostile_bank_params(),
    bound: |_: &ResonatorParams, peak: f32| bank_bound(peak),
    // Silent after two and a half root decays (the root rings longest) plus the excitation
    // high-pass settling, with margin.
    tail: |p: &ResonatorParams| (2.5 * p.root_decay_s() * RATE) as usize + 20_000,
);

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// The worst case: longest decay and heaviest drive at either end of structure and across the
    /// root range, with full-scale and hostile input, stays finite and under the bound.
    #[test]
    fn bank_worst_case_stays_under_the_bound(
        root_hz in RESONATOR_PARAMS[0].min..=RESONATOR_PARAMS[0].max,
        structure in prop_oneof![Just(0.0f32), Just(1.0f32)],
        spread in prop_oneof![Just(0.0f32), Just(1.0f32)],
        sign in prop_oneof![Just(1.0f32), Just(-1.0f32)],
        phase in 0usize..64,
        hostile in prop::bool::ANY,
    ) {
        let params = ResonatorParams {
            root_hz,
            structure,
            damping: RESONATOR_PARAMS[2].min,
            spread,
            excitation: ExcitationParams {
                transient: 1.0,
                ..ExcitationParams::default()
            },
        };
        let mut r = Resonator::new(RATE, &params);
        let limit = bank_bound(1.0) * (1.0 + EPSILON);
        for n in 0..20_000usize {
            // Full-scale square wave, sometimes with a non-finite sample mixed in.
            let v = if (n + phase) / 16 % 2 == 0 { sign } else { -sign };
            let v = if hostile && n % 97 == 0 { f32::NAN } else { v };
            let f = r.tick([v, v]);
            prop_assert!(f[0].is_finite() && f[1].is_finite());
            prop_assert!(f[0].abs() <= limit && f[1].abs() <= limit, "{:?} > {}", f, limit);
        }
    }
}

proptest! {
    #[test]
    fn filter_rate_and_params_order_is_irrelevant(
        cutoff in 0.0f32..FILTER_PARAMS[0].max * 1.5,
        rate in 4_000.0f32..96_000.0,
        block in arb_block(),
    ) {
        let params = FilterParams { cutoff_hz: cutoff };
        let mut fa = OnePoleLowPass::default();
        fa.set_params(&params);
        fa.set_sample_rate(rate);
        let mut fb = OnePoleLowPass::default();
        fb.set_sample_rate(rate);
        fb.set_params(&params);
        let oa = render_block(&mut fa, &block);
        let ob = render_block(&mut fb, &block);
        for (a, b) in oa.iter().zip(&ob) {
            prop_assert_eq!(a[0].to_bits(), b[0].to_bits());
            prop_assert_eq!(a[1].to_bits(), b[1].to_bits());
        }
    }
}

// ---------------------------------------------------------------------------
// Non-finite robustness and exact-zero decay
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn filter_state_reaches_exactly_zero_in_silence(
        fc in FILTER_PARAMS[0].min..FILTER_PARAMS[0].max, level in -1.0f32..=1.0
    ) {
        let mut f = OnePoleLowPass::default();
        f.set_sample_rate(48_000.0);
        f.set_params(&FilterParams { cutoff_hz: fc });
        f.reset();
        for _ in 0..1000 { f.tick([level, level]); }
        // Slowest case: 20 Hz cutoff; 1e-30 needs about 69 time constants (~26k samples at
        // alpha ~ 0.0026). 300k samples is ample.
        let mut last = [1.0f32; 2];
        for _ in 0..300_000 { last = f.tick([0.0, 0.0]); }
        prop_assert_eq!(last, [0.0, 0.0]);
    }
}

// ---------------------------------------------------------------------------
// Envelope follower (a mono control source, not a Processor)
// ---------------------------------------------------------------------------

fn arb_envelope_params() -> impl Strategy<Value = EnvelopeParams> {
    // In range and well beyond it, plus non-finite values.
    let ms = |spec: &'static asperitas_dsp::ParamSpec| {
        prop_oneof![
            spec.min..=spec.max,
            (spec.min * 0.01)..=(spec.max * 10.0),
            arb_hostile_f32(),
        ]
    };
    (ms(&ENVELOPE_PARAMS[0]), ms(&ENVELOPE_PARAMS[1])).prop_map(|(attack_ms, release_ms)| {
        EnvelopeParams {
            attack_ms,
            release_ms,
        }
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn envelope_is_finite_non_negative_and_bounded_by_the_input_peak(
        params in arb_envelope_params(),
        input in prop::collection::vec(arb_hostile_f32(), 1..600),
    ) {
        let mut f = EnvelopeFollower::new(RATE, &params);
        let mut peak = 0.0f32;
        for x in input {
            if x.is_finite() { peak = peak.max(x.abs()); }
            let y = f.tick(x);
            prop_assert!(y.is_finite() && y >= 0.0, "y = {}", y);
            // One part in a million of rounding slack: the update is a convex step in f32.
            prop_assert!(y <= peak * (1.0 + 1e-6), "y = {} peak = {}", y, peak);
        }
    }

    #[test]
    fn envelope_block_equals_ticks_and_reset_is_idempotent(
        params in arb_envelope_params(),
        input in prop::collection::vec(arb_hostile_f32(), 1..400),
    ) {
        let mut a = EnvelopeFollower::new(RATE, &params);
        let mut b = a.clone();
        let mut out = vec![0.0f32; input.len()];
        a.process_block(&input, &mut out);
        for (x, o) in input.iter().zip(&out) {
            prop_assert_eq!(b.tick(*x).to_bits(), o.to_bits());
        }
        a.reset();
        let once = a.clone();
        a.reset();
        prop_assert_eq!(a.value().to_bits(), once.value().to_bits());
        prop_assert_eq!(a.value(), 0.0);
    }
}

// ---------------------------------------------------------------------------
// Random walk (a mono control source, not a Processor)
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn random_walk_is_finite_in_range_and_step_bounded(
        seed in any::<u32>(),
        rate in prop_oneof![
            RANDOM_WALK_PARAMS[0].min..=RANDOM_WALK_PARAMS[0].max,
            Just(RANDOM_WALK_PARAMS[0].max),
            arb_hostile_f32(),
        ],
        fs in prop_oneof![Just(44_100.0f32), Just(48_000.0f32), 8_000.0f32..=192_000.0],
    ) {
        let mut w = RandomWalk::new(fs, seed, &RandomWalkParams { rate_hz: rate });
        let bound = w.max_step();
        let mut prev = w.value();
        for _ in 0..4000 {
            let y = w.tick();
            prop_assert!(y.is_finite() && (-1.0..=1.0).contains(&y), "y = {}", y);
            // Slack for f32 rounding in the interpolation.
            prop_assert!((y - prev).abs() <= bound * 1.0001 + 1e-6, "step {} bound {}", (y - prev).abs(), bound);
            prev = y;
        }
    }

    #[test]
    fn random_walk_block_equals_ticks_for_any_split(
        seed in any::<u32>(),
        rate in RANDOM_WALK_PARAMS[0].min..=RANDOM_WALK_PARAMS[0].max,
        splits in prop::collection::vec(1usize..700, 1..8),
    ) {
        let mut a = RandomWalk::new(RATE, seed, &RandomWalkParams { rate_hz: rate });
        let mut b = a.clone();
        for len in splits {
            let mut out = vec![0.0f32; len];
            a.process_block(&mut out);
            for o in &out {
                prop_assert_eq!(b.tick().to_bits(), o.to_bits());
            }
        }
        a.reset();
        let mut fresh = RandomWalk::new(RATE, seed, &RandomWalkParams { rate_hz: rate });
        // Same rate in force, so reset replays the start of the sequence.
        for _ in 0..300 {
            prop_assert_eq!(a.tick().to_bits(), fresh.tick().to_bits());
        }
    }
}

#[test]
fn gain_smoother_tail_reaches_exactly_zero() {
    let mut g = Gain::default();
    g.set_sample_rate(48_000.0);
    g.set_params(&GainParams { gain_db: -1000.0 });
    let mut last = [1.0f32; 2];
    for _ in 0..200_000 {
        last = g.tick([1.0, 1.0]);
    }
    assert_eq!(last, [0.0, 0.0]);
}

// ---------------------------------------------------------------------------
// Pitch tracker (a mono control source, not a Processor)
// ---------------------------------------------------------------------------

#[cfg(feature = "pitch")]
fn arb_pitch_sample() -> impl Strategy<Value = f32> {
    prop_oneof![
        8 => -1.0f32..=1.0,
        1 => -1e30f32..=1e30,
        1 => prop::sample::select(vec![
            f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, f32::MIN, 1e-40, 0.0,
        ]),
    ]
}

#[cfg(feature = "pitch")]
proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn pitch_outputs_are_always_finite_and_confidence_is_in_unit_range(
        input in prop::collection::vec(arb_pitch_sample(), 0..3000),
        split in 1usize..200,
        threshold in prop_oneof![Just(f32::NAN), -1.0f32..2.0],
    ) {
        let mut t = PitchTracker::new(RATE, &PitchParams { clarity_threshold: threshold });
        for chunk in input.chunks(split) {
            t.process_block(chunk);
            prop_assert!(t.estimate_hz().is_finite() && t.estimate_hz() >= 0.0);
            prop_assert!((0.0..=1.0).contains(&t.confidence()));
        }
    }

    #[test]
    fn pitch_block_split_does_not_change_the_result(
        input in prop::collection::vec(-1.0f32..=1.0, 0..2000),
        split in 1usize..200,
    ) {
        let mut a = PitchTracker::new(RATE, &PitchParams::default());
        let mut b = PitchTracker::new(RATE, &PitchParams::default());
        for &x in &input {
            a.tick(x);
        }
        for chunk in input.chunks(split) {
            b.process_block(chunk);
        }
        prop_assert_eq!(a.estimate_hz().to_bits(), b.estimate_hz().to_bits());
        prop_assert_eq!(a.confidence().to_bits(), b.confidence().to_bits());
    }
}

// ---------------------------------------------------------------------------
// Drone
// ---------------------------------------------------------------------------

#[cfg(feature = "drone")]
mod drone {
    use super::*;
    use asperitas_dsp::{Drone, DroneParams, DRONE_PARAMS};

    /// Params in and a little beyond the table range. The envelope is short enough for the
    /// blocks the laws run.
    fn arb_params(gate: impl Strategy<Value = bool>) -> impl Strategy<Value = DroneParams> {
        let [root, level, cutoff, ..] = DRONE_PARAMS;
        (
            root.min * 0.5..=root.max * 1.5,
            level.min - 20.0..=level.max + 10.0,
            cutoff.min * 0.5..=cutoff.max * 2.0,
            -0.2f32..=1.2,
            gate,
            (
                0.0f32..=50.0,
                0.0f32..=50.0,
                -5.0f32..=40.0,
                -0.2f32..=1.2,
                0.0f32..=50.0,
                -0.2f32..=1.2,
            ),
        )
            .prop_map(
                |(
                    root_hz,
                    level_db,
                    cutoff_hz,
                    resonance,
                    gate,
                    (attack_ms, release_ms, detune_cents, saw, decay_ms, sustain),
                )| DroneParams {
                    root_hz,
                    level_db,
                    cutoff_hz,
                    resonance,
                    gate,
                    attack_ms,
                    release_ms,
                    detune_cents,
                    saw,
                    decay_ms,
                    sustain,
                },
            )
    }

    fn arb_hostile_params() -> impl Strategy<Value = DroneParams> {
        let h = arb_hostile_f32;
        (
            h(),
            h(),
            h(),
            h(),
            any::<bool>(),
            (h(), h(), h(), h(), h(), h()),
        )
            .prop_map(
                |(
                    root_hz,
                    level_db,
                    cutoff_hz,
                    resonance,
                    gate,
                    (attack_ms, release_ms, detune_cents, saw, decay_ms, sustain),
                )| {
                    DroneParams {
                        root_hz,
                        level_db,
                        cutoff_hz,
                        resonance,
                        gate,
                        attack_ms,
                        release_ms,
                        detune_cents,
                        saw,
                        decay_ms,
                        sustain,
                    }
                },
            )
    }

    /// The linear level, whatever the input. A drone that was silent starts at its own level.
    fn bound(p: &DroneParams, _peak: f32) -> f32 {
        let [_, level, ..] = DRONE_PARAMS;
        libm::powf(10.0, p.level_db.clamp(level.min, level.max) / 20.0)
    }

    // Silence in gives silence out only while the gate is off, so the harness runs with it off and
    // the laws that also hold for a sounding drone run again below. `law_param_step_is_smooth` is
    // not among those: a saw's edges are as steep as a click, so `transitions_do_not_click`
    // replaces it.
    processor_laws!(
        released_laws,
        Drone,
        params: arb_params(Just(false)),
        hostile: arb_hostile_params(),
        bound: bound,
        tail: |_: &DroneParams| 1,
    );

    /// The largest second difference in either channel. A click, a jump in value or slope, stands
    /// far above that of a signal low-passed at a few hundred hertz.
    fn roughness(y: &[Frame]) -> f32 {
        y.windows(3)
            .flat_map(|w| [0, 1].map(|c| (w[2][c] - 2.0 * w[1][c] + w[0][c]).abs()))
            .fold(0.0, f32::max)
    }

    /// Settings under which a held drone is smooth.
    fn arb_smooth_params() -> impl Strategy<Value = DroneParams> {
        (
            27.5f32..=110.0,
            -40.0f32..=0.0,
            100.0f32..=250.0,
            0.0f32..=0.3,
            10.0f32..=60.0,
            10.0f32..=60.0,
            0.0f32..=1.0,
            (10.0f32..=60.0, 0.0f32..=1.0),
        )
            .prop_map(
                |(
                    root_hz,
                    level_db,
                    cutoff_hz,
                    resonance,
                    attack_ms,
                    release_ms,
                    saw,
                    (decay_ms, sustain),
                )| DroneParams {
                    root_hz,
                    level_db,
                    cutoff_hz,
                    resonance,
                    gate: true,
                    attack_ms,
                    release_ms,
                    saw,
                    decay_ms,
                    sustain,
                    ..DroneParams::default()
                },
            )
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn sounding_laws(
            params in arb_params(Just(true)),
            other in arb_params(any::<bool>()),
            history_a in arb_block(),
            history_b in arb_block(),
            probe in arb_block(),
        ) {
            law_finite_and_bounded::<Drone>(&params, &probe, bound)?;
            law_block_equals_tick::<Drone>(&params, &probe)?;
            law_reset_forgets_history::<Drone>(&params, &other, &history_a, &history_b, &probe)?;
        }

        /// Any sequence of params and gates, a new one each block, hostile ones included.
        #[test]
        fn any_sequence_is_finite_and_never_above_full_scale(
            steps in prop::collection::vec(
                prop_oneof![
                    4 => arb_params(any::<bool>()).boxed(),
                    1 => arb_hostile_params().boxed(),
                ],
                1..200,
            ),
        ) {
            let mut d = Drone::default();
            for p in &steps {
                d.set_params(p);
                for f in render_block(&mut d, &[Frame::default(); 32]) {
                    prop_assert!(f.iter().all(|v| v.is_finite() && v.abs() <= 1.0), "{:?}", f);
                }
            }
        }

        /// A press, a change of every setting while held, and releases and presses part-way through
        /// every stage of the envelope are no rougher than a held drone can be, plus the bends the
        /// envelope and the level glide are meant to have.
        #[test]
        fn transitions_do_not_click(
            a in arb_smooth_params(),
            b in arb_smooth_params(),
            hold in 3000usize..6000,
            part in 0.05f32..0.95,
        ) {
            let louder = bound(&a, 0.0).max(bound(&b, 0.0));
            // The roughest a held drone gets: the edges of five full saws, a jump of about 1
            // together, landing on one sample of a two-pole low-pass at the highest cutoff the
            // drift reaches. Calculated, because the edges take minutes to line up in a render.
            let cutoff = a.cutoff_hz.max(b.cutoff_hz) * 2f32.powf(0.25);
            let edges = louder * (core::f32::consts::TAU * cutoff / RATE).powi(2);
            // The level and the sustain glide exponentially over 20 ms, so their slopes start
            // abruptly: at most the step over the time constant, times a signal of about a half.
            let step = (bound(&a, 0.0) - bound(&b, 0.0)).abs()
                + louder * (a.sustain - b.sustain).abs();
            let corner = 0.5 * step / (0.02 * RATE);
            // The envelope is a product of two smoothsteps, one for the attack and release and one
            // for the decay, each at most 1.5 times as steep as its ramp and curved by at most 6
            // over the square of its length.
            let rate = |ms: f32| 1000.0 / (ms * RATE);
            let attack = rate(a.attack_ms.min(b.attack_ms));
            let release = rate(a.release_ms.min(b.release_ms));
            let decay = rate(a.decay_ms.min(b.decay_ms));
            let curve = louder * 6.0 * (attack.max(release) + decay).powi(2);
            // A ramp that turns round part-way bends by the sum of its two slopes. A press in a
            // release turns both ramps at once, the decay's to the attack's rate.
            let turn = 0.5 * louder * 1.5 * ((attack + release) + (decay + attack));
            let allowed = edges + corner + curve + turn + EPSILON;

            let samples = |ms: f32| (ms * RATE / 1000.0) as usize;
            let released = DroneParams { gate: false, ..b.clone() };
            let mut d = Drone::new(RATE, &released);
            let mut y = Vec::new();
            for (params, frames) in [
                (&released, 10),
                (&a, hold),
                (&b, hold),
                (&released, samples(part * b.release_ms)),
                (&a, hold),
                (&released, hold),
                // Released mid-attack, and pressed again.
                (&a, samples(part * a.attack_ms)),
                (&released, samples(part * b.release_ms)),
                (&a, hold),
                (&released, hold),
                // Released mid-decay, and pressed again.
                (&a, samples(a.attack_ms + part * a.decay_ms)),
                (&released, samples(part * b.release_ms)),
                (&a, hold),
                (&released, hold),
            ] {
                d.set_params(params);
                y.extend(render_block(&mut d, &vec![Frame::default(); frames]));
            }
            let rough = roughness(&y);
            prop_assert!(rough <= allowed, "roughness {} above {}", rough, allowed);
        }

        #[test]
        fn exactly_silent_once_the_release_is_over(
            params in arb_params(Just(true)),
            release_ms in 10.0f32..200.0,
            hold in 1usize..10_000,
        ) {
            let mut p = DroneParams { release_ms, ..params };
            let mut d = Drone::new(RATE, &p);
            render_block(&mut d, &vec![Frame::default(); hold]);
            p.gate = false;
            d.set_params(&p);
            let release = (release_ms * RATE / 1000.0) as usize + 2;
            render_block(&mut d, &vec![Frame::default(); release]);
            for f in render_block(&mut d, &[Frame::default(); 5000]) {
                prop_assert_eq!(f, [0.0, 0.0]);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Drone behind a pedal
// ---------------------------------------------------------------------------

#[cfg(feature = "pedal-drone")]
mod pedal_drone {
    use super::*;
    use asperitas_dsp::{PedalDrone, PedalDroneControls, PEDAL_DRONE_PARAMS};

    /// Positions in and a little beyond knob travel, with the pedal at `gate`.
    fn arb_controls(
        gate: impl Strategy<Value = bool>,
    ) -> impl Strategy<Value = PedalDroneControls> {
        (prop::array::uniform10(-0.2f32..=1.2), gate).prop_map(|(mut positions, gate)| {
            let pedal = PEDAL_DRONE_PARAMS
                .iter()
                .position(|p| p.name == "gate")
                .unwrap();
            positions[pedal] = f32::from(u8::from(gate));
            PedalDroneControls { positions }
        })
    }

    fn arb_hostile_controls() -> impl Strategy<Value = PedalDroneControls> {
        prop::array::uniform10(arb_hostile_f32())
            .prop_map(|positions| PedalDroneControls { positions })
    }

    // With the pedal up nothing but the dry signal may pass.
    processor_laws!(
        pedal_up_laws,
        PedalDrone,
        params: arb_controls(Just(false)),
        hostile: arb_hostile_controls(),
        bound: |_: &PedalDroneControls, peak| peak,
        tail: |_: &PedalDroneControls| 1,
    );

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// A plucked note and then any moves of the pedal and knobs: the pad stays below full
        /// scale over the dry signal.
        #[test]
        fn a_sounding_pad_is_bounded(
            hz in 80.0f32..1000.0,
            steps in prop::collection::vec(arb_controls(any::<bool>()), 1..100),
        ) {
            let mut stage = PedalDrone::default();
            let note: Vec<Frame> = (0..12_000)
                .map(|n| [0.5 * (std::f32::consts::TAU * ((hz * n as f32 / RATE) % 1.0)).sin(); 2])
                .collect();
            prop_assert_eq!(render_block(&mut stage, &note), note);
            for controls in &steps {
                stage.set_params(controls);
                for f in render_block(&mut stage, &[Frame::default(); 256]) {
                    prop_assert!(f.iter().all(|v| v.is_finite() && v.abs() <= 1.0), "{:?}", f);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Reverse echo
// ---------------------------------------------------------------------------

#[cfg(feature = "echo")]
mod echo {
    use super::*;
    use asperitas_dsp::{Echo, EchoControls, ECHO_BUFFER_SAMPLES, ECHO_PARAMS};
    use core::f32::consts::TAU;

    type E = Echo<Vec<f32>>;

    const ON: usize = 0;
    const MIX: usize = 1;
    const LENGTH: usize = 2;
    const FEEDBACK: usize = 3;
    const SMEAR: usize = 6;
    const SOFTEN: usize = 7;

    /// Positions in and a little beyond knob travel, with length and feedback from the given ranges.
    fn arb_controls(
        on: impl Strategy<Value = bool>,
        length: impl Strategy<Value = f32>,
        feedback: impl Strategy<Value = f32>,
    ) -> impl Strategy<Value = EchoControls> {
        let knob = || -0.2f32..=1.2;
        (
            on,
            knob(),
            length,
            feedback,
            knob(),
            knob(),
            knob(),
            knob(),
            knob(),
        )
            .prop_map(
                |(on, mix, length, feedback, width, octaves, smear, soften, drift)| EchoControls {
                    positions: [
                        f32::from(u8::from(on)),
                        mix,
                        length,
                        feedback,
                        width,
                        octaves,
                        smear,
                        soften,
                        drift,
                    ],
                },
            )
    }

    fn any_controls() -> impl Strategy<Value = EchoControls> {
        arb_controls(any::<bool>(), -0.2f32..=1.2, -0.2f32..=1.2)
    }

    /// Samples after which the line is below 1e-6 of what was in it: the passes that takes at this
    /// feedback, each of three lengths, and time for the smoothers and filters.
    fn decay_samples(c: &EchoControls) -> usize {
        let value = |i: usize| ECHO_PARAMS[i].from_normalised(c.positions[i]);
        let passes = if value(FEEDBACK) > 0.0 {
            (1e-6f32.ln() / value(FEEDBACK).ln()).ceil().max(1.0)
        } else {
            1.0
        };
        let pass = 3.0 * value(LENGTH) * RATE / 1000.0 + 100.0;
        (passes * pass) as usize + SETTLE + SMEAR_TAIL
    }

    /// The smoothers and one-poles take less than this to reach exactly zero.
    const SETTLE: usize = 48_000;

    /// And the all-pass stages that smear, to fall to their floor.
    const SMEAR_TAIL: usize = 12 * 48_000;

    processor_laws!(
        echo_laws,
        E,
        // Short lengths and little feedback, so that the tail law is over soon. The tests below
        // cover the rest.
        params: arb_controls(any::<bool>(), -0.2f32..=0.1, -0.2f32..=0.05),
        hostile: prop::array::uniform9(arb_hostile_f32())
            .prop_map(|positions| EchoControls { positions }),
        bound: |_: &EchoControls, peak| peak + 1.0,
        tail: decay_samples,
    );

    /// White noise in `[-peak, peak]`.
    fn noise(seed: u32, peak: f32) -> impl FnMut() -> Frame {
        let mut state = seed | 1;
        let mut draw = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            peak * (state as f32 / u32::MAX as f32 * 2.0 - 1.0)
        };
        move || [draw(), draw()]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// At full scale and maximum feedback, over many grains and any knob moves. The input is a
        /// tone that repeats itself, a square wave or noise: what builds up most.
        #[test]
        fn bounded_at_maximum_feedback(
            steps in prop::collection::vec(any_controls(), 1..12),
            hz in 40.0f32..2000.0,
            kind in 0..3,
            seed in any::<u32>(),
        ) {
            let mut echo = E::default();
            let mut noise = noise(seed, 1.0);
            let mut n = 0usize;
            let mut loudest = 0.0f32;
            for (i, step) in steps.iter().enumerate() {
                let mut c = step.clone();
                c.positions[FEEDBACK] = 1.0;
                if i == 0 {
                    c.positions[..=LENGTH].copy_from_slice(&[1.0, 1.0, 0.0]);
                }
                echo.set_params(&c);
                for _ in 0..24_000 {
                    let tone = (TAU * ((hz * n as f32 / RATE) % 1.0)).sin();
                    let x = match kind {
                        0 => [tone; 2],
                        1 => [tone.signum(); 2],
                        _ => noise(),
                    };
                    let y = echo.tick(x);
                    for ch in 0..2 {
                        prop_assert!(y[ch].is_finite());
                        prop_assert!(y[ch].abs() <= x[ch].abs() + 1.0 + 1e-5, "{:?} -> {:?}", x, y);
                        loudest = loudest.max((y[ch] - x[ch]).abs());
                    }
                    n += 1;
                }
            }
            prop_assert!(loudest > 0.05, "no echo: {}", loudest);
        }

        #[test]
        fn recovers_from_any_input_at_any_feedback(
            hostile in prop::array::uniform9(arb_hostile_f32()),
            bad in prop::collection::vec(arb_hostile_frame(), 1..200),
        ) {
            let mut echo = E::default();
            echo.set_params(&EchoControls { positions: hostile });
            for x in bad.iter().cycle().take(12_000) {
                let y = echo.wet(*x);
                prop_assert!(y.iter().all(|v| v.abs() <= 1.0 + 1e-5), "{:?}", y);
            }
            echo.set_params(&EchoControls::default());
            for f in render_block(&mut echo, &vec![Frame::default(); 48_000]) {
                prop_assert!(f.iter().all(|v| v.abs() <= 1.0 + 1e-5), "{:?}", f);
            }
        }

        /// A burst dies away at any feedback up to 0.9, and once it is switched off the dry signal
        /// is all there is after one pass at the maximum too.
        #[test]
        fn tails_decay_and_off_is_exactly_dry(
            feedback in 0.0f32..=0.9,
            length in 0.0f32..=0.2,
            seed in any::<u32>(),
        ) {
            let mut c = EchoControls::default();
            c.positions[MIX] = 1.0;
            c.positions[LENGTH] = length;
            c.positions[FEEDBACK] = ECHO_PARAMS[FEEDBACK].to_normalised(feedback);
            let mut burst = noise(seed, 1.0);
            let burst: Vec<Frame> = (0..12_000).map(|_| burst()).collect();

            let mut echo = E::default();
            echo.set_params(&c);
            echo.reset();
            prop_assert!(render_block(&mut echo, &burst) != burst);
            render_block(&mut echo, &vec![Frame::default(); decay_samples(&c)]);
            let after = render_block(&mut echo, &vec![Frame::default(); 24_000]);
            prop_assert!(peak_of(&after) < 1e-6, "{}", peak_of(&after));

            c.positions[FEEDBACK] = 1.0;
            echo.set_params(&c);
            render_block(&mut echo, &burst);
            c.positions[ON] = 0.0;
            echo.set_params(&c);
            c.positions[FEEDBACK] = 0.0;
            render_block(&mut echo, &vec![Frame::default(); decay_samples(&c)]);
            prop_assert_eq!(render_block(&mut echo, &burst), burst);
        }

        /// A low tone over many grain edges with steps in every control. No sample-to-sample change
        /// is larger than the tone, played back as fast as the fastest reader, and the fades and
        /// smoothers account for.
        #[test]
        fn no_clicks_at_grain_edges_or_steps(
            steps in prop::collection::vec(
                (arb_controls(any::<bool>(), -0.2f32..=1.2, 0.0f32..=0.35), 1_000usize..9_000),
                8..24,
            ),
            hz in 80.0f32..200.0,
        ) {
            const LEVEL: f32 = 0.3;
            let g = 0.35 * ECHO_PARAMS[FEEDBACK].max;
            // The high-pass can raise a tone that starts abruptly, by less than this.
            let input = 1.2 * LEVEL;
            let line = input / (1.0 - g);
            // One time constant of the smoothers, and the crossfade, in samples.
            let (smoother, fade) = (0.01 * RATE, 0.02 * RATE);
            // Change of the echoes from the crossfade (between grains up to two peaks apart, at the
            // slope 1.5 of a smoothstep) and from the octave level.
            let edges = line * (2.0 * 1.5 / fade + 1.0 / smoother);
            // The octave up moves through the line at twice the speed, plus the flutter and drift.
            let speed = 2.02;
            let recorded = input * TAU * hz / RATE + input / smoother;
            let slope = (recorded + g * edges + g * line / smoother) / (1.0 - speed * g);
            let allowed = speed * slope + edges + line / smoother;

            let mut echo = E::default();
            let mut last = [0.0f32; 2];
            let mut worst = 0.0f32;
            let mut n = 0;
            for (c, frames) in &steps {
                // The bound is for the line without the all-pass stages or the softening.
                let mut c = c.clone();
                c.positions[SMEAR] = 0.0;
                c.positions[SOFTEN] = 0.0;
                echo.set_params(&c);
                for _ in 0..*frames {
                    let x = LEVEL * (TAU * ((hz * n as f32 / RATE) % 1.0)).sin();
                    let y = echo.wet([x; 2]);
                    worst = worst.max((y[0] - last[0]).abs()).max((y[1] - last[1]).abs());
                    last = y;
                    n += 1;
                }
            }
            prop_assert!(worst <= allowed, "step of {} above {}", worst, allowed);
        }

        /// A buffer full of garbage, and one with a history in it, are as good as a silent one, in
        /// blocks of any length.
        #[test]
        fn old_buffer_contents_and_block_length_do_not_matter(
            c in arb_controls(Just(true), 0.0f32..=1.0, 0.0f32..=1.0),
            seed in any::<u32>(),
            chunk in 1usize..700,
        ) {
            let mut signal = noise(seed, 0.5);
            let signal: Vec<Frame> = (0..60_000).map(|_| signal()).collect();
            let mut fresh = Echo::new(RATE, vec![0.0; ECHO_BUFFER_SAMPLES], &c);
            let want = render_block(&mut fresh, &signal);
            let garbage = vec![f32::NAN; ECHO_BUFFER_SAMPLES];
            let mut dirty = Echo::new(RATE, garbage, &c);
            fresh.reset();
            for echo in [&mut dirty, &mut fresh] {
                let mut got = signal.clone();
                got.chunks_mut(chunk).for_each(|b| echo.process_block(b));
                prop_assert!(got == want);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Chord root analyzer
// ---------------------------------------------------------------------------

#[cfg(feature = "chord")]
mod chord_laws {
    use super::*;
    use asperitas_dsp::{chord_root, Decimator, CHORD_WINDOW};

    /// A major triad with the root at `low_hz`.
    fn triad(low_hz: f32) -> Vec<f32> {
        (0..CHORD_WINDOW)
            .map(|n| {
                let t = n as f32 / 6_000.0;
                [1.0, 1.26, 1.498, 2.0]
                    .map(|r| 0.1 * (2.0 * std::f32::consts::PI * low_hz * r * t).sin())
                    .iter()
                    .sum()
            })
            .collect()
    }

    /// The root of a triad at `low_hz` is the same at any level.
    ///
    /// Within 40 cents of a semitone there must be a root, and any gain keeps it. About halfway
    /// between two semitones several roots are almost equally good: there may be none, and the
    /// rounding of a gain can pick another. A power of two does not round, so there the gain is
    /// the nearest one.
    fn check_level(low_hz: f32, gain_db: f32) -> Result<(), TestCaseError> {
        let note = 69.0 + 12.0 * (low_hz / 440.0).log2();
        let near_a_semitone = (note - note.round()).abs() <= 0.4;
        let mut gain = 10.0f32.powf(gain_db / 20.0);
        if !near_a_semitone {
            gain = 2.0f32.powi(gain.log2().round() as i32);
        }

        let window = triad(low_hz);
        let scaled: Vec<f32> = window.iter().map(|v| v * gain).collect();
        let root = chord_root(&window, 6_000.0).root;
        prop_assert!(root.is_some() || !near_a_semitone);
        prop_assert_eq!(chord_root(&scaled, 6_000.0).root, root);
        Ok(())
    }

    #[test]
    fn level_does_not_change_the_root_halfway_between_semitones() {
        for low_hz in [84.83022, 89.88, 95.22196, 95.23906, 127.12816] {
            for gain_db in [-40.0, 0.0, 20.0, 200.0] {
                check_level(low_hz, gain_db).unwrap();
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn any_input_gives_a_sane_answer(
            window in prop::collection::vec(any::<f32>(), 0..3000),
            rate in prop_oneof![Just(6_000.0f32), any::<f32>()],
        ) {
            let e = chord_root(&window, rate);
            prop_assert!((0.0..=1.0).contains(&e.confidence), "{:?}", e);
            prop_assert_eq!(e.root.is_some(), e.quality.is_some());
            prop_assert!(e.root.is_none_or(|r| r < 12) && e.bass.is_none_or(|b| b < 12));
        }

        #[test]
        fn level_does_not_change_the_root(low_hz in 82.0f32..330.0, gain_db in -40.0f32..200.0) {
            check_level(low_hz, gain_db)?;
        }

        #[test]
        fn the_decimator_recovers_from_any_input(
            input in prop::collection::vec(any::<f32>(), 0..200),
        ) {
            let mut d = Decimator::new(48_000.0);
            for x in input {
                d.tick(x);
            }
            for _ in 0..48_000 {
                d.tick(0.0);
            }
            for _ in 0..64 {
                prop_assert!(d.tick(0.0).is_none_or(|y| y.abs() < 1e-3));
            }
        }
    }
}
