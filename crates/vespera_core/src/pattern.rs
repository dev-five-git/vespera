//! How a `#[schema(pattern = "...")]` regex is compiled: its limits and,
//! with the `pattern` feature, the ONE builder both compilations call.
//!
//! The derive macro compiles every pattern when it expands
//! (`vespera_macro::garde_emit`), and the generated validator compiles it again
//! on its first use (`vespera::__validation::compile_pattern`). Both read the
//! limits from here and call the same [`build`] (feature `pattern`), so a
//! pattern the macro accepts — and publishes in the `OpenAPI` document — is
//! one the runtime compiles, to the same regex: they cannot drift apart.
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
//! # Rejected constructs
//!
//! A construct that `regex` reads with a different meaning than ECMA-262 is
//! rejected, not compiled: [`ecma_incompatibility`] gives the reason, and
//! [`build`] fails with it. Rejected: `\x{..}` / `\U....`, `\a`, `\pL` without
//! braces, `\p{^..}`, `\A` / `\z`, `\b{..}` / `\<` / `\>`,
//! `(?P<..>)`, POSIX `[:alpha:]` classes, a class nested in a class,
//! `&&` / `--` / `~~` class operations, the `(?s)`, `(?U)`, `(?x)` and `(?R)`
//! flags, and multi-line `^` / `$` (`(?m)`, whose `regex` meaning stops at
//! `\n`).
//!
//! # Remaining differences
//!
//! Everything else keeps the `regex` crate's meaning:
//!
//! * `.` excludes only `\n` (ECMA-262 also excludes `\r`, U+2028, U+2029);
//! * a `]` written first in a bracketed class (`[]a]`, `[^]a]`) is a member of
//!   it; ECMA-262 ends the class there (write `[\]a]`);
//! * `(?i)` folds case by Unicode simple case folding, and under it a `\w`
//!   inside a bracketed class (`(?i)[\w-]`) also matches `ſ` (U+017F) and the
//!   Kelvin sign (U+212A), as it does in ECMA-262 only with the `u` flag;
//! * `\p{..}` is accepted with its `regex` names (ECMA-262 reads it only in
//!   `u` mode, where a script name needs `Script=`);
//! * `\u{..}` is accepted as the code point it names in both (ECMA-262 reads it
//!   so in `u` mode, the mode JSON Schema asks a `pattern` to be read in);
//! * look-around and back-references, which ECMA-262 has, are rejected at
//!   compile time by the macro;
//! * a pattern that turns Unicode off itself and still uses `\s`
//!   (`(?-u)\s`) is compiled as written (ASCII `\s`): the ECMA class holds
//!   characters such a pattern cannot name.

/// Cap on the compiled size of a pattern (`regex::RegexBuilder::size_limit`):
/// a pattern whose program is larger does not compile. This is `regex`'s own
/// default, spelled out so a change of that default cannot make the two
/// compilations disagree.
pub const SIZE_LIMIT: usize = 10 * (1 << 20);

/// Cap on the lazy-DFA cache of a pattern
/// (`regex::RegexBuilder::dfa_size_limit`).
///
/// vespera's own `regex` dependency leaves `perf-dfa` off, so no lazy DFA is
/// built at all; a user crate that turns it on would otherwise get `regex`'s
/// default (2 MiB, per regex, per thread that matches it). A pattern whose
/// minimum cache does not fit simply runs on the other engines.
pub const DFA_SIZE_LIMIT: usize = 256 * 1024;

#[cfg(feature = "pattern")]
mod ecma;
#[cfg(feature = "pattern")]
pub use ecma::{AGREEMENT_CASES, build, ecma_incompatibility, ecma_pattern};

/// Whether the error [`build`] returned is the compiled-size limit (rather
/// than a syntax fault, which `regex` reports as text).
#[cfg(feature = "pattern")]
#[must_use]
pub const fn is_size_limit(error: &regex::Error) -> bool {
    matches!(error, regex::Error::CompiledTooBig(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values are part of what a published pattern means: changing one
    /// changes which patterns compile.
    #[test]
    fn limits_are_pinned() {
        assert_eq!(SIZE_LIMIT, 10_485_760);
        assert_eq!(DFA_SIZE_LIMIT, 262_144);
    }

    /// An over-size program is the size limit; a syntax fault is not.
    #[cfg(feature = "pattern")]
    #[test]
    fn is_size_limit_tells_the_size_limit_from_a_syntax_fault() {
        let too_big = build(r"^\p{L}{5000}$").unwrap_err();
        assert!(is_size_limit(&too_big), "{too_big}");
        let syntax = build("(").unwrap_err();
        assert!(!is_size_limit(&syntax), "{syntax}");
    }
}
