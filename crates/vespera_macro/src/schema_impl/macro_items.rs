//! Which macro items may declare a `#[derive(Schema)]` item of a given name.
//!
//! A macro item (an item-position or statement-position invocation, or a
//! `macro_rules!` definition) may declare an item the literal scan cannot see.
//! Two shapes count: a macro whose tokens name an item keyword followed by the
//! ident (`struct User`), and a file-local `macro_rules!` that produces an item
//! from a metavariable (`struct $name`) and is invoked with the ident
//! (`make_dto!(User)`, R50-SM0-L1).

use proc_macro2::{Ident, TokenStream, TokenTree};

use crate::tree_walk::{Node, Reader, walk};

/// Whether a macro (`mac`) may declare an item named `ident`: its tokens (at any
/// group depth) contain a `struct` / `enum` / `type` / `union` keyword directly
/// followed by `ident`, or it invokes one of the `generators` with `ident`.
/// A `schema_type!` never counts as declaring anything: it only names its
/// source, so it is excluded before the token scan (R44-SM0-L1, R51-SM0-L1).
pub(super) fn macro_counts(mac: &syn::Macro, ident: &str, generators: &[String]) -> bool {
    mac.path
        .segments
        .last()
        .is_some_and(|segment| segment.ident != "schema_type")
        && (declares_in_tokens(mac.tokens.clone(), ident) || generated_by(mac, ident, generators))
}

/// The file-local `macro_rules!` names (in `items`, at any depth) whose body
/// produces an item from a `$` metavariable (`struct $name`). A `#[cfg]`
/// that is false on the definition leaves it out: it generates nothing
/// (R79-SMI-L1).
pub(super) fn generator_names(items: &[syn::Item]) -> Vec<String> {
    use crate::schema_macro::cfg_eval::compiled_out;
    struct Generators(Vec<String>);
    impl Reader<'_> for Generators {
        fn read(&mut self, node: Node<'_>) {
            if let Node::Item(syn::Item::Macro(item)) = node
                && let Some(name) = &item.ident
                && item.mac.path.is_ident("macro_rules")
                && produces_item(item.mac.tokens.clone())
                && !compiled_out(&item.attrs)
            {
                self.0.push(name.to_string());
            }
            walk(self, node);
        }
    }
    let mut found = Generators(Vec::new());
    for item in items {
        found.read(Node::Item(item));
    }
    found.0
}

/// `generator!(User)` where `generator` is a file-local generator (R50-SM0-L1):
/// the invocation names the item it produces.
fn generated_by(mac: &syn::Macro, ident: &str, generators: &[String]) -> bool {
    mac.path
        .segments
        .last()
        .is_some_and(|segment| generators.iter().any(|name| segment.ident == name.as_str()))
        && mentions(mac.tokens.clone(), ident)
}

fn declares_in_tokens(tokens: TokenStream, ident: &str) -> bool {
    // Whether the previous token was an item keyword (the next ident names it).
    let mut after_keyword = false;
    for tree in tokens {
        match &tree {
            TokenTree::Ident(name) => {
                if after_keyword && name == ident {
                    return true;
                }
                after_keyword = is_item_keyword(name);
            }
            TokenTree::Group(group) => {
                if declares_in_tokens(group.stream(), ident) {
                    return true;
                }
                after_keyword = false;
            }
            TokenTree::Punct(_) | TokenTree::Literal(_) => {
                after_keyword = false;
            }
        }
    }
    false
}

/// Whether a `macro_rules!` body produces an item: an item keyword directly
/// followed by a `$` metavariable (`struct $name`).
fn produces_item(tokens: TokenStream) -> bool {
    let mut after_keyword = false;
    for tree in tokens {
        match &tree {
            TokenTree::Punct(punct) if after_keyword && punct.as_char() == '$' => return true,
            TokenTree::Group(group) if produces_item(group.stream()) => return true,
            TokenTree::Ident(name) => after_keyword = is_item_keyword(name),
            TokenTree::Group(_) | TokenTree::Punct(_) | TokenTree::Literal(_) => {
                after_keyword = false;
            }
        }
    }
    false
}

/// Whether `ident` occurs as an identifier token anywhere in `tokens`.
fn mentions(tokens: TokenStream, ident: &str) -> bool {
    tokens.into_iter().any(|tree| match &tree {
        TokenTree::Ident(name) => name == ident,
        TokenTree::Group(group) => mentions(group.stream(), ident),
        TokenTree::Punct(_) | TokenTree::Literal(_) => false,
    })
}

fn is_item_keyword(name: &Ident) -> bool {
    matches!(
        name.to_string().as_str(),
        "struct" | "enum" | "type" | "union"
    )
}
