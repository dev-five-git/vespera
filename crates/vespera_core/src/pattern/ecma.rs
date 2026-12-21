//! The builder of a `#[schema(pattern = "...")]` regex (feature `pattern`):
//! the ECMA-262 respelling and the limits, in one function the derive macro
//! and the generated validator both call. See the parent module for the
//! dialect.

use std::{borrow::Cow, convert::Infallible};

use regex_syntax::ast::{
    self, AssertionKind, Ast, ClassPerl, ClassPerlKind, ClassSetItem, ClassUnicode,
    ClassUnicodeKind, Flag, FlagsItemKind, GroupKind, HexLiteralKind, LiteralKind, Span,
    SpecialLiteralKind, Visitor,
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
    parse(pattern).map_or(Cow::Borrowed(pattern), |parsed| respell(pattern, &parsed))
}

/// The first construct of `pattern` that `regex` reads with a different
/// meaning than ECMA-262 does, as a reason (`None` when there is none, or the
/// pattern does not parse: its syntax error is then what matters).
///
/// [`build`] rejects such a pattern, so the derive macro (which compiles it at
/// expansion) and the runtime validator refuse it with this reason. Rejected:
/// the `regex`-only spellings `\x{..}` / `\U....`, `\a`, `\pL`
/// (no braces), `\p{^..}`, `\A` / `\z`, `\b{..}` / `\<` / `\>`, `(?P<..>)`,
/// POSIX `[:alpha:]` classes, nested classes and class set operations
/// (`&&`, `--`, `~~`), the `(?s)` / `(?U)` / `(?x)` / `(?R)` flags, and
/// multi-line `^` / `$` (`(?m)`). Accepted with the same meaning in both: `\-`
/// and the other identity escapes, `(?i)` (Unicode case folding is the one
/// documented difference), `(?-u)`, `(?-s)`, `\p{..}` and `\u{..}` (ECMA-262 `u`
/// mode, which a JSON Schema `pattern` is read in), `\v`, `\xHH` and `\uHHHH`.
#[must_use]
pub fn ecma_incompatibility(pattern: &str) -> Option<&'static str> {
    incompatibility(pattern, &parse(pattern)?)
}

fn parse(pattern: &str) -> Option<Ast> {
    ast::parse::Parser::new().parse(pattern).ok()
}

fn incompatibility(pattern: &str, parsed: &Ast) -> Option<&'static str> {
    ast::visit(parsed, Incompatible::new(pattern)).err()
}

fn respell<'p>(pattern: &'p str, parsed: &Ast) -> Cow<'p, str> {
    let Ok(mut rewrites) = ast::visit(parsed, Rewrites::default());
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

/// Finds the first construct [`ecma_incompatibility`] rejects: `Err` carries
/// the reason, which stops the walk.
struct Incompatible<'p> {
    pattern: &'p str,
    /// Whether `(?m)` is on at the node being visited. The AST keeps `^` and
    /// `$` as `StartLine` / `EndLine` whatever the flag (it is applied when the
    /// pattern is translated), so the scope is tracked here.
    multi_line: bool,
    /// The `multi_line` of each enclosing group, restored when it ends.
    saved: Vec<bool>,
}

impl<'p> Incompatible<'p> {
    fn new(pattern: &'p str) -> Self {
        Self {
            pattern,
            multi_line: false,
            saved: Vec::new(),
        }
    }

    /// The source text of `span` (empty if the span is not on the pattern).
    fn source(&self, span: &Span) -> &str {
        self.pattern
            .get(span.start.offset..span.end.offset)
            .unwrap_or("")
    }

    /// Applies the `m` flag of `flags` (`(?m)`, `(?-m)`) to the scope.
    fn apply_multi_line(&mut self, flags: &ast::Flags) {
        let mut negated = false;
        for item in &flags.items {
            match item.kind {
                FlagsItemKind::Negation => negated = true,
                FlagsItemKind::Flag(Flag::MultiLine) => self.multi_line = !negated,
                FlagsItemKind::Flag(_) => {}
            }
        }
    }

    fn assertion_reason(&self, assertion: &ast::Assertion) -> Option<&'static str> {
        match assertion.kind {
            AssertionKind::StartLine | AssertionKind::EndLine if self.multi_line => Some(
                "`(?m)` `^` and `$` match at `\\n` only in `regex`, but also at `\\r`, U+2028 \
                 and U+2029 in ECMA-262",
            ),
            AssertionKind::StartText | AssertionKind::EndText
                if self.source(&assertion.span).starts_with('\\') =>
            {
                Some(
                    "`\\A` and `\\z` are `regex` anchors; ECMA-262 reads `\\A` as the letter `A` \
                     and has no `\\z`",
                )
            }
            AssertionKind::WordBoundaryStart
            | AssertionKind::WordBoundaryEnd
            | AssertionKind::WordBoundaryStartAngle
            | AssertionKind::WordBoundaryEndAngle
            | AssertionKind::WordBoundaryStartHalf
            | AssertionKind::WordBoundaryEndHalf => Some(
                "`\\b{start}`, `\\<`, `\\>` and the other `\\b{..}` boundaries are `regex` syntax; \
                 ECMA-262 has `\\b` and `\\B` only",
            ),
            _ => None,
        }
    }

    fn unicode_reason(&self, class: &ClassUnicode) -> Option<&'static str> {
        if matches!(class.kind, ClassUnicodeKind::OneLetter(_)) {
            Some("`\\pL` without braces is `regex` syntax; ECMA-262 needs `\\p{L}`")
        } else if self.source(&class.span).contains("{^") {
            Some("`\\p{^..}` negates in `regex` only; ECMA-262 spells the negation `\\P{..}`")
        } else {
            None
        }
    }
}

/// The reason a literal escape is read differently by `regex` than by
/// ECMA-262 (`None` for the escapes both read alike).
fn literal_reason(literal: &ast::Literal) -> Option<&'static str> {
    match literal.kind {
        // `\u{..}` is a code point in both: ECMA-262 reads it so in `u` mode, the
        // mode a JSON Schema `pattern` is meant in (and the only spelling of a
        // code point past U+FFFF there), as it reads `\p{..}`.
        LiteralKind::HexBrace(HexLiteralKind::UnicodeShort) => None,
        LiteralKind::HexBrace(HexLiteralKind::X) => Some(
            "`\\x{..}` is a code point in `regex`, but an identity escape followed by a \
             quantifier in ECMA-262 (write `\\u{..}`)",
        ),
        LiteralKind::HexBrace(HexLiteralKind::UnicodeLong)
        | LiteralKind::HexFixed(HexLiteralKind::UnicodeLong) => {
            Some("`\\UHHHHHHHH` is a code point in `regex`; ECMA-262 has no `\\U` escape")
        }
        LiteralKind::Special(SpecialLiteralKind::Bell) => {
            Some("`\\a` is the bell character in `regex`, but the letter `a` in ECMA-262")
        }
        // `\v` is the vertical tab in both (ECMA-262's ControlEscape `f n r t v`).
        _ => None,
    }
}

/// The flags of a `(?..)` group or a standalone `(?..)`, positive ones only
/// (a negated flag, `(?-s)`, means what it means in ECMA-262).
fn flags_reason(flags: &ast::Flags) -> Option<&'static str> {
    let mut negated = false;
    for item in &flags.items {
        match item.kind {
            FlagsItemKind::Negation => negated = true,
            FlagsItemKind::Flag(_) if negated => {}
            FlagsItemKind::Flag(Flag::DotMatchesNewLine) => {
                return Some(
                    "`(?s)` makes `.` match `\\n`; in ECMA-262 `.` never matches a line terminator",
                );
            }
            FlagsItemKind::Flag(Flag::SwapGreed) => {
                return Some("`(?U)` swaps greedy and lazy quantifiers; ECMA-262 has no such flag");
            }
            FlagsItemKind::Flag(Flag::IgnoreWhitespace) => {
                return Some(
                    "`(?x)` ignores whitespace; ECMA-262 has no verbose mode, a space is a literal",
                );
            }
            FlagsItemKind::Flag(Flag::CRLF) => {
                return Some("`(?R)` is the `regex` CRLF line mode; ECMA-262 has no such flag");
            }
            // `(?i)` (documented: Unicode case folding), `(?u)`, and `(?m)`
            // (its anchors are rejected where they occur).
            FlagsItemKind::Flag(_) => {}
        }
    }
    None
}

impl Visitor for Incompatible<'_> {
    type Output = ();
    type Err = &'static str;

    fn finish(self) -> Result<(), &'static str> {
        Ok(())
    }

    fn visit_pre(&mut self, ast: &Ast) -> Result<(), &'static str> {
        let reason = match ast {
            Ast::Literal(literal) => literal_reason(literal),
            Ast::Assertion(assertion) => self.assertion_reason(assertion),
            Ast::ClassUnicode(class) => self.unicode_reason(class),
            Ast::Group(group) => {
                self.saved.push(self.multi_line);
                match &group.kind {
                    GroupKind::CaptureName {
                        starts_with_p: true,
                        ..
                    } => Some(
                        "`(?P<name>..)` is `regex` syntax; ECMA-262 names a group `(?<name>..)`",
                    ),
                    GroupKind::NonCapturing(flags) => {
                        self.apply_multi_line(flags);
                        flags_reason(flags)
                    }
                    GroupKind::CaptureIndex(_) | GroupKind::CaptureName { .. } => None,
                }
            }
            Ast::Flags(set) => {
                self.apply_multi_line(&set.flags);
                flags_reason(&set.flags)
            }
            _ => None,
        };
        reason.map_or(Ok(()), Err)
    }

    fn visit_post(&mut self, ast: &Ast) -> Result<(), &'static str> {
        if let Ast::Group(_) = ast {
            // `saved` was pushed by the matching `visit_pre`.
            self.multi_line = self.saved.pop().unwrap_or(false);
        }
        Ok(())
    }

    fn visit_class_set_item_pre(&mut self, item: &ClassSetItem) -> Result<(), &'static str> {
        let reason = match item {
            ClassSetItem::Literal(literal) => literal_reason(literal),
            ClassSetItem::Range(range) => {
                literal_reason(&range.start).or_else(|| literal_reason(&range.end))
            }
            ClassSetItem::Ascii(_) => Some(
                "`[:alpha:]` POSIX classes are `regex` syntax; ECMA-262 reads `[[:alpha:]]` as \
                 the class `[:alph` followed by a literal `]`",
            ),
            ClassSetItem::Unicode(class) => self.unicode_reason(class),
            ClassSetItem::Bracketed(_) => Some(
                "a class nested in a class is `regex` syntax; ECMA-262 ends the class at the first `]`",
            ),
            _ => None,
        };
        reason.map_or(Ok(()), Err)
    }

    fn visit_class_set_binary_op_pre(
        &mut self,
        _: &ast::ClassSetBinaryOp,
    ) -> Result<(), &'static str> {
        Err(
            "`&&`, `--` and `~~` class operations are `regex` syntax; ECMA-262 reads those characters literally",
        )
    }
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
    // One parse serves the check and the respelling.
    let Some(parsed) = parse(pattern) else {
        // Not a pattern `regex` parses: compiling it as written reports why.
        return build_as_written(pattern);
    };
    if let Some(reason) = incompatibility(pattern, &parsed) {
        return Err(regex::Error::Syntax(format!(
            "not an ECMA-262 pattern: {reason}"
        )));
    }
    match respell(pattern, &parsed) {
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
    // Same meaning in both dialects: identity escapes, `\x`/`\u` with fixed
    // digits, `\p{..}`, negated `(?-s)`, `(?m)` without anchors.
    (r"^\-\x41\u0041\p{L}$", true),
    (r"(?-s)(?m)a.", true),
    // Rejected: the `regex` meaning differs from ECMA-262 (see
    // `ecma_incompatibility`).
    (r"^[[:alpha:]]+$", false),
    (r"^\x{41}$", false),
    (r"^\u{41}$", true),
    (r"^[\u{1F300}-\u{1FAFF}]+$", true),
    (r"^\U{41}$", false),
    (r"^\U00000041$", false),
    (r"^\a$", false),
    (r"^\v$", true),
    (r"^\pL$", false),
    (r"^\p{^L}$", false),
    (r"(?m)^a$", false),
    (r"^\Aa\z$", false),
    (r"\b{start}a", false),
    (r"\<a\>", false),
    (r"(?P<n>a)", false),
    (r"(?s)a.", false),
    (r"(?U)a+", false),
    (r"(?x) a", false),
    (r"[a&&b]", false),
    (r"[a[b]]", false),
    // Valid syntax, over the compiled-size limit.
    (r"^\p{L}{5000}$", false),
    (r"\p{L}{5000}", false),
    // Invalid syntax.
    ("(", false),
    (r"[a-", false),
];

#[cfg(test)]
mod tests_corpus;
#[cfg(test)]
mod tests_oracle;

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::{AGREEMENT_CASES, SPACE, build, ecma_incompatibility, ecma_pattern};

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
    #[case::class_digit(r"^[\d.]+$", "1.5", true)]
    #[case::class_unicode_digit(r"^[\d.]+$", "١.٥", false)]
    #[case::class_not_space(r"^[^\s]+$", "a\u{85}b", true)]
    #[case::ascii_boundary(r"\bok\b", "is ok here", true)]
    #[case::accent_is_no_word_char(r"\bok\b", "éok", true)]
    #[case::inside_a_word(r"\bok\b", "aok", false)]
    #[case::not_boundary(r"a\Bb", "ab", true)]
    #[case::unicode_property_kept(r"^\p{Greek}+$", "αβγ", true)]
    #[case::caseless_kept(r"(?i)^émile$", "ÉMILE", true)]
    #[case::vertical_tab_escape_agrees(r"^\v$", "\u{B}", true)]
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

    /// Each rejected construct is rejected with its own reason, and `build`
    /// reports that reason too (so the macro's message names the construct).
    #[rstest]
    #[case::posix_class(r"[[:alpha:]]", "POSIX")]
    #[case::hex_brace(r"\x{41}", r"`\x{..}`")]
    #[case::unicode_long_brace(r"\U{41}", r"`\UHHHHHHHH`")]
    #[case::unicode_long(r"\U00000041", r"`\UHHHHHHHH`")]
    #[case::bell(r"\a", "bell")]
    #[case::one_letter_property(r"\pL", r"`\pL`")]
    #[case::caret_property(r"\p{^L}", r"`\p{^..}`")]
    #[case::multi_line_start(r"(?m)^a", "`(?m)`")]
    #[case::multi_line_end(r"(?m)a$", "`(?m)`")]
    #[case::multi_line_inside_group(r"(?:(?m)^a)", "`(?m)`")]
    #[case::text_start(r"\Aa", r"`\A`")]
    #[case::text_end(r"a\z", r"`\z`")]
    #[case::boundary_brace(r"\b{start}", r"`\b{start}`")]
    #[case::boundary_angle(r"\<a", r"`\<`")]
    #[case::named_group_p(r"(?P<n>a)", r"`(?P<name>..)`")]
    #[case::dot_all(r"(?s).", r"`(?s)`")]
    #[case::swap_greed(r"(?U)a+", r"`(?U)`")]
    #[case::verbose(r"(?x)a b", r"`(?x)`")]
    #[case::crlf(r"(?R)^a", r"`(?R)`")]
    #[case::class_intersection(r"[a&&b]", r"`&&`")]
    #[case::nested_class(r"[a[b]]", "nested")]
    #[case::range_endpoint(r"[\x{41}-Z]", r"`\x{..}`")]
    #[case::class_bell(r"[\a]", "bell")]
    #[case::class_one_letter(r"[\pL]", r"`\pL`")]
    fn incompatible_constructs_are_rejected(#[case] pattern: &str, #[case] reason: &str) {
        let found = ecma_incompatibility(pattern).unwrap_or_default();
        assert!(!found.is_empty(), "{pattern} was not rejected");
        assert!(found.contains(reason), "{pattern}: {found}");
        let error = build(pattern).unwrap_err().to_string();
        assert!(error.contains(found), "{error}");
    }

    /// Constructs `regex` and ECMA-262 read alike are not rejected.
    #[rstest]
    #[case::identity_escape(r"^\-\.\~$")]
    #[case::hex_and_unicode(r"^\x41\u0041$")]
    #[case::unicode_brace(r"^\u{41}[\u{1F300}-\u{1FAFF}]$")]
    #[case::vertical_tab(r"[^ \t\n\r\f\v]")]
    #[case::braced_property(r"^\p{L}\P{Lu}$")]
    #[case::caseless(r"(?i)^émile$")]
    #[case::unicode_off(r"(?-u)^\w$")]
    #[case::multi_line_without_anchor(r"(?m)a")]
    // `(?m)` ends with its group, and `(?-m)` turns it off again.
    #[case::multi_line_scoped_to_group(r"(?m:a)^b$")]
    #[case::multi_line_group_ended(r"(?:(?m)a)^b$")]
    #[case::multi_line_switched_off(r"(?m)(?-m)^a$")]
    #[case::dot_not_dotall(r"(?-s)a.")]
    #[case::not_swap_greed(r"(?-U)a+?")]
    #[case::plain_capture(r"(a)b")]
    #[case::named_capture(r"(?<n>a)b")]
    #[case::pattern_that_does_not_parse(r"(")]
    fn compatible_constructs_are_not_rejected(#[case] pattern: &str) {
        assert_eq!(ecma_incompatibility(pattern), None, "{pattern}");
    }

    /// An over-limit pattern names the size limit.
    #[test]
    fn an_over_limit_pattern_reports_the_size_limit() {
        let error = build(r"^\p{L}{5000}$").unwrap_err().to_string();
        assert!(error.contains("size limit"), "{error}");
    }
}
