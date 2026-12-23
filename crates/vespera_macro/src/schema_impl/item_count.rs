//! Counting the declarations of a name in a parsed file: what tells an item
//! that moved from two same-named items (`is_same_item_moved`), and a stored
//! entry whose item left its file (`stale`).

use super::macro_items::{generator_names, macro_counts};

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
// The visitor below is one override per item kind (the `let` case included,
// R79-SMI-L1), so the body runs past the line cap.
#[allow(clippy::too_many_lines)]
pub(super) fn count_named_with(
    items: &[syn::Item],
    ident: &str,
    generators: &[String],
) -> (usize, usize) {
    use crate::schema_macro::cfg_eval::{compiled_out, expr_compiled_out};
    struct Counter<'a> {
        ident: &'a str,
        count: usize,
        macros: usize,
        generators: &'a [String],
    }
    impl<'ast> syn::visit::Visit<'ast> for Counter<'_> {
        fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
            if !compiled_out(&item.attrs) {
                self.count += usize::from(item.ident == self.ident);
                syn::visit::visit_item_struct(self, item);
            }
        }
        fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
            if !compiled_out(&item.attrs) {
                self.count += usize::from(item.ident == self.ident);
                syn::visit::visit_item_enum(self, item);
            }
        }
        fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_mod(self, item);
            }
        }
        // Items whose bodies can declare more items (S20-0-2, round 20): a
        // `#[cfg]` that is false on the fn / impl / trait / const / static
        // hides everything inside it too.
        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_fn(self, item);
            }
        }
        fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_impl(self, item);
            }
        }
        fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_trait(self, item);
            }
        }
        fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_const(self, item);
            }
        }
        fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_static(self, item);
            }
        }
        // A macro item (an item-position invocation or a `macro_rules!`
        // definition) may declare a same-named item the literal scan cannot
        // see: counted apart (R43-SM-L1), see [`count_named`]. Statement-
        // position invocations inside fn bodies count the same way (R44-SM0-L1).
        fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
            if !compiled_out(&item.attrs) {
                self.macros += usize::from(macro_counts(&item.mac, self.ident, self.generators));
            }
        }
        fn visit_stmt_macro(&mut self, stmt: &'ast syn::StmtMacro) {
            if !compiled_out(&stmt.attrs) {
                self.macros += usize::from(macro_counts(&stmt.mac, self.ident, self.generators));
            }
        }
        // Expression-position invocations (a block tail `{ gen!(struct X) }`
        // without `;`, or `let _ = gen!(..);`) declare the same way (R72-SM-L1).
        // Not recursed into: the macro's tokens are not parsed as expressions.
        fn visit_expr_macro(&mut self, expr: &'ast syn::ExprMacro) {
            if !compiled_out(&expr.attrs) {
                self.macros += usize::from(macro_counts(&expr.mac, self.ident, self.generators));
            }
        }
        // A `let` statement's initialiser is visited as an expression, so a
        // false `#[cfg]` on the `let` hides what it declares (R79-SMI-L1).
        fn visit_local(&mut self, local: &'ast syn::Local) {
            if !compiled_out(&local.attrs) {
                syn::visit::visit_local(self, local);
            }
        }
        // A `match` arm and a struct-literal field carry their `#[cfg]` on the
        // arm / field, so a false one hides the items in its body (R91-SMB0-L1).
        fn visit_arm(&mut self, arm: &'ast syn::Arm) {
            if !compiled_out(&arm.attrs) {
                syn::visit::visit_arm(self, arm);
            }
        }
        fn visit_field_value(&mut self, field: &'ast syn::FieldValue) {
            if !compiled_out(&field.attrs) {
                syn::visit::visit_field_value(self, field);
            }
        }
        // A non-macro expression statement (`#[cfg(any())] { struct X; }`, an
        // `if` / `match` / loop) carries its `#[cfg]` on the expression, so a
        // false one hides what it contains (R80-SMB0-L1).
        fn visit_expr(&mut self, expr: &'ast syn::Expr) {
            if !expr_compiled_out(expr) {
                syn::visit::visit_expr(self, expr);
            }
        }
        // The associated items of an impl / trait block (R21-SM0-1, round 21):
        // a false `#[cfg]` on a method or associated const hides what its body
        // declares, like a free fn does.
        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_impl_item_fn(self, item);
            }
        }
        fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_trait_item_fn(self, item);
            }
        }
        fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_impl_item_const(self, item);
            }
        }
        fn visit_trait_item_const(&mut self, item: &'ast syn::TraitItemConst) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_trait_item_const(self, item);
            }
        }
    }
    let mut counter = Counter {
        ident,
        count: 0,
        macros: 0,
        generators,
    };
    for item in items {
        syn::visit::Visit::visit_item(&mut counter, item);
    }
    (counter.count, counter.macros)
}
