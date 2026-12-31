//! Load a recorded console capture and prove the dump in it complete.
//!
//! A bad frame, a discarded byte after the first valid frame, a refused or abandoned block, or a
//! malformed dump record is an error, and so is breaking any whole-capture rule of
//! [`Completeness`]. A short sample vector that looks fine is the failure this exists to prevent.
//!
//! Bytes discarded before the first valid frame are the exception. A bootloaded rig is already
//! streaming when the host attaches, so the capture always opens on the tail of a record cut by
//! the attach. Those bytes precede every dump block and cannot hide dump data; they are reported
//! as [`ProvedPcm::attach_prefix_bytes`].

use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use asperitas_wire::dump::{CHUNK_RAW, MAX_CHUNKS_PER_BLOCK};
use asperitas_wire::frame::Decoder;

use crate::assemble::{Action, BlockAssembler};
use crate::completeness::Completeness;
use crate::stream::pump;

/// Staging room for one maximum-size block, from the grammar.
const STAGING_BYTES: usize = MAX_CHUNKS_PER_BLOCK * CHUNK_RAW;

/// The PCM of every completed block, concatenated in completion order.
#[derive(Clone, Debug)]
pub struct ProvedPcm {
    pub pcm: Vec<u8>,
    /// Number of blocks proved complete.
    pub blocks: usize,
    /// Bytes discarded before the first valid frame (the attach prefix).
    pub attach_prefix_bytes: u64,
}

/// Why a capture could not be loaded as a whole.
#[derive(Debug)]
pub enum LoadError {
    Io(io::Error),
    /// The zstd layer failed to decode.
    Zstd(String),
    /// The stream was damaged or incomplete; the message gives the counts.
    Unproved(String),
    /// No block completed.
    Empty,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Io(e) => write!(f, "capture read failed: {e}"),
            LoadError::Zstd(e) => write!(f, "zstd decode failed: {e}"),
            LoadError::Unproved(m) => write!(f, "capture not fully proved: {m}"),
            LoadError::Empty => write!(f, "capture contains no complete block"),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<io::Error> for LoadError {
    fn from(e: io::Error) -> Self {
        LoadError::Io(e)
    }
}

/// Load a zstd-compressed console capture from disk.
pub fn load_console_zst(path: impl AsRef<Path>) -> Result<ProvedPcm, LoadError> {
    let file = BufReader::new(File::open(path)?);
    let decoder = ruzstd::decoding::StreamingDecoder::new(file)
        .map_err(|e| LoadError::Zstd(e.to_string()))?;
    load_console(decoder)
}

/// Reassemble a raw (already decompressed) console byte stream.
pub fn load_console<R: Read>(input: R) -> Result<ProvedPcm, LoadError> {
    let mut decoder = Decoder::new();
    let mut staging = vec![0u8; STAGING_BYTES];
    let mut assembler = BlockAssembler::new(&mut staging);
    let mut pcm: Vec<u8> = Vec::new();
    let mut blocks = 0usize;
    let mut problems: Vec<String> = Vec::new();
    let mut completeness = Completeness::default();

    pump(input, &mut decoder, |record| {
        completeness.record(record.body);
        let actions = assembler.accept(record.body);
        for action in actions.as_slice() {
            match *action {
                Action::Complete { block, bytes } => {
                    completeness.block(block);
                    let p = assembler.pcm();
                    debug_assert_eq!(p.len(), bytes);
                    pcm.extend_from_slice(p);
                    blocks += 1;
                }
                Action::Failed { block, reason } => {
                    problems.push(format!("block {block} refused: {reason:?}"))
                }
                Action::Abandoned { block, .. } => {
                    problems.push(format!("block {block} abandoned"))
                }
                Action::Conflict { block, chunk } => {
                    problems.push(format!("block {block} chunk {chunk} conflicts"))
                }
                Action::Malformed { at } => problems.push(format!("malformed dump record at {at}")),
                _ => {}
            }
        }
    })
    .into_result()?;

    if let Some(a) = assembler.finish().abandoned {
        problems.push(format!("block {} abandoned at end of stream", a.block));
    }
    let stats = decoder.stats();
    let in_stream_discarded = stats.discarded_bytes - stats.lead_discarded;
    if stats.bad_frames > 0 || in_stream_discarded > 0 {
        problems.push(format!(
            "{} bad frames, {in_stream_discarded} discarded bytes after the first frame",
            stats.bad_frames
        ));
    }
    // Damage is reported ahead of an empty capture, and an empty capture ahead of the
    // completeness rules it would also break.
    if problems.is_empty() {
        if blocks == 0 {
            return Err(LoadError::Empty);
        }
        problems = completeness.finish();
    }
    if !problems.is_empty() {
        let shown = problems
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        return Err(LoadError::Unproved(format!(
            "{} problems ({} blocks proved): {shown}",
            problems.len(),
            blocks
        )));
    }
    Ok(ProvedPcm {
        pcm,
        blocks,
        attach_prefix_bytes: stats.lead_discarded,
    })
}
