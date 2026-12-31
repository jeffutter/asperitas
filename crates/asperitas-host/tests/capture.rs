//! `asperitas_host::capture`: a console stream becomes PCM only when every block proves complete.
//!
//! Run with: `cargo test -p asperitas-host --test capture`

use asperitas_host::capture::{load_console, load_console_zst, LoadError};
use asperitas_wire::capture::RING_BLOCKS;
use asperitas_wire::console::{
    capstat_body, dumpend_body, CaptureStatus, DumpSummary, BODY_WINDOW,
};
use asperitas_wire::dump::{audend_record, audio_record, CHUNK_RAW};
use asperitas_wire::frame::{crc16_ccitt, encode, MAX_BODY, MAX_FRAME};
use asperitas_wire::Level;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../captures/ASP-38.5/2026-10-07-rig-sine-300s.console.zst"
);

#[test]
fn rig_sine_300s_loads_whole() {
    let proved = load_console_zst(FIXTURE).expect("fixture loads");
    assert_eq!(proved.pcm.len(), 14_401_536 * 2);
    assert_eq!(proved.blocks, 879);
}

#[test]
fn garbage_is_an_error_not_an_empty_capture() {
    let err = load_console(&[0xA5u8; 300][..]).unwrap_err();
    assert!(
        matches!(err, LoadError::Unproved(_) | LoadError::Empty),
        "{err}"
    );
}

#[test]
fn empty_stream_is_an_error() {
    assert!(matches!(load_console(&[][..]), Err(LoadError::Empty)));
}

const CHUNKS: u16 = 6;

/// Wire bytes of a six-chunk block whose PCM is the ramp starting at `base`.
fn block(seq: &mut u32, id: u32, base: i16, drop_chunk: Option<u16>) -> (Vec<u8>, Vec<u8>) {
    let samples: Vec<i16> = (0..(CHUNK_RAW as i16 * CHUNKS as i16 / 2))
        .map(|i| base.wrapping_add(i))
        .collect();
    let raw: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut wire = Vec::new();
    for index in 0..CHUNKS {
        let mut body = [0u8; MAX_BODY];
        let mut fb = [0u8; MAX_FRAME];
        let start = index as usize * CHUNK_RAW;
        let e = audio_record(
            Level::Info,
            *seq,
            *seq * 4,
            id,
            CHUNKS,
            index,
            &raw[start..start + CHUNK_RAW],
            &mut body,
            &mut fb,
        )
        .unwrap();
        *seq += 1;
        if Some(index) != drop_chunk {
            wire.extend_from_slice(&fb[..e.len]);
        }
    }
    let mut body = [0u8; MAX_BODY];
    let mut fb = [0u8; MAX_FRAME];
    let e = audend_record(
        Level::Info,
        *seq,
        *seq * 4,
        id,
        CHUNKS,
        raw.len() as u32,
        crc16_ccitt(&raw),
        &mut body,
        &mut fb,
    )
    .unwrap();
    *seq += 1;
    wire.extend_from_slice(&fb[..e.len]);
    (wire, raw)
}

fn record(body: &[u8]) -> Vec<u8> {
    let mut fb = [0u8; MAX_FRAME];
    let e = encode(Level::Info, 0, 0, body, &mut fb);
    fb[..e.len].to_vec()
}

fn dumpend(blocks: u32) -> Vec<u8> {
    let mut body = [0u8; BODY_WINDOW];
    let summary = DumpSummary {
        blocks,
        chunks: 0,
        bytes: 0,
        elapsed_ms: 0,
        refused: 0,
        stall_ms: 0,
        sent: 0,
        dropped_full: 0,
        bytes_dropped: 0,
    };
    let n = dumpend_body(&summary, &mut body);
    record(&body[..n])
}

fn capstat(overrun: u32) -> Vec<u8> {
    let mut body = [0u8; BODY_WINDOW];
    let status = CaptureStatus {
        delivered: 0,
        expected: 0,
        overrun,
        max_block_us: 0,
        worst_gap_us: 0,
        audio_exit: 0,
        dumped: 0,
        dropped_full: 0,
    };
    let n = capstat_body(&status, &mut body);
    record(&body[..n])
}

/// The blocks with these ids, in this order.
fn blocks(ids: &[u32]) -> Vec<u8> {
    let mut seq = 0;
    ids.iter()
        .flat_map(|&id| block(&mut seq, id, 0, None).0)
        .collect()
}

/// Assert `stream` is refused for a reason mentioning `why`.
fn assert_unproved(stream: &[u8], why: &str) {
    match load_console(stream) {
        Err(LoadError::Unproved(m)) => assert!(m.contains(why), "{m}"),
        other => panic!("expected an unproved capture, got {other:?}"),
    }
}

#[test]
fn a_gap_in_block_ids_is_an_error() {
    let stream = [blocks(&[0, 2]), dumpend(2)].concat();
    assert_unproved(&stream, "expected block 1, got 2");
}

#[test]
fn a_first_block_other_than_zero_is_an_error() {
    let stream = [blocks(&[1, 2]), dumpend(2)].concat();
    assert_unproved(&stream, "expected block 0, got 1");
}

#[test]
fn a_missing_dumpend_is_an_error() {
    assert_unproved(&blocks(&[0, 1]), "no DUMPEND");
}

#[test]
fn a_dumpend_block_count_mismatch_is_an_error() {
    let stream = [blocks(&[0, 1]), dumpend(3)].concat();
    assert_unproved(&stream, "blocks=3, 2 completed");
}

#[test]
fn two_dumpends_are_an_error() {
    let stream = [blocks(&[0]), dumpend(1), dumpend(1)].concat();
    assert_unproved(&stream, "2 DUMPEND records");
}

#[test]
fn a_dump_of_zero_blocks_is_empty() {
    assert!(matches!(
        load_console(dumpend(0).as_slice()),
        Err(LoadError::Empty)
    ));
}

#[test]
fn a_ring_overrun_is_an_error() {
    let stream = [capstat(1), blocks(&[0]), dumpend(1), capstat(0)].concat();
    assert_unproved(&stream, "overrun=1");
}

#[test]
fn the_overrun_that_ends_a_ring_fill_is_accepted() {
    let ids: Vec<u32> = (0..RING_BLOCKS as u32).collect();
    let dump = [blocks(&ids), dumpend(RING_BLOCKS as u32)].concat();
    let one = [dump.clone(), capstat(1)].concat();
    assert_eq!(load_console(one.as_slice()).unwrap().blocks, RING_BLOCKS);
    assert_unproved(&[dump, capstat(2)].concat(), "overrun=2");
}

#[test]
fn synthetic_stream_round_trips() {
    let mut seq = 0;
    let (a, pa) = block(&mut seq, 0, 0, None);
    let (b, pb) = block(&mut seq, 1, 1000, None);
    let proved = load_console([a, b, dumpend(2)].concat().as_slice()).unwrap();
    assert_eq!(proved.blocks, 2);
    assert_eq!(proved.pcm, [pa, pb].concat());
}

#[test]
fn dropped_chunk_is_an_error() {
    let mut seq = 0;
    let (a, _) = block(&mut seq, 0, 0, None);
    let (b, _) = block(&mut seq, 1, 1000, Some(1));
    let (d, _) = block(&mut seq, 2, 2000, None);
    let err = load_console([a, b, d].concat().as_slice()).unwrap_err();
    assert!(matches!(err, LoadError::Unproved(_)), "{err}");
}

#[test]
fn flipped_byte_is_an_error() {
    let mut seq = 0;
    let (mut a, _) = block(&mut seq, 0, 0, None);
    let mid = a.len() / 2;
    a[mid] ^= 0xff;
    let err = load_console(a.as_slice()).unwrap_err();
    assert!(
        matches!(err, LoadError::Unproved(_) | LoadError::Empty),
        "{err}"
    );
}

#[test]
fn attach_prefix_is_reported_not_fatal() {
    let mut seq = 0;
    let (a, pa) = block(&mut seq, 0, 0, None);
    let (b, pb) = block(&mut seq, 1, 1000, None);
    let prefix = &a[40..200];
    let proved = load_console([prefix, &a, &b, &dumpend(2)].concat().as_slice()).unwrap();
    assert_eq!(proved.attach_prefix_bytes, prefix.len() as u64);
    assert_eq!(proved.pcm, [pa, pb].concat());
}

#[test]
fn clean_stream_has_no_attach_prefix() {
    let mut seq = 0;
    let (a, _) = block(&mut seq, 0, 0, None);
    let stream = [a, dumpend(1)].concat();
    assert_eq!(
        load_console(stream.as_slice()).unwrap().attach_prefix_bytes,
        0
    );
}

#[test]
fn junk_between_frames_is_an_error() {
    let mut seq = 0;
    let (a, _) = block(&mut seq, 0, 0, None);
    let (b, _) = block(&mut seq, 1, 1000, None);
    let err = load_console([&a[..], b"junk", &b[..]].concat().as_slice()).unwrap_err();
    assert!(matches!(err, LoadError::Unproved(_)), "{err}");
}

#[test]
fn prefix_with_an_incomplete_block_is_an_error() {
    let mut seq = 0;
    let (a, _) = block(&mut seq, 0, 0, None);
    let (b, _) = block(&mut seq, 1, 1000, Some(2));
    let err = load_console([&a[40..200], &a[..], &b[..]].concat().as_slice()).unwrap_err();
    assert!(matches!(err, LoadError::Unproved(_)), "{err}");
}

#[test]
fn prefix_only_is_empty() {
    let mut seq = 0;
    let (a, _) = block(&mut seq, 0, 0, None);
    let err = load_console(&a[40..200]).unwrap_err();
    assert!(
        matches!(err, LoadError::Unproved(_) | LoadError::Empty),
        "{err}"
    );
}
