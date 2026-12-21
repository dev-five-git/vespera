//! The builder of a `#[schema(pattern = "...")]` regex (feature `pattern`):
//! the ECMA-262 respelling and the limits, in one function the derive macro
//! and the generated validator both call. See the parent module for the
//! dialect.

use std::{borrow::Cow, convert::Infallible};

use regex_syntax::ast::{
    self, AssertionKind, Ast, ClassPerl, ClassPerlKind, ClassSetItem, Span, Visitor,
};

use super::{DFA_SIZE_LIMIT, SIZE_LIMIT};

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

fn build_as_written(pattern: &str) -> Result<regex::Regex, regex::Error> {
    regex::RegexBuilder::new(pattern)
        .size_limit(SIZE_LIMIT)
        .dfa_size_limit(DFA_SIZE_LIMIT)
        .build()
}

/// Compile the regex of a `#[schema(pattern = "...")]` rule: `pattern` with
/// the ECMA-262 classes of [`ecma_pattern`], under [`SIZE_LIMIT`] and
/// [`DFA_SIZE_LIMIT`].
///
/// This is the single definition of "the pattern compiles": the derive macro
/// calls it when it expands (an `Err` is a compile error) and the generated
/// validator calls it on first use, so the two can only disagree when they are
/// built against different `regex` releases.
///
/// A pattern the respelling made uncompilable (`(?-u)\s`: the ECMA class
/// holds characters a non-Unicode pattern cannot name) is compiled as written.
///
/// # Errors
///
/// When `regex` cannot compile the pattern: invalid syntax, or a compiled
/// program over [`SIZE_LIMIT`].
pub fn build(pattern: &str) -> Result<regex::Regex, regex::Error> {
    match ecma_pattern(pattern) {
        Cow::Borrowed(as_written) => build_as_written(as_written),
        Cow::Owned(ecma) => build_as_written(&ecma).or_else(|_| build_as_written(pattern)),
    }
}

/// Patterns with whether [`build`] compiles them: the table the macro's
/// compile-time check and the runtime's `compile_pattern` are both tested
/// against, so each is pinned to this one function. Not API.
#[doc(hidden)]
pub const AGREEMENT_CASES: &[(&str, bool)] = &[
    (r"^[a-z]+$", true),
    (r"^\w+\s\d{2,4}\p{L}$", true),
    // ASCII `\w` (ECMA-262): far below the size limit.
    (r"^\w{1,2000}$", true),
    (r"^(?-u:\w){1,2000}$", true),
    // Compiled as written (the ECMA `\s` class needs Unicode).
    (r"(?-u)^\s$", true),
    (r"(?-u)^[\s.]+$", true),
    (r"^(?-u:\s\d)\w$", true),
    // Neither spelling compiles (a non-Unicode `\S` matches invalid UTF-8).
    (r"(?-u)^\S$", false),
    (r"(?i)^[\w-]+\b$", true),
    // Valid syntax, over the compiled-size limit.
    (r"^\p{L}{5000}$", false),
    (r"\p{L}{5000}", false),
    // Invalid syntax.
    ("(", false),
    (r"[a-", false),
];

#[cfg(test)]
mod tests_oracle;

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::{AGREEMENT_CASES, SPACE, build, ecma_pattern};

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
        assert_eq!(ecma, format!("[{SPACE}][^{SPACE}]"));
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
        assert_eq!(build(pattern).unwrap().is_match(text), matches);
    }

    /// `(?-u)\s` cannot hold the ECMA class: compiled as written (ASCII).
    #[test]
    fn non_unicode_space_is_compiled_as_written() {
        let regex = build(r"(?-u)^\s$").unwrap();
        assert!(regex.is_match(" "));
        assert!(!regex.is_match("\u{A0}"));
    }

    /// With ASCII classes a bounded word no longer nears the size limit
    /// (`\w{2000}` over Unicode `\w` is past 10 MiB).
    #[test]
    fn a_long_bounded_word_compiles() {
        let regex = build(r"^\w{1,2000}$").unwrap();
        assert!(regex.is_match(&"a".repeat(2000)));
        assert!(!regex.is_match(&"a".repeat(2001)));
    }

    /// The shared table is what it says.
    #[test]
    fn the_agreement_table_matches_build() {
        for &(pattern, compiles) in AGREEMENT_CASES {
            assert_eq!(build(pattern).is_ok(), compiles, "{pattern}");
        }
    }

    /// An over-limit pattern names the size limit.
    #[test]
    fn an_over_limit_pattern_reports_the_size_limit() {
        let error = build(r"^\p{L}{5000}$").unwrap_err().to_string();
        assert!(error.contains("size limit"), "{error}");
    }
}
