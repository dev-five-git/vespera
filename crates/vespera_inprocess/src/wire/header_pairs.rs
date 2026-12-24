//! [`HeaderPairs`]: the request wire header's `(name, value)` list, kept as
//! byte ranges of the header JSON with the first [`INLINE_HEADERS`] inline.
//!
//! A pair is four `u32` offsets (16 bytes), so the list costs no allocation
//! for a browser request behind a couple of proxies and nothing to drop.  A
//! string with a JSON escape cannot be a range of the input: all of a
//! request's escaped strings are decoded into one shared buffer instead, which
//! the thread keeps for its next request (a Chrome request carries two or
//! three: `sec-ch-ua`, `sec-ch-ua-platform`, `if-none-match`).
//!
//! The parsed wire header lives only in the synchronous request prelude (it is
//! dropped before the router is awaited, see `prepare_owned_request`), so the
//! inline slots never grow a dispatch future.

use std::cell::Cell;
use std::fmt;

/// Number of header pairs stored inline: a browser request (`host`,
/// `user-agent`, `accept*`, `sec-*`, `cookie`, ...) plus what a CDN and a load
/// balancer add (`x-forwarded-*`, `via`, trace ids, ...).  More spill to the
/// heap.
pub const INLINE_HEADERS: usize = 32;

/// First capacity of the buffer the decoded strings share, unless less of the
/// header is left to read.
const DECODED_RESERVE: usize = 1024;

/// The most memory a thread keeps for the decoded strings of its next request.
const KEPT_DECODED_BYTES: usize = 8 * 1024;

thread_local! {
    /// What the last request of this thread decoded its strings into, for the
    /// next one that has any.
    static DECODED_STRINGS: Cell<String> = const { Cell::new(String::new()) };
}

/// Set in [`Span::start`] when the span indexes the decoded strings.
const DECODED: u32 = 1 << 31;

// Offsets into the header JSON never reach the flag bit.
const _: () = assert!(super::MAX_WIRE_HEADER_BYTES < DECODED as usize);

/// One header string: a byte range of the header JSON, or (flagged with
/// [`DECODED`]) of [`HeaderPairs::decoded`].
#[derive(Clone, Copy, Default)]
pub struct Span {
    start: u32,
    end: u32,
}

impl Span {
    /// The plain string at `start..end` of the header JSON.
    #[inline]
    pub fn plain(start: usize, end: usize) -> Self {
        Self {
            start: offset(start),
            end: offset(end),
        }
    }

    /// Byte length of the string.
    const fn len(self) -> usize {
        (self.end - (self.start & !DECODED)) as usize
    }
}

/// A position inside the wire header (bounded by the header cap above).
#[inline]
fn offset(at: usize) -> u32 {
    u32::try_from(at).unwrap_or(u32::MAX)
}

/// One request header.
#[derive(Clone, Copy, Default)]
struct Pair {
    name: Span,
    value: Span,
}

/// Request header pairs in wire order (repeated names kept).
#[derive(Default)]
pub struct HeaderPairs<'a> {
    /// The header JSON the plain spans index.
    source: &'a str,
    /// The decoded escaped strings, back to back.
    decoded: String,
    /// The first pairs; slots past `len` are unused.
    inline: [Pair; INLINE_HEADERS],
    /// Pairs past the inline slots, in order.
    spill: Vec<Pair>,
    /// Total number of pairs.
    len: usize,
}

impl Drop for HeaderPairs<'_> {
    fn drop(&mut self) {
        if self.decoded.capacity() != 0 {
            keep_buffer(&mut self.decoded);
        }
    }
}

/// The request holds copies of its decoded strings, so their buffer is free for
/// the next one.  A call: most requests have none.
#[cold]
#[inline(never)]
fn keep_buffer(decoded: &mut String) {
    if decoded.capacity() <= KEPT_DECODED_BYTES {
        let mut buffer = std::mem::take(decoded);
        buffer.clear();
        let _ = DECODED_STRINGS.try_with(|kept| kept.set(buffer));
    }
}

impl fmt::Debug for HeaderPairs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<'a> HeaderPairs<'a> {
    /// Number of pairs.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Set the header JSON the plain spans of the pairs to come index.
    pub const fn set_source(&mut self, source: &'a str) {
        self.source = source;
    }

    /// Append a pair: into the next inline slot, else onto the heap spill
    /// (reserved for another [`INLINE_HEADERS`] pairs the first time).
    #[inline]
    pub fn push(&mut self, name: Span, value: Span) {
        let pair = Pair { name, value };
        if let Some(slot) = self.inline.get_mut(self.len) {
            *slot = pair;
        } else {
            if self.spill.capacity() == 0 {
                self.spill.reserve(INLINE_HEADERS);
            }
            self.spill.push(pair);
        }
        self.len += 1;
    }

    /// Decode one escaped string with `decode`, which appends to the buffer
    /// it is given, and return its span.  `remaining` is how much of the
    /// header JSON is left: a decoded string is never longer than its JSON
    /// text, so one reservation covers every escaped string of a usual header
    /// (none, once the thread has a buffer).
    pub fn decode<E>(
        &mut self,
        remaining: usize,
        decode: impl FnOnce(&mut String) -> Result<(), E>,
    ) -> Result<Span, E> {
        if self.decoded.capacity() == 0 {
            self.decoded = DECODED_STRINGS.try_with(Cell::take).unwrap_or_default();
            self.decoded.reserve(remaining.min(DECODED_RESERVE));
        }
        let start = self.decoded.len();
        decode(&mut self.decoded)?;
        Ok(Span {
            start: offset(start) | DECODED,
            end: offset(self.decoded.len()),
        })
    }

    /// The pairs in order, with an exact size hint (the request `HeaderMap`
    /// is reserved from it).
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.pairs()
            .map(|pair| (self.text(pair.name), self.text(pair.value)))
    }

    /// Whether a header is named `name` (ASCII case-insensitive).  Only a name
    /// of the same length is looked at.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.pairs().any(|pair| {
            pair.name.len() == name.len() && self.text(pair.name).eq_ignore_ascii_case(name)
        })
    }

    /// The filled inline slots (`take` stops at `len`), then the spill.
    fn pairs(&self) -> impl Iterator<Item = Pair> {
        let inline = self.inline.iter().take(self.len);
        inline.chain(&self.spill).copied()
    }

    /// The string `span` stands for.  A span always covers a whole string of
    /// its buffer, so the fallback is never used.
    #[inline]
    fn text(&self, span: Span) -> &str {
        let (text, start) = if span.start & DECODED == 0 {
            (self.source, span.start)
        } else {
            (self.decoded.as_str(), span.start & !DECODED)
        };
        text.get(start as usize..span.end as usize)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use super::*;

    /// `n` pairs `h<i>: <i>`: names decoded, values plain ranges of `SOURCE`.
    fn pairs(n: usize) -> HeaderPairs<'static> {
        const SOURCE: &str = "0123456789";
        let mut out = HeaderPairs::default();
        out.set_source(SOURCE);
        for i in 0..n {
            let name = out.decode(usize::MAX, |buf| write!(buf, "h{i}")).unwrap();
            out.push(name, Span::plain(i % 10, i % 10 + 1));
        }
        out
    }

    #[rstest::rstest]
    #[case::empty(0)]
    #[case::one(1)]
    #[case::inline_full(INLINE_HEADERS)]
    #[case::one_spilled(INLINE_HEADERS + 1)]
    #[case::many_spilled(3 * INLINE_HEADERS + 5)]
    fn keeps_every_pair_in_order_with_an_exact_size_hint(#[case] n: usize) {
        let list = pairs(n);
        assert_eq!(list.len(), n);
        assert_eq!(list.iter().size_hint(), (n, Some(n)));
        let got: Vec<_> = list.iter().collect();
        let expected: Vec<_> = (0..n)
            .map(|i| (format!("h{i}"), (i % 10).to_string()))
            .collect();
        let expected: Vec<_> = expected
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(got, expected);
        assert_eq!(list.spill.len(), n.saturating_sub(INLINE_HEADERS));
        assert_eq!(list.contains("H0"), n > 0);
        assert!(!list.contains("h"), "a prefix is another name");
    }

    /// The pair list is offsets only: it is what a request copies around, and
    /// what the inline slots cost on the stack.
    #[test]
    fn a_pair_is_sixteen_bytes() {
        assert_eq!(size_of::<Pair>(), 16);
        assert!(size_of::<HeaderPairs<'_>>() <= 16 * INLINE_HEADERS + 80);
    }

    /// The next list decodes into the buffer of the last one, over what that
    /// left there, unless the buffer is too large to be kept.
    #[rstest::rstest]
    #[case::usual(2000, true)]
    #[case::large(KEPT_DECODED_BYTES + 1, false)]
    fn the_decode_buffer_is_kept_for_the_next_list(#[case] len: usize, #[case] kept: bool) {
        let list_of = |text: &str| {
            let mut list = HeaderPairs::default();
            let span = list
                .decode(text.len(), |buf| write!(buf, "{text}"))
                .unwrap();
            list.push(span, span);
            assert_eq!(list.iter().collect::<Vec<_>>(), [(text, text)]);
            list
        };
        let capacity = list_of(&"x".repeat(len)).decoded.capacity();
        assert!(capacity >= len);
        assert_eq!(list_of("etag").decoded.capacity() == capacity, kept);
    }

    #[test]
    fn a_failed_decode_adds_no_span() {
        let mut list = HeaderPairs::default();
        assert_eq!(list.decode(8, |_| Err("no")).err(), Some("no"));
        assert_eq!(list.len(), 0);
    }

    #[test]
    fn debug_lists_the_pairs() {
        assert_eq!(format!("{:?}", pairs(2)), r#"[("h0", "0"), ("h1", "1")]"#);
    }
}
