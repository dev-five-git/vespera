//! Counting the declarations of a name in a parsed file: what tells an item
//! that moved from two same-named items (`is_same_item_moved`), and a stored
//! entry whose item left its file (`stale`).

use super::macro_items::{generator_names, macro_counts};
use crate::schema_macro::cfg_eval::{compiled_out, expr_compiled_out};
use crate::tree_walk::{Node, Reader, walk};

/// Whether a `#[cfg]` known to be false stands on `node`, which hides all that is
/// written in it.
///
/// - The items whose bodies can declare more items (S20-0-2, round 20), and the
///   associated ones of an impl / trait block (R21-SM0-1, round 21): a method or an
///   associated const hides what its body declares, like a free fn does.
/// - A `let`: its initialiser is read as an expression (R79-SMI-L1).
/// - A `match` arm and a struct-literal field, which hold their `#[cfg]` themselves
///   (R91-SMB0-L1).
/// - A non-macro expression statement (`#[cfg(any())] { struct X; }`, an `if` / `match` /
///   loop), which holds it on the expression (R80-SMB0-L1).
pub(super) fn hidden(node: Node<'_>) -> bool {
    let (Node::Item(
        syn::Item::Mod(syn::ItemMod { attrs, .. })
        | syn::Item::Fn(syn::ItemFn { attrs, .. })
        | syn::Item::Impl(syn::ItemImpl { attrs, .. })
        | syn::Item::Trait(syn::ItemTrait { attrs, .. })
        | syn::Item::Const(syn::ItemConst { attrs, .. })
        | syn::Item::Static(syn::ItemStatic { attrs, .. })
        | syn::Item::Macro(syn::ItemMacro { attrs, .. }),
    )
    | Node::ImplItem(
        syn::ImplItem::Fn(syn::ImplItemFn { attrs, .. })
        | syn::ImplItem::Const(syn::ImplItemConst { attrs, .. }),
    )
    | Node::TraitItem(
        syn::TraitItem::Fn(syn::TraitItemFn { attrs, .. })
        | syn::TraitItem::Const(syn::TraitItemConst { attrs, .. }),
    )
    | Node::Stmt(
        syn::Stmt::Macro(syn::StmtMacro { attrs, .. }) | syn::Stmt::Local(syn::Local { attrs, .. }),
    )
    | Node::Arm(syn::Arm { attrs, .. })
    | Node::FieldValue(syn::FieldValue { attrs, .. })) = node
    else {
        return matches!(node, Node::Expr(expr) if expr_compiled_out(expr));
    };
    compiled_out(attrs)
}

/// Count struct/enum items named `ident` ANYWHERE in `items`: inline modules,
/// fn bodies, impl / trait blocks, const / static initializers, and any other
/// nested block that can declare items.  Items (and inline modules) whose
/// `#[cfg]` is known to be false are not counted (L5, round 18: an inactive
/// cfg twin hid a move or a stale entry).
pub(super) fn count_items_named(items: &[syn::Item], ident: &str) -> usize {
    count_named(items, ident).0
}

/// The literal struct / enum declarations of `ident` in `items` (the first
/// value) and the macro items whose tokens declare it (the second): a macro may
/// declare a same-named item the literal scan cannot see (R43-SM-L1). The two
/// are kept apart because `stale` reads a `schema_type!` invocation naming the
/// DTO as "still declared", which a macro item is not for a move.
pub(super) fn count_named(items: &[syn::Item], ident: &str) -> (usize, usize) {
    count_named_with(items, ident, &generator_names(items))
}

/// [`count_named`] with the file-local generators given: a module's invocation
/// may name a generator defined outside the module (a top-level `macro_rules!`
/// is textually visible inside `mod first`, R52-SM0-L1), so the caller passes
/// the generators of the whole file.
pub(super) fn count_named_with(
    items: &[syn::Item],
    ident: &str,
    generators: &[String],
) -> (usize, usize) {
    struct Counter<'a> {
        ident: &'a str,
        count: usize,
        macros: usize,
        generators: &'a [String],
    }
    impl Reader<'_> for Counter<'_> {
        fn read(&mut self, node: Node<'_>) {
            if hidden(node) {
                return;
            }
            let mac = match node {
                Node::Item(
                    syn::Item::Struct(syn::ItemStruct { attrs, ident, .. })
                    | syn::Item::Enum(syn::ItemEnum { attrs, ident, .. }),
                ) => {
                    if !compiled_out(attrs) {
                        self.count += usize::from(ident == self.ident);
                        walk(self, node);
                    }
                    return;
                }
                // A macro item (an item-position invocation or a `macro_rules!`
                // definition) may declare a same-named item the literal scan cannot
                // see: counted apart (R43-SM-L1), see [`count_named`]. Statement-
                // position invocations inside fn bodies count the same way (R44-SM0-L1).
                Node::Item(syn::Item::Macro(item)) => &item.mac,
                Node::Stmt(syn::Stmt::Macro(stmt)) => &stmt.mac,
                // Expression-position invocations (a block tail `{ gen!(struct X) }`
                // without `;`, or `let _ = gen!(..);`) declare the same way (R72-SM-L1).
                Node::ExprMacro(expr) => &expr.mac,
                _ => return walk(self, node),
            };
            // Not gone into: the macro's tokens are not parsed as items or expressions.
            self.macros += usize::from(macro_counts(mac, self.ident, self.generators));
        }
    }
    let mut counter = Counter {
        ident,
        count: 0,
        macros: 0,
        generators,
    };
    for item in items {
        counter.read(Node::Item(item));
    }
    (counter.count, counter.macros)
}
