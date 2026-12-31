//! The pure logic of the terminal knob view: key presses to actions and knob readout text.
//!
//! Nothing here touches the terminal, so it is unit-tested. Real units come from the effect's
//! parameter table through [`ViewSurface::real_values`]; this module holds no taper or range.

use asperitas_dsp::asperitas::Controls;
use asperitas_dsp::automation::ControlSurface;
use asperitas_dsp::drone_echo::DroneEchoControls;
use asperitas_dsp::excitation::EXCITATION_PRESETS;
use asperitas_dsp::pedal_drone::PedalDroneControls;
use asperitas_dsp::resonator_controls::ResonatorControls;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

/// Knob step per key press. 0.05 makes 20 presses from end to end, coarse enough to sweep a
/// knob quickly and fine enough to hear each step.
pub const COARSE_STEP: f32 = 0.05;

/// Knob step per shifted key press, a tenth of [`COARSE_STEP`] for settling on a value.
pub const FINE_STEP: f32 = 0.005;

/// Width of the bar in a readout line, in characters.
const BAR_WIDTH: usize = 10;

/// A control surface the knob view can show: its labels, keys and real-unit readout.
pub trait ViewSurface: ControlSurface {
    /// Knob label and the (raise, lower) keys, in knob order. A knob with two settings may give one
    /// key twice, which then switches between them.
    const KEYS: &'static [(&'static str, char, char)];

    /// The knob that is a pedal, if there is one. The space bar works it (see [`PedalKey`]) and
    /// its entry in [`KEYS`](Self::KEYS) gives only the label.
    const PEDAL: Option<usize> = None;

    /// The real-unit value of every knob, in table order.
    fn real_values(&self) -> Vec<f32> {
        (Self::PARAMS.iter().zip(self.positions()))
            .map(|(spec, position)| spec.from_normalised(*position))
            .collect()
    }

    /// Readout text for the real-unit `value` of knob `index`.
    fn format_real(index: usize, value: f32) -> String {
        format_value(value, Self::PARAMS[index].unit)
    }
}

impl ViewSurface for Controls {
    const KEYS: &'static [(&'static str, char, char)] = &[("cutoff", 'q', 'a'), ("gain", 'w', 's')];

    fn real_values(&self) -> Vec<f32> {
        self.values().to_vec()
    }
}

impl ViewSurface for ResonatorControls {
    const KEYS: &'static [(&'static str, char, char)] = &[
        ("root", 'q', 'a'),
        ("structure", 'w', 's'),
        ("damping", 'e', 'd'),
        ("spread", 'r', 'f'),
        ("preset", 't', 'g'),
        ("fol depth", 'y', 'h'),
        ("wlk depth", 'u', 'j'),
        ("fol atk", 'i', 'k'),
        ("fol rel", 'o', 'l'),
        ("wlk rate", 'p', 'm'),
        ("source", 'z', 'x'),
        ("semitones", 'c', 'v'),
        ("cents", 'b', 'n'),
    ];

    fn real_values(&self) -> Vec<f32> {
        self.values().to_vec()
    }

    fn format_real(index: usize, value: f32) -> String {
        match Self::PARAMS[index].name {
            "excitation_preset" => format!("{} of {}", value as usize, EXCITATION_PRESETS.len()),
            "root_source" => if value == 2.0 { "tracked" } else { "manual" }.to_string(),
            "root_offset_semitones" => format!("{:+} st", value as i32),
            _ => format_value(value, Self::PARAMS[index].unit),
        }
    }
}

impl ViewSurface for PedalDroneControls {
    const KEYS: &'static [(&'static str, char, char)] = &[
        ("level", 'q', 'a'),
        ("cutoff", 'w', 's'),
        ("resonance", 'e', 'd'),
        ("pedal", ' ', ' '),
        ("attack", 'r', 'f'),
        ("release", 't', 'g'),
        ("detune", 'y', 'h'),
        ("saw", 'u', 'j'),
        ("decay", 'i', 'k'),
        ("sustain", 'o', 'l'),
    ];
    const PEDAL: Option<usize> = Some(3);
}

impl ViewSurface for DroneEchoControls {
    /// Those of [`PedalDroneControls`], then the echo's and the reverb's.
    const KEYS: &'static [(&'static str, char, char)] = &[
        ("level", 'q', 'a'),
        ("cutoff", 'w', 's'),
        ("resonance", 'e', 'd'),
        ("pedal", ' ', ' '),
        ("attack", 'r', 'f'),
        ("release", 't', 'g'),
        ("detune", 'y', 'h'),
        ("saw", 'u', 'j'),
        ("decay", 'i', 'k'),
        ("sustain", 'o', 'l'),
        ("echo", '1', '1'),
        ("echo mix", 'p', 'm'),
        ("length", 'z', 'x'),
        ("feedback", 'c', 'v'),
        ("width", 'b', 'n'),
        ("octaves", ',', '.'),
        ("smear", ';', '\''),
        ("soften", '[', ']'),
        ("drift", '-', '='),
        ("reverb", '2', '3'),
        ("room", '4', '5'),
    ];
    const PEDAL: Option<usize> = PedalDroneControls::PEDAL;
}

/// How the space bar works a pedal.
#[derive(Clone, Copy, Debug)]
pub enum PedalKey {
    /// The terminal reports key releases: the pedal is down while the space bar is.
    Hold,
    /// It does not: each press of the space bar moves the pedal. Auto-repeat then looks like more
    /// presses, so one that comes within [`REPEAT_GAP`] of the one before is ignored.
    Toggle { last: Option<Instant> },
}

/// Longer than the usual delay before a held key starts to repeat.
pub const REPEAT_GAP: Duration = Duration::from_millis(600);

impl PedalKey {
    /// Where one event of the space bar at `now` puts the pedal, now at `down`.
    fn moved(&mut self, down: bool, kind: KeyEventKind, now: Instant) -> bool {
        match (self, kind) {
            (_, KeyEventKind::Repeat) => down,
            (Self::Hold, kind) => kind == KeyEventKind::Press,
            (Self::Toggle { .. }, KeyEventKind::Release) => down,
            (Self::Toggle { last }, KeyEventKind::Press) => {
                let repeat = last.is_some_and(|t| now.duration_since(t) < REPEAT_GAP);
                *last = Some(now);
                if repeat {
                    down
                } else {
                    !down
                }
            }
        }
    }

    fn help(self) -> &'static str {
        match self {
            Self::Hold => " space = pedal, down while held",
            Self::Toggle { .. } => " space = pedal, press for down, press again for up",
        }
    }
}

/// What a key press asks the view to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Action<C> {
    /// Publish these knob positions.
    Set(C),
    /// Leave the view.
    Quit,
    /// Nothing changes.
    None,
}

/// The key that types `symbol` with shift held, on a US layout. A terminal sends only the shifted
/// symbol and no base key, and no terminal protocol reliably reports one, so the layout has to be
/// assumed. Letters need no entry: their shifted form is the uppercase letter.
fn unshifted(symbol: char) -> Option<char> {
    Some(match symbol {
        '!' => '1',
        '@' => '2',
        '#' => '3',
        '$' => '4',
        '%' => '5',
        '^' => '6',
        '&' => '7',
        '*' => '8',
        '(' => '9',
        ')' => '0',
        '_' => '-',
        '+' => '=',
        '{' => '[',
        '}' => ']',
        ':' => ';',
        '"' => '\'',
        '<' => ',',
        '>' => '.',
        _ => return None,
    })
}

/// Translate one key event at `now` into an [`Action`] given the current knob positions. A
/// continuous knob moves by [`COARSE_STEP`] (or [`FINE_STEP`] when shifted) and clamps to `[0, 1]`;
/// a discrete knob moves one setting per press whatever the step, and one with a single key switches
/// at each press but not at auto-repeat. The space bar works the pedal of
/// a surface that has one.
pub fn handle_key<C: ViewSurface>(
    controls: &C,
    key: KeyEvent,
    pedal: &mut PedalKey,
    now: Instant,
) -> Action<C> {
    if let (Some(knob), KeyCode::Char(' ')) = (C::PEDAL, key.code) {
        let down = controls.positions()[knob] >= 0.5;
        let moved = pedal.moved(down, key.kind, now);
        if moved == down {
            return Action::None;
        }
        let mut next = controls.clone();
        next.positions_mut()[knob] = f32::from(u8::from(moved));
        return Action::Set(next);
    }
    if key.kind == KeyEventKind::Release {
        return Action::None;
    }
    let KeyCode::Char(c) = key.code else {
        return if key.code == KeyCode::Esc {
            Action::Quit
        } else {
            Action::None
        };
    };
    if c == 'c' && key.modifiers.contains(KeyModifiers::CONTROL) {
        return Action::Quit;
    }
    // Terminals report a shifted key as the uppercase letter or the shifted symbol, with or without
    // the SHIFT flag; some report the base char with the flag.
    let base = unshifted(c);
    let fine =
        key.modifiers.contains(KeyModifiers::SHIFT) || c.is_ascii_uppercase() || base.is_some();
    let c = base.unwrap_or_else(|| c.to_ascii_lowercase());
    let step = if fine { FINE_STEP } else { COARSE_STEP };
    for (knob, &(_, up, down)) in C::KEYS.iter().enumerate() {
        if up == down && c == up {
            if key.kind == KeyEventKind::Repeat {
                return Action::None;
            }
            let mut next = controls.clone();
            let position = &mut next.positions_mut()[knob];
            *position = f32::from(u8::from(*position < 0.5));
            return Action::Set(next);
        }
        let direction = if c == up {
            1.0
        } else if c == down {
            -1.0
        } else {
            continue;
        };
        let mut next = controls.clone();
        let spec = &C::PARAMS[knob];
        let position = &mut next.positions_mut()[knob];
        if C::is_discrete(knob) {
            let setting = spec.from_normalised(*position).round() + direction;
            *position = spec.to_normalised(setting.clamp(spec.min, spec.max));
        } else {
            *position = (*position + direction * step).clamp(0.0, 1.0);
        }
        return Action::Set(next);
    }
    Action::None
}

/// Format a real-unit value: kilo-prefixed when large, with the unit from the parameter table.
fn format_value(value: f32, unit: &str) -> String {
    if value.abs() >= 1000.0 {
        format!("{:.1} k{unit}", value / 1000.0)
    } else {
        format!("{value:.1} {unit}")
    }
}

/// One readout line for `knob`, for example `cutoff [q/a]  ######....  0.62  (2.1 kHz)`.
pub fn readout_line<C: ViewSurface>(controls: &C, knob: usize) -> String {
    let (label, up, down) = C::KEYS[knob];
    let position = controls.positions()[knob].clamp(0.0, 1.0);
    if C::PEDAL == Some(knob) {
        let state = if position >= 0.5 { "DOWN" } else { "up" };
        return format!("{label:<9} [space]  {state}");
    }
    if up == down {
        let state = if position >= 0.5 { "ON" } else { "off" };
        return format!("{label:<9} [{up}]  {state}");
    }
    let filled = (position * BAR_WIDTH as f32).round() as usize;
    let bar: String = (0..BAR_WIDTH)
        .map(|i| if i < filled { '#' } else { '.' })
        .collect();
    let real = C::format_real(knob, controls.real_values()[knob]);
    format!("{label:<9} [{up}/{down}]  {bar}  {position:.2}  ({real})")
}

/// Marks where a line was cut.
const ELLIPSIS: &str = "...";

/// Which end of a text [`cut`] keeps.
#[derive(Clone, Copy, PartialEq)]
enum Keep {
    Start,
    End,
}

/// `text` in at most `width` terminal columns: whole if it fits, else its `keep` end with an
/// [`ELLIPSIS`] in place of the rest.
fn cut(text: &str, width: usize, keep: Keep) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let Some(room) = width.checked_sub(ELLIPSIS.len()) else {
        return ELLIPSIS[..width].to_string();
    };
    let boundaries = text.char_indices().map(|(i, _)| i);
    if keep == Keep::Start {
        let end = boundaries.take_while(|&i| text[..i].width() <= room).last();
        format!("{}{ELLIPSIS}", &text[..end.unwrap_or(0)])
    } else {
        let start = boundaries
            .rev()
            .take_while(|&i| text[i..].width() <= room)
            .last();
        format!("{ELLIPSIS}{}", &text[start.unwrap_or(text.len())..])
    }
}

/// `text` with its control characters, line breaks among them, turned into spaces.
fn flatten(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The title line. A loop's path loses its front first, so that the file name stays in view.
fn header(source: &str, width: usize) -> String {
    let source = flatten(source);
    let (kind, name) = source.split_at(if source.starts_with("loop ") { 5 } else { 0 });
    let prefix = format!(" asperitas-live  src: {kind}");
    let name = cut(name, width.saturating_sub(prefix.width()), Keep::End);
    format!("{prefix}{name}")
}

/// The whole view as lines, with no line terminators, none wider than `width` terminal columns: a
/// wrapped line would break the redraw's line count. The last line is the latest stream error, blank
/// when there is none, so the line count is constant.
pub fn render_view<C: ViewSurface>(
    controls: &C,
    source: &str,
    error: Option<&str>,
    pedal: PedalKey,
    width: usize,
) -> Vec<String> {
    let mut lines = vec![header(source, width), String::new()];
    lines.extend((0..C::KEYS.len()).map(|k| format!(" {}", readout_line(controls, k))));
    lines.push(String::new());
    if C::PEDAL.is_some() {
        lines.push(pedal.help().to_string());
    }
    lines.push(" shift = fine step   esc = quit".to_string());
    lines.push(error.map_or_else(String::new, |e| format!(" {}", flatten(e).trim())));
    lines
        .iter()
        .map(|line| cut(line, width, Keep::Start))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use asperitas_dsp::asperitas::ASPERITAS_PARAMS;
    use asperitas_dsp::pedal_drone::PEDAL_DRONE_KNOB_COUNT;

    /// [`super::handle_key`] where neither the pedal mode nor the time matters.
    fn handle_key<C: ViewSurface>(controls: &C, key: KeyEvent) -> Action<C> {
        super::handle_key(controls, key, &mut PedalKey::Hold, Instant::now())
    }

    fn render_view<C: ViewSurface>(c: &C, source: &str, error: Option<&str>) -> Vec<String> {
        super::render_view(c, source, error, PedalKey::Hold, 80)
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn press(c: char) -> KeyEvent {
        key(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn at(a: f32, b: f32) -> Controls {
        Controls { knobs: [a, b] }
    }

    fn set(action: Action<Controls>) -> [f32; 2] {
        match action {
            Action::Set(c) => c.knobs,
            other => panic!("expected Set, got {other:?}"),
        }
    }

    #[test]
    fn coarse_keys_move_the_right_knob() {
        let c = at(0.5, 0.5);
        assert_eq!(set(handle_key(&c, press('q'))), [0.5 + COARSE_STEP, 0.5]);
        assert_eq!(set(handle_key(&c, press('a'))), [0.5 - COARSE_STEP, 0.5]);
        assert_eq!(set(handle_key(&c, press('w'))), [0.5, 0.5 + COARSE_STEP]);
        assert_eq!(set(handle_key(&c, press('s'))), [0.5, 0.5 - COARSE_STEP]);
    }

    #[test]
    fn shifted_keys_take_the_fine_step() {
        let c = at(0.5, 0.5);
        let shifted = key(KeyCode::Char('Q'), KeyModifiers::SHIFT);
        assert_eq!(set(handle_key(&c, shifted)), [0.5 + FINE_STEP, 0.5]);
        // Some terminals send the uppercase char alone.
        assert_eq!(set(handle_key(&c, press('S'))), [0.5, 0.5 - FINE_STEP]);
        let flagged = key(KeyCode::Char('w'), KeyModifiers::SHIFT);
        assert_eq!(set(handle_key(&c, flagged)), [0.5, 0.5 + FINE_STEP]);
    }

    #[test]
    fn values_clamp_at_both_ends() {
        assert_eq!(set(handle_key(&at(0.99, 0.0), press('q')))[0], 1.0);
        assert_eq!(set(handle_key(&at(0.0, 0.01), press('s')))[1], 0.0);
        assert_eq!(set(handle_key(&at(0.0, 0.0), press('a'))), [0.0, 0.0]);
    }

    #[test]
    fn twenty_coarse_presses_cross_the_range() {
        let mut c = at(0.0, 0.0);
        for _ in 0..20 {
            c = Controls {
                knobs: set(handle_key(&c, press('q'))),
            };
        }
        assert!((c.knobs[0] - 1.0).abs() < 1e-4, "{:?}", c.knobs);
    }

    #[test]
    fn escape_and_ctrl_c_quit() {
        let c = Controls::default();
        assert_eq!(
            handle_key(&c, key(KeyCode::Esc, KeyModifiers::NONE)),
            Action::Quit
        );
        assert_eq!(
            handle_key(&c, key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Action::Quit
        );
    }

    #[test]
    fn other_keys_and_releases_do_nothing() {
        let c = Controls::default();
        assert_eq!(handle_key(&c, press('x')), Action::None);
        assert_eq!(handle_key(&c, press('1')), Action::None);
        assert_eq!(
            handle_key(&c, key(KeyCode::Enter, KeyModifiers::NONE)),
            Action::None
        );
        let mut release = press('q');
        release.kind = KeyEventKind::Release;
        assert_eq!(handle_key(&c, release), Action::None);
    }

    #[test]
    fn readout_uses_the_parameter_table_for_real_units() {
        let c = at(0.62, 0.5);
        let cutoff = ASPERITAS_PARAMS[0].from_normalised(0.62);
        let gain = ASPERITAS_PARAMS[1].from_normalised(0.5);
        let line = readout_line(&c, 0);
        assert!(
            line.starts_with("cutoff    [q/a]  ######....  0.62  ("),
            "{line}"
        );
        assert!(
            line.contains(&format!("{:.1} kHz", cutoff / 1000.0)),
            "{line}"
        );
        let line = readout_line(&c, 1);
        assert!(
            line.starts_with("gain      [w/s]  #####.....  0.50  ("),
            "{line}"
        );
        assert!(line.ends_with(&format!("({gain:.1} dB)")), "{line}");
    }

    const N: usize = asperitas_dsp::resonator_controls::RESONATOR_KNOB_COUNT;

    fn rset(action: Action<ResonatorControls>) -> [f32; N] {
        match action {
            Action::Set(c) => c.positions,
            other => panic!("expected Set, got {other:?}"),
        }
    }

    /// Controls with every position at `value`.
    fn rall(value: f32) -> ResonatorControls {
        ResonatorControls {
            positions: [value; N],
        }
    }

    /// Controls at 0.5 with position `knob` set to `value`.
    fn rwith(knob: usize, value: f32) -> ResonatorControls {
        let mut c = rall(0.5);
        c.positions[knob] = value;
        c
    }

    #[test]
    fn every_resonator_control_has_its_own_pair_of_keys() {
        assert_eq!(ResonatorControls::KEYS.len(), N);
        let mut seen = std::collections::HashSet::new();
        for &(label, up, down) in ResonatorControls::KEYS {
            assert!(label.len() <= 9, "{label}");
            assert!(up.is_ascii_lowercase() && down.is_ascii_lowercase());
            assert!(seen.insert(up) && seen.insert(down), "{label}: key reused");
        }
    }

    #[test]
    fn resonator_keys_move_the_right_control() {
        let c = rall(0.5);
        for (i, &(label, up, down)) in ResonatorControls::KEYS.iter().enumerate() {
            // The discrete controls step by a setting, not by COARSE_STEP.
            if ResonatorControls::is_discrete(i) {
                continue;
            }
            let mut raised = [0.5; N];
            raised[i] += COARSE_STEP;
            assert_eq!(rset(handle_key(&c, press(up))), raised, "{label} {up}");
            let mut lowered = [0.5; N];
            lowered[i] -= COARSE_STEP;
            assert_eq!(rset(handle_key(&c, press(down))), lowered, "{label} {down}");
        }
        let fine = key(KeyCode::Char('E'), KeyModifiers::SHIFT);
        let mut want = [0.5; N];
        want[2] += FINE_STEP;
        assert_eq!(rset(handle_key(&c, fine)), want);
    }

    #[test]
    fn resonator_values_clamp_at_both_ends() {
        assert_eq!(rset(handle_key(&rall(0.99), press('q')))[0], 1.0);
        assert_eq!(rset(handle_key(&rall(0.0), press('a')))[0], 0.0);
        assert_eq!(rset(handle_key(&rall(1.0), press('y')))[5], 1.0);
        assert_eq!(rset(handle_key(&rall(0.0), press('h')))[5], 0.0);
    }

    #[test]
    fn preset_moves_one_setting_per_press_fine_or_coarse() {
        let n = EXCITATION_PRESETS.len();
        let position = |p: usize| (p - 1) as f32 / (n - 1) as f32;
        let at_preset = |p: usize| rwith(4, position(p));
        for press_key in [press('t'), key(KeyCode::Char('T'), KeyModifiers::SHIFT)] {
            for p in 1..n {
                let next = rset(handle_key(&at_preset(p), press_key))[4];
                assert!((next - position(p + 1)).abs() < 1e-6, "{p}: {next}");
            }
            assert_eq!(rset(handle_key(&at_preset(n), press_key))[4], 1.0);
        }
        for p in 2..=n {
            let next = rset(handle_key(&at_preset(p), press('g')))[4];
            assert!((next - position(p - 1)).abs() < 1e-6, "{p}: {next}");
        }
        assert_eq!(rset(handle_key(&at_preset(1), press('g')))[4], 0.0);
    }

    #[test]
    fn root_source_toggles_one_setting_per_press_and_reads_as_a_word() {
        // Position 0 is the manual root, 1 the tracked one.
        let manual = rwith(10, 0.0);
        let tracked = rset(handle_key(&manual, press('z')))[10];
        assert_eq!(tracked, 1.0);
        let fine = key(KeyCode::Char('Z'), KeyModifiers::SHIFT);
        assert_eq!(rset(handle_key(&manual, fine))[10], 1.0);
        assert_eq!(rset(handle_key(&rwith(10, 1.0), press('x')))[10], 0.0);
        assert_eq!(rset(handle_key(&rwith(10, 1.0), press('z')))[10], 1.0);
        assert!(readout_line(&manual, 10).ends_with("(manual)"));
        assert!(readout_line(&rwith(10, 1.0), 10).ends_with("(tracked)"));
    }

    #[test]
    fn semitone_offset_steps_by_one_semitone() {
        let spec = &ResonatorControls::PARAMS[11];
        let zero = spec.to_normalised(0.0);
        let c = rwith(11, zero);
        let up = rset(handle_key(&c, press('c')))[11];
        assert_eq!(spec.from_normalised(up).round(), 1.0);
        let down = rset(handle_key(&c, press('v')))[11];
        assert_eq!(spec.from_normalised(down).round(), -1.0);
        assert!(
            readout_line(&c, 11).ends_with("(+0 st)"),
            "{}",
            readout_line(&c, 11)
        );
        let line = readout_line(&rwith(11, up), 11);
        assert!(line.ends_with("(+1 st)"), "{line}");
    }

    #[test]
    fn resonator_readout_shows_normalised_and_real_units() {
        let mut c = rall(0.5);
        c.positions[1] = 0.25;
        c.positions[2] = 0.75;
        c.positions[3] = 1.0;
        let v = c.values();
        let line = readout_line(&c, 0);
        assert!(
            line.starts_with("root      [q/a]  #####.....  0.50  ("),
            "{line}"
        );
        assert!(line.ends_with(&format!("({:.1} Hz)", v[0])), "{line}");
        let line = readout_line(&c, 3);
        assert!(line.contains("##########  1.00"), "{line}");
        let line = readout_line(&c, 4);
        assert!(line.starts_with("preset    [t/g]"), "{line}");
        assert!(line.ends_with("(2 of 3)"), "{line}");
        let line = readout_line(&c, 5);
        assert!(line.starts_with("fol depth [y/h]"), "{line}");
        let view = render_view(&c, "loop a.wav", None);
        assert_eq!(view.len(), 2 + N + 3);
    }

    #[test]
    fn view_has_header_knobs_and_footer() {
        let lines = render_view(&Controls::default(), "loop a.wav", None);
        assert_eq!(lines[0], " asperitas-live  src: loop a.wav");
        assert!(lines[2].starts_with(" cutoff"));
        assert!(lines[3].starts_with(" gain"));
        assert!(lines[lines.len() - 2].contains("esc = quit"));
    }

    #[test]
    fn error_line_keeps_the_line_count_and_shows_the_error() {
        let c = Controls::default();
        let quiet = render_view(&c, "line-in", None);
        let failed = render_view(&c, "line-in", Some("input stream error: gone"));
        assert_eq!(quiet.len(), failed.len());
        assert!(quiet.last().unwrap().is_empty());
        assert!(failed.last().unwrap().contains("input stream error: gone"));
    }

    #[test]
    fn long_multiline_error_stays_on_one_short_line() {
        let long = format!("first\nsecond\r\n{}", "x".repeat(500));
        let lines = render_view(&Controls::default(), "line-in", Some(&long));
        let line = lines.last().unwrap();
        assert!(!line.contains(['\n', '\r']));
        assert!(line.width() <= 80, "{line}");
        assert!(line.starts_with(" first second"));
        assert!(line.ends_with(ELLIPSIS));
    }

    #[test]
    fn a_long_loop_path_is_cut_to_the_width_and_keeps_the_file_name() {
        let c = DroneEchoControls::default();
        let short = render_view(&c, "loop a.wav", None);
        for directory in ["takes/", "\u{97f3}\u{697d}/"] {
            let source = format!("loop /{}my\ntake.wav", directory.repeat(40));
            for width in [40, 80] {
                let lines = super::render_view(&c, &source, None, PedalKey::Hold, width);
                assert_eq!(lines.len(), short.len());
                for line in &lines {
                    assert!(line.width() <= width, "{width}: {line}");
                }
                let title = &lines[0];
                assert!(
                    title.starts_with(" asperitas-live  src: loop ..."),
                    "{title}"
                );
                assert!(title.ends_with(" take.wav"), "{title}");
                // A wide character that does not fit can leave one column free.
                assert!(title.width() >= width - 1, "{title}");
            }
        }
    }

    #[test]
    fn a_tiny_width_cuts_every_line() {
        let c = PedalDroneControls::default();
        for width in 0..=30 {
            let source = "loop /a/long/path.wav";
            let lines = super::render_view(&c, source, Some("gone"), PedalKey::Hold, width);
            assert!(lines.iter().all(|l| l.width() <= width), "{lines:?}");
        }
    }

    /// What a US layout types for `c` with shift held.
    fn shifted(c: char) -> char {
        if c.is_ascii_lowercase() {
            return c.to_ascii_uppercase();
        }
        let (plain, held) = ("1234567890-=[];',.", "!@#$%^&*()_+{}:\"<>");
        let pair = plain.chars().zip(held.chars()).find(|&(p, _)| p == c);
        pair.unwrap_or_else(|| panic!("no shifted form of {c}")).1
    }

    /// Check that shift on each key of each continuous knob of `mid` takes the fine step.
    fn assert_every_key_has_a_fine_step<C>(mid: &C)
    where
        C: ViewSurface + PartialEq + std::fmt::Debug,
    {
        for (i, &(label, up, down)) in C::KEYS.iter().enumerate() {
            if up == down || C::PEDAL == Some(i) || C::is_discrete(i) {
                continue;
            }
            for (c, sign) in [(up, 1.0), (down, -1.0)] {
                let mut want = mid.clone();
                want.positions_mut()[i] += sign * FINE_STEP;
                for event in [
                    press(shifted(c)),
                    key(KeyCode::Char(shifted(c)), KeyModifiers::SHIFT),
                    key(KeyCode::Char(c), KeyModifiers::SHIFT),
                ] {
                    let got = handle_key(mid, event);
                    assert_eq!(got, Action::Set(want.clone()), "{label}: {event:?}");
                }
            }
        }
    }

    #[test]
    fn shift_takes_the_fine_step_on_every_key_of_every_surface() {
        assert_every_key_has_a_fine_step(&at(0.5, 0.5));
        assert_every_key_has_a_fine_step(&rall(0.5));
        assert_every_key_has_a_fine_step(&PedalDroneControls {
            positions: [0.5; PEDAL_DRONE_KNOB_COUNT],
        });
        assert_every_key_has_a_fine_step(&DroneEchoControls {
            positions: [0.5; asperitas_dsp::DRONE_ECHO_KNOB_COUNT],
        });
    }

    fn space(kind: KeyEventKind) -> KeyEvent {
        KeyEvent::new_with_kind(KeyCode::Char(' '), KeyModifiers::NONE, kind)
    }

    /// Send `events` of the space bar, each at its time in ms, and return where each leaves the
    /// pedal.
    fn pedal(mut mode: PedalKey, events: &[(u64, KeyEventKind)]) -> Vec<bool> {
        let start = Instant::now();
        let mut controls = PedalDroneControls::default();
        events
            .iter()
            .map(|&(ms, kind)| {
                let now = start + Duration::from_millis(ms);
                match super::handle_key(&controls, space(kind), &mut mode, now) {
                    Action::Set(next) => controls = next,
                    Action::None => {}
                    Action::Quit => panic!("quit"),
                }
                controls.positions[3] == 1.0
            })
            .collect()
    }

    #[test]
    fn the_pedal_is_down_while_the_space_bar_is_held() {
        use KeyEventKind::{Press, Release, Repeat};
        let events = [
            (0, Press),
            (500, Repeat),
            (530, Repeat),
            (600, Release),
            (650, Press),
            (700, Release),
        ];
        assert_eq!(
            pedal(PedalKey::Hold, &events),
            [true, true, true, false, true, false]
        );
    }

    #[test]
    fn without_releases_each_press_moves_the_pedal_and_auto_repeat_does_not() {
        use KeyEventKind::Press;
        // Held for a second with auto-repeat, then pressed again after a pause, twice.
        let mut events = vec![(0, Press), (500, Press)];
        events.extend((1..=10).map(|i| (500 + 50 * i, Press)));
        events.extend([(1700, Press), (2400, Press)]);
        let down = pedal(PedalKey::Toggle { last: None }, &events);
        assert_eq!(down[..12], [true; 12]);
        assert_eq!(down[12..], [false, true]);
    }

    #[test]
    fn the_space_bar_does_nothing_without_a_pedal() {
        assert_eq!(handle_key(&Controls::default(), press(' ')), Action::None);
        assert_eq!(
            handle_key(&ResonatorControls::default(), press(' ')),
            Action::None
        );
    }

    #[test]
    fn pedal_drone_keys_are_distinct_and_the_view_shows_the_pedal() {
        assert_eq!(
            PedalDroneControls::KEYS.len(),
            PedalDroneControls::PARAMS.len()
        );
        assert_eq!(PedalDroneControls::PARAMS[3].name, "gate");
        // From mid-travel, because the sustain's default is its maximum.
        let mid = PedalDroneControls {
            positions: [0.5; PEDAL_DRONE_KNOB_COUNT],
        };
        let mut seen = std::collections::HashSet::new();
        for (i, &(label, up, down)) in PedalDroneControls::KEYS.iter().enumerate() {
            assert!(label.len() <= 9, "{label}");
            if PedalDroneControls::PEDAL == Some(i) {
                continue;
            }
            assert!(seen.insert(up) && seen.insert(down), "{label}: key reused");
            let Action::Set(next) = handle_key(&mid, press(up)) else {
                panic!("{label}: {up} did nothing");
            };
            assert!(next.positions[i] > mid.positions[i], "{label}");
        }
        let c = PedalDroneControls::default();
        assert!(readout_line(&c, 3).ends_with("[space]  up"));
        let Action::Set(held) = handle_key(&c, press(' ')) else {
            panic!("space did nothing");
        };
        assert!(readout_line(&held, 3).ends_with("[space]  DOWN"));
        let toggle = PedalKey::Toggle { last: None };
        assert!(super::render_view(&c, "x", None, toggle, 80)
            .iter()
            .any(|l| l.contains("press again")));
        assert!(render_view(&c, "x", None)
            .iter()
            .any(|l| l.contains("while held")));
    }

    #[test]
    fn drone_echo_adds_the_echos_keys_to_the_drones() {
        type C = DroneEchoControls;
        let drone = PedalDroneControls::KEYS.len();
        assert_eq!(C::KEYS.len(), C::PARAMS.len());
        assert_eq!(C::KEYS[..drone], *PedalDroneControls::KEYS);
        assert_eq!(C::PARAMS[drone].name, "echo_on");
        let mid = C {
            positions: [0.5; asperitas_dsp::DRONE_ECHO_KNOB_COUNT],
        };
        let mut seen = std::collections::HashSet::new();
        for (i, &(label, up, down)) in C::KEYS.iter().enumerate() {
            assert!(label.len() <= 9, "{label}");
            assert!(seen.insert(up), "{label}: key reused");
            if up == down {
                continue;
            }
            assert!(seen.insert(down), "{label}: key reused");
            for (c, sign) in [(up, 1.0), (down, -1.0)] {
                let Action::Set(next) = handle_key(&mid, press(c)) else {
                    panic!("{label}: {c} did nothing");
                };
                let mut want = mid.clone();
                want.positions[i] += sign * COARSE_STEP;
                assert_eq!(next, want, "{label}");
            }
        }
    }

    #[test]
    fn one_key_switches_the_echo_off_and_on() {
        const ECHO: usize = 10;
        let on = DroneEchoControls::default();
        assert_eq!(readout_line(&on, ECHO), "echo      [1]  ON");
        let Action::Set(off) = handle_key(&on, press('1')) else {
            panic!("1 did nothing");
        };
        assert_eq!(readout_line(&off, ECHO), "echo      [1]  off");
        assert_eq!(handle_key(&off, press('1')), Action::Set(on.clone()));
        assert_eq!(handle_key(&off, press('!')), Action::Set(on));
        let held =
            KeyEvent::new_with_kind(KeyCode::Char('1'), KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(handle_key(&off, held), Action::None);
    }
}
