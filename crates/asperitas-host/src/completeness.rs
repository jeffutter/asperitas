//! Whether a console stream holds a whole dump, not only whole blocks.
//!
//! [`BlockAssembler`](crate::assemble::BlockAssembler) proves each block it sees. It cannot know
//! about a block that never appeared, which is what [`Completeness`] is for.

use asperitas_wire::capture::RING_BLOCKS;
use asperitas_wire::console::{CaptureStatus, DumpSummary};

/// The whole-capture rules. Feed it every record body and every completed block id, then ask
/// [`finish`](Self::finish) for the violations.
///
/// - Completed block ids run 0, 1, 2 and so on. Ids are the producer's sequence numbers, a run
///   dumps once, and the device ships blocks in order.
/// - There is exactly one `DUMPEND`, and its `blocks=` equals the number of completed blocks.
/// - At least one block completed.
/// - No `CAPSTAT` reports `overrun` above 0 (the counter is since boot, so the largest value
///   seen counts). One case is not a failure: `overrun=1` in a dump of exactly
///   [`RING_BLOCKS`] blocks. That is a ring-fill build, where the full ring refusing the next
///   claim is how the capture window is meant to end. The dump size is the evidence because a
///   late attach loses `RIGCFG`.
///
/// A stream with no `CAPSTAT` passes the overrun rule. A `CAPSTAT` or `DUMPEND` body that does
/// not parse is a violation, so an overrun cannot hide in one.
#[derive(Debug, Default)]
pub struct Completeness {
    completed: usize,
    next_id: u32,
    dump_ends: usize,
    promised: u32,
    overrun: u32,
    problems: Vec<String>,
}

impl Completeness {
    /// Note one record body. Records other than `DUMPEND` and `CAPSTAT` are ignored.
    pub fn record(&mut self, body: &[u8]) {
        if body.starts_with(b"DUMPEND ") {
            match DumpSummary::parse(body) {
                Some(end) => {
                    self.dump_ends += 1;
                    self.promised = end.blocks;
                }
                None => self.problems.push("unparsed DUMPEND record".into()),
            }
        } else if body.starts_with(b"CAPSTAT ") {
            match CaptureStatus::parse(body) {
                Some(status) => self.overrun = self.overrun.max(status.overrun),
                None => self.problems.push("unparsed CAPSTAT record".into()),
            }
        }
    }

    /// Note that block `id` completed.
    pub fn block(&mut self, id: u32) {
        if id != self.next_id {
            self.problems.push(format!(
                "block ids not contiguous from 0: expected block {}, got {id}",
                self.next_id
            ));
        }
        self.next_id = id.wrapping_add(1);
        self.completed += 1;
    }

    /// Every violation, one string each; empty when the capture is whole.
    pub fn finish(mut self) -> Vec<String> {
        if self.completed == 0 {
            self.problems.push("no complete block".into());
        }
        match self.dump_ends {
            0 => self
                .problems
                .push("no DUMPEND: the stream ends before the dump does".into()),
            1 if self.promised as usize != self.completed => self.problems.push(format!(
                "DUMPEND says blocks={}, {} completed",
                self.promised, self.completed
            )),
            1 => {}
            n => self
                .problems
                .push(format!("{n} DUMPEND records, expected one")),
        }
        let ring_fill =
            self.overrun == 1 && self.dump_ends == 1 && self.promised as usize == RING_BLOCKS;
        if self.overrun > 0 && !ring_fill {
            self.problems.push(format!(
                "CAPSTAT overrun={}: the capture ring refused blocks",
                self.overrun
            ));
        }
        self.problems
    }
}
