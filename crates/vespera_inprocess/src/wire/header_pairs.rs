//! [`HeaderPairs`]: the request wire header's `(name, value)` list, with the
//! first [`INLINE_HEADERS`] pairs stored inline.
//!
//! A `Vec` sized for a typical request heap-allocated 16 × 48 B = 768 B for
//! any request with a header.  The parsed wire header lives only in the
//! synchronous request prelude (it is dropped before the router is awaited,
//! see `prepare_owned_request`), so the inline slots never grow a dispatch
//! future; a request with more headers spills the rest to a heap `Vec`.
//! Safe code only: unused slots are `None` (`Option<(Cow, Cow)>` is still
//! 48 bytes, the `Cow` niche holds the tag).

use std::borrow::Cow;
use std::fmt;

/// One request header: `(name, value)`, borrowing from the wire input
/// unless the JSON string was escaped.
pub type HeaderPair<'a> = (Cow<'a, str>, Cow<'a, str>);

/// Number of header pairs stored inline — a realistic browser / reverse
/// proxy request (host, user-agent, accept*, content-type, authorization,
/// cookie, forwarded / trace headers, cache-control, ...).
pub const INLINE_HEADERS: usize = 16;

/// Request header pairs in wire order (repeated names kept).
pub struct HeaderPairs<'a> {
    /// The first pairs; slots `..len.min(INLINE_HEADERS)` are `Some`.
    inline: [Option<HeaderPair<'a>>; INLINE_HEADERS],
    /// Pairs past the inline slots, in order.
    spill: Vec<HeaderPair<'a>>,
    /// Total number of pairs.
    len: usize,
}

impl Default for HeaderPairs<'_> {
    fn default() -> Self {
        Self {
            inline: [const { None }; INLINE_HEADERS],
            spill: Vec::new(),
            len: 0,
        }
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

    /// Append a pair: into the next inline slot, else onto the heap spill
    /// (reserved for another [`INLINE_HEADERS`] pairs the first time).
    pub fn push(&mut self, pair: HeaderPair<'a>) {
        if let Some(slot) = self.inline.get_mut(self.len) {
            *slot = Some(pair);
        } else {
            if self.spill.capacity() == 0 {
                self.spill.reserve(INLINE_HEADERS);
            }
            self.spill.push(pair);
        }
        self.len += 1;
    }

    /// The pairs in order, with an exact size hint (the request `HeaderMap`
    /// is reserved from it).
    #[must_use]
    pub fn iter(&self) -> Iter<'_, 'a> {
        Iter {
            inline: self.inline.iter().take(self.len),
            spill: self.spill.iter(),
        }
    }
}

impl<'a> Extend<HeaderPair<'a>> for HeaderPairs<'a> {
    fn extend<I: IntoIterator<Item = HeaderPair<'a>>>(&mut self, pairs: I) {
        for pair in pairs {
            self.push(pair);
        }
    }
}

impl<'h, 'a> IntoIterator for &'h HeaderPairs<'a> {
    type Item = &'h HeaderPair<'a>;
    type IntoIter = Iter<'h, 'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Iterator of [`HeaderPairs::iter`].
pub struct Iter<'h, 'a> {
    /// The filled inline slots (`take` stops at `len`).
    inline: std::iter::Take<std::slice::Iter<'h, Option<HeaderPair<'a>>>>,
    spill: std::slice::Iter<'h, HeaderPair<'a>>,
}

impl<'h, 'a> Iterator for Iter<'h, 'a> {
    type Item = &'h HeaderPair<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        // Every slot `take` yields is `Some` (filled in order by `push`).
        self.inline
            .next()
            .map_or_else(|| self.spill.next(), Option::as_ref)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.inline.len() + self.spill.len();
        (len, Some(len))
    }
}

impl ExactSizeIterator for Iter<'_, '_> {}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(n: usize) -> HeaderPairs<'static> {
        let mut out = HeaderPairs::default();
        out.extend((0..n).map(|i| (Cow::Owned(format!("h{i}")), Cow::Borrowed("v"))));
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
        let iter = list.iter();
        assert_eq!(iter.size_hint(), (n, Some(n)));
        assert_eq!(iter.len(), n);
        let names: Vec<&str> = (&list).into_iter().map(|(k, _)| k.as_ref()).collect();
        let expected: Vec<String> = (0..n).map(|i| format!("h{i}")).collect();
        assert_eq!(names, expected);
        assert_eq!(list.spill.len(), n.saturating_sub(INLINE_HEADERS));
    }

    #[test]
    fn debug_lists_the_pairs() {
        assert_eq!(format!("{:?}", pairs(2)), r#"[("h0", "v"), ("h1", "v")]"#);
    }
}
