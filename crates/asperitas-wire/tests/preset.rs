//! The preset record against the real control table: round trip, and what empty, damaged and
//! other-version storage load as.

use asperitas_dsp::resonator_controls::{ResonatorControls, RESONATOR_CONTROL_PARAMS};
use asperitas_wire::excerpt::{EXCERPT_AREA_START, SECTOR};
use asperitas_wire::frame::crc16_ccitt;
use asperitas_wire::preset::{
    copy_address, pick, DecodeError, LoadError, Record, COPIES, MAX_VALUES, PRESET_AREA_END,
    PRESET_AREA_START, RECORD_MAX, SLOT_COUNT, VERSION,
};

/// A copy's sector as flash holds it: `record`, then erased bytes.
fn stored(record: &Record) -> [u8; RECORD_MAX] {
    let mut out = [0xFF; RECORD_MAX];
    record.encode(&mut out);
    out
}

const BLANK: [u8; RECORD_MAX] = [0xFF; RECORD_MAX];

fn load(a: &[u8], b: &[u8]) -> Result<Record, LoadError> {
    pick([Record::decode(a), Record::decode(b)]).current
}

/// Every control away from its default.
fn moved() -> ResonatorControls {
    ResonatorControls::from_values(&[
        ("root_hz", 196.0),
        ("structure", 0.8),
        ("damping", 0.15),
        ("spread", 0.65),
        ("excitation_preset", 3.0),
        ("follower_depth", 0.4),
        ("walk_depth", 0.25),
        ("follower_attack_ms", 12.0),
        ("follower_release_ms", 750.0),
        ("walk_rate_hz", 1.7),
        ("root_source", 2.0),
        ("root_offset_semitones", -7.0),
        ("root_offset_cents", 31.0),
    ])
    .unwrap()
}

#[test]
fn every_control_round_trips_through_a_record() {
    let controls = moved();
    let record = Record::new(1, &controls.stored_values()).unwrap();
    let loaded = load(&stored(&record), &BLANK).unwrap();
    let back = ResonatorControls::from_stored(loaded.values());
    let defaults = ResonatorControls::default().values();
    for (i, spec) in RESONATOR_CONTROL_PARAMS.iter().enumerate() {
        let (want, got) = (controls.values()[i], back.values()[i]);
        assert_ne!(want, defaults[i], "{} is not exercised", spec.name);
        assert!(
            (want - got).abs() <= 1e-4 * want.abs().max(1.0),
            "{}: {want} -> {got}",
            spec.name
        );
    }
}

#[test]
fn default_controls_load_as_exactly_the_default_positions() {
    let record = Record::new(1, &ResonatorControls::default().stored_values()).unwrap();
    assert_eq!(
        ResonatorControls::from_stored(record.values()),
        ResonatorControls::default()
    );
}

#[test]
fn erased_flash_is_empty() {
    assert_eq!(load(&BLANK, &BLANK), Err(LoadError::Empty));
    let next = pick([Record::decode(&BLANK), Record::decode(&BLANK)]);
    assert_eq!((next.write_copy, next.write_seq), (0, 1));
}

#[test]
fn a_flipped_byte_or_a_torn_write_is_corrupt() {
    let record = Record::new(1, &moved().stored_values()).unwrap();
    let mut bytes = [0xFF; RECORD_MAX];
    let len = record.encode(&mut bytes);
    for i in 0..len {
        let mut bad = bytes;
        bad[i] ^= 0x01;
        assert!(load(&bad, &BLANK).is_err(), "byte {i} flipped");
    }
    for cut in 1..len {
        let mut torn = BLANK;
        torn[..cut].copy_from_slice(&bytes[..cut]);
        // A cut inside trailing 0xFF bytes of the record would be the whole record.
        if torn != bytes {
            assert_eq!(load(&torn, &BLANK), Err(LoadError::Corrupt), "cut at {cut}");
        }
        assert!(Record::decode(&bytes[..cut]).is_err(), "truncated at {cut}");
    }
}

#[test]
fn the_newer_copy_wins_and_a_save_goes_to_the_other() {
    let old = Record::new(4, &[1.0]).unwrap();
    let new = Record::new(5, &[2.0]).unwrap();
    for (a, b, older_copy) in [(old, new, 0), (new, old, 1)] {
        let next = pick([Ok(a), Ok(b)]);
        assert_eq!(next.current, Ok(new));
        assert_eq!((next.write_copy, next.write_seq), (older_copy, 6));
    }
    let wrapped = Record::new(0, &[3.0]).unwrap();
    let last = Record::new(u32::MAX, &[4.0]).unwrap();
    assert_eq!(pick([Ok(last), Ok(wrapped)]).current, Ok(wrapped));
}

#[test]
fn a_damaged_newer_copy_falls_back_to_the_older_one() {
    let old = Record::new(4, &[1.0]).unwrap();
    let mut new = stored(&Record::new(5, &[2.0]).unwrap());
    new[13] ^= 0x10;
    assert_eq!(load(&stored(&old), &new), Ok(old));
    let next = pick([Record::decode(&stored(&old)), Record::decode(&new)]);
    assert_eq!(next.write_copy, 1, "the damaged copy is the one rewritten");
}

#[test]
fn a_record_from_a_shorter_table_keeps_the_later_defaults() {
    let record = Record::new(1, &[220.0, 0.9, 0.1, 0.3, 2.0]).unwrap();
    let loaded = load(&stored(&record), &BLANK).unwrap();
    let got = ResonatorControls::from_stored(loaded.values()).values();
    let defaults = ResonatorControls::default().values();
    assert!((got[0] - 220.0).abs() < 1e-2 && (got[4] - 2.0).abs() < 1e-6);
    assert_eq!(got[5..], defaults[5..]);
}

#[test]
fn a_bad_stored_value_takes_that_default_only() {
    let got = ResonatorControls::from_stored(&[f32::NAN, 7.0, 0.1, f32::INFINITY, 1.6]).values();
    let defaults = ResonatorControls::default().values();
    assert_eq!(got[0], defaults[0]);
    assert_eq!(got[1], defaults[1]);
    assert!((got[2] - 0.1).abs() < 1e-6);
    assert_eq!(got[3], defaults[3]);
    assert_eq!(got[4], 2.0, "discrete values round");
}

#[test]
fn another_version_is_refused_unless_a_readable_copy_exists() {
    for version in [0, VERSION + 1] {
        let mut other = stored(&Record::new(9, &[1.0]).unwrap());
        other[4..6].copy_from_slice(&version.to_le_bytes());
        // Valid for its own version: the refusal must not depend on the checksum.
        let crc = crc16_ccitt(&other[..16]);
        other[16..18].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(Record::decode(&other), Err(DecodeError::Version(version)));
        assert_eq!(load(&other, &BLANK), Err(LoadError::Version(version)));
        assert_eq!(load(&BLANK, &other), Err(LoadError::Version(version)));
        let readable = Record::new(1, &[2.0]).unwrap();
        assert_eq!(load(&other, &stored(&readable)), Ok(readable));
    }
}

#[test]
fn oversized_records_are_refused() {
    assert!(Record::new(1, &[0.0; MAX_VALUES + 1]).is_none());
    assert!(Record::new(1, &[0.0; MAX_VALUES]).is_some());
    let mut bytes = stored(&Record::new(1, &[0.0]).unwrap());
    bytes[6] = MAX_VALUES as u8 + 1;
    assert_eq!(Record::decode(&bytes), Err(DecodeError::Corrupt));
}

#[test]
fn every_copy_has_its_own_sector_below_the_excerpts() {
    let mut expected = PRESET_AREA_START;
    for slot in 0..SLOT_COUNT {
        for copy in 0..COPIES {
            assert_eq!(copy_address(slot, copy), Some(expected));
            expected += SECTOR;
        }
    }
    assert_eq!(expected, PRESET_AREA_END);
    assert_eq!(PRESET_AREA_END, EXCERPT_AREA_START);
    assert_eq!(copy_address(SLOT_COUNT, 0), None);
    assert_eq!(copy_address(0, COPIES), None);
}
