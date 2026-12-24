//! Handler names a file declares in more than one of its modules.
//!
//! A `#[route]` handler's return-type alias is looked up in the module the
//! handler is declared in. The name of the handler does not say which module
//! that is: `mod v1 { pub async fn list() }` and `mod v2 { pub async fn list() }`
//! share it. [`AmbiguousHandlers`] lists those names, so `#[route]` takes the
//! handler's module from its position (`inline_module_of`) instead of the
//! stored-signature cache, which is keyed by the signature's tokens alone.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::collector::test_scope::attrs_test_only;
use crate::parser::ident_text;
use crate::schema_macro::file_cache;

/// The names of the `#[route]` fns of one file that more than one module of it
/// declares (the top level counts as a module): one of the file's
/// `file_cache::facet`s, so it comes with the parse any other of them needs.
#[derive(Debug, Default)]
pub struct AmbiguousHandlers(HashSet<String>);

impl AmbiguousHandlers {
    /// The ambiguous handler names of a parsed file.
    pub fn of(file: &syn::File) -> Self {
        Self(ambiguous(&file.items))
    }
}

/// Whether more than one module of the file at `file` declares a `#[route]`
/// fn named `name`. `false` when the file cannot be read or parsed. The file
/// is parsed only when two of its modules declare any fn of that name.
pub fn is_ambiguous(file: &Path, name: &str) -> bool {
    super::module_fns::may_repeat(file, name)
        && file_cache::facet::<AmbiguousHandlers>(file).is_some_and(|names| names.0.contains(name))
}

/// [`ambiguous_names`] over parsed `items`.
fn ambiguous(items: &[syn::Item]) -> HashSet<String> {
    // Name -> the module paths declaring a route fn of that name.
    let mut modules: HashMap<String, Vec<Vec<String>>> = HashMap::new();
    collect(items, &mut Vec::new(), &mut modules);
    modules
        .into_iter()
        .filter(|(_, declared)| declared.len() > 1)
        .map(|(name, _)| name)
        .collect()
}

fn collect(
    items: &[syn::Item],
    path: &mut Vec<String>,
    modules: &mut HashMap<String, Vec<Vec<String>>>,
) {
    for item in items {
        match item {
            syn::Item::Fn(function)
                if !attrs_test_only(&function.attrs) && has_route_attr(&function.attrs) =>
            {
                let declared = modules.entry(ident_text(&function.sig.ident)).or_default();
                if !declared.contains(path) {
                    declared.push(path.clone());
                }
            }
            syn::Item::Mod(syn::ItemMod {
                attrs,
                ident,
                content: Some((_, inner)),
                ..
            }) if !attrs_test_only(attrs) => {
                path.push(ident_text(ident));
                collect(inner, path, modules);
                path.pop();
            }
            _ => {}
        }
    }
}

/// Whether `attrs` hold a `route` attribute (`#[route]`, `#[vespera::route]`).
fn has_route_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path()
            .segments
            .last()
            .is_some_and(|s| s.ident == "route")
    })
}

/// The stored signature string of the handler `sig`, declared in the inline
/// module `inline_module` (the path `inline_module_of` gives; `None` when it
/// is unknown) of `source_file`. A handler whose name another module of the
/// file declares too is expanded from its own module, not served from the
/// file's signature cache (keyed by the tokens, which both share); every other
/// handler takes the cache. A return type that names no alias of the file or
/// the crate is stored as written, with nothing parsed.
pub(super) fn stored_signature_for_handler(
    sig: &syn::Signature,
    source_file: Option<&std::path::Path>,
    inline_module: Option<&str>,
) -> String {
    let aliased = source_file.filter(|file| {
        crate::parser::needs_alias_expansion(sig)
            && crate::parser::return_type_may_name_alias(sig, file, super::src_dir().as_deref())
    });
    let Some(file) = aliased else {
        return crate::source_tokens::text_of(sig);
    };
    if !is_ambiguous(file, &ident_text(&sig.ident)) {
        return super::signatures::stored_signature_string(sig, source_file);
    }
    let module: Option<Vec<String>> = inline_module.map(|path| {
        path.split("::")
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect()
    });
    let stored = super::stored_signature_at(sig, source_file, None, module.as_deref());
    crate::source_tokens::text_of(&stored)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::sibling_modules(
        "mod v1 { #[route(get)] pub async fn list() {} } mod v2 { #[route(get)] pub async fn list() {} }",
        &["list"]
    )]
    #[case::top_level_and_inline(
        "#[route(get)] pub async fn list() {} mod v2 { #[route(get)] pub async fn list() {} }",
        &["list"]
    )]
    #[case::distinct_names("mod v1 { #[route(get)] pub async fn a() {} } mod v2 { #[route(get)] pub async fn b() {} }", &[])]
    #[case::helper_is_not_a_route("mod v1 { pub fn list() {} } mod v2 { #[route(get)] pub async fn list() {} }", &[])]
    #[case::test_only_twin("#[cfg(test)] mod t { #[route(get)] pub async fn list() {} } #[route(get)] pub async fn list() {}", &[])]
    #[case::one_module_twice_is_one_declaration("#[route(get)] pub async fn list() {} #[route(post)] pub async fn list() {}", &[])]
    fn names_declared_in_more_than_one_module(#[case] src: &str, #[case] expected: &[&str]) {
        let file: syn::File = syn::parse_str(src).unwrap();
        let mut names: Vec<String> = ambiguous(&file.items).into_iter().collect();
        names.sort();
        assert_eq!(names, expected);
    }

    /// A handler whose name no other module declares takes the file's aliases.
    #[test]
    fn a_handler_of_a_unique_name_is_expanded() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("routes.rs");
        let handler = "#[route(get)] pub async fn list() -> Api<User> { todo!() }";
        std::fs::write(
            &path,
            format!("type Api<T> = Result<Json<T>, ApiErr>;\n{handler}\n"),
        )
        .unwrap();
        let handler: syn::ItemFn = syn::parse_str(handler).unwrap();
        assert_eq!(
            stored_signature_for_handler(&handler.sig, Some(&path), Some("")),
            "async fn list () -> Result < Json < User > , ApiErr >"
        );
    }

    /// The stored signature of each `list` takes its own module's alias, and the
    /// top-level `list` is not served from the cache of the same tokens.
    #[test]
    fn each_same_named_handler_is_expanded_from_its_own_module() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("routes.rs");
        let src = "mod v1 { pub type ApiResult<T> = Result<Json<T>, V1Err>; #[route(get)] pub async fn list() -> ApiResult<User> { todo!() } }\n\
            mod v2 { pub type ApiResult<T> = Result<Json<T>, V2Err>; #[route(get)] pub async fn list() -> ApiResult<User> { todo!() } }\n";
        std::fs::write(&path, src).unwrap();
        let file: syn::File = syn::parse_str(src).unwrap();
        let sig_of = |module: &str| {
            file.items
                .iter()
                .find_map(|item| match item {
                    syn::Item::Mod(m) if m.ident == module => {
                        m.content.as_ref().and_then(|(_, items)| {
                            items.iter().find_map(|item| match item {
                                syn::Item::Fn(f) => Some(f.sig.clone()),
                                _ => None,
                            })
                        })
                    }
                    _ => None,
                })
                .unwrap()
        };
        let (v1, v2) = (sig_of("v1"), sig_of("v2"));
        assert!(
            super::stored_signature_for_handler(&v1, Some(&path), Some("v1")).contains("V1Err")
        );
        assert!(
            super::stored_signature_for_handler(&v2, Some(&path), Some("v2")).contains("V2Err")
        );
    }
}
