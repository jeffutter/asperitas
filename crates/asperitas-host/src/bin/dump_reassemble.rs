//! `dump_reassemble` — turn a captured console byte stream back into raw PCM, and refuse every
//! block whose completeness cannot be proved.
//!
//! Run it on a file, or pipe a capture through it:
//!
//! ```sh
//! cargo run -p asperitas-host --bin dump_reassemble -- capture.bin --out capture.pcm
//! cat capture.bin | cargo run -p asperitas-host --bin dump_reassemble --out live.pcm
//! cargo run -p asperitas-host --bin dump_reassemble -- --selftest
//! ```
//!
//! Bytes are read in 4 KiB pieces — larger than one frame on purpose, so record boundaries never
//! land on chunk boundaries by luck — and every byte is either assembled into a block or charged to
//! the summary. `--selftest` generates synthetic captures, including deliberately damaged ones, runs
//! them through this same decoder-and-assembler path, and asserts each expected outcome: CI executes
//! it so the refusal behaviour is checked end to end with no board attached.
//!
//! # How this differs from `console_decode`, and why
//!
//! [`console_decode`](../../../asperitas-wire/examples/console_decode.rs) prints validated records to stdout and always
//! exits 0 on a readable capture, because deciding whether a capture passed is a human call. This
//! tool cannot keep either convention, and the divergence is deliberate rather than an oversight for
//! someone to "fix":
//!
//! - **Nothing goes to stdout.** PCM is not text; a WAV-less byte soup on a terminal is useless and
//!   would corrupt whatever terminal it landed in. Raw samples go to `--out <file>`, and the manifest
//!   — what was assembled, what was refused, and the numbers behind both — goes to stderr with the
//!   `dump_reassemble: ` prefix, so it interleaves safely with any redirection.
//! - **The exit code is a verdict.** `0` means the capture holds the whole dump and proved it. `1`
//!   means some block was incomplete, conflicted, short, or checksum-wrong, a frame failed its own
//!   CRC, or a whole-capture rule of
//!   [`Completeness`](asperitas_host::completeness::Completeness) broke. `2` means the run itself
//!   failed: the input could not be read, which leaves the capture unexamined, or the `--out` file
//!   could not be written or flushed (a closed pipe included), which leaves the PCM incomplete. `2`
//!   outranks `1`. A rig that gates on this tool needs a code that means *no*, so reporting-only
//!   semantics would make every scripted measurement vacuously green.
//!
//! What is shared with `console_decode`'s conventions: the chunked read/push/drain handshake (here
//! `asperitas_host::stream::pump`), decoding to the end past a closed output file, and the accounting law — every byte offered is either inside a validated
//! record, charged to `discarded_bytes`, or still buffered. That law is printed rather than merely
//! obeyed, because the counters mean nothing unless the bytes they describe are all present somewhere
//! in the report.

use std::env;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::process::exit;

use asperitas_host::assemble::{Abandoned, Action, BlockAssembler, Failure, Finish, Tally};
use asperitas_host::completeness::Completeness;
use asperitas_host::stream::pump;
use asperitas_wire::console::StatusRecord;
use asperitas_wire::dump::{
    self, AUDIO_HEADER_LEN, CHUNK_RAW, FULL_AUDIO_FRAME_LEN, MAX_CHUNKS_PER_BLOCK,
};
use asperitas_wire::frame::{Decoder, Record, Stats, MAX_BODY, MAX_FRAME, PREFIX_LEN, TRAILER_LEN};
use asperitas_wire::Level;

/// Staging room for one maximum-size block: every chunk the `n` field can name, at full width.
///
/// Sized from the grammar rather than guessed, so widening the chunk geometry widens the buffer with
/// it and a capture can never be refused for `Capacity` because this tool guessed small.
const STAGING_BYTES: usize = MAX_CHUNKS_PER_BLOCK * CHUNK_RAW;

fn main() {
    let options = match Options::parse(env::args().skip(1)) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("dump_reassemble: {message}");
            exit(2);
        }
    };

    if options.selftest {
        exit(selftest::run());
    }

    let mut input = match options.open_input() {
        Ok(input) => input,
        Err(message) => {
            eprintln!("dump_reassemble: {message}");
            exit(2);
        }
    };

    // PCM goes to a file or nowhere; stdout stays empty by design (see the module documentation).
    // Unbuffered, so the byte count the sink keeps is what the file accepted. Whole blocks arrive at
    // once, so there is nothing for a buffer to gather.
    let mut pcm_file: Option<File> = options.out_path.as_ref().map(|path| {
        File::create(path).unwrap_or_else(|e| fail_with(2, &format!("cannot write {path}: {e}")))
    });

    let mut sink = WriteOrDiscard::to_file(pcm_file.as_mut().map(|file| file as &mut dyn Write));
    let summary = consume(input.as_mut(), &mut sink);
    let output = sink.finish();

    report(&summary, options.out_path.as_deref(), &output);
    exit(exit_code(&summary, output.error.is_some()));
}

/// The verdict `main` exits with.
///
/// A run that failed outranks anything the capture itself did: a half-read capture proves nothing and
/// half-written PCM is not the capture, so 2 says "look again" rather than "it failed". Otherwise any
/// block that could not prove itself, or arithmetic that does not balance, is a verdict of 1.
fn exit_code(summary: &Summary, output_failed: bool) -> i32 {
    if summary.unread || output_failed {
        2
    } else if summary.verdict_is_dirty() || !summary.law_holds() {
        1
    } else {
        0
    }
}

/// Where the bytes come from and where the samples go.
struct Options {
    input_path: Option<String>,
    out_path: Option<String>,
    selftest: bool,
}

impl Options {
    /// Parse `[--out <file>] [<capture-file>] [--selftest]`, positionally for the input and by flag
    /// for the output so a capture piped on stdin needs no argument at all.
    fn parse(args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut options = Options {
            input_path: None,
            out_path: None,
            selftest: false,
        };
        let mut args = args;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--out" => {
                    let path = args
                        .next()
                        .ok_or_else(|| "--out needs a file name".to_string())?;
                    options.out_path = Some(path);
                }
                "--selftest" => options.selftest = true,
                other if other.starts_with('-') => {
                    return Err(format!("unknown option {other}"));
                }
                other => {
                    if options.input_path.is_some() {
                        return Err(format!("second input file given: {other}"));
                    }
                    options.input_path = Some(other.to_string());
                }
            }
        }
        Ok(options)
    }

    fn open_input(&self) -> io::Result<Box<dyn Read>> {
        match &self.input_path {
            None => Ok(Box::new(io::stdin())),
            Some(path) => match File::open(path) {
                Ok(file) => Ok(Box::new(BufReader::new(file))),
                Err(e) => Err(io::Error::new(e.kind(), format!("cannot read {path}: {e}"))),
            },
        }
    }
}

/// One completed block, as the manifest reports it.
#[derive(Debug)]
struct BlockRow {
    block: u32,
    bytes: usize,
    /// Offset of this block's first sample byte within the PCM output.
    offset: u64,
}

/// Everything one stream produced, in the terms the manifest and the exit code need.
#[derive(Debug)]
struct Summary {
    pushed: u64,
    /// Whether the decoder's accounting law holds against `pushed`.
    accounted: bool,
    stats: Stats,
    buffered: usize,
    tally: Tally,
    blocks: Vec<BlockRow>,
    refused: Vec<(u32, Failure)>,
    abandoned: Vec<Abandoned>,
    /// Broken whole-capture rules, from [`Completeness`].
    incomplete: Vec<String>,
    /// Set when the input itself could not be read to the end: this describes the tool's failure to
    /// look at all the capture, kept apart from every counter that describes the capture.
    unread: bool,
}

impl Summary {
    /// Every byte offered is inside a validated record, charged to `discarded_bytes`, or buffered.
    fn law_holds(&self) -> bool {
        self.accounted
    }

    /// Whether anything in this capture failed to prove itself.
    ///
    /// Duplicates are absent on purpose: a byte-identical re-send is the retry a lossy link expects,
    /// not evidence of damage.
    fn verdict_is_dirty(&self) -> bool {
        self.tally.blocks_failed > 0
            || self.tally.blocks_abandoned > 0
            || self.tally.conflicts > 0
            || self.tally.malformed_records > 0
            || self.tally.late_records > 0
            || self.stats.bad_frames > 0
            || !self.incomplete.is_empty()
    }
}

/// PCM destination that tolerates being absent, and a failing file.
///
/// A failed write stops the samples but not the counting: the run decodes to the end so the summary
/// describes the whole capture rather than wherever the disk gave up. Halting both together would
/// report the unread remainder as loss, which is a number this program exists to get right.
struct WriteOrDiscard<'a> {
    file: Option<&'a mut dyn Write>,
    /// Kept apart from `file` instead of being its fallback: a capture with no `--out` is asking what
    /// arrived, not asking to hold hundreds of megabytes of samples until the machine swaps.
    memory: Option<&'a mut Vec<u8>>,
    output: Output,
}

/// What happened to the `--out` file.
#[derive(Default)]
struct Output {
    /// Bytes the file accepted.
    written: u64,
    /// The first write or flush failure. Set means the PCM is incomplete or cannot be trusted.
    error: Option<io::Error>,
}

impl<'a> WriteOrDiscard<'a> {
    /// Send samples to `file`, or drop them when there is none.
    fn to_file(file: Option<&'a mut dyn Write>) -> Self {
        Self {
            file,
            memory: None,
            output: Output::default(),
        }
    }

    /// Catch samples in memory, for `--selftest` comparing one stream's output against another's.
    fn to_memory(memory: &'a mut Vec<u8>) -> Self {
        Self {
            file: None,
            memory: Some(memory),
            output: Output::default(),
        }
    }

    fn write(&mut self, mut bytes: &[u8]) {
        match (self.file.as_mut(), self.memory.as_mut()) {
            (Some(file), _) => {
                // Not `write_all`: on failure it does not say how much got through.
                while !bytes.is_empty() && self.output.error.is_none() {
                    match file.write(bytes) {
                        Ok(0) => self.output.error = Some(io::ErrorKind::WriteZero.into()),
                        Ok(n) => {
                            self.output.written += n as u64;
                            bytes = &bytes[n..];
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) => self.output.error = Some(e),
                    }
                }
            }
            (None, Some(memory)) => memory.extend_from_slice(bytes),
            (None, None) => {}
        }
    }

    /// Flush and hand back what happened. An earlier write error wins over a flush error.
    fn finish(mut self) -> Output {
        if let Some(Err(e)) = self.file.as_mut().map(|file| file.flush()) {
            self.output.error.get_or_insert(e);
        }
        self.output
    }
}

/// Decode a whole stream and assemble its blocks.
///
/// One implementation for both the real capture path and `--selftest`, so the synthetic streams test
/// the same push/drain handshake the tool uses in anger rather than a model of it.
fn consume(input: &mut dyn Read, sink: &mut WriteOrDiscard<'_>) -> Summary {
    let mut decoder = Decoder::new();
    let mut staging = vec![0u8; STAGING_BYTES];
    let mut assembler = BlockAssembler::new(&mut staging);
    let mut got = Assembled::default();

    let pumped = pump(input, &mut decoder, |record| {
        handle(record, &mut assembler, sink, &mut got)
    });
    let unread = match pumped.error {
        Some(e) => {
            eprintln!("dump_reassemble: read failed: {e}");
            true
        }
        None => false,
    };

    // The assembler's finish reports the block whose tail the stream never delivered.
    let Finish { tally, abandoned } = assembler.finish();
    if let Some(abandoned) = abandoned {
        got.abandoned.push(abandoned);
    }

    Summary {
        pushed: pumped.pushed,
        accounted: decoder.accounted(pumped.pushed),
        stats: decoder.stats(),
        buffered: decoder.buffered(),
        tally,
        blocks: got.blocks,
        refused: got.refused,
        abandoned: got.abandoned,
        incomplete: got.completeness.finish(),
        unread,
    }
}

/// What the assembler has produced so far, as the read loop accumulates it.
#[derive(Default)]
struct Assembled {
    blocks: Vec<BlockRow>,
    refused: Vec<(u32, Failure)>,
    abandoned: Vec<Abandoned>,
    /// Where the next completed block's samples begin in the output.
    pcm_offset: u64,
    completeness: Completeness,
}

/// Hand one record to the assembler, charging its wire cost and writing out any block it just
/// finished.
fn handle(
    record: &Record<'_>,
    assembler: &mut BlockAssembler<'_>,
    sink: &mut WriteOrDiscard<'_>,
    got: &mut Assembled,
) {
    {
        got.completeness.record(record.body);
        let actions = assembler.accept(record.body);
        // The body borrow ends with the record, so the assembler's PCM slice and the next record never
        // coexist: copy out whatever a completion promises before asking for anything else.
        for action in actions.as_slice() {
            match *action {
                Action::Complete { block, bytes } => {
                    let pcm = assembler.pcm();
                    debug_assert_eq!(pcm.len(), bytes);
                    sink.write(pcm);
                    got.completeness.block(block);
                    got.blocks.push(BlockRow {
                        block,
                        bytes,
                        offset: got.pcm_offset,
                    });
                    got.pcm_offset += bytes as u64;
                }
                Action::Failed { block, reason } => got.refused.push((block, reason)),
                Action::Abandoned { block, missing } => {
                    got.abandoned.push(Abandoned { block, missing })
                }
                // Non-dump records still occupy the console stream; echo the few that matter to a human
                // scanning a live capture rather than the megabytes of audio.
                Action::Ignored => note(record.body),
                _ => {}
            }
        }
    }
}

/// Echo a non-dump record's body when it carries a fact a rig watches: `STATUS` is the counter
/// stream, everything else is ordinary logging noise that would bury the manifest.
fn note(body: &[u8]) {
    if !body.starts_with(b"STATUS ") {
        return;
    }
    let text = String::from_utf8_lossy(body);
    if StatusRecord::parse(body).is_some() {
        eprintln!("dump_reassemble: {text}");
    } else {
        eprintln!("dump_reassemble: unparsed STATUS: {text}");
    }
}

/// Print the manifest: what was assembled, what was refused, and the arithmetic behind both.
fn report(summary: &Summary, out_path: Option<&str>, output: &Output) {
    eprintln!(
        "dump_reassemble: blocks complete={} failed={} abandoned={}",
        summary.tally.blocks_completed, summary.tally.blocks_failed, summary.tally.blocks_abandoned
    );
    eprintln!(
        "dump_reassemble: chunks stored={} duplicate={} conflict={} late={}",
        summary.tally.chunks_stored,
        summary.tally.duplicate_chunks,
        summary.tally.conflicts,
        summary.tally.late_records
    );
    eprintln!(
        "dump_reassemble: records decoded={} bad_frames={} resyncs={} discarded_bytes={} non_dump={} malformed={}",
        summary.stats.records,
        summary.stats.bad_frames,
        summary.stats.resyncs,
        summary.stats.discarded_bytes,
        summary.tally.non_dump_records,
        summary.tally.malformed_records
    );

    for row in &summary.blocks {
        eprintln!(
            "dump_reassemble: block {:04x}: {} bytes at pcm offset {}",
            row.block, row.bytes, row.offset
        );
    }
    for (block, reason) in &summary.refused {
        eprintln!("dump_reassemble: block {block:04x} refused: {reason:?}");
    }
    for abandoned in &summary.abandoned {
        eprintln!(
            "dump_reassemble: block {:04x} abandoned: {:?}",
            abandoned.block, abandoned.missing
        );
    }

    for problem in &summary.incomplete {
        eprintln!("dump_reassemble: incomplete: {problem}");
    }

    let accounted =
        summary.stats.framed_bytes + summary.stats.discarded_bytes + summary.buffered as u64;
    eprintln!(
        "dump_reassemble: bytes pushed={} accounted_for={} (framed_records={} discarded={} buffered={})",
        summary.pushed, accounted, summary.stats.framed_bytes, summary.stats.discarded_bytes, summary.buffered
    );
    if !summary.law_holds() {
        eprintln!(
            "dump_reassemble: ACCOUNTING FAILURE: {} bytes are in neither category",
            summary.pushed.saturating_sub(accounted)
        );
    }

    // Useful bytes per wire byte, measured against the ceiling the grammar allows. A capture that
    // lands far below the theoretical figure lost payload to damage or to padding, and the gap is
    // worth seeing without opening a spreadsheet.
    let measured = if summary.pushed == 0 {
        0.0
    } else {
        summary.tally.pcm_bytes as f64 / summary.pushed as f64
    };
    let theoretical = CHUNK_RAW as f64 / FULL_AUDIO_FRAME_LEN as f64;
    eprintln!(
        "dump_reassemble: useful bytes per wire byte: measured {measured:.4}, at most {theoretical:.4} \
         ({CHUNK_RAW} raw in a {FULL_AUDIO_FRAME_LEN}-byte frame; padding and shorter final chunks lower it)"
    );
    match out_path {
        Some(path) => eprintln!(
            "dump_reassemble: pcm bytes written to {path}: {}",
            output.written
        ),
        None => eprintln!(
            "dump_reassemble: pcm bytes assembled: {}, not written (no --out)",
            summary.tally.pcm_bytes
        ),
    }
    if let Some(error) = &output.error {
        eprintln!(
            "dump_reassemble: PCM write failed after {} of {} bytes: {error}",
            output.written, summary.tally.pcm_bytes
        );
    }
    eprintln!(
        "dump_reassemble: note: a block is complete only when every chunk it promised arrived and the \
         block checksum matches the assembled bytes. A CRC verifies integrity, never absence; only \
         DUMPEND's block count says how many blocks there were."
    );
}

/// Report a fatal problem with this program's own operation and stop.
fn fail_with(code: i32, message: &str) -> ! {
    eprintln!("dump_reassemble: {message}");
    exit(code);
}

// ---------------------------------------------------------------------------
// Self-test
// ---------------------------------------------------------------------------

/// Synthetic captures and the verdicts each one must produce.
///
/// Every case runs through [`consume`], so what is under test is the shipped path: the read loop, the
/// decoder, the assembler, and the exit-code rule beneath `main`. No board, no files, no tempdirs.
///
/// Damage is applied to raw samples *before* framing, never to bytes already on the wire. A bit flip
/// landing on a shipped record almost always trips that record's own CRC, so the frame is dropped and
/// the assembler never sees the damage — right behaviour, wrong layer being tested. Corrupting before
/// encoding reproduces what a device fault actually looks like: a frame that validates perfectly while
/// carrying wrong samples, catchable only by the block checksum and the missing list.
///
/// Two cases damage the *transport* instead: they stop the stream mid-frame, once inside a block that
/// never closes and once after every block closed. Those exercise a different handoff — the
/// [`Decoder::finish`] / [`BlockAssembler::finish`] pair at the bottom of [`consume`], which runs
/// whenever a person presses Ctrl-C during `cat /dev/cu.usbmodem… > capture.txt` or pulls the cable.
/// The two shapes must be reported differently: the first has lost samples no checksum can prove were
/// ever sent, the second has lost nothing but a partial line.
///
/// Exit codes are asserted through [`Summary::verdict_is_dirty`] rather than by piping a generated
/// capture through this binary: the synthetic streams live here, so an external test would mean
/// committing either a throwaway generator or a fixture blob to cover the straight-line rule in
/// [`exit_code`], whose capture predicate is exactly the one these checks assert. The output-failure
/// half of that rule needs a failing file, which the unit tests below supply.
mod selftest {
    use super::*;
    use asperitas_wire::capture::RING_BLOCKS;
    use asperitas_wire::console::{self, CaptureStatus, DumpSummary, BODY_WINDOW};
    use asperitas_wire::frame::{self, crc16_ccitt};

    /// Chunks per generated block: two at full width plus a short tail, which exercises the
    /// padded-final-chunk path and the length arithmetic in one shape.
    const BLOCK_CHUNKS: u16 = 3;

    /// Raw bytes in a generated block's final chunk: deliberately not [`CHUNK_RAW`], because the
    /// grammar says the last chunk is the short one.
    const TAIL_BYTES: usize = 40;

    /// Blocks per generated stream. Three is the smallest number where one block can die while the
    /// blocks either side of it survive, which is the shape most expectations below assert.
    const BLOCKS: u64 = 3;

    /// Raw bytes one generated block carries.
    const BLOCK_BYTES: usize = (BLOCK_CHUNKS as usize - 1) * CHUNK_RAW + TAIL_BYTES;

    /// Block that loses a whole record, and block whose samples get corrupted: both sit inside the
    /// stream, so neighbours still complete and a refusal cannot hide behind a total collapse.
    const MIDDLE_BLOCK: u32 = 1;
    const FIRST_BLOCK: u32 = 0;

    /// Block ids used only by the single-block cases, kept clear of `0..BLOCKS`.
    const AUDEND_ONLY_BLOCK: u32 = 7;
    const LATE_BLOCK: u32 = 3;
    /// Id of the block begun but never delivered in the cut-after-close case: a half-written frame for
    /// a block nobody else declared cannot be mistaken for a chunk an earlier block still owes.
    const PARTIAL_NEXT_BLOCK: u32 = 4;

    /// The block a mid-block cut lands in. The last one, so the blocks ahead of it are complete and a
    /// refusal cannot be blamed on a capture that never got going.
    const LAST_BLOCK: u32 = BLOCKS as u32 - 1;

    /// Chunk of [`LAST_BLOCK`] whose frame the cut lands inside. Deliberately not the final chunk:
    /// everything from here to the block's summary then fails to arrive, so the missing list has to
    /// name more than the single record the host lost sight of.
    const CUT_CHUNK: u16 = 1;

    /// What a case asserts: its summary, the samples that case assembled, and the samples the clean
    /// stream assembled. Cases that care about sample bytes compare the two; the rest ignore both.
    type Check = fn(summary: &Summary, produced: &[u8], expected: &[u8]) -> Result<(), String>;

    pub(super) fn run() -> i32 {
        let cases: [(&str, Vec<u8>, Check); 16] = [
            ("clean", clean_stream(), expect_clean),
            (
                "record-deleted",
                deleted_record_stream(),
                expect_one_block_missing,
            ),
            (
                "samples-corrupted",
                corrupted_stream(),
                expect_corruption_refused,
            ),
            ("chunks-reordered", reordered_stream(), expect_reordered),
            (
                "start-markers-stripped",
                stripped_stream(),
                expect_nothing_completes,
            ),
            ("audend-alone", audend_only_stream(), expect_audend_alone),
            (
                "chunk-duplicated",
                duplicated_stream(),
                expect_duplicate_idempotent,
            ),
            (
                "chunk-duplicated-flipped",
                conflict_stream(),
                expect_conflict_refused,
            ),
            (
                "late-chunk-after-close",
                late_chunk_stream(),
                expect_late_reported,
            ),
            (
                "stream-cut-inside-an-open-block",
                cut_mid_block_stream(),
                expect_cut_mid_block,
            ),
            (
                "stream-cut-after-everything-closed",
                cut_after_close_stream(),
                expect_cut_after_close,
            ),
            ("dumpend-missing", flatten(blocks(None)), expect_incomplete),
            (
                "whole-block-absent",
                absent_block_stream(),
                expect_incomplete,
            ),
            (
                "dumpend-count-wrong",
                with_dumpend(flatten(blocks(None)), BLOCKS as u32 + 1),
                expect_incomplete,
            ),
            ("empty-stream", Vec::new(), expect_incomplete),
            (
                "overrun-on-a-short-dump",
                [capstat_record(1), clean_stream()].concat(),
                expect_incomplete,
            ),
        ];
        let expected = clean_pcm();

        let mut failures = 0usize;
        // A ring-sized dump is too large to generate, so this exception is asked of the rule
        // itself.
        match ring_fill_overrun_is_accepted() {
            Ok(()) => eprintln!("dump_reassemble: selftest ring-fill-overrun ok"),
            Err(reason) => {
                eprintln!("dump_reassemble: selftest ring-fill-overrun FAILED: {reason}");
                failures += 1;
            }
        }
        for (name, stream, check) in &cases {
            let mut input: &[u8] = stream;
            let mut produced = Vec::new();
            let summary = {
                let mut sink = WriteOrDiscard::to_memory(&mut produced);
                consume(&mut input, &mut sink)
            };
            match check(&summary, &produced, &expected) {
                Ok(()) => eprintln!("dump_reassemble: selftest {name} ok"),
                Err(reason) => {
                    eprintln!("dump_reassemble: selftest {name} FAILED: {reason}");
                    failures += 1;
                }
            }
        }

        if failures == 0 {
            eprintln!(
                "dump_reassemble: selftest passed ({} cases)",
                cases.len() + 1
            );
            0
        } else {
            eprintln!(
                "dump_reassemble: selftest FAILED ({failures} of {} cases)",
                cases.len() + 1
            );
            1
        }
    }

    // ── Stream construction ───────────────────────────────────────────

    /// One block's records, kept apart so a case can drop, repeat, reverse, or re-send one piece
    /// without disturbing any other block.
    struct Block {
        /// Block id as it appears on the wire.
        id: u32,
        /// Chunk records in send order.
        chunks: Vec<Vec<u8>>,
        /// The summary closing this block.
        summary: Vec<u8>,
        /// Raw samples this block's summary checksums.
        raw: Vec<u8>,
    }

    /// Raw bytes chunk `index` carries: full width except the final chunk.
    fn chunk_len(index: u16) -> usize {
        if index + 1 == BLOCK_CHUNKS {
            TAIL_BYTES
        } else {
            CHUNK_RAW
        }
    }

    /// Raw samples for chunk `index` of `block`: deterministic, different for every block and index,
    /// and spanning the whole byte range across a block so mixing two payloads could not slip by.
    fn payload(block: u32, index: u16) -> Vec<u8> {
        (0..chunk_len(index))
            .map(|byte| (((index as usize * 7 + byte) % 256) as u8) ^ block as u8)
            .collect()
    }

    /// Build one block: its chunks, then the summary checksumming the samples as they should be.
    ///
    /// `corrupt` names a byte of the block's samples to flip **before encoding**, so every frame stays
    /// valid while the assembled block stops matching its own checksum. Records are numbered from
    /// `seq`, which advances as the device's would.
    fn build_block(seq: &mut u32, block: u32, corrupt: Option<usize>) -> Block {
        let mut honest = Vec::with_capacity(BLOCK_BYTES);
        for index in 0..BLOCK_CHUNKS {
            honest.extend_from_slice(&payload(block, index));
        }

        let mut sent = honest.clone();
        if let Some(at) = corrupt {
            sent[at] ^= 0xff;
        }

        let mut chunks = Vec::with_capacity(BLOCK_CHUNKS as usize);
        for index in 0..BLOCK_CHUNKS {
            let start = index as usize * CHUNK_RAW;
            chunks.push(chunk_record(
                seq,
                block,
                index,
                &sent[start..start + chunk_len(index)],
            ));
        }
        let summary = summary_record(seq, block, &honest);
        Block {
            id: block,
            chunks,
            summary,
            raw: honest,
        }
    }

    /// Wire bytes of one `AUDIO` record.
    fn chunk_record(seq: &mut u32, block: u32, index: u16, raw: &[u8]) -> Vec<u8> {
        let mut body = [0u8; MAX_BODY];
        let mut frame_buf = [0u8; MAX_FRAME];
        let encoded = dump::audio_record(
            Level::Info,
            *seq,
            *seq * 4,
            block,
            BLOCK_CHUNKS,
            index,
            raw,
            &mut body,
            &mut frame_buf,
        )
        .expect("generated chunk fields are inside the grammar");
        *seq += 1;
        frame_buf[..encoded.len].to_vec()
    }

    /// Wire bytes of the `AUDEND` closing `block`, checksumming `raw`.
    fn summary_record(seq: &mut u32, block: u32, raw: &[u8]) -> Vec<u8> {
        let mut body = [0u8; MAX_BODY];
        let mut frame_buf = [0u8; MAX_FRAME];
        let encoded = dump::audend_record(
            Level::Info,
            *seq,
            *seq * 4,
            block,
            BLOCK_CHUNKS,
            raw.len() as u32,
            crc16_ccitt(raw),
            &mut body,
            &mut frame_buf,
        )
        .expect("generated summary fields are inside the grammar");
        *seq += 1;
        frame_buf[..encoded.len].to_vec()
    }

    /// The blocks of a healthy capture, optionally with one block's samples corrupted.
    fn blocks(corrupt: Option<u32>) -> Vec<Block> {
        let mut seq = 1u32;
        (0..BLOCKS as u32)
            .map(|block| {
                let damaged = if Some(block) == corrupt {
                    Some(0)
                } else {
                    None
                };
                build_block(&mut seq, block, damaged)
            })
            .collect()
    }

    /// Concatenate blocks in send order.
    fn flatten(blocks: Vec<Block>) -> Vec<u8> {
        let mut stream = Vec::new();
        for block in blocks {
            for record in &block.chunks {
                stream.extend_from_slice(record);
            }
            stream.extend_from_slice(&block.summary);
        }
        stream
    }

    /// Wire bytes of one console record carrying `body`.
    fn console_record(body: &[u8]) -> Vec<u8> {
        let mut frame_buf = [0u8; MAX_FRAME];
        let encoded = frame::encode(Level::Info, 0, 0, body, &mut frame_buf);
        frame_buf[..encoded.len].to_vec()
    }

    fn dumpend(blocks: u32) -> Vec<u8> {
        let mut body = [0u8; BODY_WINDOW];
        let n = console::dumpend_body(
            &DumpSummary {
                blocks,
                chunks: 0,
                bytes: 0,
                elapsed_ms: 0,
                refused: 0,
                stall_ms: 0,
                sent: 0,
                dropped_full: 0,
                bytes_dropped: 0,
            },
            &mut body,
        );
        body[..n].to_vec()
    }

    fn with_dumpend(mut stream: Vec<u8>, blocks: u32) -> Vec<u8> {
        stream.extend_from_slice(&console_record(&dumpend(blocks)));
        stream
    }

    fn capstat_body(overrun: u32) -> Vec<u8> {
        let mut body = [0u8; BODY_WINDOW];
        let n = console::capstat_body(
            &CaptureStatus {
                delivered: 0,
                expected: 0,
                overrun,
                max_block_us: 0,
                worst_gap_us: 0,
                audio_exit: 0,
                dumped: 0,
                dropped_full: 0,
            },
            &mut body,
        );
        body[..n].to_vec()
    }

    fn capstat_record(overrun: u32) -> Vec<u8> {
        console_record(&capstat_body(overrun))
    }

    /// The reference stream: every block and the `DUMPEND`, as a healthy device sends them.
    fn clean_stream() -> Vec<u8> {
        with_dumpend(flatten(blocks(None)), BLOCKS as u32)
    }

    /// The middle block gone without a trace, while `DUMPEND` still counts it.
    fn absent_block_stream() -> Vec<u8> {
        let mut built = blocks(None);
        built.remove(MIDDLE_BLOCK as usize);
        with_dumpend(flatten(built), BLOCKS as u32)
    }

    fn ring_fill_overrun_is_accepted() -> Result<(), String> {
        let mut completeness = Completeness::default();
        completeness.record(&capstat_body(1));
        for id in 0..RING_BLOCKS as u32 {
            completeness.block(id);
        }
        completeness.record(&dumpend(RING_BLOCKS as u32));
        require(
            completeness.finish().is_empty(),
            "the overrun ending a ring fill is not damage",
        )
    }

    /// Every block that arrived is sound, and the capture as a whole is still refused.
    fn expect_incomplete(
        summary: &Summary,
        _produced: &[u8],
        _expected: &[u8],
    ) -> Result<(), String> {
        require(summary.refused.is_empty(), "no block is refused")?;
        require(summary.abandoned.is_empty(), "nothing abandoned")?;
        require(
            !summary.incomplete.is_empty(),
            "a broken whole-capture rule",
        )?;
        require(
            summary.verdict_is_dirty(),
            "an incomplete capture is not clean",
        )
    }

    /// The samples that stream must assemble.
    fn clean_pcm() -> Vec<u8> {
        let mut pcm = Vec::new();
        for block in blocks(None) {
            pcm.extend_from_slice(&block.raw);
        }
        pcm
    }

    /// The clean stream's samples with block `gone` left out: the exact output a refusal must
    /// produce, which is how the cases below prove a refused block contributes none of its chunks
    /// rather than contributing the ones that happened to arrive.
    fn expected_without(gone: usize) -> Vec<u8> {
        let all = clean_pcm();
        let mut out = Vec::with_capacity(all.len() - BLOCK_BYTES);
        for block in 0..BLOCKS as usize {
            if block == gone {
                continue;
            }
            let start = block * BLOCK_BYTES;
            out.extend_from_slice(&all[start..start + BLOCK_BYTES]);
        }
        out
    }

    /// One whole record deleted: the middle chunk of the middle block. Exactly the loss a ring-buffer
    /// wrap produces, and exactly the loss a checksum over the bytes that did arrive cannot see.
    fn deleted_record_stream() -> Vec<u8> {
        let mut stream = Vec::new();
        for block in blocks(None) {
            for (index, record) in block.chunks.iter().enumerate() {
                if block.id == MIDDLE_BLOCK && index == 1 {
                    continue;
                }
                stream.extend_from_slice(record);
            }
            stream.extend_from_slice(&block.summary);
        }
        stream
    }

    /// A capture that stops mid-frame inside a chunk of the block that never closes: a cable pulled,
    /// or Ctrl-C landing between two writes.
    ///
    /// Every whole record before the cut is delivered, including the whole of the preceding blocks, and
    /// then the bytes run out half-way through a base64 body with no `AUDEND` anywhere behind it.
    fn cut_mid_block_stream() -> Vec<u8> {
        let built = blocks(None);
        let mut stream = Vec::new();
        for block in &built[..LAST_BLOCK as usize] {
            for record in &block.chunks {
                stream.extend_from_slice(record);
            }
            stream.extend_from_slice(&block.summary);
        }

        let open = &built[LAST_BLOCK as usize];
        for record in &open.chunks[..CUT_CHUNK as usize] {
            stream.extend_from_slice(record);
        }
        stream.extend_from_slice(cut_inside_payload(&open.chunks[CUT_CHUNK as usize]));
        stream
    }

    /// A capture that stops mid-frame *after* the final `AUDEND`: every block closed, and the reader
    /// lost a partial line on the way.
    ///
    /// The other half of [`cut_mid_block_stream`]'s distinction. This transfer completed, so the
    /// honest report is clean-plus-a-byte-count rather than loss; the fragment is the first chunk of a
    /// block nobody declared, which is how an interrupted next block looks on a real port.
    fn cut_after_close_stream() -> Vec<u8> {
        // The sequence number the device would have used next, so the fragment reads as the start of
        // the following block rather than a replay of one already counted.
        let mut seq = 1 + BLOCKS as u32 * (BLOCK_CHUNKS as u32 + 1);
        let next = build_block(&mut seq, PARTIAL_NEXT_BLOCK, None);
        let mut stream = clean_stream();
        stream.extend_from_slice(cut_inside_payload(&next.chunks[0]));
        stream
    }

    /// The leading part of a chunk record's base64 payload, framing intact: what a host holds when a
    /// writer is cut off mid-frame.
    ///
    /// The offset comes from the grammar rather than from a counted constant, because the claim these
    /// cases make depends on the cut landing *inside* a frame. A literal offset that a wider
    /// [`CHUNK_RAW`] slid past the end of the record would quietly turn both cases into the
    /// whole-record deletion [`deleted_record_stream`] already covers.
    fn cut_inside_payload(record: &[u8]) -> &[u8] {
        let payload_start = PREFIX_LEN + AUDIO_HEADER_LEN;
        let payload_end = record.len() - TRAILER_LEN;
        debug_assert!(
            payload_end > payload_start,
            "generated chunk carries no payload to cut inside"
        );
        &record[..payload_start + (payload_end - payload_start) / 2]
    }

    /// One sample byte corrupted inside the first block. Every frame still validates, so only the
    /// block checksum stands between this capture and a false "complete".
    fn corrupted_stream() -> Vec<u8> {
        flatten(blocks(Some(FIRST_BLOCK)))
    }

    /// Every block's chunks delivered back-to-front, with each summary still closing its own block:
    /// arrival order differs from placement order for all chunks at once. Blocks stay sequential
    /// because one producer writing two of them at once is loss rather than concurrency (see
    /// [`BlockAssembler`]).
    fn reordered_stream() -> Vec<u8> {
        let mut stream = Vec::new();
        for block in blocks(None) {
            for record in block.chunks.iter().rev() {
                stream.extend_from_slice(record);
            }
            stream.extend_from_slice(&block.summary);
        }
        with_dumpend(stream, BLOCKS as u32)
    }

    /// Remove every `~`: the blind spot `frame.rs` documents, where a record that lost its start
    /// marker raises no integrity failure whatsoever. Bodies are sanitised on the way out, so nothing
    /// else in the stream can carry that byte.
    fn stripped_stream() -> Vec<u8> {
        clean_stream()
            .into_iter()
            .filter(|byte| *byte != b'~')
            .collect()
    }

    /// A summary whose block never had a single chunk sent. Its id is nobody else's, so no leftover
    /// state can be mistaken for its chunks.
    fn audend_only_stream() -> Vec<u8> {
        let mut seq = 1u32;
        build_block(&mut seq, AUDEND_ONLY_BLOCK, None).summary
    }

    /// A clean stream with one chunk per block repeated verbatim immediately after itself: the retry
    /// a lossy link expects.
    fn duplicated_stream() -> Vec<u8> {
        let mut stream = Vec::new();
        for block in blocks(None) {
            for (index, record) in block.chunks.iter().enumerate() {
                stream.extend_from_slice(record);
                if index == 0 {
                    stream.extend_from_slice(record);
                }
            }
            stream.extend_from_slice(&block.summary);
        }
        with_dumpend(stream, BLOCKS as u32)
    }

    /// A clean stream with one chunk per block re-sent carrying *different* samples under a frame that
    /// validates. Two candidate shapes for one index, which no preference for the newer arrival makes
    /// trustworthy.
    fn conflict_stream() -> Vec<u8> {
        let mut seq = 1u32;
        let mut stream = Vec::new();
        for block in 0..BLOCKS as u32 {
            let built = build_block(&mut seq, block, None);
            for (index, record) in built.chunks.iter().enumerate() {
                stream.extend_from_slice(record);
                if index == 0 {
                    let mut flipped = payload(block, 0);
                    flipped[0] ^= 0x5a;
                    stream.extend_from_slice(&chunk_record(&mut seq, block, 0, &flipped));
                }
            }
            stream.extend_from_slice(&built.summary);
        }
        stream
    }

    /// A block that completed, followed by a re-send of one of its chunks after its summary.
    fn late_chunk_stream() -> Vec<u8> {
        let mut seq = 1u32;
        let block = build_block(&mut seq, LATE_BLOCK, None);
        let mut stream = Vec::new();
        for record in &block.chunks {
            stream.extend_from_slice(record);
        }
        stream.extend_from_slice(&block.summary);
        stream.extend_from_slice(&block.chunks[1]);
        stream
    }

    // ── Expectations ──────────────────────────────────────────────────

    /// Nothing damaged: every block proved itself and the samples are the ones that were sent.
    fn expect_clean(summary: &Summary, produced: &[u8], expected: &[u8]) -> Result<(), String> {
        require(
            summary.tally.blocks_completed == BLOCKS,
            "all blocks complete",
        )?;
        require(summary.refused.is_empty(), "nothing refused")?;
        require(summary.abandoned.is_empty(), "nothing abandoned")?;
        require(!summary.verdict_is_dirty(), "a clean capture is clean")?;
        require(summary.law_holds(), "the accounting law balances")?;
        require(
            summary.blocks.len() == BLOCKS as usize,
            "one manifest row per block",
        )?;
        require(produced == expected, "assembled samples equal the source")
    }

    /// A capture cut off inside a block that never closed. The un-delivered samples are gone and
    /// nothing can prove they were ever sent, so the block is abandoned rather than refused, every
    /// index from the cut onwards is named, and the verdict is dirty.
    fn expect_cut_mid_block(
        summary: &Summary,
        produced: &[u8],
        _expected: &[u8],
    ) -> Result<(), String> {
        require(
            summary.tally.blocks_completed == BLOCKS - 1,
            "the blocks that closed before the cut still complete",
        )?;
        require(summary.refused.is_empty(), "no block is refused")?;
        require(summary.abandoned.len() == 1, "one abandoned block")?;
        let abandoned = summary.abandoned[0];
        require(
            abandoned.block == LAST_BLOCK,
            "the abandoned block is the one the cut landed in",
        )?;
        require(
            abandoned.missing.count() == (BLOCK_CHUNKS - CUT_CHUNK) as usize,
            "every chunk from the cut onwards is named",
        )?;
        for index in CUT_CHUNK..BLOCK_CHUNKS {
            require(
                abandoned.missing.contains(index),
                "the missing list names a chunk that never arrived",
            )?;
        }
        for index in 0..CUT_CHUNK {
            require(
                !abandoned.missing.contains(index),
                "a chunk that arrived whole is not named missing",
            )?;
        }
        require(
            produced == expected_without(LAST_BLOCK as usize),
            "an abandoned block hands out none of its bytes",
        )?;
        require(
            summary.stats.bad_frames == 0,
            "a frame that never ended is not a bad frame",
        )?;
        require(
            summary.stats.discarded_bytes > 0,
            "the half frame is charged to discarded bytes",
        )?;
        require(
            summary.law_holds(),
            "the accounting law balances across the cut",
        )?;
        require(summary.verdict_is_dirty(), "a cut capture is not clean")
    }

    /// A capture cut off after every block closed: the transfer completed and only a partial line was
    /// lost, so the verdict stays clean and the lost bytes get a number instead of a refusal. Without
    /// that number a person cannot tell their own Ctrl-C from a device fault.
    fn expect_cut_after_close(
        summary: &Summary,
        produced: &[u8],
        expected: &[u8],
    ) -> Result<(), String> {
        require(
            summary.tally.blocks_completed == BLOCKS,
            "every closed block completes",
        )?;
        require(summary.refused.is_empty(), "nothing refused")?;
        require(
            summary.abandoned.is_empty(),
            "a cut after the last summary abandons nothing",
        )?;
        require(produced == expected, "the cut costs no samples")?;
        require(
            summary.stats.discarded_bytes > 0,
            "the cut is visible as discarded bytes",
        )?;
        require(
            summary.law_holds(),
            "the accounting law balances across the cut",
        )?;
        require(
            !summary.verdict_is_dirty(),
            "a capture that delivered everything it framed is clean",
        )
    }

    /// A deleted record is named by index, and the block around the hole yields no samples at all.
    fn expect_one_block_missing(
        summary: &Summary,
        produced: &[u8],
        _all: &[u8],
    ) -> Result<(), String> {
        require(
            summary.tally.blocks_completed == BLOCKS - 1,
            "two blocks complete",
        )?;
        require(summary.refused.len() == 1, "one block refused")?;
        let (block, reason) = summary.refused[0];
        require(
            block == MIDDLE_BLOCK,
            "the refused block is the one with a hole",
        )?;
        match reason {
            Failure::Missing(missing) => {
                require(missing.count() == 1, "exactly one chunk missing")?;
                require(
                    missing.contains(1),
                    "the missing list names the deleted chunk",
                )?;
            }
            other => return Err(format!("expected a missing-chunk refusal, got {other:?}")),
        }
        require(
            produced == expected_without(MIDDLE_BLOCK as usize),
            "a refused block hands out none of its bytes",
        )
    }

    /// Wrong samples inside valid frames reach the block checksum, which is the only thing left
    /// standing between them and a completed block.
    fn expect_corruption_refused(
        summary: &Summary,
        produced: &[u8],
        _all: &[u8],
    ) -> Result<(), String> {
        require(
            summary.stats.bad_frames == 0,
            "no frame complains: the damage rode in inside valid records",
        )?;
        require(
            summary.tally.blocks_completed == BLOCKS - 1,
            "two blocks survive",
        )?;
        require(summary.refused.len() == 1, "one block refused")?;
        let (block, reason) = summary.refused[0];
        require(
            block == FIRST_BLOCK,
            "the refused block is the corrupted one",
        )?;
        match reason {
            Failure::Crc { .. } => {}
            other => return Err(format!("expected a checksum refusal, got {other:?}")),
        }
        require(
            produced == expected_without(FIRST_BLOCK as usize),
            "the corrupted block hands out no samples",
        )
    }

    /// Placement at `chunk_index · CHUNK_RAW` means permutation is structurally impossible rather
    /// than merely unlikely: the same chunks in any order yield the same bytes.
    fn expect_reordered(summary: &Summary, produced: &[u8], expected: &[u8]) -> Result<(), String> {
        require(
            summary.tally.blocks_completed == BLOCKS,
            "all blocks complete",
        )?;
        require(summary.refused.is_empty(), "nothing refused")?;
        require(!summary.verdict_is_dirty(), "arrival order is not damage")?;
        require(
            produced == expected,
            "reversed arrival yields byte-identical samples",
        )
    }

    /// The documented blind spot made concrete: without start markers there is nothing to decode, and
    /// the only honest report is that every byte went away.
    fn expect_nothing_completes(
        summary: &Summary,
        produced: &[u8],
        _expected: &[u8],
    ) -> Result<(), String> {
        require(
            summary.tally.blocks_completed == 0,
            "stripping start markers completes nothing",
        )?;
        require(
            summary.tally.chunks_stored == 0,
            "no chunk reaches the assembler",
        )?;
        require(produced.is_empty(), "no samples handed out")?;
        require(summary.law_holds(), "the accounting law still balances")?;
        require(
            summary.pushed > 0 && summary.stats.discarded_bytes == summary.pushed,
            "every byte is charged to discarded_bytes",
        )
    }

    /// A summary alone proves nothing except what was owed.
    fn expect_audend_alone(
        summary: &Summary,
        produced: &[u8],
        _expected: &[u8],
    ) -> Result<(), String> {
        require(summary.tally.blocks_completed == 0, "nothing completes")?;
        require(summary.refused.len() == 1, "the lone summary is refused")?;
        match summary.refused[0].1 {
            Failure::Missing(missing) if missing.count() == BLOCK_CHUNKS as usize => require(
                missing.contains(0) && missing.contains(BLOCK_CHUNKS - 1),
                "the missing list spans the whole block",
            ),
            other => Err(format!("expected a full missing list, got {other:?}")),
        }?;
        require(produced.is_empty(), "no samples handed out")
    }

    /// A byte-identical retry changes nothing — not the counters that gate CI, not the samples.
    fn expect_duplicate_idempotent(
        summary: &Summary,
        produced: &[u8],
        expected: &[u8],
    ) -> Result<(), String> {
        require(
            summary.tally.duplicate_chunks == BLOCKS,
            "one retry recognised per block",
        )?;
        require(summary.tally.conflicts == 0, "a retry is not a conflict")?;
        require(
            summary.tally.blocks_completed == BLOCKS,
            "all blocks complete",
        )?;
        require(!summary.verdict_is_dirty(), "a retry is not damage")?;
        require(produced == expected, "identical samples")
    }

    /// The same index twice with different bytes leaves the block with two candidate shapes, so it
    /// gets no verdict but a refusal naming the index.
    fn expect_conflict_refused(
        summary: &Summary,
        produced: &[u8],
        _expected: &[u8],
    ) -> Result<(), String> {
        require(
            summary.tally.conflicts == BLOCKS,
            "one conflicting re-send per block",
        )?;
        require(
            summary.tally.blocks_completed == 0,
            "every block is refused",
        )?;
        require(
            summary.refused.len() == BLOCKS as usize,
            "one refusal per block",
        )?;
        for (block, reason) in &summary.refused {
            match reason {
                Failure::Conflict { index: 0 } => {}
                other => {
                    return Err(format!(
                        "block {block:04x}: expected a conflict, got {other:?}"
                    ))
                }
            }
        }
        require(
            produced.is_empty(),
            "a conflicted block hands out no samples",
        )
    }

    /// Completion is final: a chunk arriving afterwards is reported, and does not reopen a verdict
    /// already published.
    fn expect_late_reported(
        summary: &Summary,
        produced: &[u8],
        _expected: &[u8],
    ) -> Result<(), String> {
        require(
            summary.tally.blocks_completed == 1,
            "the block completed first",
        )?;
        require(
            summary.tally.late_records == 1,
            "the re-send is reported late",
        )?;
        require(
            summary.refused.is_empty(),
            "a late chunk does not undo completion",
        )?;
        require(
            produced.len() == BLOCK_BYTES,
            "the completed block's samples stand",
        )
    }

    fn require(condition: bool, what: &str) -> Result<(), String> {
        if condition {
            Ok(())
        } else {
            Err(format!("expected: {what}"))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Takes `room` bytes, at most `per_call` at a time, then fails.
        struct Failing {
            taken: Vec<u8>,
            room: usize,
            per_call: usize,
            flush_fails: bool,
        }

        impl Failing {
            fn new(room: usize) -> Self {
                Self {
                    taken: Vec::new(),
                    room,
                    per_call: usize::MAX,
                    flush_fails: false,
                }
            }
        }

        impl Write for Failing {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let n = bytes
                    .len()
                    .min(self.per_call)
                    .min(self.room - self.taken.len());
                if n == 0 {
                    return Err(io::ErrorKind::StorageFull.into());
                }
                self.taken.extend_from_slice(&bytes[..n]);
                Ok(n)
            }

            fn flush(&mut self) -> io::Result<()> {
                if self.flush_fails {
                    Err(io::ErrorKind::Other.into())
                } else {
                    Ok(())
                }
            }
        }

        fn run_clean(file: &mut Failing) -> (Summary, Output) {
            let stream = clean_stream();
            let mut input: &[u8] = &stream;
            let mut sink = WriteOrDiscard::to_file(Some(file));
            let summary = consume(&mut input, &mut sink);
            (summary, sink.finish())
        }

        #[test]
        fn a_write_error_counts_what_got_through_and_exits_2() {
            // Short writes, then a failure inside the second block.
            let room = BLOCK_BYTES + 100;
            let mut file = Failing::new(room);
            file.per_call = 64;
            let (summary, output) = run_clean(&mut file);

            assert_eq!(output.written, room as u64);
            assert_eq!(file.taken, clean_pcm()[..room]);
            assert_eq!(
                output.error.as_ref().map(io::Error::kind),
                Some(io::ErrorKind::StorageFull)
            );
            assert_eq!(summary.tally.blocks_completed, BLOCKS);
            assert_eq!(exit_code(&summary, output.error.is_some()), 2);
        }

        #[test]
        fn a_flush_error_exits_2() {
            let mut file = Failing::new(usize::MAX);
            file.flush_fails = true;
            let (summary, output) = run_clean(&mut file);

            assert_eq!(
                output.error.as_ref().map(io::Error::kind),
                Some(io::ErrorKind::Other)
            );
            assert_eq!(exit_code(&summary, output.error.is_some()), 2);
        }

        #[test]
        fn a_healthy_file_takes_every_byte_and_exits_0() {
            let mut file = Failing::new(usize::MAX);
            let (summary, output) = run_clean(&mut file);

            assert!(output.error.is_none());
            assert_eq!(output.written, summary.tally.pcm_bytes);
            assert_eq!(file.taken, clean_pcm());
            assert_eq!(exit_code(&summary, output.error.is_some()), 0);
        }
    }
}
