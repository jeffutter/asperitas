//! Compare a replayed-excerpt capture with what `asperitas-cli process` produces for the same audio.
//!
//! The rig replays an installed QSPI excerpt through the DAC; the loopback returns it through the
//! ADC. The reference is the same excerpt PCM run through the processor the capture was taken
//! with ([`FxSetting`], the `CTL FX` selection and any `CTL SET` knob overrides: bypass, the
//! `Asperitas` patch, the resonator with modulation and a tracked root, or the pedal drone), using the code and the
//! int16-to-float convention `asperitas-cli process` uses. Bypass (the default, and what the device
//! does unless told otherwise) is identity.
//!
//! The resonator reference also reproduces two things the device does that move its output
//! audibly: the stage starts at its default knobs on the first sample of the excerpt and smooths
//! towards the overrides, and every override arrives as a 16-bit wire level. A long ring turns a
//! one-step pitch difference into a large phase difference.
//!
//! The pedal drone's reference is driven the same way, but for the pedal: the pad's oscillators start
//! at the same phase on every press from silence, so a pad that starts a millisecond off is a
//! different signal. On the device it starts when the root analysis is done, which the script cannot
//! say. So the reference takes the block of each start and release from the capture's `DRONEPAD`
//! records, and a pad on another root than the device's is reported as such
//! ([`CompareError::RootMismatch`]) and not as a residual.
//!
//! Because the reference already contains the commanded processing, the fitted loop gain stays
//! comparable to [`thresholds::LOOP_GAIN_DB`] at every setting: a capture processed with a
//! different gain than the reference shows up as loop-gain deviation (and, for a low-pass, as
//! residual), never as a silent re-normalization.
//!
//! The loop is AC coupled, so [`compare`] first passes the reference through a first-order
//! high-pass at [`thresholds::LOOP_HIGHPASS_HZ`]; [`Reference`] itself stays the unfiltered render.
//! The capture is then aligned to that, a least-squares gain and DC offset are fitted and removed
//! (the loop gain and converter offset), and the remaining residual is reported in LSB and in dB
//! relative to the filtered reference. Why that cannot be zero is written at
//! [`thresholds::COMPARE_RESIDUAL_RMS_DB`].

use std::fmt;

use asperitas_dsp::asperitas::BLOCK_FRAMES;
use asperitas_dsp::automation::{Automation, ControlSurface};
use asperitas_dsp::pedal_drone::{PedalDroneControls, PedalState, PEDAL_DRONE_PARAMS};
use asperitas_dsp::resonator_controls::ResonatorControls;
use asperitas_host::excerpt::{parse_wav, WavError};
use asperitas_host::session::Sidecar;
use asperitas_stimulus::replay_fx::{FxKind, ReplayFx, MAX_KNOBS};
use asperitas_wire::capture::SAMPLE_RATE_HZ;
use asperitas_wire::console::{DronePad, PadChange};
use asperitas_wire::control::{level_to_wire, wire_to_level};
use asperitas_wire::frame::crc16_ccitt;
use serde::{Serialize, Serializer};

use crate::align::{align, assert_stable, AlignError};
use crate::capture::{Capture, FULL_SCALE};
use crate::thresholds;

/// The effect stage of the replay, as `CTL FX f=<code>` and any `CTL SET` overrides carry it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct FxSetting {
    /// Wire code: 0 bypass, 1 patch, 2 resonator, 3 pedal drone ([`FxKind::from_code`]).
    pub code: u8,
    /// Wire values (`0..=0xFFFF` spanning the normalised knob `0.0..=1.0`) of the knobs the host
    /// overrode, indexed by knob id of the selected stage; `None` leaves the knob at its default.
    #[serde(serialize_with = "overridden")]
    pub knobs: [Option<u16>; MAX_KNOBS],
}

/// Report only up to the last overridden knob.
fn overridden<S: Serializer>(k: &[Option<u16>; MAX_KNOBS], s: S) -> Result<S::Ok, S::Error> {
    let n = k.iter().rposition(Option::is_some).map_or(0, |i| i + 1);
    k[..n].serialize(s)
}

impl FxSetting {
    pub const BYPASS: FxSetting = FxSetting {
        code: 0,
        knobs: [None; MAX_KNOBS],
    };

    /// The effect with wire code `code` and no knob overridden.
    pub fn from_code(code: u8) -> FxSetting {
        FxSetting {
            code,
            knobs: [None; MAX_KNOBS],
        }
    }

    /// This setting with knob `knob` overridden to wire value `value`; `None` for a knob the
    /// selected effect does not have.
    pub fn with_knob(mut self, knob: usize, value: u16) -> Option<FxSetting> {
        if knob >= self.kind()?.knob_count() {
            return None;
        }
        self.knobs[knob] = Some(value);
        Some(self)
    }

    fn kind(self) -> Option<FxKind> {
        FxKind::from_code(self.code)
    }

    /// The knob positions the firmware derives: the stage's defaults, overridden by
    /// `value / u16::MAX`.
    pub fn knob_positions(self) -> [f32; MAX_KNOBS] {
        let mut k = self.kind().map_or([0.0; MAX_KNOBS], FxKind::default_knobs);
        for (slot, over) in k.iter_mut().zip(self.knobs) {
            if let Some(v) = over {
                *slot = wire_to_level(v);
            }
        }
        k
    }
}

/// A parsed automation script for one effect.
#[derive(Clone, Debug)]
pub enum Script {
    Patch(Automation),
    Resonator(Automation<ResonatorControls>),
    PedalDrone(Automation<PedalDroneControls>),
    /// A resonator or pedal drone script as one session delivered it: see [`Script::as_received`].
    Received {
        kind: FxKind,
        start: [f32; MAX_KNOBS],
        /// `(frame, knob, position)` in frame order.
        changes: Vec<(u64, usize, f32)>,
        /// The pads the device started.
        pads: Vec<DronePad>,
    },
}

/// The pedal's knob id on the drone.
fn gate_knob() -> usize {
    PEDAL_DRONE_PARAMS
        .iter()
        .position(|p| p.name == "gate")
        .expect("the drone has a pedal")
}

impl Script {
    /// Parse `text` with the keys of the effect with wire code `code`.
    pub fn parse(code: u8, text: &str, sample_rate: u32) -> Result<Script, String> {
        match FxKind::from_code(code) {
            Some(FxKind::Patch) => Automation::parse(text, sample_rate).map(Script::Patch),
            Some(FxKind::Resonator) => {
                Automation::parse_for(text, sample_rate).map(Script::Resonator)
            }
            Some(FxKind::PedalDrone) => {
                Automation::parse_for(text, sample_rate).map(Script::PedalDrone)
            }
            _ => Err(format!("effect code {code} has no knobs to script")),
        }
    }

    /// This script with each update moved to when the board acknowledged it, `set_t_ms` being
    /// the session's `CTLR OK SET` times in stream order. The host sends one `SET` per knob
    /// before arming and then [`Automation::device_schedule`], a few milliseconds late and with
    /// jitter, which a resonator's long ring turns into a failed alignment. A patch script is
    /// returned unchanged: the patch smooths the difference away.
    ///
    /// The drone's pedal follows `pads` instead, the capture's `DRONEPAD` records: down from the
    /// block a pad started in, up from the block it was released in. A press that never sounded is
    /// left out, and so is the wait of one that did.
    pub fn as_received(
        self,
        side: &Sidecar,
        set_t_ms: &[u32],
        pads: &[DronePad],
    ) -> Result<Script, String> {
        let schedule = match &self {
            Script::Resonator(script) => script.device_schedule(),
            Script::PedalDrone(script) => script.device_schedule(),
            Script::Patch(_) | Script::Received { .. } => return Ok(self),
        };
        let kind = self.kind();
        let knob_count = kind.knob_count();
        if set_t_ms.len() != knob_count + schedule.len() {
            return Err(format!(
                "the capture holds {} CTLR OK SET replies, the script sends {}",
                set_t_ms.len(),
                knob_count + schedule.len()
            ));
        }
        let frames_per_ms = u64::from(SAMPLE_RATE_HZ / 1000);
        let mut changes = schedule
            .iter()
            .zip(&set_t_ms[knob_count..])
            .map(|(&(_, knob, position), &t)| {
                let ms = side
                    .ms_after_arm(t)
                    .ok_or("the sidecar has no arm_t_ms to time the SETs against")?;
                Ok((ms * frames_per_ms, knob, position))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut start = self.knobs_at(0);
        let mut sounding = Vec::new();
        if kind == FxKind::PedalDrone {
            let gate = gate_knob();
            let presses = start[gate] >= 0.5 || changes.iter().any(|c| c.1 == gate && c.2 >= 0.5);
            if presses && pads.is_empty() {
                return Err(
                    "the script presses the pedal, but the capture holds no DRONEPAD".into(),
                );
            }
            start[gate] = 0.0;
            changes.retain(|c| c.1 != gate);
            for pad in pads {
                let position = match pad.did {
                    PadChange::Sounding => 1.0,
                    PadChange::Up => 0.0,
                    PadChange::Waiting | PadChange::Silent => continue,
                };
                let frame = u64::from(pad.block) * BLOCK_FRAMES as u64;
                changes.push((frame, gate, position));
                if pad.did == PadChange::Sounding {
                    sounding.push(*pad);
                }
            }
            changes.sort_by_key(|c| c.0);
        }
        Ok(Script::Received {
            kind,
            start,
            changes,
            pads: sounding,
        })
    }

    fn kind(&self) -> FxKind {
        match self {
            Script::Patch(_) => FxKind::Patch,
            Script::Resonator(_) => FxKind::Resonator,
            Script::PedalDrone(_) => FxKind::PedalDrone,
            Script::Received { kind, .. } => *kind,
        }
    }

    fn knobs_at(&self, frame: u64) -> [f32; MAX_KNOBS] {
        fn fill<C: ControlSurface>(c: C, kind: FxKind) -> [f32; MAX_KNOBS] {
            let mut out = kind.default_knobs();
            out[..c.positions().len()].copy_from_slice(c.positions());
            out
        }
        match self {
            Script::Patch(a) => fill(a.controls_at(frame), self.kind()),
            Script::Resonator(a) => fill(a.controls_at(frame), self.kind()),
            Script::PedalDrone(a) => fill(a.controls_at(frame), self.kind()),
            Script::Received { start, changes, .. } => {
                let mut out = *start;
                for &(_, knob, position) in changes.iter().take_while(|c| c.0 <= frame) {
                    out[knob] = position;
                }
                out
            }
        }
    }
}

/// `knobs` as the device receives them: each through the 16-bit wire level. Positions outside
/// `0..=1` cannot be sent and are left as they are.
fn over_the_wire(knobs: [f32; MAX_KNOBS]) -> [f32; MAX_KNOBS] {
    knobs.map(|p| level_to_wire(f64::from(p)).map_or(p, wire_to_level))
}

/// The reference side: the excerpt as `asperitas-cli process` renders its left lane at the same
/// processor and parameters the firmware's replay used.
#[derive(Clone, Debug)]
pub struct Reference {
    /// Left-lane samples, float in [-1, 1].
    pub samples: Vec<f32>,
    /// CRC-16/CCITT-FALSE of the excerpt PCM, as the install (`EXCOK`) and replay (`EXCPLAY`) record.
    pub pcm_crc16: u16,
}

impl Reference {
    /// Build the reference from the bytes of a mono 48 kHz 16-bit WAV (an `audio/instruments` clip).
    pub fn from_excerpt_wav(raw: &[u8]) -> Result<Reference, CompareError> {
        Self::from_excerpt_wav_fx(raw, FxSetting::BYPASS)
    }

    /// As [`Reference::from_excerpt_wav`], processed by `fx`.
    pub fn from_excerpt_wav_fx(raw: &[u8], fx: FxSetting) -> Result<Reference, CompareError> {
        Self::build(raw, fx, None)
    }

    /// As [`Reference::from_excerpt_wav_fx`], with every knob following `script` from the start
    /// of the excerpt, which is when the capture arms and the session's script starts. The knobs
    /// change on the block grid of [`Automation::for_each_block`], the same one
    /// `asperitas-cli process --automation` renders with. `fx` gives the effect selection, which
    /// must be the script's; its knob overrides are superseded by the script.
    pub fn from_excerpt_wav_automated(
        raw: &[u8],
        fx: FxSetting,
        script: &Script,
    ) -> Result<Reference, CompareError> {
        Self::build(raw, fx, Some(script))
    }

    fn build(
        raw: &[u8],
        fx: FxSetting,
        script: Option<&Script>,
    ) -> Result<Reference, CompareError> {
        let pcm = parse_wav(raw).map_err(CompareError::Wav)?;
        let kind = fx.kind().ok_or(CompareError::UnknownFx(fx.code))?;
        if script.is_some_and(|s| s.kind() != kind) {
            return Err(CompareError::UnknownFx(fx.code));
        }
        // `asperitas-cli` widens int16 with `asperitas_dsp::pcm::i16_to_f32` and feeds the same value to both lanes.
        let mut frames: Vec<[f32; 2]> = pcm
            .chunks_exact(2)
            .map(|b| {
                let v = asperitas_dsp::pcm::i16_to_f32(i16::from_le_bytes([b[0], b[1]]));
                [v, v]
            })
            .collect();
        let knobs_at =
            |frame: u64| script.map_or_else(|| fx.knob_positions(), |s| s.knobs_at(frame));
        let mut replay = ReplayFx::new();
        let mut pads = match script {
            Some(Script::Received { pads, .. }) => pads.as_slice(),
            _ => &[],
        };
        if matches!(kind, FxKind::Resonator | FxKind::PedalDrone) {
            // As the rig callback: selected at the defaults, overridden block by block.
            replay.select(kind, kind.default_knobs());
            for (block, chunk) in frames.chunks_mut(BLOCK_FRAMES).enumerate() {
                replay.set_knobs(over_the_wire(knobs_at((block * BLOCK_FRAMES) as u64)));
                replay.process(chunk);
                if let Some((pad, rest)) = pads.split_first() {
                    if pad.block as usize == block {
                        check_root(pad, replay.pedal_drone().state())?;
                        pads = rest;
                    }
                }
            }
        } else {
            replay.select(kind, knobs_at(0));
            for (block, chunk) in frames.chunks_mut(BLOCK_FRAMES).enumerate() {
                replay.set_knobs(knobs_at((block * BLOCK_FRAMES) as u64));
                replay.process(chunk);
            }
        }
        let samples = frames.iter().map(|f| f[0]).collect();
        Ok(Reference {
            samples,
            pcm_crc16: crc16_ccitt(pcm),
        })
    }
}

/// Whether the reference's pad took the root the device's did, to a cent.
fn check_root(pad: &DronePad, state: PedalState) -> Result<(), CompareError> {
    let device_hz = f64::from(pad.root_mhz) / 1000.0;
    let reference_hz = match state {
        PedalState::Sounding(root) => Some(f64::from(root.hz)),
        _ => None,
    };
    if reference_hz.is_some_and(|hz| (1200.0 * (hz / device_hz).log2()).abs() < 1.0) {
        return Ok(());
    }
    Err(CompareError::RootMismatch {
        block: pad.block,
        device_hz,
        reference_hz,
    })
}

#[derive(Debug)]
pub enum CompareError {
    Wav(WavError),
    /// The device's pad took another root than the reference's, which had none if `None`.
    RootMismatch {
        block: u32,
        device_hz: f64,
        reference_hz: Option<f64>,
    },
    /// The `CTL FX` code names no effect.
    UnknownFx(u8),
    /// The reference is shorter than one alignment window.
    ReferenceTooShort {
        have: usize,
        need: usize,
    },
    /// The capture does not extend past the loopback delay by the reference length.
    CaptureTooShort {
        have: usize,
        need: usize,
    },
    Align(AlignError),
    /// The residual is outside the documented tolerance.
    OutOfTolerance(String),
}

impl fmt::Display for CompareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompareError::Wav(e) => write!(f, "excerpt WAV rejected: {e:?}"),
            CompareError::RootMismatch {
                block,
                device_hz,
                reference_hz,
            } => {
                write!(
                    f,
                    "the pad of block {block} is on {device_hz:.2} Hz, the reference's "
                )?;
                match reference_hz {
                    Some(hz) => write!(f, "on {hz:.2} Hz"),
                    None => write!(f, "did not sound"),
                }
            }
            CompareError::UnknownFx(c) => write!(f, "unknown effect code {c}"),
            CompareError::ReferenceTooShort { have, need } => {
                write!(f, "reference has {have} samples, need at least {need}")
            }
            CompareError::CaptureTooShort { have, need } => {
                write!(f, "capture has {have} samples, need {need}")
            }
            CompareError::Align(e) => write!(f, "alignment failed: {e}"),
            CompareError::OutOfTolerance(m) => write!(f, "outside tolerance: {m}"),
        }
    }
}

impl std::error::Error for CompareError {}

/// Residual of an aligned, gain- and DC-normalized capture against the reference.
#[derive(Clone, Debug, Serialize)]
pub struct Comparison {
    /// Compared samples (the reference length).
    pub samples: usize,
    /// Loopback delay used, whole samples (the median window delay, rounded).
    pub delay_samples: usize,
    /// Fitted loop gain, dB, and its deviation from [`thresholds::LOOP_GAIN_DB`].
    pub loop_gain_db: f64,
    pub gain_deviation_db: f64,
    /// Fitted DC offset of the capture, LSB.
    pub dc_lsb: f64,
    pub reference_rms_lsb: f64,
    pub reference_peak_lsb: f64,
    pub residual_rms_lsb: f64,
    pub residual_peak_lsb: f64,
    /// Reference-relative residual, dB (negative: residual below the reference).
    pub residual_rms_db: f64,
    pub residual_peak_db: f64,
    /// Sample (reference index) of the residual peak.
    pub residual_peak_at: usize,
}

impl Comparison {
    #[cfg(test)]
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("Comparison serialises")
    }

    /// Ok when the residual and the fitted loop gain are within the documented tolerances.
    pub fn check(&self) -> Result<(), CompareError> {
        let mut bad = Vec::new();
        if self.residual_rms_db > thresholds::COMPARE_RESIDUAL_RMS_DB {
            bad.push(format!(
                "residual RMS {:.1} dB > {:.1} dB",
                self.residual_rms_db,
                thresholds::COMPARE_RESIDUAL_RMS_DB
            ));
        }
        if self.residual_peak_db > thresholds::COMPARE_RESIDUAL_PEAK_DB {
            bad.push(format!(
                "residual peak {:.1} dB > {:.1} dB",
                self.residual_peak_db,
                thresholds::COMPARE_RESIDUAL_PEAK_DB
            ));
        }
        if self.gain_deviation_db.abs() > thresholds::LEVEL_DEVIATION_TOL_DB {
            bad.push(format!(
                "loop gain {:.3} dB deviates {:.3} dB from baseline",
                self.loop_gain_db, self.gain_deviation_db
            ));
        }
        if bad.is_empty() {
            Ok(())
        } else {
            Err(CompareError::OutOfTolerance(bad.join("; ")))
        }
    }
}

/// The loop's AC coupling applied to `samples`, from a zero state.
fn loop_highpass(samples: &[f32]) -> Vec<f32> {
    let a =
        (-std::f64::consts::TAU * thresholds::LOOP_HIGHPASS_HZ / f64::from(SAMPLE_RATE_HZ)).exp();
    let (mut x1, mut y1) = (0.0, 0.0);
    samples
        .iter()
        .map(|&v| {
            let x = f64::from(v);
            y1 = a * (y1 + x - x1);
            x1 = x;
            y1 as f32
        })
        .collect()
}

/// Compare a replay capture (excerpt played once from the start of the capture, then silence)
/// with `reference`.
pub fn compare(capture: &Capture, reference: &Reference) -> Result<Comparison, CompareError> {
    let r = loop_highpass(&reference.samples);
    let w = thresholds::ALIGN_WINDOW_SAMPLES;
    let n_win = r.len() / w;
    if n_win == 0 {
        return Err(CompareError::ReferenceTooShort {
            have: r.len(),
            need: w,
        });
    }
    // Align on whole windows the excerpt fully covers; the silence after it has nothing to correlate.
    let head = &capture.samples[..(n_win * w).min(capture.samples.len())];
    let alignment = align(head, &r).map_err(CompareError::Align)?;
    assert_stable(&alignment).map_err(CompareError::Align)?;
    let delay = alignment.median().round().max(0.0) as usize;

    let need = delay + r.len();
    if capture.samples.len() < need {
        return Err(CompareError::CaptureTooShort {
            have: capture.samples.len(),
            need,
        });
    }
    let n = r.len() as f64;
    let m: Vec<f64> = r.iter().map(|&v| f64::from(v) * FULL_SCALE).collect();
    let x: Vec<f64> = capture.samples[delay..need]
        .iter()
        .map(|&s| f64::from(s))
        .collect();

    // Least squares x ~= g*m + dc.
    let (mean_x, mean_m) = (x.iter().sum::<f64>() / n, m.iter().sum::<f64>() / n);
    let (mut sxm, mut smm) = (0.0, 0.0);
    for (xv, mv) in x.iter().zip(&m) {
        sxm += (xv - mean_x) * (mv - mean_m);
        smm += (mv - mean_m) * (mv - mean_m);
    }
    let g = sxm / smm.max(1e-12);
    let dc = mean_x - g * mean_m;

    let (mut sum_sq, mut peak, mut peak_at) = (0.0, 0.0f64, 0usize);
    for (i, (xv, mv)) in x.iter().zip(&m).enumerate() {
        let res = xv - g * mv - dc;
        sum_sq += res * res;
        if res.abs() > peak {
            peak = res.abs();
            peak_at = i;
        }
    }
    let residual_rms = (sum_sq / n).sqrt();
    // Reference level as it appears at the capture: scaled by the fitted loop gain.
    let ref_rms = g.abs() * (m.iter().map(|v| v * v).sum::<f64>() / n).sqrt();
    let ref_peak = g.abs() * m.iter().fold(0.0f64, |a, v| a.max(v.abs()));
    let db = |num: f64, den: f64| 20.0 * (num.max(1e-12) / den.max(1e-12)).log10();
    let loop_gain_db = 20.0 * g.abs().max(1e-12).log10();
    Ok(Comparison {
        samples: r.len(),
        delay_samples: delay,
        loop_gain_db,
        gain_deviation_db: loop_gain_db - thresholds::LOOP_GAIN_DB,
        dc_lsb: dc,
        reference_rms_lsb: ref_rms,
        reference_peak_lsb: ref_peak,
        residual_rms_lsb: residual_rms,
        residual_peak_lsb: peak,
        residual_rms_db: db(residual_rms, ref_rms),
        residual_peak_db: db(peak, ref_peak),
        residual_peak_at: peak_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use asperitas_dsp::{Controls, KNOB_COUNT};

    fn root(p: &str) -> String {
        format!("{}/../../{p}", env!("CARGO_MANIFEST_DIR"))
    }

    fn replay() -> Capture {
        Capture::from_console_zst(root(
            "captures/ASP-38.9/2026-10-15-rig-excerpt-replay-mand-soft.console.zst",
        ))
        .unwrap()
    }

    fn clip(name: &str) -> Reference {
        Reference::from_excerpt_wav(
            &std::fs::read(root(&format!("audio/instruments/{name}.wav"))).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn reference_matches_the_installed_excerpt_and_the_cli_golden() {
        let r = clip("mandolin_single_note_soft");
        // EXCOK/EXCPLAY in the committed install/replay captures: crc16=15fd bytes=288000.
        assert_eq!(r.pcm_crc16, 0x15fd);
        assert_eq!(r.samples.len(), 144_000);
        // The committed `asperitas-cli process gain` golden (stereo float32) is the CLI's own
        // output for this clip at default (0 dB) parameters.
        let golden = std::fs::read(root(
            "audio/goldens/gain_default_mandolin_single_note_soft.wav",
        ))
        .unwrap();
        let data = golden
            .windows(4)
            .position(|w| w == b"data")
            .expect("data chunk")
            + 8;
        let pcm = &golden[data..];
        assert_eq!(pcm.len(), r.samples.len() * 8);
        for (i, (&v, frame)) in r.samples.iter().zip(pcm.chunks_exact(8)).enumerate() {
            let left = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
            assert!((v - left).abs() < 1e-6, "sample {i}: {v} vs {left}");
        }
    }

    #[test]
    fn replay_capture_is_within_tolerance() {
        let c = compare(&replay(), &clip("mandolin_single_note_soft")).unwrap();
        eprintln!("{}", c.to_json());
        c.check().unwrap();
    }

    #[test]
    fn wrong_excerpt_fails() {
        let wrong = clip("mandolin_single_note_hard");
        let verdict = compare(&replay(), &wrong).and_then(|c| c.check());
        eprintln!("{verdict:?}");
        assert!(verdict.is_err());
    }

    #[test]
    fn time_shifted_reference_fails() {
        // Splice: the second half of the reference arrives one sample late. A uniform shift is
        // absorbed by alignment (it is just a different latency); a mid-excerpt shift is a slip.
        let mut r = clip("mandolin_single_note_soft");
        let half = r.samples.len() / 2;
        r.samples.insert(half, 0.0);
        r.samples.pop();
        let verdict = compare(&replay(), &r).and_then(|c| c.check());
        eprintln!("{verdict:?}");
        assert!(verdict.is_err());
    }

    #[test]
    fn dropout_in_capture_fails() {
        let mut c = replay();
        for s in &mut c.samples[20_000..22_000] {
            *s = 0;
        }
        let verdict = compare(&c, &clip("mandolin_single_note_soft")).and_then(|c| c.check());
        eprintln!("{verdict:?}");
        assert!(verdict.is_err());
    }

    const MAND_SOFT: &str = "mandolin_single_note_soft";

    fn clip_fx(fx: FxSetting) -> Reference {
        Reference::from_excerpt_wav_fx(
            &std::fs::read(root(&format!("audio/instruments/{MAND_SOFT}.wav"))).unwrap(),
            fx,
        )
        .unwrap()
    }

    /// The replay capture as a device running `fx` would have returned it, synthesized host-side:
    /// the real loopback capture (converters, noise, loop gain) with the processor applied to it.
    /// The converters are close to linear, so processing before or after them agrees to well
    /// within the residual budget.
    fn synth(fx: FxSetting) -> Capture {
        let mut c = replay();
        let mut replay_fx = ReplayFx::new();
        replay_fx.select(fx.kind().unwrap(), fx.knob_positions());
        let mut frames: Vec<[f32; 2]> = c
            .samples
            .iter()
            .map(|&s| {
                let v = asperitas_dsp::pcm::i16_to_f32(s);
                [v, v]
            })
            .collect();
        replay_fx.process(&mut frames);
        for (s, f) in c.samples.iter_mut().zip(&frames) {
            *s = (f64::from(f[0]) * FULL_SCALE)
                .round()
                .clamp(-FULL_SCALE, FULL_SCALE - 1.0) as i16;
        }
        c
    }

    /// The patch with cutoff and gain overridden; `None` leaves the knob at its default.
    fn patch(cutoff: Option<u16>, gain: Option<u16>) -> FxSetting {
        let mut s = FxSetting::from_code(1);
        (s.knobs[0], s.knobs[1]) = (cutoff, gain);
        s
    }

    // Gain knob v/65535: 0.6667 = -12 dB, 0.8333 = 0 dB, 0.9167 = +6 dB. Cutoff knob: log taper.
    fn settings() -> [FxSetting; 5] {
        [
            patch(None, Some(43_690)),
            patch(None, Some(58_982)),
            patch(None, Some(20_000)),
            patch(Some(52_000), None),
            patch(Some(40_000), Some(43_690)),
        ]
    }

    #[test]
    fn processed_captures_match_their_own_settings() {
        for s in settings() {
            let c = compare(&synth(s), &clip_fx(s)).unwrap();
            eprintln!("{s:?}: {}", c.to_json());
            c.check().unwrap_or_else(|e| panic!("{s:?}: {e}"));
        }
    }

    const SCRIPT: &str = "0 gain_db=-24 cutoff_hz=8000\n2.5 ramp gain_db=0 cutoff_hz=1000\n";

    /// The replay capture as the board would return it playing `SCRIPT`: the device schedule,
    /// each level through the wire (`level_to_wire` then `wire_to_level`) and latched at its block.
    fn synth_automated(a: &Automation) -> Capture {
        use asperitas_wire::control::{level_to_wire, wire_to_level};
        let wire = |p: f32| wire_to_level(level_to_wire(f64::from(p)).unwrap());
        let mut c = replay();
        let mut frames: Vec<[f32; 2]> = c
            .samples
            .iter()
            .map(|&s| {
                let v = asperitas_dsp::pcm::i16_to_f32(s);
                [v, v]
            })
            .collect();
        let mut knobs = a.controls_at(0).knobs.map(wire);
        let mut replay_fx = ReplayFx::new();
        replay_fx.select(FxKind::Patch, knobs);
        let schedule = a.device_schedule();
        let mut next = 0;
        for (block, chunk) in frames
            .chunks_mut(asperitas_dsp::asperitas::BLOCK_FRAMES)
            .enumerate()
        {
            let frame = (block * asperitas_dsp::asperitas::BLOCK_FRAMES) as u64;
            while next < schedule.len() && schedule[next].0 <= frame {
                knobs[schedule[next].1] = wire(schedule[next].2);
                next += 1;
            }
            replay_fx.set_knobs(knobs);
            replay_fx.process(chunk);
        }
        for (s, f) in c.samples.iter_mut().zip(&frames) {
            *s = (f64::from(f[0]) * FULL_SCALE)
                .round()
                .clamp(-FULL_SCALE, FULL_SCALE - 1.0) as i16;
        }
        c
    }

    #[test]
    fn automated_reference_matches_what_the_board_plays_and_rejects_other_schedules() {
        let raw = std::fs::read(root(&format!("audio/instruments/{MAND_SOFT}.wav"))).unwrap();
        let a = Automation::parse(SCRIPT, 48_000).unwrap();
        let taken = synth_automated(&a);
        let fx = FxSetting::from_code(1);
        let reference =
            Reference::from_excerpt_wav_automated(&raw, fx, &Script::Patch(a.clone())).unwrap();
        let c = compare(&taken, &reference).unwrap();
        eprintln!("{}", c.to_json());
        c.check().unwrap();
        // The same clip at the script's starting values, or with the script shifted by a second,
        // is a different sound.
        let still = Automation::parse("0 gain_db=-24 cutoff_hz=8000\n", 48_000).unwrap();
        let shifted = Automation::parse(
            "1 gain_db=-24 cutoff_hz=8000\n3.5 ramp gain_db=0 cutoff_hz=1000\n",
            48_000,
        )
        .unwrap();
        for other in [still, shifted] {
            let r = Reference::from_excerpt_wav_automated(&raw, fx, &Script::Patch(other)).unwrap();
            assert!(compare(&taken, &r).and_then(|c| c.check()).is_err());
        }
    }

    #[test]
    fn bypass_setting_is_the_identity_reference() {
        assert_eq!(clip_fx(FxSetting::BYPASS).samples, clip(MAND_SOFT).samples);
    }

    #[test]
    fn capture_processed_with_a_different_setting_fails() {
        let s = settings();
        for (taken, reference) in [
            (s[0], s[1]),
            (s[0], patch(None, Some(40_000))),
            (s[3], patch(Some(40_000), None)),
            (s[3], FxSetting::BYPASS),
            (s[0], FxSetting::BYPASS),
        ] {
            let verdict = compare(&synth(taken), &clip_fx(reference)).and_then(|c| c.check());
            eprintln!("{taken:?} vs {reference:?}: {verdict:?}");
            assert!(verdict.is_err(), "{taken:?} vs {reference:?} passed");
        }
    }

    #[test]
    fn knob_overrides_land_on_the_right_knob() {
        let s = FxSetting::from_code(1);
        assert_eq!(s.knob_positions()[..KNOB_COUNT], Controls::default().knobs);
        let k = s.with_knob(1, u16::MAX).unwrap().knob_positions();
        assert_eq!(k[0], Controls::default().knobs[0]);
        assert_eq!(k[1], 1.0);
        assert!(s.with_knob(KNOB_COUNT, 0).is_none());
    }

    /// What the board returns for a resonator session: the replay capture's loop gain applied to
    /// the stage as the rig callback drives it, scripted knobs arriving on the device schedule.
    fn synth_resonator(text: &str) -> Capture {
        synth_resonator_late(text, 0)
    }

    /// As [`synth_resonator`], with every scheduled `SET` landing `late_ms` after its time.
    fn synth_resonator_late(text: &str, late_ms: u64) -> Capture {
        let a = Automation::<ResonatorControls>::parse_for(text, 48_000).unwrap();
        let raw = std::fs::read(root(&format!("audio/instruments/{MAND_SOFT}.wav"))).unwrap();
        let mut frames: Vec<[f32; 2]> = parse_wav(&raw)
            .unwrap()
            .chunks_exact(2)
            .map(|b| {
                let v = asperitas_dsp::pcm::i16_to_f32(i16::from_le_bytes([b[0], b[1]]));
                [v, v]
            })
            .collect();
        let mut knobs = over_the_wire(a.controls_at(0).positions);
        let schedule = a.device_schedule();
        let mut next = 0;
        let mut stage = ReplayFx::new();
        stage.select(FxKind::Resonator, FxKind::Resonator.default_knobs());
        for (block, chunk) in frames.chunks_mut(BLOCK_FRAMES).enumerate() {
            let frame = (block * BLOCK_FRAMES) as u64;
            while next < schedule.len() && schedule[next].0 + late_ms * 48 <= frame {
                knobs[schedule[next].1] =
                    wire_to_level(level_to_wire(f64::from(schedule[next].2)).unwrap());
                next += 1;
            }
            stage.set_knobs(knobs);
            stage.process(chunk);
        }
        let gain = 10f64.powf(thresholds::LOOP_GAIN_DB / 20.0);
        let mut c = replay();
        let delay = 81;
        c.samples.fill(0);
        for (s, f) in c.samples[delay..].iter_mut().zip(&frames) {
            *s = (f64::from(f[0]) * gain * FULL_SCALE)
                .round()
                .clamp(-FULL_SCALE, FULL_SCALE - 1.0) as i16;
        }
        c
    }

    const FIXED: &str = "0 root_hz=440 damping=0.3 structure=0.2\n";
    const TRACKED: &str =
        "0 root_source=2 follower_depth=0.6 walk_depth=0.5 walk_rate_hz=2 root_hz=110\n";

    fn verdict(taken: &Capture, script: &str) -> Result<(), CompareError> {
        let raw = std::fs::read(root(&format!("audio/instruments/{MAND_SOFT}.wav"))).unwrap();
        let s = Script::parse(2, script, 48_000).unwrap();
        let r = Reference::from_excerpt_wav_automated(&raw, FxSetting::from_code(2), &s)?;
        compare(taken, &r).and_then(|c| c.check())
    }

    #[test]
    fn resonator_captures_match_their_own_script_and_no_other() {
        let sweep = "0 root_hz=440 damping=0 structure=0\n3 ramp damping=1\n";
        for script in [FIXED, TRACKED, sweep] {
            let taken = synth_resonator(script);
            verdict(&taken, script).unwrap_or_else(|e| panic!("{script:?}: {e}"));
            let other = "0 root_hz=330 damping=0.8\n";
            assert!(
                verdict(&taken, other).is_err(),
                "{script:?} passed as {other:?}"
            );
        }
    }

    #[test]
    fn resonator_hold_reference_takes_the_overridden_knob() {
        let wire = level_to_wire(0.8).unwrap();
        let held = FxSetting::from_code(2).with_knob(2, wire).unwrap();
        let taken = synth_resonator(&format!("0 damping={}\n", {
            let p = asperitas_dsp::resonator_controls::RESONATOR_CONTROL_PARAMS[2];
            p.from_normalised(wire_to_level(wire))
        }));
        compare(&taken, &clip_fx(held)).unwrap().check().unwrap();
        let plain = clip_fx(FxSetting::from_code(2));
        assert!(compare(&taken, &plain).and_then(|c| c.check()).is_err());
    }

    #[test]
    fn late_sets_are_judged_at_the_time_the_board_got_them() {
        let text = "0 root_hz=440 damping=0 structure=0\n3 ramp damping=1 structure=1\n";
        let taken = synth_resonator_late(text, 7);
        assert!(verdict(&taken, text).is_err());

        let side = Sidecar::parse(
            "asperitas-session v1\nfx_f=2\nfx_v=0\nmode=automation\nfrom=0\nto=0\nduration_s=3\n\
             start_after_arm_s=0\nsnaps=\nsnap_level=0\nautomation=0 root_hz=440\nautomation_crc32=03d657e9\narm_t_ms=1000\n",
        )
        .unwrap();
        let a = Automation::<ResonatorControls>::parse_for(text, 48_000).unwrap();
        let mut times = vec![900; FxKind::Resonator.knob_count()];
        times.extend(a.device_schedule().iter().map(|e| 1007 + (e.0 / 48) as u32));
        let script = Script::parse(2, text, 48_000).unwrap();
        assert!(script.clone().as_received(&side, &times[1..], &[]).is_err());
        let received = script.as_received(&side, &times, &[]).unwrap();
        let raw = std::fs::read(root(&format!("audio/instruments/{MAND_SOFT}.wav"))).unwrap();
        let r = Reference::from_excerpt_wav_automated(&raw, FxSetting::from_code(2), &received)
            .unwrap();
        compare(&taken, &r).unwrap().check().unwrap();
    }

    /// What the board returns for a pedal drone session, and the `DRONEPAD` records it sends: the
    /// stage as the rig drives it, with each root analysis answered `late` blocks after it was
    /// taken, and every scheduled `SET` landing `late_ms` after its time.
    fn synth_drone(clip: &[u8], text: &str, late: usize, late_ms: u64) -> (Capture, Vec<DronePad>) {
        use asperitas_dsp::{PedalDrone, RootAnswer, RootJob, RootSource};
        use asperitas_wire::console::PadRoot;

        let a = Automation::<PedalDroneControls>::parse_for(text, 48_000).unwrap();
        let mut frames: Vec<[f32; 2]> = parse_wav(clip)
            .unwrap()
            .chunks_exact(2)
            .map(|b| [asperitas_dsp::pcm::i16_to_f32(i16::from_le_bytes([b[0], b[1]])); 2])
            .collect();
        let mut knobs = over_the_wire(Script::PedalDrone(a.clone()).knobs_at(0));
        let schedule = a.device_schedule();
        let mut next = 0;
        let mut stage = ReplayFx::new();
        stage.select(FxKind::PedalDrone, FxKind::PedalDrone.default_knobs());
        let mut job = RootJob::empty();
        let mut in_flight: Option<(usize, RootAnswer)> = None;
        let mut pads = Vec::new();
        for (block, chunk) in frames.chunks_mut(BLOCK_FRAMES).enumerate() {
            let frame = (block * BLOCK_FRAMES) as u64;
            while next < schedule.len() && schedule[next].0 + late_ms * 48 <= frame {
                knobs[schedule[next].1] = schedule[next].2;
                next += 1;
            }
            stage.set_knobs(over_the_wire(knobs));
            let before = stage.pedal_drone().state();
            stage.process_with(chunk, |drone: &mut PedalDrone, frames| {
                if let Some((_, answer)) = in_flight.take_if(|(due, _)| *due <= block) {
                    drone.answer(&answer);
                }
                frames.iter_mut().for_each(|f| *f = drone.tick_deferred(*f));
                if in_flight.is_none() && drone.take_analysis(&mut job) {
                    in_flight = Some((block + 1 + late, job.run()));
                }
            });
            let pad = |did, event, hz: f32, from| DronePad {
                did,
                block: block as u32,
                event,
                root_mhz: (hz * 1000.0).round() as u32,
                from,
            };
            match (before, stage.pedal_drone().state()) {
                (PedalState::Sounding(_), PedalState::Sounding(_)) => {}
                (_, PedalState::Sounding(root)) => pads.push(pad(
                    PadChange::Sounding,
                    root.event,
                    root.hz,
                    match root.source {
                        RootSource::Note => PadRoot::Note,
                        RootSource::Chord => PadRoot::Chord,
                    },
                )),
                (PedalState::Up, PedalState::Waiting { event }) => {
                    pads.push(pad(PadChange::Waiting, event, 0.0, PadRoot::Nothing));
                }
                (PedalState::Up, PedalState::Up) => {}
                (_, PedalState::Up) => pads.push(pad(PadChange::Up, 0, 0.0, PadRoot::Nothing)),
                _ => {}
            }
        }
        let gain = 10f64.powf(thresholds::LOOP_GAIN_DB / 20.0);
        let mut c = replay();
        c.samples.fill(0);
        // The pad is low enough for the loop's AC coupling to shift it.
        let left: Vec<f32> = frames.iter().map(|f| f[0]).collect();
        for (s, v) in c.samples[81..].iter_mut().zip(loop_highpass(&left)) {
            *s = (f64::from(v) * gain * FULL_SCALE)
                .round()
                .clamp(-FULL_SCALE, FULL_SCALE - 1.0) as i16;
        }
        (c, pads)
    }

    /// `text` as [`synth_drone`] delivered it with SETs `late_ms` late.
    fn received_drone(text: &str, late_ms: u64, pads: &[DronePad]) -> Result<Script, String> {
        let side = Sidecar::parse(
            "asperitas-session v1\nfx_f=3\nfx_v=0\nmode=automation\nfrom=0\nto=0\nduration_s=3\n\
             start_after_arm_s=0\nsnaps=\nsnap_level=0\nautomation=0 root_hz=440\nautomation_crc32=03d657e9\narm_t_ms=1000\n",
        )
        .unwrap();
        let a = Automation::<PedalDroneControls>::parse_for(text, 48_000).unwrap();
        let mut times = vec![900; FxKind::PedalDrone.knob_count()];
        times.extend(
            a.device_schedule()
                .iter()
                .map(|e| 1000 + late_ms as u32 + (e.0 / 48) as u32),
        );
        Script::parse(3, text, 48_000)
            .unwrap()
            .as_received(&side, &times, pads)
    }

    #[test]
    fn a_drone_capture_is_judged_at_the_blocks_the_device_reported() {
        let raw = std::fs::read(root(&format!("audio/instruments/{MAND_SOFT}.wav"))).unwrap();
        let judge = |taken: &Capture, script: &Script| {
            let fx = FxSetting::from_code(3);
            let r = Reference::from_excerpt_wav_automated(&raw, fx, script)?;
            compare(taken, &r).and_then(|c| c.check())
        };
        for (text, waits) in [
            // Long after the onset, and released.
            (
                "0 attack_ms=300 release_ms=300\n1.5 gate=1\n2.6 gate=0\n",
                false,
            ),
            // Right after it, so the press waits for the root, with the filter moving.
            ("0 attack_ms=300\n0.05 gate=1\n1 cutoff_hz=600\n", true),
        ] {
            let (taken, pads) = synth_drone(&raw, text, 20, 6);
            assert_eq!(pads[0].did == PadChange::Waiting, waits, "{pads:?}");
            assert!(pads.iter().any(|p| p.did == PadChange::Sounding));
            let script = received_drone(text, 6, &pads).unwrap();
            judge(&taken, &script).unwrap_or_else(|e| panic!("{text:?}: {e}"));

            // A pad that starts two blocks from where it did is another signal.
            let mut moved = pads.clone();
            for pad in moved.iter_mut().filter(|p| p.did == PadChange::Sounding) {
                pad.block += 2;
            }
            let script = received_drone(text, 6, &moved).unwrap();
            assert!(judge(&taken, &script).is_err(), "{text:?} two blocks late");

            // And so is no pad, or the script on its own clock.
            let dry = Script::parse(3, "0 gate=0\n", 48_000).unwrap();
            assert!(judge(&taken, &dry).is_err());

            // Another root is named.
            let mut other = pads.clone();
            for pad in &mut other {
                pad.root_mhz = pad.root_mhz * 9 / 8;
            }
            let script = received_drone(text, 6, &other).unwrap();
            let e = judge(&taken, &script).unwrap_err();
            assert!(matches!(e, CompareError::RootMismatch { .. }), "{e}");

            assert!(received_drone(text, 6, &[]).is_err(), "lost records");
        }
    }

    /// Low-pitched material: the loop's AC coupling is most of what a capture of it differs by.
    #[test]
    fn low_pitched_resonator_capture_is_within_tolerance() {
        let taken = Capture::from_console_zst(root(
            "captures/ASP-163.2/2026-12-24-rig-octave_mandolin_fast_run.console.zst",
        ))
        .unwrap();
        let raw = std::fs::read(root("audio/instruments/octave_mandolin_fast_run.wav")).unwrap();
        let script = Script::parse(
            2,
            "0 root_source=2 root_hz=110 follower_depth=0.6 walk_depth=0.5 walk_rate_hz=2\n",
            48_000,
        )
        .unwrap();
        let r =
            Reference::from_excerpt_wav_automated(&raw, FxSetting::from_code(2), &script).unwrap();
        let c = compare(&taken, &r).unwrap();
        eprintln!("{}", c.to_json());
        c.check().unwrap();
    }

    #[test]
    fn unknown_fx_code_is_a_typed_error() {
        let raw = std::fs::read(root(&format!("audio/instruments/{MAND_SOFT}.wav"))).unwrap();
        let bad = FxSetting {
            code: 9,
            knobs: [None; MAX_KNOBS],
        };
        assert!(matches!(
            Reference::from_excerpt_wav_fx(&raw, bad),
            Err(CompareError::UnknownFx(9))
        ));
    }

    #[test]
    fn short_inputs_are_typed_errors() {
        let c = replay();
        let tiny = Reference {
            samples: vec![0.0; 100],
            pcm_crc16: 0,
        };
        assert!(matches!(
            compare(&c, &tiny),
            Err(CompareError::ReferenceTooShort { .. })
        ));
        let short = Capture {
            samples: c.samples[..144_000].to_vec(),
            ..c
        };
        assert!(matches!(
            compare(&short, &clip("mandolin_single_note_soft")),
            Err(CompareError::CaptureTooShort { .. })
        ));
    }
}
