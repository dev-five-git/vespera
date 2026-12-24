//! The runtime regex of a `#[schema(pattern = "...")]` rule.
//!
//! The regex itself is built by [`vespera_core::pattern::build`] — the ECMA-262
//! respelling of `\d` `\w` `\s` `\b` and the size limits, documented there —
//! which is the function the derive macro calls at expansion time too, so a
//! pattern that compiled then compiles here, to the same regex. This module
//! adds only what a running server needs on top: each distinct pattern is
//! compiled once, by the first value it checks ([`Pattern`]), and a compile
//! failure (possible when macro and runtime were built against different
//! `regex` releases) does not panic.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use garde::rules::{AsStr, pattern::Matcher};
use regex::Regex;

pub use vespera_core::pattern::{DFA_SIZE_LIMIT as PATTERN_DFA_SIZE_LIMIT, ecma_pattern};

/// The regex of one `#[schema(pattern = "...")]` rule, a `static` the derive writes
/// beside the rule.
///
/// Compiled by the first value it checks. The types of a crate repeat their patterns (a
/// `schema_type!` DTO has its source's), and a compiled regex with its caches takes tens of
/// kilobytes and up, so rules of the same text share one.
pub struct Pattern {
    source: &'static str,
    regex: OnceLock<Arc<Regex>>,
}

impl Pattern {
    /// The rule of `source`, not compiled yet.
    #[must_use]
    pub const fn new(source: &'static str) -> Self {
        Self {
            source,
            regex: OnceLock::new(),
        }
    }

    fn regex(&self) -> &Regex {
        self.regex.get_or_init(|| shared(self.source))
    }
}

impl AsStr for Pattern {
    fn as_str(&self) -> &str {
        self.regex().as_str()
    }
}

impl Matcher for Pattern {
    fn is_match(&self, haystack: &str) -> bool {
        self.regex().is_match(haystack)
    }
}

/// The compiled regex every rule of the text `source` shares.
fn shared(source: &'static str) -> Arc<Regex> {
    static COMPILED: Mutex<BTreeMap<&str, Arc<Regex>>> = Mutex::new(BTreeMap::new());
    let compiled = || COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(regex) = compiled().get(source) {
        return Arc::clone(regex);
    }
    // Not under the lock: another pattern's first value does not wait for this one. Of two
    // first values of one pattern the later regex is dropped.
    let regex = Arc::new(compile_pattern(source));
    Arc::clone(compiled().entry(source).or_insert(regex))
}

/// A regex no text matches (an empty class intersection; needs no Unicode
/// table).
const NEVER_MATCHES: &str = "[a&&b]";

/// Server-side report of a pattern that cannot be compiled: an ERROR event on
/// target `vespera::validation` with the `tracing` feature, else a line on
/// stderr. Reached once per pattern (see [`Pattern`]).
#[cfg(feature = "tracing")]
fn report_uncompilable(message: &str) {
    ::tracing::error!(target: "vespera::validation", "{message}");
}

#[cfg(not(feature = "tracing"))]
fn report_uncompilable(message: &str) {
    eprintln!("vespera: {message}");
}

/// Compile the regex of a `#[schema(pattern = "...")]` rule (a [`Pattern`] does so
/// once per distinct text), with the ECMA-262 classes of [`ecma_pattern`].
///
/// Never panics. The derive macro already compiled `pattern` with this same
/// builder when it expanded — a pattern that is invalid, or valid but over
/// the compiled-size limit (`\p{L}{5000}`), is a compile error there — so a
/// failure here means the macro and the runtime were built against different
/// `regex` releases (or `compile_pattern` was called by hand). A panic would
/// turn every request that validates the field into one; instead the failure is
/// reported once (see
/// `report_uncompilable`) and the rule gets a regex that matches nothing:
/// every value of that field is then rejected with the usual `422`, on the
/// first request and on every later one alike.
#[must_use]
pub fn compile_pattern(pattern: &str) -> Regex {
    vespera_core::pattern::build(pattern).unwrap_or_else(|error| {
        report_uncompilable(&format!(
            "`#[schema(pattern = {pattern:?})]` cannot be compiled, so every value of the field is rejected: {error}"
        ));
        Regex::new(NEVER_MATCHES).expect("an empty class intersection is a valid regex")
    })
}

#[cfg(test)]
mod tests {
    use garde::rules::{AsStr, pattern::Matcher};
    use rstest::rstest;

    use super::{Pattern, compile_pattern};

    /// A rule compiles its pattern on the first value, and rules of one text share the
    /// compiled regex, while another text has its own.
    #[test]
    fn rules_of_one_text_share_one_regex() {
        static FIRST: Pattern = Pattern::new(r"^shared-\d$");
        static SECOND: Pattern = Pattern::new(r"^shared-\d$");
        static OTHER: Pattern = Pattern::new(r"^other-\d$");
        let local = Pattern::new(r"^shared-\d$");
        assert!(FIRST.regex.get().is_none(), "nothing asked yet");
        assert!(FIRST.is_match("shared-1") && !FIRST.is_match("shared-x"));
        assert!(SECOND.is_match("shared-2") && !SECOND.is_match("other-2"));
        assert!(OTHER.is_match("other-3") && !OTHER.is_match("shared-3"));
        assert!(std::ptr::eq(FIRST.regex(), SECOND.regex()));
        assert!(std::ptr::eq(FIRST.regex(), local.regex()));
        assert!(!std::ptr::eq(FIRST.regex(), OTHER.regex()));
        // The text a failure names is the regex's own.
        assert_eq!(
            AsStr::as_str(&FIRST),
            compile_pattern(FIRST.source).as_str()
        );
    }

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
