//! The `cpal` shell around the engine: device and stream setup, the line-in ring, counters.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use asperitas_dsp::processor::Frame;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BufferSize, Device, Stream, StreamConfig, SupportedBufferSize, SupportedStreamConfig,
    SupportedStreamConfigRange,
};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapRb};

use crate::recorder::{RecordTap, Recorder};
use asperitas_live::errors::{Direction, StreamErrors};
use asperitas_live::ring::{RingAction, RingSync};
use asperitas_live::{ControlSlot, EffectKind, Engine, LoopSource, Source, SAMPLE_RATE};

/// Largest slice rendered at once; a longer host buffer is rendered in several slices so the
/// callback never allocates.
const MAX_SLICE: usize = 8192;

/// Smallest ring that rides out callback jitter, in frames.
const MIN_RING_FRAMES: usize = 4096;

/// Ring floor when the host buffer size is the device default and so unknown until a callback
/// runs; macOS default buffers can reach a few thousand frames.
const DEFAULT_BUFFER_RING_FRAMES: usize = 16384;

/// Shown on the knob view's status line and again on exit.
const LIMIT_MESSAGE: &str = "recording stopped: WAV size limit reached";

#[derive(Default)]
struct Counters {
    /// Output callbacks that found the ring short.
    underruns: AtomicU64,
    /// Input callbacks that found the ring full and dropped samples.
    overruns: AtomicU64,
    /// Output callbacks that dropped queued frames to bring latency back down.
    trims: AtomicU64,
}

/// Pick a 48 kHz f32 configuration, preferring the device default's channel count.
fn pick_config(
    direction: &str,
    default: Result<SupportedStreamConfig, cpal::Error>,
    ranges: Vec<SupportedStreamConfigRange>,
) -> Result<SupportedStreamConfig, String> {
    let default = default.map_err(|e| format!("{direction} device has no default config: {e}"))?;
    if default.sample_rate() == SAMPLE_RATE && default.sample_format() == cpal::SampleFormat::F32 {
        return Ok(default);
    }
    ranges
        .into_iter()
        .filter(|r| r.sample_format() == cpal::SampleFormat::F32)
        .find_map(|r| r.try_with_sample_rate(SAMPLE_RATE))
        .ok_or_else(|| {
            format!(
                "{direction} device cannot run at {SAMPLE_RATE} Hz f32 (its default is {} Hz {:?}); \
                 asperitas-live does not resample",
                default.sample_rate(),
                default.sample_format()
            )
        })
}

fn stream_config(chosen: &SupportedStreamConfig, buffer: u32) -> StreamConfig {
    let mut config: StreamConfig = chosen.config();
    if buffer > 0 {
        config.buffer_size = match chosen.buffer_size() {
            SupportedBufferSize::Range { min, max } => BufferSize::Fixed(buffer.clamp(*min, *max)),
            SupportedBufferSize::Unknown => BufferSize::Fixed(buffer),
        };
    }
    config
}

/// Ring size in frames: 8 host buffers of the larger stream, floored at `MIN_RING_FRAMES`. A
/// default-sized stream counts as `DEFAULT_BUFFER_RING_FRAMES`, since its buffer is unknown until
/// a callback runs.
fn ring_capacity(input: BufferSize, output: BufferSize) -> usize {
    let frames = |b: BufferSize| match b {
        BufferSize::Fixed(n) => 8 * n as usize,
        BufferSize::Default => DEFAULT_BUFFER_RING_FRAMES,
    };
    frames(input).max(frames(output)).max(MIN_RING_FRAMES)
}

fn error_callback(errors: &Arc<StreamErrors>, direction: Direction) -> impl FnMut(cpal::Error) {
    let errors = errors.clone();
    // No printing here: the terminal may be in raw mode, where a stray line corrupts the knob
    // view. The view shows a fatal error and `run` prints it once the terminal is restored.
    move |e| errors.record(direction, e.kind())
}

/// Write `frames` into interleaved `data` with `channels` channels, clamped to [-1, 1] as the
/// codec boundary does. Channels 0 and 1 carry left and right; a mono device gets their mean and
/// channels beyond the second stay silent.
fn write_interleaved(frames: &[Frame], data: &mut [f32], channels: usize) {
    for (frame, out) in frames.iter().zip(data.chunks_exact_mut(channels)) {
        let [l, r] = frame.map(|s| s.clamp(-1.0, 1.0));
        out.fill(0.0);
        if channels == 1 {
            out[0] = 0.5 * (l + r);
        } else {
            out[0] = l;
            out[1] = r;
        }
    }
}

/// The line-in output callback, free of any device so it can be driven directly.
struct LineIn {
    consumer: HeapCons<f32>,
    sync: RingSync,
    capacity: usize,
    engine: Engine,
    tap: Option<RecordTap>,
    channels: usize,
    counters: Arc<Counters>,
    errors: Arc<StreamErrors>,
    reported_size: bool,
    mono: Vec<f32>,
    scratch_in: Vec<Frame>,
    scratch_out: Vec<Frame>,
}

impl LineIn {
    fn new(
        consumer: HeapCons<f32>,
        engine: Engine,
        tap: Option<RecordTap>,
        channels: usize,
        counters: Arc<Counters>,
        errors: Arc<StreamErrors>,
    ) -> Self {
        let capacity = consumer.capacity().get();
        Self {
            consumer,
            sync: RingSync::new(capacity),
            capacity,
            engine,
            tap,
            channels,
            counters,
            errors,
            reported_size: false,
            mono: vec![0.0; MAX_SLICE],
            scratch_in: vec![[0.0; 2]; MAX_SLICE],
            scratch_out: vec![[0.0; 2]; MAX_SLICE],
        }
    }

    /// Fill one interleaved output buffer from the ring. Never allocates.
    fn fill(&mut self, data: &mut [f32]) {
        let total = data.len() / self.channels;
        // Hold back until one host buffer is queued, and again after an underrun; drop surplus at
        // the start and whenever the ring fills past its high-water mark, so clock drift does not
        // turn into latency.
        match self.sync.decide(self.consumer.occupied_len(), total) {
            RingAction::Wait => {
                data.fill(0.0);
                if let Some(tap) = self.tap.as_mut() {
                    tap.push_silence(total);
                }
                if !self.reported_size && self.sync.cannot_prime(total) {
                    // The ring can never hold the buffer this callback wants, so it would stay
                    // silent without any counter moving.
                    self.errors.oversize_buffer(total, self.capacity);
                    self.reported_size = true;
                }
                return;
            }
            RingAction::Run => {}
            RingAction::Trim(surplus) => {
                self.consumer.skip(surplus);
                self.counters.trims.fetch_add(1, Ordering::Relaxed);
            }
            RingAction::Prime(surplus) => {
                self.consumer.skip(surplus);
            }
        }
        let mut short = false;
        for out in data.chunks_mut(MAX_SLICE * self.channels) {
            let n = out.len() / self.channels;
            let got = self.consumer.pop_slice(&mut self.mono[..n]);
            if got < n {
                short = true;
                self.mono[got..n].fill(0.0);
            }
            for (f, &s) in self.scratch_in[..n].iter_mut().zip(&self.mono[..n]) {
                *f = [s, s];
            }
            self.engine
                .render(&self.scratch_in[..n], &mut self.scratch_out[..n]);
            if let Some(tap) = self.tap.as_mut() {
                tap.push(&self.scratch_out[..n]);
            }
            write_interleaved(&self.scratch_out[..n], out, self.channels);
        }
        if short {
            self.sync.underrun();
            self.counters.underruns.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Start the streams running `effect`, whose control surface `slot` holds, hand the slot and a
/// reader of the status message (the latest fatal stream error, else a full recording) to `wait`
/// (which returns when the session ends), then stop the streams and print the counters and that
/// error. With `record`, the frames handed to the device are also written to that WAV.
pub fn run(
    clip: Option<Vec<Frame>>,
    effect: EffectKind,
    slot: Arc<ControlSlot>,
    buffer: u32,
    record: Option<&Path>,
    wait: impl FnOnce(&ControlSlot, &dyn Fn() -> Option<String>) -> Result<(), String>,
) -> Result<(), String> {
    let host = cpal::default_host();
    let out_dev: Device = host
        .default_output_device()
        .ok_or("no default output device")?;
    let out_cfg = pick_config(
        "output",
        out_dev.default_output_config(),
        out_dev
            .supported_output_configs()
            .map_err(|e| format!("cannot query output configs: {e}"))?
            .collect(),
    )?;
    let out_channels = out_cfg.channels() as usize;
    let out_conf = stream_config(&out_cfg, buffer);

    let counters = Arc::new(Counters::default());
    let errors = Arc::new(StreamErrors::default());
    let live = clip.is_none();
    let source = match clip {
        Some(frames) => Source::Loop(LoopSource::new(frames)),
        None => Source::External,
    };
    let mut engine = Engine::with_effect(effect, source, slot.clone());
    let (recorder, mut tap): (Option<Recorder>, Option<RecordTap>) = match record {
        Some(path) => {
            let (recorder, tap) = Recorder::start(path)?;
            (Some(recorder), Some(tap))
        }
        None => (None, None),
    };

    let mut streams: Vec<Stream> = Vec::new();

    let out_stream = if live {
        let in_dev = host
            .default_input_device()
            .ok_or("no default input device")?;
        let in_cfg = pick_config(
            "input",
            in_dev.default_input_config(),
            in_dev
                .supported_input_configs()
                .map_err(|e| format!("cannot query input configs: {e}"))?
                .collect(),
        )?;
        let in_channels = in_cfg.channels() as usize;
        let in_conf = stream_config(&in_cfg, buffer);
        let capacity = ring_capacity(in_conf.buffer_size, out_conf.buffer_size);
        let (mut producer, consumer) = HeapRb::<f32>::new(capacity).split();

        let overruns = counters.clone();
        let mut in_mono = vec![0.0f32; MAX_SLICE];
        let in_stream = in_dev
            .build_input_stream(
                in_conf,
                move |data: &[f32], _| {
                    // The first channel is the mono source.
                    let mut dropped = false;
                    for chunk in data.chunks(MAX_SLICE * in_channels) {
                        let n = chunk.len() / in_channels;
                        for (m, c) in in_mono[..n].iter_mut().zip(chunk.chunks_exact(in_channels)) {
                            *m = c[0];
                        }
                        dropped |= producer.push_slice(&in_mono[..n]) < n;
                    }
                    if dropped {
                        overruns.overruns.fetch_add(1, Ordering::Relaxed);
                    }
                },
                error_callback(&errors, Direction::Input),
                None,
            )
            .map_err(|e| format!("cannot open input stream: {e}"))?;
        streams.push(in_stream);

        let mut line_in = LineIn::new(
            consumer,
            engine,
            tap,
            out_channels,
            counters.clone(),
            errors.clone(),
        );
        out_dev.build_output_stream(
            out_conf,
            move |data: &mut [f32], _| line_in.fill(data),
            error_callback(&errors, Direction::Output),
            None,
        )
    } else {
        let mut scratch_out = vec![[0.0f32; 2]; MAX_SLICE];
        out_dev.build_output_stream(
            out_conf,
            move |data: &mut [f32], _| {
                for out in data.chunks_mut(MAX_SLICE * out_channels) {
                    let n = out.len() / out_channels;
                    engine.render(&[], &mut scratch_out[..n]);
                    if let Some(tap) = tap.as_mut() {
                        tap.push(&scratch_out[..n]);
                    }
                    write_interleaved(&scratch_out[..n], out, out_channels);
                }
            },
            error_callback(&errors, Direction::Output),
            None,
        )
    }
    .map_err(|e| format!("cannot open output stream: {e}"))?;
    streams.push(out_stream);

    // Output is the last stream built; start the input first so the ring fills before playback.
    for stream in &streams {
        stream
            .play()
            .map_err(|e| format!("cannot start stream: {e}"))?;
    }
    println!(
        "running at {SAMPLE_RATE} Hz, {}",
        if live { "line-in" } else { "looping clip" }
    );

    let waited = wait(&slot, &|| {
        errors.message().or_else(|| {
            let full = recorder.as_ref().is_some_and(Recorder::limit_reached);
            full.then(|| LIMIT_MESSAGE.to_string())
        })
    });
    drop(streams);
    let recorded = recorder.map(Recorder::finish);

    println!(
        "stream errors: {}, xruns: {}, device changes: {}, underruns: {}, overruns: {}, trims: {}",
        errors.stream_errors(),
        errors.xruns(),
        errors.device_changes(),
        counters.underruns.load(Ordering::Relaxed),
        counters.overruns.load(Ordering::Relaxed),
        counters.trims.load(Ordering::Relaxed),
    );
    if let Some(error) = errors.message() {
        eprintln!("asperitas-live: {error}");
    }
    if let (Some(path), Some(recorded)) = (record, recorded) {
        let summary = recorded?;
        println!(
            "recorded {} frames ({:.1} s) to {}, {} frames dropped",
            summary.frames_written,
            summary.frames_written as f64 / f64::from(SAMPLE_RATE),
            path.display(),
            summary.frames_dropped
        );
        if summary.limit_reached {
            println!("{LIMIT_MESSAGE}");
        }
    }
    waited?;
    if errors.failed() {
        return Err("stream errors were reported".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::Summary;
    use asperitas_dsp::asperitas::Controls;

    #[test]
    fn line_in_records_every_frame_sent_to_the_device() {
        // Not two channels, so a sample count cannot pass for a frame count.
        const CHANNELS: usize = 4;
        const FRAMES: usize = 128;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.wav");
        let (recorder, tap) = Recorder::start(&path).unwrap();
        let (mut producer, consumer) = HeapRb::<f32>::new(MIN_RING_FRAMES).split();
        let engine = Engine::with_effect(
            EffectKind::Asperitas,
            Source::External,
            Arc::new(ControlSlot::new(&Controls::default())),
        );
        let mut line_in = LineIn::new(
            consumer,
            engine,
            Some(tap),
            CHANNELS,
            Arc::default(),
            Arc::default(),
        );
        let mut played = Vec::new();
        let mut callback = |line_in: &mut LineIn| {
            let mut data = vec![1.0f32; FRAMES * CHANNELS];
            line_in.fill(&mut data);
            played.extend(data.chunks_exact(CHANNELS).map(|c| [c[0], c[1]]));
        };

        callback(&mut line_in); // waiting to prime
        producer.push_slice(&[0.5; FRAMES + FRAMES / 2]);
        callback(&mut line_in); // runs
        callback(&mut line_in); // underruns
        callback(&mut line_in); // waiting again
        drop(line_in);

        let summary = recorder.finish().unwrap();
        assert_eq!(
            summary,
            Summary {
                frames_written: 4 * FRAMES as u64,
                frames_dropped: 0,
                limit_reached: false
            }
        );
        let recorded: Vec<f32> = hound::WavReader::open(&path)
            .unwrap()
            .samples::<f32>()
            .map(Result::unwrap)
            .collect();
        assert_eq!(recorded, played.as_flattened());
        let silent = |callback: usize| {
            played[callback * FRAMES..][..FRAMES]
                .iter()
                .all(|f| *f == [0.0; 2])
        };
        assert_eq!([0, 1, 2, 3].map(silent), [true, false, false, true]);
    }

    #[test]
    fn ring_capacity_follows_the_larger_stream() {
        assert_eq!(
            ring_capacity(BufferSize::Fixed(256), BufferSize::Fixed(4096)),
            8 * 4096
        );
        assert_eq!(
            ring_capacity(BufferSize::Fixed(4096), BufferSize::Fixed(256)),
            8 * 4096
        );
    }

    #[test]
    fn ring_capacity_defaults_and_floor() {
        assert_eq!(
            ring_capacity(BufferSize::Default, BufferSize::Default),
            DEFAULT_BUFFER_RING_FRAMES
        );
        assert_eq!(
            ring_capacity(BufferSize::Fixed(64), BufferSize::Fixed(64)),
            MIN_RING_FRAMES
        );
        assert_eq!(
            ring_capacity(BufferSize::Fixed(64), BufferSize::Fixed(4096)),
            8 * 4096
        );
    }
}
