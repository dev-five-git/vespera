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
/// XOR with this swaps `"` (`0x22`) and the space (`0x20`) in every byte: the
/// quote and the control characters are then all below `0x21`, one comparison.
const QUOTE_FOR_SPACE: u64 = ONES * 0x02;
const LOWEST_PLAIN: u64 = ONES * 0x21;
/// A `\` in every byte.
const BACKSLASHES: u64 = ONES * 0x5C;

/// A run this long goes on in blocks of the same size.  Most header values are
/// shorter and never pay for the switch.
const BLOCK: usize = 64;

/// Flag (with its high bit) every byte of `word` that is `"`, `\` or a control
/// character.  Only the lowest flag below `0x80` is exact (Mycroft's test: a
/// borrow reaches only bytes above a flagged one), and a byte `>= 0x80` may be
/// flagged as well; [`after_run`] masks or adds those.
#[inline]
const fn stops(word: u64) -> u64 {
    (word ^ QUOTE_FOR_SPACE).wrapping_sub(LOWEST_PLAIN) | (word ^ BACKSLASHES).wrapping_sub(ONES)
}

/// Whether `byte` ends a plain run: `"`, `\`, a control character and, for a
/// header value (`LATIN1`), every byte `>= 0x80`.
#[inline]
pub const fn is_stop<const LATIN1: bool>(byte: u8) -> bool {
    matches!(byte, b'"' | b'\\' | 0..=0x1F) || (LATIN1 && byte >= 0x80)
}

/// Index of the first byte at or after `at` that ends a plain run, or
/// `bytes.len()` when the run reaches the end (see [`after_run`]).
#[inline]
pub fn run_end<const LATIN1: bool>(bytes: &[u8], at: usize) -> usize {
    bytes.len() - after_run::<LATIN1>(bytes.get(at..).unwrap_or_default()).len()
}

/// What follows the plain run `rest` starts with: it starts with the byte that
/// ends the run (see [`is_stop`]), or is empty when nothing does.
///
/// `LATIN1 = false` scans UTF-8 text, where a byte `>= 0x80` is plain;
/// `LATIN1 = true` scans a header value, where it needs its own encoding.
#[inline]
pub fn after_run<const LATIN1: bool>(mut rest: &[u8]) -> &[u8] {
    // What is left once a block has been read in words.
    let long = rest.len().wrapping_sub(BLOCK);
    while let Some((chunk, tail)) = rest.split_first_chunk::<8>() {
        let word = u64::from_le_bytes(*chunk);
        let flags = if LATIN1 {
            (stops(word) | word) & HIGHS
        } else {
            stops(word) & !word & HIGHS
        };
        if flags != 0 {
            return rest
                .get(flags.trailing_zeros() as usize / 8..)
                .unwrap_or_default();
        }
        rest = tail;
        if rest.len() == long {
            rest = skip_blocks::<LATIN1>(rest);
        }
    }
    while let Some((&byte, tail)) = rest.split_first()
        && !is_stop::<LATIN1>(byte)
    {
        rest = tail;
    }
    rest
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

/// What follows the whole blocks of plain bytes `rest` starts with.
#[inline(never)]
fn skip_blocks<const LATIN1: bool>(mut rest: &[u8]) -> &[u8] {
    while let Some((block, tail)) = rest.split_first_chunk::<BLOCK>()
        && !has_stop::<LATIN1, BLOCK>(block)
    {
        rest = tail;
    }
    rest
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
