//! The processing core: a source, the effect, and the block-grid control latch.

use std::sync::Arc;

use asperitas_cli::wav_io::read_wav;
use asperitas_dsp::asperitas::{Asperitas, Controls};
use asperitas_dsp::drone_echo::{DroneEcho, DroneEchoControls};
use asperitas_dsp::echo::ECHO_BUFFER_SAMPLES;
use asperitas_dsp::pedal_drone::{PedalDrone, PedalDroneControls};
use asperitas_dsp::processor::{Frame, Processor};
use asperitas_dsp::resonator_controls::ResonatorControls;
use asperitas_dsp::reverb::REVERB_BUFFER_SAMPLES;
use asperitas_dsp::tracked_resonator::TrackedResonator;

use crate::controls::ControlSlot;

/// The effect's sample rate. The device runs the effect at this rate and nothing resamples.
pub const SAMPLE_RATE: u32 = 48_000;

pub use asperitas_dsp::asperitas::BLOCK_FRAMES;

/// Read a WAV clip for looping. Refuses a clip that is not at [`SAMPLE_RATE`] or has no frames.
pub fn load_clip(path: &str) -> Result<Vec<Frame>, String> {
    let (spec, frames) = read_wav(path)?;
    if spec.sample_rate != SAMPLE_RATE {
        return Err(format!(
            "'{path}' is {} Hz; asperitas-live runs at {SAMPLE_RATE} Hz and does not resample",
            spec.sample_rate
        ));
    }
    if frames.is_empty() {
        return Err(format!("'{path}' contains no audio frames"));
    }
    Ok(frames)
}

/// A clip played in a loop. Wrapping is sample-exact: the frame after the last is the first.
pub struct LoopSource {
    frames: Vec<Frame>,
    pos: usize,
}

impl LoopSource {
    /// Loop over `frames`. Panics on an empty clip, which has nothing to play.
    pub fn new(frames: Vec<Frame>) -> Self {
        assert!(!frames.is_empty(), "a loop needs at least one frame");
        Self { frames, pos: 0 }
    }

    /// Fill `out` with the next frames of the loop, wrapping as often as needed.
    pub fn fill(&mut self, out: &mut [Frame]) {
        let mut done = 0;
        while done < out.len() {
            let n = (self.frames.len() - self.pos).min(out.len() - done);
            out[done..done + n].copy_from_slice(&self.frames[self.pos..self.pos + n]);
            self.pos = (self.pos + n) % self.frames.len();
            done += n;
        }
    }
}

/// Where the engine's input frames come from.
pub enum Source {
    /// A looping clip.
    Loop(LoopSource),
    /// Frames supplied by the caller on each [`Engine::render`] call (live line-in).
    External,
}

/// Which effect the engine runs. The slot it reads holds that effect's control surface:
/// [`Controls`] for `Asperitas`, [`ResonatorControls`] for `Resonator`, [`PedalDroneControls`] for
/// `PedalDrone`, [`DroneEchoControls`] for `DroneEcho`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EffectKind {
    /// The low-pass and gain patch.
    #[default]
    Asperitas,
    /// The resonator bank with modulation and the tracked root (the CLI's `TrackedResonator`).
    Resonator,
    /// The dry signal and a synth drone on the root of what was just played, held by a pedal.
    PedalDrone,
    /// The pedal drone and the reverse echo side by side.
    DroneEcho,
}

enum Effect {
    Asperitas(Asperitas),
    Resonator(Box<ResonatorStage>),
    PedalDrone(Box<PedalDrone>),
    DroneEcho(Box<DroneEcho<Vec<f32>>>),
}

/// The tracked resonator and the staging that lets it run on whole blocks whatever the host
/// buffer length. The stage's pitch tracking and root follow run once per block on the whole
/// block's input, so a block is never split: the block is processed in one call and its output is
/// handed out frame by frame.
struct ResonatorStage {
    fx: TrackedResonator,
    /// The latest processed block; `done` frames of it have been handed out.
    block: [Frame; BLOCK_FRAMES],
    done: usize,
    /// Input of the block being gathered (external source only) and how much of it has arrived.
    gathered: [Frame; BLOCK_FRAMES],
    filled: usize,
    /// Frames of silence handed out so far to cover a host length that does not divide the block.
    padded: usize,
}

impl ResonatorStage {
    fn new(sample_rate: f32, controls: &ResonatorControls) -> Self {
        Self {
            fx: TrackedResonator::new(sample_rate, controls),
            block: [[0.0; 2]; BLOCK_FRAMES],
            done: BLOCK_FRAMES,
            gathered: [[0.0; 2]; BLOCK_FRAMES],
            filled: 0,
            padded: 0,
        }
    }

    /// Hand out up to `out.len()` frames of the processed block, returning how many.
    fn drain(&mut self, out: &mut [Frame]) -> usize {
        let n = (BLOCK_FRAMES - self.done).min(out.len());
        out[..n].copy_from_slice(&self.block[self.done..self.done + n]);
        self.done += n;
        n
    }

    /// Looping source: pull a block when one is needed, so the output is the whole-clip render at
    /// any host length with no latency.
    fn render_loop(&mut self, slot: &ControlSlot, clip: &mut LoopSource, out: &mut [Frame]) {
        let mut written = 0;
        while written < out.len() {
            if self.done == BLOCK_FRAMES {
                self.fx.set_controls(&slot.read::<ResonatorControls>());
                clip.fill(&mut self.block);
                self.fx.process_block(&mut self.block);
                self.done = 0;
            }
            written += self.drain(&mut out[written..]);
        }
    }

    /// External source: a block can only be processed once all its input has arrived, so a host
    /// length that is not a multiple of the block cannot be answered from the frames at hand. The
    /// first such call hands out silence up to a delay of `BLOCK_FRAMES - 1` frames, which covers
    /// every later call of that length; a host length that is a multiple adds no delay.
    fn render_external(&mut self, slot: &ControlSlot, input: &[Frame], out: &mut [Frame]) {
        let len = out.len();
        let blocks = (self.filled + len) / BLOCK_FRAMES;
        let available = (BLOCK_FRAMES - self.done) + BLOCK_FRAMES * blocks;
        let short = len.saturating_sub(available);
        let pad = if short > 0 {
            short
                .max((BLOCK_FRAMES - 1).saturating_sub(self.padded))
                .min(len)
        } else {
            0
        };
        self.padded += pad;
        out[..pad].fill([0.0; 2]);
        let mut written = pad + self.drain(&mut out[pad..]);
        let mut read = 0;
        while read < len {
            if self.filled == 0 {
                self.fx.set_controls(&slot.read::<ResonatorControls>());
            }
            let n = (BLOCK_FRAMES - self.filled).min(len - read);
            self.gathered[self.filled..self.filled + n].copy_from_slice(&input[read..read + n]);
            self.filled += n;
            read += n;
            if self.filled == BLOCK_FRAMES {
                debug_assert_eq!(
                    self.done, BLOCK_FRAMES,
                    "a processed block is still waiting"
                );
                self.block = self.gathered;
                self.fx.process_block(&mut self.block);
                self.done = 0;
                self.filled = 0;
                written += self.drain(&mut out[written..]);
            }
        }
    }
}

/// Source, effect and control latch. Output is pre-clamp: the clamp to [-1, 1] belongs to the
/// device boundary, not to the processing.
pub struct Engine {
    effect: Effect,
    source: Source,
    slot: Arc<ControlSlot>,
    /// Frames rendered since stream start.
    frame: u64,
}

impl Engine {
    /// An engine running [`EffectKind::Asperitas`], with the slot's current controls already in
    /// force.
    pub fn new(source: Source, slot: Arc<ControlSlot>) -> Self {
        Self::with_effect(EffectKind::Asperitas, source, slot)
    }

    /// An engine running `kind`, whose effect starts with the slot's current controls already in
    /// force. The slot must have been created from that effect's control surface.
    pub fn with_effect(kind: EffectKind, source: Source, slot: Arc<ControlSlot>) -> Self {
        let sample_rate = SAMPLE_RATE as f32;
        let effect = match kind {
            EffectKind::Asperitas => {
                Effect::Asperitas(Asperitas::new(sample_rate, &slot.read::<Controls>()))
            }
            EffectKind::Resonator => Effect::Resonator(Box::new(ResonatorStage::new(
                sample_rate,
                &slot.read::<ResonatorControls>(),
            ))),
            EffectKind::PedalDrone => Effect::PedalDrone(Box::new(PedalDrone::new(
                sample_rate,
                &slot.read::<PedalDroneControls>(),
            ))),
            EffectKind::DroneEcho => Effect::DroneEcho(Box::new(DroneEcho::new(
                sample_rate,
                vec![0.0; ECHO_BUFFER_SAMPLES],
                vec![0.0; REVERB_BUFFER_SAMPLES],
                &slot.read::<DroneEchoControls>(),
            ))),
        };
        Self {
            effect,
            source,
            slot,
            frame: 0,
        }
    }

    /// Frames rendered since stream start.
    pub fn frames_rendered(&self) -> u64 {
        self.frame
    }

    /// Render `out.len()` frames. `external` supplies the input for [`Source::External`] and must
    /// be as long as `out`; a looping source ignores it. Whatever the call length, controls are
    /// read from the slot only when the stream position is divisible by [`BLOCK_FRAMES`], so a
    /// change published at any moment lands at the next such position. The resonator runs on whole
    /// blocks (whole 32-frame blocks): from a looping source its output is the same at every call
    /// length; from an external source a call length that is not a multiple of [`BLOCK_FRAMES`]
    /// delays the output by `BLOCK_FRAMES - 1` frames. Never allocates.
    pub fn render(&mut self, external: &[Frame], out: &mut [Frame]) {
        if let Effect::Resonator(stage) = &mut self.effect {
            match &mut self.source {
                Source::Loop(clip) => stage.render_loop(&self.slot, clip, out),
                Source::External => stage.render_external(&self.slot, external, out),
            }
            self.frame += out.len() as u64;
            return;
        }
        let mut done = 0;
        while done < out.len() {
            let into_block = (self.frame % BLOCK_FRAMES as u64) as usize;
            if into_block == 0 {
                match &mut self.effect {
                    Effect::Asperitas(fx) => fx.set_controls(&self.slot.read::<Controls>()),
                    Effect::PedalDrone(fx) => fx.set_params(&self.slot.read()),
                    Effect::DroneEcho(fx) => fx.set_params(&self.slot.read()),
                    Effect::Resonator(_) => unreachable!("rendered above"),
                }
            }
            let n = (BLOCK_FRAMES - into_block).min(out.len() - done);
            let segment = &mut out[done..done + n];
            match &mut self.source {
                Source::Loop(clip) => clip.fill(segment),
                Source::External => segment.copy_from_slice(&external[done..done + n]),
            }
            match &mut self.effect {
                Effect::Asperitas(fx) => fx.process_block(segment),
                Effect::PedalDrone(fx) => fx.process_block(segment),
                Effect::DroneEcho(fx) => fx.process_block(segment),
                Effect::Resonator(_) => unreachable!("rendered above"),
            }
            self.frame += n as u64;
            done += n;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(n: usize) -> Vec<Frame> {
        (0..n)
            .map(|i| [i as f32 / n as f32, -(i as f32) / n as f32])
            .collect()
    }

    #[test]
    fn loop_wraps_sample_exactly_at_any_chunking() {
        let clip = ramp(100);
        for chunk in [1usize, 7, 31, 32, 33, 99, 100, 101, 480, 512] {
            let mut src = LoopSource::new(clip.clone());
            let mut got = Vec::new();
            let mut buf = vec![[0.0; 2]; chunk];
            while got.len() < 1000 {
                src.fill(&mut buf);
                got.extend_from_slice(&buf);
            }
            for (i, f) in got.iter().enumerate() {
                assert_eq!(*f, clip[i % 100], "chunk {chunk}, frame {i}");
            }
        }
    }

    /// The device: 32-frame blocks, controls read before each block.
    fn device_reference(
        clip: &[Frame],
        frames: usize,
        change_at: usize,
        to: &Controls,
    ) -> Vec<Frame> {
        let mut fx = Asperitas::new(SAMPLE_RATE as f32, &Controls::default());
        let mut src = LoopSource::new(clip.to_vec());
        let mut out = Vec::new();
        for start in (0..frames).step_by(BLOCK_FRAMES) {
            let c = if start >= change_at {
                to.clone()
            } else {
                Controls::default()
            };
            fx.set_controls(&c);
            let mut block = vec![[0.0; 2]; BLOCK_FRAMES.min(frames - start)];
            src.fill(&mut block);
            fx.process_block(&mut block);
            out.extend(block);
        }
        out
    }

    #[test]
    fn control_change_lands_on_next_block_boundary_for_any_buffer_length() {
        let clip = ramp(300);
        let to = Controls { knobs: [0.2, 0.9] };
        let total = 2048;
        for host in [1usize, 31, 32, 33, 480, 512] {
            // Publish the change after the first host buffer past frame 100.
            let slot = Arc::new(ControlSlot::new(&Controls::default()));
            let mut engine = Engine::new(Source::Loop(LoopSource::new(clip.clone())), slot.clone());
            let mut got: Vec<Frame> = Vec::new();
            let mut change_at = None;
            while got.len() < total {
                if change_at.is_none() && got.len() >= 100 {
                    slot.write(&to);
                    change_at = Some(got.len().div_ceil(BLOCK_FRAMES) * BLOCK_FRAMES);
                }
                let n = host.min(total - got.len());
                let mut buf = vec![[0.0; 2]; n];
                engine.render(&[], &mut buf);
                got.extend(buf);
            }
            let want = device_reference(&clip, total, change_at.unwrap(), &to);
            assert_eq!(got, want, "host buffer {host}");
        }
    }

    #[test]
    fn external_source_passes_input_through_the_effect() {
        let slot = Arc::new(ControlSlot::new(&Controls::default()));
        let mut engine = Engine::new(Source::External, slot);
        let input = ramp(64);
        let mut out = vec![[0.0; 2]; 64];
        engine.render(&input, &mut out);
        let mut fx = Asperitas::new(SAMPLE_RATE as f32, &Controls::default());
        let mut want = input.clone();
        fx.set_controls(&Controls::default());
        fx.process_block(&mut want[..32]);
        fx.set_controls(&Controls::default());
        fx.process_block(&mut want[32..]);
        assert_eq!(out, want);
    }

    #[test]
    fn load_clip_refuses_other_rates_naming_the_rate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.wav");
        let path = path.to_str().unwrap();
        asperitas_cli::wav_io::write_wav(path, 44_100, &ramp(10)).unwrap();
        let err = load_clip(path).unwrap_err();
        assert!(err.contains("44100 Hz"), "{err}");
        assert!(err.contains("48000"), "{err}");
    }

    #[test]
    fn load_clip_accepts_48k() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.wav");
        let path = path.to_str().unwrap();
        asperitas_cli::wav_io::write_wav(path, 48_000, &ramp(10)).unwrap();
        assert_eq!(load_clip(path).unwrap().len(), 10);
    }
}
