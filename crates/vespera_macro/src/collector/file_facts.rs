//! Everything the collector reads off one source file, from ONE parse per
//! content version, whichever threads ask (`file_cache::Latest`).
//!
//! A `vespera!` cache miss used to parse each route file up to seven times
//! through separate readers that shared no AST: its inner attributes, the
//! `mod`s the module table walks, the test-gated `mod`s, the `#[path]`
//! declarations, its `#[route]` handlers (inline ones included), its fns for
//! the test-only twin match and its `not(test)` routes. They all read plain
//! data off [`FileFacts`] now.
//!
//! The parse sees little of the file ([`item_scan::scan`]): its inner
//! attributes, the attributes and idents of its `mod`s and fns (in the inline
//! `mod { .. }` blocks as well). Where its types sit and what its `use`s bind is
//! read off the walk itself. No reader takes anything of a fn
//! body (a `mod` / `#[route]` fn written inside one was never one of them
//! either). The one observable difference is a file whose only syntax error sits
//! in what is left out: it yields its facts instead of none (rustc rejects such a
//! file anyway).

use crate::gather::Gather as _;
use std::{path::Path, rc::Rc, sync::Arc};

use syn::Item;

use super::{item_scan, module_scope, module_tree, test_scope};
use crate::{metadata::RouteMetadata, schema_macro::file_cache};

/// The plain data the collector reads off one file (see the module docs).
/// Everything is empty (and `routes` `None`) for a file that does not parse.
#[derive(Default)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) struct FileFacts {
    /// The file's own inner `#![cfg(..)]` predicates.
    pub(super) inner_cfgs: Vec<String>,
    /// Whether an inner `#![cfg(test)]` makes the whole file test-only.
    pub(super) inner_test_only: bool,
    /// The `mod`s it declares (`module_tree`), its inner cfgs applied.
    pub(super) declared: Vec<module_tree::DeclaredMod>,
    /// Its `mod`s loaded by their own name, by test gate (`test_scope`).
    pub(super) gated: test_scope::GatedMods,
    /// Its `mod` declarations for the `#[path]` resolver (`path_tree`).
    pub(super) mod_decls: test_scope::path_tree::ModDecls,
    /// The `#[route]` handlers of its inline modules (`module_scope`); `None`
    /// when it does not parse.
    pub(super) routes: Option<module_scope::InlineRoutes>,
    /// Its top-level fns, in source order.
    pub(super) fns: Vec<FnDefinition>,
    /// Its top-level `#[route]` fns that are no test harness.
    pub(super) route_fns: Vec<RouteFn>,
    /// The names it binds.
    pub(super) names: item_scan::Names,
    /// Where its types and fns sit; `None` when only the parser could read it.
    pub(super) places: Option<item_scan::Places>,
}

/// The [`FileFacts`] of `file`, one value for every thread of the process;
/// `None` when it cannot be read.
pub(super) fn of(file: &Path) -> Option<Arc<FileFacts>> {
    static FACTS: file_cache::Latest<FileFacts> = file_cache::Latest::new();
    FACTS.of(file, |content| {
        item_scan::scan(content).map_or_else(FileFacts::default, FileFacts::of_scan)
    })
}

impl FileFacts {
    pub(super) fn of_scan(scan: item_scan::Scan) -> Self {
        Self {
            names: scan.names,
            places: scan.places,
            ..facts_of(&scan.items)
        }
    }
}

/// The facts of a file's `ast` ([`item_scan::Scan::items`]).
fn facts_of(ast: &syn::File) -> FileFacts {
    let inner_cfgs = module_scope::cfg_predicates(&ast.attrs);
    let inner_test_only = test_scope::attrs_test_only(&ast.attrs);
    let mut declared = module_tree::declared_items(&ast.items);
    for module in &mut declared {
        module.cfgs.extend(inner_cfgs.iter().cloned());
    }
    let mut gated = test_scope::GatedMods::default();
    gated.inner_test_only = inner_test_only;
    test_scope::gated_mod_paths(&ast.items, "", inner_test_only, &mut gated);
    let mut fns = Vec::new();
    let mut route_fns = Vec::new();
    for item in &ast.items {
        let Item::Fn(function) = item else { continue };
        let route = crate::route::conditional_route_info(&function.attrs);
        fns.push(FnDefinition::of(function, route.as_ref()));
        route_fns.extend(route.and_then(|route| RouteFn::with(function, route)));
    }
    FileFacts {
        inner_cfgs,
        inner_test_only,
        declared,
        gated,
        mod_decls: test_scope::path_tree::mod_decls_of(&ast.items, inner_test_only),
        routes: Some(module_scope::InlineRoutes::of(&ast.items)),
        fns,
        route_fns,
        ..FileFacts::default()
    }
}

/// What the names written in one file may refer to: the names it binds, and the
/// inline modules around its lines.
pub struct FileScope(Arc<FileFacts>);

impl FileScope {
    /// `None` when `file` cannot be read; nothing is bound in one that does not
    /// parse.
    pub fn of(file: &Path) -> Option<Self> {
        of(file).map(Self)
    }

    /// What the `use` items and `type` aliases of the file bind, those of its
    /// inline modules included.
    pub fn imports(&self) -> &[item_scan::Import] {
        &self.0.names.imports
    }

    /// The structs and enums at the top of the file.
    pub fn types(&self) -> &[String] {
        &self.0.names.types
    }

    /// Whether one of the file's own `use` items (none of an inline module) is a glob.
    pub fn globs(&self) -> bool {
        self.0.names.globs
    }

    /// The `#[route]` handlers at the top of the file, by name.
    pub fn handlers(&self) -> impl Iterator<Item = &str> {
        let handlers = self.0.route_fns.iter();
        handlers.map(|handler| handler.name.trim_start_matches("r#"))
    }

    /// Whether what follows is known: only a parse can read any other file.
    pub fn is_walked(&self) -> bool {
        self.0.places.is_some()
    }

    /// The path of the inline module that declares the fn `name` (unraw) whose
    /// name stands at `position`, empty at the top of the file; `None` when no
    /// such fn is known there.
    pub fn fn_module(&self, name: &str, position: test_scope::Position) -> Option<String> {
        self.0.places.as_ref()?.fn_module(name, position)
    }

    /// Whether only a test build is known to have the fn `name` (unraw) whose
    /// name stands at `position`, by a `cfg` of its own or of the macro call
    /// that writes it.
    pub fn fn_test_only(&self, name: &str, position: test_scope::Position) -> bool {
        let places = self.0.places.as_ref();
        places.is_some_and(|places| places.fn_test_only(name, position))
    }

    /// Whether more than one module of the file may declare a fn `name`.
    pub fn may_repeat_fn(&self, name: &str) -> bool {
        let places = self.0.places.as_ref();
        places.is_none_or(|places| places.repeats_fn(name))
    }

    /// The path of the inline module around the macro call `position` is in, as
    /// [`Self::fn_module`] gives it; `None` where no call is known.
    pub fn call_module(&self, position: test_scope::Position) -> Option<String> {
        let place = self.0.places.as_ref()?.at(position)?;
        Some(place.modules.join("::"))
    }

    /// Whether `position` is known to be in a `macro_rules!` of the file.
    pub fn in_macro_rules(&self, position: test_scope::Position) -> bool {
        let places = self.0.places.as_ref();
        places.is_some_and(|places| places.in_macro_rules(position))
    }

    /// The inline modules whose braces hold `line`, outermost first; `None` when
    /// only a parse of the file could tell.
    pub fn modules_at(&self, line: usize) -> Option<Vec<String>> {
        Some(self.0.places.as_ref()?.modules_at(line))
    }
}

/// Whether `ident` can mean a type in the module `file` itself is: the text has
/// it, or a glob import may bring it in. (rustc normalises an ident that is not
/// ASCII, so the text need not have it as it is spelled here.)
pub fn may_name(file: &Path, ident: &str) -> bool {
    !ident.is_ascii()
        || file_cache::get_file_content(file).is_some_and(|content| content.contains(ident))
        || of(file).is_some_and(|facts| facts.names.globs)
}

/// The route file `file` as the readers of its handlers see it
/// ([`item_scan::route_file`]); `None` when it cannot be read or parsed.
pub fn route_file(file: &Path) -> Option<syn::File> {
    item_scan::route_file(&file_cache::get_file_content(file)?)
}

/// A top-level fn of a route file, with what tells the `#[route]` storage
/// entry of one apart from a same-named fn behind another `cfg`.
#[derive(Clone)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub struct FnDefinition {
    pub(super) name: String,
    /// The `#[route(<method>)]` method, `get` for a bare `#[route]`.
    pub(super) method: String,
    /// `quote!(#sig)` of the alias-expanded signature: the text
    /// `StoredRouteInfo::fn_sig_str` keeps. Only a fn whose name another
    /// top-level fn of the file shares gets one (empty otherwise): the
    /// signature only ever tells same-named twins apart
    /// (`test_scope::route_test_only`), and the alias expansion behind it is
    /// the costly part.
    pub(super) signature: String,
    pub(super) test_only: bool,
}

/// The top-level fns of a route file as [`fn_definitions`] hands them out
/// (empty when the file cannot be read or does not parse).
pub struct FnDefinitions(Defs);

enum Defs {
    /// No two fns share a name: the facts' own (unsigned) list.
    Facts(Option<Arc<FileFacts>>),
    /// Some fns share a name: the list with their signatures.
    Signed(Rc<SignedFns>),
}

/// [`FileFacts::fns`] with the signatures of the same-named fns filled in,
/// and the environment their alias expansion was computed under (L4): the
/// expansion reads the manifest directory, the binary and package being built
/// and the working directory, none of which is a file the cache tracks.
struct SignedFns {
    stamp: crate::route_impl::EnvStamp,
    fns: Vec<FnDefinition>,
}

impl SignedFns {
    fn of(file: &Path, facts: &FileFacts, content: &str) -> Self {
        Self {
            stamp: crate::route_impl::env_stamp(),
            fns: item_scan::route_file(content).map_or_else(
                || facts.fns.clone(),
                |ast| signed_fns(file, &ast, facts.fns.clone()),
            ),
        }
    }
}

impl std::ops::Deref for FnDefinitions {
    type Target = [FnDefinition];

    fn deref(&self) -> &[FnDefinition] {
        match &self.0 {
            Defs::Facts(facts) => facts.as_deref().map_or(&[], |facts| facts.fns.as_slice()),
            Defs::Signed(signed) => &signed.fns,
        }
    }
}

/// The top-level fns of `file` (kept while the file is unchanged; empty when
/// it does not parse).
///
/// The signatures of same-named fns are a value of their own, not part of
/// [`FileFacts`]: their alias expansion classifies files as test-only, which
/// reads the facts of the declaring files (this one included), so computing
/// it inside the facts would recurse into them.
pub fn fn_definitions(file: &Path) -> FnDefinitions {
    let facts = of(file);
    let Some(shared) = facts.as_ref().filter(|facts| has_shared_names(&facts.fns)) else {
        return FnDefinitions(Defs::Facts(facts));
    };
    let cached = file_cache::derived(file, |content| SignedFns::of(file, shared, content));
    // A value computed under another environment (a long-lived host serving
    // another build of the same file) is not this build's: computed again,
    // uncached, as `route_impl::signatures` does for its own stamp.
    let signed = cached.and_then(|signed| {
        if signed.stamp == crate::route_impl::env_stamp() {
            return Some(signed);
        }
        let content = file_cache::get_file_content(file)?;
        Some(Rc::new(SignedFns::of(file, shared, &content)))
    });
    signed.map_or(FnDefinitions(Defs::Facts(None)), |signed| {
        FnDefinitions(Defs::Signed(signed))
    })
}

/// Whether two of `fns` share a name.
fn has_shared_names(fns: &[FnDefinition]) -> bool {
    fns.iter()
        .enumerate()
        .any(|(index, def)| fns[..index].iter().any(|other| other.name == def.name))
}

/// `fns` (the top-level fns of `ast`, the parse of `file`) with the
/// alias-expanded signature of every fn whose name another one shares.
fn signed_fns(file: &Path, ast: &syn::File, mut fns: Vec<FnDefinition>) -> Vec<FnDefinition> {
    let functions = ast.items.iter().filter_map(|item| match item {
        Item::Fn(function) => Some(function),
        _ => None,
    });
    let names: Vec<String> = fns.iter().map(|def| def.name.clone()).into_list();
    // One parse of each `src/` file the alias resolutions of its fns read.
    crate::parser::with_parse_memo(|| {
        for (def, function) in fns.iter_mut().zip(functions) {
            if names.iter().filter(|name| **name == def.name).count() > 1 {
                // The storage form of the signature (alias-expanded, see
                // `stored_signature`), so both sides of the match agree.
                let sig =
                    crate::route_impl::stored_signature_in(&function.sig, Some(file), Some(ast));
                def.signature = quote::quote!(#sig).to_string();
            }
        }
    });
    fns
}

impl FnDefinition {
    /// The definition of `function`, whose `#[route]` says `route`, without its
    /// signature (see [`fn_definitions`]).
    fn of(function: &syn::ItemFn, route: Option<&crate::route::RouteInfo>) -> Self {
        let name = function.sig.ident.to_string();
        Self {
            name: name.trim_start_matches("r#").to_owned(),
            method: route.map_or_else(
                || "get".to_owned(),
                |route| route.method.to_ascii_lowercase(),
            ),
            signature: String::new(),
            test_only: test_scope::fn_test_only(&function.attrs),
        }
    }
}

/// A top-level `#[route]` fn that is no test harness, with all the collector
/// reads of one.
#[cfg_attr(test, derive(Debug))]
pub(super) struct RouteFn {
    /// The fn ident as written (`r#match` keeps its `r#`).
    pub(super) name: String,
    /// Its own `#[cfg(..)]` predicates.
    pub(super) own_cfg: Vec<String>,
    /// Whether it is test-only (`#[cfg(test)]` and the like, see
    /// [`test_scope::fn_test_only`]).
    pub(super) test_only: bool,
    /// Whether it carries Rust's own `#[deprecated]`.
    pub(super) deprecated_attr: bool,
    /// The `#[route(path = ..)]` suffix.
    pub(super) custom_path: Option<String>,
    /// Its route metadata, `path` / `module_path` / `file_path` left empty.
    pub(super) route: RouteMetadata,
}

impl RouteFn {
    /// The [`RouteFn`] of `function`: `None` for a fn without `#[route]` and
    /// for a test harness fn (never a handler).
    pub(super) fn of(function: &syn::ItemFn) -> Option<Self> {
        let route_info = crate::route::conditional_route_info(&function.attrs)?;
        Self::with(function, route_info)
    }

    /// The [`RouteFn`] of `function`, whose `#[route]` says `route_info`.
    ///
    /// A test harness fn is never a handler: `#[route]` refuses it (see
    /// `route_impl::validate_route_fn`), so it is not mounted either. Under
    /// `--test` `#[tokio::test]` leaves a sync wrapper that axum rejects.
    fn with(function: &syn::ItemFn, mut route_info: crate::route::RouteInfo) -> Option<Self> {
        if test_scope::attrs_test_harness(&function.attrs) {
            return None;
        }
        let custom_path = route_info.path.take();
        Some(Self {
            name: function.sig.ident.to_string(),
            own_cfg: module_scope::cfg_predicates(&function.attrs),
            test_only: test_scope::fn_test_only(&function.attrs),
            deprecated_attr: crate::route::has_deprecated_attr(&function.attrs),
            custom_path,
            route: super::parsed_route_metadata(
                function,
                route_info,
                String::new(),
                String::new(),
                String::new(),
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// By what it shows: a [`RouteMetadata`] has no equality of its own.
    impl PartialEq for RouteFn {
        fn eq(&self, other: &Self) -> bool {
            format!("{self:?}") == format!("{other:?}")
        }
    }

    fn file_with(content: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.rs");
        std::fs::write(&file, content).unwrap();
        file_cache::bump_epoch();
        (dir, file)
    }

    /// An ident a file neither spells nor may import by a glob means nothing in
    /// it. The globs of its inline modules are theirs.
    #[rstest::rstest]
    #[case::spelled("fn a() -> Page {}", "Page", true)]
    #[case::not_spelled("use a::Other; mod tests { use super::*; }", "Page", false)]
    #[case::glob("use a::Other; use crate::models::*;", "Page", true)]
    #[case::glob_in_a_group("use {a::Other, crate::{b, models::*}};", "Page", true)]
    #[case::not_ascii("fn a() {}", "Seité", true)]
    fn what_a_file_may_name(#[case] source: &str, #[case] ident: &str, #[case] expected: bool) {
        let (dir, file) = file_with(source);
        assert_eq!(may_name(&file, ident), expected);
        assert!(!may_name(&dir.path().join("missing.rs"), "Page"));
    }

    /// What a file binds, and the modules around a line, are read off the walk; a
    /// file only the parser can read, or none, leaves the second open.
    #[test]
    fn the_scope_of_a_file() {
        let (dir, file) = file_with(
            "use m::A as B;\nmod a {\n    use super::B;\n    mod r#type {\n        struct C;\n    }\n}\nstruct D;\n",
        );
        let scope = FileScope::of(&file).unwrap();
        let bound = scope.imports().iter().map(|import| import.name.as_str());
        assert_eq!(bound.collect::<Vec<_>>(), ["B", "B"]);
        assert_eq!(scope.types(), ["D"]);
        let modules = |line| scope.modules_at(line).unwrap();
        assert_eq!(modules(1), Vec::<String>::new());
        assert_eq!(modules(2), ["a"]);
        assert_eq!(modules(5), ["a", "type"]);
        assert_eq!(modules(7), ["a"]);
        assert_eq!(modules(8), Vec::<String>::new());
        assert!(FileScope::of(&dir.path().join("missing.rs")).is_none());
        let (_dir, file) = file_with("auto trait A {}\nuse b::C;\nmod a { struct B; }\n");
        let scope = FileScope::of(&file).unwrap();
        assert_eq!(scope.imports().len(), 1);
        assert_eq!(scope.modules_at(3), None);
    }

    /// A file whose only syntax error is in what no reader asks for has its
    /// facts, one that does not even lex has none.
    #[test]
    fn a_broken_file_has_the_facts_that_can_be_read() {
        let (_dir, file) = file_with("struct A { a: }\nuse m::B as C;\nfn f() { let = ; }\n");
        let facts = of(&file).unwrap();
        assert_eq!(facts.names.imports.len(), 1);
        assert_eq!(facts.fns.len(), 1);
        assert!(facts.routes.is_some());
        let (_dir, file) = file_with("use m::B as C;\nfn f() { \"\n");
        assert_eq!(*of(&file).unwrap(), FileFacts::default());
    }
}
