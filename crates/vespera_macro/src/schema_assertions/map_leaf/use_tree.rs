//! The use-tree helpers of the call-site scan (sidecar of `map_leaf`): how a
//! `use` tree flattens into bindings, which globs reach an ancestor module, and
//! which `use` path a serde_json / `--extern` alias names. Pure functions over
//! the collected path segments; the collector itself lives in `map_leaf`.

use crate::gather::Gather as _;
use syn::Token;
use syn::punctuated::Punctuated;

use super::Binding;
use crate::schema_macro::{is_crate_local_root, is_extern_crate};

/// Whether the attributes derive `Schema` (`#[derive(Schema)]`, `vespera::Schema`).
pub(super) fn derives_schema(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("derive")
            && attr
                .parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)
                .is_ok_and(|paths| {
                    paths.iter().any(|path| {
                        path.segments
                            .last()
                            .is_some_and(|last| last.ident == "Schema")
                    })
                })
    })
}

/// Whether a `use` path starts at `crate` / `self` / `super` (a module of this
/// crate, see [`is_crate_local_root`](crate::schema_macro::is_crate_local_root)).
pub(super) fn crate_rooted(path: &[String]) -> bool {
    path.first().is_some_and(|root| is_crate_local_root(root))
}

/// The scopes a derive in `scope` sees, outermost first: its innermost named module,
/// then each block nested in it up to the derive's own (`[["db"], ["db", "{block 3}"]]`
/// for a derive in a fn body of `mod db`). A block's items are visible only inside
/// that block (see `UseCollector`'s walk), and the module's own are visible in
/// it too. A named `mod` is a boundary: the scopes it sits in are not in its chain.
/// A module-level derive sees its module alone.
pub(super) fn chain(scope: &[String]) -> Vec<Vec<String>> {
    (module_of(scope).len()..=scope.len())
        .map(|len| scope[..len].to_vec())
        .into_list()
}

/// Whether a scope segment is a block marker (`{block N}`, which no identifier can be).
fn is_block(segment: &str) -> bool {
    segment.starts_with('{')
}

/// The module a scope names: `scope` up to its innermost named module (its last
/// segment that is not a block marker). The blocks after that module are left out:
/// a glob's `self` / `super` and the ancestor test read the module, not the block.
/// A named `mod` declared in a fn body keeps the blocks before it, since its key is
/// the whole path to it.
pub(super) fn module_of(scope: &[String]) -> &[String] {
    let end = scope
        .iter()
        .rposition(|segment| !is_block(segment))
        .map_or(0, |index| index + 1);
    &scope[..end]
}

/// The module a glob `use path::*;` in the module `scope` names, with `crate`
/// the root, `self` the module itself and each `super` one level up (`None`
/// when a `super` climbs past the root). A name segment descends from there,
/// so a non-ancestor target comes back longer than `scope` and is never reached.
pub(super) fn glob_target(scope: &[String], path: &[String]) -> Option<Vec<String>> {
    let scope = module_of(scope);
    let (mut target, rest) = match path.first().map(String::as_str) {
        Some("crate") => (Vec::new(), &path[1..]),
        Some("self") => (scope.to_vec(), &path[1..]),
        _ => (scope.to_vec(), path),
    };
    for segment in rest {
        if segment == "super" {
            // The parent module: the module segment the climb leaves, then the
            // blocks it sat in (a `mod` declared in a fn body has its fn's blocks
            // above it, which are not modules).
            target.pop()?;
            while target.last().is_some_and(|last| is_block(last)) {
                target.pop();
            }
        } else {
            target.push(segment.clone());
        }
    }
    Some(target)
}

/// Whether the glob `use path::*;` written in the module `scope` imports one of
/// its ancestors (`super::*`, `crate::a::*` from under `a`): the names it brings
/// are inherited, not written in `scope` (see [`UseCollector::visible_bindings`]).
pub(super) fn is_ancestor_glob(scope: &[String], path: &[String]) -> bool {
    let module = module_of(scope);
    glob_target(module, path)
        .is_some_and(|target| target.len() < module.len() && module.starts_with(&target))
}

/// The target a `use path::name as alias;` rename gives the alias, `None` when
/// it binds neither serde_json, an `--extern` crate nor a `std` / `core` item.
/// A `std` / `core` item keeps its whole path, so `resolve_root` can expand it.
/// Any other crate keeps the path it is reached by (`vespera::serde_json`,
/// `vespera::chrono`): the stored text is re-emitted in a crate that may depend
/// only on vespera, where the bare `serde_json` / `chrono` does not resolve
/// (R83-AL-1). Only a bare `use serde_json as sj;` or `extern crate` names the
/// crate itself.
pub(super) fn alias_target(path: &[String], name: &str) -> Option<String> {
    let std_root = |root: &str| root == "std" || root == "core";
    if path.first().is_some_and(|root| std_root(root)) {
        Some(format!("{}::{name}", path.join("::")))
    } else if name == "serde_json" || is_extern_crate(name) || std_root(name) {
        let segments: Vec<&str> = path
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(name))
            .into_list();
        Some(segments.join("::"))
    } else {
        None
    }
}

/// Appends every binding of `tree` to `out`, each with the segments above it
/// (`prefix` is the segments above `tree` and is restored on return).
pub(super) fn flatten_use_tree(
    tree: &syn::UseTree,
    prefix: &mut Vec<String>,
    out: &mut Vec<(Vec<String>, Binding)>,
) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            flatten_use_tree(&path.tree, prefix, out);
            prefix.pop();
        }
        syn::UseTree::Name(name) => {
            out.push((prefix.clone(), Binding::Name(name.ident.to_string())));
        }
        syn::UseTree::Rename(rename) => {
            // `a::{self as b}` renames the module `a` itself: it is named `a` and
            // sits under `a`'s parent, so its target is the whole path `a`
            // (`std::time` for `use std::time::{self as t}`, not `std::time::time`;
            // R83-MR4-1).
            let (path, name) = match (rename.ident == "self", prefix.split_last()) {
                (true, Some((last, parent))) => (parent.to_vec(), last.clone()),
                _ => (prefix.clone(), rename.ident.to_string()),
            };
            out.push((
                path,
                Binding::Rename {
                    name,
                    alias: rename.rename.to_string(),
                },
            ));
        }
        syn::UseTree::Glob(_) => out.push((prefix.clone(), Binding::Glob)),
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                flatten_use_tree(tree, prefix, out);
            }
        }
    }
}
