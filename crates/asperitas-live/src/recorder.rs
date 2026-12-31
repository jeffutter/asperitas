//! `--record`: write what is sent to the audio device, silence included, into a WAV file.
//!
//! The audio callback must not allocate or touch the disk, so it only pushes into a lock-free
//! ring ([`RecordTap`]) and a writer thread drains the ring into the file. When the writer falls
//! behind the ring fills and frames are dropped and counted; [`Recorder::finish`] reports the
//! count so a recording with gaps is never mistaken for a clean one.
//!
//! A WAV holds at most 4 GiB. The recording stops at the last whole frame that fits, and the file
//! is closed there; later frames are discarded, which does not count as dropping them.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use asperitas_dsp::processor::Frame;
use asperitas_live::SAMPLE_RATE;
use hound::{SampleFormat, WavSpec, WavWriter};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;

/// Ring size in samples: two seconds of stereo, enough to ride out a slow disk write.
const RING_SAMPLES: usize = 2 * SAMPLE_RATE as usize * 2;

/// How long the writer sleeps when the ring is empty.
const WRITER_IDLE: Duration = Duration::from_millis(5);

/// The most frames the file can hold. hound counts the data bytes in a `u32` without checking, and
/// writes the RIFF size, also a `u32`, as the data bytes plus 60 bytes of its 68-byte float
/// header. A stereo 32-bit float frame is 8 bytes. About 3.1 h at 48 kHz.
const MAX_FRAMES: u64 = (u32::MAX as u64 - 60) / 8;

/// The audio-callback side: push the frames about to be played.
pub struct RecordTap {
    producer: ringbuf::HeapProd<f32>,
    dropped: Arc<AtomicU64>,
}

impl RecordTap {
    /// Queue `frames` for the writer, clamped to [-1, 1] as the device boundary does. Wait-free;
    /// frames that do not fit are dropped and counted.
    pub fn push(&mut self, frames: &[Frame]) {
        self.queue(frames.iter().map(|f| f.map(|s| s.clamp(-1.0, 1.0))));
    }

    /// Queue `frames` frames of silence, as [`push`](Self::push) does.
    pub fn push_silence(&mut self, frames: usize) {
        self.queue(std::iter::repeat_n([0.0; 2], frames));
    }

    fn queue(&mut self, frames: impl Iterator<Item = Frame>) {
        let mut dropped = 0;
        for frame in frames {
            if self.producer.vacant_len() < 2 {
                dropped += 1;
                continue;
            }
            self.producer.push_slice(&frame);
        }
        if dropped > 0 {
            self.dropped.fetch_add(dropped, Ordering::Relaxed);
        }
    }
}

/// What a finished recording holds.
#[derive(Debug, PartialEq, Eq)]
pub struct Summary {
    pub frames_written: u64,
    pub frames_dropped: u64,
    /// The file is full, so the recording ends before the session did.
    pub limit_reached: bool,
}

/// The control side: owns the writer thread.
pub struct Recorder {
    stop: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
    full: Arc<AtomicBool>,
    writer: JoinHandle<Result<u64, String>>,
}

impl Recorder {
    /// Create `path` (a 48 kHz stereo 32-bit float WAV) and start the writer. The file is created
    /// here, before any stream starts, so a bad path fails the run up front.
    pub fn start(path: &Path) -> Result<(Recorder, RecordTap), String> {
        Self::start_limited(path, MAX_FRAMES)
    }

    /// [`start`](Self::start) with the recording stopping after `max_frames` frames.
    fn start_limited(path: &Path, max_frames: u64) -> Result<(Recorder, RecordTap), String> {
        let spec = WavSpec {
            channels: 2,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 32,
            sample_format: SampleFormat::Float,
        };
        let wav = WavWriter::create(path, spec)
            .map_err(|e| format!("cannot create '{}': {e}", path.display()))?;
        let (producer, mut consumer) = HeapRb::<f32>::new(RING_SAMPLES).split();
        let stop = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicU64::new(0));
        let full = Arc::new(AtomicBool::new(false));

        let stop_flag = stop.clone();
        let full_flag = full.clone();
        let writer = std::thread::spawn(move || -> Result<u64, String> {
            let finalize = |wav: WavWriter<_>| {
                wav.finalize()
                    .map_err(|e| format!("cannot finish the WAV: {e}"))
            };
            // `None` once the file is full and closed.
            let mut wav = Some(wav);
            let max_samples = max_frames * 2;
            let mut samples: u64 = 0;
            let mut chunk = vec![0.0f32; 4096];
            loop {
                // Read the flag before draining: whatever the producer pushed before it set the
                // flag is then guaranteed to be in this drain.
                let stopping = stop_flag.load(Ordering::Acquire);
                let n = consumer.pop_slice(&mut chunk);
                // A full file still drains the ring, so the tap does not count drops.
                if let Some(open) = wav.as_mut() {
                    let fits = (max_samples - samples).min(n as u64);
                    for &s in &chunk[..fits as usize] {
                        open.write_sample(s)
                            .map_err(|e| format!("write failed: {e}"))?;
                    }
                    samples += fits;
                }
                if samples == max_samples {
                    // Close now, so the file is valid even if the process is killed later.
                    if let Some(open) = wav.take() {
                        finalize(open)?;
                        full_flag.store(true, Ordering::Release);
                    }
                }
                if n == 0 {
                    if stopping {
                        break;
                    }
                    std::thread::sleep(WRITER_IDLE);
                }
            }
            if let Some(open) = wav {
                finalize(open)?;
            }
            Ok(samples / 2)
        });

        Ok((
            Recorder {
                stop,
                dropped: dropped.clone(),
                full,
                writer,
            },
            RecordTap { producer, dropped },
        ))
    }

    /// Whether the file is full and closed. Readable while the streams run.
    pub fn limit_reached(&self) -> bool {
        self.full.load(Ordering::Acquire)
    }

    /// Flush what is queued, close the file and report it. The tap must no longer be pushing
    /// (the streams are dropped first), or its last frames may be missed.
    pub fn finish(self) -> Result<Summary, String> {
        self.stop.store(true, Ordering::Release);
        let frames_written = self
            .writer
            .join()
            .map_err(|_| "the recording writer panicked".to_string())??;
        Ok(Summary {
            frames_written,
            frames_dropped: self.dropped.load(Ordering::Relaxed),
            // The writer has been joined, so the flag is final.
            limit_reached: self.full.load(Ordering::Acquire),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn records_clamped_stereo_frames_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.wav");
        let (recorder, mut tap) = Recorder::start(&path).unwrap();
        tap.push(&[[0.25, -0.5], [2.0, -3.0]]);
        tap.push(&[[0.0, 1.0]]);
        let summary = recorder.finish().unwrap();
        assert_eq!(
            summary,
            Summary {
                frames_written: 3,
                frames_dropped: 0,
                limit_reached: false
            }
        );

        let mut reader = hound::WavReader::open(&path).unwrap();
        let spec = reader.spec();
        assert_eq!(
            (spec.channels, spec.sample_rate, spec.sample_format),
            (2, SAMPLE_RATE, SampleFormat::Float)
        );
        let samples: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
        assert_eq!(samples, [0.25, -0.5, 1.0, -1.0, 0.0, 1.0]);
    }

    #[test]
    fn stops_at_the_frame_limit_and_closes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.wav");
        let (recorder, mut tap) = Recorder::start_limited(&path, 3).unwrap();
        // The second push straddles the limit.
        tap.push(&[[0.1, 0.2], [0.3, 0.4]]);
        tap.push(&[[0.5, 0.6], [0.7, 0.8], [0.9, 1.0]]);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !recorder.limit_reached() {
            assert!(Instant::now() < deadline, "the limit was never reported");
            std::thread::sleep(WRITER_IDLE);
        }
        let read = || -> Vec<f32> {
            let mut reader = hound::WavReader::open(&path).unwrap();
            reader.samples::<f32>().map(Result::unwrap).collect()
        };
        // Already a valid file, before the session ends.
        assert_eq!(read(), [0.1, 0.2, 0.3, 0.4, 0.5, 0.6]);

        tap.push(&[[0.0; 2]; 4]);
        assert_eq!(
            recorder.finish().unwrap(),
            Summary {
                frames_written: 3,
                frames_dropped: 0,
                limit_reached: true
            }
        );
        assert_eq!(read().len(), 6);
    }

    /// Pins `MAX_FRAMES` to the header hound really writes.
    #[test]
    fn frame_limit_is_the_last_that_fits_the_riff_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.wav");
        let (recorder, mut tap) = Recorder::start(&path).unwrap();
        tap.push(&[[0.0; 2]; 3]);
        recorder.finish().unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let riff_size = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        let overhead = u64::from(riff_size) - 3 * 8;
        assert_eq!(overhead, 60);
        assert!(MAX_FRAMES * 8 + overhead <= u64::from(u32::MAX));
        assert!((MAX_FRAMES + 1) * 8 + overhead > u64::from(u32::MAX));
    }

    #[test]
    fn bad_path_fails_at_start() {
        let err = Recorder::start(Path::new("/nonexistent-dir/out.wav")).err();
        assert!(err.is_some_and(|e| e.contains("cannot create")));
    }
}
