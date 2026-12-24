use std::fs;

use tempfile::TempDir;

use super::*;

fn publish(vespera_dir: &Path, krate: &str, app: &str) -> PathBuf {
    let path = export_spec_path(vespera_dir, krate, app);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "{}").unwrap();
    path
}

fn route_at(path: &str) -> RouteMetadata {
    serde_json::from_value(serde_json::json!({
        "method": "get",
        "path": path,
        "function_name": "handler",
        "module_path": "routes::x",
        "file_path": "src/routes/x.rs",
    }))
    .unwrap()
}

/// Only a path-final catch-all is marked, under its OpenAPI template (the
/// `*` dropped); a plain parameter or a static path is not.
#[test]
fn catch_all_templates_list_the_final_catch_alls() {
    let routes = [
        route_at("/files/{*rest}"),
        route_at("/users/{id}"),
        route_at("/a/{x}/{*tail}"),
        route_at("/static"),
    ];
    let templates = catch_all_templates(&routes);
    assert_eq!(
        templates,
        BTreeMap::from([
            ("/files/{rest}".to_string(), "rest".to_string()),
            ("/a/{x}/{tail}".to_string(), "tail".to_string()),
        ])
    );
}

/// The marked template maps back to its axum catch-all; anything else is
/// unchanged, and a marker without a matching final parameter is ignored.
#[test]
fn axum_path_restores_the_marked_catch_all_star() {
    let markers = BTreeMap::from([("/files/{rest}".to_string(), "rest".to_string())]);
    assert_eq!(axum_path("/files/{rest}", &markers), "/files/{*rest}");
    assert_eq!(axum_path("/users/{id}", &markers), "/users/{id}");
    assert_eq!(axum_path("/files/{other}", &markers), "/files/{other}");
}

/// The marker reaches a typed reader's output never: a spec read as
/// `OpenApi` and written back (what a merge does, and what a user-visible
/// document is serialized from) has no catch-all key, while the raw reader
/// still sees it.
#[test]
fn catch_all_marker_never_reaches_the_typed_document() {
    let exported = format!(
        r#"{{"openapi":"3.1.0","info":{{"title":"c","version":"1"}},"paths":{{}},"{CATCH_ALL_KEY}":{{"/f/{{rest}}":"rest"}}}}"#
    );
    assert!(catch_all_markers(&exported).is_some());
    let typed: vespera_core::openapi::OpenApi = serde_json::from_str(&exported).unwrap();
    let written = serde_json::to_string(&typed).unwrap();
    assert!(!written.contains(CATCH_ALL_KEY), "{written}");
    assert!(!written.contains("x-vespera"), "{written}");
}

/// A spec with the marker key is exact (even with no entries); one without
/// it is read leniently.
#[test]
fn catch_all_markers_distinguish_marked_and_older_specs() {
    assert_eq!(catch_all_markers(r#"{"openapi":"3.1.0"}"#), None);
    // Not one JSON object: no markers, as a `Value` parse would have none.
    assert_eq!(catch_all_markers("[1]"), None);
    assert_eq!(catch_all_markers(r#"{"vespera-catch-all":{}} x"#), None);
    // A repeated marker key keeps its last value.
    assert_eq!(
        catch_all_markers(
            r#"{"vespera-catch-all":{"/a/{b}":"b"},"x":[1,{"y":null}],"vespera-catch-all":{"/c/{d}":"d"}}"#
        ),
        Some(BTreeMap::from([("/c/{d}".to_owned(), "d".to_owned())]))
    );
    // Present but undeserializable: lenient, not an empty (exact) map.
    assert_eq!(catch_all_markers(r#"{"vespera-catch-all":5}"#), None);
    assert_eq!(
        catch_all_markers(r#"{"vespera-catch-all":{"/f/{rest}":5}}"#),
        None
    );
    assert_eq!(
        catch_all_markers(r#"{"vespera-catch-all":{}}"#),
        Some(BTreeMap::new())
    );
    assert_eq!(
        catch_all_markers(r#"{"vespera-catch-all":{"/f/{rest}":"rest"}}"#),
        Some(BTreeMap::from([(
            "/f/{rest}".to_string(),
            "rest".to_string()
        )]))
    );
}

fn resolve(path: &str, uses: &str, vespera_dir: &Path) -> Option<(String, String)> {
    let file = vespera_dir.join("call_site.rs");
    fs::write(&file, uses).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let aliases = use_aliases(Some(&file));
    resolve_export(&syn::parse_str(path).unwrap(), &aliases, vespera_dir)
        .map(|resolved| (resolved.krate, resolved.app))
}

fn pair(krate: &str, app: &str) -> (String, String) {
    (krate.to_string(), app.to_string())
}

#[test]
fn merge_paths_resolve_to_crate_scoped_exports() {
    let temp = TempDir::new().unwrap();
    let _crate = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "parent");
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "--extern
child=/t/libchild.rlib
--extern
other=/t/libother.rlib
--extern
dep=/t/librenamed_pkg-0a1b2c3d.rlib",
    );
    let dir = temp.path();
    publish(dir, "child", "ChildApp");
    publish(dir, "other", "ChildApp");
    publish(dir, "renamed_pkg", "OnlyApp");
    publish(dir, "parent", "LocalApp");

    // The first segment picks among same-named exports.
    assert_eq!(
        resolve("child::ChildApp", "", dir),
        Some(pair("child", "ChildApp"))
    );
    assert_eq!(
        resolve("other::ChildApp", "", dir),
        Some(pair("other", "ChildApp"))
    );
    // `use .. as Alias` resolves to the export name and its crate.
    assert_eq!(
        resolve("Admin", "use other::ChildApp as Admin;", dir),
        Some(pair("other", "ChildApp"))
    );
    assert_eq!(
        resolve(
            "kids::ChildApp",
            "use ::child as kids; use std::{fmt, io::*};",
            dir
        ),
        Some(pair("child", "ChildApp"))
    );
    assert_eq!(
        resolve("ChildApp", "use child::{ChildApp}; fn helper() {}", dir),
        Some(pair("child", "ChildApp"))
    );
    // Local modules and `crate::` paths fall back to the current crate.
    assert_eq!(
        resolve("crate::api::LocalApp", "", dir),
        Some(pair("parent", "LocalApp"))
    );
    assert_eq!(
        resolve("api::LocalApp", "", dir),
        Some(pair("parent", "LocalApp"))
    );
    // A renamed dependency: the unique exporter of that app name.
    assert_eq!(
        resolve("dep::OnlyApp", "", dir),
        Some(pair("renamed_pkg", "OnlyApp"))
    );
    // A renamed dependency without that export: its own (absent) file is
    // reported, never another crate's export of the app.
    assert_eq!(
        resolve("dep::ChildApp", "", dir),
        Some(pair("renamed_pkg", "ChildApp"))
    );
    // ... and the ambiguity itself is a compile error naming the
    // candidates; a found or unique export is not.
    let ambiguous = |path: &str| {
        let path: syn::Path = syn::parse_str(path).unwrap();
        let resolved = resolve_export(&path, &UseAliases::default(), dir);
        ambiguous_export_error(&path, resolved, dir)
    };
    insta::assert_snapshot!(
        "ambiguous_export",
        ambiguous("dep::ChildApp")
            .unwrap()
            .replace(&export_root(dir).display().to_string(), "<EXPORT>")
    );
    assert_eq!(ambiguous("child::ChildApp"), None);
    // A bare name that no crate of the current one exports is an ambiguity
    // (not a missing export of a named crate, R46-MR5-L1).
    assert!(
        ambiguous("ChildApp")
            .unwrap()
            .contains("does not name the crate that exports `ChildApp`")
    );
    assert_eq!(ambiguous("dep::OnlyApp"), None);
    assert_eq!(ambiguous("dep::Missing"), None);
    assert_eq!(
        ambiguous_export_error(
            &syn::parse_str("dep::ChildApp").unwrap(),
            resolve_export(
                &syn::parse_str("dep::ChildApp").unwrap(),
                &UseAliases::default(),
                &dir.join("absent")
            ),
            &dir.join("absent")
        ),
        None
    );
    assert_eq!(
        resolve("dep::Missing", "", dir),
        Some(pair("renamed_pkg", "Missing"))
    );
}

/// A renamed dependency (`dep::SharedApp`) whose app name the current crate
/// also exports resolves to the other exporter, not to the current crate.
/// A bare name stays with the current crate, and with two other exporters
/// the current crate is the fallback as before.
#[test]
fn renamed_dependency_prefers_the_other_exporter_over_the_current_crate() {
    let temp = TempDir::new().unwrap();
    let _crate = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "parent");
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "--extern
dep=/t/libchild-0a1b2c3d.rlib",
    );
    let dir = temp.path();
    publish(dir, "parent", "SharedApp");
    publish(dir, "child", "SharedApp");
    assert_eq!(
        resolve("dep::SharedApp", "", dir),
        Some(pair("child", "SharedApp"))
    );
    assert_eq!(
        resolve("SharedApp", "", dir),
        Some(pair("parent", "SharedApp"))
    );
    // The extern name is its crate whatever else exports the app.
    publish(dir, "other", "SharedApp");
    assert_eq!(
        resolve("dep::SharedApp", "", dir),
        Some(pair("child", "SharedApp"))
    );
    assert_eq!(
        resolve("SharedApp", "", dir),
        Some(pair("parent", "SharedApp"))
    );
}

/// An extern name whose crate does not export the app (round-45 LOW
/// regression): a local `mod api { pub struct AdminApp; }` beside a
/// dependency crate named `api` without `AdminApp` resolves to the current
/// crate's export, as it did before the extern-first rule. Another crate's
/// export is never the fallback: with only `other` exporting `AdminApp`, the
/// extern path stays `api`'s (missing, reported when the spec is read).
#[test]
fn extern_name_without_its_export_falls_back_to_the_current_crate() {
    let _crate = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "parent");
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "--extern
api=/t/libapi.rlib
--extern
other=/t/libother.rlib",
    );
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    publish(dir, "parent", "AdminApp");
    publish(dir, "other", "AdminApp");
    assert_eq!(
        resolve("api::AdminApp", "", dir),
        Some(pair("parent", "AdminApp"))
    );
    // The extern crate's own export still wins over the local one.
    publish(dir, "api", "AdminApp");
    assert_eq!(
        resolve("api::AdminApp", "", dir),
        Some(pair("api", "AdminApp"))
    );

    // Neither `api` nor the current crate exports it: `api`'s missing path,
    // never `other`'s export.
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    publish(dir, "other", "AdminApp");
    assert_eq!(
        resolve("api::AdminApp", "", dir),
        Some(pair("api", "AdminApp"))
    );
}

/// A first segment the compiler was not given as `--extern` is a local
/// module or item: `routes::SharedApp` (and `inner::SharedApp`) keeps the
/// current crate's own export even when another crate exports the same
/// app name. Only the `--extern` name (`dep::SharedApp`) is another crate.
#[test]
fn local_module_path_keeps_the_current_crate_over_an_extern_crate() {
    let temp = TempDir::new().unwrap();
    let _crate = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "parent");
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "--extern
dep=/t/libchild-0a1b2c3d.rlib",
    );
    let dir = temp.path();
    publish(dir, "parent", "SharedApp");
    publish(dir, "child", "SharedApp");
    assert_eq!(
        resolve("routes::SharedApp", "", dir),
        Some(pair("parent", "SharedApp"))
    );
    assert_eq!(
        resolve("inner::SharedApp", "", dir),
        Some(pair("parent", "SharedApp"))
    );
    assert_eq!(
        resolve("dep::SharedApp", "", dir),
        Some(pair("child", "SharedApp"))
    );
}

/// A local path naming an app that no local item exports (`routes::ChildApp`
/// or `crate::ChildApp`, re-exporting `child::ChildApp`) resolves to the
/// only other exporter; an app nobody else exports stays the current
/// crate's. The lookup never reads the crate's sources (no fixture).
#[test]
fn unexported_local_paths_fall_back_to_the_only_other_exporter() {
    let temp = TempDir::new().unwrap();
    let manifest = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", manifest.path());
    let _crate = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "parent");
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "--extern
child=/t/libchild.rlib",
    );
    let dir = temp.path();
    publish(dir, "child", "ChildApp");
    assert_eq!(
        resolve("routes::ChildApp", "", dir),
        Some(pair("child", "ChildApp"))
    );
    assert_eq!(
        resolve("crate::ChildApp", "", dir),
        Some(pair("child", "ChildApp"))
    );
    assert_eq!(
        resolve("crate::Missing", "", dir),
        Some(pair("parent", "Missing"))
    );
}

/// A path whose first segment is an extern crate names that crate's app
/// even when that crate did not export it: another crate's export of the
/// same name is never taken (round-45 R45-MR5-L3). The lookup yields the
/// named crate's (missing) spec, which the merge reports when it reads it.
#[test]
fn extern_path_without_its_export_does_not_fall_back_to_another_crate() {
    let temp = TempDir::new().unwrap();
    let _crate = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "parent");
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "--extern
child=/t/libchild.rlib",
    );
    let dir = temp.path();
    publish(dir, "other", "ChildApp");
    assert_eq!(
        resolve("child::ChildApp", "", dir),
        Some(pair("child", "ChildApp"))
    );
    assert_eq!(
        resolve("child::Missing", "", dir),
        Some(pair("child", "Missing"))
    );
}

/// The crate an extern name stands for: its rlib's crate (a renamed
/// dependency is the crate it was built from), else the name itself.
#[test]
fn extern_names_map_to_the_crate_their_rlib_names() {
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc
--extern
dep=/t/libchild-0a1b2c3d.rlib
--extern=other=/t/libother.rmeta
--extern
noprelude:plain=/t/plain.rlib
--extern
bare",
    );
    let expected: HashMap<String, String> = [
        ("dep", "child"),
        ("other", "other"),
        ("plain", "plain"),
        ("bare", "bare"),
    ]
    .into_iter()
    .map(|(name, krate)| (name.to_owned(), krate.to_owned()))
    .collect();
    assert_eq!(extern_crates(), expected);
}

/// `--extern` names come from the compiler arguments in every form: `name=path`,
/// `--extern=name=path`, options before the name and a bare name.
#[test]
fn extern_crate_names_read_every_extern_form() {
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc
--extern
child=/t/libchild.rlib
--extern=other=/t/libother.rlib
--extern
noprelude:dep=/t/libdep.rlib
--extern
priv,nounused:own=/t/libown.rlib
--extern
bare
--out-dir
/t",
    );
    let expected: HashSet<String> = ["child", "other", "dep", "own", "bare"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        extern_crates().into_keys().collect::<HashSet<String>>(),
        expected
    );
}

/// Found exports get a key assertion; missing ones (reported elsewhere)
/// and an unresolvable environment get none.
#[test]
fn merged_exports_are_checked_at_compile_time() {
    let temp = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    let vespera_dir = crate::vespera_impl::path_utils::find_target_dir(temp.path()).join("vespera");
    publish(&vespera_dir, "child", "ChildApp");
    let call_site = temp.path().join("lib.rs");
    fs::write(&call_site, "use child::ChildApp as Admin;").unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let merge: Vec<syn::Path> = vec![syn::parse_quote!(Admin), syn::parse_quote!(child::Missing)];

    let mut cache = super::super::cache::MergeSpecCache::with_call_site(Some(&call_site));
    let checks = merged_export_checks(&merge, &mut cache);
    assert_eq!(checks.len(), 1);
    let item: syn::Item = syn::parse2(checks[0].clone()).unwrap();
    insta::assert_snapshot!(
        "merged_export_check",
        prettyplease::unparse(&syn::parse_quote!(#item)).replace(
            &format!("{}u64", export_key("child", "ChildApp")),
            "<KEY>u64"
        )
    );

    let _manifest = crate::env_access::test_env::remove_var("CARGO_MANIFEST_DIR");
    let mut cache = super::super::cache::MergeSpecCache::with_call_site(None);
    assert!(merged_export_checks(&merge, &mut cache).is_empty());
}

/// `vespera!` rejects an ambiguous merge path before anything is merged;
/// without a locatable target directory there is nothing to check.
#[test]
fn ambiguous_merge_paths_are_rejected_by_the_cache() {
    let temp = TempDir::new().unwrap();
    let _crate = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "parent");
    let merge: Vec<syn::Path> = vec![syn::parse_quote!(dep::ChildApp)];
    {
        let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
        let vespera_dir =
            crate::vespera_impl::path_utils::find_target_dir(temp.path()).join("vespera");
        let mut cache = super::super::cache::MergeSpecCache::with_call_site(None);
        cache.check_unambiguous(&merge).unwrap();
        publish(&vespera_dir, "child", "ChildApp");
        publish(&vespera_dir, "stale_child", "ChildApp");
        let error = cache.check_unambiguous(&merge).unwrap_err().to_string();
        assert!(
            error.contains("`child`, `stale_child`"),
            "unexpected error: {error}"
        );
    }
    let _manifest = crate::env_access::test_env::remove_var("CARGO_MANIFEST_DIR");
    let mut cache = super::super::cache::MergeSpecCache::with_call_site(None);
    cache.check_unambiguous(&merge).unwrap();
}

/// `use child::{self, X}` (and `self as c`) alias the module itself.
#[test]
fn self_imports_alias_the_module() {
    let temp = TempDir::new().unwrap();
    let file = temp.path().join("lib.rs");
    std::fs::write(
        &file,
        "use child::{self, ChildApp}; use other::{self as o}; use {self};",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let aliases = use_aliases(Some(&file));
    assert_eq!(aliases.paths.get("child"), Some(&vec!["child".to_string()]));
    assert_eq!(aliases.paths.get("o"), Some(&vec!["other".to_string()]));
    assert_eq!(
        aliases.paths.get("ChildApp"),
        Some(&vec!["child".to_string(), "ChildApp".to_string()])
    );
    assert!(!aliases.paths.contains_key("self"));
}

/// A `use` inside a function body (where `vespera!` is usually called) or
/// an inline module is an alias of the call site too.
#[test]
fn aliases_inside_a_function_body_and_inline_modules_count() {
    let temp = TempDir::new().unwrap();
    let file = temp.path().join("app.rs");
    std::fs::write(
            &file,
            "pub fn create_app() { use child::ChildApp as Admin; }\nmod inner { use other::Other as O; }\n",
        )
        .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let aliases = use_aliases(Some(&file));
    assert_eq!(
        aliases.paths.get("Admin"),
        Some(&vec!["child".to_string(), "ChildApp".to_string()])
    );
    assert_eq!(
        aliases.paths.get("O"),
        Some(&vec!["other".to_string(), "Other".to_string()])
    );
}

/// The same local name bound to two paths in two scopes of one file is
/// neither alias: the call site's scope is unknown.
#[test]
fn a_name_bound_to_two_paths_in_two_scopes_is_ambiguous() {
    let temp = TempDir::new().unwrap();
    let file = temp.path().join("app.rs");
    std::fs::write(
        &file,
        "use admin_crate::AdminApp as App;\n\
             pub mod public { use public_crate::PublicApp as App; }\n\
             pub mod third { use admin_crate::AdminApp as App; }\n\
             use other::Other as Same;\n\
             pub mod again { use other::Other as Same; }\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let aliases = use_aliases(Some(&file));
    assert!(aliases.ambiguous.contains("App"));
    assert!(!aliases.paths.contains_key("App"));
    // Equal bindings are one alias.
    assert_eq!(
        aliases.paths.get("Same"),
        Some(&vec!["other".to_string(), "Other".to_string()])
    );
    let merge: syn::Path = syn::parse_str("App").unwrap();
    assert!(ambiguous_alias_error(&merge, &aliases).is_some());
    let plain: syn::Path = syn::parse_str("Same").unwrap();
    assert!(ambiguous_alias_error(&plain, &aliases).is_none());
    assert!(resolve_export(&merge, &aliases, temp.path()).is_none());
}

/// An alias bound to two paths is an error at the merge path that uses it,
/// not a guess (the cache reports it before anything is merged).
#[test]
fn ambiguous_alias_merge_path_is_rejected_by_the_cache() {
    let temp = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    let call_site = temp.path().join("call_site.rs");
    fs::write(
        &call_site,
        "use admin::AdminApp as App;\npub mod public { use public::PublicApp as App; }\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let mut cache = super::super::cache::MergeSpecCache::with_call_site(Some(&call_site));
    let merge: Vec<syn::Path> = vec![syn::parse_quote!(App)];
    let error = cache.check_unambiguous(&merge).unwrap_err().to_string();
    assert!(error.contains("bound by `use` items"), "{error}");
}

/// A `use` a statically false gate compiles out binds nothing, so it cannot
/// make the live binding ambiguous (R57-MR5-L2).
#[test]
fn a_statically_inactive_use_binds_nothing() {
    let temp = TempDir::new().unwrap();
    let file = temp.path().join("app.rs");
    std::fs::write(
        &file,
        "#[cfg(any())] use other::ChildApp as Admin;\nuse child::ChildApp as Admin;\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let aliases = use_aliases(Some(&file));
    assert!(!aliases.ambiguous.contains("Admin"));
    assert_eq!(
        aliases.paths.get("Admin"),
        Some(&vec!["child".to_string(), "ChildApp".to_string()])
    );
}

/// A `#[cfg(feature)]` / `#[cfg(not(feature))]` twin pair is not an ambiguity:
/// exactly one of the two is compiled in any build (R57-MR5-L2).
#[test]
fn an_undecided_cfg_twin_pair_is_not_ambiguous() {
    let temp = TempDir::new().unwrap();
    let file = temp.path().join("app.rs");
    std::fs::write(
        &file,
        "#[cfg(feature = \"mock\")] use mocks::ChildApp as Admin;\n\
         #[cfg(not(feature = \"mock\"))] use real::ChildApp as Admin;\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let aliases = use_aliases(Some(&file));
    assert!(!aliases.ambiguous.contains("Admin"));
    assert!(aliases.paths.contains_key("Admin"));
    let merge: syn::Path = syn::parse_str("Admin").unwrap();
    assert!(ambiguous_alias_error(&merge, &aliases).is_none());
}

/// An ungated `use` decides over a gated one of the same name, whatever the
/// source order: the gated one is only in effect in some builds.
#[test]
fn an_ungated_use_wins_over_an_undecided_cfg_one() {
    let temp = TempDir::new().unwrap();
    let file = temp.path().join("app.rs");
    std::fs::write(
        &file,
        "#[cfg(feature = \"mock\")] use mocks::ChildApp as Admin;\nuse real::ChildApp as Admin;\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let aliases = use_aliases(Some(&file));
    assert!(!aliases.ambiguous.contains("Admin"));
    assert_eq!(
        aliases.paths.get("Admin"),
        Some(&vec!["real".to_string(), "ChildApp".to_string()])
    );
}

#[test]
fn aliases_without_a_readable_call_site_are_empty() {
    assert_eq!(use_aliases(None), UseAliases::default());
    assert_eq!(
        use_aliases(Some(Path::new("missing/call_site.rs"))),
        UseAliases::default()
    );
}

#[test]
fn export_crate_and_key() {
    {
        let _crate = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "my_app");
        assert_eq!(current_export_crate(), "my_app");
    }
    let _crate = crate::env_access::test_env::remove_var("CARGO_CRATE_NAME");
    {
        let _pkg = crate::env_access::test_env::set_var("CARGO_PKG_NAME", "my-app");
        assert_eq!(current_export_crate(), "my_app");
    }
    let _pkg = crate::env_access::test_env::remove_var("CARGO_PKG_NAME");
    assert_eq!(current_export_crate(), "default");
    assert_ne!(export_key("a", "App"), export_key("b", "App"));
    assert_eq!(export_key("a", "App"), export_key("a", "App"));
}

/// A `use` under a gated `mod` / `fn` / `impl` / `trait` / method takes the
/// gate of its enclosing item: a statically false one binds nothing and an
/// undecided one never makes a name ambiguous (R62-MR5-M1).
#[test]
fn a_use_under_a_gated_item_takes_the_item_gate() {
    let temp = TempDir::new().unwrap();
    let file = temp.path().join("app.rs");
    std::fs::write(
        &file,
        "#[cfg(any())] mod off { use other::ChildApp as Admin; }\n\
         use child::ChildApp as Admin;\n\
         #[cfg(test)] mod tests { use mocks::ChildApp as Admin; }\n\
         #[cfg(any())] fn off_fn() { use other::ChildApp as Admin; }\n\
         #[cfg(test)] fn gated_fn() { use mocks::ChildApp as Admin; }\n\
         #[cfg(any())] impl Off { fn f() { use other::ChildApp as Admin; } }\n\
         #[cfg(test)] impl Gated { fn f() { use mocks::ChildApp as Admin; } }\n\
         #[cfg(test)] trait Gate { fn f() { use mocks::ChildApp as Admin; } }\n\
         struct Plain;\n\
         impl Plain { #[cfg(test)] fn gated_method() { use mocks::ChildApp as Admin; } }\n\
         trait Plainer { #[cfg(test)] fn gated_default() { use mocks::ChildApp as Admin; } }\n\
         #[cfg(any())] impl Plainer for Plain { fn g() { use other::ChildApp as Admin; } }\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let aliases = use_aliases(Some(&file));
    assert!(!aliases.ambiguous.contains("Admin"), "{aliases:?}");
    assert_eq!(
        aliases.paths.get("Admin"),
        Some(&vec!["child".to_string(), "ChildApp".to_string()])
    );
}

/// A gated item's `use` alone (no ungated one of the name) still binds the
/// name, and the first gated path in source order wins.
#[test]
fn a_gated_item_use_only_fills_an_unbound_name() {
    let temp = TempDir::new().unwrap();
    let file = temp.path().join("app.rs");
    std::fs::write(
        &file,
        "#[cfg(test)] mod tests { use mocks::ChildApp as Admin; }\n\
         #[cfg(feature = \"mock\")] fn build() { use other::ChildApp as Admin; }\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let aliases = use_aliases(Some(&file));
    assert!(!aliases.ambiguous.contains("Admin"));
    assert_eq!(
        aliases.paths.get("Admin"),
        Some(&vec!["mocks".to_string(), "ChildApp".to_string()])
    );
}
