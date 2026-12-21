//! A corpus of validation patterns people actually write: every one is a
//! valid ECMA-262 pattern, so [`build`] must compile it (a rejection is a
//! build break in user code) and it must accept and refuse what it says.
//!
//! The sources are the usual ones: the WHATWG e-mail pattern, the semver.org
//! pattern (its ECMA flavour, numbered groups), RFC 3339 / ISO 8601 dates,
//! E.164, RFC 4122, and the `#[schema(pattern = ..)]` literals of this
//! repository's examples, tests and docs.

use rstest::rstest;

use super::{build, ecma_incompatibility};

#[rstest]
// E-mail (WHATWG `input type=email`), and the short form people use instead.
#[case::email_whatwg(
    r"^[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*$",
    "first.last+tag@example.co.uk",
    "no-at-sign.example.com"
)]
#[case::email_short(r"^[^\s@]+@[^\s@]+\.[^\s@]+$", "a@b.io", "a b@c.io")]
#[case::email_word(
    r"^[\w.+-]+@[\w-]+\.[\w.-]+$",
    "dev_five+1@dev-five.kr",
    "@dev-five.kr"
)]
// UUID (RFC 4122), any version and v4 only.
#[case::uuid(
    r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$",
    "123e4567-e89b-12d3-a456-426614174000",
    "123e4567e89b12d3a456426614174000"
)]
#[case::uuid_v4(
    r"^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$",
    "f47ac10b-58cc-4372-a567-0e02b2c3d479",
    "f47ac10b-58cc-1372-a567-0e02b2c3d479"
)]
// Phone numbers: E.164, a national format, a loose international one.
#[case::phone_e164(r"^\+[1-9]\d{1,14}$", "+821012345678", "+0123")]
#[case::phone_korean(r"^01[016789]-?\d{3,4}-?\d{4}$", "010-1234-5678", "02-123-4567")]
#[case::phone_loose(r"^\+?[\d\s().-]{7,20}$", "+1 (555) 010-9999", "call me")]
// Dates and times (ISO 8601 / RFC 3339).
#[case::date(
    r"^\d{4}-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])$",
    "2026-12-22",
    "2026-13-01"
)]
#[case::date_time(
    r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:\d{2})$",
    "2026-12-22T09:30:00.125+09:00",
    "2026-12-22 09:30:00"
)]
#[case::time_24h(r"^([01]\d|2[0-3]):[0-5]\d(:[0-5]\d)?$", "23:59:59", "24:00")]
// Slugs, identifiers, user names.
#[case::slug(r"^[a-z0-9]+(?:-[a-z0-9]+)*$", "round-6-audit", "Round_6")]
#[case::identifier(r"^[A-Za-z_][A-Za-z0-9_]*$", "_private1", "1st")]
#[case::username(
    r"^[a-zA-Z0-9](?:[a-zA-Z0-9_-]{1,30}[a-zA-Z0-9])?$",
    "dev-five_3901",
    "-dash"
)]
// Semantic versioning (semver.org, the pattern with numbered groups).
#[case::semver(
    r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?(?:\+([0-9a-zA-Z-]+(?:\.[0-9a-zA-Z-]+)*))?$",
    "1.2.3-rc.1+build.5",
    "1.02.3"
)]
#[case::semver_named_groups(
    r"^(?<major>0|[1-9]\d*)\.(?<minor>0|[1-9]\d*)\.(?<patch>0|[1-9]\d*)$",
    "0.9.1",
    "0.9"
)]
// URLs, hosts, addresses.
#[case::url_http(
    r"^https?:\/\/[^\s/$.?#].[^\s]*$",
    "https://dev-five.kr/a?b=c#d",
    "ftp://x"
)]
#[case::url_with_port(
    r"^https?://[a-zA-Z0-9.-]+(?::\d{1,5})?(?:/[^\s]*)?$",
    "http://localhost:3000/docs",
    "http://"
)]
#[case::hostname(
    r"^(?:[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?\.)+[a-zA-Z]{2,}$",
    "api.dev-five.kr",
    "-bad.example"
)]
#[case::ipv4(
    r"^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$",
    "192.168.0.255",
    "256.1.1.1"
)]
#[case::mac_address(
    r"^(?:[0-9A-Fa-f]{2}[:-]){5}[0-9A-Fa-f]{2}$",
    "00:1B:44:11:3A:B7",
    "00:1B:44"
)]
// Colours, codes, money.
#[case::hex_colour(r"^#(?:[0-9a-fA-F]{3}){1,2}$", "#1a2B3c", "#12345")]
#[case::zip_us(r"^\d{5}(?:-\d{4})?$", "94105-1234", "9410")]
#[case::postcode_kr(r"^\d{5}$", "06236", "6236")]
#[case::currency(r"^-?\d{1,3}(?:,\d{3})*(?:\.\d{2})?$", "-1,234,567.89", "12,34")]
#[case::iso_currency(r"^[A-Z]{3}$", "KRW", "krw")]
#[case::language_tag(r"^[a-z]{2,3}(?:-[A-Z]{2})?$", "ko-KR", "korean")]
#[case::base64(
    r"^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$",
    "ZGV2Zml2ZQ==",
    "ZGV2*"
)]
#[case::jwt(
    r"^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*$",
    "aGVhZA.Ym9keQ.c2ln",
    "one.two"
)]
#[case::sha256(
    r"^[a-f0-9]{64}$",
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    "e3b0"
)]
#[case::cron_field(r"^(\*|[0-5]?\d)(\/\d+)?$", "*/15", "61")]
#[case::no_whitespace(r"^\S+$", "token", "two words")]
#[case::printable_ascii(r"^[\x20-\x7E]+$", "plain text!", "tab\there")]
#[case::escaped_punctuation(r"^[\w\-\.\+]+\/[\w\-\.\+]+$", "application/vnd.api+json", "text")]
// Unicode: properties, a `\uHHHH` range, and code points past U+FFFF (which
// ECMA-262 can only spell `\u{..}`).
#[case::unicode_letters(r"^[\p{L}\p{M}' -]+$", "Zoë O'Brien-Müller", "R2-D2")]
#[case::hangul(r"^[\uAC00-\uD7A3]+$", "데브파이브", "devfive")]
#[case::emoji(r"^[\u{1F300}-\u{1FAFF}]+$", "\u{1F680}\u{1F9EA}", "rocket")]
#[case::case_insensitive(r"(?i)^(?:true|false|yes|no)$", "YES", "maybe")]
// The literals of this repository's examples, tests and docs.
#[case::repo_caseless(r"(?i)^émile$", "ÉMILE", "emile")]
#[case::repo_boundary(r"\bok\b", "it is ok.", "token")]
#[case::repo_code(r"^[A-Z0-9-]+$", "AB-12", "ab-12")]
#[case::repo_name(r"^[a-z0-9_]+$", "user_1", "User")]
#[case::repo_numbers(r"^\d+\s\d+$", "12 34", "12-34")]
#[case::repo_greek(r"^\p{Greek}+$", "αβγ", "abc")]
#[case::repo_upper_start(r"^\p{Lu}", "Zebra", "zebra")]
#[case::repo_word(r"^\w+$", "word_1", "two words")]
#[case::repo_not_space(r"[^ \t\n\r\f\v]", "x", " \t")]
fn real_world_patterns_compile_and_match(
    #[case] pattern: &str,
    #[case] accepted: &str,
    #[case] refused: &str,
) {
    assert_eq!(ecma_incompatibility(pattern), None, "{pattern}");
    let regex = build(pattern).unwrap_or_else(|error| panic!("{pattern}: {error}"));
    assert!(regex.is_match(accepted), "{pattern} refuses {accepted:?}");
    assert!(!regex.is_match(refused), "{pattern} accepts {refused:?}");
}
