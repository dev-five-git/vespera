//! What the unit tests of `request_view` share. A sidecar of it.

use super::*;

/// `ViewSource`s over `items`, without component names or scoped keys.
pub(super) fn sources_of(items: &[syn::Item]) -> Vec<ViewSource<'_>> {
    items
        .iter()
        .map(|item| ViewSource {
            name: "",
            rust_ident: None,
            scoped_keys: Vec::new(),
            item,
        })
        .collect()
}

/// The [`FlatKinds`] of `sources`, their facts read as `compute_input_names`
/// reads them.
pub(super) fn flat_kinds(sources: &[ViewSource<'_>]) -> FlatKinds {
    let facts: Vec<_> = sources
        .iter()
        .map(|source| ItemFacts::of(source.item))
        .collect();
    FlatKinds::of(sources, &facts)
}

/// The [`FlatKind`] of each of `items` that has one, by Rust ident (the test
/// items declare distinct idents).
pub(super) fn kinds_by_ident(items: &[syn::Item]) -> BTreeMap<String, FlatKind> {
    items
        .iter()
        .zip(&flat_kinds(&sources_of(items)).kinds)
        .filter_map(|(item, kind)| Some((item_ident(item)?, (*kind)?)))
        .collect()
}

/// [`directly_differs`] of an item (never for one that reads no keys).
pub(super) fn item_differs(item: &syn::Item, flat: &FlatKinds) -> bool {
    ItemFacts::of(item).is_some_and(|facts| directly_differs(&facts, flat))
}

/// [`referenced_idents`] of an item (none for one that reads no keys).
pub(super) fn item_idents(item: &syn::Item, known: &BTreeSet<String>) -> BTreeSet<String> {
    ItemFacts::of(item).map_or_else(BTreeSet::new, |facts| referenced_idents(&facts, known))
}
