//! The limits a `#[schema(pattern = "...")]` regex is compiled with.
//!
//! The derive macro compiles every pattern when it expands
//! (`vespera_macro::garde_emit`), and the generated validator compiles it again
//! on its first use (`vespera::__validation::compile_pattern`). Both read the
//! limits from here, so a pattern the macro accepts — and publishes in the
//! `OpenAPI` document — is one the runtime compiles: they cannot drift apart.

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
}
