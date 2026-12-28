//! Processor load arithmetic: the audio callback's share of its block period, and the share of
//! wall time thread mode had nothing to do. The firmware measures; this module only computes.

use embassy_time::{Duration, Instant};

/// Time over which idle time is averaged. The callback figures are refreshed at the same rate.
pub const WINDOW: Duration = Duration::from_millis(500);
/// Windows that start earlier than this do not count towards the lowest idle figure, so boot and
/// the display's panel reset are not in it.
pub const WARM_UP: Instant = Instant::from_millis(2000);
/// Idle share under which thread mode is close to starving, in percent.
pub const LOW_IDLE_PCT: u16 = 10;

/// The load figures, in percent. `None` is a figure that is not available.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Load {
    /// The last audio block's callback time, as a share of the block period.
    pub last_pct: Option<u16>,
    /// The longest callback since boot, likewise. Over 100 is a block that ran past its period.
    pub worst_pct: Option<u16>,
    /// Share of the last window thread mode slept.
    pub idle_pct: Option<u16>,
    /// The smallest `idle_pct` since [`WARM_UP`].
    pub lowest_idle_pct: Option<u16>,
    /// The audio path has ended.
    pub audio_stopped: bool,
}

impl Load {
    /// Whether thread mode was close to starving over the last window.
    pub fn low(&self) -> bool {
        self.idle_pct.is_some_and(|pct| pct < LOW_IDLE_PCT)
    }
}

/// Turns the firmware's counters into [`Load`].
#[derive(Clone, Debug, Default)]
pub struct LoadMeter {
    /// When the running window started, and the idle total then.
    window: Option<(Instant, u32)>,
    load: Load,
}

impl LoadMeter {
    /// Take the counters at `now`. `idle_total` is the running total of idle time in
    /// `embassy_time` ticks, which may wrap. `last_cycles`, `worst_cycles` and `period_cycles` are
    /// callback times and the block period on one cycle counter; zero means the counter gave
    /// nothing. The figures change once per [`WINDOW`], `audio_stopped` at once.
    pub fn update(
        &mut self,
        now: Instant,
        idle_total: u32,
        last_cycles: u32,
        worst_cycles: u32,
        period_cycles: u32,
        audio_stopped: bool,
    ) -> Load {
        self.load.audio_stopped = audio_stopped;
        let Some((start, idle_at_start)) = self.window else {
            self.window = Some((now, idle_total));
            return self.load;
        };
        // Measured, not counted in calls: the caller may stall for longer than a window.
        let elapsed = now.saturating_duration_since(start);
        if elapsed < WINDOW {
            return self.load;
        }
        self.window = Some((now, idle_total));

        let idle = u64::from(idle_total.wrapping_sub(idle_at_start));
        let idle_pct = percent(idle, elapsed.as_ticks()).map(|pct| pct.min(100));
        self.load.idle_pct = idle_pct;
        if start >= WARM_UP {
            self.load.lowest_idle_pct = self.load.lowest_idle_pct.into_iter().chain(idle_pct).min();
        }
        let callback = |cycles: u32| {
            percent(u64::from(cycles), u64::from(period_cycles)).filter(|_| cycles != 0)
        };
        self.load.last_pct = callback(last_cycles);
        self.load.worst_pct = callback(worst_cycles);
        self.load
    }
}

/// `part` of `whole` in percent, to the nearest. `None` when `whole` is zero.
fn percent(part: u64, whole: u64) -> Option<u16> {
    let pct = part
        .saturating_mul(100)
        .saturating_add(whole / 2)
        .checked_div(whole)?;
    Some(u16::try_from(pct).unwrap_or(u16::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: u32 = 320_000;

    /// A meter and the time and idle total fed to it.
    struct Feed {
        meter: LoadMeter,
        now: Instant,
        idle: u32,
    }

    impl Feed {
        fn at(ms: u64, idle: u32) -> Self {
            let mut feed = Self {
                meter: LoadMeter::default(),
                now: Instant::from_millis(ms),
                idle,
            };
            feed.update();
            feed
        }

        fn update(&mut self) -> Load {
            self.meter
                .update(self.now, self.idle, PERIOD / 2, PERIOD, PERIOD, false)
        }

        /// One update after `ms`, during which thread mode slept `idle_pct` of the time.
        fn after(&mut self, ms: u64, idle_pct: u64) -> Load {
            let span = Duration::from_millis(ms);
            self.now += span;
            self.idle = self
                .idle
                .wrapping_add((span.as_ticks() * idle_pct / 100) as u32);
            self.update()
        }
    }

    #[test]
    fn figures_appear_after_a_window_and_hold_between() {
        let mut feed = Feed::at(0, 0);
        assert_eq!(feed.after(450, 40), Load::default());
        let load = feed.after(50, 40);
        assert_eq!(load.idle_pct, Some(40));
        assert_eq!((load.last_pct, load.worst_pct), (Some(50), Some(100)));
        assert_eq!(feed.after(450, 0), load);
        assert_eq!(feed.after(50, 40).idle_pct, Some(4));
    }

    #[test]
    fn a_stalled_caller_averages_over_the_time_that_passed() {
        let mut feed = Feed::at(0, 0);
        assert_eq!(feed.after(1300, 30).idle_pct, Some(30));
    }

    #[test]
    fn lowest_idle_skips_the_warm_up_and_latches() {
        let mut feed = Feed::at(0, 0);
        for _ in 0..4 {
            assert_eq!(feed.after(500, 0).lowest_idle_pct, None);
        }
        assert_eq!(feed.after(500, 30).lowest_idle_pct, Some(30));
        assert_eq!(feed.after(500, 5).lowest_idle_pct, Some(5));
        let load = feed.after(500, 80);
        assert_eq!((load.idle_pct, load.lowest_idle_pct), (Some(80), Some(5)));
    }

    #[test]
    fn low_follows_the_last_window() {
        let mut feed = Feed::at(0, 0);
        assert!(!Load::default().low());
        assert!(feed.after(500, 9).low());
        assert!(!feed.after(500, 10).low());
    }

    #[test]
    fn the_idle_total_may_wrap() {
        let mut feed = Feed::at(0, u32::MAX - 10);
        assert_eq!(feed.after(500, 60).idle_pct, Some(60));
    }

    #[test]
    fn no_cycles_is_unavailable_and_long_blocks_pass_100() {
        let mut meter = LoadMeter::default();
        meter.update(Instant::from_millis(0), 0, 0, 0, PERIOD, false);
        let load = meter.update(
            Instant::from_millis(500),
            0,
            0,
            PERIOD / 2 * 3,
            PERIOD,
            false,
        );
        assert_eq!((load.last_pct, load.worst_pct), (None, Some(150)));
        let load = meter.update(Instant::from_millis(1000), 0, 1000, 1000, 0, false);
        assert_eq!((load.last_pct, load.worst_pct), (None, None));
    }

    #[test]
    fn audio_stopping_shows_at_once() {
        let mut meter = LoadMeter::default();
        let load = meter.update(Instant::from_millis(0), 0, 1, 1, PERIOD, true);
        assert!(load.audio_stopped);
    }
}
