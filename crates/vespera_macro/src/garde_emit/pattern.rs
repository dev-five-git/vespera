//! The compile-time check of a `#[schema(pattern = "...")]` regex.
//!
//! The pattern is published in the `OpenAPI` document and compiled by the
//! generated validator on its first use
//! (`vespera::__validation::compile_pattern`). A pattern that cannot be
//! compiled there panics on the first request that validates the field, so it
//! is compiled HERE first, the same way: the `regex` crate with the features
//! of the runtime's own dependency (full Unicode) and the limits both sides
//! read from `vespera_core::pattern`. Two things can fail:
//!
//! - the syntax (`regex-syntax`, the parser `regex` uses): reported with the
//!   parser's own message, which points into the pattern;
//! - the compiled size: a valid pattern such as `^\w{1,2000}$` (a Unicode
//!   class repeated two thousand times) is larger than the limit. Parsing
//!   alone never saw that.

/// Why `pattern` cannot be the regex of field `field_name`; `None` when the
/// runtime compiles it.
pub(super) fn pattern_error(pattern: &str, field_name: &str) -> Option<String> {
    if let Err(error) = regex_syntax::Parser::new().parse(pattern) {
        return Some(format!(
            "vespera: `#[schema(pattern = {pattern:?})]` on field `{field_name}` is not a valid regex: {error}"
        ));
    }
    let compiled = regex::RegexBuilder::new(pattern)
        .size_limit(vespera_core::pattern::SIZE_LIMIT)
        .dfa_size_limit(vespera_core::pattern::DFA_SIZE_LIMIT)
        .build();
    compiled.err().map(|error| {
        // `regex` ends its message with a full stop of its own.
        let error = error.to_string();
        let error = error.trim_end_matches('.');
        format!(
            "vespera: `#[schema(pattern = {pattern:?})]` on field `{field_name}` cannot be compiled: {error}. \
             The validator compiles the pattern with a {} MiB size limit; a large bounded repetition of a \
             Unicode class is the usual cause (`\\w`, `\\d`, `\\s` and `.` match Unicode by default): \
             lower the bound, or make the class ASCII with `(?-u:\\w)` / `[A-Za-z0-9_]`.",
            vespera_core::pattern::SIZE_LIMIT >> 20
        )
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::plain(r"^[a-z]+$")]
    #[case::unicode_classes(r"^\w+\s\d{2,4}\p{L}$")]
    #[case::bounded_ascii_class(r"^(?-u:\w){1,2000}$")]
    #[case::small_unicode_repetition(r"^\w{1,20}$")]
    fn compilable_patterns_pass(#[case] pattern: &str) {
        assert_eq!(pattern_error(pattern, "name"), None);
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
        let error = pattern_error(r"^\w{1,2000}$", "slug").expect("too large to compile");
        assert!(
            error.starts_with(
                r#"vespera: `#[schema(pattern = "^\\w{1,2000}$")]` on field `slug` cannot be compiled: "#
            ),
            "{error}"
        );
        assert!(error.contains("10 MiB size limit"), "{error}");
        assert!(error.contains(r"(?-u:\w)"), "{error}");
    }
}
