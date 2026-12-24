//! Scan for the end of a plain run of JSON string text, shared by the
//! request-header reader, the 422 hoist and the response writer: word by word,
//! and in blocks the compiler turns into vector compares once a run is long (a
//! cookie, a bearer token, a content security policy).
//!
//! Safe and portable: eight bytes are loaded as one little-endian `u64`, so
//! the lowest flagged byte is the first one in memory on every target.

/// `0x01` in every byte.
const ONES: u64 = u64::MAX / 255;
/// The high bit of every byte.
const HIGHS: u64 = ONES << 7;
/// A space, `"` and `\` in every byte.
const SPACES: u64 = ONES * 0x20;
const QUOTES: u64 = ONES * 0x22;
const BACKSLASHES: u64 = ONES * 0x5C;

/// A run this long goes on in blocks of the same size.  Most header values are
/// shorter and never pay for the switch.
const BLOCK: usize = 64;

/// Flag (with its high bit) every byte of `word` that is `"`, `\` or a control
/// character.  Only the lowest flag below `0x80` is exact (Mycroft's test: a
/// borrow reaches only bytes above a flagged one), and a byte `>= 0x80` may be
/// flagged as well; [`run_end`] masks or adds those.
#[inline]
const fn stops(word: u64) -> u64 {
    word.wrapping_sub(SPACES)
        | (word ^ QUOTES).wrapping_sub(ONES)
        | (word ^ BACKSLASHES).wrapping_sub(ONES)
}

/// Whether `byte` ends a plain run: `"`, `\`, a control character and, for a
/// header value (`LATIN1`), every byte `>= 0x80`.
#[inline]
pub const fn is_stop<const LATIN1: bool>(byte: u8) -> bool {
    matches!(byte, b'"' | b'\\' | 0..=0x1F) || (LATIN1 && byte >= 0x80)
}

/// Index of the first byte at or after `at` that ends a plain run (see
/// [`is_stop`]), or `bytes.len()` when the run reaches the end.
///
/// `LATIN1 = false` scans UTF-8 text, where a byte `>= 0x80` is plain;
/// `LATIN1 = true` scans a header value, where it needs its own encoding.
#[inline]
pub fn run_end<const LATIN1: bool>(bytes: &[u8], mut at: usize) -> usize {
    let long = at + BLOCK;
    while let Some(chunk) = bytes.get(at..).and_then(<[u8]>::first_chunk::<8>) {
        let word = u64::from_le_bytes(*chunk);
        let flags = if LATIN1 {
            (stops(word) | word) & HIGHS
        } else {
            stops(word) & !word & HIGHS
        };
        if flags != 0 {
            return at + flags.trailing_zeros() as usize / 8;
        }
        at += 8;
        if at == long {
            at = skip_blocks::<LATIN1>(bytes, at);
        }
    }
    while let Some(&byte) = bytes.get(at)
        && !is_stop::<LATIN1>(byte)
    {
        at += 1;
    }
    at
}

/// Whether any byte of `block` [`is_stop`].
#[inline]
pub fn has_stop<const LATIN1: bool, const N: usize>(block: &[u8; N]) -> bool {
    // Every byte is looked at, as numbers: without a branch in it the loop is a
    // few vector compares.
    let stops = block.iter().fold(0, |stops, &byte| {
        stops
            | u8::from(byte == b'"')
            | u8::from(byte == b'\\')
            | u8::from(byte < 0x20)
            | (u8::from(LATIN1) & (byte >> 7))
    });
    stops != 0
}

/// Step over the whole blocks of plain bytes from `at` on.
#[inline(never)]
fn skip_blocks<const LATIN1: bool>(bytes: &[u8], mut at: usize) -> usize {
    while let Some(block) = bytes.get(at..).and_then(<[u8]>::first_chunk::<BLOCK>)
        && !has_stop::<LATIN1, BLOCK>(block)
    {
        at += BLOCK;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Interpreted, a sample of the bytes and places has to do.
    const STEP: usize = if cfg!(miri) { 29 } else { 1 };

    /// The byte-by-byte definition the word scan must agree with.
    fn reference<const LATIN1: bool>(bytes: &[u8], at: usize) -> usize {
        (at..bytes.len())
            .find(|&i| is_stop::<LATIN1>(bytes[i]))
            .unwrap_or(bytes.len())
    }

    /// Every byte value at every offset of a two-word window, next to every
    /// neighbour that could borrow from or into it.
    #[test]
    fn word_scan_finds_the_first_stop_at_every_offset() {
        for byte in (0..=u8::MAX).step_by(STEP) {
            for at in 0..20 {
                for next in [
                    0x00, 0x01, 0x1F, 0x20, 0x21, 0x23, 0x5B, 0x5D, 0x7F, 0x80, 0xFF,
                ] {
                    let mut text = [b'a'; 21];
                    text[at] = byte;
                    text[at + 1] = next;
                    for from in [0, 1, at] {
                        assert_eq!(
                            run_end::<false>(&text, from),
                            reference::<false>(&text, from),
                            "utf-8: {byte:#x} then {next:#x} at {at}, from {from}"
                        );
                        assert_eq!(
                            run_end::<true>(&text, from),
                            reference::<true>(&text, from),
                            "latin-1: {byte:#x} then {next:#x} at {at}, from {from}"
                        );
                    }
                }
            }
        }
    }

    /// Runs that go through the block scan: every plain byte in them, and a
    /// stop at every place in and around the blocks.
    #[test]
    fn a_long_run_ends_at_the_first_stop() {
        let plain: Vec<u8> = (b' '..=0x7F)
            .filter(|&byte| !is_stop::<true>(byte))
            .cycle()
            .take(4 * BLOCK)
            .collect();
        for at in (0..plain.len()).step_by(STEP) {
            for stop in [b'"', b'\\', 0x1F, 0x80, 0xFF] {
                let mut text = plain.clone();
                text[at] = stop;
                for from in [0, 5] {
                    assert_eq!(
                        run_end::<false>(&text, from),
                        reference::<false>(&text, from),
                        "utf-8: {stop:#x} at {at}, from {from}"
                    );
                    assert_eq!(
                        run_end::<true>(&text, from),
                        reference::<true>(&text, from),
                        "latin-1: {stop:#x} at {at}, from {from}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_run_without_a_stop_ends_at_the_end() {
        for len in (0..40).chain(2 * BLOCK - 1..=2 * BLOCK + 1) {
            let text = vec![b'z'; len];
            for at in 0..=len {
                assert_eq!(run_end::<false>(&text, at), len);
                assert_eq!(run_end::<true>(&text, at), len);
            }
        }
    }
}
