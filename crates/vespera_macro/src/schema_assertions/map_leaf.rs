//! `serde_json::Map` leaves of the Schema assertions (sidecar of
//! `schema_assertions`).

use std::borrow::Cow;
use std::cell::{LazyCell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use proc_macro2::LineColumn;
use syn::Type;
use syn::visit::Visit;
use syn::visit_mut::{self, VisitMut};

use crate::parser::schema::rewrite_attribute_types;
use crate::schema_macro::cfg_eval::{compiled_out, undecided_cfg};
use crate::schema_macro::{file_cache, is_crate_local_root};
use use_tree::{
    alias_target, chain, crate_rooted, derives_schema, flatten_use_tree, is_ancestor_glob,
};

/// The derived item the call-site file is read for: its name and, when the
/// compiler gives one, the position of its name in the file. The position tells
/// it apart from a same-named item of another module (R99-S-1); without one, a
/// name declared in two modules is ambiguous and applies no alias.
#[derive(Clone)]
pub(super) struct DeriveSite {
    name: String,
    at: Option<LineColumn>,
}

impl DeriveSite {
    /// The site of the derive input `ident`, at its position in its file.
    pub(super) fn of(ident: &syn::Ident) -> Self {
        Self {
            name: ident.to_string(),
            at: Some(ident.span().start()),
        }
    }

    /// A site known by its name alone (no position). Only the tests name a
    /// derive without its position: the expansion always has one.
    #[cfg(test)]
    pub(super) fn named(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            at: None,
        }
    }
}

/// The bare names the call-site file imports from serde_json / SeaORM (see
/// [`BareNames`]), read on first use (a derive without a bare leaf reads no file).
pub(super) type BareImports = LazyCell<BareNames, Box<dyn FnOnce() -> BareNames>>;

/// Which bare leaf names the call-site file binds to serde_json / SeaORM items.
#[derive(Clone, Copy, Default)]
pub(super) struct BareNames {
    /// `Map` (serde_json's object map).
    pub(super) map: bool,
    /// `JsonValue` (SeaORM's alias of `serde_json::Value`).
    pub(super) json_value: bool,
}

/// The lazy [`BareImports`] of the derive of `ident`: only the bindings visible
/// in the module that declares it count (see [`UseCollector::visible_bindings`]).
pub(super) fn bare_imports(site: DeriveSite) -> BareImports {
    LazyCell::new(Box::new(move || call_site_bare_names(&site)))
}

/// The call-site file's crate aliases: `(alias, crate)` for every
/// `use x::crate_name as alias;` / `extern crate crate_name as alias;` that
/// binds a serde_json or an `--extern` crate (read on first use, like
/// [`BareImports`]).
pub(super) type CrateAliasImport = LazyCell<Vec<(String, String)>, AliasReader>;

/// How a [`CrateAliasImport`] reads the call-site file (boxed: the tests hand it a captured list).
type AliasReader = Box<dyn FnOnce() -> Vec<(String, String)>>;

/// The lazy [`CrateAliasImport`] of the derive of `ident`. A generic parameter of the derived
/// item named like an alias shadows it (`struct Holder<Text> { t: Text }` with
/// `use std::ffi::OsString as Text;`), so that alias is left out (R96-M4-L1). The
/// aliases are those visible in the module declaring `ident` (R97-MR4-M1).
pub(super) fn crate_alias_import(generics: &HashSet<String>, site: DeriveSite) -> CrateAliasImport {
    let generics = generics.clone();
    LazyCell::new(Box::new(move || {
        drop_generic_aliases(call_site_crate_aliases(Some(&site)), &generics)
    }) as AliasReader)
}

/// `aliases` without the ones named like one of the `generics`.
fn drop_generic_aliases(
    mut aliases: Vec<(String, String)>,
    generics: &HashSet<String>,
) -> Vec<(String, String)> {
    aliases.retain(|(alias, _)| !generics.contains(alias));
    aliases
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
    call_site_path_with(path, call_site_aliases)
}

/// The call-site file's aliases read by [`call_site_path`]: the file's own, or the
/// unit test's injected ones ([`with_test_call_site_aliases`]).
fn call_site_aliases() -> Vec<(String, String)> {
    #[cfg(test)]
    {
        if let Some(aliases) = TEST_CALL_SITE_ALIASES.with(|set| set.borrow().clone()) {
            return aliases;
        }
    }
    let file = proc_macro2::Span::call_site().local_file();
    memoized_collector(file.as_deref()).crate_aliases(None)
}

#[cfg(test)]
thread_local! {
    /// The unit test's call-site aliases, read in place of the file's (see
    /// [`with_test_call_site_aliases`]).
    static TEST_CALL_SITE_ALIASES: RefCell<Option<Vec<(String, String)>>> = const { RefCell::new(None) };
}

/// Runs `convert` with `aliases` as the call-site file's aliases: a unit test's
/// call site declares no file, so its alias rewrites are injected here.
#[cfg(test)]
pub fn with_test_call_site_aliases<T>(
    aliases: Vec<(String, String)>,
    convert: impl FnOnce() -> T,
) -> T {
    TEST_CALL_SITE_ALIASES.with(|set| *set.borrow_mut() = Some(aliases));
    let result = convert();
    TEST_CALL_SITE_ALIASES.with(|set| *set.borrow_mut() = None);
    result
}

/// [`call_site_path`] with the call-site file's aliases given by `aliases`, which
/// is read only outside a stored item.
fn call_site_path_with(
    path: &syn::Path,
    aliases: impl FnOnce() -> Vec<(String, String)>,
) -> Cow<'_, syn::Path> {
    // The text of a stored derive item was resolved in its own module when it
    // derived (`resolve_file_aliases`), wherever the `vespera!` call sits, so no
    // call-site alias applies to it. Matching the item by its name instead would
    // lend a same-named item's aliases to another file's text (R100-SCOPE-3).
    if DECLARING_ITEM.with(|current| current.borrow().is_some()) {
        return Cow::Borrowed(path);
    }
    resolve_path_with(path, &aliases())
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
    // Only the aliases visible where the derived item is declared apply (R97-MR4-M1).
    let collector = memoized_collector(file);
    let scopes = collector.scopes_of(&DeriveSite::of(&input.ident));
    let mut aliases = collector.crate_aliases(scopes.as_deref());
    aliases.retain(|(alias, _)| !params.contains(alias));
    let mut rewriter = AliasRewriter(&aliases);
    rewriter.visit_derive_input_mut(input);
    // A bare `Map` that the derive's own module imports from serde_json is stored
    // as the full `vespera::serde_json::Map`, so the conversion reads an object
    // whatever crate-wide component is named `Map` (R100-SCOPE-1). A bare
    // `JsonValue` is stored as the path its module imports it from (R101-SCOPE-3).
    if let Some(scopes) = scopes.as_deref() {
        if collector.binds_bare_map(scopes) {
            let map: syn::Path = syn::parse_quote!(vespera::serde_json::Map);
            let mut rewriter = bare_map::BareRewriter {
                params: &params,
                bare: "Map",
                target: &map,
            };
            rewriter.visit_derive_input_mut(input);
        }
        if let Some(json_value) = collector.bare_json_value_target(scopes) {
            let mut rewriter = bare_map::BareRewriter {
                params: &params,
                bare: "JsonValue",
                target: &json_value,
            };
            rewriter.visit_derive_input_mut(input);
        }
    }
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
/// module imports it from serde_json under the same name (`use serde_json::Map;`
/// or `use serde_json::Map as Map;`, possibly inside a `{..}` group or an inline
/// module, or through a serde_json glob that no item or explicit import of the
/// module shadows (R102-SCOPE-1); the stored text is
/// then pre-resolved to `vespera::serde_json::Map`, see
/// [`UseCollector::binds_bare_map`]):
/// otherwise it is a user type of that name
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

thread_local! {
    /// The derived item whose schema is being converted, see [`with_declaring_item`].
    static DECLARING_ITEM: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Restores the outer declaring item when dropped, so a panic inside
/// [`with_declaring_item`] cannot leave a stale item for later conversions.
struct DeclaringItemGuard(Option<String>);

impl Drop for DeclaringItemGuard {
    fn drop(&mut self) {
        let outer = self.0.take();
        DECLARING_ITEM.with(|current| *current.borrow_mut() = outer);
    }
}

/// Runs `convert` for the stored item `ident` (a derive's metadata text), whose
/// type paths were resolved in its own module when it derived, so
/// [`call_site_path`] leaves them alone inside it (R98-P4-L1, R100-SCOPE-3).
/// Nested items restore the outer one on return.
pub fn with_declaring_item<T>(ident: &str, convert: impl FnOnce() -> T) -> T {
    let _restore =
        DeclaringItemGuard(DECLARING_ITEM.with(|current| current.replace(Some(ident.to_owned()))));
    convert()
}

/// The call-site file's crate aliases (see [`CrateAliasImport`]): the ones
/// visible in the module declaring the derive `site`, or all of the file's when
/// `site` is `None` (a `schema_type!` path has no derive scope).
fn call_site_crate_aliases(site: Option<&DeriveSite>) -> Vec<(String, String)> {
    let file = proc_macro2::Span::call_site().local_file();
    let collector = memoized_collector(file.as_deref());
    let scopes = site.and_then(|site| collector.scopes_of(site));
    collector.crate_aliases(scopes.as_deref())
}

/// The memo's entry: a file, its fingerprint (modification time and length,
/// as the file cache keys its own entries) and its parsed bindings.
type CollectorMemo = Option<(
    PathBuf,
    Option<file_cache::FileFingerprint>,
    Rc<UseCollector>,
)>;

thread_local! {
    /// The last call-site file's bindings, with its path and fingerprint: the
    /// conversion asks for the aliases on every multi-segment path, and a long-lived
    /// proc-macro server may see the file edited.
    static COLLECTOR_MEMO: RefCell<CollectorMemo> = const { RefCell::new(None) };
}

/// The bindings of the file at `path`, read once per path and file fingerprint
/// (`None`: no file is known). The fingerprint is the file cache's own mtime +
/// length pair, so an edit that keeps the mtime on a coarse-timestamp filesystem
/// and changes the length is seen (R80-MR4-L1).
fn memoized_collector(path: Option<&Path>) -> Rc<UseCollector> {
    let Some(path) = path else {
        return Rc::default();
    };
    let fingerprint = file_cache::get_file_fingerprint(path);
    COLLECTOR_MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        if let Some((cached, cached_fingerprint, collector)) = memo.as_ref()
            && cached == path
            && *cached_fingerprint == fingerprint
        {
            return Rc::clone(collector);
        }
        let collector = Rc::new(collector_at(path));
        *memo = Some((path.to_path_buf(), fingerprint, Rc::clone(&collector)));
        collector
    })
}

/// The bindings of the file at `path` (empty when it cannot be read). Parsed with
/// the fallback forced, so each item's name carries its real position.
fn collector_at(path: &Path) -> UseCollector {
    let mut collector = UseCollector::default();
    if let Some(content) = file_cache::get_file_content(path) {
        let text = content.as_str();
        file_cache::with_fallback_parse(text.strip_prefix('\u{feff}').unwrap_or(text), |file| {
            collector.visit_file(file);
        });
    }
    collector
}

/// The file-wide crate aliases of the file at `path` (`None`: no file is known).
#[cfg(test)]
pub(super) fn memoized_crate_aliases(path: Option<&Path>) -> Vec<(String, String)> {
    memoized_collector(path).crate_aliases(None)
}

/// [`memoized_crate_aliases`] without the memo, for the file at `path`.
#[cfg(test)]
pub(super) fn crate_aliases_at(path: Option<&Path>) -> Vec<(String, String)> {
    path.map(collector_at)
        .unwrap_or_default()
        .crate_aliases(None)
}

/// The bare names the file the derive `site` is expanded in imports from
/// serde_json / SeaORM.
fn call_site_bare_names(site: &DeriveSite) -> BareNames {
    let file = proc_macro2::Span::call_site().local_file();
    bare_names_at(file.as_deref(), Some(site))
}

/// [`call_site_bare_names`] for the file at `path` (`None`: no file is known,
/// as in a unit test, so nothing is imported). The bindings count only in the
/// module declaring the derive `site` (all of the file's when `None`).
pub(super) fn bare_names_at(path: Option<&Path>, site: Option<&DeriveSite>) -> BareNames {
    let collector = memoized_collector(path);
    let scopes = site.and_then(|site| collector.scopes_of(site));
    BareNames {
        map: collector.imports_serde_json_map(scopes.as_deref()),
        json_value: collector.imports_json_value(scopes.as_deref()),
    }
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

/// A type, trait or module item the file declares (`struct Map`, `mod Map`, ...).
struct Declared {
    /// The module it sits in (`["db"]` inside `mod db { .. }`, empty at the top).
    scope: Vec<String>,
    name: String,
    /// The position of its name.
    at: LineColumn,
    /// Whether it derives `Schema` (see [`derives_schema`]).
    derives: bool,
}

/// A name a `#[cfg]` whose value is not decided here binds (an import or an item
/// of the same name), see [`UseCollector::undecided_shadow`].
struct GatedName {
    /// The scope it is written in.
    scope: Vec<String>,
    name: String,
    /// Whether its path is serde_json / SeaORM's (`use serde_json::Map;`): it binds
    /// the name the glob would bind, so it cannot make the glob's name undecided.
    external: bool,
    /// The item as written, for the diagnostic (`crate::models::Map`, `struct Map`).
    written: String,
}

/// Every binding of a file, with the path segments above it and the inline
/// module it sits in (`["db"]` inside `mod db { .. }`, empty at the top).
#[derive(Default)]
struct UseCollector {
    /// The inline modules enclosing the item being visited, then the block
    /// markers (`{block 3}`) of the fn / const / static bodies it sits in: rustc
    /// scopes a block's items to that block (see [`Self::visit_block`]).
    scope: Vec<String>,
    /// How many blocks the file has been visited through (the block markers' counter).
    blocks: usize,
    bindings: Vec<(Vec<String>, Binding, Vec<String>)>,
    /// The type, trait and module items the file declares, at any depth.
    declared: Vec<Declared>,
    /// The names bound under an undecided `#[cfg]` (see [`GatedName`]).
    gated: Vec<GatedName>,
}

impl UseCollector {
    /// The `(alias, target)` pairs of the renames that bind a serde_json, an
    /// `--extern` crate or a `std` / `core` item. The target is the crate name,
    /// or the whole `std::time` style path of a `std` / `core` item (`use
    /// std::time as st;` gives `("st", "std::time")`). A path rooted at `crate` /
    /// `self` / `super` names a module of this crate, never an external one.
    /// An alias the binding's own module also declares as an item is left out
    /// (R95-MR4-L1, scoped per module by R96-M4-L2): the scan is file-wide, so a
    /// `use std::collections::HashMap as Map;` in `mod db` must not rewrite a
    /// `Map` that `mod db` declares, while a `Map` declared by another module of
    /// the same file does not drop it.
    ///
    /// Only the bindings visible in `scopes` count (see [`Self::visible_bindings`]).
    fn crate_aliases(&self, scopes: Option<&[Vec<String>]>) -> Vec<(String, String)> {
        self.visible_bindings(scopes)
            .filter_map(|(path, binding, scope)| match binding {
                Binding::Rename { name, alias }
                    if !crate_rooted(path) && !self.declares(scope, alias) =>
                {
                    alias_target(path, name).map(|target| (alias.clone(), target))
                }
                _ => None,
            })
            .collect()
    }

    /// The module scopes the derive `site` is declared in, `None` when the file
    /// declares no item of that name (a derive expanded from a macro body). An
    /// item at the site's position is the derived item outright. Otherwise the
    /// modules whose item of that name carries `#[derive(Schema)]` are preferred
    /// (a sibling module's same-named struct without the derive is not the derived
    /// item, R98-M4-H1). A name declared in two or more modules with no position
    /// to tell them apart is ambiguous: `Some` of no scope, so no alias or bare
    /// import applies (R99-S-1, R99-S-2) rather than the union of their bindings.
    fn scopes_of(&self, site: &DeriveSite) -> Option<Vec<Vec<String>>> {
        if let Some(at) = site.at
            && let Some(item) = self
                .declared
                .iter()
                .find(|item| item.name == site.name && item.at == at)
        {
            return Some(chain(&item.scope));
        }
        let named: Vec<&Declared> = self
            .declared
            .iter()
            .filter(|item| item.name == site.name)
            .collect();
        let derived: Vec<&Declared> = named.iter().copied().filter(|item| item.derives).collect();
        let candidates = if derived.is_empty() { named } else { derived };
        if candidates.is_empty() {
            return None;
        }
        let mut scopes: Vec<Vec<String>> =
            candidates.iter().map(|item| item.scope.clone()).collect();
        scopes.sort();
        scopes.dedup();
        Some(match scopes.as_slice() {
            [scope] => chain(scope),
            _ => Vec::new(),
        })
    }

    /// The bindings a derive declared in `scopes` sees: only those written in the
    /// module the derive sits in (`binding_scope == derive_scope`). A `use` is
    /// private to its module and a child module does not get it, and a glob of an
    /// ancestor (`use super::*;`, `use crate::a::*;`) does not bring the ancestor's
    /// aliases in either: such a name is reported by `inherited_aliases` instead
    /// (R100 owner decision, strict alias rule). The derive sits in one of the
    /// declaring modules (`scopes`), so a binding of any of them may apply
    /// (R98-M4-H1). `None` (a file-wide view) sees all of them; `Some` of no scope
    /// sees none.
    fn visible_bindings<'a>(
        &'a self,
        scopes: Option<&'a [Vec<String>]>,
    ) -> impl Iterator<Item = &'a (Vec<String>, Binding, Vec<String>)> + 'a {
        self.bindings.iter().filter(move |(_, _, binding_scope)| {
            scopes.is_none_or(|scopes| scopes.contains(binding_scope))
        })
    }

    /// Whether the module `scope` declares an item called `name`.
    fn declares(&self, scope: &[String], name: &str) -> bool {
        self.declared
            .iter()
            .any(|item| item.scope.as_slice() == scope && item.name == name)
    }

    /// Whether the file may bind the name `Map` to serde_json's.
    ///
    /// A glob (`use x::*;`) counts: a prelude re-exports `Map` through one that
    /// the scanner cannot follow, so globs stay lenient, unless the module shadows
    /// the name (see [`Self::shadows_glob`]). A rename to another name
    /// (`use serde_json::Map as Json;`) does not count: that spelling is not the
    /// bare `Map` leaf, while a same-name rename (`use serde_json::Map as Map;`)
    /// binds it and does. A crate alias (`use serde_json as sj;`, `extern crate
    /// serde_json as sj;`) makes a `sj::Map` import a serde_json one. A glob of an
    /// ancestor module is inherited, not the module's own, so it does not count.
    fn imports_serde_json_map(&self, scopes: Option<&[Vec<String>]>) -> bool {
        self.serde_json_map_import(scopes, true)
    }

    /// [`Self::imports_serde_json_map`] over the module's explicit `use`s only
    /// (no glob counts): the spelling a stored derive text is pre-resolved for.
    fn imports_serde_json_map_explicitly(&self, scopes: &[Vec<String>]) -> bool {
        self.serde_json_map_import(Some(scopes), false)
    }

    fn serde_json_map_import(&self, scopes: Option<&[Vec<String>]>, lenient_globs: bool) -> bool {
        let mut serde_json_names = vec!["serde_json"];
        serde_json_names.extend(
            self.visible_bindings(scopes)
                .filter_map(|(path, binding, _)| match binding {
                    Binding::Rename { name, alias }
                        if name == "serde_json" && !crate_rooted(path) =>
                    {
                        Some(alias.as_str())
                    }
                    _ => None,
                }),
        );
        let explicit = self.visible_bindings(scopes).any(|(path, binding, _)| {
            let bound = match binding {
                Binding::Name(name) => name,
                // `a::Map as Map` binds the bare `Map` too; `a::Map as Json` does not.
                Binding::Rename { name, alias } if name == alias => name,
                Binding::Glob | Binding::Rename { .. } => return false,
            };
            bound == "Map"
                && !crate_rooted(path)
                && path
                    .iter()
                    .any(|segment| serde_json_names.contains(&segment.as_str()))
        });
        explicit
            || (lenient_globs
                && !self.shadows_glob(scopes, "Map")
                && self
                    .visible_bindings(scopes)
                    .any(|(path, binding, glob_scope)| {
                        matches!(binding, Binding::Glob) && !is_ancestor_glob(glob_scope, path)
                    }))
    }

    /// Whether a glob of the module `scopes` cannot bind `name`, because the
    /// module (or a block of it that the derive sits in, see [`chain`]) declares an
    /// item of that name or explicitly imports one (`use crate::models::Map;` beside
    /// `use serde_json::*;`: rustc's explicit import beats the glob). An item or
    /// `use` in another block of the module does not count: rustc scopes a block's
    /// items to that block (R103-SCOPE-1). A file-wide view (`None`) tells no module
    /// apart, so it shadows nothing (the lenient reading).
    fn shadows_glob(&self, scopes: Option<&[Vec<String>]>, name: &str) -> bool {
        let Some(scopes) = scopes else {
            return false;
        };
        scopes.iter().any(|scope| self.declares(scope, name))
            || self
                .visible_bindings(Some(scopes))
                .any(|(_, binding, _)| match binding {
                    Binding::Name(bound) | Binding::Rename { alias: bound, .. } => bound == name,
                    Binding::Glob => false,
                })
    }

    /// The gated name that decides whether the glob's `name` is the glob's
    /// (R103-SCOPE-2). Every binding and item of `name` that `scopes` sees is
    /// written under an undecided `#[cfg]` and at least one is not serde_json's /
    /// SeaORM's own, so in some builds it shadows the glob and in others not, and
    /// vespera does not evaluate the cfg. `None` when an ungated binding shadows
    /// the glob for every build, or no gated one may.
    fn undecided_shadow(&self, scopes: &[Vec<String>], name: &str) -> Option<&GatedName> {
        let gated: Vec<&GatedName> = self
            .gated
            .iter()
            .filter(|gated| gated.name == name && scopes.contains(&gated.scope))
            .collect();
        let bindings = self
            .visible_bindings(Some(scopes))
            .filter(|(_, binding, _)| match binding {
                Binding::Name(bound) | Binding::Rename { alias: bound, .. } => bound == name,
                Binding::Glob => false,
            })
            .count();
        let declared = self
            .declared
            .iter()
            .filter(|item| item.name == name && scopes.contains(&item.scope))
            .count();
        gated
            .iter()
            .copied()
            .find(|gated| !gated.external)
            .filter(|_| bindings + declared == gated.len())
    }

    /// Whether the file may bind the bare `JsonValue` to SeaORM's alias of
    /// `serde_json::Value`: `use sea_orm::JsonValue;`, `use
    /// sea_orm::prelude::JsonValue;`, `use serde_json::Value as JsonValue;`,
    /// or a glob (lenient, as for `Map`, but not an ancestor's glob, and not one
    /// the module shadows). A user `JsonValue` imported from a module of this
    /// crate, or never imported, is not the alias.
    fn imports_json_value(&self, scopes: Option<&[Vec<String>]>) -> bool {
        let shadowed = self.shadows_glob(scopes, "JsonValue");
        self.visible_bindings(scopes)
            .any(|(path, binding, glob_scope)| {
                let external = !crate_rooted(path)
                    && path
                        .iter()
                        .any(|segment| segment == "sea_orm" || segment == "serde_json");
                match binding {
                    Binding::Glob => !shadowed && !is_ancestor_glob(glob_scope, path),
                    Binding::Name(name) => name == "JsonValue" && external,
                    Binding::Rename { name, alias } => {
                        alias == "JsonValue" && external && (name == "JsonValue" || name == "Value")
                    }
                }
            })
    }

    /// Whether the derive's module `scopes` binds the bare `Map` to serde_json's:
    /// an explicit import (see [`Self::imports_serde_json_map_explicitly`]), or a
    /// serde_json glob the module does not shadow with a `Map` of its own or an
    /// explicit import of another `Map` (see [`Self::shadows_glob`]). Only that
    /// spelling is pre-resolved: a glob of another crate may bring a user `Map`,
    /// whose stored text stays bare.
    fn binds_bare_map(&self, scopes: &[Vec<String>]) -> bool {
        let serde_json_glob =
            self.visible_bindings(Some(scopes))
                .any(|(path, binding, glob_scope)| {
                    matches!(binding, Binding::Glob)
                        && !crate_rooted(path)
                        && !is_ancestor_glob(glob_scope, path)
                        && path.iter().any(|segment| segment == "serde_json")
                });
        self.imports_serde_json_map_explicitly(scopes)
            || (serde_json_glob && !self.shadows_glob(Some(scopes), "Map"))
    }

    /// The full path a bare `JsonValue` of the derive's module stands for, when the
    /// module binds it to SeaORM's or serde_json's item: an explicit `use` (or a
    /// rename to `JsonValue`) or a SeaORM glob (the first such binding wins).
    /// An explicit `JsonValue` of any other source, or an item of the module's own
    /// named `JsonValue`, shadows the glob, so the glob gives no target
    /// (R102-SCOPE-1, R102-SCHEMA-2). Read as [`Self::imports_json_value`] reads
    /// them, without its lenient crate-rooted globs, whose target is not known.
    fn bare_json_value_target(&self, scopes: &[Vec<String>]) -> Option<syn::Path> {
        let explicit = self
            .visible_bindings(Some(scopes))
            .find_map(|(path, binding, _)| {
                let (name, alias) = match binding {
                    Binding::Name(name) => (name, name),
                    Binding::Rename { name, alias } => (name, alias),
                    Binding::Glob => return None,
                };
                if alias != "JsonValue" {
                    return None;
                }
                let external = !crate_rooted(path)
                    && path
                        .iter()
                        .any(|segment| segment == "sea_orm" || segment == "serde_json");
                Some(
                    (external && (name == "JsonValue" || name == "Value"))
                        .then(|| format!("{}::{name}", path.join("::"))),
                )
            });
        let target = match explicit {
            Some(target) => target?,
            None if self.shadows_glob(Some(scopes), "JsonValue") => return None,
            None => {
                self.visible_bindings(Some(scopes))
                    .find_map(|(path, binding, glob_scope)| {
                        let external = !crate_rooted(path)
                            && path
                                .iter()
                                .any(|segment| segment == "sea_orm" || segment == "serde_json");
                        (matches!(binding, Binding::Glob)
                            && external
                            && path.iter().any(|segment| segment == "sea_orm")
                            && !is_ancestor_glob(glob_scope, path))
                        .then(|| format!("{}::JsonValue", path.join("::")))
                    })?
            }
        };
        syn::parse_str(&target).ok()
    }
}

impl<'ast> Visit<'ast> for UseCollector {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let (declared, attrs) = match item {
            syn::Item::Struct(item) => (Some(&item.ident), item.attrs.as_slice()),
            syn::Item::Enum(item) => (Some(&item.ident), item.attrs.as_slice()),
            syn::Item::Union(item) => (Some(&item.ident), item.attrs.as_slice()),
            syn::Item::Type(item) => (Some(&item.ident), item.attrs.as_slice()),
            syn::Item::Trait(item) => (Some(&item.ident), item.attrs.as_slice()),
            syn::Item::Mod(item) => (Some(&item.ident), item.attrs.as_slice()),
            _ => (None, &[][..]),
        };
        // A statically false `#[cfg]` removes the item, and an inline module's items with it.
        if compiled_out(attrs) {
            return;
        }
        let derives = derives_schema(attrs);
        if let Some(ident) = declared.filter(|_| undecided_cfg(attrs)) {
            self.gated.push(GatedName {
                scope: self.scope.clone(),
                name: ident.to_string(),
                external: false,
                written: format!("item `{ident}`"),
            });
        }
        self.declared.extend(declared.map(|ident| Declared {
            scope: self.scope.clone(),
            name: ident.to_string(),
            at: ident.span().start(),
            derives,
        }));
        // An inline module's items are visited inside its own scope: a `use`
        // there binds in that module only.
        let outer = self.scope.len();
        if let syn::Item::Mod(item) = item {
            self.scope.push(item.ident.to_string());
        }
        syn::visit::visit_item(self, item);
        self.scope.truncate(outer);
    }

    /// The items of a block (a fn body, a `const` initializer, a nested `{ .. }`)
    /// belong to that block alone, as rustc scopes them: they go under a `{block N}`
    /// marker segment, so the module-level views do not see them (R103-SCOPE-1).
    /// A derive in the block still sees them, with its module's bindings (see
    /// [`chain`]).
    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.blocks += 1;
        let outer = self.scope.len();
        self.scope.push(format!("{{block {}}}", self.blocks));
        syn::visit::visit_block(self, block);
        self.scope.truncate(outer);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        // A statically false `#[cfg]` leaves the `use` out; an undecided one gates its names.
        if compiled_out(&item.attrs) {
            return;
        }
        let gated = undecided_cfg(&item.attrs);
        let mut found = Vec::new();
        flatten_use_tree(&item.tree, &mut Vec::new(), &mut found);
        for (path, binding) in found {
            if gated {
                self.gate_use(&path, &binding);
            }
            self.bindings.push((path, binding, self.scope.clone()));
        }
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        if let Some((_, alias)) = &item.rename {
            self.bindings.push((
                Vec::new(),
                Binding::Rename {
                    name: item.ident.to_string(),
                    alias: alias.to_string(),
                },
                self.scope.clone(),
            ));
        }
    }
}

impl UseCollector {
    /// Records the name a `use` under an undecided `#[cfg]` binds (see [`GatedName`]).
    fn gate_use(&mut self, path: &[String], binding: &Binding) {
        let (name, leaf) = match binding {
            Binding::Name(name) => (name.clone(), name.clone()),
            Binding::Rename { name, alias } => (alias.clone(), format!("{name} as {alias}")),
            Binding::Glob => return,
        };
        let external = !crate_rooted(path)
            && path
                .iter()
                .any(|segment| segment == "serde_json" || segment == "sea_orm");
        let written = format!(
            "`use {}`",
            path.iter()
                .cloned()
                .chain([leaf])
                .collect::<Vec<_>>()
                .join("::")
        );
        self.gated.push(GatedName {
            scope: self.scope.clone(),
            name,
            external,
            written,
        });
    }
}

mod bare_map;
mod inherited;
mod use_tree;
#[cfg(test)]
pub(super) use inherited::inherited_names_of;
pub(super) use inherited::{InheritedNames, inherited_errors, inherited_names};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_scope;
#[cfg(test)]
mod tests_shadow;
