//! Line-accurate plain data of one file, from ONE fallback parse per content
//! version.
//!
//! Several readers need what only a parse with proc-macro2's fallback forced
//! reports (inside the compiler every token of re-parsed text carries the call
//! site's span): the inline `mod` chains and `mod` index of a file
//! (`module_scope`), its functions for `#[cron]` / `#[route]` placement
//! (`cron_impl`), its test-gated items (`collector::test_scope`) and the
//! handler names several of its modules declare (`route_impl`). A request for
//! any of them builds every facet from one parse and keeps them together
//! (`super::derived`): the parse is the cost (10 to 20 ms for a 60 KiB route
//! file in a debug build, the profile proc macros run in), the walks over the
//! parsed file are cheap next to it. A route file is asked for two to four of
//! them in one compilation (`#[derive(Schema)]`, `#[route]`, `vespera!`), so
//! one value per facet, each with a parse of its own, cost a 500-route crate
//! twenty more parses and a third of its expansion time.
//!
//! Every facet is a pure function of the parsed file, so it is the value its
//! reader would build from a parse of its own.

use std::path::Path;
use std::rc::Rc;

use crate::collector::test_scope::GatedItems;
use crate::cron_impl::FnIndex;
use crate::route_impl::AmbiguousHandlers;
use crate::schema_macro::module_scope::FileLines;

/// Every facet of one parsed file.
pub struct Facets {
    lines: Rc<FileLines>,
    fns: Rc<FnIndex>,
    gated: Rc<GatedItems>,
    handlers: Rc<AmbiguousHandlers>,
}

impl Facets {
    fn of(file: &syn::File) -> Self {
        Self {
            lines: Rc::new(FileLines::of(file)),
            fns: Rc::new(FnIndex::of(file)),
            gated: Rc::new(GatedItems::of(file)),
            handlers: Rc::new(AmbiguousHandlers::of(file)),
        }
    }
}

/// A facet: where it is kept among the [`Facets`] of its file.
pub trait Facet: Sized + 'static {
    fn of(facets: &Facets) -> &Rc<Self>;
}

impl Facet for FileLines {
    fn of(facets: &Facets) -> &Rc<Self> {
        &facets.lines
    }
}

impl Facet for FnIndex {
    fn of(facets: &Facets) -> &Rc<Self> {
        &facets.fns
    }
}

impl Facet for GatedItems {
    fn of(facets: &Facets) -> &Rc<Self> {
        &facets.gated
    }
}

impl Facet for AmbiguousHandlers {
    fn of(facets: &Facets) -> &Rc<Self> {
        &facets.handlers
    }
}

/// The facets of one content version (`None`: it does not parse).
struct Parsed(Option<Facets>);

/// The facet `T` of the file at `path`: `None` when it cannot be read or does
/// not parse.
pub fn facet<T: Facet>(path: &Path) -> Option<Rc<T>> {
    let parsed = super::derived(path, |content| {
        Parsed(super::with_fallback_parse(content, Facets::of))
    })?;
    parsed.0.as_ref().map(|facets| Rc::clone(T::of(facets)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One parse serves every facet; an unparsable file has none; an
    /// unreadable file is `None`.
    #[test]
    fn one_parse_serves_every_facet() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("a.rs");
        std::fs::write(&file, "mod a { pub struct S; }\n#[test] fn t() {}\n").unwrap();
        super::super::bump_epoch();
        let before = super::super::derived::derived_computes();
        assert!(facet::<FnIndex>(&file).is_some());
        assert!(facet::<GatedItems>(&file).is_some());
        assert!(facet::<FileLines>(&file).is_some());
        assert!(facet::<AmbiguousHandlers>(&file).is_some());
        assert_eq!(
            super::super::derived::derived_computes() - before,
            1,
            "one parse"
        );

        let bad = temp.path().join("bad.rs");
        std::fs::write(&bad, "mod {").unwrap();
        assert!(facet::<FnIndex>(&bad).is_none());
        assert!(facet::<FnIndex>(&temp.path().join("gone.rs")).is_none());
    }
}
