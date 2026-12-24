//! The compile-time check of a `#[schema(pattern = "...")]` regex.
//!
//! The pattern is published in the `OpenAPI` document and compiled by the
//! generated validator on its first use
//! (`vespera::__validation::compile_pattern`). A pattern that cannot be
//! compiled there rejects every value of the field (and logs an error), so it
//! is compiled HERE first, by the very function the validator calls:
//! `vespera_core::pattern::build` — the ECMA-262 respelling of `\d` `\w` `\s`
//! `\b`, full Unicode for the rest, and the shared limits. Two things can fail:
//!
//! - the syntax (`regex-syntax`, the parser `regex` uses): reported with the
//!   parser's own message, which points into the pattern;
//! - the compiled size: a valid pattern such as `^\p{L}{5000}$` (a Unicode
//!   class repeated five thousand times) is larger than the limit. Parsing
//!   alone never saw that. (`\w`, `\d` and `\s` are the small ECMA-262
//!   classes, so `^\w{1,2000}$` compiles.)

use std::cell::RefCell;
use std::collections::HashSet;

thread_local! {
    /// The patterns that compiled: the types of a crate repeat them (a `schema_type!` DTO
    /// has its source's), and a build is the dearest step of a derive that has one.
    static COMPILED: RefCell<HashSet<String>> = RefCell::default();
}

/// Why `pattern` cannot be the regex of field `field_name`; `None` when the
/// runtime compiles it. One build serves the check, once per distinct pattern; the
/// message says which of the three refusals applies (ECMA-262 meaning, size limit,
/// syntax).
pub(super) fn pattern_error(pattern: &str, field_name: &str) -> Option<String> {
    if COMPILED.with_borrow(|compiled| compiled.contains(pattern)) {
        return None;
    }
    let Err(error) = vespera_core::pattern::build(pattern) else {
        COMPILED.with_borrow_mut(|compiled| compiled.insert(pattern.to_owned()));
        return None;
    };
    let field = format!("`#[schema(pattern = {pattern:?})]` on field `{field_name}`");
    if let Some(reason) = vespera_core::pattern::ecma_incompatibility(pattern) {
        return Some(format!(
            "vespera: {field} is not an ECMA-262 pattern: {reason}. A published pattern must \
             mean the same to the OpenAPI consumer (ECMA-262) as to the validator: write the \
             ECMA-262 form of the expression."
        ));
    }
    if vespera_core::pattern::is_size_limit(&error) {
        // `regex` ends its message with a full stop of its own.
        let error = error.to_string();
        let error = error.trim_end_matches('.');
        return Some(format!(
            "vespera: {field} cannot be compiled: {error}. \
             The validator compiles the pattern with a {} MiB size limit; a large bounded repetition of a \
             Unicode class is the usual cause (`\\p{{..}}` and `.` match Unicode; `\\w`, `\\d` and `\\s` are \
             the ASCII / ECMA-262 classes): lower the bound, or use an ASCII class such as `[A-Za-z]`.",
            vespera_core::pattern::SIZE_LIMIT >> 20
        ));
    }
    Some(format!("vespera: {field} is not a valid regex: {error}"))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::plain(r"^[a-z]+$")]
    #[case::unicode_classes(r"^\w+\s\d{2,4}\p{L}$")]
    #[case::bounded_ascii_class(r"^(?-u:\w){1,2000}$")]
    #[case::bounded_ecma_word(r"^\w{1,2000}$")]
    #[case::small_unicode_repetition(r"^\p{L}{1,20}$")]
    fn compilable_patterns_pass(#[case] pattern: &str) {
        assert_eq!(pattern_error(pattern, "name"), None);
    }

    /// Only a pattern that compiled is remembered: a refused one names each of its fields.
    #[test]
    fn a_pattern_is_built_once_and_refused_each_time() {
        let known = || COMPILED.with_borrow(HashSet::len);
        assert_eq!(pattern_error("^once$", "a"), None);
        let after_one = known();
        assert_eq!(pattern_error("^once$", "b"), None);
        assert_eq!(known(), after_one);
        for field in ["a", "b"] {
            let error = pattern_error("(", field).expect("unclosed group");
            assert!(error.contains(&format!("field `{field}`")), "{error}");
        }
        assert_eq!(known(), after_one);
    }

    /// An invalid pattern keeps the parser's message.
    #[test]
    fn a_syntax_error_names_the_field_and_the_fault() {
        let error = pattern_error("(", "name").expect("unclosed group");
        assert!(
            error.starts_with(
                r#"vespera: `#[schema(pattern = "(")]` on field `name` is not a valid regex: "#
            ),
            "{error}"
        );
    }

    /// A valid pattern the runtime cannot compile (over the size limit) is an
    /// error naming the field, the limit and the way out.
    #[test]
    fn a_pattern_over_the_size_limit_is_an_error() {
        let error = pattern_error(r"^\p{L}{5000}$", "slug").expect("too large to compile");
        assert!(
            error.starts_with(
                r#"vespera: `#[schema(pattern = "^\\p{L}{5000}$")]` on field `slug` cannot be compiled: "#
            ),
            "{error}"
        );
        assert!(error.contains("10 MiB size limit"), "{error}");
        assert!(error.contains("[A-Za-z]"), "{error}");
    }

    /// The compile-time check accepts exactly what the shared builder
    /// compiles — the builder the generated validator calls
    /// (`vespera::__validation::compile_pattern` runs the same table): a
    /// pattern that passes here compiles at run time, and vice versa.
    #[test]
    fn the_check_agrees_with_the_shared_builder() {
        for &(pattern, compiles) in vespera_core::pattern::AGREEMENT_CASES {
            assert_eq!(
                vespera_core::pattern::build(pattern).is_ok(),
                compiles,
                "{pattern}"
            );
            assert_eq!(
                pattern_error(pattern, "field").is_none(),
                compiles,
                "{pattern}"
            );
        }
    }
}
