//! The pedal drone's root analysis, outside the audio callback.
//!
//! One root analysis takes longer than an audio block, so the callback never runs one. The parts
//! hand over as follows, and none of them waits for another in the callback:
//!
//! 1. [`CallbackEnd::process`] copies a due window into the one slot of [`JOBS`]. While the slot is
//!    taken the window stays due, and the next block tries again.
//! 2. [`Analyses::run_next`], in thread mode, analyses it in place and leaves the answer in
//!    [`ANSWER`].
//! 3. The next block takes the answer.
//!
//! The slot is freed only after its answer is out, and the callback takes the answer before it fills
//! the slot again. So at most one job is under way, and one flag is enough to drop its answer.

use asperitas_dsp::processor::Frame;
use asperitas_dsp::{PedalDrone, RootAnswer, RootJob};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_sync::zerocopy_channel::{Channel, Receiver, Sender};
use embassy_time::{Duration, Instant};
use static_cell::{ConstStaticCell, StaticCell};

/// Every lock here is taken in the audio interrupt too, so it has to mask interrupts.
type Lock = CriticalSectionRawMutex;

static JOB_SLOT: ConstStaticCell<[RootJob; 1]> = ConstStaticCell::new([RootJob::empty()]);
static JOBS: StaticCell<Channel<'static, Lock, RootJob>> = StaticCell::new();
static ANSWER: Signal<Lock, RootAnswer> = Signal::new();

/// Make the two ends. Call once.
pub fn init() -> (CallbackEnd, Analyses) {
    let (sender, receiver) = JOBS.init(Channel::new(JOB_SLOT.take())).split();
    let callback = CallbackEnd {
        jobs: JobSender(sender),
        under_way: false,
        stale: false,
    };
    (callback, Analyses(receiver))
}

/// The callback's end of [`JOBS`].
struct JobSender(Sender<'static, Lock, RootJob>);

// Safety: the sender is not `Send` only because the channel keeps its buffer as a raw pointer. The
// channel's indices are behind a critical section, and through them the one slot belongs to either
// the sender or the receiver, never both. `RootJob` is plain data.
unsafe impl Send for JobSender {}

/// The audio callback's half.
pub struct CallbackEnd {
    jobs: JobSender,
    /// A job is out and its answer has not been taken.
    under_way: bool,
    /// The answer of the job under way is not wanted.
    stale: bool,
}

impl CallbackEnd {
    /// Run `effect` over one block in place, handing its root analyses to the other half. An answer
    /// that is there counts from the block's first sample on.
    pub fn process(&mut self, effect: &mut PedalDrone, frames: &mut [Frame]) {
        if let Some(answer) = ANSWER.try_take() {
            self.under_way = false;
            if !core::mem::take(&mut self.stale) {
                effect.answer(&answer);
            }
        }
        for frame in frames {
            *frame = effect.tick_deferred(*frame);
        }
        if let Some(job) = self.jobs.0.try_send() {
            if effect.take_analysis(job) {
                self.jobs.0.send_done();
                self.under_way = true;
            }
        }
    }

    /// Drop the answer of the job under way, if there is one. Call after resetting the effect, which
    /// numbers its events from the start again.
    pub fn discard(&mut self) {
        self.stale = self.under_way;
    }
}

/// The half that analyses.
pub struct Analyses(Receiver<'static, Lock, RootJob>);

/// One analysis that has been run.
pub struct Analysed {
    /// The note or strum it was for.
    pub event: u32,
    /// Whether it was of the full window and not of the first, shorter one.
    pub full_window: bool,
    /// Wall time, with everything that preempted it.
    pub took: Duration,
}

impl Analyses {
    /// Wait for a window and analyse it. Belongs in thread mode: audio and the controls preempt it
    /// there, and only what else runs in thread mode waits for it.
    pub async fn run_next(&mut self) -> Analysed {
        let job = self.0.receive().await;
        let start = Instant::now();
        // Stack headroom: the analysis takes a frame of about 9.4 KB here, and audio interrupts
        // nest on the same stack on top of it. Between the statics and the top of DTCM the
        // bootloaded drone images have about 94 KB in `main` and 78 KB in `rig`, for all of it.
        let answer = job.run();
        let took = start.elapsed();
        ANSWER.signal(answer);
        self.0.receive_done();
        Analysed {
            event: answer.event(),
            full_window: answer.full_window(),
            took,
        }
    }
}
