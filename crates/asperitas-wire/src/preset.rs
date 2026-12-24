//! Control presets in QSPI flash: where they live, the record one copy holds, and which of a
//! slot's two copies to load or overwrite.
//!
//! Everything here is byte arithmetic with no hardware type and no knowledge of what the values
//! mean. The firmware does the flash I/O and maps values to controls.
//!
//! # Storage layout (normative)
//!
//! [`SLOT_COUNT`] slots of [`COPIES`] sectors each, from [`PRESET_AREA_START`]: 64 KiB, ending
//! where the excerpt area begins ([`crate::excerpt::EXCERPT_AREA_START`]). The area is a 64 KiB
//! block of its own because the bootloader's DFU erases 64 KiB blocks: installing an app image,
//! which ends below the area, cannot erase into it. `scripts/check-image-load-addresses.sh` refuses
//! an image that reaches [`PRESET_AREA_START`].
//!
//! # Record (normative)
//!
//! At the start of a copy's sector, little-endian:
//!
//! | offset | width | field |
//! |---|---|---|
//! | 0 | 4 | magic `ASPP` |
//! | 4 | 2 | version, [`VERSION`] |
//! | 6 | 1 | value count `n`, at most [`MAX_VALUES`] |
//! | 7 | 1 | 0 in every version |
//! | 8 | 4 | sequence number; the higher of a slot's two copies is the current one |
//! | 12 | 4n | values, `f32`, in real units (Hz, ms, ...), in the control table's order |
//! | 12 + 4n | 2 | CRC-16/CCITT-FALSE of everything before it |
//!
//! Every version keeps the magic, the version field and the zero byte where they are. The zero byte
//! is how a write cut inside the header (which leaves `0xFF` behind it) is told apart from a record
//! of another version.
//!
//! Values are real units rather than normalised knob positions so that a change of a control's
//! range does not move a stored sound. The control table is append-only, so a record with fewer
//! values than the table is an older one and the missing tail takes its defaults.
//!
//! # Power safety
//!
//! A save writes the copy that does not hold the current record, so a cut during its erase or
//! program leaves the previous preset loadable.

use crate::excerpt::{BOOTLOADER_END, EXCERPT_AREA_START, SECTOR};
use crate::frame::crc16_ccitt;

/// First byte of the preset area.
pub const PRESET_AREA_START: u32 = 0x0F_0000;

/// Number of preset slots.
pub const SLOT_COUNT: u8 = 8;

/// Copies per slot, one sector each.
pub const COPIES: usize = 2;

/// One past the last byte of the preset area.
pub const PRESET_AREA_END: u32 = PRESET_AREA_START + SLOT_COUNT as u32 * COPIES as u32 * SECTOR;

/// Record format version this build writes and reads.
pub const VERSION: u16 = 1;

/// Most values one record holds.
pub const MAX_VALUES: usize = 32;

const MAGIC: [u8; 4] = *b"ASPP";
const HEADER_LEN: usize = 12;
const CRC_LEN: usize = 2;

/// Longest record: what a reader reads from the start of a copy.
pub const RECORD_MAX: usize = HEADER_LEN + 4 * MAX_VALUES + CRC_LEN;

const _: () = assert!(PRESET_AREA_START >= BOOTLOADER_END);
const _: () = assert!(PRESET_AREA_END <= EXCERPT_AREA_START);
const _: () = assert!(PRESET_AREA_START.is_multiple_of(0x1_0000));
const _: () = assert!(RECORD_MAX <= SECTOR as usize);

/// Address of copy `copy` of `slot`, or `None` if either does not exist.
pub const fn copy_address(slot: u8, copy: usize) -> Option<u32> {
    if slot >= SLOT_COUNT || copy >= COPIES {
        return None;
    }
    Some(PRESET_AREA_START + (slot as u32 * COPIES as u32 + copy as u32) * SECTOR)
}

/// A decoded record.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Record {
    pub seq: u32,
    count: u8,
    values: [f32; MAX_VALUES],
}

impl Record {
    /// A record of `values`, or `None` for more than [`MAX_VALUES`].
    pub fn new(seq: u32, values: &[f32]) -> Option<Self> {
        let mut all = [0.0; MAX_VALUES];
        all.get_mut(..values.len())?.copy_from_slice(values);
        Some(Self {
            seq,
            count: values.len() as u8,
            values: all,
        })
    }

    pub fn values(&self) -> &[f32] {
        &self.values[..usize::from(self.count)]
    }

    /// Write the record into `dst`, returning its length.
    pub fn encode(&self, dst: &mut [u8; RECORD_MAX]) -> usize {
        dst[..4].copy_from_slice(&MAGIC);
        dst[4..6].copy_from_slice(&VERSION.to_le_bytes());
        dst[6] = self.count;
        dst[7] = 0;
        dst[8..HEADER_LEN].copy_from_slice(&self.seq.to_le_bytes());
        let mut end = HEADER_LEN;
        for v in self.values() {
            dst[end..end + 4].copy_from_slice(&v.to_le_bytes());
            end += 4;
        }
        let crc = crc16_ccitt(&dst[..end]);
        dst[end..end + CRC_LEN].copy_from_slice(&crc.to_le_bytes());
        end + CRC_LEN
    }

    /// Read a record from the start of a copy. `bytes` may run on past the record; [`RECORD_MAX`]
    /// bytes always suffice.
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        if bytes.iter().all(|&b| b == 0xFF) {
            return Err(DecodeError::Blank);
        }
        let header = bytes.get(..HEADER_LEN).ok_or(DecodeError::Corrupt)?;
        if header[..4] != MAGIC || header[7] != 0 {
            return Err(DecodeError::Corrupt);
        }
        let version = u16::from_le_bytes([header[4], header[5]]);
        if version != VERSION {
            // Another version's layout is unknown, so nothing past this field is interpreted.
            return Err(DecodeError::Version(version));
        }
        let count = usize::from(header[6]);
        if count > MAX_VALUES {
            return Err(DecodeError::Corrupt);
        }
        let end = HEADER_LEN + 4 * count;
        let record = bytes.get(..end + CRC_LEN).ok_or(DecodeError::Corrupt)?;
        if crc16_ccitt(&record[..end]).to_le_bytes() != record[end..] {
            return Err(DecodeError::Corrupt);
        }
        let mut values = [0.0; MAX_VALUES];
        for (v, chunk) in values
            .iter_mut()
            .zip(record[HEADER_LEN..end].chunks_exact(4))
        {
            *v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        Ok(Self {
            seq: u32::from_le_bytes([header[8], header[9], header[10], header[11]]),
            count: header[6],
            values,
        })
    }
}

/// Why one copy holds no record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Erased flash.
    Blank,
    /// Something is there, but it is not an intact record.
    Corrupt,
    /// A record of a format version this build does not read.
    Version(u16),
}

/// Why a slot has nothing to load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// No such slot.
    Slot,
    /// Never saved.
    Empty,
    /// Written, but neither copy is intact.
    Corrupt,
    /// The only records are of another format version.
    Version(u16),
}

/// The record to load from a slot's two copies, and the copy and sequence number the next save
/// uses.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pick {
    pub current: Result<Record, LoadError>,
    pub write_copy: usize,
    pub write_seq: u32,
}

/// Choose between a slot's copies. The newer intact record wins; sequence numbers compare with
/// wrap-around.
pub fn pick(copies: [Result<Record, DecodeError>; COPIES]) -> Pick {
    let newest = match copies {
        [Ok(a), Ok(b)] if (b.seq.wrapping_sub(a.seq) as i32) > 0 => Some((1, b)),
        [Ok(a), _] => Some((0, a)),
        [_, Ok(b)] => Some((1, b)),
        _ => None,
    };
    if let Some((copy, record)) = newest {
        return Pick {
            current: Ok(record),
            write_copy: 1 - copy,
            write_seq: record.seq.wrapping_add(1),
        };
    }
    let error = match copies {
        [Err(DecodeError::Blank), Err(DecodeError::Blank)] => LoadError::Empty,
        [Err(DecodeError::Version(v)), _] | [_, Err(DecodeError::Version(v))] => {
            LoadError::Version(v)
        }
        _ => LoadError::Corrupt,
    };
    Pick {
        current: Err(error),
        write_copy: 0,
        write_seq: 1,
    }
}
