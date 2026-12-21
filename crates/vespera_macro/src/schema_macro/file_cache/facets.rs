//! Line-accurate plain data of one file, from one fallback parse per content
//! version and reader kind.
//!
//! Several readers need what only a parse with proc-macro2's fallback forced
//! reports (inside the compiler every token of re-parsed text carries the call
//! site's span): the inline `mod` chains and `mod` index of a file
//! (`module_scope`), its functions for `#[cron]` / `#[route]` placement
//! (`cron_impl`) and its test-gated items (`collector::test_scope`). Each facet
//! is a pure function of the parsed file, kept as its own [`super::derived`]
//! value: a request builds only the facet it asks for, and retains only that
//! one (the parse itself is the cost, so a reader of a second facet of the same
//! file parses it again).

use std::path::Path;
use std::rc::Rc;

/// A facet of a parsed file: how one reader's data is built from the parse.
pub trait Build: Sized + 'static {
    fn build(file: &syn::File) -> Self;
}

impl Build for crate::schema_macro::module_scope::FileLines {
    fn build(file: &syn::File) -> Self {
        Self::of(file)
    }
}

impl Build for crate::cron_impl::FnIndex {
    fn build(file: &syn::File) -> Self {
        Self::of(file)
    }
}

impl Build for crate::collector::test_scope::GatedItems {
    fn build(file: &syn::File) -> Self {
        Self::of(file)
    }
}

/// One facet's value for one content version (`None`: it does not parse).
struct Single<T>(Option<Rc<T>>);

/// The facet `T` of the file at `path`: `None` when it cannot be read or does
/// not parse.
pub fn facet<T: Build>(path: &Path) -> Option<Rc<T>> {
    let single = super::derived(path, |content| {
        Single(super::with_fallback_parse(content, T::build).map(Rc::new))
    })?;
    single.0.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A facet is built from one parse of its own; an unparsable file has
    /// none; an unreadable file is `None`; a second facet is a second parse.
    #[test]
    fn each_facet_is_built_from_its_own_parse() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("a.rs");
        std::fs::write(&file, "mod a { pub struct S; }\n#[test] fn t() {}\n").unwrap();
        super::super::bump_epoch();
        let before = super::super::derived::derived_computes();
        assert!(facet::<crate::cron_impl::FnIndex>(&file).is_some());
        assert_eq!(
            super::super::derived::derived_computes() - before,
            1,
            "only the requested facet is built"
        );
        assert!(facet::<crate::cron_impl::FnIndex>(&file).is_some());
        assert_eq!(
            super::super::derived::derived_computes() - before,
            1,
            "cached"
        );
        assert!(facet::<crate::collector::test_scope::GatedItems>(&file).is_some());
        assert!(facet::<crate::schema_macro::module_scope::FileLines>(&file).is_some());
        assert_eq!(super::super::derived::derived_computes() - before, 3);

        let bad = temp.path().join("bad.rs");
        std::fs::write(&bad, "mod {").unwrap();
        assert!(facet::<crate::cron_impl::FnIndex>(&bad).is_none());
        assert!(facet::<crate::cron_impl::FnIndex>(&temp.path().join("gone.rs")).is_none());
    }
}
