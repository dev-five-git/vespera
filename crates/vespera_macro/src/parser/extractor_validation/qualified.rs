//! Qualified route-type paths: `Json<crate::routes::other::Bar>` and
//! `Json<super::other::Bar>` name a type of another route file without a `use`
//! import, so the import walk of the parent never sees them. Each multi-segment
//! path is resolved to its module the way a `use` tree is (`crate`, `self`,
//! `super` chains), then checked like an imported type. A head that is a
//! route-module alias bound by a `use` item (`use crate::routes::other;`,
//! `use super::other as o;`) resolves through that alias. A `self::` path is
//! resolved the same way (`self::Bar` names the route module's own `Bar`, the
//! same declaration a `crate::` path to it reaches). A bare name, with no
//! prefix, stays with the local-type check.

use crate::gather::Gather as _;
use std::collections::{HashMap, HashSet};

use syn::{Type, ext::IdentExt};

use super::{AstLookup, record_route_type, resolve_use_prefix};

/// Module aliases of one file: the in-scope name a `use` item binds to a
/// route module (`use crate::routes::other;` binds `other`, `use super::other
/// as o;` binds `o`), mapped to the module path it names (`routes::other`
/// as segments). Only modules declaring a route file qualify.
pub(super) fn module_aliases(
    ast: &syn::File,
    current_module: &str,
    route_module_files: &HashMap<&str, &str>,
) -> HashMap<String, Vec<String>> {
    let current: Vec<&str> = current_module.split("::").into_list();
    let mut aliases = HashMap::new();
    for item in &ast.items {
        if let syn::Item::Use(item_use) = item
            && let Some((mut base, rest)) = resolve_use_prefix(&item_use.tree, &current)
        {
            collect_module_aliases(rest, &mut base, route_module_files, &mut aliases);
        }
    }
    aliases
}

/// Walk a use-tree below its resolved prefix, with `segments` the module path
/// reached so far; a leaf that names a route module is recorded as an alias.
fn collect_module_aliases(
    tree: &syn::UseTree,
    segments: &mut Vec<String>,
    route_module_files: &HashMap<&str, &str>,
    out: &mut HashMap<String, Vec<String>>,
) {
    match tree {
        syn::UseTree::Path(path) => {
            segments.push(path.ident.unraw().to_string());
            collect_module_aliases(&path.tree, segments, route_module_files, out);
            segments.pop();
        }
        syn::UseTree::Name(name) => {
            bind_route_module(segments, &name.ident, None, route_module_files, out);
        }
        syn::UseTree::Rename(rename) => {
            bind_route_module(
                segments,
                &rename.ident,
                Some(&rename.rename),
                route_module_files,
                out,
            );
        }
        syn::UseTree::Group(group) => {
            for item in &group.items {
                collect_module_aliases(item, segments, route_module_files, out);
            }
        }
        syn::UseTree::Glob(_) => {}
    }
}

/// Record the name bound by a use-tree leaf (`rename` when renamed, else the
/// leaf's own name) as an alias of `segments::ident` when that path is a route
/// module (a type or any other item at that path is not). A `self` leaf
/// (`use crate::routes::other::{self};`) names the group's own module
/// `segments`, bound under that module's last segment.
fn bind_route_module(
    segments: &[String],
    ident: &syn::Ident,
    rename: Option<&syn::Ident>,
    route_module_files: &HashMap<&str, &str>,
    out: &mut HashMap<String, Vec<String>>,
) {
    let mut module = segments.to_vec();
    let leaf_name = if ident == "self" {
        module.last().cloned().unwrap_or_default()
    } else {
        module.push(ident.unraw().to_string());
        ident.unraw().to_string()
    };
    if route_module_files.contains_key(module.join("::").as_str()) {
        out.insert(
            rename.map_or(leaf_name, |rename| rename.unraw().to_string()),
            module,
        );
    }
}

/// Collect into `out` the ident of every qualified path in `ty` (through the
/// same shapes as `collect_custom_type_idents`) that names a non-`Schema`
/// struct or enum declared in another route file. `current_module` is the
/// route's own module path; `aliases` are the file's [`module_aliases`].
pub(super) fn collect_qualified_route_types(
    ty: &Type,
    current_module: &str,
    route_module_files: &HashMap<&str, &str>,
    file_cache: &dyn AstLookup,
    aliases: &HashMap<String, Vec<String>>,
    out: &mut Vec<String>,
) {
    let recurse = |inner: &Type, out: &mut Vec<String>| {
        collect_qualified_route_types(
            inner,
            current_module,
            route_module_files,
            file_cache,
            aliases,
            out,
        );
    };
    match ty {
        Type::Path(type_path) => {
            if type_path.qself.is_none()
                && let Some(ident) = qualified_route_type(
                    &type_path.path,
                    current_module,
                    route_module_files,
                    file_cache,
                    aliases,
                )
            {
                out.push(ident);
            }
            if let Some(segment) = type_path.path.segments.last()
                && let syn::PathArguments::AngleBracketed(args) = &segment.arguments
            {
                for arg in &args.args {
                    if let syn::GenericArgument::Type(inner) = arg {
                        recurse(inner, out);
                    }
                }
            }
        }
        Type::Reference(syn::TypeReference { elem, .. })
        | Type::Array(syn::TypeArray { elem, .. })
        | Type::Slice(syn::TypeSlice { elem, .. })
        | Type::Paren(syn::TypeParen { elem, .. })
        | Type::Group(syn::TypeGroup { elem, .. }) => recurse(elem, out),
        Type::Tuple(tuple) => {
            for elem in &tuple.elems {
                recurse(elem, out);
            }
        }
        _ => {}
    }
}

/// The ident `path` names when it is a qualified path (at least two segments,
/// `crate`/`self`/`super` or a route-module alias first) to a non-`Schema`
/// struct or enum declared in a route file.
fn qualified_route_type(
    path: &syn::Path,
    current_module: &str,
    route_module_files: &HashMap<&str, &str>,
    file_cache: &dyn AstLookup,
    aliases: &HashMap<String, Vec<String>>,
) -> Option<String> {
    if path.leading_colon.is_some() {
        return None;
    }
    let idents: Vec<&syn::Ident> = path
        .segments
        .iter()
        .map(|segment| &segment.ident)
        .into_list();
    let (last, prefix) = idents.split_last()?;
    let module = module_of(prefix, current_module, aliases)?;
    let mut found = HashSet::new();
    record_route_type(
        &module,
        last,
        last,
        route_module_files,
        file_cache,
        &mut found,
    );
    found.into_iter().next()
}

/// The module path (`routes::other`) the leading `crate` / `self` / `super` /
/// alias segments of a path resolve to, from `current_module`. `None` for any
/// other first segment (an external crate, a bare module that is no alias) or
/// a `super` above the crate root.
fn module_of(
    prefix: &[&syn::Ident],
    current_module: &str,
    aliases: &HashMap<String, Vec<String>>,
) -> Option<Vec<String>> {
    let (head, rest) = prefix.split_first()?;
    let mut module: Vec<String> = match head.unraw().to_string().as_str() {
        "crate" => Vec::new(),
        "self" => current_module.split("::").map(str::to_owned).into_list(),
        "super" => {
            let mut module: Vec<String> = current_module.split("::").map(str::to_owned).into_list();
            module.pop()?;
            module
        }
        name => aliases.get(name)?.clone(),
    };
    for segment in rest {
        match segment.unraw().to_string().as_str() {
            "super" => {
                module.pop()?;
            }
            name => module.push(name.to_owned()),
        }
    }
    Some(module)
}
