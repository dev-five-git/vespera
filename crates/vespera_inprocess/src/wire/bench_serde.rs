//! Bench-only `serde_json` twins of the hand-rolled wire header path.
//!
//! Kept in a sibling module so [`super`] (the production `wire.rs`)
//! documents only the shipped hand-rolled parser/serializer.  Every item
//! here is compiled ONLY under `#[cfg(any(test, feature = "bench-support"))]`
//! and is referenced solely by:
//!
//! - the same-run criterion A/B in `benches/dispatch.rs` (through the
//!   `crate::bench_support::bench_parse_*` / `bench_write_*` re-exports
//!   in [`super`]), and
//! - the round-trip tests in `wire::tests` and `wire::hoist`, the seeded
//!   differential tests in `wire::tests_oracle` and the `wire_header_parse`
//!   fuzz target.
//!
//! Byte-identical to the retired `serde_json`-only path (locked by
//! `tests/wire_contract.rs` and the round-trip tests above); DO NOT reach
//! any of this from a production code path.
#![cfg(any(test, feature = "bench-support"))]

use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::envelope::ResponseMetadata;

use super::header_write::{JsonSink, SliceSink};
use super::{
    MAX_PRINCIPAL_ENTRIES, MAX_REQUEST_HEADERS, STACK_CAP, TOO_MANY_HEADERS_MSG, WIRE_VERSION,
    WireRequestHeader, parse_wire_header, write_wire_header_into_slice,
};

/// The `serde` derive the hand parser replaced: the fields of
/// [`WireRequestHeader`], every string borrowed where possible.
#[derive(Debug, Deserialize)]
pub(super) struct SerdeRequestHeader<'a> {
    #[serde(default)]
    v: u8,
    #[serde(borrow)]
    method: Cow<'a, str>,
    #[serde(borrow)]
    path: Cow<'a, str>,
    #[serde(default, borrow)]
    query: Cow<'a, str>,
    #[serde(default, borrow, deserialize_with = "de_cow_pairs")]
    headers: CowPairs<'a>,
    #[serde(default, borrow, deserialize_with = "de_opt_cow")]
    app: Option<Cow<'a, str>>,
    #[serde(default, borrow, deserialize_with = "de_opt_cow")]
    remote_addr: Option<Cow<'a, str>>,
    #[serde(default, borrow, deserialize_with = "de_opt_cow")]
    scheme: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "de_opt_principal")]
    pub(super) principal: Option<crate::Principal>,
}

/// Every field of a parsed request header, owned: what the two parsers must
/// agree on (borrowed or decoded makes no difference).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct DecodedHeader {
    v: u8,
    method: String,
    path: String,
    query: String,
    /// In wire order, repeated names kept.
    headers: Vec<(String, String)>,
    app: Option<String>,
    remote_addr: Option<String>,
    scheme: Option<String>,
    /// `(name, authorities, attributes)`: the `Debug` of a [`crate::Principal`]
    /// redacts the attribute values.
    principal: Option<(String, Vec<String>, BTreeMap<String, String>)>,
}

/// The [`DecodedHeader`] of either parsed header.
macro_rules! decoded_header {
    ($header:expr, $headers:expr) => {
        DecodedHeader {
            v: $header.v,
            method: $header.method.to_string(),
            path: $header.path.to_string(),
            query: $header.query.to_string(),
            headers: $headers
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            app: $header.app.as_deref().map(str::to_owned),
            remote_addr: $header.remote_addr.as_deref().map(str::to_owned),
            scheme: $header.scheme.as_deref().map(str::to_owned),
            principal: $header.principal.as_ref().map(|principal| {
                (
                    principal.name.clone(),
                    principal.authorities.clone(),
                    principal.attributes.clone(),
                )
            }),
        }
    };
}

impl From<&WireRequestHeader<'_>> for DecodedHeader {
    fn from(header: &WireRequestHeader<'_>) -> Self {
        decoded_header!(header, header.headers.iter())
    }
}

impl From<&SerdeRequestHeader<'_>> for DecodedHeader {
    fn from(header: &SerdeRequestHeader<'_>) -> Self {
        decoded_header!(header, header.headers.iter())
    }
}

// ── Borrowed Cow helper for the bench-only serde parse ───────────────

/// `Cow<str>` wrapper whose `Deserialize` impl borrows from the input
/// when the JSON string carries no escape sequences.  Feeds the serde
/// A/B twin; production parsing is hand-rolled ([`super::header_read`]).
struct BorrowableCow<'a>(Cow<'a, str>);

impl<'de> serde::Deserialize<'de> for BorrowableCow<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = BorrowableCow<'de>;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a string")
            }

            fn visit_borrowed_str<E: serde::de::Error>(
                self,
                v: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(BorrowableCow(Cow::Borrowed(v)))
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(BorrowableCow(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(BorrowableCow(Cow::Owned(v)))
            }
        }
        deserializer.deserialize_str(V)
    }
}

/// Flat list of `(name, value)` pairs whose strings borrow from the input
/// where possible.
type CowPairs<'a> = Vec<(Cow<'a, str>, Cow<'a, str>)>;

/// Deserialize a JSON object into a flat list of `(name, value)` pairs.
/// Rejects more than [`MAX_REQUEST_HEADERS`] pairs like the hand parser's
/// `read_headers`.  Bench-only (feeds the serde A/B twin).
fn de_cow_pairs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<CowPairs<'de>, D::Error> {
    de_cow_pairs_capped(deserializer, MAX_REQUEST_HEADERS, TOO_MANY_HEADERS_MSG)
}

/// [`de_cow_pairs`] with an explicit entry cap and over-cap message, so the
/// twin rejects exactly the documents the hand parser rejects for size
/// (request headers and principal attributes carry separate caps).
fn de_cow_pairs_capped<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
    cap: usize,
    too_many: &'static str,
) -> Result<CowPairs<'de>, D::Error> {
    struct V {
        cap: usize,
        too_many: &'static str,
    }
    impl<'de> serde::de::Visitor<'de> for V {
        type Value = CowPairs<'de>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a map of strings")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut access: A,
        ) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some((k, v)) =
                access.next_entry::<BorrowableCow<'de>, BorrowableCow<'de>>()?
            {
                if out.len() == self.cap {
                    return Err(serde::de::Error::custom(self.too_many));
                }
                out.push((k.0, v.0));
            }
            Ok(out)
        }
    }
    deserializer.deserialize_map(V { cap, too_many })
}

/// Deserialize an `Option<Cow>` that borrows from the input where
/// possible.  Bench-only (feeds the serde A/B twin).
fn de_opt_cow<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Cow<'de, str>>, D::Error> {
    struct V;
    impl<'de> serde::de::Visitor<'de> for V {
        type Value = Option<Cow<'de, str>>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a string or null")
        }

        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2: serde::Deserializer<'de>>(
            self,
            deserializer: D2,
        ) -> Result<Self::Value, D2::Error> {
            <BorrowableCow as serde::Deserialize>::deserialize(deserializer).map(|c| Some(c.0))
        }
    }
    deserializer.deserialize_option(V)
}

/// Deserialize the optional `principal` object (`null` → `None`) — the
/// serde twin of `header_read::principal`.  A hand-written map visitor (not
/// a derive) so a JSON *array* is rejected like the hand parser rejects it
/// (a derived struct would also accept the sequence form).  Bench-only.
fn de_opt_principal<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<crate::Principal>, D::Error> {
    // serde_json's `deserialize_option` answers `null` itself and hands
    // anything else to `deserialize_map` below, so the error path always
    // reports the object visitor's `expecting`.
    Option::<PrincipalObject>::deserialize(deserializer).map(|p| p.map(|p| p.0))
}

/// [`crate::Principal`] newtype carrying the map-only `Deserialize` impl.
struct PrincipalObject(crate::Principal);

impl<'de> serde::Deserialize<'de> for PrincipalObject {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = PrincipalObject;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a principal object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut access: A,
            ) -> Result<Self::Value, A::Error> {
                use serde::de::Error;
                let mut name: Option<Cow<'de, str>> = None;
                let mut authorities: Option<Vec<Cow<'de, str>>> = None;
                let mut attributes: Option<CowPairs<'de>> = None;
                while let Some(key) = access.next_key::<BorrowableCow<'de>>()? {
                    match key.0.as_ref() {
                        "name" if name.is_some() => return Err(A::Error::duplicate_field("name")),
                        "name" => name = Some(access.next_value::<BorrowableCow<'de>>()?.0),
                        "authorities" if authorities.is_some() => {
                            return Err(A::Error::duplicate_field("authorities"));
                        }
                        "authorities" => {
                            authorities = Some(access.next_value::<CowList<'de>>()?.0);
                        }
                        "attributes" if attributes.is_some() => {
                            return Err(A::Error::duplicate_field("attributes"));
                        }
                        "attributes" => attributes = Some(access.next_value::<CowMap<'de>>()?.0),
                        _ => {
                            access.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                // The twin borrows while it reads, then converts once.
                Ok(PrincipalObject(crate::Principal::new(
                    crate::PrincipalData {
                        name: name
                            .ok_or_else(|| A::Error::missing_field("name"))?
                            .into_owned(),
                        authorities: authorities
                            .unwrap_or_default()
                            .into_iter()
                            .map(Cow::into_owned)
                            .collect(),
                        attributes: attributes
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(k, v)| (k.into_owned(), v.into_owned()))
                            .collect(),
                    },
                )))
            }
        }
        deserializer.deserialize_map(V)
    }
}

/// Principal `attributes`: [`de_cow_pairs`] capped at
/// [`MAX_PRINCIPAL_ENTRIES`], as a `Deserialize` type (for `next_value`).
struct CowMap<'a>(CowPairs<'a>);

impl<'de> serde::Deserialize<'de> for CowMap<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        de_cow_pairs_capped(deserializer, MAX_PRINCIPAL_ENTRIES, PRINCIPAL_CAP_MSG).map(CowMap)
    }
}

/// Over-cap message of the twin's principal containers (the hand parser
/// names the field; only accept/reject is compared, never the message).
const PRINCIPAL_CAP_MSG: &str = "too many principal entries";

/// Principal `authorities`: a string array capped at
/// [`MAX_PRINCIPAL_ENTRIES`] while it is read (the hand parser's
/// `read_bounded`), never collected past the cap.
struct CowList<'a>(Vec<Cow<'a, str>>);

impl<'de> serde::Deserialize<'de> for CowList<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = CowList<'de>;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an array of strings")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut access: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = access.next_element::<BorrowableCow<'de>>()? {
                    if out.len() == MAX_PRINCIPAL_ENTRIES {
                        return Err(serde::de::Error::custom(PRINCIPAL_CAP_MSG));
                    }
                    out.push(item.0);
                }
                Ok(CowList(out))
            }
        }
        deserializer.deserialize_seq(V)
    }
}

// ── Serde response-header twins ──────────────────────────────────────

// wire-order locked — field order defines the serialized wire header
// byte layout (`v`, `status`, `headers`, `metadata`,
// `validation_errors?`).  See tests/wire_contract.rs.
#[derive(Serialize)]
pub(super) struct WireResponseHeader<'a, H: Serialize> {
    pub(super) v: u8,
    pub(super) status: u16,
    pub(super) headers: &'a H,
    pub(super) metadata: &'a ResponseMetadata,
    /// Validation errors hoisted from a 422 JSON body so Java decoders
    /// can read them with a single header parse.  `None` for any other
    /// status; the original body is preserved verbatim regardless.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) validation_errors: Option<Vec<ValidationErrorItem<'a>>>,
}

/// One entry in the wire header's `validation_errors` array.  Fields are
/// best-effort: missing values in the source body become `None`.
#[derive(Debug, Serialize)]
pub(super) struct ValidationErrorItem<'a> {
    pub(super) path: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) code: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) message: Option<Cow<'a, str>>,
}

/// The 422 hoist through a `serde_json::Value` DOM: read the `errors` array,
/// take `path` / `code` / `message` with `as_str` (a wrong type reads as
/// absent) and skip an element without a `path` (`Value::get` of a non-object
/// is `None`).  The reference [`super::hoist::append_validation_errors`] is
/// tested against; it refuses a body with an out-of-range number, which
/// production accepts, and otherwise both select the same errors.  `None`
/// when nothing is hoisted.
pub(super) fn hoist_validation_errors_value(
    body: &[u8],
) -> Option<Vec<ValidationErrorItem<'static>>> {
    let parsed: serde_json::Value = serde_json::from_slice(body).ok()?;
    let items: Vec<_> = parsed
        .get("errors")?
        .as_array()?
        .iter()
        .filter_map(|error| {
            let field = |key| {
                let text = error.get(key).and_then(serde_json::Value::as_str)?;
                Some(Cow::Owned(text.to_owned()))
            };
            Some(ValidationErrorItem {
                path: field("path")?,
                code: field("code"),
                message: field("message"),
            })
        })
        .collect();
    (!items.is_empty()).then_some(items)
}

/// Write `items` as [`super::hoist::append_validation_errors`] does, with
/// `serde_json`.
pub(super) fn write_validation_errors(out: &mut Vec<u8>, items: &[ValidationErrorItem<'_>]) {
    out.extend_from_slice(b",\"validation_errors\":");
    serde_json::to_writer(out, items).expect("writing to a Vec is infallible");
}

/// Zero-allocation serializer for response headers: renders an
/// [`http::HeaderMap`] as the wire's sorted name → value JSON map,
/// borrowing every name and value straight from the map.
///
/// Byte-compatible with the previous `BTreeMap<String, HeaderValue>`
/// representation (locked by tests/wire_contract.rs):
/// - names sort in byte order (`HeaderName`s are lowercase ASCII, so
///   `sort_unstable` equals `BTreeMap` ordering)
/// - single-valued headers render as a JSON string, repeated names as
///   a JSON array in insertion order (the untagged `HeaderValue`
///   shape)
/// - header values render through the Latin-1 contract
///   ([`crate::header_latin1::header_value_latin1`]) — the same mapping the
///   hand-rolled writer applies, so the A/B twins stay byte-identical
pub(super) struct WireHeaders<'a>(pub(super) &'a http::HeaderMap);

impl Serialize for WireHeaders<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        // `HeaderMap::keys` yields each distinct name exactly once.  The
        // overwhelmingly common response carries only a handful of header
        // names, so sort them in a stack buffer and skip the per-response
        // heap `Vec`; header sets larger than the stack cap fall back to a
        // heap `Vec`.  Output is byte-identical either way (same sorted
        // order over the same names), as locked by tests/wire_contract.rs.
        // `STACK_CAP` is shared with the production `write_headers` in
        // [`super::header_write`] so both arms of the same-run
        // `wire_header_serde` criterion A/B stay locked to the same cap.
        let key_count = self.0.keys_len();
        let mut stack_names: [&str; STACK_CAP] = [""; STACK_CAP];
        let mut heap_names: Vec<&str>;
        let names: &mut [&str] = if key_count <= STACK_CAP {
            for (slot, name) in stack_names.iter_mut().zip(self.0.keys()) {
                *slot = name.as_str();
            }
            &mut stack_names[..key_count]
        } else {
            heap_names = Vec::with_capacity(key_count);
            heap_names.extend(self.0.keys().map(http::HeaderName::as_str));
            &mut heap_names[..]
        };
        names.sort_unstable();
        let mut map = serializer.serialize_map(Some(names.len()))?;
        for &name in names.iter() {
            let mut values = self.0.get_all(name).iter();
            let first = values
                .next()
                .expect("HeaderMap::keys yields only present names");
            if values.next().is_none() {
                map.serialize_entry(name, &crate::header_latin1::header_value_latin1(first))?;
            } else {
                map.serialize_entry(name, &WireHeaderValues(self.0, name))?;
            }
        }
        map.end()
    }
}

/// Serializes the repeated values of one header name as a JSON array.
struct WireHeaderValues<'a>(&'a http::HeaderMap, &'a str);

impl Serialize for WireHeaderValues<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(
            self.0
                .get_all(self.1)
                .iter()
                .map(crate::header_latin1::header_value_latin1),
        )
    }
}

// ── Serde parse/serialize twins used by the criterion A/B ────────────

/// `serde_json`-backed twin of [`super::write_wire_header_into_slice`],
/// retained **only** as the "before" arm of the criterion A/B in
/// `benches/dispatch.rs` (via [`crate::bench_support`]) so hand-rolled vs
/// `serde_json` are measured in the same run.  Not part of the public
/// API and not used on any production path.
pub(super) fn write_wire_header_into_slice_serde(
    out: &mut [u8],
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
) -> usize {
    let view = WireResponseHeader {
        v: WIRE_VERSION,
        status,
        headers: &WireHeaders(headers),
        metadata,
        validation_errors: None,
    };
    let header_total = {
        let mut writer = SliceSink::new(out);
        writer.put(&[0u8; 4]);
        serde_json::to_writer(&mut writer, &view)
            .expect("WireResponseHeader serialization is infallible");
        writer.pos
    };
    if header_total <= out.len() {
        let json_len =
            u32::try_from(header_total - 4).expect("response header JSON exceeds u32::MAX bytes");
        out[0..4].copy_from_slice(&json_len.to_be_bytes());
    }
    header_total
}

/// `serde_json`-backed twin of [`super::parse_wire_header`], retained
/// **only** as the "before" arm of the criterion A/B in
/// `benches/dispatch.rs` (via [`crate::bench_support`]) so hand-rolled vs
/// `serde_json` are measured in the same run.  Not part of the public
/// API and not used on any production path.
///
/// Map-only at the top level: the derive's `deserialize_struct` would also
/// fill the header from a JSON *array* by position (`[1,"GET","/p"]`),
/// which the hand parser rejects, so a first non-whitespace byte other
/// than `{` is rejected up front (the `principal` twin is map-only too).
/// With the entry caps above, the twins accept exactly the same
/// well-formed documents.
pub(super) fn parse_wire_header_serde(
    header_json: &[u8],
) -> Result<SerdeRequestHeader<'_>, String> {
    let first = header_json
        .iter()
        .find(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r'));
    if first != Some(&b'{') {
        return Err("wire header JSON parse error: expected a JSON object".to_owned());
    }
    serde_json::from_slice(header_json).map_err(|e| format!("wire header JSON parse error: {e}"))
}

// ── Criterion A/B bench surface (doc-hidden, not a public API) ──────
//
// These thin wrappers expose the hand-rolled and `serde_json` paths to
// `benches/dispatch.rs` (re-exported via `crate::bench_support` through
// [`super`]) so both are measured in the SAME criterion run — the
// noise-robust same-run A/B the existing `direct_write_path/bodyless_*`
// group uses.  Each parse wrapper sums every decoded field length so the
// optimiser cannot elide any field's materialisation (representative of
// the full production parse), and returns a plain `usize` so no
// borrowed/private type leaks into the (hidden) public surface.

/// Sum of every decoded field's byte length — forces materialisation of
/// each string (UTF-8 validation / escape decode) so neither A/B arm can
/// be optimised down to a partial parse.  Takes the header by reference;
/// the owned value is still dropped inside the timed `bench_parse_*` call.
macro_rules! field_len_sum {
    ($header:expr) => {{
        let header = $header;
        let mut sum = header.method.len()
            + header.path.len()
            + header.query.len()
            + header.app.as_deref().map_or(0, str::len)
            + header.remote_addr.as_deref().map_or(0, str::len)
            + header.scheme.as_deref().map_or(0, str::len)
            + usize::from(header.v);
        for (name, value) in header.headers.iter() {
            sum += name.len() + value.len();
        }
        if let Some(principal) = &header.principal {
            sum += principal.name.len();
            sum += principal.authorities.iter().map(String::len).sum::<usize>();
            for (key, value) in &principal.attributes {
                sum += key.len() + value.len();
            }
        }
        sum
    }};
}

/// Bench A/B: full hand-rolled request-header parse cost.
#[doc(hidden)]
#[must_use]
pub fn bench_parse_hand(header_json: &[u8]) -> usize {
    parse_wire_header(header_json).map_or(usize::MAX, |h| field_len_sum!(&h))
}

/// Bench A/B: full `serde_json` request-header parse cost.
#[doc(hidden)]
#[must_use]
pub fn bench_parse_serde(header_json: &[u8]) -> usize {
    parse_wire_header_serde(header_json).map_or(usize::MAX, |h| field_len_sum!(&h))
}

/// Differential-fuzz view of the hand-rolled parse: the FULL decoded header
/// as the `Debug` repr of its [`DecodedHeader`] (`None` on reject), so
/// borrowed vs owned never differs — field values, header order / duplicates
/// and the principal (attribute values included) all do.  Doc-hidden.
#[doc(hidden)]
#[must_use]
pub fn bench_parse_hand_repr(header_json: &[u8]) -> Option<String> {
    let header = parse_wire_header(header_json).ok()?;
    Some(format!("{:?}", DecodedHeader::from(&header)))
}

/// [`bench_parse_hand_repr`] for the `serde_json` twin (same shape).
#[doc(hidden)]
#[must_use]
pub fn bench_parse_serde_repr(header_json: &[u8]) -> Option<String> {
    let header = parse_wire_header_serde(header_json).ok()?;
    Some(format!("{:?}", DecodedHeader::from(&header)))
}

/// Bench A/B: hand-rolled response-header slice serialize cost.
#[doc(hidden)]
#[must_use]
pub fn bench_write_hand(
    out: &mut [u8],
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
) -> usize {
    write_wire_header_into_slice(out, status, headers, metadata)
}

/// Bench A/B: `serde_json` response-header slice serialize cost.
#[doc(hidden)]
#[must_use]
pub fn bench_write_serde(
    out: &mut [u8],
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
) -> usize {
    write_wire_header_into_slice_serde(out, status, headers, metadata)
}

#[cfg(test)]
mod tests {
    use super::{
        bench_parse_hand, bench_parse_hand_repr, bench_parse_serde, bench_parse_serde_repr,
    };

    /// Both A/B arms materialise EVERY field — the optional connection and
    /// principal fields included — and agree; a parse error is `usize::MAX`.
    #[test]
    fn parse_arms_sum_every_field() {
        let header = br#"{"v":1,"method":"GET","path":"/p","query":"q","app":"ab","headers":{"k":"vv"},"remote_addr":"1.2.3.4:5","scheme":"https","principal":{"name":"nm","authorities":["r1","r22"],"attributes":{"t":"xyz"}}}"#;
        // v 1 + GET 3 + /p 2 + q 1 + ab 2 + k/vv 3 + addr 9 + https 5
        // + nm 2 + r1/r22 5 + t/xyz 4
        assert_eq!(bench_parse_hand(header), 37);
        assert_eq!(bench_parse_serde(header), 37);
        assert_eq!(bench_parse_hand(b"{"), usize::MAX);
        assert_eq!(bench_parse_serde(b"{"), usize::MAX);
    }

    /// The fuzz-facing reprs carry the full header and match across the two
    /// parsers — escaped (owned) and plain (borrowed) strings alike — and
    /// tell apart headers whose summed field lengths are equal.
    #[test]
    fn parse_reprs_match_and_carry_every_field() {
        let header = br#"{"v":1,"method":"GET","path":"/p","headers":{"a":"b","a":"c"},"principal":{"name":"n","attributes":{"k":"v"}}}"#;
        let hand = bench_parse_hand_repr(header).expect("hand accepts");
        assert_eq!(Some(&hand), bench_parse_serde_repr(header).as_ref());
        for needle in ["\"/p\"", "\"a\", \"c\"", "\"k\": \"v\""] {
            assert!(hand.contains(needle), "{needle} missing in {hand}");
        }
        let swapped = br#"{"v":1,"method":"GET","path":"/q"}"#;
        let original = br#"{"v":1,"method":"GET","path":"/p"}"#;
        assert_eq!(bench_parse_hand(swapped), bench_parse_hand(original));
        assert_ne!(
            bench_parse_hand_repr(swapped),
            bench_parse_hand_repr(original)
        );
        // Attribute values are redacted in `Debug` but still told apart.
        let other_value = br#"{"v":1,"method":"GET","path":"/p","principal":{"name":"n","attributes":{"k":"w"}}}"#;
        let same_key = br#"{"v":1,"method":"GET","path":"/p","principal":{"name":"n","attributes":{"k":"v"}}}"#;
        assert_ne!(
            bench_parse_hand_repr(other_value),
            bench_parse_hand_repr(same_key)
        );
        assert_eq!(bench_parse_hand_repr(b"{"), None);
        assert_eq!(bench_parse_serde_repr(b"{"), None);
    }
}
