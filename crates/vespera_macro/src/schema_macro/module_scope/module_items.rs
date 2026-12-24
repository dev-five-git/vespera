//! Items and `use`-like imports a [`super::ModuleScope`] reads from a module's
//! items: the name and visibility an item defines, its attributes, and the
//! import an `extern crate` item makes (R50-SM3-L1).

use std::collections::HashMap;

use proc_macro2::TokenTree;

use super::super::inline_types::inline_type_prefix;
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
        syn::Item::Macro(i) => &i.attrs,
        _ => &[],
    }
}

/// The `pub struct Dto` a `schema_type!(Dto from ..)` item writes into its
/// module, and the prefix of its inline relation types (`Dto_<Field>`, or
/// `Name_<Field>` with `name = "Name"`). No file shows them, so a field type, a
/// `schema_type!` source or a type of the document naming one found nothing in
/// the module: the name was taken for one of its external glob import (`use
/// sea_orm::*;` gave `sea_orm::Dto`, E0425), or for another module's `Dto`.
pub(super) fn generated_dto(item: &syn::Item) -> Option<(String, String)> {
    let syn::Item::Macro(syn::ItemMacro { mac, .. }) = item else {
        return None;
    };
    if mac.path.segments.last()?.ident != "schema_type" {
        return None;
    }
    let tokens: Vec<TokenTree> = mac.tokens.clone().into_iter().collect();
    let Some(TokenTree::Ident(dto)) = tokens.first() else {
        return None;
    };
    let dto = ident_name(dto);
    let named = tokens.windows(3).find_map(|argument| match argument {
        [
            TokenTree::Ident(key),
            TokenTree::Punct(_),
            TokenTree::Literal(name),
        ] if key == "name" => syn::parse_str::<syn::LitStr>(&name.to_string()).ok(),
        _ => None,
    });
    let owner = named.map_or_else(|| dto.clone(), |name| name.value());
    Some((dto, inline_type_prefix(&owner)))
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
