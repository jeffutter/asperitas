//! The terminal shell of the knob view: raw mode, key polling, redraw, and the fixed-knob
//! fallback when stdout is not a terminal.

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, MoveToColumn, MoveUp, Show};
use crossterm::event::{
    self, Event, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{self, Clear, ClearType};
use crossterm::{queue, ExecutableCommand};
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use asperitas_live::view::{handle_key, render_view, Action, PedalKey, ViewSurface};
use asperitas_live::ControlSlot;

/// How long one wait for a key or a signal lasts; it bounds how late `--seconds` or a stop signal
/// can end the session.
const POLL: Duration = Duration::from_millis(50);

/// How long after the first stop signal further ones count as the same request. One request can
/// arrive twice: GNU `timeout` signals its child and then the child's process group.
const REPEAT: Duration = Duration::from_secs(1);

/// Whether the terminal has been asked to report key releases, which [`restore`] must undo.
static REPORTS_RELEASES: AtomicBool = AtomicBool::new(false);

/// Raw mode with a hidden cursor for as long as the guard lives. Dropping it restores both,
/// which covers normal return, `?` early return and unwinding.
struct RawGuard;

impl RawGuard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        io::stdout().execute(Hide)?;
        Ok(guard)
    }
}

/// Ask the terminal to report key releases, through the kitty keyboard protocol, and return how the
/// space bar can work a pedal. Needs raw mode.
fn enable_pedal_key() -> PedalKey {
    let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
        | KeyboardEnhancementFlags::REPORT_EVENT_TYPES;
    let asked = terminal::supports_keyboard_enhancement().unwrap_or(false) && {
        REPORTS_RELEASES.store(true, Ordering::Relaxed);
        io::stdout()
            .execute(PushKeyboardEnhancementFlags(flags))
            .is_ok()
    };
    if asked {
        PedalKey::Hold
    } else {
        PedalKey::Toggle { last: None }
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        restore();
    }
}

/// Leave raw mode, stop release reports and show the cursor. Idempotent; errors are ignored because it runs while
/// already failing or unwinding.
fn restore() {
    let mut out = io::stdout();
    if REPORTS_RELEASES.swap(false, Ordering::Relaxed) {
        let _ = out.execute(PopKeyboardEnhancementFlags);
    }
    let _ = terminal::disable_raw_mode();
    let _ = out.execute(Show);
    let _ = out.flush();
}

/// Make a panic message readable: restore the terminal before the previous hook prints it.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        previous(info);
    }));
}

/// The terminal's width in columns, or 80 where it cannot be told.
fn width() -> usize {
    match terminal::size() {
        Ok((columns, _)) if columns > 0 => columns.into(),
        _ => 80,
    }
}

fn draw(out: &mut impl Write, lines: &[String], redraw: bool) -> io::Result<()> {
    if redraw {
        queue!(out, MoveUp(lines.len() as u16))?;
    }
    for line in lines {
        queue!(out, MoveToColumn(0), Clear(ClearType::UntilNewLine))?;
        write!(out, "{line}\r\n")?;
    }
    out.flush()
}

/// Return a flag that SIGINT and SIGTERM set, so that [`wait`] ends the session and the caller's
/// teardown runs. A further signal at least [`REPEAT`] after the first quits the process at once,
/// without that teardown; an earlier one is ignored.
pub fn stop_on_signals() -> Result<Arc<AtomicBool>, String> {
    let mut signals =
        Signals::new([SIGINT, SIGTERM]).map_err(|e| format!("cannot handle stop signals: {e}"))?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    // Its own thread, so that a second request still quits when the teardown hangs.
    std::thread::spawn(move || {
        let mut first = None;
        for signal in signals.forever() {
            let now = Instant::now();
            match first {
                None => {
                    first = Some(now);
                    flag.store(true, Ordering::Relaxed);
                }
                Some(first) if forces_quit(first, now) => {
                    signal_hook::low_level::exit(128 + signal)
                }
                Some(_) => {}
            }
        }
    });
    Ok(stop)
}

/// Whether a stop signal at `now` is a new request to quit, the first having come at `first`.
fn forces_quit(first: Instant, now: Instant) -> bool {
    now.duration_since(first) >= REPEAT
}

/// Sleep until `stop` is set or `deadline` passes.
fn wait_for_stop(stop: &AtomicBool, deadline: Option<Instant>) {
    while !stop.load(Ordering::Relaxed) {
        let left = deadline.map_or(POLL, |d| d.saturating_duration_since(Instant::now()));
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(POLL));
    }
}

/// Set `stop` when Enter is pressed or stdin fails. The read has its own thread because a signal
/// does not interrupt it.
fn stop_on_enter(stop: Arc<AtomicBool>) {
    println!("press Enter to stop");
    std::thread::spawn(move || {
        let mut line = String::new();
        if matches!(io::stdin().read_line(&mut line), Ok(0)) {
            println!("stdin closed: running until killed");
        } else {
            stop.store(true, Ordering::Relaxed);
        }
    });
}

/// Block until the session ends. It ends when `stop` is set or after `seconds`. On a terminal
/// esc and ctrl-c end it too, while key presses write knob positions into `slot`; otherwise the
/// knobs stay fixed, and without `seconds` Enter ends it (with stdin closed, only `stop` does).
/// `error` reports the message for the view's status line.
pub fn wait<C: ViewSurface>(
    slot: &ControlSlot,
    error: &dyn Fn() -> Option<String>,
    initial: &C,
    source: &str,
    seconds: Option<f64>,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    let deadline = match seconds {
        Some(s) => Some(
            Duration::try_from_secs_f64(s)
                .ok()
                .and_then(|d| Instant::now().checked_add(d))
                .ok_or_else(|| format!("invalid duration: {s} seconds"))?,
        ),
        None => None,
    };
    if !(io::stdout().is_terminal() && io::stdin().is_terminal()) {
        println!("stdout is not a terminal: knob view disabled, knobs fixed");
        if deadline.is_none() {
            stop_on_enter(stop.clone());
        }
        wait_for_stop(stop, deadline);
        return Ok(());
    }

    install_panic_hook();
    let _guard = RawGuard::enter().map_err(|e| format!("cannot enter raw mode: {e}"))?;
    let mut pedal = if C::PEDAL.is_some() {
        enable_pedal_key()
    } else {
        PedalKey::Toggle { last: None }
    };
    let mut out = io::stdout();
    let mut controls = initial.clone();
    let mut shown = error();
    draw(
        &mut out,
        &render_view(&controls, source, shown.as_deref(), pedal, width()),
        false,
    )
    .map_err(|e| e.to_string())?;
    loop {
        if stop.load(Ordering::Relaxed) || deadline.is_some_and(|d| Instant::now() >= d) {
            return Ok(());
        }
        let mut redraw = false;
        if event::poll(POLL).map_err(|e| e.to_string())? {
            match event::read().map_err(|e| e.to_string())? {
                Event::Key(key) => match handle_key(&controls, key, &mut pedal, Instant::now()) {
                    Action::Quit => return Ok(()),
                    Action::None => {}
                    Action::Set(next) => {
                        slot.write(&next);
                        controls = next;
                        redraw = true;
                    }
                },
                Event::Resize(..) => redraw = true,
                _ => {}
            }
        }
        let latest = error();
        if latest != shown {
            shown = latest;
            redraw = true;
        }
        if redraw {
            draw(
                &mut out,
                &render_view(&controls, source, shown.as_deref(), pedal, width()),
                true,
            )
            .map_err(|e| e.to_string())?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn far() -> Option<Instant> {
        Some(Instant::now() + Duration::from_secs(3600))
    }

    #[test]
    fn a_set_flag_ends_the_wait() {
        wait_for_stop(&AtomicBool::new(true), far());
        wait_for_stop(&AtomicBool::new(true), None);
    }

    #[test]
    fn setting_the_flag_from_another_thread_ends_the_wait() {
        let stop = Arc::new(AtomicBool::new(false));
        let setter = stop.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(POLL);
            setter.store(true, Ordering::Relaxed);
        });
        wait_for_stop(&stop, far());
        assert!(stop.load(Ordering::Relaxed));
        thread.join().unwrap();
    }

    #[test]
    fn only_a_signal_a_second_after_the_first_forces_quit() {
        let first = Instant::now();
        assert!(!forces_quit(first, first));
        assert!(!forces_quit(
            first,
            first + REPEAT - Duration::from_micros(1)
        ));
        assert!(forces_quit(first, first + REPEAT));
        assert!(forces_quit(first, first + REPEAT * 5));
    }

    // The only test that may raise: registrations are process-wide, and a signal a second after
    // another one quits.
    #[test]
    fn a_signal_sets_the_flag_and_an_immediate_repeat_does_not_quit() {
        let stop = stop_on_signals().unwrap();
        signal_hook::low_level::raise(SIGTERM).unwrap();
        wait_for_stop(&stop, far());
        assert!(stop.load(Ordering::Relaxed));
        signal_hook::low_level::raise(SIGTERM).unwrap();
        // Long enough for the handler thread to act on it; quitting would end the test run.
        std::thread::sleep(POLL * 4);
    }
}
