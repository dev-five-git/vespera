//! The stored signature strings of a file's `#[route]` handlers, computed once
//! per content version.
//!
//! [`super::stored_signature`] reads the handler's file to expand a return-type
//! alias: one `#[route]` expansion per handler re-lexed the whole file, so a
//! file of N handlers was lexed N times on every build. The first `#[route]` of
//! a file now expands every handler of it from one parse and keeps the
//! resulting strings (`file_cache::derived`, plain data only: no `syn` value
//! outlives the invocation that parsed it). Every later `#[route]` of the file
//! looks its signature up by its token string.
//!
//! A hit is the exact string [`super::stored_signature`] would build: the key
//! is the handler's own signature as tokens print, which the parsed file
//! reproduces only for a handler written in that file (the same text lexed by
//! the same lexer); the expansion reads nothing but the signature, the file,
//! the crate's sources (tracked inputs of the cached value) and the build
//! environment ([`EnvStamp`], compared on every lookup). Anything else (a
//! signature another macro produced or rewrote, one holding a `$t:ty`
//! fragment's invisible group, a changed environment) misses and is expanded
//! as before.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::schema_macro::file_cache;

/// The environment the alias expansion reads besides files: the manifest
/// directory (its `src/`), the binary and package being built, and the working
/// directory source paths are normalized against.
pub type EnvStamp = (Option<String>, Option<String>, Option<String>, PathBuf);

/// The current [`EnvStamp`]. The manifest directory, the working directory and
/// the two package variables are each read once per macro invocation (the
/// per-epoch memos of the file cache and of `crate_layout::crate_var`), not
/// once per handler and file.
pub fn env_stamp() -> EnvStamp {
    (
        file_cache::get_manifest_dir(),
        crate::schema_macro::crate_layout::crate_var("CARGO_BIN_NAME"),
        crate::schema_macro::crate_layout::crate_var("CARGO_PKG_NAME"),
        file_cache::current_dir().to_path_buf(),
    )
}

/// A file's handler signatures: original token string -> stored string,
/// computed under `stamp`.
struct FileSignatures {
    stamp: EnvStamp,
    stored: HashMap<String, String>,
}

/// The stored signature string of `sig` (see [`super::stored_signature`]),
/// served from its file's cached [`FileSignatures`] when it has one.
pub fn stored_signature_string(sig: &syn::Signature, source_file: Option<&Path>) -> String {
    if let Some(file) = source_file.filter(|_| crate::parser::needs_alias_expansion(sig))
        && !has_invisible_group(quote::ToTokens::to_token_stream(sig))
        && let Some(signatures) = file_signatures(file)
        && signatures.stamp == env_stamp()
        && let Some(stored) = signatures.stored.get(&quote::quote!(#sig).to_string())
    {
        return stored.clone();
    }
    let stored = super::stored_signature(sig, source_file);
    crate::source_tokens::text_of(&stored)
}

/// Whether `tokens` hold a `None`-delimited group (a `macro_rules!` fragment):
/// it prints like its contents, so its string does not tell it apart.
fn has_invisible_group(tokens: proc_macro2::TokenStream) -> bool {
    tokens.into_iter().any(|tree| match tree {
        proc_macro2::TokenTree::Group(group) => {
            group.delimiter() == proc_macro2::Delimiter::None || has_invisible_group(group.stream())
        }
        _ => false,
    })
}

/// The [`FileSignatures`] of `file`; `None` when it cannot be read.
fn file_signatures(file: &Path) -> Option<Rc<FileSignatures>> {
    file_cache::derived(file, |content| {
        let mut stored = HashMap::new();
        if let Some(ast) = file_cache::parse_content_shallow(content) {
            // One parse of each `src/` file the handlers' resolutions read.
            crate::parser::with_parse_memo(|| collect(&ast.items, file, &ast, &mut stored));
        }
        FileSignatures {
            stamp: env_stamp(),
            stored,
        }
    })
}

/// Expand the signature of every `#[route]` fn among `items` (inline modules
/// included) whose return type could name an alias.
fn collect(
    items: &[syn::Item],
    file: &Path,
    ast: &syn::File,
    stored: &mut HashMap<String, String>,
) {
    for item in items {
        match item {
            syn::Item::Fn(function)
                if is_route(&function.attrs)
                    && crate::parser::needs_alias_expansion(&function.sig) =>
            {
                let sig = &function.sig;
                let key = quote::quote!(#sig).to_string();
                stored.entry(key).or_insert_with(|| {
                    let expanded = super::stored_signature_in(sig, Some(file), Some(ast));
                    quote::quote!(#expanded).to_string()
                });
            }
            syn::Item::Mod(syn::ItemMod {
                content: Some((_, inner)),
                ..
            }) => collect(inner, file, ast, stored),
            _ => {}
        }
    }
}

/// Whether `attrs` hold an attribute named `route` (`#[route]`,
/// `#[vespera::route(..)]`): only those fns reach `#[route]`.
fn is_route(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path()
            .segments
            .last()
            .is_some_and(|s| s.ident == "route")
    })
}

/// The alias-expanded signatures of the `#[route]` fns of the route `files`
/// the caller does not `skip` (the ones `#[route]` has stored a handler of, and
/// the ones this build documents nothing from), sorted: what
/// `#[route]` will store for them. A `vespera!` expanded before its route
/// modules (`mod routes;` written below it) documents those handlers from
/// their files and expands their return-type aliases itself, through
/// definitions outside the route folder; the route-cache key covers those
/// definitions through this, as it covers the stored signatures. Asked inside
/// a tracked computation, the files the expansions read are its inputs.
pub fn unstored_signatures(files: &[&Path], skip: impl Fn(&Path) -> bool) -> Vec<(String, String)> {
    let mut signatures: Vec<(String, String)> = files
        .iter()
        // The scan lists every file of the folder: only a `.rs` one is a module.
        .filter(|file| file.extension().is_some_and(|extension| extension == "rs"))
        .filter(|file| !skip(file))
        .filter_map(|file| file_signatures(file))
        .flat_map(|signatures| {
            let stored = &signatures.stored;
            let pairs: Vec<(String, String)> = stored
                .iter()
                .map(|(written, expanded)| (written.clone(), expanded.clone()))
                .collect();
            pairs
        })
        .collect();
    signatures.sort_unstable();
    signatures
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "pub type ApiResult<T> = Result<Json<T>, AppError>;\n\
        #[vespera::route(get)] pub async fn one() -> ApiResult<User> { todo!() }\n\
        #[route(post)] pub async fn two() -> Json<Page> { todo!() }\n\
        pub async fn helper() -> ApiResult<User> { todo!() }\n\
        mod v2 {\n\
            pub type ApiResult<T> = Result<Json<T>, V2Error>;\n\
            #[route(get)] pub async fn three() -> ApiResult<Item> { todo!() }\n\
        }\n";

    /// Every handler of the file: its signature as `#[route]` receives it.
    fn handlers(source: &str) -> Vec<syn::Signature> {
        let mut found = Vec::new();
        let mut pending: Vec<syn::Item> = syn::parse_file(source).unwrap().items;
        while let Some(item) = pending.pop() {
            match item {
                syn::Item::Fn(function) => found.push(function.sig),
                syn::Item::Mod(syn::ItemMod {
                    content: Some((_, inner)),
                    ..
                }) => pending.extend(inner),
                _ => {}
            }
        }
        found
    }

    /// The cached string is the one `stored_signature` builds, for every
    /// handler of the file (inline module ones included) and a non-route fn;
    /// the file is expanded once for all of them, and again after an edit.
    #[test]
    fn cached_strings_match_the_uncached_expansion() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("users.rs");
        std::fs::write(&file, SOURCE).unwrap();
        // No `src/` beside it: only this file is read.
        let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        file_cache::bump_epoch();
        let before = file_cache::derived_computes();
        for sig in handlers(SOURCE) {
            let uncached = super::super::stored_signature(&sig, Some(&file));
            assert_eq!(
                stored_signature_string(&sig, Some(&file)),
                quote::quote!(#uncached).to_string()
            );
        }
        assert_eq!(file_cache::derived_computes() - before, 1, "one parse");
        assert_eq!(
            stored_signature_string(
                &handlers(SOURCE)
                    .into_iter()
                    .find(|sig| sig.ident == "one")
                    .unwrap(),
                None
            ),
            "async fn one () -> ApiResult < User >",
            "without a source file the signature is stored verbatim"
        );

        let edited = SOURCE.replace("AppError", "OtherError");
        std::fs::write(&file, &edited).unwrap();
        file_cache::bump_epoch();
        let one = handlers(&edited)
            .into_iter()
            .find(|sig| sig.ident == "one")
            .unwrap();
        assert_eq!(
            stored_signature_string(&one, Some(&file)),
            "async fn one () -> Result < Json < User > , OtherError >"
        );
    }

    /// Early cut-off: the cached signatures of a route file depend on the alias
    /// NAMES of the other `src/` files, not on their content. A function-body
    /// edit in an unrelated file keeps them cached; a new `type` alias there
    /// invalidates them (it could now be the alias a handler names).
    #[test]
    fn unrelated_body_edits_keep_signatures_cached_new_aliases_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let routes = dir.path().join("src/routes");
        std::fs::create_dir_all(&routes).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub mod routes;\npub mod other;\n",
        )
        .unwrap();
        std::fs::write(routes.join("mod.rs"), "pub mod users;\n").unwrap();
        let file = routes.join("users.rs");
        std::fs::write(&file, SOURCE).unwrap();
        let other = dir.path().join("src/other.rs");
        std::fs::write(&other, "pub fn helper() -> u8 { 1 }\n").unwrap();
        let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        let one = handlers(SOURCE)
            .into_iter()
            .find(|sig| sig.ident == "one")
            .unwrap();
        file_cache::bump_epoch();
        let expected = stored_signature_string(&one, Some(&file));
        let first = file_signatures(&file).unwrap();

        std::fs::write(&other, "pub fn helper() -> u8 { 1 + 22 + 333 }\n").unwrap();
        file_cache::bump_epoch();
        assert_eq!(stored_signature_string(&one, Some(&file)), expected);
        assert!(
            Rc::ptr_eq(&first, &file_signatures(&file).unwrap()),
            "a body edit elsewhere keeps the file's signatures"
        );

        std::fs::write(
            &other,
            "pub type Unrelated = u8;\npub fn helper() -> u8 { 1 + 22 + 333 }\n",
        )
        .unwrap();
        file_cache::bump_epoch();
        assert!(
            !Rc::ptr_eq(&first, &file_signatures(&file).unwrap()),
            "a new alias name elsewhere re-expands the file"
        );
        assert_eq!(stored_signature_string(&one, Some(&file)), expected);
    }

    /// The files `#[route]` has stored no handler of give their expanded
    /// signatures, sorted; a stored file and an unreadable one give none.
    #[test]
    fn unstored_files_give_their_expanded_signatures() {
        let dir = tempfile::tempdir().unwrap();
        let (users, posts) = (dir.path().join("users.rs"), dir.path().join("posts.rs"));
        std::fs::write(&users, SOURCE).unwrap();
        std::fs::write(&posts, SOURCE.replace("AppError", "PostError")).unwrap();
        let gone = dir.path().join("gone.rs");
        let notes = dir.path().join("notes.txt");
        std::fs::write(&notes, SOURCE).unwrap();
        let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        file_cache::bump_epoch();
        let files = [
            users.as_path(),
            posts.as_path(),
            gone.as_path(),
            notes.as_path(),
        ];
        let all = unstored_signatures(&files, |_| false);
        let expanded: Vec<&str> = all.iter().map(|(_, expanded)| expanded.as_str()).collect();
        assert_eq!(
            expanded,
            [
                "async fn one () -> Result < Json < User > , AppError >",
                "async fn one () -> Result < Json < User > , PostError >",
                "async fn three () -> Result < Json < Item > , V2Error >",
                "async fn three () -> Result < Json < Item > , V2Error >",
                "async fn two () -> Json < Page >",
                "async fn two () -> Json < Page >",
            ]
        );
        assert_eq!(all[0].0, "async fn one () -> ApiResult < User >");
        let only_posts = unstored_signatures(&files, |file| file == users);
        assert_eq!(only_posts.len(), 3);
        assert!(only_posts[0].1.ends_with("PostError >"));
    }
    #[test]
    fn an_invisible_group_is_found_at_any_depth() {
        let plain: syn::Signature = syn::parse_quote!(fn f() -> Json<User>);
        assert!(!has_invisible_group(quote::quote!(#plain)));
        let fragment =
            proc_macro2::Group::new(proc_macro2::Delimiter::None, quote::quote!(ApiResult<User>));
        assert!(has_invisible_group(
            quote::quote!(fn f() -> Json<#fragment>)
        ));
    }
}
