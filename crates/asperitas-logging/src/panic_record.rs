//! The text of a panic record, `PANIC: <msg> at <file>:<line>:<col>`, fitted to a small buffer.
//!
//! The location is what a bench session needs most and it comes last on the wire, so it is
//! rendered first and the message gets only the room left over. A message that does not fit is
//! cut; the location is not. A very long file path (a dependency's absolute registry path) keeps
//! its tail behind a `...`.
//!
//! Both cuts land on character boundaries, because a reader that stops at the first invalid byte
//! would otherwise lose the location behind a split character.
//!
//! This runs inside the panic handler, so nothing here may panic. It is apart from that handler
//! so that the host can test it.

#![cfg_attr(
    not(test),
    deny(
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic
    )
)]

use core::fmt::{self, Display, Write};

use asperitas_wire::body::BodyWriter;

/// Size of the panic message buffer, in bytes.
///
/// A local on the panic stack, so it stays small on purpose: the alternative is a
/// 228-byte `MAX_FRAME` array, and this handler runs on a stack that may already be
/// nearly exhausted.
pub(crate) const PANIC_MSG_BUF: usize = 128;

/// Longest file path written into a record, in bytes, the `...` of a shortened one included.
const MAX_FILE: usize = 64;

/// Room for ` at `, a [`MAX_FILE`] path and two `:` each followed by a ten-digit `u32`.
const SUFFIX_CAP: usize = 4 + MAX_FILE + 2 * 11;

/// Render a panic record into `out` and return the number of bytes written.
///
/// `location` is `(file, line, column)`. An `out` too small even for the location gets as much
/// of the location as fits.
pub(crate) fn render(
    message: &dyn Display,
    location: Option<(&str, u32, u32)>,
    out: &mut [u8],
) -> usize {
    let mut scratch = [0u8; SUFFIX_CAP];
    let mut suffix = BodyWriter::new(&mut scratch);
    if let Some((file, line, column)) = location {
        let (ellipsis, tail) = file_tail(file);
        let _ = write!(suffix, " at {ellipsis}{tail}:{line}:{column}");
    }
    let suffix_len = suffix.filled();

    let room = out.len().saturating_sub(suffix_len);
    let mut head = CharCutWriter {
        buf: out.get_mut(..room).unwrap_or_default(),
        len: 0,
        cut: false,
    };
    let _ = write!(head, "PANIC: {message}");
    let head_len = head.len;

    // No trailing CRLF: this text becomes the *body* of a framed record, and the frame
    // supplies the delimiter. A CR or LF inside a body would only be neutralised to `_`
    // by the sanitiser, so the line break belongs to the framing and nowhere else.
    let mut tail = BodyWriter::new(out.get_mut(head_len..).unwrap_or_default());
    tail.put(scratch.get(..suffix_len).unwrap_or_default());
    head_len + tail.filled()
}

/// Split `file` into a prefix marker and the part of the path to print after it.
fn file_tail(file: &str) -> (&'static str, &str) {
    const ELLIPSIS: &str = "...";
    if file.len() <= MAX_FILE {
        return ("", file);
    }
    let mut start = file.len() - (MAX_FILE - ELLIPSIS.len());
    while !file.is_char_boundary(start) {
        start += 1;
    }
    (ELLIPSIS, file.get(start..).unwrap_or_default())
}

/// A [`Write`] that keeps whole characters up to the end of its buffer, then nothing more.
struct CharCutWriter<'a> {
    buf: &'a mut [u8],
    len: usize,
    /// Set by the first cut. A `Display` impl may ignore the returned error and keep writing,
    /// and a later short piece must not land after the gap.
    cut: bool,
}

impl Write for CharCutWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.cut {
            return Err(fmt::Error);
        }
        let room = self.buf.get_mut(self.len..).unwrap_or_default();
        let mut n = s.len().min(room.len());
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        if let (Some(dst), Some(src)) = (room.get_mut(..n), s.as_bytes().get(..n)) {
            dst.copy_from_slice(src);
            self.len += n;
        }
        self.cut = n < s.len();
        if self.cut {
            Err(fmt::Error)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::{format, string::String, string::ToString};

    const LOCATION: Option<(&str, u32, u32)> = Some(("src/bin/panictest.rs", 128, 9));
    const SUFFIX: &str = " at src/bin/panictest.rs:128:9";

    fn rendered(message: &dyn Display, location: Option<(&str, u32, u32)>) -> String {
        let mut buf = [0u8; PANIC_MSG_BUF];
        let len = render(message, location, &mut buf);
        String::from_utf8(buf[..len].to_vec()).expect("the record is valid UTF-8")
    }

    #[test]
    fn a_long_message_keeps_the_location() {
        let text = rendered(&"x".repeat(300), LOCATION);
        assert_eq!(text.len(), PANIC_MSG_BUF);
        assert!(text.starts_with("PANIC: xxx"), "{text}");
        assert!(text.ends_with(SUFFIX), "{text}");
    }

    #[test]
    fn a_multibyte_message_is_cut_between_characters() {
        for offset in 0..4 {
            let message = "a".repeat(offset) + &"\u{1F980}".repeat(80);
            let text = rendered(&message, LOCATION);
            assert!(text.ends_with(SUFFIX), "{text}");
            assert!(text.len() > PANIC_MSG_BUF - 4, "{text}");
        }
    }

    #[test]
    fn nothing_follows_the_cut_even_if_display_carries_on() {
        struct Ignores;
        impl Display for Ignores {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                let _ = f.write_str(&"a".repeat(90));
                let _ = f.write_str("\u{1F980}");
                let _ = f.write_str("b");
                Ok(())
            }
        }
        // Room for the message is 128 - 30 = 98: "PANIC: " and 90 bytes leave one.
        let text = rendered(&Ignores, LOCATION);
        assert_eq!(text, format!("PANIC: {}{SUFFIX}", "a".repeat(90)));
    }

    #[test]
    fn a_long_path_keeps_its_tail() {
        // The 61 bytes kept would start inside the two-byte character, which is dropped whole.
        let kept = "d".repeat(54) + "/lib.rs";
        let file = "/home/u/.cargo/registry/".to_string() + "\u{e9}" + &kept[1..];
        let expected = format!(" at ...{}:{}:{}", &kept[1..], u32::MAX, u32::MAX);

        let text = rendered(&"x".repeat(300), Some((&file, u32::MAX, u32::MAX)));
        assert!(text.starts_with("PANIC: xxx"), "{text}");
        assert!(text.ends_with(&expected), "{text}");
    }

    #[test]
    fn a_short_message_is_unchanged() {
        assert_eq!(rendered(&"m", Some(("f", 1, 2))), "PANIC: m at f:1:2");
        assert_eq!(rendered(&"m", None), "PANIC: m");
    }

    #[test]
    fn a_tiny_buffer_truncates() {
        let mut small = [0u8; 5];
        assert_eq!(render(&"message", Some(("f", 1, 2)), &mut small), 5);
        assert_eq!(&small, b" at f");
        assert_eq!(render(&"message", None, &mut small), 5);
        assert_eq!(&small, b"PANIC");
        assert_eq!(render(&"message", Some(("f", 1, 2)), &mut []), 0);
    }
}
