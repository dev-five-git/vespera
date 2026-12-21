//! The runtime regex of a `#[schema(pattern = "...")]` rule.
//!
//! The regex itself is built by [`vespera_core::pattern::build`] — the ECMA-262
//! respelling of `\d` `\w` `\s` `\b` and the size limits, documented there —
//! which is the function the derive macro calls at expansion time too, so a
//! pattern that compiled then compiles here, to the same regex. This module
//! adds only what a running server needs on top: a compile failure (possible
//! when macro and runtime were built against different `regex` releases)
//! neither panics nor poisons the emitted `LazyLock`.

pub use vespera_core::pattern::{DFA_SIZE_LIMIT as PATTERN_DFA_SIZE_LIMIT, ecma_pattern};

/// A regex no text matches (an empty class intersection; needs no Unicode
/// table).
const NEVER_MATCHES: &str = "[a&&b]";

/// Server-side report of a pattern that cannot be compiled: an ERROR event on
/// target `vespera::validation` with the `tracing` feature, else a line on
/// stderr. Reached once per pattern (the emitted `LazyLock` compiles once).
#[cfg(feature = "tracing")]
fn report_uncompilable(message: &str) {
    ::tracing::error!(target: "vespera::validation", "{message}");
}

#[cfg(not(feature = "tracing"))]
fn report_uncompilable(message: &str) {
    eprintln!("vespera: {message}");
}

/// Compile the regex of a `#[schema(pattern = "...")]` rule (the emitted
/// `LazyLock` calls this once per pattern), with the ECMA-262 classes of
/// [`ecma_pattern`].
///
/// Never panics. The derive macro already compiled `pattern` with this same
/// builder when it expanded — a pattern that is invalid, or valid but over
/// the compiled-size limit (`\p{L}{5000}`), is a compile error there — so a
/// failure here means the macro and the runtime were built against different
/// `regex` releases (or `compile_pattern` was called by hand). A panic would
/// poison the `LazyLock` and turn every later request that validates the
/// field into a panic; instead the failure is reported once (see
/// `report_uncompilable`) and the rule gets a regex that matches nothing:
/// every value of that field is then rejected with the usual `422`, on the
/// first request and on every later one alike.
#[must_use]
pub fn compile_pattern(pattern: &str) -> ::regex::Regex {
    vespera_core::pattern::build(pattern).unwrap_or_else(|error| {
        report_uncompilable(&format!(
            "`#[schema(pattern = {pattern:?})]` cannot be compiled, so every value of the field is rejected: {error}"
        ));
        ::regex::Regex::new(NEVER_MATCHES).expect("an empty class intersection is a valid regex")
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::compile_pattern;

    /// The runtime compiles exactly what the shared builder compiles — the
    /// builder the derive macro checks a pattern with (`vespera_macro` runs
    /// the same table against its compile-time check): a pattern the macro
    /// accepts is a working regex here, and one it rejects matches nothing.
    #[test]
    fn compile_pattern_agrees_with_the_shared_builder() {
        for &(pattern, compiles) in vespera_core::pattern::AGREEMENT_CASES {
            let shared = vespera_core::pattern::build(pattern);
            assert_eq!(shared.is_ok(), compiles, "{pattern}");
            let runtime = compile_pattern(pattern);
            assert_eq!(
                runtime.as_str(),
                shared
                    .as_ref()
                    .map_or(super::NEVER_MATCHES, regex::Regex::as_str),
                "{pattern}"
            );
        }
    }

    /// ECMA-262 classes reach the validator: ASCII `\d` / `\w`.
    #[test]
    fn compiled_classes_are_ecma() {
        assert!(!compile_pattern(r"^\d+$").is_match("١٢"));
        assert!(!compile_pattern(r"^\w+$").is_match("héllo"));
        assert!(compile_pattern(r"^\w{1,2000}$").is_match(&"a".repeat(2000)));
    }

    /// A pattern `regex` cannot compile (invalid, or over the compiled-size
    /// limit) does not panic: it is reported and rejects every value, the
    /// same on every call.
    #[rstest]
    #[case::invalid("(")]
    #[case::over_the_size_limit(r"\p{L}{5000}")]
    fn an_uncompilable_pattern_rejects_every_value(#[case] pattern: &str) {
        #[cfg(feature = "tracing")]
        crate::tracing_probe::install();
        for _ in 0..2 {
            let regex = compile_pattern(pattern);
            assert!(!regex.is_match(""));
            assert!(!regex.is_match("a"));
            assert!(!regex.is_match(&"é".repeat(5000)));
        }
        #[cfg(feature = "tracing")]
        {
            let expected = format!(
                "`#[schema(pattern = {pattern:?})]` cannot be compiled, so every value of the field is rejected: "
            );
            assert!(
                crate::tracing_probe::events()
                    .iter()
                    .any(|(level, target, message)| {
                        *level == tracing::Level::ERROR
                            && target == "vespera::validation"
                            && message.starts_with(&expected)
                    }),
                "no ERROR event for {pattern:?}"
            );
        }
    }
}
