//! `review`: render a manifest of cases and write one self-contained HTML page for listening
//! away from the bench. The manifest format and the pass/fail rules are in
//! `docs/reference/review.md`.
//!
//! Each case is rendered through [`crate::process::run_process`], so the page hears exactly what
//! `process` writes. The only analysis reused is `asperitas_measure::param_step`; peak level and
//! clipping are computed here because `asperitas-measure` has no check for an offline f32 render
//! (its discontinuity metrics need a loopback capture and its alignment).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use asperitas_measure::param_step::detect_param_steps_windowed;
use base64::Engine as _;
use flacenc::component::BitRepr as _;
use flacenc::error::Verify as _;
use rustfft::num_complex::Complex;
use rustfft::FftPlanner;
use serde::Deserialize;

use crate::analyze::{analyze, peaks_report, plot_png};
use crate::automation::Automation;
use crate::pedal_drone::{pitch_class, source_name, Press};
use crate::process::{parse_resonator_controls, run_process, ProcessArgs};
use crate::wav_io;
use asperitas_dsp::asperitas::BLOCK_FRAMES;
use asperitas_dsp::processor::Frame;
use asperitas_dsp::resonator_controls::ResonatorControls;

/// Sample rate every clip must have; the effect and the device run at this rate.
const REQUIRED_RATE: u32 = 48_000;
/// A sample at or above this magnitude counts as clipped.
const CLIP_LEVEL: f32 = 0.999;
/// Page size limit: the artifact page limit is 16 MB, this leaves room for the markup.
const MAX_PAGE_BYTES: usize = 14 * 1024 * 1024;
/// Longest silence a case may append to its clip.
const MAX_TAIL_S: f64 = 30.0;
/// Limit of the pad click check: the largest second difference of the pad over its 99th
/// percentile. Clean renders measure 2 to 3.5, and most cuts mid-cycle 10 and up.
const MAX_PAD_CORNER: f32 = 5.0;
/// Limit of the echo click check: the largest second difference of what was added to the clip, over
/// that of the clip. Clean renders measure up to 0.11, and echoes cut dead 0.05 to 1.85.
const MAX_ECHO_CORNER: f32 = 0.15;
const FFT_SIZE: usize = 1024;
const SPECTROGRAM_ROWS: usize = 256;
const MAX_COLUMNS: usize = 1000;

/// Arguments for the review subcommand.
pub struct ReviewArgs {
    pub manifest_path: String,
    pub output_path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default)]
    case: Vec<Case>,
    /// `"float32"` (default) embeds each render exactly as `process` writes it; `"pcm16"`
    /// embeds it as 16-bit PCM to halve its size; `"flac"` embeds the same 16-bit samples as FLAC,
    /// for renders and references. The checks always run on the float render.
    output_format: Option<String>,
    /// Plain text at the end of the page: credit for the clips on it.
    attribution: Option<String>,
    #[serde(default)]
    response: Vec<Response>,
}

/// An impulse and frequency response of the resonator at one setting, as `analyze` draws it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    name: String,
    /// `key=value` resonator settings, as `process --params`.
    #[serde(default)]
    params: Vec<String>,
    /// Impulse length in seconds; the root T60 when absent.
    length_s: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    clip: String,
    /// `"asperitas"` (default), `"resonator"`, `"pedal-drone"`, `"echo"` or `"drone-echo"`, as
    /// `process --processor`.
    processor: Option<String>,
    /// Automation file. At most one of `automation`, `script` and `params` may be set.
    automation: Option<String>,
    /// The text of an automation file.
    script: Option<String>,
    /// `key=value` knob settings, as `process --params`.
    #[serde(default)]
    params: Vec<String>,
    /// `"dry"` (the input clip) or the path of a WAV, such as a previous render.
    reference: Option<String>,
    /// Draw the resonator stage's trace (follower, walk, confidence, estimate, effective root)
    /// under the case; `processor = "resonator"` only.
    #[serde(default)]
    trace: bool,
    /// Seconds of silence appended to the clip, so that what outlasts it is heard.
    #[serde(default)]
    tail_s: f64,
    /// Plain text under the heading: what was played, what to listen for.
    note: Option<String>,
}

/// How the page embeds a render; see `Manifest::output_format`.
#[derive(Clone, Copy)]
enum Encoding {
    Float32,
    Pcm16,
    Flac,
}

struct Check {
    name: &'static str,
    value: String,
    pass: bool,
}

/// Run the review command: build the page and write it to `output_path`.
pub fn run_review(args: &ReviewArgs) -> Result<(), String> {
    let page = build_page(Path::new(&args.manifest_path))?;
    std::fs::write(&args.output_path, &page)
        .map_err(|e| format!("cannot write '{}': {e}", args.output_path))?;
    println!("wrote {} ({} bytes)", args.output_path, page.len());
    Ok(())
}

/// Render every case in the manifest and return the page. Paths in the manifest resolve
/// relative to the manifest's directory.
pub fn build_page(manifest_path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(manifest_path)
        .map_err(|e| format!("cannot read manifest '{}': {e}", manifest_path.display()))?;
    let manifest: Manifest = toml::from_str(&text)
        .map_err(|e| format!("bad manifest '{}': {e}", manifest_path.display()))?;
    if manifest.case.is_empty() {
        return Err(format!(
            "manifest '{}' has no [[case]] entries",
            manifest_path.display()
        ));
    }
    let base = manifest_path.parent().unwrap_or(Path::new("."));
    for (i, case) in manifest.case.iter().enumerate() {
        if case.name.trim().is_empty() {
            return Err(format!("case {}: name is empty", i + 1));
        }
        if manifest.case[..i].iter().any(|c| c.name == case.name) {
            return Err(format!("case '{}': name appears twice", case.name));
        }
    }

    let encoding = match manifest.output_format.as_deref() {
        None | Some("float32") => Encoding::Float32,
        Some("pcm16") => Encoding::Pcm16,
        Some("flac") => Encoding::Flac,
        Some(other) => {
            return Err(format!(
                "output_format '{other}' is not one of \"float32\", \"pcm16\", \"flac\""
            ))
        }
    };
    for (i, r) in manifest.response.iter().enumerate() {
        if r.name.trim().is_empty() {
            return Err(format!("response {}: name is empty", i + 1));
        }
        if manifest.response[..i].iter().any(|o| o.name == r.name) {
            return Err(format!("response '{}': name appears twice", r.name));
        }
    }

    let tmp = tempfile::tempdir().map_err(|e| format!("cannot create temp dir: {e}"))?;
    let mut rendered = Vec::new();
    for (i, case) in manifest.case.iter().enumerate() {
        rendered.push(render_case(case, base, tmp.path(), i, encoding)?);
    }

    let mut responses = Vec::new();
    for r in &manifest.response {
        responses.push(render_response(r)?);
    }

    let page = page_html(&rendered, &responses, manifest.attribution.as_deref());
    if page.len() > MAX_PAGE_BYTES {
        return Err(format!(
            "page is {} bytes, over the {MAX_PAGE_BYTES} byte limit for an artifact page; \
             use shorter clips, fewer cases or output_format = \"flac\"",
            page.len()
        ));
    }
    Ok(page)
}

/// A response as the page shows it.
struct RenderedResponse {
    name: String,
    params: String,
    png: Vec<u8>,
    peaks: String,
}

fn render_response(r: &Response) -> Result<RenderedResponse, String> {
    let name = &r.name;
    let controls =
        parse_resonator_controls(&r.params).map_err(|e| format!("response '{name}': {e}"))?;
    let a = analyze(REQUIRED_RATE as f32, &controls.params(), r.length_s)
        .map_err(|e| format!("response '{name}': {e}"))?;
    Ok(RenderedResponse {
        name: name.clone(),
        params: if r.params.is_empty() {
            "defaults (every knob at its default)".to_string()
        } else {
            r.params.join(" ")
        },
        png: plot_png(&a).map_err(|e| format!("response '{name}': {e}"))?,
        peaks: peaks_report(&a),
    })
}

struct Rendered {
    name: String,
    note: Option<String>,
    settings: String,
    /// The pedal presses, for the pedal drone alone or with the echo.
    presses: Vec<Press>,
    output: Media,
    reference: Option<(String, Media)>,
    /// The trace plot as PNG, for cases with `trace = true`.
    trace_png: Option<Vec<u8>>,
    checks: Vec<Check>,
}

impl Rendered {
    fn failed(&self) -> bool {
        self.checks.iter().any(|c| !c.pass)
    }
}

/// A clip as the page shows it: the embedded file, and its two plots.
struct Media {
    bytes: Vec<u8>,
    mime: &'static str,
    waveform: String,
    spectrogram_png: Vec<u8>,
    seconds: f64,
}

fn resolve(base: &Path, path: &str) -> PathBuf {
    base.join(path)
}

fn path_str(p: &Path) -> Result<&str, String> {
    p.to_str()
        .ok_or_else(|| format!("path '{}' is not valid UTF-8", p.display()))
}

/// Read a 48 kHz clip, naming the case and field on failure.
fn read_clip(case: &str, field: &str, path: &Path) -> Result<Vec<Frame>, String> {
    let p = path_str(path)?;
    if !path.is_file() {
        return Err(format!(
            "case '{case}': {field} '{}' does not exist",
            path.display()
        ));
    }
    let (spec, frames) = wav_io::read_wav(p).map_err(|e| format!("case '{case}': {field}: {e}"))?;
    if spec.sample_rate != REQUIRED_RATE {
        return Err(format!(
            "case '{case}': {field} '{}' is {} Hz, expected {REQUIRED_RATE} Hz",
            path.display(),
            spec.sample_rate
        ));
    }
    Ok(frames)
}

fn render_case(
    case: &Case,
    base: &Path,
    tmp: &Path,
    index: usize,
    encoding: Encoding,
) -> Result<Rendered, String> {
    let name = &case.name;
    let processor = case.processor.as_deref().unwrap_or("asperitas");
    if !matches!(
        processor,
        "asperitas" | "resonator" | "pedal-drone" | "echo" | "drone-echo"
    ) {
        return Err(format!(
            "case '{name}': processor '{processor}' is not one of \"asperitas\", \"resonator\", \
             \"pedal-drone\", \"echo\", \"drone-echo\""
        ));
    }
    if case.trace && processor != "resonator" {
        return Err(format!(
            "case '{name}': trace needs processor \"resonator\", not '{processor}'"
        ));
    }
    if !(0.0..=MAX_TAIL_S).contains(&case.tail_s) {
        return Err(format!(
            "case '{name}': tail_s {} is not between 0 and {MAX_TAIL_S}",
            case.tail_s
        ));
    }
    let mut clip_path = resolve(base, &case.clip);
    let mut dry = read_clip(name, "clip", &clip_path)?;
    if case.tail_s > 0.0 {
        let tail = (case.tail_s * f64::from(REQUIRED_RATE)).round() as usize;
        dry.resize(dry.len() + tail, [0.0; 2]);
        clip_path = tmp.join(format!("case-{index}-clip.wav"));
        wav_io::write_wav(path_str(&clip_path)?, REQUIRED_RATE, &dry)?;
    }

    let knob_sources = [
        case.automation.is_some(),
        case.script.is_some(),
        !case.params.is_empty(),
    ];
    if knob_sources.iter().filter(|set| **set).count() > 1 {
        return Err(format!(
            "case '{name}': automation, script and params all set knobs; use one"
        ));
    }
    let automation_path = match (&case.automation, &case.script) {
        (Some(a), _) => {
            let p = resolve(base, a);
            if !p.is_file() {
                return Err(format!(
                    "case '{name}': automation '{}' does not exist",
                    p.display()
                ));
            }
            Some(p)
        }
        (None, Some(script)) => {
            let p = tmp.join(format!("case-{index}-script.txt"));
            std::fs::write(&p, script)
                .map_err(|e| format!("case '{name}': cannot write script: {e}"))?;
            Some(p)
        }
        (None, None) => None,
    };
    let automation_text = match &automation_path {
        Some(p) => Some(
            std::fs::read_to_string(p)
                .map_err(|e| format!("case '{name}': cannot read automation: {e}"))?,
        ),
        None => None,
    };
    let automation = automation_path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());

    let out_path = tmp.join(format!("case-{index}.wav"));
    let presses = run_process(&ProcessArgs {
        input_path: path_str(&clip_path)?.to_string(),
        output_path: path_str(&out_path)?.to_string(),
        processor_name: processor.to_string(),
        params: case.params.clone(),
        automation: automation.clone(),
    })
    .map_err(|e| format!("case '{name}': {e}"))?;

    let trace_png = if case.trace {
        let run = crate::trace::trace_clip(&crate::trace::TraceArgs {
            input: path_str(&clip_path)?.to_string(),
            output_prefix: String::new(),
            params: case.params.clone(),
            automation,
        })
        .map_err(|e| format!("case '{name}': trace: {e}"))?;
        Some(crate::trace::plot_png(&run).map_err(|e| format!("case '{name}': trace: {e}"))?)
    } else {
        None
    };

    let (_, out) = wav_io::read_wav(path_str(&out_path)?)?;
    let output = match encoding {
        Encoding::Float32 => file_media(name, &out_path, &out)?,
        Encoding::Pcm16 => media(pcm16_wav(&out), "audio/wav", &out)?,
        Encoding::Flac => media(flac(&out)?, "audio/flac", &out)?,
    };

    let mut checks = level_checks(&out);
    checks.push(match processor {
        "pedal-drone" => pad_clicks(&out, &dry),
        "echo" | "drone-echo" => echo_clicks(&out, &dry),
        _ => {
            let step_frames = match &automation_text {
                Some(text) if processor == "resonator" => {
                    Automation::<ResonatorControls>::parse_for(text, REQUIRED_RATE)
                        .map_err(|e| format!("case '{name}': {e}"))?
                        .step_frames()
                }
                Some(text) => Automation::parse(text, REQUIRED_RATE)
                    .map_err(|e| format!("case '{name}': {e}"))?
                    .step_frames(),
                None => Vec::new(),
            };
            parameter_steps(&left(&out), &left(&dry), &step_frames)
        }
    });

    let reference = match case.reference.as_deref() {
        None => None,
        Some(r) => {
            let (label, path, frames) = if r == "dry" {
                ("dry (input clip)".to_string(), clip_path, dry)
            } else {
                let path = resolve(base, r);
                let frames = read_clip(name, "reference", &path)?;
                (format!("reference {r}"), path, frames)
            };
            let m = match encoding {
                Encoding::Flac => media(flac(&frames)?, "audio/flac", &frames)?,
                Encoding::Float32 | Encoding::Pcm16 => file_media(name, &path, &frames)?,
            };
            Some((label, m))
        }
    };

    let settings = match (&automation_text, &case.automation) {
        (Some(text), Some(path)) => format!("automation {path}:\n{text}"),
        (Some(text), None) => format!("script:\n{text}"),
        (None, _) if case.params.is_empty() => "defaults (every knob at its default)".to_string(),
        (None, _) => format!("params: {}", case.params.join(" ")),
    };

    Ok(Rendered {
        name: name.clone(),
        note: case.note.clone(),
        settings,
        presses,
        output,
        reference,
        trace_png,
        checks,
    })
}

fn left(frames: &[Frame]) -> Vec<f32> {
    frames.iter().map(|f| f[0]).collect()
}

fn level_checks(out: &[Frame]) -> Vec<Check> {
    let samples = || out.iter().flatten();
    let peak = samples().fold(0.0f32, |p, s| p.max(s.abs()));
    let clipped = samples().filter(|s| s.abs() >= CLIP_LEVEL).count();
    let peak_db = if peak > 0.0 {
        format!("{:.1} dBFS", 20.0 * f64::from(peak).log10())
    } else {
        "silence".to_string()
    };
    vec![
        Check {
            name: "peak level",
            value: peak_db,
            pass: true,
        },
        Check {
            name: "clipping",
            value: format!("{clipped} sample(s) at or above {CLIP_LEVEL} full scale"),
            pass: clipped == 0,
        },
    ]
}

/// Look for a jump in the pad alone, the output minus the dry clip. A jump is one second
/// difference far above the rest, whatever the pad's pitch and level, where a level detector needs
/// a window longer than a cycle of the root and then sees the swell as a step. A cut that happens to
/// fall near a zero crossing passes.
fn pad_clicks(out: &[Frame], dry: &[Frame]) -> Check {
    // (ratio, frame) of the sharpest corner over both channels.
    let mut worst: Option<(f32, usize)> = None;
    for channel in 0..2 {
        let pad: Vec<f32> = out
            .iter()
            .zip(dry)
            .map(|(o, d)| o[channel] - d[channel])
            .collect();
        let bends: Vec<(f32, usize)> = pad
            .windows(3)
            .enumerate()
            .filter(|(_, w)| w.iter().any(|v| *v != 0.0))
            .map(|(n, w)| ((w[0] - 2.0 * w[1] + w[2]).abs(), n + 1))
            .collect();
        let mut sizes: Vec<f32> = bends.iter().map(|b| b.0).collect();
        sizes.sort_by(f32::total_cmp);
        let Some(&typical) = sizes.get(sizes.len() * 99 / 100) else {
            continue;
        };
        for (size, n) in bends {
            let ratio = size / typical;
            if worst.is_none_or(|(w, _)| ratio > w) {
                worst = Some((ratio, n));
            }
        }
    }
    let (value, pass) = match worst {
        None => ("no pad".to_string(), true),
        Some((ratio, n)) => (
            format!(
                "sharpest corner of the pad is {ratio:.1} times its 99th percentile, limit \
                 {MAX_PAD_CORNER}; at {:.3} s",
                n as f64 / f64::from(REQUIRED_RATE)
            ),
            ratio <= MAX_PAD_CORNER,
        ),
    };
    Check {
        name: "pad clicks",
        value,
        pass,
    }
}

/// Look for a jump in what the echo added, the output minus the dry clip. Echoes are copies of the
/// clip, low-passed and lower in level, so their corners stay well below the clip's own, and a
/// reversed attack is no jump. A cut of quiet echoes under a bright clip passes.
fn echo_clicks(out: &[Frame], dry: &[Frame]) -> Check {
    let added: Vec<Frame> = out
        .iter()
        .zip(dry)
        .map(|(o, d)| [o[0] - d[0], o[1] - d[1]])
        .collect();
    let (corner, at) = sharpest_corner(&added);
    let (dry_corner, _) = sharpest_corner(dry);
    let (value, pass) = if corner == 0.0 {
        ("no echoes".to_string(), true)
    } else if dry_corner == 0.0 {
        ("sound added to a silent clip".to_string(), false)
    } else {
        let ratio = corner / dry_corner;
        (
            format!(
                "sharpest corner of the echoes is {ratio:.3} times that of the input clip, limit \
                 {MAX_ECHO_CORNER}; at {:.3} s",
                at as f64 / f64::from(REQUIRED_RATE)
            ),
            ratio <= MAX_ECHO_CORNER,
        )
    };
    Check {
        name: "echo clicks",
        value,
        pass,
    }
}

/// The largest second difference over both channels, and its frame.
fn sharpest_corner(frames: &[Frame]) -> (f32, usize) {
    let mut worst = (0.0, 0);
    for (n, w) in frames.windows(3).enumerate() {
        for ((a, b), c) in w[0].iter().zip(&w[1]).zip(&w[2]) {
            let size = (a - 2.0 * b + c).abs();
            if size > worst.0 {
                worst = (size, n + 1);
            }
        }
    }
    worst
}

/// Detector events at scripted steps are expected, so they are not counted against the render. The
/// detector measures level only, so an event is excused by its time alone: it cannot say which
/// parameter moved.
fn parameter_steps(left: &[f32], dry: &[f32], step_frames: &[u64]) -> Check {
    let window = asperitas_measure::thresholds::PARAM_STEP_MUSIC_WINDOW_SAMPLES;
    let steps = detect_param_steps_windowed(left, window);
    let dry_steps = detect_param_steps_windowed(dry, window).count;
    // Attacks in the material flag the detector too, so a step the input already has is not the
    // render's doing. A step lands at the next block start, and the detector reports it at its
    // largest level change, within a few hops of it either way, hence the window. Positions
    // are capped, so the excused count is matched events and the rest of `count` stays unexpected.
    let block = asperitas_measure::thresholds::PARAM_STEP_BLOCK_SAMPLES as u64;
    let early = 2 * block;
    let late = BLOCK_FRAMES as u64
        + (asperitas_measure::thresholds::PARAM_STEP_MERGE_BLOCKS as u64 + 1) * block;
    let at_step = steps
        .positions
        .iter()
        .filter(|&&p| {
            let p = p as u64;
            step_frames.iter().any(|&f| p + early >= f && p <= f + late)
        })
        .count();
    let unexpected = steps.count - at_step;
    let steps_pass = unexpected <= dry_steps;
    let positions: Vec<String> = steps
        .positions
        .iter()
        .take(8)
        .map(|p| format!("{:.3} s", *p as f64 / f64::from(REQUIRED_RATE)))
        .collect();
    let steps_value = format!(
        "{} event(s) ({at_step} at scripted steps), largest {:.1} dB; input clip has {dry_steps}{}",
        steps.count,
        steps.max_step_db,
        if positions.is_empty() {
            String::new()
        } else {
            format!("; at {}", positions.join(", "))
        }
    );

    Check {
        name: "parameter steps",
        value: steps_value,
        pass: steps_pass,
    }
}

/// Interleaved 16-bit samples, rounded and clamped.
fn pcm16(frames: &[Frame]) -> Vec<i16> {
    frames
        .iter()
        .flatten()
        .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
        .collect()
}

/// A stereo FLAC file at the review rate, holding exactly the samples of [`pcm16`].
fn flac(frames: &[Frame]) -> Result<Vec<u8>, String> {
    let samples: Vec<i32> = pcm16(frames).into_iter().map(i32::from).collect();
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|(_, e)| format!("flac config: {e}"))?;
    let source = flacenc::source::MemSource::from_samples(&samples, 2, 16, REQUIRED_RATE as usize);
    let mut stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| format!("flac encode: {e}"))?;
    // flacenc counts the short last block in the minimum block size, which the format excludes.
    // iOS takes the unequal pair for a variable block size stream and fails to decode it.
    stream
        .stream_info_mut()
        .set_block_sizes(config.block_size, config.block_size)
        .map_err(|e| format!("flac block size: {e}"))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|e| format!("flac write: {e}"))?;
    Ok(sink.as_slice().to_vec())
}

/// A stereo 16-bit PCM WAV at the review rate, holding the samples of [`pcm16`].
fn pcm16_wav(frames: &[Frame]) -> Vec<u8> {
    let data_len = (frames.len() * 4) as u32;
    let mut w = Vec::with_capacity(44 + data_len as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&REQUIRED_RATE.to_le_bytes());
    w.extend_from_slice(&(REQUIRED_RATE * 4).to_le_bytes());
    w.extend_from_slice(&4u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    for s in pcm16(frames) {
        w.extend_from_slice(&s.to_le_bytes());
    }
    w
}

/// The plots show the left channel.
fn media(bytes: Vec<u8>, mime: &'static str, frames: &[Frame]) -> Result<Media, String> {
    let mono = left(frames);
    Ok(Media {
        bytes,
        mime,
        waveform: waveform_svg(&mono),
        spectrogram_png: spectrogram_png(&mono)?,
        seconds: mono.len() as f64 / f64::from(REQUIRED_RATE),
    })
}

/// A WAV file embedded as it is.
fn file_media(case: &str, path: &Path, frames: &[Frame]) -> Result<Media, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("case '{case}': {e}"))?;
    media(bytes, "audio/wav", frames)
}

/// Min/max envelope, one vertical stroke per pixel column.
fn waveform_svg(samples: &[f32]) -> String {
    const W: usize = MAX_COLUMNS;
    const H: f32 = 120.0;
    let mut d = String::new();
    if !samples.is_empty() {
        let cols = W.min(samples.len());
        for c in 0..cols {
            let lo = c * samples.len() / cols;
            let hi = ((c + 1) * samples.len() / cols).max(lo + 1);
            let (mn, mx) = samples[lo..hi]
                .iter()
                .fold((f32::MAX, f32::MIN), |(a, b), &s| (a.min(s), b.max(s)));
            let y = |v: f32| H / 2.0 - v.clamp(-1.0, 1.0) * (H / 2.0 - 1.0);
            let x = c as f32 * W as f32 / cols as f32;
            let _ = write!(d, "M{x:.1} {:.1}V{:.1}", y(mx), y(mn).max(y(mx) + 0.5));
        }
    }
    format!(
        "<svg viewBox=\"0 0 {W} {H}\" preserveAspectRatio=\"none\" role=\"img\" \
         aria-label=\"waveform\"><line x1=\"0\" x2=\"{W}\" y1=\"{m}\" y2=\"{m}\" class=\"mid\"/>\
         <path d=\"{d}\" class=\"wave\"/></svg>",
        H = H as u32,
        m = H / 2.0
    )
}

/// Hann-windowed log-magnitude spectrogram, 0 dBFS at the top of the scale and -100 dB at the
/// bottom, low frequencies at the bottom of the image.
fn spectrogram_png(samples: &[f32]) -> Result<Vec<u8>, String> {
    let hop = (samples.len() / MAX_COLUMNS).max(256);
    let cols = (samples.len().saturating_sub(FFT_SIZE) / hop + 1).max(1);
    let window: Vec<f32> = (0..FFT_SIZE)
        .map(|n| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * n as f32 / FFT_SIZE as f32).cos())
        .collect();
    let fft = FftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
    // A full-scale sine reads N/4 in a Hann-windowed bin.
    let norm = FFT_SIZE as f32 / 4.0;
    let pool = (FFT_SIZE / 2) / SPECTROGRAM_ROWS;

    let mut pixels = vec![0u8; cols * SPECTROGRAM_ROWS * 3];
    let mut buf = vec![Complex::new(0.0f32, 0.0); FFT_SIZE];
    for c in 0..cols {
        let start = c * hop;
        for (n, slot) in buf.iter_mut().enumerate() {
            let s = samples.get(start + n).copied().unwrap_or(0.0);
            *slot = Complex::new(s * window[n], 0.0);
        }
        fft.process(&mut buf);
        for row in 0..SPECTROGRAM_ROWS {
            let mag = buf[row * pool..(row + 1) * pool]
                .iter()
                .fold(0.0f32, |m, v| m.max(v.norm()))
                / norm;
            let db = 20.0 * (mag.max(1e-9)).log10();
            let t = ((db + 100.0) / 100.0).clamp(0.0, 1.0);
            let y = SPECTROGRAM_ROWS - 1 - row;
            let px = (y * cols + c) * 3;
            pixels[px] = (255.0 * t.sqrt()) as u8;
            pixels[px + 1] = (255.0 * t * t) as u8;
            pixels[px + 2] = (255.0 * (1.0 - t).min(t * 2.0)) as u8;
        }
    }

    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, cols as u32, SPECTROGRAM_ROWS as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().map_err(|e| format!("png header: {e}"))?;
    w.write_image_data(&pixels)
        .map_err(|e| format!("png data: {e}"))?;
    w.finish().map_err(|e| format!("png finish: {e}"))?;
    Ok(out)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn media_html(id: &str, label: &str, m: &Media) -> String {
    format!(
        "<div class=\"clip\"><h3>{}</h3>\
         <audio id=\"{id}\" controls preload=\"metadata\" src=\"data:{};base64,{}\"></audio>\
         <div class=\"plot\">{}</div>\
         <img class=\"spec\" alt=\"spectrogram\" src=\"data:image/png;base64,{}\">\
         <p class=\"note\">{:.2} s. Waveform: min/max per column. Spectrogram: 0 Hz at the \
         bottom to 24 kHz at the top, 0 dBFS (bright) to -100 dBFS (black).</p></div>",
        escape(label),
        m.mime,
        b64(&m.bytes),
        m.waveform,
        b64(&m.spectrogram_png),
        m.seconds
    )
}

/// A press in the summary table: the note the pad took and where it came from, or `silent`.
fn root_label(press: &Press) -> String {
    match press.root() {
        Some(root) => format!("{} ({})", pitch_class(root.hz), source_name(root.source)),
        None => "silent".to_string(),
    }
}

fn page_html(
    cases: &[Rendered],
    responses: &[RenderedResponse],
    attribution: Option<&str>,
) -> String {
    let mut h = String::new();
    h.push_str(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>Asperitas Review</title><style>\
         :root{--bg:#fff;--fg:#1b1b1f;--mute:#62626b;--line:#d9d9e0;--card:#f6f6f9;\
         --ok:#1a7f37;--bad:#c62828;--wave:#2457c5}\
         @media (prefers-color-scheme:dark){:root:not([data-theme=\"light\"]){--bg:#15151a;\
         --fg:#e8e8ee;--mute:#9a9aa6;--line:#33333c;--card:#1d1d24;--ok:#4cc26b;--bad:#ff6b6b;\
         --wave:#7aa2ff}}\
         :root[data-theme=\"dark\"]{--bg:#15151a;--fg:#e8e8ee;--mute:#9a9aa6;--line:#33333c;\
         --card:#1d1d24;--ok:#4cc26b;--bad:#ff6b6b;--wave:#7aa2ff}\
         body{margin:0;padding:0 16px 48px;background:var(--bg);color:var(--fg);\
         font:15px/1.5 system-ui,sans-serif}\
         main{max-width:1000px;margin:0 auto}\
         h1{font-size:1.5rem;margin:24px 0 8px}h2{font-size:1.2rem;margin:0 0 8px}\
         h3{font-size:.95rem;margin:12px 0 4px;color:var(--mute)}\
         table{border-collapse:collapse;width:100%}\
         td,th{border-bottom:1px solid var(--line);padding:6px 8px;text-align:left;\
         vertical-align:top}\
         section{background:var(--card);border:1px solid var(--line);border-radius:8px;\
         padding:12px 16px;margin:16px 0}\
         .ok{color:var(--ok);font-weight:600}.bad{color:var(--bad);font-weight:700}\
         .plot svg{width:100%;height:120px;display:block;border:1px solid var(--line)}\
         .wave{stroke:var(--wave);stroke-width:1;fill:none}\
         .mid{stroke:var(--line);stroke-width:1}\
         .spec{width:100%;height:160px;display:block;border:1px solid var(--line);\
         image-rendering:auto}\
         a{color:var(--wave)}audio{width:100%}.note{color:var(--mute);font-size:.8rem;margin:4px 0}\
         .resp{width:100%;height:auto;display:block;border:1px solid var(--line)}\
         pre{white-space:pre-wrap;overflow-wrap:anywhere;margin:4px 0}\
         .ab{margin:6px 0;display:flex;flex-wrap:wrap;gap:6px;align-items:center}\
         .ab button,.ab select{font:inherit;color:var(--fg);background:var(--bg);\
         border:1px solid var(--line);border-radius:6px;padding:2px 10px}\
         .ab button[aria-pressed=\"true\"]{border-color:var(--wave);color:var(--wave);\
         font-weight:600}\
         </style></head><body><main><h1>Asperitas review</h1>",
    );
    let any_presses = cases.iter().any(|c| !c.presses.is_empty());
    h.push_str("<table><tr><th>Case</th>");
    if any_presses {
        h.push_str("<th>Detected root</th>");
    }
    h.push_str("<th>Result</th></tr>");
    for (i, c) in cases.iter().enumerate() {
        let _ = write!(
            h,
            "<tr><td><a href=\"#case-{i}\">{}</a></td>",
            escape(&c.name)
        );
        if any_presses {
            let roots: Vec<String> = c.presses.iter().map(root_label).collect();
            let _ = write!(h, "<td>{}</td>", roots.join(", "));
        }
        let _ = write!(
            h,
            "<td class=\"{}\">{}</td></tr>",
            if c.failed() { "bad" } else { "ok" },
            if c.failed() { "FAILED" } else { "passed" }
        );
    }
    h.push_str("</table>");
    if !responses.is_empty() {
        h.push_str("<section id=\"responses\"><h2>Response</h2>");
        for r in responses {
            let _ = write!(
                h,
                "<div class=\"clip\"><h3>{}</h3><pre>{}</pre>\
                 <img class=\"resp\" alt=\"impulse and frequency response\" \
                 src=\"data:image/png;base64,{}\">\
                 <p class=\"note\">Top: impulse response. Bottom: magnitude response, 20 Hz \
                 to Nyquist; left red, right blue.</p><pre>{}</pre></div>",
                escape(&r.name),
                escape(&r.params),
                b64(&r.png),
                escape(&r.peaks)
            );
        }
        h.push_str("</section>");
    }
    for (i, c) in cases.iter().enumerate() {
        let _ = write!(
            h,
            "<section id=\"case-{i}\"><h2>{} <span class=\"{}\">{}</span></h2>",
            escape(&c.name),
            if c.failed() { "bad" } else { "ok" },
            if c.failed() { "FAILED" } else { "passed" }
        );
        if let Some(note) = &c.note {
            let _ = write!(h, "<p>{}</p>", escape(note));
        }
        if !c.presses.is_empty() {
            let lines: Vec<String> = c.presses.iter().map(Press::to_string).collect();
            let _ = write!(
                h,
                "<h3>Detected root</h3><pre>{}</pre>",
                escape(&lines.join("\n"))
            );
        }
        let _ = write!(h, "<h3>Settings</h3><pre>{}</pre>", escape(&c.settings));
        h.push_str(&media_html(&format!("case-{i}-out"), "Output", &c.output));
        h.push_str(&compare_html(i, cases));
        if let Some((label, m)) = &c.reference {
            h.push_str(&media_html(&format!("case-{i}-ref"), label, m));
        }
        if let Some(png) = &c.trace_png {
            let _ = write!(
                h,
                "<h3>Trace</h3><img class=\"resp\" alt=\"resonator trace\" \
                 src=\"data:image/png;base64,{}\">\
                 <p class=\"note\">Follower (red) and walk (blue), confidence with the follow \
                 threshold, and the tracker estimate (blue) with the effective root (red), over \
                 the clip. See analyze.md.</p>",
                b64(png)
            );
        }
        h.push_str("<h3>Checks on the output</h3><table><tr><th>Check</th><th>Result</th><th>Detail</th></tr>");
        for ck in &c.checks {
            let _ = write!(
                h,
                "<tr><td>{}</td><td class=\"{}\">{}</td><td>{}</td></tr>",
                ck.name,
                if ck.pass { "ok" } else { "bad" },
                if ck.pass { "passed" } else { "FAILED" },
                escape(&ck.value)
            );
        }
        h.push_str("</table></section>");
    }
    if let Some(text) = attribution {
        let _ = write!(
            h,
            "<section id=\"attribution\"><h2>Attribution</h2><p>{}</p></section>",
            escape(text)
        );
    }
    h.push_str("</main><script>");
    h.push_str(COMPARE_SCRIPT);
    h.push_str("</script></body></html>");
    h
}

/// The compare row under a case's Output player. It is hidden until the script runs, so a viewer
/// without script sees the page as it was. Each choice names the `<audio>` element whose source it
/// plays in the Output player.
fn compare_html(i: usize, cases: &[Rendered]) -> String {
    let c = &cases[i];
    let mut h = format!(
        "<div class=\"ab\" hidden data-player=\"case-{i}-out\">Compare at the same position: \
         <button type=\"button\" data-src=\"case-{i}-out\" aria-pressed=\"true\">Output</button>"
    );
    if let Some((label, _)) = &c.reference {
        let _ = write!(
            h,
            "<button type=\"button\" data-src=\"case-{i}-ref\" aria-pressed=\"false\">{}</button>",
            escape(label)
        );
    }
    if cases.len() > 1 {
        h.push_str(
            "<select aria-label=\"Another case\"><option value=\"\">Another case...</option>",
        );
        for (j, o) in cases.iter().enumerate().filter(|(j, _)| *j != i) {
            let _ = write!(
                h,
                "<option value=\"case-{j}-out\">Case: {}</option>",
                escape(&o.name)
            );
        }
        h.push_str("</select>");
    }
    h.push_str("<span class=\"note\" data-now>Playing: Output</span></div>");
    h
}

/// Switches the source of a case's Output player, keeping the position and the play state. Sources
/// are the `src` strings of the page's own `<audio>` elements, captured before any switch, so no
/// audio is duplicated. Clips of different length clamp to the shorter one.
const COMPARE_SCRIPT: &str = "\
const orig={};document.querySelectorAll('audio[id]').forEach(a=>{orig[a.id]=a.src;});\
document.querySelectorAll('.ab').forEach(bar=>{\
bar.hidden=false;\
const player=document.getElementById(bar.dataset.player);\
const now=bar.querySelector('[data-now]');\
const buttons=[...bar.querySelectorAll('button')];\
const select=bar.querySelector('select');\
const choose=(id,label)=>{\
const t=player.currentTime,wasPlaying=!player.paused;\
player.src=orig[id];\
player.addEventListener('loadedmetadata',()=>{\
player.currentTime=Math.min(t,player.duration);\
if(wasPlaying)player.play();},{once:true});\
player.load();\
buttons.forEach(b=>b.setAttribute('aria-pressed',String(b.dataset.src===id)));\
if(select&&select.value!==id)select.value='';\
now.textContent='Playing: '+label;};\
buttons.forEach(b=>b.addEventListener('click',()=>choose(b.dataset.src,b.textContent)));\
if(select)select.addEventListener('change',()=>{\
if(!select.value)return;\
choose(select.value,select.options[select.selectedIndex].textContent);});});";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::{generate_pluck, to_stereo};

    fn write_clip(path: &Path, rate: u32, gain: f32) {
        let mono: Vec<f32> = generate_pluck(rate, 0.5, 220.0)
            .iter()
            .map(|s| s * gain)
            .collect();
        wav_io::write_wav(path.to_str().unwrap(), rate, &to_stereo(&mono)).unwrap();
    }

    fn page_for(dir: &Path, manifest: &str) -> Result<String, String> {
        let m = dir.join("m.toml");
        std::fs::write(&m, manifest).unwrap();
        build_page(&m)
    }

    #[test]
    fn page_lists_cases_audio_and_checks() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 1.0);
        let page = page_for(
            dir.path(),
            "[[case]]\nname = \"plain\"\nclip = \"a.wav\"\nreference = \"dry\"\n\
             [[case]]\nname = \"quiet\"\nclip = \"a.wav\"\nparams = [\"gain_db=-6\"]\n",
        )
        .unwrap();
        for needle in [
            "plain",
            "quiet",
            "peak level",
            "clipping",
            "parameter steps",
        ] {
            assert!(page.contains(needle), "missing {needle}");
        }
        assert!(page.contains("data:audio/wav;base64,"));
        assert!(page.contains("data:image/png;base64,"));
        assert!(page.contains("dry (input clip)"));
        assert!(page.contains("passed"));
        assert!(!page.contains("FAILED"), "no case should fail");
        assert!(!page.contains("http://") && !page.contains("https://"));
    }

    #[test]
    fn compare_control_lists_reference_and_other_cases() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 1.0);
        let page = page_for(
            dir.path(),
            "[[case]]\nname = \"plain\"\nclip = \"a.wav\"\nreference = \"dry\"\n\
             [[case]]\nname = \"quiet\"\nclip = \"a.wav\"\nparams = [\"gain_db=-6\"]\n",
        )
        .unwrap();
        for needle in [
            "id=\"case-0-out\"",
            "id=\"case-0-ref\"",
            "id=\"case-1-out\"",
            "data-src=\"case-0-ref\"",
            "<option value=\"case-1-out\">Case: quiet</option>",
            "<option value=\"case-0-out\">Case: plain</option>",
            "loadedmetadata",
        ] {
            assert!(page.contains(needle), "missing {needle}");
        }
        assert!(!page.contains("id=\"case-1-ref\""));
        assert!(!page.contains("data-src=\"case-1-ref\""));
        assert!(!page.contains("http://") && !page.contains("https://"));
    }

    #[test]
    fn single_case_without_reference_has_no_choices() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 1.0);
        let page = page_for(dir.path(), "[[case]]\nname = \"solo\"\nclip = \"a.wav\"\n").unwrap();
        assert!(page.contains("class=\"ab\""));
        assert!(!page.contains("<select"));
        assert!(!page.contains("data-src=\"case-0-ref\""));
    }

    #[test]
    fn failing_check_is_marked_failed() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("loud.wav"), 48_000, 1.0);
        let page = page_for(
            dir.path(),
            "[[case]]\nname = \"hot\"\nclip = \"loud.wav\"\nparams = [\"gain_db=12\"]\n",
        )
        .unwrap();
        println!(
            "{}",
            page.split("parameter steps")
                .nth(1)
                .unwrap()
                .chars()
                .take(300)
                .collect::<String>()
        );
        assert!(page.contains("FAILED"));
        assert!(page.contains("<td class=\"bad\">FAILED</td>"));
        assert!(page.contains("sample(s) at or above"));
    }

    #[test]
    fn bad_inputs_name_the_problem() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("ok.wav"), 48_000, 0.5);
        write_clip(&dir.path().join("cd.wav"), 44_100, 0.5);

        let bad = page_for(dir.path(), "not toml [[").unwrap_err();
        assert!(bad.contains("bad manifest"), "{bad}");
        let unknown = page_for(
            dir.path(),
            "[[case]]\nname=\"x\"\nclip=\"ok.wav\"\nbogus=1\n",
        )
        .unwrap_err();
        assert!(unknown.contains("bogus"), "{unknown}");
        let missing =
            page_for(dir.path(), "[[case]]\nname=\"x\"\nclip=\"nope.wav\"\n").unwrap_err();
        assert!(
            missing.contains("'x'") && missing.contains("does not exist"),
            "{missing}"
        );
        let rate = page_for(dir.path(), "[[case]]\nname=\"x\"\nclip=\"cd.wav\"\n").unwrap_err();
        assert!(
            rate.contains("44100 Hz") && rate.contains("48000"),
            "{rate}"
        );
        let dup = page_for(
            dir.path(),
            "[[case]]\nname=\"x\"\nclip=\"ok.wav\"\n[[case]]\nname=\"x\"\nclip=\"ok.wav\"\n",
        )
        .unwrap_err();
        assert!(dup.contains("twice"), "{dup}");
        let empty = page_for(dir.path(), "").unwrap_err();
        assert!(empty.contains("no [[case]]"), "{empty}");
    }

    #[test]
    fn automation_text_is_shown_and_step_lines_are_expected() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        std::fs::write(
            dir.path().join("k.txt"),
            "0 gain_db=0\n0.25 step gain_db=-12\n",
        )
        .unwrap();
        let page = page_for(
            dir.path(),
            "[[case]]\nname=\"auto\"\nclip=\"a.wav\"\nautomation=\"k.txt\"\n",
        )
        .unwrap();
        assert!(page.contains("0.25 step gain_db=-12"));
        assert!(!page.contains("FAILED"));
    }

    /// A 440 Hz tone that drops 12 dB at each frame in `drops`.
    fn tone_with_drops(drops: &[usize]) -> Vec<f32> {
        (0..48_000usize)
            .map(|i| {
                let level = 0.5 * 0.25f32.powi(drops.iter().filter(|&&d| i >= d).count() as i32);
                level * (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin()
            })
            .collect()
    }

    fn steps_check(drops: &[usize], step_frames: &[u64]) -> Check {
        let out = tone_with_drops(drops);
        let dry = tone_with_drops(&[]);
        parameter_steps(&out, &dry, step_frames)
    }

    #[test]
    fn a_scripted_step_is_expected_and_an_unscripted_one_is_not() {
        let scripted = steps_check(&[12_000], &[12_000]);
        assert!(scripted.pass, "{}", scripted.value);
        assert!(scripted.value.contains("1 at scripted steps"));
        assert!(!steps_check(&[12_000], &[]).pass);
    }

    #[test]
    fn a_step_line_does_not_excuse_a_jump_elsewhere() {
        let c = steps_check(&[12_000, 30_000], &[12_000]);
        assert!(!c.pass, "{}", c.value);
    }

    #[test]
    fn bare_default_step_lines_are_expected() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        std::fs::write(
            dir.path().join("k.txt"),
            "0 cutoff_hz=1000\n0.25 gain_db=-12\n",
        )
        .unwrap();
        let page = page_for(
            dir.path(),
            "[[case]]\nname=\"auto\"\nclip=\"a.wav\"\nautomation=\"k.txt\"\n",
        )
        .unwrap();
        assert!(!page.contains("FAILED"));
        assert!(page.contains("at scripted steps"));
    }

    #[test]
    fn resonator_cases_render_from_params_and_automation() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        std::fs::write(
            dir.path().join("k.txt"),
            "0 root_hz=220 damping=0\n0.4 ramp damping=1\n",
        )
        .unwrap();
        let page = page_for(
            dir.path(),
            "[[case]]\nname=\"p\"\nclip=\"a.wav\"\nprocessor=\"resonator\"\n\
             params=[\"root_hz=220\"]\n\
             [[case]]\nname=\"a\"\nclip=\"a.wav\"\nprocessor=\"resonator\"\n\
             automation=\"k.txt\"\n",
        )
        .unwrap();
        assert!(page.contains("params: root_hz=220"));
        assert!(page.contains("0.4 ramp damping=1"));
    }

    #[test]
    fn bad_processor_and_resonator_key_name_the_case() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        let bad_key = page_for(
            dir.path(),
            "[[case]]\nname=\"x\"\nclip=\"a.wav\"\nprocessor=\"resonator\"\nparams=[\"cutoff_hz=1\"]\n",
        )
        .unwrap_err();
        assert!(
            bad_key.contains("'x'") && bad_key.contains("cutoff_hz"),
            "{bad_key}"
        );
        let bad_proc = page_for(
            dir.path(),
            "[[case]]\nname=\"x\"\nclip=\"a.wav\"\nprocessor=\"gain\"\n",
        )
        .unwrap_err();
        assert!(
            bad_proc.contains("'x'") && bad_proc.contains("processor"),
            "{bad_proc}"
        );
    }

    #[test]
    fn response_section_embeds_the_plot_and_peaks() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        let page = page_for(
            dir.path(),
            "[[case]]\nname=\"c\"\nclip=\"a.wav\"\n\
             [[response]]\nname=\"damped\"\nparams=[\"damping=1\"]\n",
        )
        .unwrap();
        assert!(page.contains("<h2>Response</h2>"));
        assert!(page.contains("damped") && page.contains("damping=1"));
        assert!(page.contains("class=\"resp\""));
        assert!(page.contains("partial expected_hz peak_hz"));

        let bad = page_for(
            dir.path(),
            "[[case]]\nname=\"c\"\nclip=\"a.wav\"\n\
             [[response]]\nname=\"r\"\nparams=[\"bogus=1\"]\n",
        )
        .unwrap_err();
        assert!(
            bad.contains("response 'r'") && bad.contains("bogus"),
            "{bad}"
        );
        let dup = page_for(
            dir.path(),
            "[[case]]\nname=\"c\"\nclip=\"a.wav\"\n[[response]]\nname=\"r\"\n[[response]]\nname=\"r\"\n",
        )
        .unwrap_err();
        assert!(dup.contains("twice"), "{dup}");
    }

    #[test]
    fn pcm16_output_is_smaller_and_the_page_is_deterministic() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        let case = "[[case]]\nname=\"c\"\nclip=\"a.wav\"\nprocessor=\"resonator\"\n\
                    [[response]]\nname=\"r\"\n";
        let float = page_for(dir.path(), case).unwrap();
        let pcm = page_for(dir.path(), &format!("output_format=\"pcm16\"\n{case}")).unwrap();
        assert!(pcm.len() < float.len());
        assert_eq!(
            pcm,
            page_for(dir.path(), &format!("output_format=\"pcm16\"\n{case}")).unwrap()
        );
        assert_eq!(float, page_for(dir.path(), case).unwrap());
        let bad = page_for(dir.path(), &format!("output_format=\"mp3\"\n{case}")).unwrap_err();
        assert!(bad.contains("output_format"), "{bad}");
    }

    #[test]
    fn committed_resonator_manifest_parses_and_its_files_exist() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../audio/review");
        let text = std::fs::read_to_string(dir.join("resonator.toml")).unwrap();
        let m: Manifest = toml::from_str(&text).unwrap();
        assert!(m.case.len() >= 12 && !m.response.is_empty());
        for c in &m.case {
            assert!(dir.join(&c.clip).is_file(), "{}", c.clip);
            if let Some(a) = &c.automation {
                let t = std::fs::read_to_string(dir.join(a)).unwrap();
                Automation::<ResonatorControls>::parse_for(&t, REQUIRED_RATE).unwrap();
            }
        }
    }

    #[test]
    fn trace_case_embeds_a_second_png_and_is_deterministic() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        let plain = "[[case]]\nname=\"c\"\nclip=\"a.wav\"\nprocessor=\"resonator\"\n";
        let traced = format!("{plain}trace=true\n");
        let a = page_for(dir.path(), plain).unwrap();
        let b = page_for(dir.path(), &traced).unwrap();
        assert!(!a.contains("<h3>Trace</h3>"));
        assert!(b.contains("<h3>Trace</h3>") && b.contains("resonator trace"));
        assert_eq!(b, page_for(dir.path(), &traced).unwrap());
    }

    #[test]
    fn trace_on_the_asperitas_processor_is_refused_naming_the_case() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        let err = page_for(
            dir.path(),
            "[[case]]\nname=\"x\"\nclip=\"a.wav\"\ntrace=true\n",
        )
        .unwrap_err();
        assert!(err.contains("'x'") && err.contains("trace"), "{err}");
    }

    #[test]
    fn committed_modulation_manifest_parses_and_its_files_exist() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../audio/review");
        let text = std::fs::read_to_string(dir.join("modulation.toml")).unwrap();
        let m: Manifest = toml::from_str(&text).unwrap();
        assert!(m.case.len() >= 10 && m.case.iter().all(|c| c.trace));
        for c in &m.case {
            assert!(dir.join(&c.clip).is_file(), "{}", c.clip);
            parse_resonator_controls(&c.params).unwrap();
        }
    }

    /// The clip lengths printed under the players, in page order.
    fn seconds_shown(page: &str) -> Vec<&str> {
        page.split("<p class=\"note\">")
            .skip(1)
            .filter_map(|t| t.split(" s. Waveform").next())
            .filter(|t| t.len() < 10)
            .collect()
    }

    #[test]
    fn a_pedal_drone_case_shows_its_presses_and_roots() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        let page = page_for(
            dir.path(),
            "[[case]]\nname=\"held\"\nclip=\"a.wav\"\nprocessor=\"pedal-drone\"\n\
             script=\"0.3 gate=1\"\n\
             [[case]]\nname=\"early\"\nclip=\"a.wav\"\nprocessor=\"pedal-drone\"\n\
             params=[\"gate=1\"]\n",
        )
        .unwrap();
        assert!(page.contains("press at 0.300 s: A from a chord"));
        assert!(page.contains("script:\n0.3 gate=1"));
        assert!(page.contains("<th>Detected root</th>"));
        assert!(page.contains("<td>A (chord)</td>") && page.contains("<td>silent</td>"));
        assert!(page.contains("pad clicks") && !page.contains("parameter steps"));
        assert!(!page.contains("FAILED"));

        let plain = page_for(dir.path(), "[[case]]\nname=\"x\"\nclip=\"a.wav\"\n").unwrap();
        assert!(!plain.contains("Detected root"));
    }

    #[test]
    fn a_tail_lengthens_output_and_dry_alike() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        let case = "[[case]]\nname=\"x\"\nclip=\"a.wav\"\nreference=\"dry\"\n";
        let page = page_for(dir.path(), case).unwrap();
        assert_eq!(seconds_shown(&page), ["0.50", "0.50"]);
        for format in ["float32", "pcm16", "flac"] {
            let page = page_for(
                dir.path(),
                &format!("output_format=\"{format}\"\n{case}tail_s=1.25\n"),
            )
            .unwrap();
            assert_eq!(seconds_shown(&page), ["1.75", "1.75"], "{format}");
        }
        for bad in ["-1.0", "nan", "inf", "30.1"] {
            let err = page_for(dir.path(), &format!("{case}tail_s={bad}\n")).unwrap_err();
            assert!(err.contains("'x'") && err.contains("tail_s"), "{err}");
        }
    }

    #[test]
    fn a_script_excludes_automation_and_params_and_its_errors_name_the_case() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        std::fs::write(dir.path().join("k.txt"), "0 gain_db=0\n").unwrap();
        let case = "[[case]]\nname=\"x\"\nclip=\"a.wav\"\nscript=\"0 gain_db=-3\"\n";
        assert!(page_for(dir.path(), case).is_ok());
        for other in ["automation=\"k.txt\"", "params=[\"gain_db=0\"]"] {
            let err = page_for(dir.path(), &format!("{case}{other}\n")).unwrap_err();
            assert!(err.contains("'x'") && err.contains("use one"), "{err}");
        }
        let err = page_for(dir.path(), &case.replace("gain_db", "bogus")).unwrap_err();
        assert!(err.contains("'x'") && err.contains("bogus"), "{err}");
    }

    #[test]
    fn notes_and_attribution_are_shown_escaped() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        let page = page_for(
            dir.path(),
            "attribution=\"by <A> & B\"\n\
             [[case]]\nname=\"x\"\nclip=\"a.wav\"\nnote=\"soft <i>touch</i>\"\n",
        )
        .unwrap();
        assert!(page.contains("<p>soft &lt;i&gt;touch&lt;/i&gt;</p>"));
        assert!(page.contains("<h2>Attribution</h2><p>by &lt;A&gt; &amp; B</p>"));
    }

    #[test]
    fn flac_decodes_to_the_pcm16_samples() {
        // Different channels, values past full scale, and a length that is no whole FLAC block.
        let mut frames: Vec<Frame> = to_stereo(&generate_pluck(48_000, 0.7, 220.0));
        for (n, f) in frames.iter_mut().enumerate() {
            f[1] = 0.5 - f[0] * 3.0;
            f[0] += (n as f32 * 0.01).sin() * 0.2;
        }
        let want: Vec<i32> = pcm16(&frames).into_iter().map(i32::from).collect();
        assert!(want.contains(&32_767) && want.contains(&-32_767));
        let bytes = flac(&frames).unwrap();
        let mut reader = claxon::FlacReader::new(&bytes[..]).unwrap();
        let info = reader.streaminfo();
        assert_eq!(
            (info.channels, info.bits_per_sample, info.sample_rate),
            (2, 16, REQUIRED_RATE)
        );
        assert_eq!(info.min_block_size, info.max_block_size);
        let got: Vec<i32> = reader.samples().map(Result::unwrap).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn a_flac_page_embeds_flac_for_output_and_reference() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        let page = page_for(
            dir.path(),
            "output_format=\"flac\"\n\
             [[case]]\nname=\"x\"\nclip=\"a.wav\"\nreference=\"dry\"\n",
        )
        .unwrap();
        assert_eq!(page.matches("data:audio/flac;base64,").count(), 2);
        assert!(!page.contains("data:audio/wav"));
    }

    /// The pad of a default drone on `root_hz`, held from the start, over a silent clip.
    fn low_pad(root_hz: f32) -> Vec<Frame> {
        use asperitas_dsp::drone::{Drone, DroneParams};
        use asperitas_dsp::processor::Processor as _;
        let params = DroneParams {
            root_hz,
            gate: true,
            attack_ms: 300.0,
            ..DroneParams::default()
        };
        let mut pad = vec![[0.0; 2]; 96_000];
        Drone::new(48_000.0, &params).process_block(&mut pad);
        pad
    }

    #[test]
    fn pad_clicks_passes_a_clean_low_pad_and_fails_a_cut_one() {
        let dry = to_stereo(&generate_pluck(48_000, 2.0, 220.0));
        let over_dry = |pad: &[Frame]| -> Vec<Frame> {
            pad.iter()
                .zip(&dry)
                .map(|(p, d)| [p[0] + d[0], p[1] + d[1]])
                .collect()
        };
        let mut pad = low_pad(82.4);
        let clean = pad_clicks(&over_dry(&pad), &dry);
        assert!(clean.pass, "{}", clean.value);

        // Cut where the pad is furthest from zero within a cycle.
        let cut = (72_000..72_600)
            .max_by(|a, b| pad[*a][0].abs().total_cmp(&pad[*b][0].abs()))
            .unwrap();
        pad[cut..].fill([0.0; 2]);
        let clicked = pad_clicks(&over_dry(&pad), &dry);
        assert!(!clicked.pass, "{}", clicked.value);

        let none = pad_clicks(&dry, &dry);
        assert!(none.pass && none.value == "no pad", "{}", none.value);
    }

    #[test]
    fn echo_cases_show_their_settings_and_presses() {
        let dir = tempfile::tempdir().unwrap();
        write_clip(&dir.path().join("a.wav"), 48_000, 0.5);
        let echo = "[[case]]\nname=\"echo\"\nclip=\"a.wav\"\nprocessor=\"echo\"\ntail_s=1.0\n\
                    params=[\"echo_length_ms=200\"]\n";
        let both = "[[case]]\nname=\"both\"\nclip=\"a.wav\"\nprocessor=\"drone-echo\"\n\
                    tail_s=1.0\nscript=\"0.3 gate=1 echo_mix=0.8\"\n";
        let page = page_for(dir.path(), echo).unwrap();
        assert!(page.contains("params: echo_length_ms=200"));
        assert!(!page.contains("Detected root"));
        assert!(page.contains("sharpest corner of the echoes"));

        let page = page_for(dir.path(), both).unwrap();
        assert!(page.contains("script:\n0.3 gate=1 echo_mix=0.8"));
        assert!(page.contains("press at 0.300 s: A from a chord"));
        assert!(page.contains("<th>Detected root</th>") && page.contains("<td>A (chord)</td>"));

        for case in [echo, both] {
            let page = page_for(dir.path(), case).unwrap();
            assert!(page.contains("echo clicks") && !page.contains("FAILED"));
            assert!(!page.contains("pad clicks") && !page.contains("parameter steps"));
        }
    }

    #[test]
    fn echo_clicks_passes_clean_echoes_and_fails_cut_ones() {
        use asperitas_dsp::echo::{Echo, EchoControls, ECHO_BUFFER_SAMPLES};
        use asperitas_dsp::processor::Processor as _;
        // A recorded note: the synthetic pluck starts with a jump of its own, which hides the cut.
        let clip = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../audio/instruments/mandolin_single_note_soft.wav");
        let mut dry = read_clip("test", "clip", &clip).unwrap();
        dry.resize(dry.len() + 48_000, [0.0; 2]);
        let mut out = dry.clone();
        let buffer = vec![0.0; ECHO_BUFFER_SAMPLES];
        Echo::new(48_000.0, buffer, &EchoControls::default()).process_block(&mut out);
        let clean = echo_clicks(&out, &dry);
        assert!(clean.pass, "{}", clean.value);

        let added = |n: usize| (out[n][0] - dry[n][0]).abs();
        let cut = (0..out.len())
            .max_by(|a, b| added(*a).total_cmp(&added(*b)))
            .unwrap();
        out[cut..].copy_from_slice(&dry[cut..]);
        let clicked = echo_clicks(&out, &dry);
        assert!(!clicked.pass, "{}", clicked.value);

        let none = echo_clicks(&dry, &dry);
        assert!(none.pass && none.value == "no echoes", "{}", none.value);
        let silent = vec![[0.0; 2]; dry.len()];
        assert!(echo_clicks(&silent, &silent).pass);
        let from_nothing = echo_clicks(&dry, &silent);
        assert!(!from_nothing.pass, "{}", from_nothing.value);
    }

    /// The cases of the committed echo page set only keys their processor has, and those with the
    /// drone take the roots the notes name.
    #[test]
    fn the_committed_echo_manifest_parses_and_takes_its_roots() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../audio/review");
        let text = std::fs::read_to_string(dir.join("echo.toml")).unwrap();
        let m: Manifest = toml::from_str(&text).unwrap();
        let credit = m.attribution.unwrap();
        assert!(credit.contains("GuitarSet") && credit.contains("CC BY 4.0"));

        let mut drone_cases = 0;
        for c in &m.case {
            let mut frames = read_clip(&c.name, "clip", &dir.join(&c.clip)).unwrap();
            let script = c.script.as_deref().unwrap_or("0 echo_on=1");
            let presses = match c.processor.as_deref().unwrap() {
                "echo" => {
                    let pairs = crate::process::parse_param_pairs(&c.params).unwrap();
                    crate::process::controls_from_pairs::<asperitas_dsp::echo::EchoControls>(
                        &pairs,
                    )
                    .unwrap();
                    assert!(c.script.is_none(), "{}", c.name);
                    continue;
                }
                "pedal-drone" => {
                    let script = Automation::parse_for(script, REQUIRED_RATE).unwrap();
                    crate::pedal_drone::render(&script, REQUIRED_RATE, &mut frames)
                }
                "drone-echo" => {
                    let script = Automation::parse_for(script, REQUIRED_RATE).unwrap();
                    crate::pedal_drone::render_with_echo(&script, REQUIRED_RATE, &mut frames)
                }
                other => panic!("{}: {other}", c.name),
            };
            // The take's second press is on the single note.
            let want: &[&str] = if c.name.starts_with("guitar") {
                &["F (chord)"]
            } else {
                &["D (chord)", "A (note)"]
            };
            let roots: Vec<String> = presses.iter().map(root_label).collect();
            assert_eq!(roots, want, "{}", c.name);
            drone_cases += 1;
        }
        assert_eq!((m.case.len(), drone_cases), (6, 6));
    }

    /// The name and the roots of each case of a committed pedal drone manifest, one root per press.
    /// Panics if a pad outlasts its case or the page lacks the credit its clips need.
    fn committed_drone_roots(manifest: &str) -> Vec<(String, String)> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../audio/review");
        let text = std::fs::read_to_string(dir.join(manifest)).unwrap();
        let m: Manifest = toml::from_str(&text).unwrap();
        let credit = m.attribution.unwrap();
        assert!(credit.contains("GuitarSet") && credit.contains("CC BY 4.0"));

        m.case
            .iter()
            .map(|c| {
                let mut frames = read_clip(&c.name, "clip", &dir.join(&c.clip)).unwrap();
                let tail = (c.tail_s * f64::from(REQUIRED_RATE)) as usize;
                frames.resize(frames.len() + tail, [0.0; 2]);
                let script =
                    Automation::parse_for(c.script.as_deref().unwrap(), REQUIRED_RATE).unwrap();
                let presses = crate::pedal_drone::render(&script, REQUIRED_RATE, &mut frames);
                assert_eq!(
                    frames.last(),
                    Some(&[0.0; 2]),
                    "{}: the tail ends before the fade",
                    c.name
                );
                let roots: Vec<String> = presses.iter().map(root_label).collect();
                (c.name.clone(), roots.join(", "))
            })
            .collect()
    }

    /// The notes on the page speak of these roots.
    #[test]
    fn the_committed_drone_manifest_takes_the_roots_its_notes_name() {
        let want = [
            ("single note, soft", "A (note)"),
            ("single note, pressed at once", "A (note)"),
            ("single note, pressed late", "A (note)"),
            ("fast run, held from the first note", "A (note)"),
            ("fast run, two presses", "D (note), G# (note)"),
            ("chord, octave mandolin", "D (chord)"),
            ("G# major, pressed at 0.1 s", "G# (chord)"),
            ("G# major, pressed at 1.0 s", "G# (chord)"),
            ("F minor, inverted", "F (chord)"),
            ("D# minor, pressed at 0.25 s", "D# (chord)"),
            ("D# minor, pressed at 0.6 s (wrong root)", "A (chord)"),
            ("F# minor 7", "F# (chord)"),
            ("G# 7 (wrong root)", "F# (chord)"),
            ("voicing: dark", "D (chord)"),
            ("voicing: bright", "D (chord)"),
            ("voicing: resonant", "D (chord)"),
            ("voicing: wide", "D (chord)"),
            ("voicing: quick", "D (chord)"),
            ("voicing: slow", "D (chord)"),
        ];
        let want = want.map(|(name, root)| (name.to_string(), root.to_string()));
        assert_eq!(committed_drone_roots("drone.toml"), want);
    }

    /// The page compares voicings, so every case of a take has to sound the same root.
    #[test]
    fn the_committed_tone_manifest_has_one_root_per_take() {
        let cases = committed_drone_roots("drone-tone.toml");
        for (take, root, count) in [
            ("single note: ", "A (note)", 4),
            ("chord: ", "D (chord)", 7),
            ("low root: ", "F (chord)", 4),
        ] {
            let of_take: Vec<_> = (cases.iter())
                .filter(|(name, _)| name.starts_with(take))
                .collect();
            assert_eq!(of_take.len(), count, "{take}");
            for (name, got) in of_take {
                assert_eq!(got, root, "{name}");
            }
        }
        assert_eq!(cases.len(), 15);
    }
}
