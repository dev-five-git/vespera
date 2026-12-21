//! The runtime regex of a `#[schema(pattern = "...")]` rule.
//!
//! # Dialect
//!
//! The OpenAPI document publishes the pattern verbatim as the JSON Schema
//! `pattern` keyword, which is an ECMA-262 regular expression; the server
//! matches with the `regex` crate. Where the two dialects give the same
//! spelling a different meaning, the server follows the document
//! ([`ecma_pattern`] rewrites the pattern before it is compiled):
//!
//! | Syntax | `regex` alone | Compiled as (ECMA-262) |
//! |---|---|---|
//! | `\d` / `\D` | every Unicode decimal digit (`٣`, `３`) | `[0-9]` |
//! | `\w` / `\W` | every Unicode letter, mark, digit, connector | `[0-9A-Za-z_]` |
//! | `\s` / `\S` | Unicode `White_Space` | ECMA `WhiteSpace` + `LineTerminator` (adds U+FEFF, drops U+0085) |
//! | `\b` / `\B` | boundary of a Unicode `\w` | boundary of `[0-9A-Za-z_]` |
//!
//! The classes are rewritten inside a bracketed class too (`[\d.]`, `[^\s]`).
//!
//! # Remaining differences
//!
//! Everything else keeps the `regex` crate's meaning:
//!
//! * `.` excludes only `\n` (ECMA-262 also excludes `\r`, U+2028, U+2029);
//! * `(?i)` folds case by Unicode simple case folding, and under it a `\w`
//!   inside a bracketed class (`(?i)[\w-]`) also matches `ſ` (U+017F) and the
//!   Kelvin sign (U+212A), as it does in ECMA-262 only with the `u` flag;
//! * `\p{..}`, `(?i)` and the other inline flags, `\b{start}` / `\<` and
//!   `\A` / `\z` are `regex` syntax (ECMA-262 has `\p{..}` only with the `u`
//!   flag and none of the others);
//! * look-around and back-references, which ECMA-262 has, are rejected at
//!   compile time by the macro;
//! * a pattern that turns Unicode off itself and still uses `\s`
//!   (`(?-u)\s`) is compiled as written (ASCII `\s`): the ECMA class holds
//!   characters such a pattern cannot name.

use std::{borrow::Cow, convert::Infallible};

use regex_syntax::ast::{
    self, AssertionKind, Ast, ClassPerl, ClassPerlKind, ClassSetItem, Span, Visitor,
};

/// Cap on the lazy-DFA cache of a `#[schema(pattern = "...")]` regex.
///
/// vespera's own `regex` dependency leaves `perf-dfa` off, so no lazy DFA is
/// built at all; a user crate that turns it on would otherwise get `regex`'s
/// default (2 MiB, per regex, per thread that matches it). A pattern whose
/// minimum cache does not fit simply runs on the other engines.
pub const PATTERN_DFA_SIZE_LIMIT: usize = 256 * 1024;

/// A regex no text matches (an empty class intersection; needs no Unicode
/// table).
const NEVER_MATCHES: &str = "[a&&b]";

/// The members of ECMA-262 `\d`, `\w` and `\s` as `regex` class items. Spelled
/// with escapes only, so they mean the same under `(?x)` (which ignores a
/// literal space inside a class).
const DIGIT: &str = "0-9";
const WORD: &str = "0-9A-Za-z_";
const SPACE: &str = r"\t\n\x0B\x0C\r\x20\u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

/// Collects the spans [`ecma_pattern`] replaces, with their replacements.
#[derive(Default)]
struct Rewrites(Vec<(Span, String)>);

/// The bracketed class ECMA-262 gives the Perl class `class`.
///
/// Outside a bracketed class (`nested` is `false`) `\w` / `\W` are wrapped in
/// `(?-i:..)`: the class already holds both cases, and Unicode case folding
/// under `(?i)` would add `ſ` and the Kelvin sign to it.
fn perl_class(class: &ClassPerl, nested: bool) -> String {
    let negation = if class.negated { "^" } else { "" };
    match class.kind {
        ClassPerlKind::Digit => format!("[{negation}{DIGIT}]"),
        ClassPerlKind::Space => format!("[{negation}{SPACE}]"),
        ClassPerlKind::Word if nested => format!("[{negation}{WORD}]"),
        ClassPerlKind::Word => format!("(?-i:[{negation}{WORD}])"),
    }
}

impl Visitor for Rewrites {
    type Output = Vec<(Span, String)>;
    type Err = Infallible;

    fn finish(self) -> Result<Self::Output, Infallible> {
        Ok(self.0)
    }

    fn visit_pre(&mut self, ast: &Ast) -> Result<(), Infallible> {
        match ast {
            Ast::ClassPerl(class) => self.0.push((class.span, perl_class(class, false))),
            Ast::Assertion(assertion) => match assertion.kind {
                AssertionKind::WordBoundary => {
                    self.0.push((assertion.span, r"(?-u:\b)".to_owned()));
                }
                AssertionKind::NotWordBoundary => {
                    self.0.push((assertion.span, r"(?-u:\B)".to_owned()));
                }
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }

    fn visit_class_set_item_pre(&mut self, item: &ClassSetItem) -> Result<(), Infallible> {
        if let ClassSetItem::Perl(class) = item {
            self.0.push((class.span, perl_class(class, true)));
        }
        Ok(())
    }
}

/// `pattern` with `\d`, `\w`, `\s` (their negations, and `\b` / `\B`) spelled
/// as the ECMA-262 classes the published JSON Schema `pattern` means (see the
/// module docs). Borrowed when the pattern uses none of them, or does not
/// parse (it is then compiled, and reported, as written).
#[must_use]
pub fn ecma_pattern(pattern: &str) -> Cow<'_, str> {
    let Ok(parsed) = ast::parse::Parser::new().parse(pattern) else {
        return Cow::Borrowed(pattern);
    };
    let Ok(mut rewrites) = ast::visit(&parsed, Rewrites::default());
    if rewrites.is_empty() {
        return Cow::Borrowed(pattern);
    }
    // The visitor walks the pattern in source order, bracketed classes
    // included; sorted anyway so the splice below never depends on it.
    rewrites.sort_by_key(|(span, _)| span.start.offset);
    let mut ecma = String::with_capacity(pattern.len() + rewrites.len() * 16);
    let mut copied = 0;
    for (span, replacement) in &rewrites {
        ecma.push_str(&pattern[copied..span.start.offset]);
        ecma.push_str(replacement);
        copied = span.end.offset;
    }
    ecma.push_str(&pattern[copied..]);
    Cow::Owned(ecma)
}

fn build(pattern: &str) -> Result<::regex::Regex, ::regex::Error> {
    ::regex::RegexBuilder::new(pattern)
        .dfa_size_limit(PATTERN_DFA_SIZE_LIMIT)
        .build()
}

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
/// Never panics. The macro already parsed `pattern` with `regex-syntax`, so
/// only a valid pattern over `regex`'s compiled-size limit (10 MiB by
/// default, e.g. `\p{L}{5000}`) can fail to compile here. A panic would
/// poison the `LazyLock` and turn every later request that validates the
/// field into a panic; instead the failure is reported once (see
/// `report_uncompilable`) and the rule gets a regex that matches nothing:
/// every value of that field is then rejected with the usual `422`, on the
/// first request and on every later one alike.
#[must_use]
pub fn compile_pattern(pattern: &str) -> ::regex::Regex {
    let compiled = match ecma_pattern(pattern) {
        Cow::Borrowed(as_written) => build(as_written),
        // A pattern the rewrite made uncompilable (`(?-u)\s`: the ECMA class
        // holds characters a non-Unicode pattern cannot name) is compiled as
        // written.
        Cow::Owned(ecma) => build(&ecma).or_else(|_| build(pattern)),
    };
    compiled.unwrap_or_else(|error| {
        report_uncompilable(&format!(
            "`#[schema(pattern = {pattern:?})]` cannot be compiled, so every value of the field is rejected: {error}"
        ));
        build(NEVER_MATCHES).expect("an empty class intersection is a valid regex")
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::{compile_pattern, ecma_pattern};

    /// The Perl classes and word boundaries are respelled, in and out of a
    /// bracketed class; everything else is copied.
    #[rstest]
    #[case::none(r"^[a-z]+\.\p{Lu}$", r"^[a-z]+\.\p{Lu}$")]
    #[case::digit(r"^\d+$", r"^[0-9]+$")]
    #[case::not_digit(r"\D", r"[^0-9]")]
    #[case::word(r"\w\W", r"(?-i:[0-9A-Za-z_])(?-i:[^0-9A-Za-z_])")]
    #[case::in_class(r"[\d.\W]", r"[[0-9].[^0-9A-Za-z_]]")]
    #[case::negated_class(r"[^\w-]", r"[^[0-9A-Za-z_]-]")]
    #[case::boundaries(r"\bok\B", r"(?-u:\b)ok(?-u:\B)")]
    #[case::escaped_backslash(r"\\d\d", r"\\d[0-9]")]
    #[case::escaped_backslash_in_class(r"[\\d]\d", r"[\\d][0-9]")]
    #[case::other_assertions(r"\Aa\z", r"\Aa\z")]
    #[case::multibyte_around(r"é\dé", r"é[0-9]é")]
    #[case::does_not_parse(r"(\d", r"(\d")]
    fn ecma_pattern_respells_the_perl_classes(#[case] pattern: &str, #[case] ecma: &str) {
        assert_eq!(ecma_pattern(pattern), ecma);
    }

    #[test]
    fn ecma_space_is_spelled_with_escapes_only() {
        let ecma = ecma_pattern(r"\s\S");
        assert_eq!(ecma, format!("[{space}][^{space}]", space = super::SPACE));
        assert!(!ecma.contains(' '), "a literal space is ignored under (?x)");
    }

    /// What the compiled regex accepts is what an ECMA-262 engine accepts for
    /// the published `pattern`.
    #[rstest]
    #[case::ascii_digits(r"^\d+$", "0123456789", true)]
    #[case::arabic_indic_digit(r"^\d+$", "١٢", false)]
    #[case::fullwidth_digit(r"^\d$", "３", false)]
    #[case::not_digit_takes_unicode_digit(r"^\D$", "٣", true)]
    #[case::ascii_word(r"^\w+$", "aZ_09", true)]
    #[case::accented_word(r"^\w+$", "héllo", false)]
    #[case::not_word_takes_accent(r"^\W$", "é", true)]
    #[case::word_caseless_no_long_s(r"(?i)^\w$", "ſ", false)]
    #[case::word_caseless_no_kelvin(r"(?i)^\w$", "\u{212A}", false)]
    #[case::space_ascii(r"^\s+$", " \t\n\u{B}\u{C}\r", true)]
    #[case::space_nbsp(r"^\s$", "\u{A0}", true)]
    #[case::space_bom(r"^\s$", "\u{FEFF}", true)]
    #[case::space_line_separator(r"^\s$", "\u{2028}", true)]
    #[case::space_ideographic(r"^\s$", "\u{3000}", true)]
    #[case::space_en_quad(r"^\s$", "\u{2000}", true)]
    #[case::space_not_nel(r"^\s$", "\u{85}", false)]
    #[case::not_space_takes_nel(r"^\S$", "\u{85}", true)]
    #[case::not_space_rejects_bom(r"^\S$", "\u{FEFF}", false)]
    #[case::verbose_space(r"(?x) ^ \s $", " ", true)]
    #[case::class_digit(r"^[\d.]+$", "1.5", true)]
    #[case::class_unicode_digit(r"^[\d.]+$", "١.٥", false)]
    #[case::class_not_space(r"^[^\s]+$", "a\u{85}b", true)]
    #[case::ascii_boundary(r"\bok\b", "is ok here", true)]
    #[case::accent_is_no_word_char(r"\bok\b", "éok", true)]
    #[case::inside_a_word(r"\bok\b", "aok", false)]
    #[case::not_boundary(r"a\Bb", "ab", true)]
    #[case::unicode_property_kept(r"^\p{Greek}+$", "αβγ", true)]
    #[case::caseless_kept(r"(?i)^émile$", "ÉMILE", true)]
    fn compiled_pattern_matches_like_ecma_262(
        #[case] pattern: &str,
        #[case] text: &str,
        #[case] matches: bool,
    ) {
        assert_eq!(compile_pattern(pattern).is_match(text), matches);
    }

    /// `(?-u)\s` cannot hold the ECMA class: compiled as written (ASCII).
    #[test]
    fn non_unicode_space_is_compiled_as_written() {
        let regex = compile_pattern(r"(?-u)^\s$");
        assert!(regex.is_match(" "));
        assert!(!regex.is_match("\u{A0}"));
    }

    /// With ASCII classes a bounded word no longer nears the size limit
    /// (`\w{2000}` over Unicode `\w` is past 10 MiB).
    #[test]
    fn a_long_bounded_word_compiles() {
        let regex = compile_pattern(r"^\w{1,2000}$");
        assert!(regex.is_match(&"a".repeat(2000)));
        assert!(!regex.is_match(&"a".repeat(2001)));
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
