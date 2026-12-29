//! Host control protocol: the verbs a host sends the device, the replies it gets back, and the
//! dispatcher that tells a control record from an excerpt-install record.
//!
//! Control rides the same ordinary v1 `~` frames as excerpt install ([`crate::inbound`]), so
//! nothing about framing, CRC or backpressure is restated here. This module owns only the body
//! grammar and the routing decision. It touches no hardware and holds no knob state: the knob
//! table and range checks belong to the layer that applies a value, and the
//! firmware wiring lives in the firmware crate.
//!
//! # Why this module is not behind `log-usb`
//!
//! Same reason as [`crate::frame`] and [`crate::excerpt`]: pure byte arithmetic, so the default
//! feature `cargo test --workspace` proves the grammar and the router on the host.
//!
//! # Grammar (normative)
//!
//! Host to device, every body starts with `CTL ` (note the space; `EXC` is the excerpt prefix):
//!
//! ```text
//! CTL VER                      report firmware version
//! CTL RSN                      report the last reset reason
//! CTL RST                      restart the device
//! CTL SET k=<2 hex> v=<4 hex>  override knob k with value v (0x0000..=0xFFFF spans 0.0..=1.0)
//! CTL REL k=<2 hex>            release the override on knob k
//! CTL FX f=<2 hex> v=<4 hex>   rig effect stage f (00 bypass, 01 Asperitas patch, 02 resonator, 03 pedal drone); v is reserved
//! CTL PSAVE s=<2 hex>          save the resonator controls (defaults plus overrides) in preset slot s (rig)
//! CTL PSHOW s=<2 hex>          report preset slot s (rig)
//! ```
//!
//! Device to host:
//!
//! ```text
//! CTLR VER <text>              1..=32 printable ASCII characters, no space
//! CTLR RSN <token>             1..=16 characters from [a-z0-9_-]
//! CTLR OK <VER|RSN|RST|SET|REL|FX>   the verb was accepted
//! CTLR PRESET s=<2 hex> q=<8 hex> v=<8 hex per value>
//!                              PSAVE and PSHOW: slot s as read from flash, its sequence number q and
//!                              up to 20 values as IEEE 754 f32 bit patterns, in control-table order
//! CTLR ERR <code>              unknown-verb | malformed | bad-knob | bad-value | busy
//!                              | empty | corrupt | version
//! ```
//!
//! Hex is fixed width and lowercase, like the rest of the wire formats. Parsing is strict:
//! no trailing bytes, no extra spaces, no uppercase, no other widths. The knob id is an opaque
//! `u8` here; whether it names a real knob is `bad-knob`, decided where the table lives.
//!
//! # Rejection never changes state
//!
//! [`route`] hands the control consumer only a fully parsed [`Command`]. Anything else bumps a
//! [`ControlStats`] counter, is dropped, and yields a [`Reply::Error`] the caller may send back.

use crate::body::{BodyReader, BodyWriter};
use crate::counter::SaturatingCounter;

use crate::frame::MAX_BODY;
use crate::inbound::InboundRecord;

/// Prefix of every host-to-device control body.
pub const CMD_PREFIX: &[u8] = b"CTL ";
/// Prefix of every device-to-host reply body.
pub const REPLY_PREFIX: &[u8] = b"CTLR ";
/// Prefix shared by every excerpt-install body (`EXCSTART`, `EXCDATA`, `EXCEND`).
pub const EXCERPT_PREFIX: &[u8] = b"EXC";

/// Longest version text in a reply.
pub const VERSION_MAX: usize = 32;
/// Longest reset-reason token in a reply.
pub const REASON_MAX: usize = 16;

/// A body buffer, sized to the frame body budget.
pub type BodyBuf = [u8; MAX_BODY];

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why a body did not parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlError {
    /// The body does not carry the prefix this parser handles.
    NotControl,
    /// Right prefix, but the verb is not one this build knows.
    UnknownVerb,
    /// A known verb with a bad body; `at` is the offset where parsing gave up.
    Malformed { at: usize },
}

impl ControlError {
    /// The wire error code a device should answer with.
    pub fn code(self) -> ErrorCode {
        match self {
            ControlError::UnknownVerb | ControlError::NotControl => ErrorCode::UnknownVerb,
            ControlError::Malformed { .. } => ErrorCode::Malformed,
        }
    }
}

/// Error codes carried by `CTLR ERR`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    UnknownVerb,
    Malformed,
    /// Knob id not in the device's table. Produced by the layer that owns the table.
    BadKnob,
    /// Value not acceptable for the knob. Produced by the layer that applies it.
    BadValue,
    /// The device cannot take this command right now (the rig refuses an effect change while a
    /// capture is armed or dumping).
    Busy,
    /// The preset slot was never saved.
    Empty,
    /// The preset slot holds no intact record.
    Corrupt,
    /// The preset slot's records are of a format version this build does not read.
    Version,
}

impl ErrorCode {
    const ALL: [ErrorCode; 8] = [
        ErrorCode::UnknownVerb,
        ErrorCode::Malformed,
        ErrorCode::BadKnob,
        ErrorCode::BadValue,
        ErrorCode::Busy,
        ErrorCode::Empty,
        ErrorCode::Corrupt,
        ErrorCode::Version,
    ];

    fn token(self) -> &'static [u8] {
        match self {
            ErrorCode::UnknownVerb => b"unknown-verb",
            ErrorCode::Malformed => b"malformed",
            ErrorCode::BadKnob => b"bad-knob",
            ErrorCode::BadValue => b"bad-value",
            ErrorCode::Busy => b"busy",
            ErrorCode::Empty => b"empty",
            ErrorCode::Corrupt => b"corrupt",
            ErrorCode::Version => b"version",
        }
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// A host-to-device control command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    GetVersion,
    GetResetReason,
    Restart,
    OverrideSet {
        knob: u8,
        value: u16,
    },
    OverrideRelease {
        knob: u8,
    },
    /// Select the rig's effect stage `fx` (opaque code here; the rig knows bypass and patch) with a
    /// `0..=0xFFFF` value the rig currently ignores.
    ReplayFx {
        fx: u8,
        value: u16,
    },
    /// Save the resonator controls in preset slot `slot`.
    PresetSave {
        slot: u8,
    },
    /// Report preset slot `slot`.
    PresetShow {
        slot: u8,
    },
}

/// The verb of a [`Command`], also what `CTLR OK` echoes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Version,
    ResetReason,
    Restart,
    Set,
    Release,
    Fx,
    PresetSave,
    PresetShow,
}

impl Verb {
    const ALL: [Verb; 8] = [
        Verb::Version,
        Verb::ResetReason,
        Verb::Restart,
        Verb::Set,
        Verb::Release,
        Verb::Fx,
        Verb::PresetSave,
        Verb::PresetShow,
    ];

    fn token(self) -> &'static [u8] {
        match self {
            Verb::Version => b"VER",
            Verb::ResetReason => b"RSN",
            Verb::Restart => b"RST",
            Verb::Set => b"SET",
            Verb::Release => b"REL",
            Verb::Fx => b"FX",
            Verb::PresetSave => b"PSAVE",
            Verb::PresetShow => b"PSHOW",
        }
    }
}

impl Command {
    /// The verb this command carries.
    pub fn verb(&self) -> Verb {
        match self {
            Command::GetVersion => Verb::Version,
            Command::GetResetReason => Verb::ResetReason,
            Command::Restart => Verb::Restart,
            Command::OverrideSet { .. } => Verb::Set,
            Command::OverrideRelease { .. } => Verb::Release,
            Command::ReplayFx { .. } => Verb::Fx,
            Command::PresetSave { .. } => Verb::PresetSave,
            Command::PresetShow { .. } => Verb::PresetShow,
        }
    }

    /// Write the body into `dst`, returning its length.
    pub fn encode(&self, dst: &mut BodyBuf) -> usize {
        let mut w = BodyWriter::new(dst);
        w.put(CMD_PREFIX);
        w.put(self.verb().token());
        match *self {
            Command::OverrideSet { knob, value } => {
                w.put(b" k=");
                w.hex(u32::from(knob), 2);
                w.put(b" v=");
                w.hex(u32::from(value), 4);
            }
            Command::OverrideRelease { knob } => {
                w.put(b" k=");
                w.hex(u32::from(knob), 2);
            }
            Command::ReplayFx { fx, value } => {
                w.put(b" f=");
                w.hex(u32::from(fx), 2);
                w.put(b" v=");
                w.hex(u32::from(value), 4);
            }
            Command::PresetSave { slot } | Command::PresetShow { slot } => {
                w.put(b" s=");
                w.hex(u32::from(slot), 2);
            }
            _ => {}
        }
        w.filled()
    }
}

/// Parse a host-to-device control body strictly.
pub fn parse_command(body: &[u8]) -> Result<Command, ControlError> {
    let rest = body
        .strip_prefix(CMD_PREFIX)
        .ok_or(ControlError::NotControl)?;
    let at = CMD_PREFIX.len();
    let verb_len = rest.iter().position(|&b| b == b' ').unwrap_or(rest.len());
    let (verb, args) = rest.split_at(verb_len);
    let verb = Verb::ALL
        .into_iter()
        .find(|v| v.token() == verb)
        .ok_or(ControlError::UnknownVerb)?;
    let mut r = BodyReader::new(args);
    // Offsets in errors count from the start of the whole body, not from the arguments.
    let args_at = at + verb_len;
    let field = |r: &mut BodyReader<'_>, label: &[u8], digits: usize| {
        r.labelled_hex(label, digits)
            .ok_or(ControlError::Malformed { at: args_at + r.at })
    };
    let cmd = match verb {
        Verb::Version => Command::GetVersion,
        Verb::ResetReason => Command::GetResetReason,
        Verb::Restart => Command::Restart,
        Verb::Set => {
            let knob = field(&mut r, b" k=", 2)? as u8;
            let value = field(&mut r, b" v=", 4)? as u16;
            Command::OverrideSet { knob, value }
        }
        Verb::Release => Command::OverrideRelease {
            knob: field(&mut r, b" k=", 2)? as u8,
        },
        Verb::Fx => {
            let fx = field(&mut r, b" f=", 2)? as u8;
            let value = field(&mut r, b" v=", 4)? as u16;
            Command::ReplayFx { fx, value }
        }
        Verb::PresetSave => Command::PresetSave {
            slot: field(&mut r, b" s=", 2)? as u8,
        },
        Verb::PresetShow => Command::PresetShow {
            slot: field(&mut r, b" s=", 2)? as u8,
        },
    };
    if !r.is_empty() {
        return Err(ControlError::Malformed { at: args_at + r.at });
    }
    Ok(cmd)
}

// ---------------------------------------------------------------------------
// Replies
// ---------------------------------------------------------------------------

/// A fixed-capacity ASCII string for reply payloads, validated on construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Text<const N: usize> {
    len: u8,
    bytes: [u8; N],
}

/// Why a [`Text`] was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadText;

impl<const N: usize> Text<N> {
    fn new(s: &[u8], ok: impl Fn(u8) -> bool) -> Result<Self, BadText> {
        if s.is_empty() || s.len() > N || !s.iter().all(|&b| ok(b)) {
            return Err(BadText);
        }
        let mut bytes = [0u8; N];
        bytes[..s.len()].copy_from_slice(s);
        Ok(Self {
            len: s.len() as u8,
            bytes,
        })
    }

    /// The text bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

/// Firmware version text: printable ASCII without space.
pub type VersionText = Text<VERSION_MAX>;
/// Reset-reason token: `[a-z0-9_-]`.
pub type ReasonText = Text<REASON_MAX>;

fn is_version_byte(b: u8) -> bool {
    (0x21..=0x7e).contains(&b)
}

fn is_reason_byte(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
}

impl VersionText {
    /// Validate version text.
    pub fn version(s: &[u8]) -> Result<Self, BadText> {
        Self::new(s, is_version_byte)
    }
}

impl ReasonText {
    /// Validate a reset-reason token.
    pub fn reason(s: &[u8]) -> Result<Self, BadText> {
        Self::new(s, is_reason_byte)
    }
}

/// Most values a `CTLR PRESET` reply carries.
pub const PRESET_REPLY_VALUES: usize = 20;
// `CTLR PRESET s=00 q=00000000 v=` and eight hex digits per value.
const _: () = assert!(30 + 8 * PRESET_REPLY_VALUES <= MAX_BODY);

/// A preset slot as `CTLR PRESET` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresetReport {
    pub slot: u8,
    pub seq: u32,
    count: u8,
    bits: [u32; PRESET_REPLY_VALUES],
}

impl PresetReport {
    /// Report `values`, dropping any past [`PRESET_REPLY_VALUES`].
    pub fn new(slot: u8, seq: u32, values: &[f32]) -> Self {
        let mut bits = [0; PRESET_REPLY_VALUES];
        let count = values.len().min(PRESET_REPLY_VALUES);
        for (b, v) in bits.iter_mut().zip(values) {
            *b = v.to_bits();
        }
        Self {
            slot,
            seq,
            count: count as u8,
            bits,
        }
    }

    /// The values' bit patterns.
    pub fn bits(&self) -> &[u32] {
        &self.bits[..usize::from(self.count)]
    }

    fn parse(arg: &[u8]) -> Option<Self> {
        let mut r = BodyReader::new(arg);
        let slot = r.labelled_hex(b"s=", 2)? as u8;
        let seq = r.labelled_hex(b" q=", 8)?;
        r.literal(b" v=")?;
        let mut bits = [0; PRESET_REPLY_VALUES];
        let mut count = 0;
        while !r.is_empty() {
            *bits.get_mut(count)? = r.hex(8)?;
            count += 1;
        }
        Some(Self {
            slot,
            seq,
            count: count as u8,
            bits,
        })
    }
}

/// A device-to-host reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Version(VersionText),
    ResetReason(ReasonText),
    Ok(Verb),
    Preset(PresetReport),
    Error(ErrorCode),
}

impl Reply {
    /// Write the body into `dst`, returning its length.
    pub fn encode(&self, dst: &mut BodyBuf) -> usize {
        let mut w = BodyWriter::new(dst);
        w.put(REPLY_PREFIX);
        match self {
            Reply::Version(t) => {
                w.put(b"VER ");
                w.put(t.as_bytes());
            }
            Reply::ResetReason(t) => {
                w.put(b"RSN ");
                w.put(t.as_bytes());
            }
            Reply::Ok(v) => {
                w.put(b"OK ");
                w.put(v.token());
            }
            Reply::Preset(p) => {
                w.put(b"PRESET s=");
                w.hex(u32::from(p.slot), 2);
                w.put(b" q=");
                w.hex(p.seq, 8);
                w.put(b" v=");
                for &b in p.bits() {
                    w.hex(b, 8);
                }
            }
            Reply::Error(c) => {
                w.put(b"ERR ");
                w.put(c.token());
            }
        }
        w.filled()
    }
}

/// Parse a device-to-host reply body strictly.
pub fn parse_reply(body: &[u8]) -> Result<Reply, ControlError> {
    let rest = body
        .strip_prefix(REPLY_PREFIX)
        .ok_or(ControlError::NotControl)?;
    let bad = |at: usize| ControlError::Malformed { at };
    let sp = rest
        .iter()
        .position(|&b| b == b' ')
        .ok_or(bad(REPLY_PREFIX.len() + rest.len()))?;
    let (kind, arg) = (&rest[..sp], &rest[sp + 1..]);
    let at = REPLY_PREFIX.len() + sp + 1;
    match kind {
        b"VER" => VersionText::version(arg)
            .map(Reply::Version)
            .map_err(|_| bad(at)),
        b"RSN" => ReasonText::reason(arg)
            .map(Reply::ResetReason)
            .map_err(|_| bad(at)),
        b"OK" => Verb::ALL
            .into_iter()
            .find(|v| v.token() == arg)
            .map(Reply::Ok)
            .ok_or(bad(at)),
        b"PRESET" => PresetReport::parse(arg).map(Reply::Preset).ok_or(bad(at)),
        b"ERR" => ErrorCode::ALL
            .into_iter()
            .find(|c| c.token() == arg)
            .map(Reply::Error)
            .ok_or(bad(at)),
        _ => Err(ControlError::UnknownVerb),
    }
}

// ---------------------------------------------------------------------------
// Dispatcher
// ---------------------------------------------------------------------------

/// Where a record belongs, decided by prefix alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Routed<'a> {
    /// An excerpt-install body, untouched; `excerpt::parse_record` stays its only interpreter.
    Excerpt(&'a [u8]),
    /// A control body, parsed.
    Control(Result<Command, ControlError>),
    /// Neither prefix.
    Unknown,
}

/// Classify one inbound record.
pub fn dispatch(rec: &InboundRecord) -> Routed<'_> {
    let body = rec.body();
    if body.starts_with(EXCERPT_PREFIX) {
        Routed::Excerpt(body)
    } else if body.starts_with(CMD_PREFIX) {
        Routed::Control(parse_command(body))
    } else {
        Routed::Unknown
    }
}

/// Counters for records the router refused. Cumulative since boot, saturating.
#[derive(Debug, Default)]
pub struct ControlStats {
    unknown_verbs: SaturatingCounter,
    malformed: SaturatingCounter,
}

/// One read of [`ControlStats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ControlCounters {
    /// Unknown control verbs and records with neither known prefix.
    pub unknown_verbs: u32,
    /// Known verbs with a malformed body.
    pub malformed: u32,
}

/// The device's control counters.
pub static CONTROL: ControlStats = ControlStats::new();

impl ControlStats {
    /// Zeroed, as at boot.
    pub const fn new() -> Self {
        Self {
            unknown_verbs: SaturatingCounter::new(),
            malformed: SaturatingCounter::new(),
        }
    }

    /// Both counters in one read.
    pub fn snapshot(&self) -> ControlCounters {
        ControlCounters {
            unknown_verbs: self.unknown_verbs.load(),
            malformed: self.malformed.load(),
        }
    }
}

/// Route one record to its consumer.
///
/// Excerpt bodies go to `on_excerpt` byte-for-byte unchanged. A fully parsed command goes to
/// `on_control`. Anything else is counted in `stats`, ignored, and returned as the
/// [`Reply::Error`] to send back; `None` means the record was routed.
pub fn route(
    rec: &InboundRecord,
    stats: &ControlStats,
    on_excerpt: impl FnOnce(&[u8]),
    on_control: impl FnOnce(Command),
) -> Option<Reply> {
    match dispatch(rec) {
        Routed::Excerpt(body) => {
            on_excerpt(body);
            None
        }
        Routed::Control(Ok(cmd)) => {
            on_control(cmd);
            None
        }
        Routed::Control(Err(e)) => {
            match e {
                ControlError::Malformed { .. } => stats.malformed.bump(),
                _ => stats.unknown_verbs.bump(),
            }
            Some(Reply::Error(e.code()))
        }
        Routed::Unknown => {
            stats.unknown_verbs.bump();
            Some(Reply::Error(ErrorCode::UnknownVerb))
        }
    }
}

// ---------------------------------------------------------------------------
// Reset reason (STM32H7 RCC_RSR)
// ---------------------------------------------------------------------------

/// Map an STM32H7 `RCC_RSR` value to the token `CTLR RSN` reports.
///
/// Several flags are set together on one reset, so the choice is by priority, most specific
/// cause first: a power-on reset also sets BORRSTF and PINRSTF, and a software reset also sets
/// PINRSTF (the reset is driven out through NRST). Reading PINRSTF first would label every
/// restart "pin". Bits per RM0433 RCC_RSR: 17 CPURSTF, 21 BORRSTF, 22 PINRSTF, 23 PORRSTF,
/// 24 SFTRSTF, 26 IWDG1RSTF, 28 WWDG1RSTF, 30 LPWRRSTF. No cause flag set (cleared by a
/// bootloader before our code ran) is `unknown`.
pub fn reset_reason_from_rsr(rsr: u32) -> ReasonText {
    const PORRSTF: u32 = 1 << 23;
    const BORRSTF: u32 = 1 << 21;
    const IWDG1RSTF: u32 = 1 << 26;
    const WWDG1RSTF: u32 = 1 << 28;
    const LPWRRSTF: u32 = 1 << 30;
    const SFTRSTF: u32 = 1 << 24;
    const PINRSTF: u32 = 1 << 22;
    let token: &[u8] = if rsr & PORRSTF != 0 {
        b"power-on"
    } else if rsr & BORRSTF != 0 {
        b"brown-out"
    } else if rsr & IWDG1RSTF != 0 {
        b"iwdg"
    } else if rsr & WWDG1RSTF != 0 {
        b"wwdg"
    } else if rsr & LPWRRSTF != 0 {
        b"low-power"
    } else if rsr & SFTRSTF != 0 {
        b"software"
    } else if rsr & PINRSTF != 0 {
        b"pin"
    } else {
        b"unknown"
    };
    ReasonText::reason(token).unwrap_or_else(|_| ReasonText::reason(b"unknown").unwrap())
}

/// Convert a level in `0.0..=1.0` to the wire value `0x0000..=0xFFFF` carried by `CTL SET`.
/// `None` when the level is outside the range or NaN: out of range is rejected, never clamped,
/// because a clamped sweep would silently test something else.
pub fn level_to_wire(x: f64) -> Option<u16> {
    if !(0.0..=1.0).contains(&x) {
        return None;
    }
    // `as` truncates; adding 0.5 rounds half up, and the crate is no_std so `f64::round` is unavailable.
    Some((x * f64::from(u16::MAX) + 0.5) as u16)
}

/// Convert a `CTL SET` wire value back to the level `0.0..=1.0` the firmware applies. The
/// firmware and every host-side model of it share this one expression so they stay bit-identical.
pub fn wire_to_level(v: u16) -> f32 {
    f32::from(v) / f32::from(u16::MAX)
}

#[cfg(test)]
mod tests {
    #[test]
    fn level_wire_mapping() {
        assert_eq!(level_to_wire(0.0), Some(0));
        assert_eq!(level_to_wire(1.0), Some(u16::MAX));
        for bad in [-0.001, 1.001, f64::NAN, f64::INFINITY] {
            assert_eq!(level_to_wire(bad), None);
        }
        for v in 0..=u16::MAX {
            assert_eq!(
                wire_to_level(v).to_bits(),
                (f32::from(v) / 65535.0).to_bits()
            );
            assert_eq!(level_to_wire(f64::from(wire_to_level(v))), Some(v));
        }
    }

    use super::*;
    use crate::excerpt;
    use crate::frame::{encode, Decoder, MAX_FRAME};
    use log::Level;
    use proptest::prelude::*;

    #[test]
    fn reset_reason_prefers_specific_cause() {
        let r = |v| reset_reason_from_rsr(v).as_bytes().to_vec();
        assert_eq!(r((1 << 23) | (1 << 22) | (1 << 21)), b"power-on");
        assert_eq!(r((1 << 24) | (1 << 22)), b"software");
        assert_eq!(r(1 << 22), b"pin");
        assert_eq!(r((1 << 26) | (1 << 22)), b"iwdg");
        assert_eq!(r(1 << 28), b"wwdg");
        assert_eq!(r(1 << 30), b"low-power");
        assert_eq!(r(1 << 21), b"brown-out");
        assert_eq!(r(0), b"unknown");
        assert_eq!(r(1 << 17), b"unknown");
    }

    fn command() -> impl Strategy<Value = Command> {
        prop_oneof![
            Just(Command::GetVersion),
            Just(Command::GetResetReason),
            Just(Command::Restart),
            (any::<u8>(), any::<u16>())
                .prop_map(|(knob, value)| Command::OverrideSet { knob, value }),
            any::<u8>().prop_map(|knob| Command::OverrideRelease { knob }),
            (any::<u8>(), any::<u16>()).prop_map(|(fx, value)| Command::ReplayFx { fx, value }),
            any::<u8>().prop_map(|slot| Command::PresetSave { slot }),
            any::<u8>().prop_map(|slot| Command::PresetShow { slot }),
        ]
    }

    fn reply() -> impl Strategy<Value = Reply> {
        prop_oneof![
            proptest::collection::vec(0x21u8..=0x7e, 1..=VERSION_MAX)
                .prop_map(|v| Reply::Version(VersionText::version(&v).unwrap())),
            proptest::collection::vec(
                prop_oneof![b'a'..=b'z', b'0'..=b'9', Just(b'_'), Just(b'-')],
                1..=REASON_MAX
            )
            .prop_map(|v| Reply::ResetReason(ReasonText::reason(&v).unwrap())),
            proptest::sample::select(Verb::ALL.to_vec()).prop_map(Reply::Ok),
            proptest::sample::select(ErrorCode::ALL.to_vec()).prop_map(Reply::Error),
            (
                any::<u8>(),
                any::<u32>(),
                proptest::collection::vec(
                    any::<u32>().prop_map(f32::from_bits),
                    0..=PRESET_REPLY_VALUES
                )
            )
                .prop_map(|(slot, seq, v)| Reply::Preset(PresetReport::new(slot, seq, &v))),
        ]
    }

    fn inbound(body: &[u8]) -> InboundRecord {
        let mut buf = [0u8; MAX_FRAME];
        let n = encode(Level::Info, 3, 9, body, &mut buf).len;
        let mut dec = Decoder::new();
        dec.push(&buf[..n]);
        let out = dec.next_record().map(|r| InboundRecord::from_record(&r));
        out.expect("record decodes")
    }

    proptest! {
        #[test]
        fn command_round_trips(c in command()) {
            let mut b = [0u8; MAX_BODY];
            let n = c.encode(&mut b);
            prop_assert_eq!(parse_command(&b[..n]), Ok(c));
        }

        #[test]
        fn reply_round_trips(r in reply()) {
            let mut b = [0u8; MAX_BODY];
            let n = r.encode(&mut b);
            prop_assert_eq!(parse_reply(&b[..n]), Ok(r));
        }

        #[test]
        fn command_survives_the_frame_path(c in command()) {
            let mut b = [0u8; MAX_BODY];
            let n = c.encode(&mut b);
            let rec = inbound(&b[..n]);
            prop_assert_eq!(dispatch(&rec), Routed::Control(Ok(c)));
        }

        #[test]
        fn arbitrary_bytes_never_panic(body in proptest::collection::vec(any::<u8>(), 0..=MAX_BODY)) {
            let _ = parse_command(&body);
            let _ = parse_reply(&body);
        }

        #[test]
        fn mutated_valid_bodies_never_panic(c in command(), i in 0usize..32, x in any::<u8>()) {
            let mut b = [0u8; MAX_BODY];
            let n = c.encode(&mut b);
            b[i % n] = x;
            let _ = parse_command(&b[..n]);
            let _ = parse_command(&b[..i % n]);
        }
    }

    #[test]
    fn fx_parses_and_existing_verbs_are_unchanged() {
        assert_eq!(
            parse_command(b"CTL FX f=02 v=8000"),
            Ok(Command::ReplayFx {
                fx: 2,
                value: 0x8000
            })
        );
        assert_eq!(
            parse_command(b"CTL SET k=01 v=ffff"),
            Ok(Command::OverrideSet {
                knob: 1,
                value: 0xffff
            })
        );
        assert_eq!(parse_command(b"CTL VER"), Ok(Command::GetVersion));
        let mut b = [0u8; MAX_BODY];
        let n = Reply::Error(ErrorCode::Busy).encode(&mut b);
        assert_eq!(&b[..n], b"CTLR ERR busy");
    }

    #[test]
    fn adversarial_commands_are_rejected() {
        let cases: &[&[u8]] = &[
            b"",
            b"CTL",
            b"CTL ",
            b"CTL VER ",
            b"CTL VERX",
            b"CTL RST extra",
            b"CTL SET",
            b"CTL SET k=0",
            b"CTL SET k=01",
            b"CTL SET k=01 v=",
            b"CTL SET k=01 v=fff",
            b"CTL SET k=01 v=fffff",
            b"CTL SET k=01 v=FFFF",
            b"CTL SET k=1g v=ffff",
            b"CTL SET k=001 v=ffff",
            b"CTL SET k=01 v=ffff ",
            b"CTL SET k=01  v=ffff",
            b"CTL SET v=ffff k=01",
            b"CTL SET k=01 v=-123",
            b"CTL SET k=01 v=1.5",
            b"CTL FX",
            b"CTL FX f=01",
            b"CTL FX f=01 v=fff",
            b"CTL FX f=01 v=FFFF",
            b"CTL FX v=ffff f=01",
            b"CTL FX k=01 v=ffff",
            b"CTL FX f=01 v=ffff ",
            b"CTL REL",
            b"CTL PSAVE",
            b"CTL PSAVE s=0",
            b"CTL PSAVE s=000",
            b"CTL PSHOW s=0A",
            b"CTL PSHOW s=00 ",
            b"CTL REL k=zz",
            b"CTL REL k=01 v=0000",
            b"ctl VER",
            "CTL SET k=0\u{e9} v=ffff".as_bytes(),
            b"CTL \xff\xfe",
            b"CTLR OK VER",
        ];
        for c in cases {
            assert!(parse_command(c).is_err(), "accepted {:?}", c);
        }
        let big = [b'A'; MAX_BODY];
        assert!(parse_command(&big).is_err());
        let mut long = *b"CTL SET k=01 v=ffff";
        assert!(parse_command(&long).is_ok());
        long[0] = b'X';
        assert_eq!(parse_command(&long), Err(ControlError::NotControl));
    }

    #[test]
    fn adversarial_replies_are_rejected() {
        let cases: &[&[u8]] = &[
            b"",
            b"CTLR",
            b"CTLR VER",
            b"CTLR VER ",
            b"CTLR VER a b",
            b"CTLR RSN UPPER",
            b"CTLR RSN ",
            b"CTLR OK",
            b"CTLR OK XXX",
            b"CTLR OK VER ",
            b"CTLR ERR nope",
            b"CTLR ERR",
            b"CTLR PRESET s=00 q=00000000",
            b"CTLR PRESET s=00 q=00000000 v=0000000",
            b"CTLR PRESET s=00 q=00000000 v=00000000 ",
            b"CTLR WHAT x",
            "CTLR VER v\u{e9}".as_bytes(),
        ];
        for c in cases {
            assert!(parse_reply(c).is_err(), "accepted {:?}", c);
        }
        assert!(VersionText::version(&[b'a'; VERSION_MAX + 1]).is_err());
        assert!(ReasonText::reason(&[b'a'; REASON_MAX + 1]).is_err());
    }

    #[test]
    fn excerpt_records_reach_the_excerpt_consumer_unchanged() {
        let bodies: [&[u8]; 3] = [
            b"EXCSTART slot=00 name=kick bytes=000100 crc16=beef",
            b"EXCDATA i=0000 b64=AAAA",
            b"EXCEND",
        ];
        // Anything excerpt::parse_record owns routes to the excerpt side.
        for body in bodies {
            assert!(!matches!(
                excerpt::parse_record(body),
                Err(excerpt::RecordError::NotExcerpt)
            ));
            let rec = inbound(body);
            let stats = ControlStats::new();
            let mut seen: Option<([u8; MAX_BODY], usize)> = None;
            let reply = route(
                &rec,
                &stats,
                |b| {
                    let mut a = [0u8; MAX_BODY];
                    a[..b.len()].copy_from_slice(b);
                    seen = Some((a, b.len()));
                },
                |_| panic!("excerpt must not reach control"),
            );
            assert_eq!(reply, None);
            let (a, n) = seen.unwrap();
            assert_eq!(&a[..n], body);
            assert_eq!(stats.snapshot(), ControlCounters::default());
        }
    }

    #[test]
    fn control_reaches_control_and_rejects_are_counted_without_effect() {
        let stats = ControlStats::new();
        let mut applied = 0;

        let ok = inbound(b"CTL SET k=02 v=8000");
        let r = route(
            &ok,
            &stats,
            |_| panic!("not excerpt"),
            |c| {
                assert_eq!(
                    c,
                    Command::OverrideSet {
                        knob: 2,
                        value: 0x8000
                    }
                );
                applied += 1;
            },
        );
        assert_eq!((r, applied), (None, 1));

        let cases: [(&[u8], ErrorCode); 4] = [
            (b"CTL FLY", ErrorCode::UnknownVerb),
            (b"CTL SET k=zz v=0000", ErrorCode::Malformed),
            (b"hello", ErrorCode::UnknownVerb),
            (b"CTL RST junk", ErrorCode::Malformed),
        ];
        for (body, code) in cases {
            let rec = inbound(body);
            let r = route(
                &rec,
                &stats,
                |_| panic!("not excerpt"),
                |_| panic!("state change on a rejected record"),
            );
            assert_eq!(r, Some(Reply::Error(code)));
        }
        assert_eq!(applied, 1);
        assert_eq!(
            stats.snapshot(),
            ControlCounters {
                unknown_verbs: 2,
                malformed: 2
            }
        );
    }
}
