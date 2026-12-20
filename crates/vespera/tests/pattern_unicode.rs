//! `#[schema(pattern = "...")]` with Unicode-aware syntax must compile and
//! match at RUNTIME, not only pass the macro's compile-time `regex-syntax`
//! check.
//!
//! `garde` depends on `regex` with `default-features = false, features =
//! ["std"]`: without vespera's own `regex` dependency (Unicode tables on), a
//! user app whose only dependency is `vespera` would get a runtime `regex`
//! with no `unicode-*` feature, and `\w`, `\d`, `\s`, `\b`, `(?i)` or `\p{..}`
//! would panic inside the emitted `LazyLock` on the first validation (and on
//! every later one: the lock is poisoned). Nothing else in this package's
//! target-side dependency graph turns those features on, so this file fails
//! without the fix under `cargo test -p vespera` and `--workspace` alike.

#![cfg(feature = "validation")]

use ::vespera::__validation::garde::Validate;
use ::vespera::Schema;
use rstest::rstest;

#[derive(Schema, serde::Deserialize)]
#[allow(dead_code)]
struct Unicode {
    /// `unicode-perl`: `\w` (Unicode word characters).
    #[schema(pattern = "^\\w+$")]
    word: String,
    /// `unicode-perl`: `\d` / `\s`.
    #[schema(pattern = "^\\d+\\s\\d+$")]
    digits: String,
    /// `unicode-perl`: the Unicode word boundary `\b`.
    #[schema(pattern = "\\bok\\b")]
    boundary: String,
    /// `unicode-case`: case-insensitive matching.
    #[schema(pattern = "(?i)^émile$")]
    caseless: String,
    /// `unicode-gencat`: a general category.
    #[schema(pattern = "^\\p{Lu}")]
    category: String,
    /// `unicode-script`: a script.
    #[schema(pattern = "^\\p{Greek}+$")]
    script: String,
}

fn valid() -> Unicode {
    Unicode {
        word: "héllo_wörld".to_owned(),
        digits: "١٢ 34".to_owned(),
        boundary: "is ok here".to_owned(),
        caseless: "ÉMILE".to_owned(),
        category: "Émile".to_owned(),
        script: "αβγ".to_owned(),
    }
}

#[test]
fn unicode_patterns_compile_and_accept_matching_values() {
    let value = valid();
    assert!(
        value.validate().is_ok(),
        "{:?}",
        value.validate().unwrap_err()
    );
}

#[rstest]
#[case::word("word", |u: &mut Unicode| u.word = "a-b".to_owned())]
#[case::digits("digits", |u: &mut Unicode| u.digits = "12x34".to_owned())]
#[case::boundary("boundary", |u: &mut Unicode| u.boundary = "okay".to_owned())]
#[case::caseless("caseless", |u: &mut Unicode| u.caseless = "emile".to_owned())]
#[case::category("category", |u: &mut Unicode| u.category = "émile".to_owned())]
#[case::script("script", |u: &mut Unicode| u.script = "abc".to_owned())]
fn unicode_patterns_reject_non_matching_values(
    #[case] field: &str,
    #[case] spoil: fn(&mut Unicode),
) {
    let mut value = valid();
    spoil(&mut value);
    let report = value.validate().expect_err("the spoiled field must fail");
    let paths: Vec<String> = report.iter().map(|(p, _)| p.to_string()).collect();
    assert_eq!(paths, [field]);
}
