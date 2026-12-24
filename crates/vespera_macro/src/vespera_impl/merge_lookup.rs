//! Where `export_app!` publishes a child app's OpenAPI document and how a
//! parent's `merge = [path::App]` finds it again.
//!
//! Sidecars are **crate-scoped** — `target/vespera/export/<crate>/<App>.openapi.json`
//! — so two crates exporting a same-named app never overwrite each other.
//! A parent resolves a merge path the way rustc would before picking a file:
//!
//! 1. `use` aliases in the `vespera!` call-site file are expanded
//!    (`use child::ChildApp as Admin;` → `merge = [Admin]` is `child::ChildApp`),
//!    so the export name — not the alias — selects the file;
//! 2. a first segment the compiler was given as an extern crate
//!    (`--extern <name>=`, see `extern_crates`) names the crate that exported
//!    the app: the crate its rlib file names (`libchild-<hash>.rlib` is
//!    `child`, so a renamed dependency `--extern dep=…/libchild-<hash>.rlib`
//!    is `child`), else the extern name itself. That crate's export is taken.
//!    When it has none, the current crate's own export of that name is taken
//!    (a local `mod api { pub struct AdminApp; }` beside an extern crate `api`
//!    that lacks `AdminApp`). Only when that is missing too is the path still
//!    the extern crate's (missing, reported when the spec is read). Another
//!    crate's export is never taken. Any other first segment
//!    (`crate`, `self`, `super`, a local module, a local item) is the current
//!    crate's own path: its own export is taken first. Step 3 applies only when
//!    the current crate has none, so a local module reads another crate's export
//!    only through that fallback;
//! 3. otherwise the only other crate that exported that app name is taken: a
//!    local path that re-exports an extern crate's app (`pub use child::ChildApp;`,
//!    then `routes::ChildApp` or `crate::ChildApp`). Several other exporters, or
//!    none, leave the current crate, whose missing file the merge reports when
//!    it reads the spec (`openapi_io`);
//! 4. every build of that crate publishes to the one file, so the document of
//!    the build this crate links is taken when it is another one
//!    ([`linked_copy`]);
//! 5. every resolved file that exists is checked against the merged type
//!    (below); a missing one is not checked here (see step 3).
//!
//! Every resolved file carries the key `<crate>/<App>`; the parent asserts at
//! compile time that the merged type's `__VESPERA_EXPORT_KEY` matches, so a
//! wrong guess is a compile error instead of a silently mismatched spec.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
};

use crate::{
    metadata::RouteMetadata,
    openapi_generator::path_shape,
    parser::openapi_path_template,
    schema_macro::cfg_eval::{compiled_out, undecided_cfg},
};

/// Top-level key of an exported spec that lists its catch-all paths, as
/// OpenAPI template → the name of the catch-all parameter. The exported spec
/// drops the `*` of `{*rest}` (its template is `{rest}`), so a merge could not
/// tell a child's catch-all from a plain parameter without this. A spec that
/// has the key (even an empty map) is exact; an older one lacks it and is read
/// leniently, as before.
///
/// The name deliberately does not start with `x-`: the typed `OpenApi` keeps
/// only `x-*` keys (`vespera_core::extensions`), so a typed reader drops this
/// key and a merge can never copy it into a user-visible document. Only the raw
/// reader ([`catch_all_markers`]) sees it.
pub(super) const CATCH_ALL_KEY: &str = "vespera-catch-all";

/// The catch-all paths of `routes` for [`CATCH_ALL_KEY`], keyed by their
/// OpenAPI template.
pub(super) fn catch_all_templates(routes: &[RouteMetadata]) -> BTreeMap<String, String> {
    routes
        .iter()
        .filter_map(|route| {
            let (shape, mut names) = path_shape(&route.path);
            if !shape.ends_with("{*}") {
                return None;
            }
            names
                .pop()
                .map(|name| (openapi_path_template(&route.path), name))
        })
        .collect()
}

/// The [`CATCH_ALL_KEY`] markers of an exported spec's `content`: `None` when
/// the spec predates the marker (its paths are then read leniently).
///
/// Only the marker is materialised: every other top-level value is skipped
/// without being built, but the whole text must still be one JSON object, and
/// a repeated marker key keeps its last value, as a `serde_json::Value` parse
/// of the document would.
pub(super) fn catch_all_markers(content: &str) -> Option<BTreeMap<String, String>> {
    struct MarkerVisitor;
    impl<'de> serde::de::Visitor<'de> for MarkerVisitor {
        type Value = Option<serde_json::Value>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an OpenAPI document object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut marker = None;
            while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                if key == CATCH_ALL_KEY {
                    marker = Some(map.next_value()?);
                } else {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
            Ok(marker)
        }
    }
    super::profile::bump(super::profile::Counter::MergeParse);
    let mut deserializer = serde_json::Deserializer::from_str(content);
    let marker = serde::Deserializer::deserialize_map(&mut deserializer, MarkerVisitor).ok()?;
    deserializer.end().ok()?;
    // A present but malformed marker reads leniently like an absent one: an
    // empty map would claim that no path-final parameter is a catch-all.
    serde_json::from_value(marker?).ok()
}

/// The axum path a child's OpenAPI `template` stands for: a path-final
/// parameter that `markers` names a catch-all gets its `*` back.
pub(super) fn axum_path(template: &str, markers: &BTreeMap<String, String>) -> String {
    markers
        .get(template)
        .and_then(|name| {
            template
                .strip_suffix(&format!("{{{name}}}"))
                .map(|base| format!("{base}{{*{name}}}"))
        })
        .unwrap_or_else(|| template.to_owned())
}

/// `target/vespera/export` — every crate's exported specs live below it.
pub(super) fn export_root(vespera_dir: &Path) -> PathBuf {
    vespera_dir.join("export")
}

/// The current crate's directory name under [`export_root`]: its crate name
/// as other crates spell it in paths (`CARGO_CRATE_NAME`, falling back to the
/// package name with `-` → `_`).
pub(super) fn current_export_crate() -> String {
    crate::env_access::var("CARGO_CRATE_NAME")
        .or_else(|_| crate::env_access::var("CARGO_PKG_NAME"))
        .map_or_else(|_| "default".to_string(), |name| name.replace('-', "_"))
}

/// Stable path of `app`'s exported spec published by crate `krate`.
pub(super) fn export_spec_path(vespera_dir: &Path, krate: &str, app: &str) -> PathBuf {
    export_root(vespera_dir)
        .join(krate)
        .join(format!("{app}.openapi.json"))
}

/// [`export_spec_path`] with its directory created (test fixtures).
#[cfg(test)]
pub(super) fn child_spec_path(vespera_dir: &Path, krate: &str, app: &str) -> PathBuf {
    let path = export_spec_path(vespera_dir, krate, app);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    path
}

/// Compile-time identity of one exported app (`<crate>/<App>` hashed).
pub(super) fn export_key(krate: &str, app: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "vespera:export-key:v1".hash(&mut hasher);
    krate.hash(&mut hasher);
    app.hash(&mut hasher);
    hasher.finish()
}

/// A merge path resolved to the export that should back it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedExport {
    /// The exporting crate's directory name.
    pub(super) krate: String,
    /// The `export_app!` name (alias resolved).
    pub(super) app: String,
    /// The spec sidecar (may not exist — the caller reports that).
    pub(super) spec_file: PathBuf,
    /// The merge path named this crate explicitly (an extern crate's name), so
    /// a missing export is that crate's, not an ambiguity (R46-MR5-L1).
    pub(super) named_crate: bool,
    /// The file of that crate this build links, when it is an extern crate.
    pub(super) artifact: Option<PathBuf>,
}

/// The `use` aliases of one source file.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct UseAliases {
    /// Local name → full path segments, for every name the file binds to one
    /// path.
    pub(super) paths: HashMap<String, Vec<String>>,
    /// Local names bound to different paths by different `use` items (in
    /// different scopes of the file). The call site's scope is not known, so
    /// neither path is chosen: a merge path starting with one is an error.
    pub(super) ambiguous: HashSet<String>,
}

/// `use` aliases of one source file (see [`UseAliases`]).
///
/// A `use` under a `cfg` the macro cannot decide may or may not be compiled
/// (`#[cfg(feature = "mock")]` / `#[cfg(not(feature = "mock"))]` twins), so it
/// never makes a name ambiguous (R57-MR5-L2): ungated bindings are taken first,
/// and a gated one only fills a name no ungated `use` binds. Two gated paths
/// for one name resolve to the first in source order, since the build that
/// compiles the call site is not known here.
pub(super) fn use_aliases(file: Option<&Path>) -> UseAliases {
    let mut bindings = use_bindings(file);
    // A stable sort keeps source order within each group.
    bindings.sort_by_key(|(_, _, gated)| *gated);
    let mut aliases = UseAliases::default();
    for (name, full, gated) in bindings {
        if aliases.ambiguous.contains(&name) || (gated && aliases.paths.contains_key(&name)) {
            continue;
        }
        match aliases.paths.get(&name) {
            Some(bound) if *bound != full => {
                aliases.paths.remove(&name);
                aliases.ambiguous.insert(name);
            }
            Some(_) => {}
            None => {
                aliases.paths.insert(name, full);
            }
        }
    }
    aliases
}

/// Every `use` binding of `file` in source order: `(local name, full path,
/// undecided gate)`.
fn use_bindings(file: Option<&Path>) -> Vec<(String, Vec<String>, bool)> {
    struct Uses<'a> {
        out: &'a mut Vec<(String, Vec<String>, bool)>,
        /// An enclosing `mod` / `fn` / `impl` / `trait` carries an undecided
        /// gate: every `use` under it is undecided too (R62-MR5-M1).
        enclosing_gated: bool,
    }
    impl Uses<'_> {
        /// Visits the subtree of an item carrying `attrs`: a statically false
        /// gate on it compiles the whole subtree out, an undecided one marks
        /// every `use` below as gated.
        fn enclosed(&mut self, attrs: &[syn::Attribute], visit: impl FnOnce(&mut Self)) {
            if compiled_out(attrs) {
                return;
            }
            let outer = self.enclosing_gated;
            self.enclosing_gated |= undecided_cfg(attrs);
            visit(self);
            self.enclosing_gated = outer;
        }
    }
    impl<'ast> syn::visit::Visit<'ast> for Uses<'_> {
        fn visit_item_use(&mut self, item_use: &'ast syn::ItemUse) {
            // A `use` a statically false gate compiles out binds nothing.
            if compiled_out(&item_use.attrs) {
                return;
            }
            let gated = self.enclosing_gated || undecided_cfg(&item_use.attrs);
            let mut bindings = Vec::new();
            collect_use(&item_use.tree, &mut Vec::new(), &mut bindings);
            self.out
                .extend(bindings.into_iter().map(|(name, path)| (name, path, gated)));
        }
        fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
            self.enclosed(&item.attrs, |this| {
                syn::visit::visit_item_mod(this, item);
            });
        }
        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            self.enclosed(&item.attrs, |this| syn::visit::visit_item_fn(this, item));
        }
        fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
            self.enclosed(&item.attrs, |this| syn::visit::visit_item_impl(this, item));
        }
        fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
            self.enclosed(&item.attrs, |this| syn::visit::visit_item_trait(this, item));
        }
        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            self.enclosed(&item.attrs, |this| {
                syn::visit::visit_impl_item_fn(this, item);
            });
        }
        fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
            self.enclosed(&item.attrs, |this| {
                syn::visit::visit_trait_item_fn(this, item);
            });
        }
    }
    let mut bindings = Vec::new();
    let Some(ast) = file.and_then(crate::schema_macro::file_cache::get_parsed_file) else {
        return bindings;
    };
    // Every `use` of the file, including one in a function body (the
    // `vespera!` call often sits in `fn create_app()`) or an inline module.
    syn::visit::visit_file(
        &mut Uses {
            out: &mut bindings,
            enclosing_gated: false,
        },
        &ast,
    );
    bindings
}

fn collect_use(
    tree: &syn::UseTree,
    prefix: &mut Vec<String>,
    bindings: &mut Vec<(String, Vec<String>)>,
) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            collect_use(&path.tree, prefix, bindings);
            prefix.pop();
        }
        // `use child::{self, X}` binds `child` itself, not a name `self`.
        syn::UseTree::Name(name) if name.ident == "self" => {
            if let Some(last) = prefix.last() {
                bindings.push((last.clone(), prefix.clone()));
            }
        }
        syn::UseTree::Name(name) => {
            let mut full = prefix.clone();
            full.push(name.ident.to_string());
            bindings.push((name.ident.to_string(), full));
        }
        syn::UseTree::Rename(rename) if rename.ident == "self" => {
            bindings.push((rename.rename.to_string(), prefix.clone()));
        }
        syn::UseTree::Rename(rename) => {
            let mut full = prefix.clone();
            full.push(rename.ident.to_string());
            bindings.push((rename.rename.to_string(), full));
        }
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                collect_use(tree, prefix, bindings);
            }
        }
        syn::UseTree::Glob(_) => {}
    }
}

/// The compile error for a merge path whose first segment is an ambiguous
/// `use` name of the call-site file.
pub(super) fn ambiguous_alias_error(
    merge_path: &syn::Path,
    aliases: &UseAliases,
) -> Option<String> {
    let first = merge_path.segments.first()?.ident.to_string();
    aliases.ambiguous.contains(&first).then(|| {
        format!(
            "vespera! merge: `{first}` is bound by `use` items of this file to different paths \
             (in different scopes), so the merge path cannot tell which app it names — spell \
             the merge path out in full (`krate::Module::App`) instead of `{first}`"
        )
    })
}

/// Resolve `merge_path` against the call-site `aliases` and the exported
/// specs under `vespera_dir`.
pub(super) fn resolve_export(
    merge_path: &syn::Path,
    aliases: &UseAliases,
    vespera_dir: &Path,
) -> Option<ResolvedExport> {
    let mut segments: Vec<String> = merge_path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    // An alias only ever replaces the first segment (that is the name the
    // file's `use` brought into scope). An ambiguous one resolves to nothing:
    // `ambiguous_alias_error` reports it.
    if let Some(first) = segments.first() {
        if aliases.ambiguous.contains(first) {
            return None;
        }
        if let Some(full) = aliases.paths.get(first) {
            segments.splice(..1, full.iter().cloned());
        }
    }
    let app = segments.last()?.clone();
    let current = current_export_crate();
    let externs = externs();
    let export = |krate: &str, linked: Option<&Extern>| ResolvedExport {
        spec_file: export_spec_path(vespera_dir, krate, &app),
        krate: krate.to_owned(),
        app: app.clone(),
        named_crate: false,
        artifact: linked.and_then(|linked| linked.artifact.clone()),
    };
    // The current crate's own export: a bare name, `crate::` / `self::` /
    // `super::`, or a local path (a first segment that is not an extern crate).
    let own = export(&current, None);
    // `crate`, `self` and `super` name the current crate's own path, like a
    // bare name, so they take no crate here.
    let named = segments
        .first()
        .filter(|_| segments.len() > 1)
        .filter(|first| !matches!(first.as_str(), "crate" | "self" | "super"))
        .and_then(|first| externs.iter().find(|one| one.name == *first));
    // A path naming an extern crate is that crate's app. When the extern crate
    // did not export it, the current crate's own export of that name is the
    // answer (a local module of the same name); another crate's export never
    // is (`child::ChildApp` must not read another crate's `ChildApp`). A
    // missing file is reported when the merge reads it.
    if let Some(named) = named {
        let theirs = export(&named.krate, Some(named));
        if theirs.spec_file.is_file() || !own.spec_file.is_file() {
            return Some(ResolvedExport {
                named_crate: true,
                ..theirs
            });
        }
    }
    if own.spec_file.is_file() {
        return Some(own);
    }
    // Otherwise the only other crate that exported the app (see step 3 above).
    let others: Vec<String> = exporters_of(vespera_dir, &app)
        .into_iter()
        .filter(|krate| *krate != current)
        .collect();
    Some(match others.as_slice() {
        [only] => export(only, externs.iter().find(|one| one.krate == *only)),
        _ => own,
    })
}

/// The document the linked build of the exporting crate was compiled with, and
/// the hash of what that build published.
///
/// Every build of a crate publishes to one file, and cargo keeps the artifacts
/// of all of them. After the crate was built once more with other features, a
/// parent compiled against the first artifact would find the document of the
/// second. An artifact's own document is the `include_str!` copy that the
/// dep-info beside it names, by the hash of the published text (see
/// `process_export_app`). No dep-info (another build system) or no copy: `None`.
pub(super) fn linked_copy(export: &ResolvedExport) -> Option<(PathBuf, u64)> {
    let artifact = export.artifact.as_deref()?;
    let stem = artifact.file_stem()?.to_str()?;
    let stem = stem.strip_prefix("lib").unwrap_or(stem);
    let dep_info = std::fs::read_to_string(artifact.with_file_name(format!("{stem}.d"))).ok()?;
    let start = format!("{}.openapi", export.app);
    let (at, _) = dep_info
        .rmatch_indices(&start)
        .find(|(at, _)| dep_info[..*at].ends_with(['/', '\\']))?;
    let name = &dep_info[at..];
    let name = &name[..name.find(".json")?];
    let hash = u64::from_str_radix(name.rsplit_once('-')?.1, 16).ok()?;
    let copy = export.spec_file.with_file_name(format!("{name}.json"));
    copy.is_file().then_some((copy, hash))
}

/// One `--extern` argument of the compiler.
struct Extern {
    /// The name this crate uses for it.
    name: String,
    /// The crate its file names, else that name.
    krate: String,
    artifact: Option<PathBuf>,
}

/// The crates the compiler was given with `--extern`: `name=path` or a bare
/// `name`, options (`priv,noprelude:`) before either. Read from
/// [`crate::env_access::compiler_args`]; empty when no extern is passed.
fn externs() -> Vec<Extern> {
    let args = crate::env_access::compiler_args();
    let mut rest = args.iter();
    let mut externs = Vec::new();
    while let Some(arg) = rest.next() {
        let spec = match arg.as_str() {
            "--extern" => rest.next().map(String::as_str),
            other => other.strip_prefix("--extern="),
        };
        if let Some(spec) = spec {
            let (name, path) = spec
                .split_once('=')
                .map_or((spec, None), |(name, path)| (name, Some(path)));
            let name = name.rsplit(':').next().unwrap_or(name);
            externs.push(Extern {
                name: name.to_owned(),
                krate: path.and_then(rlib_crate).unwrap_or_else(|| name.to_owned()),
                artifact: path.map(PathBuf::from),
            });
        }
    }
    externs
}

/// The [`externs`] by name, so the first segment of a path can be told apart
/// from a local module of the same name, with the crate each one is.
pub(super) fn extern_crates() -> HashMap<String, String> {
    externs()
        .into_iter()
        .map(|one| (one.name, one.krate))
        .collect()
}

/// The crate an rlib (or rmeta) file names: cargo writes `lib<crate>-<hash>`
/// (`lib<crate>` for a plain `rustc` build). `None` for any other file name.
fn rlib_crate(path: &str) -> Option<String> {
    let file = Path::new(path).file_name()?.to_str()?;
    let stem = file
        .strip_suffix(".rlib")
        .or_else(|| file.strip_suffix(".rmeta"))?
        .strip_prefix("lib")?;
    Some(stem.split('-').next()?.to_owned())
}

/// Every crate directory under [`export_root`] holding `app`'s spec, sorted.
fn exporters_of(vespera_dir: &Path, app: &str) -> Vec<String> {
    let mut exporters: Vec<String> = std::fs::read_dir(export_root(vespera_dir))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join(format!("{app}.openapi.json")).is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    exporters.sort();
    exporters
}

/// The compile error for a merge path that only the renamed-dependency
/// fallback could resolve while several crates exported that app name — e.g.
/// a stale `export/<old crate>/` directory left by a renamed crate.  Guessing
/// one would merge an arbitrary document (the key assertion then fails with a
/// misleading message), so the candidates are listed instead.
pub(super) fn ambiguous_export_error(
    merge_path: &syn::Path,
    resolved: Option<ResolvedExport>,
    vespera_dir: &Path,
) -> Option<String> {
    let resolved = resolved?;
    if resolved.spec_file.is_file() {
        return None;
    }
    let exporters = exporters_of(vespera_dir, &resolved.app);
    let candidates = exporters
        .iter()
        .map(|krate| format!("`{krate}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let path = super::openapi_io::display_merge_path(merge_path);
    let (app, root) = (
        &resolved.app,
        export_root(vespera_dir).display().to_string(),
    );
    (exporters.len() > 1).then(|| {
        if resolved.named_crate {
            // The path names an extern crate that did not publish the app: that
            // is the missing export to report, not an ambiguity (R46-MR5-L1).
            format!(
                "vespera! merge: `{path}` names crate `{krate}`, which did not export \
                 `{app}`; the crates that did: {candidates} (under '{root}') — spell the merge \
                 path as `<crate>::...::{app}`, or delete the stale directories",
                krate = resolved.krate,
            )
        } else {
            format!(
                "vespera! merge: `{path}` does not name the crate that exports `{app}`, and \
                 several crates did: {candidates} (under '{root}') — spell the merge path as \
                 `<crate>::...::{app}`, or delete the stale directories"
            )
        }
    })
}

/// One compile-time assertion per merged app whose spec was found: the
/// merged type must be the export that published it, so an alias or crate
/// guess that picked another app's spec fails the build instead of merging
/// the wrong document.
pub(super) fn merged_export_checks(
    merge: &[syn::Path],
    merge_specs: &mut super::cache::MergeSpecCache,
) -> Vec<proc_macro2::TokenStream> {
    merge
        .iter()
        .filter_map(|path| {
            let resolved = merge_specs.resolve(path)?;
            if !resolved.spec_file.is_file() {
                return None;
            }
            let key = export_key(&resolved.krate, &resolved.app);
            let message = format!(
                "vespera! merge: `{}` is not `export_app!({})` of crate `{}`, whose OpenAPI \
                 document was found for it — spell the merge path as `<crate>::...::{}`",
                super::openapi_io::display_merge_path(path),
                resolved.app,
                resolved.krate,
                resolved.app
            );
            Some(quote::quote_spanned! { syn::spanned::Spanned::span(path)=>
                const _: () = ::core::assert!(#path::__VESPERA_EXPORT_KEY == #key, #message);
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_linked;
