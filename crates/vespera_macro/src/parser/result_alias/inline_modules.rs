//! The inline `mod` path a return-type alias lookup descends through (sidecar
//! of `result_alias`): `#[cfg(test)]` twins of a module are never that module.

use syn::ext::IdentExt;

use crate::collector::test_scope::attrs_test_only;

/// The items of the inline module at `path` below `items`.
pub(super) fn module_items<'a>(items: &'a [syn::Item], path: &[String]) -> Option<&'a [syn::Item]> {
    let Some((first, rest)) = path.split_first() else {
        return Some(items);
    };
    items.iter().find_map(|item| match item {
        syn::Item::Mod(syn::ItemMod {
            attrs,
            ident,
            content: Some((_, inner)),
            ..
        }) if ident.unraw() == first && !attrs_test_only(attrs) => module_items(inner, rest),
        _ => None,
    })
}
