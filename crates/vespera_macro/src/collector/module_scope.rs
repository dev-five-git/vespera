//! Which route files and handlers are actually part of the compiled crate.
//!
//! The collector walks the route folder on disk, but not every file there is
//! compiled: `#[cfg(feature = "admin")] mod admin;` removes `admin.rs` (and
//! everything below it) when the feature is off. `#[route]` records every
//! handler it expands into `ROUTE_STORAGE`, so a gated module that IS
//! compiled normally reaches the collector through the fast path. The slow
//! path (a file `#[route]` never registered) cannot tell a compiled-out
//! module from one that was merely expanded after `vespera!`, so handlers
//! whose module declaration chain — or the handler itself — carries
//! `#[cfg(..)]` are recorded with those predicates: the router mounts them
//! under the same `#[cfg(..)]` (emitting `routes::admin::handler` for a
//! module the compiler removed would be an "unresolved path" error) and the
//! OpenAPI document leaves them out.
//!
//! Handlers inside an inline `mod name { .. }` block are rejected with a
//! clear error: the file-based router only addresses top-level functions of
//! a route file (`routes::file::handler`), so such a handler could never be
//! mounted.
//!
//! The rejection is decided from the source shape, so two `cfg` cases are
//! deliberate, not feature-aware:
//!
//! - A handler carrying its own `#[cfg(..)]` inside an inline module is
//!   rejected even in a build where that `cfg` is off (a `#[cfg(feature =
//!   "beta")] #[route(get)]` handler in `mod v2 { .. }` errors without
//!   `beta`). The rule does not evaluate features, so it holds in every build
//!   (`tests_inline_cfg`).
//! - A route file gated by a module declaration's `#[cfg(..)]` or an inner
//!   `#![cfg(..)]` takes the slow path, which records only its top-level
//!   handlers and never runs this check (`collector.rs`, the
//!   `!module_cfg.is_empty()` branch). An inline module there is skipped, not
//!   rejected: the gate may compile the whole file out, and rustc never reads
//!   a compiled-out file. The fast path (a `#[route]` storage entry for the
//!   file) still rejects a stored handler whose inline module is recorded
//!   (`stored_routes_inline_module`); a gated file there skips the own-cfg
//!   rejection of its inline modules, as the slow path does (`module_gated`).

use std::path::Path;

use quote::ToTokens;
use syn::{Item, punctuated::Punctuated};

use super::test_scope::is_test_only_predicate;
use crate::{
    route::{check_route_by_meta, extract_route_info},
    schema_macro::{
        cfg_eval::{Predicate, statically_active, statically_false, without_and_with_test},
        file_cache,
    },
};

/// Whether `attrs` gate the item by a `#[cfg(..)]`, directly or through a
/// `cfg_attr` (see [`cfg_predicates`]).
pub(super) fn is_cfg_gated(attrs: &[syn::Attribute]) -> bool {
    !cfg_predicates(attrs).is_empty()
}

/// The predicates of `cfgs` (token text) this build cannot count on. One that
/// is known to hold (`all()`, `true`, an enabled `feature = ".."` inside rustc,
/// see `cfg_eval`) gates nothing in this build and is dropped: the item is
/// compiled in, so it is collected like an ungated one whether or not
/// `#[route]` registered it before `vespera!` ran. A predicate that is known to
/// be false, that only one of a production and a test build satisfies, or that
/// cannot be decided (`unix`, a custom cfg, any feature outside rustc) stays,
/// and the compiler decides under the same `#[cfg(..)]`.
pub(super) fn undecided_cfgs(mut cfgs: Vec<String>) -> Vec<String> {
    cfgs.retain(|cfg| without_and_with_test(cfg) != [Some(true); 2]);
    cfgs
}

/// The predicates (token text) under which an item carrying `attrs` is
/// compiled: its `#[cfg(..)]`s, and the `cfg(q)`s of its `cfg_attr(p, ..)`s
/// as `any(not(p), q)` (the compiler keeps the item under that; a statically
/// true `p` leaves `q`, a statically false one contributes nothing). A
/// `cfg_attr(p, route(..))` gates the handler by `p`: without the attribute
/// the fn is no handler. Any other `cfg_attr` (`cfg_attr(p, derive(..))`)
/// gates nothing.
pub(super) fn cfg_predicates(attrs: &[syn::Attribute]) -> Vec<String> {
    let mut predicates = Vec::new();
    for attr in attrs {
        if attr.path().is_ident("cfg") {
            if let Ok(list) = attr.meta.require_list() {
                predicates.push(list.tokens.to_string());
            }
        } else if attr.path().is_ident("cfg_attr")
            && let Ok((predicate, metas)) = attr
                .meta
                .require_list()
                .and_then(|list| list.parse_args_with(parse_cfg_attr_args))
        {
            cfg_attr_predicates(&predicate, &metas, &mut predicates);
        }
    }
    predicates
}

/// The `(predicate, metas)` of a `cfg_attr(predicate, meta, ..)` argument list.
pub(super) fn parse_cfg_attr_args(
    input: syn::parse::ParseStream<'_>,
) -> syn::Result<(Predicate, Punctuated<syn::Meta, syn::Token![,]>)> {
    let predicate = input.parse()?;
    input.parse::<syn::Token![,]>()?;
    let metas = Punctuated::parse_terminated(input)?;
    Ok((predicate, metas))
}

/// The file arms of a `mod`'s `cfg_attr(p, path = ..)`s, in the order rustc
/// loads them (R73-MR1-L1).
pub(super) struct PathArms {
    /// The arms that can load a file, in source order. The last one is the
    /// first statically true arm, when there is one.
    pub(super) arms: Vec<PathArm>,
    /// The cfg texts (ANDed) of the file under the module's own name, `None`
    /// when a statically true arm takes the path first.
    pub(super) own_name: Option<Vec<String>>,
}

/// One file arm: the path it names, the cfg texts (ANDed) under which rustc
/// loads that path, and whether its own predicate is test-only.
pub(super) struct PathArm {
    pub(super) path: String,
    pub(super) cfgs: Vec<String>,
    pub(super) test_only: bool,
}

/// The file arms of `attrs`. rustc expands every `cfg_attr` in source order
/// and loads the FIRST `path` left, so an arm `i` loads its file only while
/// every earlier undecided `p_j` is false and its own `p_i` holds: each arm
/// carries `not(p_j)` for the earlier undecided ones. A statically true arm
/// ends the list (its path is the one loaded, no own-name file); a statically
/// false one was already dropped by [`cfg_attr_paths`].
pub(super) fn path_arms(attrs: &[syn::Attribute]) -> PathArms {
    arms_of(attrs, true)
}

/// [`path_arms`] with nothing decided by this build: every arm, one whose
/// predicate is known false or that follows a known true one included, and
/// the own-name file beside a known true arm, each under the cfgs that load
/// it. The declaration walk reads these, so a route file this build does not
/// load (`cfg_attr(feature = "pg", path = "pg.rs")` with the feature off) is
/// mounted under the `#[cfg(..)]` that would load it, like the module of a
/// `#[cfg(feature = "pg")] mod pg;`. Left out, it had no declaration at all
/// and its handlers were called through a module that does not exist (E0433).
pub(super) fn gated_path_arms(attrs: &[syn::Attribute]) -> PathArms {
    arms_of(attrs, false)
}

/// The arms of [`path_arms`] (`decided`) or [`gated_path_arms`].
fn arms_of(attrs: &[syn::Attribute], decided: bool) -> PathArms {
    let mut arms = Vec::new();
    let mut earlier_negated: Vec<String> = Vec::new();
    for (predicate, path) in cfg_attr_paths(attrs, decided) {
        if decided && statically_active(&predicate) {
            arms.push(PathArm {
                path,
                cfgs: earlier_negated,
                test_only: false,
            });
            return PathArms {
                arms,
                own_name: None,
            };
        }
        let text = predicate.to_token_stream().to_string();
        let mut cfgs = earlier_negated.clone();
        cfgs.push(text.clone());
        arms.push(PathArm {
            path,
            cfgs,
            test_only: is_test_only_predicate(&text),
        });
        earlier_negated.push(format!("not({text})"));
    }
    PathArms {
        arms,
        own_name: Some(earlier_negated),
    }
}

/// The `(predicate, path)` of every `cfg_attr(predicate, path = "..")` of
/// `attrs`, in source order (R72-MR1-L1: a `mod` may carry several, as
/// `cfg_attr(unix, path = ..)` beside `cfg_attr(not(unix), path = ..)`). A
/// statically false predicate names nothing and is left out when `decided`.
fn cfg_attr_paths(attrs: &[syn::Attribute], decided: bool) -> Vec<(Predicate, String)> {
    let mut paths = Vec::new();
    for attr in attrs {
        if !attr.path().is_ident("cfg_attr") {
            continue;
        }
        let Ok((predicate, metas)) = attr
            .meta
            .require_list()
            .and_then(|list| list.parse_args_with(parse_cfg_attr_args))
        else {
            continue;
        };
        if decided && statically_false(&predicate) {
            continue;
        }
        for meta in &metas {
            if let syn::Meta::NameValue(named) = meta
                && named.path.is_ident("path")
                && let syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(text),
                    ..
                }) = &named.value
            {
                paths.push((predicate.clone(), text.value()));
            }
        }
    }
    paths
}

/// Pushes the `cfg(q)` predicates of `cfg_attr(predicate, metas..)` into
/// `out`, and `predicate` itself for a `route(..)` among `metas`; nested
/// `cfg_attr(inner, ..)`s included (under `all(predicate, inner)`).
fn cfg_attr_predicates(
    predicate: &Predicate,
    metas: &Punctuated<syn::Meta, syn::Token![,]>,
    out: &mut Vec<String>,
) {
    if statically_false(predicate) {
        return;
    }
    for meta in metas {
        if check_route_by_meta(meta) {
            out.push(predicate.to_token_stream().to_string());
            continue;
        }
        let syn::Meta::List(list) = meta else {
            continue;
        };
        if list.path.is_ident("cfg") {
            if let Ok(condition) = list.parse_args::<Predicate>() {
                out.push(gate_under(predicate, &condition));
            }
        } else if list.path.is_ident("cfg_attr")
            && let Ok((inner, inner_metas)) = list.parse_args_with(parse_cfg_attr_args)
        {
            let combined: Predicate = syn::parse_quote!(all(#predicate, #inner));
            cfg_attr_predicates(&combined, &inner_metas, out);
        }
    }
}

/// `condition` as the predicate the item is compiled under when
/// `predicate` gates it: `condition` itself when `predicate` always holds,
/// else `any(not(predicate), condition)`.
fn gate_under(predicate: &Predicate, condition: &Predicate) -> String {
    if statically_active(predicate) {
        condition.to_token_stream().to_string()
    } else {
        let gate: Predicate = syn::parse_quote!(any(not(#predicate), #condition));
        gate.to_token_stream().to_string()
    }
}

/// `<dir>.rs`: the file declaring the module `dir`, appended (not
/// `with_extension`, which would replace the `.v2` of `api.v2`).
pub(super) fn sibling_rs_file(dir: &Path) -> std::path::PathBuf {
    let mut name = dir.as_os_str().to_os_string();
    name.push(".rs");
    std::path::PathBuf::from(name)
}

/// `(module, handler)` of the first `#[route]` handler declared inside an
/// inline `mod { .. }` block of `items` (nested blocks included). Gated
/// blocks (`#[cfg(test)] mod tests { .. }`) are skipped unless `include`
/// says the handler was compiled (it is in `ROUTE_STORAGE`).
pub(super) fn inline_mod_route(
    items: &[Item],
    include: &dyn Fn(&str) -> bool,
) -> Option<(String, String)> {
    inline_mod_route_where(items, false, include, &|_| true)
}

/// [`inline_mod_route`] restricted to handlers `accept` admits — every hit is
/// considered, so a rejected first hit never hides a later one.  `gated`:
/// `items` sit inside a `#[cfg]`-gated module already (a nested
/// `mod tests { mod fixtures { .. } }` is as gated as `tests`).
fn inline_mod_route_where(
    items: &[Item],
    gated: bool,
    include: &dyn Fn(&str) -> bool,
    accept: &dyn Fn(&str) -> bool,
) -> Option<(String, String)> {
    items.iter().find_map(|item| {
        let Item::Mod(module) = item else {
            return None;
        };
        let (_, content) = module.content.as_ref()?;
        let gated = gated || is_cfg_gated(&module.attrs);
        content
            .iter()
            .find_map(|inner| match inner {
                Item::Fn(handler) if extract_route_info(&handler.attrs).is_some() => {
                    let name = handler.sig.ident.to_string();
                    ((!gated || include(&name)) && accept(&name))
                        .then(|| (syn::ext::IdentExt::unraw(&module.ident).to_string(), name))
                }
                _ => None,
            })
            .or_else(|| inline_mod_route_where(content, gated, include, accept))
    })
}

/// The compile error for a handler found by [`inline_mod_route`].
pub(super) fn inline_mod_route_error(file: &Path, (module, handler): &(String, String)) -> String {
    format!(
        "vespera! macro: `#[route]` handler `{handler}` is declared inside the inline module `mod {module} {{ .. }}` in '{}'. Route handlers must be top-level functions of a route file — move `{handler}` out of `mod {module}` to the top level of this file, which keeps its route path. (Moving it into its own file `{module}.rs` instead would change the route to `/{module}`.)",
        file.display()
    )
}

/// `(module, handler)` of a fast-path `file`'s stored handler declared inside
/// an inline module.  `#[route]` recorded where each handler sits, so a known
/// inline one is rejected without re-parsing; only handlers whose scope could
/// not be located fall back to the source scan.  Inside rust-analyzer every
/// handler takes the source scan: the storage still holds the entry of a
/// handler since moved out of its inline module (a different scope, so it
/// was never replaced), which would keep the error alive.  The module
/// reported is the innermost one (`inner` of a stored `v2::inner`), as the
/// source scan reports it.
///
/// `module_gated` (the file's module chain or inner `#![cfg(..)]` gates it)
/// skips the own-cfg check, as the slow path skips a gated file's inline
/// modules: the gate may compile the file out.
pub(super) fn stored_routes_inline_module(
    file: &Path,
    stored_routes: &[&crate::route_impl::StoredRouteInfo],
    module_gated: bool,
) -> Option<(String, String)> {
    stored_inline_module(file, stored_routes).or_else(|| {
        if module_gated {
            None
        } else {
            own_cfg_inline_module(file)
        }
    })
}

/// [`stored_routes_inline_module`] over the stored entries alone.
fn stored_inline_module(
    file: &Path,
    stored_routes: &[&crate::route_impl::StoredRouteInfo],
) -> Option<(String, String)> {
    let in_ide = crate::macro_storage::in_long_lived_server();
    if !in_ide
        && let Some(found) = stored_routes.iter().find_map(|stored| {
            stored
                .inline_module
                .as_ref()
                .filter(|module| !module.is_empty())
                .map(|module| {
                    let innermost = module.rsplit("::").next().unwrap_or(module);
                    (innermost.to_string(), stored.fn_name.clone())
                })
        })
    {
        return Some(found);
    }
    let stored_names: Vec<&str> = stored_routes
        .iter()
        .filter(|stored| in_ide || stored.inline_module.is_none())
        .map(|stored| stored.fn_name.as_str())
        .collect();
    if stored_names.is_empty() {
        return None;
    }
    // The stored entries that record an inline module: such a handler is
    // compiled inside one, whatever top-level handler shares its name.
    let inline_stored: Vec<&str> = stored_routes
        .iter()
        .filter(|stored| {
            stored
                .inline_module
                .as_deref()
                .is_some_and(|m| !m.is_empty())
        })
        .map(|stored| stored.fn_name.as_str())
        .collect();
    stored_inline_mod_route(file, &stored_names, &inline_stored)
}

/// Whether the fast-path `file` declares one of its stored handlers inside an
/// inline module. Only files whose text contains an inline `mod` are parsed.
///
/// A name is an inline handler when a stored entry records an inline module
/// for it (`inline_stored`); otherwise a top-level handler of the same name
/// means the stored entry is that one, and the inline twin is not stored.
pub(super) fn stored_inline_mod_route(
    file: &Path,
    stored_names: &[&str],
    inline_stored: &[&str],
) -> Option<(String, String)> {
    let content = file_cache::get_file_content(file)?;
    if !content.contains("mod") || !content.contains('#') {
        return None;
    }
    // [`inline_mod_route_where`] with `include` = `accept` = stored: a gated
    // block's handler counts exactly when it is stored, like any other.
    let facts = file_routes(file)?;
    let routes = facts.routes.as_ref()?;
    routes
        .inline
        .iter()
        .find(|(_, name)| {
            stored_names.contains(&name.as_str())
                && (inline_stored.contains(&name.as_str()) || !routes.top_level.contains(name))
        })
        .cloned()
}

/// The `#[route]` handlers of one file, read off its `file_facts` (one parse,
/// kept while the file is unchanged): every `vespera!` asks for each
/// fast-path file.
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) struct FileRoutes {
    /// Top-level handler names.
    top_level: std::collections::HashSet<String>,
    /// `(module, handler)` of every handler inside an inline module, in
    /// [`inline_mod_route_where`]'s search order.
    inline: Vec<(String, String)>,
    /// The first handler [`own_cfg_inline`] finds.
    own_cfg: Option<(String, String)>,
}

/// The first handler inside an ungated inline module that carries its own
/// `#[cfg(..)]` / `cfg_attr`, from the source shape alone. Such a handler is
/// rejected in every build (see the module docs), whether or not this build
/// compiled it, so the fast path (which only sees stored entries) checks it
/// too. A gated module is skipped, as [`inline_mod_route_where`] skips it.
fn own_cfg_inline(items: &[Item]) -> Option<(String, String)> {
    items.iter().find_map(|item| {
        let Item::Mod(module) = item else {
            return None;
        };
        let (_, content) = module.content.as_ref()?;
        if is_cfg_gated(&module.attrs) {
            return None;
        }
        content
            .iter()
            .find_map(|inner| match inner {
                Item::Fn(handler)
                    if extract_route_info(&handler.attrs).is_some()
                        && is_cfg_gated(&handler.attrs) =>
                {
                    Some((
                        syn::ext::IdentExt::unraw(&module.ident).to_string(),
                        handler.sig.ident.to_string(),
                    ))
                }
                _ => None,
            })
            .or_else(|| own_cfg_inline(content))
    })
}

/// [`own_cfg_inline`] of a fast-path `file`, read off the cached parse; the
/// same source-text guard as [`stored_inline_mod_route`] skips the parse for a
/// file with no inline module.
fn own_cfg_inline_module(file: &Path) -> Option<(String, String)> {
    let content = file_cache::get_file_content(file)?;
    if !content.contains("mod") || !content.contains('#') {
        return None;
    }
    file_routes(file)?.routes.as_ref()?.own_cfg.clone()
}

/// The facts holding `file`'s [`FileRoutes`] (`routes` is `None` when the
/// file does not parse).
fn file_routes(file: &Path) -> Option<std::sync::Arc<super::file_facts::FileFacts>> {
    super::file_facts::of(file)
}

/// The [`FileRoutes`] of a file's `items`.
pub(super) fn file_routes_of(items: &[Item]) -> FileRoutes {
    fn inline(items: &[Item], out: &mut Vec<(String, String)>) {
        let inline_mods = items.iter().filter_map(|item| match item {
            Item::Mod(syn::ItemMod {
                ident,
                content: Some((_, content)),
                ..
            }) => Some((ident, content)),
            _ => None,
        });
        for (ident, content) in inline_mods {
            for inner in content {
                if let Item::Fn(handler) = inner
                    && extract_route_info(&handler.attrs).is_some()
                {
                    out.push((
                        syn::ext::IdentExt::unraw(ident).to_string(),
                        handler.sig.ident.to_string(),
                    ));
                }
            }
            inline(content, out);
        }
    }
    let mut routes = FileRoutes {
        top_level: items
            .iter()
            .filter_map(|item| match item {
                Item::Fn(handler) if extract_route_info(&handler.attrs).is_some() => {
                    Some(handler.sig.ident.to_string())
                }
                _ => None,
            })
            .collect(),
        inline: Vec::new(),
        own_cfg: own_cfg_inline(items),
    };
    inline(items, &mut routes.inline);
    routes
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::top_level_only("#[route(get)] pub async fn a() {}", None)]
    #[case::inline("mod v2 { #[route(get)] pub async fn b() {} }", Some(("v2", "b")))]
    #[case::nested("mod v2 { mod inner { #[vespera::route] pub async fn c() {} } }", Some(("inner", "c")))]
    #[case::gated_skipped("#[cfg(test)] mod tests { #[route(get)] pub async fn t() {} }", None)]
    #[case::nested_in_gated_skipped(
        "#[cfg(test)] mod tests { mod fixtures { #[route(get)] pub async fn probe() {} } }",
        None
    )]
    #[case::non_route_fn("mod helpers { pub fn h() {} }", None)]
    #[case::declaration_only("mod other;", None)]
    // A raw identifier names the module without its `r#` (the advice would
    // otherwise say `r#b.rs` / `/r#b`).
    #[case::raw_module("mod r#b { #[route(get)] pub async fn list() {} }", Some(("b", "list")))]
    #[case::raw_nested_module(
        "mod v2 { mod r#inner { #[route(get)] pub async fn c() {} } }",
        Some(("inner", "c"))
    )]
    fn finds_inline_module_routes(#[case] src: &str, #[case] expected: Option<(&str, &str)>) {
        let file: syn::File = syn::parse_str(src).unwrap();
        let found = inline_mod_route(&file.items, &|_| false);
        assert_eq!(
            found.as_ref().map(|(m, f)| (m.as_str(), f.as_str())),
            expected
        );
    }

    #[test]
    fn stored_inline_route_detection() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("users.rs");
        std::fs::write(
            &file,
            "#[route(get)] pub async fn list() {}\n#[cfg(test)] mod tests { #[route(get)] pub async fn probe() {} }\nmod v2 { #[route(get)] pub async fn list() {} }",
        )
        .unwrap();
        let plain = dir.path().join("plain.rs");
        std::fs::write(&plain, "pub async fn list() {}").unwrap();
        file_cache::bump_epoch();

        // `list` is also a top-level route: the stored entry is that one.
        assert_eq!(stored_inline_mod_route(&file, &["list"], &[]), None);
        // `probe` is stored, so the gated test module was compiled.
        assert_eq!(
            stored_inline_mod_route(&file, &["list", "probe"], &[]),
            Some(("tests".to_string(), "probe".to_string()))
        );
        // A stored entry that records the inline module of `list` settles it
        // even though a top-level `list` exists (rust-analyzer path).
        assert_eq!(
            stored_inline_mod_route(&file, &["list"], &["list"]),
            Some(("v2".to_string(), "list".to_string()))
        );
        assert_eq!(stored_inline_mod_route(&plain, &["list"], &[]), None);
        assert_eq!(
            stored_inline_mod_route(&dir.path().join("missing.rs"), &["list"], &[]),
            None
        );
        // A first hit shadowed by a top-level handler never hides a later one.
        let shadowed = dir.path().join("shadowed.rs");
        std::fs::write(
            &shadowed,
            "#[route(get)] pub async fn list() {}\nmod a { #[route(get)] pub async fn list() {} }\nmod b { #[route(post)] pub async fn create() {} }",
        )
        .unwrap();
        file_cache::bump_epoch();
        assert_eq!(
            stored_inline_mod_route(&shadowed, &["list", "create"], &[]),
            Some(("b".to_string(), "create".to_string()))
        );
        // rust-analyzer still stores `moved` in `mod old` after it moved to
        // the top level: the IDE re-reads the file instead of trusting it.
        let moved = dir.path().join("moved.rs");
        std::fs::write(&moved, "#[route(get)] pub async fn moved() {}").unwrap();
        file_cache::bump_epoch();
        let stale = crate::route_impl::StoredRouteInfo {
            own_test_only: false,
            fn_name: "moved".to_string(),
            inline_module: Some("old".to_string()),
            ..Default::default()
        };
        let current = crate::route_impl::StoredRouteInfo {
            own_test_only: false,
            inline_module: Some(String::new()),
            ..stale.clone()
        };
        assert_eq!(
            stored_routes_inline_module(&moved, &[&stale, &current], false),
            Some(("old".to_string(), "moved".to_string()))
        );
        // A nested stored scope reports its innermost module, like the
        // source scan (never the `v2::inner` path as a file name).
        let nested = crate::route_impl::StoredRouteInfo {
            own_test_only: false,
            inline_module: Some("v2::inner".to_string()),
            ..stale.clone()
        };
        assert_eq!(
            stored_routes_inline_module(&moved, &[&nested], false),
            Some(("inner".to_string(), "moved".to_string()))
        );
        {
            let _ide = crate::macro_storage::test_ide::force();
            assert_eq!(
                stored_routes_inline_module(&moved, &[&stale, &current], false),
                None
            );
        }
        let message = inline_mod_route_error(&file, &("v2".to_string(), "list".to_string()));
        assert!(
            message.contains("inline module `mod v2 { .. }`"),
            "{message}"
        );
        // Moving the handler into `v2.rs` would serve it at `/v2`, not
        // `/<file>`, so the advice must say the file move changes the URL.
        assert!(
            message.contains("to the top level of this file"),
            "{message}"
        );
        assert!(message.contains("change the route to `/v2`"), "{message}");
    }

    /// The fast-path scan names a raw inline module without its `r#`, like
    /// the source scan does, so the advice tells the user the real file name.
    #[test]
    fn stored_inline_raw_module_is_named_without_its_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("users.rs");
        std::fs::write(&file, "mod r#b { #[route(get)] pub async fn list() {} }").unwrap();
        file_cache::bump_epoch();
        let found = stored_inline_mod_route(&file, &["list"], &[]);
        assert_eq!(found, Some(("b".to_string(), "list".to_string())));
        let message = inline_mod_route_error(&file, &found.unwrap());
        assert!(message.contains("mod b { .. }"), "{message}");
        assert!(message.contains("change the route to `/b`"), "{message}");
    }

    /// The `cfg_predicates` of `source` (outer attributes only), without
    /// spaces so the expectations do not depend on token-printing spacing.
    fn attr_cfgs(source: &str) -> Vec<String> {
        let attrs = syn::parse::Parser::parse_str(syn::Attribute::parse_outer, source).unwrap();
        cfg_predicates(&attrs)
            .into_iter()
            .map(|predicate| predicate.replace(' ', ""))
            .collect()
    }

    /// A `cfg_attr(p, cfg(q))` gates a handler (round-32 macrorest-1): rustc
    /// keeps it under `any(not(p), q)`, folded to `q` when `p` always holds,
    /// and dropped when `p` never does. Other `cfg_attr` metas gate nothing.
    #[rstest]
    #[case::cfg_attr_wrapped(
        "#[cfg_attr(feature = \"beta\", cfg(unix))] #[route(post)]",
        &["any(not(feature=\"beta\"),unix)"]
    )]
    #[case::statically_true_folds("#[cfg_attr(all(), cfg(test))]", &["test"])]
    #[case::literal_true_folds("#[cfg_attr(true, cfg(unix))]", &["unix"])]
    #[case::statically_false_drops("#[cfg_attr(false, cfg(unix))]", &[])]
    #[case::cfg_attr_without_cfg("#[cfg_attr(unix, derive(Debug))]", &[])]
    #[case::non_list_meta("#[cfg_attr(feature = \"x\", must_use)]", &[])]
    #[case::unparseable_cfg("#[cfg_attr(unix, cfg(= 1))]", &[])]
    #[case::unparseable_cfg_attr("#[cfg_attr(= 1)]", &[])]
    #[case::nested_cfg_attr(
        "#[cfg_attr(unix, cfg_attr(test, cfg(feature = \"x\")))]",
        &["any(not(all(unix,test)),feature=\"x\")"]
    )]
    #[case::direct_cfg_kept("#[cfg(unix)] #[cfg_attr(feature = \"x\", cfg(test))]", &["unix", "any(not(feature=\"x\"),test)"])]
    fn cfg_attr_gates_items(#[case] source: &str, #[case] expected: &[&str]) {
        assert_eq!(attr_cfgs(source), expected);
        assert_eq!(is_cfg_gated_source(source), !expected.is_empty());
    }

    fn is_cfg_gated_source(source: &str) -> bool {
        let attrs = syn::parse::Parser::parse_str(syn::Attribute::parse_outer, source).unwrap();
        is_cfg_gated(&attrs)
    }

    /// A handler wrapped by `cfg_attr` reaches the collector's `cfg_routes`
    /// through `cfg_predicates` (the call site in `collector.rs`).
    #[test]
    fn cfg_attr_wrapped_handler_is_gated() {
        let file: syn::File = syn::parse_str(
            "#[cfg_attr(feature = \"beta\", cfg(unix))] #[route(post)] pub async fn beta() {}",
        )
        .unwrap();
        let Item::Fn(handler) = &file.items[0] else {
            panic!("expected a fn item");
        };
        assert!(extract_route_info(&handler.attrs).is_some());
        assert_eq!(
            cfg_predicates(&handler.attrs)
                .into_iter()
                .map(|predicate| predicate.replace(' ', ""))
                .collect::<Vec<_>>(),
            ["any(not(feature=\"beta\"),unix)"]
        );
    }
}
