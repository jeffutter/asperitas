//! `asperitas-rig`: capture the device's framed USB console for a fixed time, write an
//! integrity-checked artifact, and exit non-zero when the capture is not trustworthy; or
//! send control commands (query, restart, knob override) over the same link, or run a whole
//! bench session and keep the raw stream.
//!
//! Exit codes: 0 pass, 1 failed verdict or device-rejected command, 2 usage/device/I-O
//! error.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use asperitas_rig::cli::{list_candidates, pick_device, run, Deadline, Outcome};
use asperitas_rig::control::{
    format_preset, level_to_wire, query, restart, run_override, schedule, ControlError, Link,
    OverridePlan, RestartOpts,
};
use asperitas_rig::knob::{check_knob_for_stage, real_to_level, resolve_knob, FX_RESONATOR};
use asperitas_rig::session::{
    probe_reset, run_session, session_error, write_session, Motion, SessionOpts, SessionPlan,
    DEFAULT_SNAPS, DEFAULT_SNAP_LEVEL,
};
use asperitas_rig::Policy;
use clap::{Args, Parser, Subcommand};
use serialport::SerialPort;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Capture the console for a fixed time and judge the capture.
    Capture {
        #[command(flatten)]
        device: DeviceArg,
        /// Capture length in seconds.
        #[arg(long)]
        duration: f64,
        /// Artifact output path.
        #[arg(long)]
        out: PathBuf,
        /// Device-reported drops tolerated before the capture fails.
        #[arg(long, default_value_t = 0)]
        max_drops: u64,
    },
    /// Print the firmware version and last reset reason.
    Query {
        #[command(flatten)]
        device: DeviceArg,
    },
    /// Restart the device, wait for the console to re-enumerate, and query the new boot.
    Restart {
        #[command(flatten)]
        device: DeviceArg,
        /// Seconds to wait for the console to come back.
        #[arg(long, default_value_t = 15.0)]
        reenumerate_timeout: f64,
    },
    /// Hold or sweep a knob override while capturing, then release it.
    Override {
        #[command(flatten)]
        device: DeviceArg,
        /// Knob id (decimal, as in the firmware knob table) or a parameter name: `cutoff_hz`,
        /// `gain_db` (patch), `root_hz`, `structure`, `damping`, `spread`, `excitation_preset`
        /// (resonator) or `level_db`, `resonance`, `gate`, `attack_ms`, `release_ms`, `detune_cents`,
        /// `saw`, `decay_ms`, `sustain` (pedal drone). `cutoff_hz` is the patch's; the drone's is id 1.
        #[arg(long)]
        knob: String,
        /// Hold the knob at this level, 0..=1, for the whole duration.
        #[arg(
            long,
            conflicts_with_all = ["sweep", "real"],
            required_unless_present_any = ["sweep", "real"]
        )]
        value: Option<f64>,
        /// Hold the knob at this real-unit value (Hz, dB, ...) for the whole duration; `--knob`
        /// must be a parameter name. Out of its range is refused, never clamped.
        #[arg(long, conflicts_with = "sweep")]
        real: Option<f64>,
        /// Sweep the knob linearly `FROM:TO` (levels 0..=1) over the duration.
        #[arg(long)]
        sweep: Option<String>,
        /// Capture and override length in seconds.
        #[arg(long)]
        duration: f64,
        /// Artifact output path.
        #[arg(long)]
        out: PathBuf,
        /// Device-reported drops tolerated before the capture fails.
        #[arg(long, default_value_t = 0)]
        max_drops: u64,
    },
    /// Save or show a resonator preset in the rig's flash.
    Preset {
        #[command(subcommand)]
        action: PresetArg,
    },
    /// Run one bench session: select the effect on a fresh boot, drive a knob once the capture
    /// arms, release it, and keep the raw stream (zstd) plus a `<out>.session` sidecar.
    Session {
        #[command(flatten)]
        device: DeviceArg,
        /// Raw stream output path (zstd); the sidecar is written beside it as `<out>.session`.
        #[arg(long)]
        out: PathBuf,
        /// Effect selection: 0 bypass, 1 patch, 2 resonator, 3 pedal drone (a rig built with the
        /// firmware feature `drone`).
        #[arg(long)]
        fx_f: u8,
        /// Value sent with the effect selection (the rig ignores it).
        #[arg(long, default_value_t = 0)]
        fx_v: u16,
        /// Knob id (decimal) or parameter name of the selected effect. Patch: 0 `cutoff_hz`,
        /// 1 `gain_db`. Resonator: 0 `root_hz`, 1 `structure`, 2 `damping`, 3 `spread`,
        /// 4 `excitation_preset`. Pedal drone: 0 `level_db`, 1 `cutoff_hz`, 2 `resonance`, 3 `gate`
        /// (the pedal), 4 `attack_ms`, 5 `release_ms`, 6 `detune_cents`, 7 `saw`, 8 `decay_ms`,
        /// 9 `sustain`. Levels are normalised 0..=1 on every knob. Required for sweep,
        /// soak and hold, whose levels mean different things on each knob so there is no safe
        /// default; refused for `automation`, whose file names its knobs.
        #[arg(long)]
        knob: Option<String>,
        /// Give up this many seconds after attaching.
        #[arg(long)]
        max_seconds: f64,
        /// Reset the board over the probe first and re-attach when the console returns.
        #[arg(long)]
        probe_reset: bool,
        /// Chip description for `--probe-reset`.
        #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/../../firmware/asperitas-h750.yaml"))]
        chip_description: PathBuf,
        /// `SLOT@SECONDS`: save a preset in SLOT that long after the capture arms (hold only).
        #[arg(long)]
        preset_save: Option<String>,
        #[command(subcommand)]
        motion: MotionArg,
    },
}

#[derive(Subcommand)]
enum PresetArg {
    /// Save the resonator defaults, with each `--set` applied, in a slot and print what flash holds.
    Save {
        #[command(flatten)]
        device: DeviceArg,
        /// Preset slot, from 0.
        #[arg(long)]
        slot: u8,
        /// `name=value` in real units, for example `damping=0.2`; repeatable.
        #[arg(long = "set")]
        set: Vec<String>,
    },
    /// Print a slot as the device reads it from flash.
    Show {
        #[command(flatten)]
        device: DeviceArg,
        /// Preset slot, from 0.
        #[arg(long)]
        slot: u8,
    },
}

/// How the session drives the knob.
#[derive(Subcommand)]
enum MotionArg {
    /// Linear sweep at 20 steps per second.
    Sweep {
        /// Start level, 0..=1.
        #[arg(long)]
        from: f64,
        /// End level, 0..=1.
        #[arg(long)]
        to: f64,
        /// Sweep length in seconds.
        #[arg(long)]
        duration: f64,
        /// Seconds between the capture arming and the first step.
        #[arg(long, default_value_t = 0.0)]
        start_after_arm: f64,
    },
    /// 250 s triangle ramp from 0.50 to 0.95 starting 10 s after arming, with two snaps.
    Soak {
        /// Leave out the snaps.
        #[arg(long)]
        no_snaps: bool,
        /// Level added during each 0.5 s snap.
        #[arg(long, default_value_t = DEFAULT_SNAP_LEVEL)]
        snap_level: f64,
    },
    /// One level, set before the capture arms and held until the dump ends.
    Hold {
        /// Level, 0..=1.
        #[arg(long)]
        level: f64,
    },
    /// Play an automation file (docs/reference/automation.md) on every knob, its time zero at the
    /// capture arming; the same file `asperitas-cli process --automation` renders offline.
    Automation {
        /// The automation file.
        file: PathBuf,
    },
}

#[derive(Args)]
struct DeviceArg {
    /// Serial device; auto-detected (/dev/cu.usbmodem*, /dev/ttyACM*) when omitted.
    #[arg(long)]
    device: Option<PathBuf>,
}

fn main() -> ExitCode {
    match go(Cli::parse().command) {
        Ok(o) => ExitCode::from(o.code()),
        Err(e) => {
            eprintln!("asperitas-rig: {e}");
            ExitCode::from(e.outcome().code())
        }
    }
}

/// The most any time flag accepts (24 h). `Duration` alone takes values that overflow `Instant`
/// arithmetic, or size a sweep schedule past what memory holds.
const MAX_SECONDS: f64 = 86_400.0;

fn seconds(name: &str, s: f64) -> Result<Duration, ControlError> {
    let bad = |why: String| ControlError::Usage(format!("invalid {name}: {why}"));
    let duration = Duration::try_from_secs_f64(s).map_err(|e| bad(e.to_string()))?;
    if s > MAX_SECONDS {
        return Err(bad(format!("{s:e} s is over the {MAX_SECONDS} s limit")));
    }
    Ok(duration)
}

fn candidates(explicit: &Option<PathBuf>) -> Result<Vec<PathBuf>, ControlError> {
    Ok(match explicit {
        Some(p) => vec![p.clone()],
        None => list_candidates(Path::new("/dev"))?,
    })
}

fn open(path: &Path) -> Result<Box<dyn SerialPort>, ControlError> {
    open_with_timeout(path, Duration::from_millis(100))
}

fn open_with_timeout(path: &Path, timeout: Duration) -> Result<Box<dyn SerialPort>, ControlError> {
    // CDC ignores baud/framing; the short timeout lets deadlines fire on an idle port.
    serialport::new(path.to_string_lossy(), 115_200)
        .timeout(timeout)
        .open()
        .map_err(|e| ControlError::NoDevice(format!("cannot open {}: {e}", path.display())))
}

fn pick(device: &DeviceArg) -> Result<PathBuf, ControlError> {
    let list = if device.device.is_some() {
        Vec::new()
    } else {
        candidates(&None)?
    };
    pick_device(device.device.clone(), list).map_err(|e| ControlError::NoDevice(e.to_string()))
}

fn parse_sweep(s: &str) -> Result<(f64, f64), ControlError> {
    let bad = || ControlError::Usage(format!("--sweep wants FROM:TO levels, got {s:?}"));
    let (a, b) = s.split_once(':').ok_or_else(bad)?;
    Ok((a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?))
}

/// Open the console for a session. After a probe reset the node vanishes and comes back, possibly
/// under another number, so keep looking until it opens or `wait` runs out.
fn attach(
    device: &DeviceArg,
    wait: Duration,
    timeout: Duration,
) -> Result<Box<dyn SerialPort>, ControlError> {
    let give_up = Instant::now() + wait;
    loop {
        let attempt = pick(device).and_then(|p| open_with_timeout(&p, timeout));
        match attempt {
            Ok(port) => return Ok(port),
            Err(e) if Instant::now() >= give_up => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// `name=value` of a resonator parameter as the `(knob, wire value)` that sets it.
fn parse_set(s: &str) -> Result<(u8, u16), ControlError> {
    let bad = || ControlError::Usage(format!("--set wants name=value, got {s:?}"));
    let (name, value) = s.split_once('=').ok_or_else(bad)?;
    let value: f64 = value.parse().map_err(|_| bad())?;
    resolve_knob(name, Some(FX_RESONATOR))?;
    let (id, level) = real_to_level(name, value, Some(FX_RESONATOR))?;
    Ok((id, level_to_wire(level)?))
}

fn parse_preset_save(s: &str) -> Result<(u8, Duration), ControlError> {
    let bad = || ControlError::Usage(format!("--preset-save wants SLOT@SECONDS, got {s:?}"));
    let (slot, at) = s.split_once('@').ok_or_else(bad)?;
    let at: f64 = at.parse().map_err(|_| bad())?;
    Ok((
        slot.parse().map_err(|_| bad())?,
        seconds("--preset-save", at)?,
    ))
}

fn session_motion(m: MotionArg) -> Result<Motion, ControlError> {
    Ok(match m {
        MotionArg::Sweep {
            from,
            to,
            duration,
            start_after_arm,
        } => Motion::Sweep {
            from,
            to,
            duration: seconds("--duration", duration)?,
            start_after_arm: seconds("--start-after-arm", start_after_arm)?,
        },
        MotionArg::Soak {
            no_snaps,
            snap_level,
        } => Motion::Soak {
            snaps: if no_snaps {
                Vec::new()
            } else {
                DEFAULT_SNAPS.to_vec()
            },
            snap_level,
        },
        MotionArg::Hold { level } => Motion::Hold { level },
        MotionArg::Automation { file } => Motion::Automation {
            text: std::fs::read_to_string(&file).map_err(|e| {
                ControlError::Usage(format!(
                    "cannot read automation file {}: {e}",
                    file.display()
                ))
            })?,
        },
    })
}

fn go(command: Command) -> Result<Outcome, ControlError> {
    const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
    match command {
        Command::Capture {
            device,
            duration,
            out,
            max_drops,
        } => {
            let duration = seconds("--duration", duration)?;
            let port = open(&pick(&device)?)?;
            let policy = Policy {
                max_device_dropped: max_drops,
            };
            let reader = Deadline::new(port, Instant::now() + duration);
            Ok(run(reader, &policy, &out, &mut std::io::stdout())?)
        }
        Command::Query { device } => {
            let mut link = Link::new(open(&pick(&device)?)?, REPLY_TIMEOUT);
            println!("{}", query(&mut link)?);
            if link.bad_frames() > 0 {
                eprintln!(
                    "asperitas-rig: warning: {} bad frame(s) while waiting for replies",
                    link.bad_frames()
                );
            }
            Ok(Outcome::Pass)
        }
        Command::Restart {
            device,
            reenumerate_timeout,
        } => {
            let reenumerate_timeout = seconds("--reenumerate-timeout", reenumerate_timeout)?;
            let link = Link::new(open(&pick(&device)?)?, REPLY_TIMEOUT);
            let explicit = device.device.clone();
            let r = restart(
                link,
                || {
                    let all =
                        candidates(&explicit).map_err(|e| std::io::Error::other(e.to_string()))?;
                    Ok(all.into_iter().filter(|p| p.exists()).collect())
                },
                |p| open(p).map_err(|e| std::io::Error::other(e.to_string())),
                std::thread::sleep,
                RestartOpts {
                    reenumerate_timeout,
                    poll: Duration::from_millis(100),
                },
            )?;
            println!(
                "restarted device={} {} boot_record={}",
                r.path.display(),
                r.identity,
                r.boot_record
            );
            Ok(Outcome::Pass)
        }
        Command::Override {
            device,
            knob,
            value,
            real,
            sweep,
            duration,
            out,
            max_drops,
        } => {
            let (knob, from, to) = match (real, value, sweep) {
                (Some(r), None, None) => {
                    let (id, level) = real_to_level(&knob, r, None)?;
                    (id, level, level)
                }
                (None, Some(v), None) => (resolve_knob(&knob, None)?, v, v),
                (None, None, Some(s)) => {
                    let (a, b) = parse_sweep(&s)?;
                    (resolve_knob(&knob, None)?, a, b)
                }
                _ => unreachable!("clap enforces exactly one of --value, --real and --sweep"),
            };
            let plan = OverridePlan {
                knob,
                from,
                to,
                duration: seconds("--duration", duration)?,
            };
            // Reject bad levels before touching the port.
            schedule(plan.from, plan.to, plan.duration)?;
            let port = open(&pick(&device)?)?;
            let writer = port
                .try_clone()
                .map_err(|e| ControlError::NoDevice(format!("cannot clone port: {e}")))?;
            let policy = Policy {
                max_device_dropped: max_drops,
            };
            run_override(port, writer, &plan, &policy, &out, &mut std::io::stdout())
        }
        Command::Preset { action } => {
            // Both replies wait on flash: an erase is tens of milliseconds, well inside this.
            let report = match action {
                PresetArg::Save { device, slot, set } => {
                    let sets = set
                        .iter()
                        .map(|s| parse_set(s))
                        .collect::<Result<Vec<_>, _>>()?;
                    let mut link = Link::new(open(&pick(&device)?)?, REPLY_TIMEOUT);
                    link.preset_save(slot, &sets)?
                }
                PresetArg::Show { device, slot } => {
                    Link::new(open(&pick(&device)?)?, REPLY_TIMEOUT).preset_show(slot)?
                }
            };
            println!("{}", format_preset(&report));
            Ok(Outcome::Pass)
        }
        Command::Session {
            device,
            out,
            fx_f,
            fx_v,
            knob,
            max_seconds,
            probe_reset: reset,
            chip_description,
            preset_save,
            motion,
        } => {
            let knob = knob.map(|k| resolve_knob(&k, Some(fx_f))).transpose()?;
            if let Some(k) = knob {
                check_knob_for_stage(fx_f, k)?;
            }
            let plan = SessionPlan {
                fx_f,
                fx_v,
                knob,
                motion: session_motion(motion)?,
                preset_save: preset_save.as_deref().map(parse_preset_save).transpose()?,
            };
            // Reject bad levels and lengths before touching the board.
            plan.timeline()?;
            let opts = SessionOpts::bench(seconds("--max-seconds", max_seconds)?);
            // The schedule runs between reads, so the read timeout is its jitter.
            let poll = Duration::from_millis(10);
            let port = if reset {
                let before = pick(&device).ok();
                probe_reset(&chip_description)?;
                println!("probe reset done");
                // Wait for the old node to go (a fast reboot may beat the poll) before attaching.
                if let Some(old) = before {
                    let gone = Instant::now() + Duration::from_secs(6);
                    while old.exists() && Instant::now() < gone {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                attach(&device, Duration::from_secs(15), poll)?
            } else {
                attach(&device, Duration::ZERO, poll)?
            };
            let mut run = run_session(port, &plan, &opts);
            let written = write_session(&out, &plan, &run);
            println!("{}", run.summary());
            match &written {
                Ok(true) => {}
                Ok(false) => println!("no artifact written (empty raw stream)"),
                Err(e) => eprintln!("cannot write session artifact: {e}"),
            }
            if let Some(e) = session_error(run.error.take(), written) {
                return Err(e);
            }
            let outcome = run.outcome();
            if outcome != Outcome::Pass {
                println!("session acks incomplete or device rejected a command");
            }
            Ok(outcome)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    const BASE: [&str; 9] = [
        "asperitas-rig",
        "session",
        "--out",
        "run.zst",
        "--fx-f",
        "1",
        "--max-seconds",
        "30",
        "soak",
    ];

    #[test]
    fn session_takes_an_automation_file_as_its_motion() {
        let mut args = BASE.to_vec();
        args.pop();
        args.extend(["automation", "knobs.txt"]);
        let Command::Session { motion, knob, .. } = Cli::try_parse_from(args).unwrap().command
        else {
            panic!("not a session");
        };
        assert_eq!(knob, None);
        assert!(
            matches!(motion, MotionArg::Automation { file } if file.as_path() == Path::new("knobs.txt"))
        );
        // An automation file is a required argument.
        assert!(
            Cli::try_parse_from(BASE.map(|a| if a == "soak" { "automation" } else { a })).is_err()
        );
    }

    #[test]
    fn session_and_override_take_a_parameter_name_for_the_knob() {
        let mut args = BASE.to_vec();
        args.pop();
        args.extend(["--knob", "damping", "hold", "--level", "0.5"]);
        let Command::Session { knob, .. } = Cli::try_parse_from(args).unwrap().command else {
            panic!("not a session");
        };
        assert_eq!(knob.as_deref(), Some("damping"));
        let ok = Cli::try_parse_from([
            "asperitas-rig",
            "override",
            "--knob",
            "root_hz",
            "--real",
            "220",
            "--duration",
            "5",
            "--out",
            "o.txt",
        ]);
        assert!(ok.is_ok());
        // --real is a hold, so it cannot sweep or carry a level as well.
        for extra in [["--sweep", "0:1"], ["--value", "0.5"]] {
            let mut a = vec![
                "asperitas-rig",
                "override",
                "--knob",
                "root_hz",
                "--real",
                "220",
                "--duration",
                "5",
                "--out",
                "o.txt",
            ];
            a.extend(extra);
            assert!(Cli::try_parse_from(a).is_err(), "{extra:?}");
        }
    }

    #[test]
    fn every_time_flag_refuses_a_value_over_the_limit() {
        // `--device /nonexistent` keeps a missing check off any real board: it fails as `NoDevice`.
        const SESSION: &str = "session --device /nonexistent --out x --fx-f 1 --knob 0";
        let cases = [
            (
                "--duration",
                "capture --device /nonexistent --out x --duration 1e19".to_string(),
            ),
            (
                "--duration",
                "override --device /nonexistent --out x --knob 0 --value 0.5 --duration 1e19"
                    .to_string(),
            ),
            (
                "--reenumerate-timeout",
                "restart --device /nonexistent --reenumerate-timeout 1e19".to_string(),
            ),
            (
                "--duration",
                format!("{SESSION} --max-seconds 30 sweep --from 0 --to 1 --duration 1e19"),
            ),
            (
                "--start-after-arm",
                format!(
                    "{SESSION} --max-seconds 30 sweep --from 0 --to 1 --duration 1 \
                     --start-after-arm 1e19"
                ),
            ),
            (
                "--max-seconds",
                format!("{SESSION} --max-seconds 1e19 hold --level 0.5"),
            ),
            (
                "--preset-save",
                format!("{SESSION} --max-seconds 30 --preset-save 0@1e19 hold --level 0.5"),
            ),
        ];
        for (flag, line) in cases {
            let args = std::iter::once("asperitas-rig").chain(line.split_whitespace());
            let result = go(Cli::try_parse_from(args).unwrap().command);
            let Err(ControlError::Usage(message)) = result else {
                panic!("{line}: not a usage error");
            };
            let want = format!("invalid {flag}: 1e19 s is over the 86400 s limit");
            assert_eq!(message, want, "{line}");
        }
        assert!(seconds("--duration", MAX_SECONDS).is_ok());
    }
}
