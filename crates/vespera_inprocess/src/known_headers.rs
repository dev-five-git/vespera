//! Common request header names and values, prebuilt.
//!
//! `http` copies every value, and every name that is not one of its standard
//! constants, into an allocation of its own; it also re-validates each of them
//! byte by byte.  Most of what a browser or a proxy sends is the same few
//! strings on every request (`sec-fetch-mode: cors`, `accept-encoding: gzip,
//! deflate, br`, `x-forwarded-proto: https`, ...), so those are built once, at
//! compile time, and handed out as clones of a `static`: no allocation, no
//! validation and no reference count.  Anything else goes to `http` unchanged:
//! same names, same values, same errors.

use http::header::InvalidHeaderName;
use http::{HeaderName, HeaderValue};

/// Slots of a lookup table: a power of two, several times its entry count.
const SLOTS: usize = 512;

/// Marks a free slot (never a valid index: see [`slots_of`]).
const EMPTY: u8 = u8::MAX;

/// Sets the ASCII lower-case bit of eight bytes at once, which maps both
/// spellings of a header name to one slot.
const FOLD_CASE: u64 = 0x2020_2020_2020_2020;
const EXACT: u64 = 0;

/// The first and the last eight bytes of `key`, or what there is of them: a key
/// of up to 16 bytes is its length and these two words.
#[inline]
const fn ends(key: &[u8]) -> (u64, u64) {
    if let (Some(head), Some(tail)) = (key.first_chunk::<8>(), key.last_chunk::<8>()) {
        (u64::from_le_bytes(*head), u64::from_le_bytes(*tail))
    } else if let (Some(head), Some(tail)) = (key.first_chunk::<4>(), key.last_chunk::<4>()) {
        (
            u32::from_le_bytes(*head) as u64,
            u32::from_le_bytes(*tail) as u64,
        )
    } else if let [first, .., last] = key {
        (
            *first as u64 | (key[key.len() / 2] as u64) << 8,
            *last as u64,
        )
    } else if let [only] = key {
        (*only as u64, *only as u64)
    } else {
        (0, 0)
    }
}

/// The slot a key of `len` bytes with these [`ends`] is looked for first: all
/// three mixed by two odd multipliers under which no two known names, and no
/// two known values, share a slot (a shared one only costs another probe).
#[expect(
    clippy::cast_possible_truncation,
    reason = "the shift leaves fewer than SLOTS"
)]
#[inline]
const fn slot_of((head, tail): (u64, u64), len: usize, fold: u64) -> usize {
    let hash = ((head | fold) ^ len as u64).wrapping_mul(0x430b_736c_1770_30a5)
        ^ (tail | fold).wrapping_mul(0xc576_580d_4694_329b);
    (hash >> (u64::BITS - SLOTS.ilog2())) as usize
}

/// The slot table of `keys`: each one's index in the first slot free from
/// [`slot_of`] on.
#[expect(
    clippy::cast_possible_truncation,
    reason = "an index is below EMPTY (asserted)"
)]
const fn slots_of(keys: &[&str], fold: u64) -> [u8; SLOTS] {
    // Probing ends at a free slot, so there must be one.
    assert!(keys.len() < EMPTY as usize && keys.len() < SLOTS);
    let mut slots = [EMPTY; SLOTS];
    let mut index = 0;
    while index < keys.len() {
        let key = keys[index].as_bytes();
        let mut slot = slot_of(ends(key), key.len(), fold);
        while slots[slot] != EMPTY {
            slot = (slot + 1) % SLOTS;
        }
        slots[slot] = index as u8;
        index += 1;
    }
    slots
}

/// Prebuilt values by their text, matched in any case under [`FOLD_CASE`].
struct Known<T, const N: usize, const FOLD: u64> {
    slots: [u8; SLOTS],
    entries: [(&'static str, T); N],
}

impl<T, const N: usize, const FOLD: u64> Known<T, N, FOLD> {
    /// The entry of `key`, probing from its [`slot_of`].
    #[inline]
    fn get(&self, key: &str) -> Option<&T> {
        let key_ends = ends(key.as_bytes());
        let mut slot = slot_of(key_ends, key.len(), FOLD);
        loop {
            // A free slot's index is past the last entry.
            let (text, known) = self.entries.get(usize::from(self.slots[slot]))?;
            if text.len() == key.len() {
                // Hosts mostly send lower-case names, which this settles
                // without a call: only a long key has a middle to compare.
                let same = ends(text.as_bytes()) == key_ends && (key.len() <= 16 || *text == key);
                if same || (FOLD == FOLD_CASE && text.eq_ignore_ascii_case(key)) {
                    return Some(known);
                }
            }
            slot = (slot + 1) % SLOTS;
        }
    }
}

/// Define `$table`, a [`Known`] of `$ty::from_static` values.
macro_rules! known {
    ($table:ident: $ty:ident, $fold:ident, [$($text:literal),+ $(,)?]) => {
        static $table: Known<$ty, { [$($text),+].len() }, $fold> = Known {
            slots: slots_of(&[$($text),+], $fold),
            entries: [$(($text, $ty::from_static($text))),+],
        };
    };
}

known!(NAMES: HeaderName, FOLD_CASE, [
    // Standard ones too: finding them here skips `http`'s own parse.
    "accept",
    "accept-encoding",
    "accept-language",
    "access-control-request-headers",
    "access-control-request-method",
    "authorization",
    "cache-control",
    "connection",
    "content-encoding",
    "content-length",
    "content-type",
    "cookie",
    "dnt",
    "expect",
    "forwarded",
    "from",
    "host",
    "if-match",
    "if-modified-since",
    "if-none-match",
    "if-range",
    "if-unmodified-since",
    "origin",
    "pragma",
    "range",
    "referer",
    "te",
    "transfer-encoding",
    "upgrade",
    "upgrade-insecure-requests",
    "user-agent",
    "via",
    // Browsers.
    "priority",
    "save-data",
    "sec-ch-ua",
    "sec-ch-ua-mobile",
    "sec-ch-ua-platform",
    "sec-fetch-dest",
    "sec-fetch-mode",
    "sec-fetch-site",
    "sec-fetch-user",
    "sec-gpc",
    "sec-purpose",
    "x-requested-with",
    // Tracing.
    "b3",
    "baggage",
    "traceparent",
    "tracestate",
    "x-amzn-trace-id",
    "x-b3-parentspanid",
    "x-b3-sampled",
    "x-b3-spanid",
    "x-b3-traceid",
    "x-cloud-trace-context",
    "x-correlation-id",
    "x-request-id",
    // Proxies.
    "cdn-loop",
    "cf-connecting-ip",
    "cf-ipcountry",
    "cf-ray",
    "cf-visitor",
    "true-client-ip",
    "x-client-ip",
    "x-envoy-attempt-count",
    "x-envoy-expected-rq-timeout-ms",
    "x-envoy-external-address",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-port",
    "x-forwarded-prefix",
    "x-forwarded-proto",
    "x-forwarded-scheme",
    "x-forwarded-server",
    "x-original-forwarded-for",
    "x-real-ip",
    "x-scheme",
    // Applications.
    "idempotency-key",
    "x-api-key",
    "x-api-version",
    "x-csrf-token",
    "x-tenant-id",
    "x-user-id",
    "x-vespera-app",
    "x-xsrf-token",
]);

known!(VALUES: HeaderValue, EXACT, [
    "*",
    "*/*",
    "0",
    "1",
    "100-continue",
    "443",
    "80",
    "?0",
    "?1",
    "XMLHttpRequest",
    "close",
    "false",
    "http",
    "https",
    "i",
    "keep-alive",
    "max-age=0",
    "no-cache",
    "no-store",
    "null",
    "trailers",
    "true",
    "u=0, i",
    "u=1",
    "u=1, i",
    "u=2",
    "u=3",
    "u=4",
    // `sec-fetch-*`.
    "cors",
    "cross-site",
    "document",
    "empty",
    "font",
    "iframe",
    "image",
    "navigate",
    "no-cors",
    "none",
    "same-origin",
    "same-site",
    "script",
    "style",
    "websocket",
    // `sec-ch-ua-platform`.
    "\"Android\"",
    "\"Linux\"",
    "\"Windows\"",
    "\"iOS\"",
    "\"macOS\"",
    // `accept-encoding` / `content-encoding`.
    "gzip",
    "gzip, deflate",
    "gzip, deflate, br",
    "gzip, deflate, br, zstd",
    "gzip,deflate",
    "identity",
    // `accept-language`.
    "en",
    "en-US",
    "en-US,en;q=0.5",
    "en-US,en;q=0.9",
    "ko-KR,ko;q=0.9,en-US;q=0.8,en;q=0.7",
    // `accept` / `content-type`.
    "application/json",
    "application/json, */*",
    "application/json, text/plain, */*",
    "application/json; charset=UTF-8",
    "application/json; charset=utf-8",
    "application/json;charset=UTF-8",
    "application/json;charset=utf-8",
    "application/octet-stream",
    "application/x-www-form-urlencoded",
    "application/x-www-form-urlencoded; charset=UTF-8",
    "application/x-www-form-urlencoded;charset=UTF-8",
    "text/event-stream",
    "text/html",
    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
    "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7",
    "text/plain",
    "text/plain;charset=UTF-8",
]);

/// Parse a request header name, in any case, exactly as
/// `HeaderName::from_bytes` does: a known one is a clone of its `static`.
#[inline]
pub fn parse_header_name(name: &str) -> Result<HeaderName, InvalidHeaderName> {
    NAMES.get(name).map_or_else(
        || HeaderName::from_bytes(name.as_bytes()),
        |known| Ok(known.clone()),
    )
}

/// The prebuilt header value whose text is exactly `value`.
#[inline]
pub fn known_header_value(value: &str) -> Option<HeaderValue> {
    VALUES.get(value).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The entry in the slot `key` is looked for first.
    fn first<T, const N: usize, const FOLD: u64>(
        table: &Known<T, N, FOLD>,
        key: &str,
    ) -> Option<&'static str> {
        let slot = slot_of(ends(key.as_bytes()), key.len(), FOLD);
        let entry = table.entries.get(usize::from(table.slots[slot]))?;
        Some(entry.0)
    }

    fn assert_parsed_like_http(name: &str) {
        assert_eq!(
            parse_header_name(name).ok(),
            HeaderName::from_bytes(name.as_bytes()).ok(),
            "{name:?}"
        );
    }

    #[test]
    fn a_known_name_in_any_case_equals_its_parsed_form() {
        for (name, _) in &NAMES.entries {
            let expected = HeaderName::from_bytes(name.as_bytes()).unwrap();
            let canonical: String = name
                .split_inclusive('-')
                .map(|part| part[..1].to_ascii_uppercase() + &part[1..])
                .collect();
            for spelling in [(*name).to_owned(), name.to_ascii_uppercase(), canonical] {
                let parsed = parse_header_name(&spelling).unwrap();
                assert_eq!(parsed, expected, "{spelling}");
                assert_eq!(parsed.as_str(), *name, "{spelling}");
            }
            assert_eq!(first(&NAMES, name), Some(*name), "no other probe");
        }
    }

    #[test]
    fn a_known_value_equals_its_parsed_form() {
        for (value, _) in &VALUES.entries {
            let expected = HeaderValue::from_str(value).unwrap();
            assert_eq!(known_header_value(value), Some(expected), "{value}");
            assert_eq!(first(&VALUES, value), Some(*value), "no other probe");
        }
    }

    /// One byte off is another text, wherever the byte is: `^ 0x20` is the
    /// other case of a letter, and turns `-` into the control character that
    /// `FOLD_CASE` cannot tell from it.
    #[test]
    fn a_text_one_byte_off_a_known_one_is_not_it() {
        let names = NAMES.entries.iter().map(|(name, _)| *name);
        let values = VALUES.entries.iter().map(|(value, _)| *value);
        // Miri takes minutes for all of them.
        let every = if cfg!(miri) { 7 } else { 1 };
        for known in names.chain(values).step_by(every) {
            for (at, bit) in (0..known.len()).flat_map(|at| [(at, 0x01), (at, 0x20)]) {
                let mut other = known.as_bytes().to_vec();
                other[at] ^= bit;
                let other = String::from_utf8(other).unwrap();
                assert_parsed_like_http(&other);
                if let Some(value) = known_header_value(&other) {
                    assert_eq!(value, other, "u=2 and u=3 are both known");
                }
            }
        }
    }

    /// Everything else keeps `http`'s answer.  Every key that lands on an
    /// occupied slot also walks on to the next one.
    #[test]
    fn other_text_is_left_to_http() {
        let mut others: Vec<String> = [
            "",
            "a",
            "ab",
            "bad name",
            "x-custom",
            "set-cookie",
            "accept\u{e9}",
            "x_request_id",
            "GZIP",
            "gzip ",
            "\t",
        ]
        .map(str::to_owned)
        .into();
        let more = if cfg!(miri) { 500 } else { 5000 };
        others.extend((0..more).map(|n| format!("x-{n}")));
        let mut walked = 0;
        for text in &others {
            assert_parsed_like_http(text);
            assert_eq!(known_header_value(text), None, "{text}");
            walked += usize::from(first(&NAMES, text).is_some());
            walked += usize::from(first(&VALUES, text).is_some());
        }
        assert!(walked > others.len() / 8, "{walked} occupied slots seen");
        assert!(parse_header_name("bad name").is_err());
    }

    /// No two entries above share a slot.  Keys that do are each found, past
    /// the end of the table too, and one that is not there is not.
    #[test]
    fn keys_that_share_a_slot_are_told_apart() {
        let keys = ["key-944", "key-3561", "key-646", "key-3565"];
        let table = Known::<usize, 4, EXACT> {
            slots: slots_of(&keys, EXACT),
            entries: std::array::from_fn(|index| (keys[index], index)),
        };
        for (index, key) in keys.iter().enumerate() {
            assert_eq!(table.get(key), Some(&index), "{key}");
        }
        assert_eq!(first(&table, "key-3569"), Some("key-944"), "shares it too");
        assert_eq!(table.get("key-3569"), None);
    }

    /// A value's case matters: only names are folded.
    #[test]
    fn a_value_is_matched_exactly() {
        assert!(known_header_value("no-cache").is_some());
        assert!(known_header_value("No-Cache").is_none());
    }
}
