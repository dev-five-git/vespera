//! `serde_json::Map` leaves of the Schema assertions (sidecar of
//! `schema_assertions`).

use std::borrow::Cow;
use std::cell::{LazyCell, RefCell};
use std::path::{Path, PathBuf};

use syn::Type;
use syn::visit::Visit;
use syn::visit_mut::{self, VisitMut};

use crate::parser::schema::rewrite_attribute_types;
use crate::schema_macro::{file_cache, is_crate_local_root, is_extern_crate};

/// The bare names the call-site file imports from serde_json / SeaORM (see
/// [`BareNames`]), read on first use (a derive without a bare leaf reads no file).
pub(super) type BareImports = LazyCell<BareNames, fn() -> BareNames>;

/// Which bare leaf names the call-site file binds to serde_json / SeaORM items.
#[derive(Clone, Copy, Default)]
pub(super) struct BareNames {
    /// `Map` (serde_json's object map).
    pub(super) map: bool,
    /// `JsonValue` (SeaORM's alias of `serde_json::Value`).
    pub(super) json_value: bool,
}

/// The lazy [`BareImports`] of one derive.
pub(super) fn bare_imports() -> BareImports {
    LazyCell::new(call_site_bare_names)
}

/// The call-site file's crate aliases: `(alias, crate)` for every
/// `use x::crate_name as alias;` / `extern crate crate_name as alias;` that
/// binds a serde_json or an `--extern` crate (read on first use, like
/// [`BareImports`]).
pub(super) type CrateAliasImport = LazyCell<Vec<(String, String)>, AliasReader>;

/// How a [`CrateAliasImport`] reads the call-site file (boxed: the tests hand it a captured list).
type AliasReader = Box<dyn FnOnce() -> Vec<(String, String)>>;

/// The lazy [`CrateAliasImport`] of one derive.
pub(super) fn crate_alias_import() -> CrateAliasImport {
    LazyCell::new(Box::new(call_site_crate_aliases) as AliasReader)
}

/// `leaf` with its root segment replaced by the crate it aliases in the
/// call-site file (`sj::Map` with `use vespera::serde_json as sj;` becomes
/// `vespera::serde_json::Map`), so the leaf classifiers see the crate. A bare
/// crate alias, an unaliased root and a non-path type come back unchanged; a
/// bare `std` / `core` item alias expands (see [`resolve_root`]).
pub(super) fn through_crate_alias(leaf: &Type, aliases: &[(String, String)]) -> Type {
    let Type::Path(type_path) = leaf else {
        return leaf.clone();
    };
    resolve_root(&type_path.path, aliases).map_or_else(
        || leaf.clone(),
        |path| {
            Type::Path(syn::TypePath {
                path,
                ..type_path.clone()
            })
        },
    )
}

/// `path` with its root segment replaced by the crate `aliases` names for it;
/// `None` when the root is no alias. A single-segment path expands only when
/// the alias names a `std` / `core` item (`use std::collections::HashMap as
/// Map;` makes a bare `Map` the item); a bare crate alias (`sj`) stays.
pub(super) fn resolve_root(path: &syn::Path, aliases: &[(String, String)]) -> Option<syn::Path> {
    let segments = &path.segments;
    let root = segments.first()?;
    let (_, target) = aliases
        .iter()
        .find(|(alias, _)| root.ident == alias.as_str())?;
    if segments.len() < 2 && !is_std_item_path(target) {
        return None;
    }
    let span = root.ident.span();
    // The root's own generic arguments (`Map<String, u8>`) belong to the item the
    // root now names, so they move onto the target's last segment.
    let mut head: Vec<syn::PathSegment> = target
        .split("::")
        .map(|part| syn::PathSegment::from(target_ident(part, span)))
        .collect();
    if let Some(last) = head.last_mut() {
        last.arguments = root.arguments.clone();
    }
    let mut resolved = path.clone();
    resolved.segments = head
        .into_iter()
        .chain(segments.iter().skip(1).cloned())
        .collect();
    Some(resolved)
}

/// Whether an alias target is a `std` / `core` item path (`std::time::Duration`,
/// not a bare crate name such as `std` or `serde_json`).
fn is_std_item_path(target: &str) -> bool {
    target.contains("::") && (target.starts_with("std::") || target.starts_with("core::"))
}

/// `ty` with every root that aliases a `std` / `core` item rewritten to that
/// item's path, so the leaf walker and the builtin / phantom checks read the
/// std type (`Map<String, u8>` with `use std::collections::HashMap as Map;`
/// is walked as `HashMap<String, u8>`). Crate aliases stay as written.
pub(super) fn expand_std_aliases(ty: &Type, aliases: &[(String, String)]) -> Type {
    let std_items: Vec<(String, String)> = aliases
        .iter()
        .filter(|(_, target)| is_std_item_path(target))
        .cloned()
        .collect();
    let mut expanded = ty.clone();
    AliasRewriter(&std_items).visit_type_mut(&mut expanded);
    expanded
}

/// The identifier of one `::`-separated part of an alias target. A raw use
/// segment (`use std::r#try as t`) is stored with its `r#` prefix, which
/// `Ident::new` rejects (a panic in the derive), so it is a raw identifier.
fn target_ident(part: &str, span: proc_macro2::Span) -> syn::Ident {
    part.strip_prefix("r#").map_or_else(
        || syn::Ident::new(part, span),
        |raw| syn::Ident::new_raw(raw, span),
    )
}

/// `path` with its root replaced by the crate a call-site alias names, as
/// `resolve_path_with` against the call-site file's aliases. The type-schema
/// conversion reads `sj::Map` (`use vespera::serde_json as sj;`) as serde_json's.
pub fn call_site_path(path: &syn::Path) -> Cow<'_, syn::Path> {
    resolve_path_with(path, &call_site_crate_aliases())
}

/// `input` with every type path whose root the file at `file` aliases rewritten
/// to the crate (or `std` item) it names. The derive stores the item's text and
/// the `vespera!` expansion parses it in whichever file that is, so its paths
/// must already name what the declaring file meant (R82-P4-L1).
pub fn resolve_file_aliases(input: &mut syn::DeriveInput, file: Option<&Path>) {
    // A type parameter of the derived item shadows a file alias of its name
    // (`struct Holder<Map> { m: Map }`), so that `Map` is not rewritten (R95-MR4-L1).
    let params: Vec<String> = input
        .generics
        .type_params()
        .map(|param| param.ident.to_string())
        .collect();
    let mut aliases = memoized_crate_aliases(file);
    aliases.retain(|(alias, _)| !params.contains(alias));
    let mut rewriter = AliasRewriter(&aliases);
    rewriter.visit_derive_input_mut(input);
}

/// Replaces the aliased root of every type path (see [`resolve_file_aliases`]).
struct AliasRewriter<'a>(&'a [(String, String)]);

impl VisitMut for AliasRewriter<'_> {
    fn visit_type_path_mut(&mut self, type_path: &mut syn::TypePath) {
        if let Some(resolved) = resolve_root(&type_path.path, self.0) {
            // `<T as sj::Tr>::X`: `position` counts the trait path's segments, so
            // a root that grew into more segments moves it along (never shrinks:
            // a target has at least one segment).
            let grown = resolved.segments.len() - type_path.path.segments.len();
            if let Some(qself) = type_path.qself.as_mut() {
                qself.position += grown;
            }
            type_path.path = resolved;
        }
        visit_mut::visit_type_path_mut(self, type_path);
    }

    /// A trait bound's path (`T: sj::Trait`, `dyn sj::Trait`, `impl sj::Trait`)
    /// is not a `TypePath`, so it is resolved here; its generic arguments are
    /// visited by the default walk, and each type there goes through
    /// `visit_type_path_mut` once.
    fn visit_trait_bound_mut(&mut self, bound: &mut syn::TraitBound) {
        if let Some(resolved) = resolve_root(&bound.path, self.0) {
            bound.path = resolved;
        }
        visit_mut::visit_trait_bound_mut(self, bound);
    }

    /// The types a `#[schema(..)]` / `#[serde(..)]` list carries
    /// (`value_type = sj::Value`, `into = "sj::Dto"`) are stored as tokens the
    /// `vespera!` expansion re-parses, so they are rewritten like the type tree.
    fn visit_attribute_mut(&mut self, attr: &mut syn::Attribute) {
        let aliases = self.0;
        rewrite_attribute_types(std::slice::from_mut(attr), &|ty: &Type| {
            let mut ty = ty.clone();
            AliasRewriter(aliases).visit_type_mut(&mut ty);
            ty
        });
    }
}

/// [`call_site_path`] with the crate `aliases` given: borrowed when `path`
/// has no aliased root.
pub(super) fn resolve_path_with<'a>(
    path: &'a syn::Path,
    aliases: &[(String, String)],
) -> Cow<'a, syn::Path> {
    resolve_root(path, aliases).map_or_else(|| Cow::Borrowed(path), Cow::Owned)
}

/// `serde_json::Map` (any path through a `serde_json` segment, `vespera`
/// re-export and the `serde_json::map::Map` module path included, but not one
/// rooted at `crate` / `self` / `super`, which names this crate's own module):
/// documented as a JSON object by the type-schema conversion
/// (`json_paths::is_serde_json_map_path`, the same rule), so it is exempt like
/// the `Value` leaf. A bare `Map` is that type only when the call-site file
/// imports it from serde_json under the same name (`use serde_json::Map;` or
/// `use serde_json::Map as Map;`, possibly inside a `{..}` group or an inline
/// module): otherwise it is a user type of that name
/// and keeps its `Schema` assertion (a forgotten derive is a build break, not a
/// silent `{"type": "object"}`).
pub(super) fn is_serde_json_map_leaf(ty: &Type, bare: &BareImports) -> bool {
    let Type::Path(type_path) = ty else {
        return false;
    };
    let segments = &type_path.path.segments;
    if segments.last().is_none_or(|last| last.ident != "Map") {
        return false;
    }
    if segments.len() == 1 {
        bare.map
    } else {
        !segments
            .first()
            .is_some_and(|root| is_crate_local_root(&root.ident.to_string()))
            && segments
                .iter()
                .rev()
                .skip(1)
                .any(|segment| segment.ident == "serde_json")
    }
}

/// The call-site file's crate aliases (see [`CrateAliasImport`]).
fn call_site_crate_aliases() -> Vec<(String, String)> {
    let file = proc_macro2::Span::call_site().local_file();
    memoized_crate_aliases(file.as_deref())
}

/// The memo's entry: a file, its fingerprint (modification time and length,
/// as the file cache keys its own entries) and its aliases.
type AliasMemo = Option<(
    PathBuf,
    Option<file_cache::FileFingerprint>,
    Vec<(String, String)>,
)>;

thread_local! {
    /// The last call-site file's crate aliases, with its path and fingerprint: the
    /// conversion asks for them on every multi-segment path, and a long-lived
    /// proc-macro server may see the file edited.
    static ALIAS_MEMO: RefCell<AliasMemo> = const { RefCell::new(None) };
}

/// [`call_site_crate_aliases`] for the file at `path`, read once per path and
/// file fingerprint (`None`: no file is known). The fingerprint is the file
/// cache's own mtime + length pair, so an edit that keeps the mtime on a
/// coarse-timestamp filesystem and changes the length is seen (R80-MR4-L1).
pub(super) fn memoized_crate_aliases(path: Option<&Path>) -> Vec<(String, String)> {
    let Some(path) = path else {
        return Vec::new();
    };
    let fingerprint = file_cache::get_file_fingerprint(path);
    ALIAS_MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        if let Some((cached, cached_fingerprint, aliases)) = memo.as_ref()
            && cached == path
            && *cached_fingerprint == fingerprint
        {
            return aliases.clone();
        }
        let aliases = crate_aliases_at(Some(path));
        *memo = Some((path.to_path_buf(), fingerprint, aliases.clone()));
        aliases
    })
}

/// [`call_site_crate_aliases`] for the file at `path` (`None`: no file is known).
pub(super) fn crate_aliases_at(path: Option<&Path>) -> Vec<(String, String)> {
    path.and_then(file_cache::get_parsed_file)
        .map(|file| {
            let mut collector = UseCollector::default();
            collector.visit_file(&file);
            collector.crate_aliases()
        })
        .unwrap_or_default()
}

/// The bare names the file the derive is expanded in imports from serde_json /
/// SeaORM.
fn call_site_bare_names() -> BareNames {
    let file = proc_macro2::Span::call_site().local_file();
    bare_names_at(file.as_deref())
}

/// [`call_site_bare_names`] for the file at `path` (`None`: no file is known,
/// as in a unit test, so nothing is imported).
pub(super) fn bare_names_at(path: Option<&Path>) -> BareNames {
    path.and_then(file_cache::get_parsed_file)
        .map_or_else(BareNames::default, |file| {
            let mut collector = UseCollector::default();
            collector.visit_file(&file);
            BareNames {
                map: collector.imports_serde_json_map(),
                json_value: collector.imports_json_value(),
            }
        })
}

/// What one `use` / `extern crate` binding brings into scope.
enum Binding {
    /// `a::b` binds `b`.
    Name(String),
    /// `a::b as c` binds `c`; `name` is the original last segment.
    Rename { name: String, alias: String },
    /// `a::*`.
    Glob,
}

/// Every binding of a file, with the path segments above it.
#[derive(Default)]
struct UseCollector {
    bindings: Vec<(Vec<String>, Binding)>,
    /// The type, trait and module items the file declares (`struct Map`,
    /// `mod Map`, ...), at any depth.
    declared: Vec<String>,
}

impl UseCollector {
    /// The `(alias, target)` pairs of the renames that bind a serde_json, an
    /// `--extern` crate or a `std` / `core` item. The target is the crate name,
    /// or the whole `std::time` style path of a `std` / `core` item (`use
    /// std::time as st;` gives `("st", "std::time")`). A path rooted at `crate` /
    /// `self` / `super` names a module of this crate, never an external one.
    /// An alias the file also declares as an item is left out (R95-MR4-L1): the
    /// scan is file-wide, so a `use std::collections::HashMap as Map;` in one
    /// module must not rewrite a `Map` the file declares elsewhere.
    fn crate_aliases(&self) -> Vec<(String, String)> {
        self.bindings
            .iter()
            .filter_map(|(path, binding)| match binding {
                Binding::Rename { name, alias }
                    if !crate_rooted(path) && !self.declared.contains(alias) =>
                {
                    alias_target(path, name).map(|target| (alias.clone(), target))
                }
                _ => None,
            })
            .collect()
    }

    /// Whether the file may bind the name `Map` to serde_json's.
    ///
    /// A glob (`use x::*;`) counts: a prelude re-exports `Map` through one that
    /// the scanner cannot follow, so globs stay lenient. A rename to another name
    /// (`use serde_json::Map as Json;`) does not count: that spelling is not the
    /// bare `Map` leaf, while a same-name rename (`use serde_json::Map as Map;`)
    /// binds it and does. A crate alias (`use serde_json as sj;`, `extern crate
    /// serde_json as sj;`) makes a `sj::Map` import a serde_json one.
    fn imports_serde_json_map(&self) -> bool {
        let mut serde_json_names = vec!["serde_json"];
        serde_json_names.extend(
            self.bindings
                .iter()
                .filter_map(|(path, binding)| match binding {
                    Binding::Rename { name, alias }
                        if name == "serde_json" && !crate_rooted(path) =>
                    {
                        Some(alias.as_str())
                    }
                    _ => None,
                }),
        );
        self.bindings.iter().any(|(path, binding)| {
            let bound = match binding {
                Binding::Glob => return true,
                Binding::Name(name) => name,
                // `a::Map as Map` binds the bare `Map` too; `a::Map as Json` does not.
                Binding::Rename { name, alias } if name == alias => name,
                Binding::Rename { .. } => return false,
            };
            bound == "Map"
                && !crate_rooted(path)
                && path
                    .iter()
                    .any(|segment| serde_json_names.contains(&segment.as_str()))
        })
    }

    /// Whether the file may bind the bare `JsonValue` to SeaORM's alias of
    /// `serde_json::Value`: `use sea_orm::JsonValue;`, `use
    /// sea_orm::prelude::JsonValue;`, `use serde_json::Value as JsonValue;`,
    /// or a glob (lenient, as for `Map`). A user `JsonValue` imported from a
    /// module of this crate, or never imported, is not the alias.
    fn imports_json_value(&self) -> bool {
        self.bindings.iter().any(|(path, binding)| {
            let external = !crate_rooted(path)
                && path
                    .iter()
                    .any(|segment| segment == "sea_orm" || segment == "serde_json");
            match binding {
                Binding::Glob => true,
                Binding::Name(name) => name == "JsonValue" && external,
                Binding::Rename { name, alias } => {
                    alias == "JsonValue" && external && (name == "JsonValue" || name == "Value")
                }
            }
        })
    }
}

/// Whether a `use` path starts at `crate` / `self` / `super` (a module of this
/// crate, see [`is_crate_local_root`](crate::schema_macro::is_crate_local_root)).
fn crate_rooted(path: &[String]) -> bool {
    path.first().is_some_and(|root| is_crate_local_root(root))
}

/// The target a `use path::name as alias;` rename gives the alias, `None` when
/// it binds neither serde_json, an `--extern` crate nor a `std` / `core` item.
/// A `std` / `core` item keeps its whole path, so `resolve_root` can expand it.
/// Any other crate keeps the path it is reached by (`vespera::serde_json`,
/// `vespera::chrono`): the stored text is re-emitted in a crate that may depend
/// only on vespera, where the bare `serde_json` / `chrono` does not resolve
/// (R83-AL-1). Only a bare `use serde_json as sj;` or `extern crate` names the
/// crate itself.
fn alias_target(path: &[String], name: &str) -> Option<String> {
    let std_root = |root: &str| root == "std" || root == "core";
    if path.first().is_some_and(|root| std_root(root)) {
        Some(format!("{}::{name}", path.join("::")))
    } else if name == "serde_json" || is_extern_crate(name) || std_root(name) {
        let segments: Vec<&str> = path
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(name))
            .collect();
        Some(segments.join("::"))
    } else {
        None
    }
}

impl<'ast> Visit<'ast> for UseCollector {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let declared = match item {
            syn::Item::Struct(item) => Some(&item.ident),
            syn::Item::Enum(item) => Some(&item.ident),
            syn::Item::Union(item) => Some(&item.ident),
            syn::Item::Type(item) => Some(&item.ident),
            syn::Item::Trait(item) => Some(&item.ident),
            syn::Item::Mod(item) => Some(&item.ident),
            _ => None,
        };
        self.declared.extend(declared.map(ToString::to_string));
        syn::visit::visit_item(self, item);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        flatten_use_tree(&item.tree, &mut Vec::new(), &mut self.bindings);
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        if let Some((_, alias)) = &item.rename {
            self.bindings.push((
                Vec::new(),
                Binding::Rename {
                    name: item.ident.to_string(),
                    alias: alias.to_string(),
                },
            ));
        }
    }
}

/// Appends every binding of `tree` to `out`, each with the segments above it
/// (`prefix` is the segments above `tree` and is restored on return).
fn flatten_use_tree(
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

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn parse_ty(src: &str) -> Type {
        syn::parse_str::<Type>(src).expect("valid type")
    }

    /// A lazy import that must never be read: qualified spellings decide alone.
    fn unread() -> BareImports {
        LazyCell::new(|| panic!("a qualified path does not read the file"))
    }

    /// A bare-name import that holds both names.
    fn imported() -> BareImports {
        LazyCell::new(|| BareNames {
            map: true,
            json_value: true,
        })
    }

    fn not_imported() -> BareImports {
        LazyCell::new(BareNames::default)
    }

    /// A crate-alias import that already holds `aliases`.
    fn aliased(aliases: &[(&str, &str)]) -> CrateAliasImport {
        let owned: Vec<(String, String)> = aliases
            .iter()
            .map(|(alias, name)| ((*alias).to_string(), (*name).to_string()))
            .collect();
        LazyCell::new(Box::new(move || owned.clone()) as AliasReader)
    }

    fn crate_aliases_of(src: &str) -> Vec<(String, String)> {
        let file: syn::File = syn::parse_str(src).expect("valid file");
        let mut collector = UseCollector::default();
        collector.visit_file(&file);
        collector.crate_aliases()
    }

    #[rstest]
    #[case::crate_alias("use vespera::serde_json as sj;", &[("sj", "vespera::serde_json")])]
    #[case::self_alias_in_group("use vespera::serde_json::{self as sj};", &[("sj", "vespera::serde_json")])]
    #[case::crate_root_alias("use serde_json as sj;", &[("sj", "serde_json")])]
    #[case::extern_crate_alias("extern crate serde_json as sj;", &[("sj", "serde_json")])]
    #[case::crate_rooted_alias("use crate::serde_json as sj;", &[])]
    #[case::user_module_alias("use vespera::models as m;", &[])]
    #[case::plain_import("use serde_json::Map;", &[])]
    #[case::crate_rooted_serde_json_alias("use crate::serde_json as sj;", &[])]
    #[case::self_rooted_extern_alias("use self::serde_json::{self as sj};", &[])]
    #[case::std_module_alias("use std::time as st;", &[("st", "std::time")])]
    #[case::core_module_in_group("use core::{time as ct};", &[("ct", "core::time")])]
    #[case::std_root_alias("use std as s;", &[("s", "std")])]
    #[case::std_module_self_alias("use std::time::{self as t};", &[("t", "std::time")])]
    #[case::std_root_self_alias("use std::{self as s};", &[("s", "std")])]
    #[case::std_item_alias("use std::time::Duration as D;", &[("D", "std::time::Duration")])]
    #[case::crate_rooted_std_alias("use crate::std::time as st;", &[])]
    // R95-MR4-L1: an alias the file declares as an item of its own is not an alias.
    #[case::std_alias_of_a_declared_struct(
        "use std::collections::HashMap as Map;\nstruct Map { v: u8 }",
        &[]
    )]
    #[case::std_alias_of_a_declared_module_at_depth(
        "use std::collections::HashMap as Map;\nmod other { mod Map {} }",
        &[]
    )]
    #[case::std_alias_beside_other_declarations(
        "use std::collections::HashMap as Map;\nmod other { enum E {} union U { a: u8 } type T = u8; trait Tr {} }",
        &[("Map", "std::collections::HashMap")]
    )]
    fn crate_aliases_bind_serde_json_extern_and_std_items(
        #[case] src: &str,
        #[case] expected: &[(&str, &str)],
    ) {
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(alias, name)| ((*alias).to_string(), (*name).to_string()))
            .collect();
        assert_eq!(crate_aliases_of(src), expected, "{src}");
    }

    /// A raw-ident use segment (`use std::r#try as t`) is stored as `r#try`
    /// in the alias target: the rewrite names the raw identifier instead of
    /// panicking in `Ident::new` (round-85 MR4-L2).
    #[test]
    fn resolve_names_a_raw_ident_segment_of_an_alias_target() {
        let aliases = aliased(&[("t", "std::r#try")]);
        let resolved = through_crate_alias(&parse_ty("t::Foo"), &aliases);
        assert_eq!(
            quote::quote!(#resolved).to_string().replace(' ', ""),
            "std::r#try::Foo"
        );
    }

    /// The qualified self's `position` follows the root it sits in: in
    /// `<T as sj::Tr>::X` the trait path is `sj::Tr`, which grows to
    /// `vespera::serde_json::Tr`, so `as` must still bound the whole trait path
    /// (round-85 MR4-L2 nit).
    #[test]
    fn alias_rewrite_moves_the_qualified_self_position_with_a_grown_root() {
        let mut ty = parse_ty("<T as sj::Tr>::X");
        let aliases = vec![("sj".to_string(), "vespera::serde_json".to_string())];
        AliasRewriter(&aliases).visit_type_mut(&mut ty);
        let out = quote::quote!(#ty).to_string();
        assert!(out.contains("as vespera :: serde_json :: Tr >"), "{out}");
    }

    /// Every aliased root the stored derive text names is rewritten: a type
    /// inside a `#[schema(..)]` token list, a trait bound (generic, `where`,
    /// `dyn`) and a plain field type alike (R83-MR4-2). The text is re-parsed in
    /// whichever file the `vespera!` expansion sits in, so none may keep `sj`.
    #[test]
    fn resolve_rewrites_attribute_tokens_and_trait_bounds() {
        let mut input: syn::DeriveInput = syn::parse_quote! {
            struct S<T: sj::Trait> where T: sj::Other {
                #[schema(value_type = sj::Value)]
                v: u8,
                #[serde(into = "sj::Dto")]
                w: u8,
                d: Box<dyn sj::Trait>,
                t: T,
            }
        };
        let aliases = vec![("sj".to_string(), "serde_json".to_string())];
        AliasRewriter(&aliases).visit_derive_input_mut(&mut input);
        let out = quote::ToTokens::to_token_stream(&input).to_string();
        assert!(out.contains("T : serde_json :: Trait"), "{out}");
        assert!(out.contains("T : serde_json :: Other"), "{out}");
        assert!(out.contains("dyn serde_json :: Trait"), "{out}");
        assert!(out.contains("value_type = serde_json :: Value"), "{out}");
        assert!(out.contains("into = \"serde_json :: Dto\""), "{out}");
        assert!(!out.contains("sj"), "{out}");
    }

    #[rstest]
    #[case::value_through_alias("sj::Value", "serde_json::Value")]
    #[case::map_through_alias("sj::Map<String, u8>", "serde_json::Map<String,u8>")]
    #[case::unaliased_root("chrono::Utc", "chrono::Utc")]
    #[case::bare_alias_name("sj", "sj")]
    fn through_crate_alias_renames_the_root(#[case] src: &str, #[case] expected: &str) {
        let aliases = aliased(&[("sj", "serde_json")]);
        let resolved = through_crate_alias(&parse_ty(src), &aliases);
        assert_eq!(
            quote::quote!(#resolved).to_string().replace(' ', ""),
            expected
        );
    }

    #[test]
    fn through_crate_alias_leaves_a_non_path_type_alone() {
        let aliases = aliased(&[("sj", "serde_json")]);
        let tuple = parse_ty("(sj::Value, u8)");
        let resolved = through_crate_alias(&tuple, &aliases);
        assert_eq!(
            quote::quote!(#resolved).to_string(),
            quote::quote!(#tuple).to_string()
        );
    }

    #[test]
    fn serde_json_map_is_exempt_through_any_serde_json_path() {
        let unread = unread();
        assert!(is_serde_json_map_leaf(
            &parse_ty("serde_json::Map<String, u8>"),
            &unread
        ));
        assert!(is_serde_json_map_leaf(
            &parse_ty("vespera::serde_json::Map<String, serde_json::Value>"),
            &unread
        ));
        assert!(is_serde_json_map_leaf(
            &parse_ty("::serde_json::Map"),
            &unread
        ));
        assert!(is_serde_json_map_leaf(
            &parse_ty("serde_json::map::Map<String, u8>"),
            &unread
        ));
        assert!(!is_serde_json_map_leaf(&parse_ty("foo::Map"), &unread));
        // A `serde_json` segment under `crate` / `self` / `super` is a module of
        // the call-site crate, not the external crate.
        assert!(!is_serde_json_map_leaf(
            &parse_ty("crate::serde_json::Map<String, u8>"),
            &unread
        ));
        assert!(!is_serde_json_map_leaf(
            &parse_ty("self::serde_json::Map"),
            &unread
        ));
        assert!(!is_serde_json_map_leaf(
            &parse_ty("super::serde_json::Map"),
            &unread
        ));
        assert!(!is_serde_json_map_leaf(
            &parse_ty("&serde_json::Map"),
            &unread
        ));
    }

    #[test]
    fn bare_map_is_exempt_only_when_the_file_imports_it() {
        assert!(is_serde_json_map_leaf(
            &parse_ty("Map<String, u8>"),
            &imported()
        ));
        assert!(!is_serde_json_map_leaf(
            &parse_ty("Map<String, u8>"),
            &not_imported()
        ));
    }

    #[test]
    fn bare_imports_read_no_file_without_a_call_site() {
        // Unit tests have no call-site file, so no import is found.
        let bare = bare_imports();
        assert!(!bare.map && !bare.json_value);
    }

    /// A bare `std` / `core` item alias expands to the item (its generic
    /// arguments move onto it); a bare crate alias and an unaliased name stay.
    #[rstest::rstest]
    #[case::std_item_with_arguments(
        "Map<String, u8>",
        "std :: collections :: HashMap < String , u8 >"
    )]
    #[case::std_item("D", "std :: time :: Duration")]
    #[case::bare_crate_alias("sj", "sj")]
    #[case::crate_alias_path("sj::Map", "serde_json :: Map")]
    #[case::unaliased("Other", "Other")]
    fn bare_alias_expands_only_to_a_std_item(#[case] src: &str, #[case] expected: &str) {
        let aliases = [
            ("Map".to_string(), "std::collections::HashMap".to_string()),
            ("D".to_string(), "std::time::Duration".to_string()),
            ("sj".to_string(), "serde_json".to_string()),
        ];
        let resolved = through_crate_alias(&parse_ty(src), &aliases);
        assert_eq!(quote::quote!(#resolved).to_string(), expected);
    }

    /// `expand_std_aliases` rewrites a std alias anywhere in the type and leaves a
    /// crate alias as written.
    #[test]
    fn expand_std_aliases_rewrites_nested_std_aliases_only() {
        let aliases = [
            ("Map".to_string(), "std::collections::HashMap".to_string()),
            ("sj".to_string(), "serde_json".to_string()),
        ];
        let expanded = expand_std_aliases(&parse_ty("Vec<Map<sj::Key, u8>>"), &aliases);
        assert_eq!(
            quote::quote!(#expanded).to_string(),
            "Vec < std :: collections :: HashMap < sj :: Key , u8 > >"
        );
    }

    #[test]
    fn resolve_path_with_renames_only_an_aliased_root() {
        let aliases = [("sj".to_string(), "serde_json".to_string())];
        let sj_path: syn::Path = syn::parse_str("sj::Map").unwrap();
        let resolved = resolve_path_with(&sj_path, &aliases);
        assert!(matches!(resolved, Cow::Owned(_)));
        assert_eq!(quote::quote!(#resolved).to_string(), "serde_json :: Map");
        let plain: syn::Path = syn::parse_str("chrono::Utc").unwrap();
        assert!(matches!(
            resolve_path_with(&plain, &aliases),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn std_module_alias_expands_to_the_whole_module_path() {
        // `use std::time as st;` binds a module: `st::Duration` is std's Duration.
        let aliases = crate_aliases_of("use std::time as st;");
        let duration = parse_ty("st::Duration");
        let resolved = through_crate_alias(&duration, &aliases);
        assert_eq!(
            quote::quote!(#resolved).to_string().replace(' ', ""),
            "std::time::Duration"
        );
    }

    /// R82-P4-L1: the derive rewrites the aliased roots of its field types to
    /// the crates they name in the file that declares the struct; a root the
    /// file does not alias is kept.
    #[test]
    fn resolve_file_aliases_rewrites_the_declaring_files_roots() {
        let path = std::env::temp_dir().join(format!("vespera-resolve-{}.rs", std::process::id()));
        std::fs::write(
            &path,
            "use vespera::serde_json as sj;\nuse std::time as st;\n",
        )
        .unwrap();
        let mut input: syn::DeriveInput = syn::parse_str(
            "struct Page { extra: Option<sj::Map<String, st::Duration>>, plain: chrono::Utc }",
        )
        .unwrap();
        resolve_file_aliases(&mut input, Some(&path));
        std::fs::remove_file(&path).unwrap();
        let text = quote::quote!(#input).to_string().replace(' ', "");
        assert!(
            text.contains("vespera::serde_json::Map<String,std::time::Duration>"),
            "{text}"
        );
        assert!(text.contains("chrono::Utc"), "{text}");
    }

    /// R95-MR4-L1: a type parameter of the derived item named like a std alias
    /// of the file stays the parameter (the stored definition would otherwise
    /// lose it), while the same name outside the generics is still rewritten.
    #[test]
    fn resolve_file_aliases_keeps_a_generic_parameter_named_like_a_std_alias() {
        let path = std::env::temp_dir().join(format!("vespera-generic-{}.rs", std::process::id()));
        std::fs::write(&path, "use std::collections::HashMap as Map;\n").unwrap();
        let mut generic: syn::DeriveInput =
            syn::parse_str("struct Holder<Map> { m: Map }").unwrap();
        let mut plain: syn::DeriveInput = syn::parse_str("struct Page { m: Map }").unwrap();
        resolve_file_aliases(&mut generic, Some(&path));
        resolve_file_aliases(&mut plain, Some(&path));
        std::fs::remove_file(&path).unwrap();
        let generic = quote::quote!(#generic).to_string().replace(' ', "");
        let plain = quote::quote!(#plain).to_string().replace(' ', "");
        assert!(generic.contains("m:Map"), "{generic}");
        assert!(!generic.contains("HashMap"), "{generic}");
        assert!(plain.contains("std::collections::HashMap"), "{plain}");
    }

    /// The memo answers a file's aliases from its path and mtime: a second
    /// call on the same file is a hit, another file is read on its own.
    #[test]
    fn memoized_crate_aliases_are_keyed_by_file() {
        let dir = std::env::temp_dir();
        let with_alias = dir.join(format!("vespera-memo-{}-a.rs", std::process::id()));
        let without = dir.join(format!("vespera-memo-{}-b.rs", std::process::id()));
        std::fs::write(&with_alias, "use vespera::serde_json as sj;\n").unwrap();
        std::fs::write(&without, "use crate::game::Map;\n").unwrap();
        let expected = vec![("sj".to_string(), "vespera::serde_json".to_string())];
        assert_eq!(memoized_crate_aliases(Some(&with_alias)), expected);
        assert_eq!(memoized_crate_aliases(Some(&with_alias)), expected);
        assert_eq!(memoized_crate_aliases(Some(&without)), Vec::new());
        assert_eq!(memoized_crate_aliases(None), Vec::new());
        std::fs::remove_file(&with_alias).unwrap();
        std::fs::remove_file(&without).unwrap();
    }

    /// R80-MR4-L1: an edit that changes the length but restores the mtime (a
    /// coarse-timestamp filesystem, a `cp -p`) is not answered from the memo.
    #[test]
    fn memoized_crate_aliases_notice_an_edit_that_keeps_the_mtime() {
        let path = std::env::temp_dir().join(format!("vespera-memo-{}-c.rs", std::process::id()));
        std::fs::write(&path, "use vespera::serde_json as sj;\n").unwrap();
        let original = std::fs::metadata(&path).unwrap().modified().unwrap();
        file_cache::bump_epoch();
        let before = vec![("sj".to_string(), "vespera::serde_json".to_string())];
        assert_eq!(memoized_crate_aliases(Some(&path)), before);

        std::fs::write(&path, "use vespera::serde_json as renamed;\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(original)
            .unwrap();
        file_cache::bump_epoch();
        let after = vec![("renamed".to_string(), "vespera::serde_json".to_string())];
        assert_eq!(memoized_crate_aliases(Some(&path)), after);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn crate_alias_import_reads_no_file_without_a_call_site() {
        // Unit tests have no call-site file, so no alias is found.
        assert!(crate_alias_import().is_empty());
    }

    #[rstest]
    #[case::plain("use serde_json::Map;", true)]
    #[case::group("use serde_json::{Map, Value};", true)]
    #[case::re_export("use vespera::serde_json::Map;", true)]
    #[case::leading_colons("use ::serde_json::Map;", true)]
    #[case::inline_module("mod models { use serde_json::Map; }", true)]
    #[case::user_map("use crate::game::Map;", false)]
    #[case::other_name_from_serde_json("use serde_json::Value;", false)]
    #[case::renamed("use serde_json::Map as Json;", false)]
    #[case::same_name_rename("use serde_json::Map as Map;", true)]
    #[case::same_name_rename_re_export("use vespera::serde_json::{Map as Map};", true)]
    #[case::same_name_rename_of_user_map("use crate::game::Map as Map;", false)]
    #[case::renamed_value_as_map("use serde_json::Value as Map;", false)]
    #[case::glob("use serde_json::*;", true)]
    #[case::glob_of_user_prelude("use crate::prelude::*;", true)]
    #[case::prelude_re_export("mod prelude { pub use serde_json::Map; }", true)]
    #[case::crate_alias("use serde_json as sj; use sj::Map;", true)]
    #[case::self_alias_in_group("use serde_json::{self as sj}; use sj::Map;", true)]
    #[case::self_alias_of_re_export("use vespera::serde_json::{self as sj}; use sj::Map;", true)]
    #[case::re_exported_crate_alias("use vespera::serde_json as sj; use sj::Map;", true)]
    #[case::extern_crate_alias("extern crate serde_json as sj; use sj::Map;", true)]
    #[case::crate_alias_of_other_name("use serde_json as sj; use sj::Value;", false)]
    #[case::unknown_alias("use sj::Map;", false)]
    #[case::extern_crate_without_alias("extern crate serde_json;", false)]
    #[case::crate_rooted_map("use crate::serde_json::Map;", false)]
    #[case::crate_rooted_group("use crate::serde_json::{Map, Value};", false)]
    #[case::self_rooted_map("use self::serde_json::Map;", false)]
    #[case::super_rooted_map("mod m { use super::serde_json::Map; }", false)]
    #[case::crate_rooted_same_name_rename("use crate::serde_json::Map as Map;", false)]
    #[case::crate_rooted_self_alias_then_map(
        "use crate::serde_json::{self as sj}; use sj::Map;",
        false
    )]
    #[case::crate_rooted_crate_alias_then_map("use crate::serde_json as sj; use sj::Map;", false)]
    #[case::fn_body("fn build() { use serde_json::Map; }", true)]
    #[case::block_body("fn build() { { use serde_json::Map; } }", true)]
    #[case::declared_out_of_line("mod models;", false)]
    #[case::not_a_use("struct Map;", false)]
    fn import_of_map_from_serde_json(#[case] src: &str, #[case] imports: bool) {
        let file: syn::File = syn::parse_str(src).expect("valid file");
        let mut collector = UseCollector::default();
        collector.visit_file(&file);
        assert_eq!(collector.imports_serde_json_map(), imports, "{src}");
    }

    /// The call-site file's crate aliases are read from the same file (the
    /// `use vespera::serde_json as sj;` line is found; no file gives none).
    #[test]
    fn call_site_file_crate_aliases_are_read() {
        let file =
            std::env::temp_dir().join(format!("vespera-crate-alias-{}.rs", std::process::id()));
        std::fs::write(
            &file,
            "use vespera::serde_json as sj;
",
        )
        .unwrap();
        assert_eq!(
            crate_aliases_at(Some(&file)),
            vec![("sj".to_string(), "vespera::serde_json".to_string())]
        );
        assert_eq!(crate_aliases_at(None), Vec::new());
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn call_site_file_is_read_for_its_import() {
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        let serde_file = dir.join(format!("vespera-map-leaf-{pid}-serde.rs"));
        let user_file = dir.join(format!("vespera-map-leaf-{pid}-user.rs"));
        std::fs::write(&serde_file, "use serde_json::Map;\n").unwrap();
        std::fs::write(&user_file, "use crate::game::Map;\n").unwrap();
        assert!(bare_names_at(Some(&serde_file)).map);
        assert!(!bare_names_at(Some(&user_file)).map);
        assert!(!bare_names_at(Some(&dir.join("missing.rs"))).map);
        assert!(!bare_names_at(None).map);
        std::fs::remove_file(&serde_file).unwrap();
        std::fs::remove_file(&user_file).unwrap();
    }

    /// The bare `JsonValue` import rules (see `imports_json_value`).
    #[rstest::rstest]
    #[case::sea_orm_import("use sea_orm::JsonValue;\n", true)]
    #[case::sea_orm_prelude_import("use sea_orm::prelude::JsonValue;\n", true)]
    #[case::serde_json_value_rename("use serde_json::Value as JsonValue;\n", true)]
    #[case::glob_is_lenient("use sea_orm::prelude::*;\n", true)]
    #[case::user_module_import("use crate::models::JsonValue;\n", false)]
    #[case::user_module_path_import("use models::JsonValue;\n", false)]
    #[case::other_rename("use sea_orm::JsonValue as Json;\n", false)]
    #[case::no_import("struct S;\n", false)]
    fn bare_json_value_import_follows_the_use_items(#[case] src: &str, #[case] imported: bool) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("call_site.rs");
        std::fs::write(&file, src).unwrap();
        assert_eq!(bare_names_at(Some(&file)).json_value, imported, "{src}");
    }
}
