//! `serde_json::Map` leaves of the Schema assertions (sidecar of
//! `schema_assertions`).

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use proc_macro2::LineColumn;
use syn::Type;
use syn::visit::Visit;

use crate::schema_macro::cfg_eval::{compiled_out, undecided_cfg};
use crate::schema_macro::is_crate_local_root;
use use_tree::{crate_rooted, derives_schema, flatten_use_tree};

/// The derived item the call-site file is read for: its name and, when the
/// compiler gives one, the position of its name in the file. The position tells
/// it apart from a same-named item of another module (R99-S-1); without one, a
/// name declared in two modules is ambiguous and applies no alias.
struct DeriveSite {
    name: String,
    at: Option<LineColumn>,
}

/// Which bare leaf names the call-site file binds to serde_json / SeaORM items.
#[derive(Clone, Copy, Default)]
#[cfg_attr(test, derive(Debug))]
pub(super) struct BareNames {
    /// `Map` (serde_json's object map).
    pub(super) map: bool,
    /// `JsonValue` (SeaORM's alias of `serde_json::Value`).
    pub(super) json_value: bool,
}

/// `leaf` with its root segment replaced by the crate it aliases in the
/// call-site file (`sj::Map` with `use vespera::serde_json as sj;` becomes
/// `vespera::serde_json::Map`), so the leaf classifiers see the crate. A bare
/// crate alias, an unaliased root and a non-path type come back unchanged; a
/// bare `std` / `core` item alias expands (see [`resolve_root`]).
pub(super) fn through_crate_alias<'t>(
    leaf: &'t Type,
    aliases: &[(String, String)],
) -> Cow<'t, Type> {
    let Type::Path(type_path) = leaf else {
        return Cow::Borrowed(leaf);
    };
    resolve_root(&type_path.path, aliases).map_or(Cow::Borrowed(leaf), |path| {
        Cow::Owned(Type::Path(syn::TypePath {
            path,
            ..type_path.clone()
        }))
    })
}

/// `path` with its root segment replaced by the crate `aliases` names for it;
/// `None` when the root is no alias. A single-segment path expands only when
/// the alias names a `std` / `core` item (`use std::collections::HashMap as
/// Map;` makes a bare `Map` the item); a bare crate alias (`sj`) stays.
pub(super) fn resolve_root(path: &syn::Path, aliases: &[(String, String)]) -> Option<syn::Path> {
    // Most files have no alias at all: the root is not even spelled then.
    let segments = &path.segments;
    let root = segments.first().filter(|_| !aliases.is_empty())?;
    let name = root.ident.to_string();
    let (_, target) = aliases.iter().find(|(alias, _)| *alias == name)?;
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
fn call_site_aliases() -> Rc<[(String, String)]> {
    #[cfg(test)]
    {
        if let Some(aliases) = TEST_CALL_SITE_ALIASES.with(|set| set.borrow().clone()) {
            return aliases.into();
        }
    }
    // Built once per macro invocation, not once per type path converted.
    collector_memo::call_site_file_aliases()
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
    aliases: impl FnOnce() -> Rc<[(String, String)]>,
) -> Cow<'_, syn::Path> {
    // The text of a stored derive item was resolved in its own module when it
    // derived (`ItemSite::name_the_files_items`), wherever the `vespera!` call sits, so no
    // call-site alias applies to it. Matching the item by its name instead would
    // lend a same-named item's aliases to another file's text (R100-SCOPE-3).
    if DECLARING_ITEM.with(|current| current.borrow().is_some()) {
        return Cow::Borrowed(path);
    }
    resolve_path_with(path, &aliases())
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
pub(super) fn is_serde_json_map_leaf(ty: &Type, bare: BareNames) -> bool {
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

/// What one `use` / `extern crate` binding brings into scope.
#[cfg_attr(test, derive(Debug))]
enum Binding {
    /// `a::b` binds `b`.
    Name(String),
    /// `a::b as c` binds `c`; `name` is the original last segment.
    Rename { name: String, alias: String },
    /// `a::*`.
    Glob,
}

/// A type, trait or module item the file declares (`struct Map`, `mod Map`, ...).
#[cfg_attr(test, derive(Debug))]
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
#[cfg_attr(test, derive(Debug))]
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
/// module it sits in (`["db"]` inside `mod db { .. }`, empty at the top): one of
/// the file's `file_cache::facet`s.
#[derive(Default)]
#[cfg_attr(test, derive(Debug))]
pub struct UseCollector {
    /// The inline modules enclosing the item being visited, then the block
    /// markers (`{block 3}`) of the fn / const / static bodies it sits in: rustc
    /// scopes a block's items to that block (see [`Self::visit_block`]).
    scope: Vec<String>,
    /// How many blocks the file has been visited through (the block markers' counter).
    blocks: usize,
    bindings: Vec<(Vec<String>, Binding, Vec<String>)>,
    /// The type, trait and module items the file declares, at any depth, in source order.
    declared: Vec<Declared>,
    /// The names bound under an undecided `#[cfg]` (see [`GatedName`]).
    gated: Vec<GatedName>,
    /// The inline modules (`mod m { .. }`, at any depth) whose body this file holds: a
    /// glob of one is followed (see `UseCollector::followed`); an out-of-line `mod m;` is
    /// not, its body lives in another file.
    inline_modules: Vec<Vec<String>>,
    /// The answers already worked out for the places of this file (see [`ScopeMemo`]).
    memo: ScopeMemo,
    /// The file's enum / struct declarations, read off the same parse (none when the
    /// file was not parsed), see [`ItemSite::declarations`].
    declarations: Vec<crate::schema_impl::serde_repr::Declaration>,
}

impl UseCollector {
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
    /// The whole file. Its items are met in source order but for one nested in a `where`
    /// clause (visited with the generics, before the rest of the header), so they are put
    /// in order: a derive finds its item by position ([`Self::place_of`]).
    fn visit_file(&mut self, file: &'ast syn::File) {
        syn::visit::visit_file(self, file);
        self.declared.sort_by_key(|item| item.at);
    }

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

mod collector_memo;
mod inherited;
mod rewrite;
mod scoped;
mod site;
#[cfg(test)]
mod test_support;
mod use_tree;
pub(super) use inherited::{InheritedName, inherited_errors};
use rewrite::PathRewriter;
pub(super) use rewrite::{named_by_the_file, std_aliases};
pub use site::ItemSite;
use site::ScopeMemo;
pub(super) use site::{ScopeFacts, unshadowed};
#[cfg(test)]
pub(super) use test_support::inherited_names_of;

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
