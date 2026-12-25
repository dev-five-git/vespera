use super::Schema;
use super::read::SchemaSlot;
use crate::record::{Field, Slot, View};

/// Schema reference or inline schema.
///
/// A boolean schema (`true` / `false`) deserializes to its equivalent
/// inline object (`{}` / `{"not": {}}`).
///
/// Serializes untagged — a bare `{"$ref": ...}` object for
/// [`SchemaRef::Ref`], the schema object for [`SchemaRef::Inline`].
///
/// Deserialization is a hand-written impl rather than
/// `#[serde(untagged)]`: an untagged `Ref`-first enum greedily matched
/// **any** object carrying a `$ref` key and silently dropped its
/// siblings (e.g. a nullable reference's `"nullable": true`).  The
/// custom impl treats only a *pure* `{"$ref": <string>}` object as a
/// reference; a `$ref` with no sibling keyword (`x-*` extensions do not
/// count) is a reference, while one with a sibling keyword (`nullable`,
/// `description`, …) is an inline [`Schema`], so those
/// siblings survive the round-trip instead of being discarded.
#[derive(Debug, Clone)]
pub enum SchemaRef {
    /// Schema reference (e.g., "#/components/schemas/User")
    Ref(Reference),
    /// Inline schema
    Inline(Box<Schema>),
}

impl Field for SchemaRef {
    /// Replaced as a whole when it is read; this one owns nothing.
    fn blank() -> Self {
        Self::Ref(Reference::new(String::new()))
    }

    fn slot(&mut self) -> Slot<'_> {
        Slot::Schema(SchemaSlot::Any(self))
    }

    fn view(&self) -> View<'_> {
        match self {
            Self::Ref(reference) => reference.view(),
            Self::Inline(schema) => schema.view(),
        }
    }
}

/// Reference definition
#[derive(Debug, Clone)]
pub struct Reference {
    /// Reference path (e.g., "#/components/schemas/User")
    pub ref_path: String,
}

crate::record!(Reference {
    ref_path: "$ref" required,
});

crate::record::serde!(SchemaRef Reference AdditionalProperties);

/// Prefix of a component schema `$ref` (`#/components/schemas/<name>`).
const SCHEMA_REF_PREFIX: &str = "#/components/schemas/";

const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// Encode a component name as the segment that follows
/// `#/components/schemas/` in a `$ref`.
///
/// The name is a JSON Pointer token (`~` becomes `~0`, `/` becomes `~1`)
/// and every byte outside the RFC 3986 unreserved set is then
/// percent-encoded, so a name such as `Pet/Dog` or `My Dto` yields a
/// `$ref` that resolves to the component stored under that name.
#[must_use]
pub fn escape_schema_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    escape_schema_name_into(name, &mut out);
    out
}

/// [`escape_schema_name`] appended to `out`.
fn escape_schema_name_into(name: &str, out: &mut String) {
    // Nearly every name is a Rust identifier: nothing to escape.
    if name
        .bytes()
        .all(|byte| matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_'))
    {
        out.push_str(name);
        return;
    }
    for byte in name.bytes() {
        match byte {
            b'~' => out.push_str("~0"),
            b'/' => out.push_str("~1"),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' => {
                out.push(char::from(byte));
            }
            _ => {
                out.push('%');
                out.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
                out.push(char::from(HEX_DIGITS[usize::from(byte & 0x0F)]));
            }
        }
    }
}

/// Inverse of [`escape_schema_name`]: percent-decode, then undo the JSON
/// Pointer escaping. A `%` not followed by two hex digits, or a `~` that is
/// not part of `~0` / `~1`, is kept as written. Decoded bytes that are not
/// valid UTF-8 are replaced lossily (each invalid sequence becomes U+FFFD),
/// so the result is always a valid `String`.
#[must_use]
pub fn unescape_schema_name(segment: &str) -> String {
    if !segment.bytes().any(|byte| matches!(byte, b'%' | b'~')) {
        return segment.to_owned();
    }
    pointer_unescape(&percent_decode(segment.as_bytes()))
}

/// Undo the JSON Pointer escaping (`~1` → `/`, `~0` → `~`) of already
/// percent-decoded bytes; any other `~` is kept as written.
fn pointer_unescape(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some((&byte, tail)) = rest.split_first() {
        rest = match (byte, tail.first()) {
            (b'~', Some(b'1')) => {
                out.push(b'/');
                &tail[1..]
            }
            (b'~', Some(b'0')) => {
                out.push(b'~');
                &tail[1..]
            }
            _ => {
                out.push(byte);
                tail
            }
        };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-decode `bytes`; a `%` not followed by two hex digits stays as is.
fn percent_decode(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some((&byte, tail)) = rest.split_first() {
        rest = if let (b'%', Some(value)) = (byte, hex_pair(tail)) {
            out.push(value);
            &tail[2..]
        } else {
            out.push(byte);
            tail
        };
    }
    out
}

/// The byte two leading ASCII hex digits of `bytes` encode.
fn hex_pair(bytes: &[u8]) -> Option<u8> {
    match bytes {
        [high, low, ..] => Some((hex_value(*high)? << 4) | hex_value(*low)?),
        _ => None,
    }
}

const fn hex_value(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

/// The component name a `$ref` points at, when `ref_path` is a
/// `#/components/schemas/` reference. Per RFC 6901 section 6 the fragment is
/// percent-decoded first and only then split into tokens, so the name is the
/// first token of the decoded fragment, pointer-unescaped. A JSON Pointer
/// suffix after the name (`/properties/b`) is not part of the name, and an
/// encoded slash (`%2F`) separates tokens like a raw one. Names written by
/// [`escape_schema_name`] never hold a raw `/`, so they are unaffected.
#[must_use]
pub fn schema_name_of_ref(ref_path: &str) -> Option<String> {
    split_schema_ref(ref_path).map(|(name, _)| name)
}

/// [`schema_name_of_ref`] plus the raw text after the name token, kept exactly
/// as written: the JSON Pointer suffix (`/properties/b`), or an encoded `%2F`
/// and what follows it. The name ends at the first raw `/` or `%2F`, so the
/// suffix is empty or starts with one of them.
#[must_use]
pub fn split_schema_ref(ref_path: &str) -> Option<(String, &str)> {
    let segment = ref_path.strip_prefix(SCHEMA_REF_PREFIX)?;
    let bytes = segment.as_bytes();
    let mut end = 0;
    while let Some(&byte) = bytes.get(end) {
        let escaped = if byte == b'%' {
            hex_pair(&bytes[end + 1..])
        } else {
            None
        };
        if byte == b'/' || escaped == Some(b'/') {
            break;
        }
        end += if escaped.is_some() { 3 } else { 1 };
    }
    // `end` is a char boundary: the end, or an ASCII `/` or `%`.
    Some((unescape_schema_name(&segment[..end]), &segment[end..]))
}

impl Reference {
    /// Create a new reference
    #[must_use]
    pub const fn new(ref_path: String) -> Self {
        Self { ref_path }
    }

    /// Create a component schema reference. The name is escaped with
    /// [`escape_schema_name`], so it always resolves to the component of
    /// that exact name.
    #[must_use]
    pub fn schema(name: &str) -> Self {
        // One buffer: the prefix, then the name escaped straight into it.
        let mut ref_path = String::with_capacity(SCHEMA_REF_PREFIX.len() + name.len());
        ref_path.push_str(SCHEMA_REF_PREFIX);
        escape_schema_name_into(name, &mut ref_path);
        Self::new(ref_path)
    }
}

/// `additionalProperties` value (JSON Schema / OpenAPI 3.1).
///
/// Either a boolean (`true`/`false` — allow or forbid extra properties)
/// or a schema that every additional property must satisfy.  Untagged,
/// so it serializes to exactly the JSON Schema wire form (a bare
/// `true`/`false` or the schema object / `$ref`) with no wrapper —
/// byte-identical to the previous `serde_json::Value` representation
/// for the values vespera actually emits.
///
/// Deserialization is hand-written (a boolean stays [`Self::Bool`], an
/// object goes through the [`SchemaRef`] visitor) rather than untagged, so
/// an invalid nested schema reports its own error instead of serde's
/// generic "did not match any variant".
#[derive(Debug, Clone)]
pub enum AdditionalProperties {
    /// `additionalProperties: true | false`.
    Bool(bool),
    /// `additionalProperties: <schema | $ref>`.
    Schema(SchemaRef),
}

impl Field for AdditionalProperties {
    fn blank() -> Self {
        Self::Bool(false)
    }

    fn slot(&mut self) -> Slot<'_> {
        Slot::Schema(SchemaSlot::Additional(self))
    }

    fn view(&self) -> View<'_> {
        match self {
            Self::Bool(allowed) => View::Flag(*allowed),
            Self::Schema(schema) => schema.view(),
        }
    }
}

#[cfg(test)]
mod escape_tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::plain("User", "User")]
    #[case::dotted_and_dashed("Tree_i32.Input-v2", "Tree_i32.Input-v2")]
    #[case::slash("Pet/Dog", "Pet~1Dog")]
    #[case::tilde("A~B", "A~0B")]
    #[case::tilde_then_one("a~1b", "a~01b")]
    #[case::space("My Dto", "My%20Dto")]
    #[case::percent("50%", "50%25")]
    #[case::non_ascii("사용자", "%EC%82%AC%EC%9A%A9%EC%9E%90")]
    fn escape_applies_pointer_then_percent_encoding(#[case] name: &str, #[case] escaped: &str) {
        assert_eq!(escape_schema_name(name), escaped);
        assert_eq!(unescape_schema_name(escaped), name);
    }

    #[rstest]
    #[case::hex_lower("a%2fb", "a/b")]
    #[case::hex_upper("a%2Fb", "a/b")]
    fn unescape_decodes_percent_hex_in_either_case(#[case] segment: &str, #[case] name: &str) {
        assert_eq!(unescape_schema_name(segment), name);
    }

    #[rstest]
    #[case::bad_hex("100%zz", "100%zz")]
    #[case::sign_is_not_hex("%+1", "%+1")]
    #[case::truncated_percent("end%2", "end%2")]
    #[case::lone_tilde("x~y", "x~y")]
    #[case::trailing_tilde("end~", "end~")]
    #[case::invalid_utf8_is_lossy("%FF", "\u{FFFD}")]
    fn unescape_keeps_input_that_is_not_an_escape(#[case] segment: &str, #[case] name: &str) {
        assert_eq!(unescape_schema_name(segment), name);
    }

    #[test]
    fn schema_reference_escapes_the_component_name() {
        assert_eq!(
            Reference::schema("Pet/Dog").ref_path,
            "#/components/schemas/Pet~1Dog"
        );
        assert_eq!(
            Reference::schema("My Dto").ref_path,
            "#/components/schemas/My%20Dto"
        );
        assert_eq!(
            Reference::schema("User").ref_path,
            "#/components/schemas/User"
        );
    }

    #[test]
    fn schema_name_of_ref_round_trips_the_escaped_name() {
        let reference = Reference::schema("Pet/Dog~v2");
        assert_eq!(
            schema_name_of_ref(&reference.ref_path).as_deref(),
            Some("Pet/Dog~v2")
        );
        assert_eq!(schema_name_of_ref("#/components/pathItems/Pet"), None);
        let literal_percent = Reference::schema("Pet%2Fdog");
        assert_eq!(
            schema_name_of_ref(&literal_percent.ref_path).as_deref(),
            Some("Pet%2Fdog")
        );
    }

    #[rstest]
    #[case::plain_pointer("#/components/schemas/A/properties/b", Some("A"))]
    #[case::escaped_slash_pointer("#/components/schemas/Pet~1Dog/items", Some("Pet/Dog"))]
    #[case::pointer_escaped_slash_in_name("#/components/schemas/A~1b", Some("A/b"))]
    #[case::encoded_slash_splits_tokens("#/components/schemas/Pet%2Fdog", Some("Pet"))]
    #[case::encoded_slash_then_pointer("#/components/schemas/Pet%2Fdog/items", Some("Pet"))]
    #[case::encoded_tilde_is_unescaped_after_decoding("#/components/schemas/A%7E1b", Some("A/b"))]
    #[case::bare_name("#/components/schemas/A", Some("A"))]
    #[case::not_a_schema("#/components/parameters/A/x", None)]
    fn schema_name_of_ref_drops_the_pointer_suffix(
        #[case] ref_path: &str,
        #[case] name: Option<&str>,
    ) {
        assert_eq!(schema_name_of_ref(ref_path).as_deref(), name);
    }

    #[rstest]
    #[case::pointer_suffix("#/components/schemas/A/properties/b", Some(("A", "/properties/b")))]
    #[case::encoded_slash_keeps_raw_suffix("#/components/schemas/Pet%2Fdog/items", Some(("Pet", "%2Fdog/items")))]
    #[case::encoded_slash_is_the_only_suffix("#/components/schemas/Pet%2fdog", Some(("Pet", "%2fdog")))]
    #[case::escaped_pointer_name_keeps_raw_suffix("#/components/schemas/a~1b%2Fc", Some(("a/b", "%2Fc")))]
    #[case::bare_name("#/components/schemas/A", Some(("A", "")))]
    #[case::not_a_schema("#/components/parameters/A/x", None)]
    fn split_schema_ref_separates_the_name_from_the_raw_suffix(
        #[case] ref_path: &str,
        #[case] expected: Option<(&str, &str)>,
    ) {
        let actual = split_schema_ref(ref_path);
        assert_eq!(
            actual
                .as_ref()
                .map(|(name, suffix)| (name.as_str(), *suffix)),
            expected
        );
    }
}
