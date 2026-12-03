//! Items and `use`-like imports a [`super::ModuleScope`] reads from a module's
//! items: the name and visibility an item defines, its attributes, and the
//! import an `extern crate` item makes (R50-SM3-L1).

use std::collections::HashMap;

use super::ident_name;

/// The ident an item defines in its module's type / value namespace.
pub(super) fn item_ident(item: &syn::Item) -> Option<(&syn::Ident, &syn::Visibility)> {
    Some(match item {
        syn::Item::Struct(i) => (&i.ident, &i.vis),
        syn::Item::Enum(i) => (&i.ident, &i.vis),
        syn::Item::Union(i) => (&i.ident, &i.vis),
        syn::Item::Type(i) => (&i.ident, &i.vis),
        syn::Item::Trait(i) => (&i.ident, &i.vis),
        syn::Item::Fn(i) => (&i.sig.ident, &i.vis),
        syn::Item::Const(i) => (&i.ident, &i.vis),
        syn::Item::Static(i) => (&i.ident, &i.vis),
        syn::Item::Mod(i) => (&i.ident, &i.vis),
        _ => return None,
    })
}

/// The attributes of an item (empty for the kinds scopes ignore). An
/// `extern crate` item counts too: a `#[cfg]`-disabled alias must not shadow
/// an import of the same name (R51-SM3-01).
pub(super) fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Struct(i) => &i.attrs,
        syn::Item::Enum(i) => &i.attrs,
        syn::Item::Union(i) => &i.attrs,
        syn::Item::Type(i) => &i.attrs,
        syn::Item::Trait(i) => &i.attrs,
        syn::Item::Fn(i) => &i.attrs,
        syn::Item::Const(i) => &i.attrs,
        syn::Item::Static(i) => &i.attrs,
        syn::Item::Mod(i) => &i.attrs,
        syn::Item::Use(i) => &i.attrs,
        syn::Item::ExternCrate(i) => &i.attrs,
        _ => &[],
    }
}

/// The import an `extern crate` item gives its module (R50-SM3-L1):
/// `extern crate self as x;` names the crate root, and `extern crate name as x;`
/// names the external crate `name` as written, like `use name as x;` would. A
/// bare `extern crate name;` (or `as _`) adds no name a module needs to import.
pub(super) fn extern_crate_import(
    item: &syn::ItemExternCrate,
) -> HashMap<String, Vec<Vec<String>>> {
    let Some((_, alias)) = &item.rename else {
        return HashMap::new();
    };
    let alias = ident_name(alias);
    if alias == "_" {
        return HashMap::new();
    }
    let path = if ident_name(&item.ident) == "self" {
        vec!["crate".to_string()]
    } else {
        vec![ident_name(&item.ident)]
    };
    HashMap::from([(alias, vec![path])])
}
