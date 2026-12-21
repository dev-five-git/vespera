//! Line-accurate plain data of one file, from ONE fallback parse per content
//! version.
//!
//! Several readers need what only a parse with proc-macro2's fallback forced
//! reports (inside the compiler every token of re-parsed text carries the call
//! site's span): the inline `mod` chains and `mod` index of a file
//! (`module_scope`), its functions for `#[cron]` / `#[route]` placement
//! (`cron_impl`) and its test-gated items (`collector::test_scope`). Each kept
//! its own derived value, so a route file was parsed once per reader. A
//! request for any of them now builds every [`FACETS`] entry from one parse
//! and keeps them together (`super::derived`): the extra walks are cheap next
//! to the parse they share. Every facet is a pure function of the parsed
//! file, so it is the value its reader built from its own parse before.

use std::any::{Any, TypeId};
use std::path::Path;
use std::rc::Rc;

/// Builds one facet from a parsed file.
type Build = fn(&syn::File) -> Rc<dyn Any>;

/// Every facet: its type and builder.
const FACETS: [(fn() -> TypeId, Build); 3] = [
    (
        TypeId::of::<crate::schema_macro::module_scope::FileLines>,
        |file| Rc::new(crate::schema_macro::module_scope::FileLines::of(file)),
    ),
    (TypeId::of::<crate::cron_impl::FnIndex>, |file| {
        Rc::new(crate::cron_impl::FnIndex::of(file))
    }),
    (
        TypeId::of::<crate::collector::test_scope::GatedItems>,
        |file| Rc::new(crate::collector::test_scope::GatedItems::of(file)),
    ),
];

/// The facets of one content version (`None`: it does not parse).
struct Facets(Option<Vec<Rc<dyn Any>>>);

/// The facet `T` of the file at `path`: `None` when it cannot be read or does
/// not parse (or `T` is no facet).
pub fn facet<T: 'static>(path: &Path) -> Option<Rc<T>> {
    let facets = super::derived(path, |content| {
        Facets(super::with_fallback_parse(content, |file| {
            FACETS.iter().map(|(_, build)| build(file)).collect()
        }))
    })?;
    let facets = facets.0.as_ref()?;
    let index = FACETS
        .iter()
        .position(|(type_id, _)| type_id() == TypeId::of::<T>())?;
    Rc::clone(&facets[index]).downcast::<T>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One parse serves every facet; an unparsable file has none; an unknown
    /// type is no facet; an unreadable file is `None`.
    #[test]
    fn one_parse_serves_every_facet() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("a.rs");
        std::fs::write(&file, "mod a { pub struct S; }\n#[test] fn t() {}\n").unwrap();
        super::super::bump_epoch();
        let before = super::super::derived::derived_computes();
        assert!(facet::<crate::cron_impl::FnIndex>(&file).is_some());
        assert!(facet::<crate::collector::test_scope::GatedItems>(&file).is_some());
        assert!(facet::<crate::schema_macro::module_scope::FileLines>(&file).is_some());
        assert_eq!(
            super::super::derived::derived_computes() - before,
            1,
            "one parse"
        );
        assert!(facet::<String>(&file).is_none(), "no such facet");

        let bad = temp.path().join("bad.rs");
        std::fs::write(&bad, "mod {").unwrap();
        assert!(facet::<crate::cron_impl::FnIndex>(&bad).is_none());
        assert!(facet::<crate::cron_impl::FnIndex>(&temp.path().join("gone.rs")).is_none());
    }
}
