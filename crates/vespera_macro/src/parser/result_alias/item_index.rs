//! Name indexes of the item lists an alias lookup reads over and over (sidecar
//! of `result_alias`).
//!
//! One lookup asks the same `src/` files the same questions many times: does
//! this module declare a struct / enum / union `X`, a `mod X`, a `type X`?
//! Each question scanned every item and compared its ident (`unraw() == X`:
//! under a real compiler two round trips through the proc-macro bridge per
//! item). The files [`super::parse_items`] parses are kept in the parse memo
//! for the whole [`super::with_parse_memo`] scope, so their item lists stay
//! where they are: each list gets a [`SliceNames`] the first time it is asked
//! about, keyed by its address, and every later question is a set lookup.
//!
//! Only lists of memo-held files are indexed ([`register`]): no other list is
//! known to outlive the question (a caller's own file may be dropped and its
//! address reused within the scope), so those are scanned as before. The index
//! ends with the memo scope.

use std::{
    cell::{OnceCell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

use crate::{
    collector::test_scope::attrs_test_only, parser::ident_text,
    schema_macro::module_scope::generated_name,
};

/// The names one item list declares (test-only items excluded, as every
/// question skips them).
#[derive(Default)]
pub(super) struct SliceNames {
    /// Non-test `struct` / `enum` / `union` names, and the DTOs `schema_type!`
    /// items write.
    pub(super) nominal: HashSet<String>,
    /// Non-test `mod` names (inline and file modules).
    pub(super) mods: HashSet<String>,
    /// Non-test `type` alias names.
    pub(super) aliases: HashSet<String>,
}

impl SliceNames {
    fn read(items: &[syn::Item]) -> Self {
        let mut names = Self::default();
        for item in items {
            let (set, ident, attrs) = match item {
                syn::Item::Struct(item) => (&mut names.nominal, &item.ident, &item.attrs),
                syn::Item::Enum(item) => (&mut names.nominal, &item.ident, &item.attrs),
                syn::Item::Union(item) => (&mut names.nominal, &item.ident, &item.attrs),
                syn::Item::Mod(item) => (&mut names.mods, &item.ident, &item.attrs),
                syn::Item::Type(item) => (&mut names.aliases, &item.ident, &item.attrs),
                syn::Item::Macro(written) if !attrs_test_only(&written.attrs) => {
                    names.nominal.extend(generated_name(item));
                    continue;
                }
                _ => continue,
            };
            if !attrs_test_only(attrs) {
                set.insert(ident_text(ident));
            }
        }
        names
    }
}

/// Item list (address and length) → its names, built on first use.
type Index = HashMap<(usize, usize), OnceCell<Rc<SliceNames>>>;

thread_local! {
    /// `Some` while a parse memo scope is open.
    static INDEX: RefCell<Option<Index>> = const { RefCell::new(None) };
}

/// The key of an item list: the address of its first item and its length (an
/// empty list is never indexed, there is nothing to ask). The length is part
/// of it: a prefix of a registered list starts at the same address and is
/// another list, declaring fewer names.
fn key(items: &[syn::Item]) -> (usize, usize) {
    (items.as_ptr() as usize, items.len())
}

/// Opens (`true`) or closes (`false`) the index with its parse memo scope.
pub(super) fn set_open(open: bool) {
    INDEX.with(|index| *index.borrow_mut() = open.then(HashMap::new));
}

/// Makes every item list of `file` (its top level and each inline module's)
/// indexable: the caller holds `file` until the index closes.
pub(super) fn register(file: &syn::File) {
    fn walk(items: &[syn::Item], index: &mut Index) {
        if items.is_empty() {
            return;
        }
        index.entry(key(items)).or_default();
        for item in items {
            if let syn::Item::Mod(syn::ItemMod {
                content: Some((_, inner)),
                ..
            }) = item
            {
                walk(inner, index);
            }
        }
    }
    INDEX.with(|index| {
        if let Some(index) = index.borrow_mut().as_mut() {
            walk(&file.items, index);
        }
    });
}

/// The [`SliceNames`] of `items` when it is a registered list; `None`
/// otherwise (the caller scans).
pub(super) fn names(items: &[syn::Item]) -> Option<Rc<SliceNames>> {
    INDEX.with(|index| {
        let index = index.borrow();
        let cell = index.as_ref()?.get(&key(items))?;
        Some(Rc::clone(
            cell.get_or_init(|| Rc::new(SliceNames::read(items))),
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only registered lists of an open index are served; an empty list is
    /// never registered, and closing drops everything.
    #[test]
    fn serves_registered_lists_while_open() {
        let file: syn::File = syn::parse_quote! {
            pub struct S; enum E { A } union U { a: u8 } mod m { pub type Inner = u8; }
            pub type T = u8; #[cfg(test)] struct Hidden; mod empty {}
        };
        let other: syn::File = syn::parse_quote!(
            struct S;
        );
        assert!(names(&file.items).is_none(), "closed");
        set_open(true);
        register(&file);
        let top = names(&file.items).expect("registered");
        assert_eq!(top.nominal.len(), 3);
        assert!(top.nominal.contains("S") && !top.nominal.contains("Hidden"));
        assert!(top.mods.contains("m") && top.mods.contains("empty"));
        assert!(top.aliases.contains("T"));
        let inner = file
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Mod(syn::ItemMod {
                    ident,
                    content: Some((_, inner)),
                    ..
                }) if ident == "m" => Some(inner),
                _ => None,
            })
            .expect("inline module");
        assert!(names(inner).expect("inline list").aliases.contains("Inner"));
        assert!(names(&other.items).is_none(), "unregistered");
        // A prefix of a registered list shares its address, not its names.
        assert!(
            names(&file.items[..1]).is_none(),
            "a prefix is another list"
        );
        set_open(false);
        assert!(names(&file.items).is_none(), "closed again");
        // Registering while closed is a no-op.
        register(&file);
        assert!(names(&file.items).is_none());
    }
}
