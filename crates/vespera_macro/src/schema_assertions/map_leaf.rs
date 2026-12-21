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
use use_tree::{chain, crate_rooted, derives_schema, flatten_use_tree, module_of};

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
///
/// The file comes from [`crate::schema_macro::crate_layout::call_site_file`]:
/// on a parallel worker that is the file its caller captured, since the
/// worker's own `Span::call_site()` is a fallback span with no file (reading
/// it there gave an empty alias set, so an aliased return type resolved
/// differently by core count).
fn call_site_aliases() -> Vec<(String, String)> {
    #[cfg(test)]
    {
        if let Some(aliases) = TEST_CALL_SITE_ALIASES.with(|set| set.borrow().clone()) {
            return aliases;
        }
    }
    let file = crate::schema_macro::crate_layout::call_site_file();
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
        for (bare, target) in bare_targets(&collector, scopes) {
            let mut rewriter = bare_map::BareRewriter {
                params: &params,
                bare: &bare,
                target: &target,
            };
            rewriter.visit_derive_input_mut(input);
        }
    }
}

/// The bare names the derive's `scopes` read as an exempt serde_json / SeaORM item,
/// each with the full path it stands for: the bare `Map` (`binds_bare_map`), the bare
/// `JsonValue` (`bare_json_value_target`), and the renamed spellings of those items
/// (`use serde_json::Map as M;`, see `UseCollector::renamed_exempt_leaves`). The derive's
/// text is rewritten with them ([`resolve_file_aliases`]), so the leaf classifiers see
/// the full path whatever the module's binding is called.
fn bare_targets(collector: &UseCollector, scopes: &[Vec<String>]) -> Vec<(String, syn::Path)> {
    // A refused name keeps its spelling: the rewritten path would no longer name the
    // inherited or undecided item the refusal is about.
    let refused = unrewritten_names(collector, scopes);
    let mut targets = Vec::new();
    if collector.binds_bare_map(scopes) {
        targets.push((
            "Map".to_owned(),
            syn::parse_quote!(vespera::serde_json::Map),
        ));
    }
    if let Some(json_value) = collector.bare_json_value_target(scopes) {
        targets.push(("JsonValue".to_owned(), json_value));
    }
    targets.extend(collector.renamed_exempt_leaves(scopes));
    targets.retain(|(name, _)| !refused.contains(name));
    targets
}

/// The names [`bare_targets`] leaves as written: the names the derive's `scopes` refuse
/// (an ancestor's glob inherits them, `inherited_aliases`, or a `#[cfg]` leaves them
/// undecided, `undecided_glob_names`, as `inherited_names` reads them), and the renamed
/// names a `#[cfg]` leaves undecided (`undecided_renamed_names`).
fn unrewritten_names(collector: &UseCollector, scopes: &[Vec<String>]) -> Rc<HashSet<String>> {
    collector
        .memo
        .unrewritten(scopes, || unrewritten_names_uncached(collector, scopes))
}

/// [`unrewritten_names`] without the memo.
fn unrewritten_names_uncached(collector: &UseCollector, scopes: &[Vec<String>]) -> HashSet<String> {
    let mut names: HashSet<String> = collector
        .undecided_glob_names(scopes)
        .into_iter()
        .map(|inherited| inherited.name)
        .collect();
    names.extend(collector.undecided_renamed_names(scopes));
    let inherited = scopes.last().map_or_else(Vec::new, |deepest| {
        collector.inherited_aliases(module_of(deepest))
    });
    names.extend(inherited.into_iter().map(|found| found.name));
    names
}

/// `ty` with the bare names of the derive `site` in the file at `file` rewritten to the
/// paths [`resolve_file_aliases`] gives them, the type parameters `params` shadowing a name
/// of their own. The derive classifies a field by this type, as the stored derive text
/// reads it.
#[cfg(test)]
pub(super) fn resolve_bare_leaf(
    ty: &Type,
    file: Option<&Path>,
    params: &[String],
    site: &DeriveSite,
) -> Type {
    FieldResolver::new(file.map(Path::to_path_buf), params.to_vec(), site.clone()).resolve(ty)
}

/// The bare-name rewrites of one derive ([`bare_targets`] of its scopes in its file),
/// applied to each field type it classifies. They depend only on the file and the
/// derive's site, so they are worked out once per derive (on the first field that
/// asks), not once per field.
pub(super) struct FieldResolver {
    file: Option<PathBuf>,
    params: Vec<String>,
    site: DeriveSite,
    targets: std::cell::OnceCell<Vec<(String, syn::Path)>>,
}

impl FieldResolver {
    fn new(file: Option<PathBuf>, params: Vec<String>, site: DeriveSite) -> Self {
        Self {
            file,
            params,
            site,
            targets: std::cell::OnceCell::new(),
        }
    }

    /// The resolver of the derive `site`, read from the call-site file and with the
    /// derive's type parameters `generics` (the derive's own assertions use it).
    pub(super) fn for_derive(generics: &HashSet<String>, site: &DeriveSite) -> Self {
        Self::new(
            crate::schema_macro::crate_layout::call_site_file(),
            generics.iter().cloned().collect(),
            site.clone(),
        )
    }

    /// `ty` with the derive's bare names rewritten (see [`resolve_bare_leaf`]).
    pub(super) fn resolve(&self, ty: &Type) -> Type {
        let targets = self.targets.get_or_init(|| {
            let collector = memoized_collector(self.file.as_deref());
            collector
                .scopes_of(&self.site)
                .map_or_else(Vec::new, |scopes| bare_targets(&collector, &scopes))
        });
        let mut resolved = ty.clone();
        for (bare, target) in targets {
            let mut rewriter = bare_map::BareRewriter {
                params: &self.params,
                bare,
                target,
            };
            rewriter.visit_type_mut(&mut resolved);
        }
        resolved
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
    let file = crate::schema_macro::crate_layout::call_site_file();
    let collector = memoized_collector(file.as_deref());
    let scopes = site.and_then(|site| collector.scopes_of(site));
    collector.crate_aliases(scopes.as_deref())
}

/// One memo entry: a file, its fingerprint (as the file cache keys its own
/// entries) and its parsed bindings.
type CollectorEntry = (
    PathBuf,
    Option<file_cache::FileFingerprint>,
    Rc<UseCollector>,
);

/// How many files' bindings the memo keeps (the most recently used last).
const COLLECTOR_MEMO_FILES: usize = 8;

thread_local! {
    /// The bindings of the last few files asked about, each with its path and
    /// fingerprint: the conversion asks for the aliases on every multi-segment
    /// path, and a long-lived proc-macro server may see a file edited. More
    /// than one file is kept: rustc does not expand a file's derives in one
    /// run (an unresolved one is retried after other files'), and with a
    /// single entry each switch back cost another fallback parse of the file.
    static COLLECTOR_MEMO: RefCell<Vec<CollectorEntry>> = const { RefCell::new(Vec::new()) };
}

/// The bindings of the file at `path`, read once per path and file fingerprint
/// (`None`: no file is known). The fingerprint is the file cache's own, so an
/// edit that keeps the mtime on a coarse-timestamp filesystem and changes the
/// length is seen (R80-MR4-L1). At most [`COLLECTOR_MEMO_FILES`] files are
/// kept, the least recently used one making room.
fn memoized_collector(path: Option<&Path>) -> Rc<UseCollector> {
    let Some(path) = path else {
        return Rc::default();
    };
    let fingerprint = file_cache::get_file_fingerprint(path);
    COLLECTOR_MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        // The usual case: the file asked about last.
        if let Some((cached, cached_fingerprint, collector)) = memo.last()
            && cached == path
            && *cached_fingerprint == fingerprint
        {
            return Rc::clone(collector);
        }
        // A racy fingerprint (the file was modified inside the racy window of
        // this read, `trust::racy`) can keep its mtime and length through a
        // rewrite within the same timestamp tick, so its bindings are never
        // kept: they are read again on every ask, as the content cache does.
        if fingerprint.is_some_and(|fp| fp.racy(file_cache::read_floor())) {
            return Rc::new(collector_at(path));
        }
        let kept = memo.iter().position(|(cached, _, _)| cached == path);
        // Taken out either way: put back as the most recent, or replaced.
        let current = kept
            .map(|index| memo.remove(index))
            .filter(|(_, cached, _)| *cached == fingerprint);
        let entry = current
            .unwrap_or_else(|| (path.to_path_buf(), fingerprint, Rc::new(collector_at(path))));
        let collector = Rc::clone(&entry.2);
        if memo.len() >= COLLECTOR_MEMO_FILES {
            memo.remove(0);
        }
        memo.push(entry);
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
            // The same parse indexes the file's enum / struct declarations (`serde_repr`).
            collector.declarations = Some(Rc::new(
                crate::schema_impl::serde_repr::declarations_of(file),
            ));
        });
    }
    collector
}

/// The enum / struct declarations of the file at `path` (see
/// `serde_repr::declarations_of`), from the same memoized parse as its bindings
/// (`None`: the file cannot be read or does not parse).
pub fn file_declarations(
    path: &Path,
) -> Option<Rc<Vec<crate::schema_impl::serde_repr::Declaration>>> {
    memoized_collector(Some(path)).declarations.clone()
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
    let file = crate::schema_macro::crate_layout::call_site_file();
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
    /// The full path it binds (`serde_json::Map`, the original name under a rename),
    /// empty for an item.
    target: String,
    /// The item as written, for the diagnostic (`crate::models::Map`, `struct Map`).
    written: String,
    /// The glob's path (`serde_json` for `use serde_json::*;`), empty unless the entry is
    /// a glob (recorded under [`GLOB_NAME`]).
    path: Vec<String>,
}

/// The name a gated glob is recorded under (R110-MLF-4). No identifier is `*`, so no
/// lookup by a bare name finds it; the glob's exempt names are read from its `path`.
const GLOB_NAME: &str = "*";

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
    /// The inline modules (`mod m { .. }`, at any depth) whose body this file holds: a
    /// glob of one is followed (see `UseCollector::followed`); an out-of-line `mod m;` is
    /// not, its body lives in another file.
    inline_modules: Vec<Vec<String>>,
    /// The per-scopes answers already worked out for this file (see [`ScopeMemo`]).
    memo: ScopeMemo,
    /// The file's enum / struct declarations, read off the same parse (`None` when
    /// the file was not parsed, see [`file_declarations`]).
    declarations: Option<Rc<Vec<crate::schema_impl::serde_repr::Declaration>>>,
}

impl UseCollector {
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
                target: String::new(),
                written: format!("item `{ident}`"),
                path: Vec::new(),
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
            if item.content.is_some() {
                self.inline_modules.push(self.scope.clone());
            }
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
        let external = !crate_rooted(path)
            && path
                .iter()
                .any(|segment| segment == "serde_json" || segment == "sea_orm");
        let (name, original, leaf) = match binding {
            Binding::Name(name) => (name.clone(), name.clone(), name.clone()),
            Binding::Rename { name, alias } => {
                (alias.clone(), name.clone(), format!("{name} as {alias}"))
            }
            // A gated glob binds whichever names its module has: it is kept with its
            // path, so the bare names it may bind can be read (R110-MLF-4).
            Binding::Glob => {
                self.gated.push(GatedName {
                    scope: self.scope.clone(),
                    name: GLOB_NAME.to_owned(),
                    external,
                    target: String::new(),
                    written: format!("`use {}::*`", path.join("::")),
                    path: path.to_vec(),
                });
                return;
            }
        };
        let target = path
            .iter()
            .cloned()
            .chain([original])
            .collect::<Vec<_>>()
            .join("::");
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
            target,
            written,
            path: Vec::new(),
        });
    }
}

mod bare_map;
mod inherited;
mod scoped;
mod use_tree;
use inherited::ScopeMemo;
#[cfg(test)]
pub(super) use inherited::inherited_names_of;
#[cfg(test)]
use inherited::scopes_inherited;
pub(super) use inherited::{InheritedNames, inherited_errors, inherited_names};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_block;
#[cfg(test)]
mod tests_followed;
#[cfg(test)]
mod tests_glob_order;
#[cfg(test)]
mod tests_memo;
#[cfg(test)]
mod tests_oracle;
#[cfg(test)]
mod tests_refusal;
#[cfg(test)]
mod tests_renamed;
#[cfg(test)]
mod tests_scope;
#[cfg(test)]
mod tests_shadow;
