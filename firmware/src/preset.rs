//! Control presets on the board: save and load the resonator controls in QSPI flash. The layout,
//! record and two-copy rule are `asperitas_wire::preset`; this module adds the flash I/O and the
//! mapping to controls.
//!
//! A save erases one 4 KiB sector, which takes tens of milliseconds, all of it awaited: the caller's
//! executor runs other tasks, and an audio callback at a higher priority is not delayed.

use asperitas_dsp::resonator_controls::ResonatorControls;
use asperitas_dsp::RESONATOR_KNOB_COUNT;
use asperitas_wire::excerpt::SECTOR;
use asperitas_wire::preset::{
    copy_address, pick, LoadError, Pick, Record, COPIES, MAX_VALUES, PRESET_AREA_END,
    PRESET_AREA_START, RECORD_MAX,
};

use crate::flash::AsyncFlash;

const _: () = assert!(RESONATOR_KNOB_COUNT <= MAX_VALUES);

/// Why a preset was not saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveError {
    /// No such slot.
    Slot,
    /// The record did not read back as written. The previous preset is untouched.
    Verify,
    /// The chip did not finish an erase or program in time. The previous preset is untouched.
    Timeout,
}

/// Read both copies of `slot` and choose between them.
async fn scan(flash: &mut AsyncFlash, slot: u8) -> Option<Pick> {
    let mut copies = [Err(asperitas_wire::preset::DecodeError::Blank); COPIES];
    let mut bytes = [0u8; RECORD_MAX];
    for (copy, out) in copies.iter_mut().enumerate() {
        flash
            .read_async(copy_address(slot, copy)?, &mut bytes)
            .await;
        *out = Record::decode(&bytes);
    }
    Some(pick(copies))
}

/// The current record of `slot`.
pub async fn read(flash: &mut AsyncFlash, slot: u8) -> Result<Record, LoadError> {
    scan(flash, slot).await.ok_or(LoadError::Slot)?.current
}

/// The controls saved in `slot`.
pub async fn load(flash: &mut AsyncFlash, slot: u8) -> Result<ResonatorControls, LoadError> {
    read(flash, slot)
        .await
        .map(|record| ResonatorControls::from_stored(record.values()))
}

/// Save `controls` in `slot` and return the record as read back from flash.
pub async fn save(
    flash: &mut AsyncFlash,
    slot: u8,
    controls: &ResonatorControls,
) -> Result<Record, SaveError> {
    let next = scan(flash, slot).await.ok_or(SaveError::Slot)?;
    let record = Record::new(next.write_seq, &controls.stored_values()).ok_or(SaveError::Verify)?;
    let address = copy_address(slot, next.write_copy).ok_or(SaveError::Slot)?;
    // The driver erases the whole sector containing any address it is handed, so a stray address
    // would take a neighbour's data with it.
    assert!(
        address.is_multiple_of(SECTOR)
            && address >= PRESET_AREA_START
            && address + SECTOR <= PRESET_AREA_END,
        "preset: flash write outside the preset area"
    );
    let mut bytes = [0u8; RECORD_MAX];
    let len = record.encode(&mut bytes);
    flash
        .write_async(address, &bytes[..len])
        .await
        .map_err(|_| SaveError::Timeout)?;
    let mut back = [0u8; RECORD_MAX];
    flash.read_async(address, &mut back[..len]).await;
    if back[..len] == bytes[..len] {
        Ok(record)
    } else {
        Err(SaveError::Verify)
    }
}
