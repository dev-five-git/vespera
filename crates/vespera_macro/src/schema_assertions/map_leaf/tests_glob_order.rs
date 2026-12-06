//! Round 105 (R105-1, R105-2, R105-3) and the plain-module behaviour of the
//! pre-round-104 helpers (`5a634b56`): the globs of one scope are unordered, a name
//! that a nearer or outer explicit import leaves undecided keeps its `Schema`
//! assertion, and a `cfg` twin alias pair applies the alias target. The plain-module
//! cases (no blocks) pin what the pre-round-104 lookup decided.

use std::cell::LazyCell;

use syn::visit::Visit;

use super::{
    BareImports, BareNames, DeriveSite, UseCollector, bare_names_at, is_serde_json_map_leaf,
};

fn collect(src: &str) -> UseCollector {
    let file = syn::parse_str::<syn::File>(src).expect("the source parses");
    let mut collector = UseCollector::default();
    collector.visit_file(&file);
    collector
}

/// The scope chain of the derive `Page` of `src`, outermost first.
fn page_scopes(collector: &UseCollector) -> Vec<Vec<String>> {
    collector
        .scopes_of(&DeriveSite::named("Page"))
        .expect("the derive is declared")
}

/// The root module's scope, the one a derive in a plain module sits in.
fn root() -> Vec<Vec<String>> {
    vec![Vec::new()]
}

/// The full path a bare `JsonValue` of the derive `Page` of `src` stands for.
fn json_value_target_of_page(src: &str) -> Option<String> {
    let collector = collect(src);
    collector
        .bare_json_value_target(&page_scopes(&collector))
        .map(|path| quote::quote!(#path).to_string().replace(' ', ""))
}

#[rstest::rstest]
#[case::plain_crate_glob_first(
    "use crate::prelude::*; use serde_json::*; #[derive(Schema)] pub struct Page { pub m: Map }"
)]
#[case::plain_serde_glob_first(
    "use serde_json::*; use crate::prelude::*; #[derive(Schema)] pub struct Page { pub m: Map }"
)]
#[case::block_crate_glob_first(
    "mod api { pub fn f() { use crate::prelude::*; use serde_json::*; #[derive(Schema)] pub struct Page { pub m: Map } } }"
)]
#[case::block_serde_glob_first(
    "mod api { pub fn f() { use serde_json::*; use crate::prelude::*; #[derive(Schema)] pub struct Page { pub m: Map } } }"
)]
fn a_serde_json_glob_binds_the_bare_map_in_either_glob_order(#[case] src: &str) {
    let collector = collect(src);
    let scopes = page_scopes(&collector);
    assert!(collector.binds_bare_map(&scopes), "{src}");
    assert!(
        collector.imports_serde_json_map(Some(scopes.as_slice())),
        "{src}"
    );
}

#[rstest::rstest]
#[case::plain_crate_glob_first(
    "use crate::prelude::*; use sea_orm::*; #[derive(Schema)] pub struct Page { pub v: JsonValue }",
    "sea_orm::JsonValue"
)]
#[case::plain_sea_orm_glob_first(
    "use sea_orm::*; use crate::prelude::*; #[derive(Schema)] pub struct Page { pub v: JsonValue }",
    "sea_orm::JsonValue"
)]
#[case::block_crate_glob_first(
    "mod api { pub fn f() { use crate::prelude::*; use sea_orm::*; #[derive(Schema)] pub struct Page { pub v: JsonValue } } }",
    "sea_orm::JsonValue"
)]
#[case::block_sea_orm_glob_first(
    "mod api { pub fn f() { use sea_orm::*; use crate::prelude::*; #[derive(Schema)] pub struct Page { pub v: JsonValue } } }",
    "sea_orm::JsonValue"
)]
fn a_sea_orm_glob_targets_the_json_value_in_either_glob_order(
    #[case] src: &str,
    #[case] target: &str,
) {
    assert_eq!(
        json_value_target_of_page(src).as_deref(),
        Some(target),
        "{src}"
    );
    let collector = collect(src);
    assert!(
        collector.imports_json_value(Some(page_scopes(&collector).as_slice())),
        "{src}"
    );
}

/// R105-2 / R111-A: a bare `Map` that a crate glob leaves undecided keeps its `Schema`
/// assertion, and so does the lone crate glob of a block (its module is not in this file).
#[rstest::rstest]
#[case::nearer_crate_glob_under_an_explicit_serde_map(
    "mod api { use serde_json::Map; pub fn f() { use crate::models::*; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    false
)]
#[case::nearer_crate_glob_under_a_serde_glob(
    "mod api { use serde_json::*; pub fn f() { use crate::models::*; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    false
)]
#[case::lone_crate_glob_of_a_block_asserts(
    "mod api { pub fn f() { use crate::prelude::*; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    false
)]
fn an_undecided_bare_map_keeps_its_assertion(#[case] src: &str, #[case] exempt: bool) {
    let collector = collect(src);
    assert_eq!(
        collector.imports_serde_json_map(Some(page_scopes(&collector).as_slice())),
        exempt,
        "{src}"
    );
}

/// R105-2 end to end: the call-site file's bare `Map` of the derive `Page` is not
/// exempt, so `is_serde_json_map_leaf` answers false and the `Schema` assertion of
/// the leaf is emitted.
#[test]
fn an_undecided_bare_map_of_a_block_is_asserted_from_the_file() {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let file = dir.path().join("undecided_map.rs");
    std::fs::write(
        &file,
        "mod api { use serde_json::Map; pub fn f() { use crate::models::*; #[derive(Schema)] pub struct Page { pub m: Map } } }\n",
    )
    .unwrap();
    let site = DeriveSite::named("Page");
    let bare: BareImports =
        LazyCell::new(
            Box::new(move || bare_names_at(Some(file.as_path()), Some(&site)))
                as Box<dyn FnOnce() -> BareNames>,
        );
    let map: syn::Type = syn::parse_quote!(Map);
    assert!(!is_serde_json_map_leaf(&map, &bare));
}

/// R105-2: a bare `JsonValue` a nearer crate glob leaves undecided is not exempt.
#[test]
fn an_undecided_bare_json_value_is_not_exempt() {
    let src = "mod api { use sea_orm::JsonValue; pub fn f() { use crate::models::*; #[derive(Schema)] pub struct Page { pub v: JsonValue } } }";
    let collector = collect(src);
    assert!(!collector.imports_json_value(Some(page_scopes(&collector).as_slice())));
}

/// R105-3: a `cfg` twin pair of aliases applies the one whose target is an alias
/// (the crate-rooted twin is not), in either source order, as the pre-R104 lookup did.
#[rstest::rstest]
#[case::crate_twin_first(
    "#[cfg(feature = \"legacy\")] use crate::compat::Duration as Dur;\n#[cfg(not(feature = \"legacy\"))] use std::time::Duration as Dur;\n"
)]
#[case::std_twin_first(
    "#[cfg(not(feature = \"legacy\"))] use std::time::Duration as Dur;\n#[cfg(feature = \"legacy\")] use crate::compat::Duration as Dur;\n"
)]
fn a_cfg_twin_alias_pair_applies_its_alias_target(#[case] src: &str) {
    assert_eq!(
        collect(src).crate_aliases(Some(root().as_slice())),
        vec![("Dur".to_owned(), "std::time::Duration".to_owned())],
        "{src}"
    );
}

/// R105-3, block form: the same twin pair in a module that a derive's block sees.
#[test]
fn a_cfg_twin_alias_pair_of_a_module_reaches_its_block() {
    let src = "mod api { #[cfg(feature = \"legacy\")] use crate::compat::Duration as Dur; #[cfg(not(feature = \"legacy\"))] use std::time::Duration as Dur; pub fn f() { #[derive(Schema)] pub struct Page { pub d: Dur } } }";
    let collector = collect(src);
    assert_eq!(
        collector.crate_aliases(Some(page_scopes(&collector).as_slice())),
        vec![("Dur".to_owned(), "std::time::Duration".to_owned())],
        "{src}"
    );
}

/// The pre-R104 plain-module rule kept: an item of the module drops an alias of its
/// name, a `cfg` twin of the item included.
#[test]
fn a_cfg_twin_item_of_the_module_drops_the_alias() {
    let src = "#[cfg(feature = \"legacy\")] pub struct Dur;\n#[cfg(not(feature = \"legacy\"))] use std::time::Duration as Dur;\n";
    assert_eq!(
        collect(src).crate_aliases(Some(root().as_slice())),
        Vec::new(),
        "{src}"
    );
}

/// The plain-module (no blocks) bare-name decisions of the pre-round-104 helpers, pinned
/// for `Map`: an explicit serde_json `Map` or a serde_json glob binds it, and a
/// shadowing item or explicit import of another `Map` leaves it bare. A glob of another
/// crate that cannot be followed (another file) does not exempt it (R111-A).
#[rstest::rstest]
#[case::crate_glob_and_sea_orm_glob("use crate::prelude::*; use sea_orm::*;", false, false)]
#[case::serde_json_glob_alone("use serde_json::*;", true, true)]
#[case::renamed_serde_map_does_not_bind_map(
    "use serde_json::Map as Json; use crate::prelude::*;",
    false,
    false
)]
#[case::std_alias_named_map_shadows_the_glob(
    "use std::collections::BTreeMap as Map; use crate::prelude::*;",
    false,
    false
)]
#[case::item_map_shadows_the_serde_glob("use serde_json::*; pub struct Map;", false, false)]
#[case::crate_glob_alone_asserts("use crate::prelude::*;", false, false)]
fn a_plain_module_map_decision_matches_the_pre_round_104_lookup(
    #[case] src: &str,
    #[case] binds: bool,
    #[case] imports: bool,
) {
    let collector = collect(src);
    let scopes = root();
    assert_eq!(collector.binds_bare_map(&scopes), binds, "{src}");
    assert_eq!(
        collector.imports_serde_json_map(Some(scopes.as_slice())),
        imports,
        "{src}"
    );
}

/// The plain-module `JsonValue` decisions of the pre-round-104 helpers: a SeaORM glob
/// targets it, a serde_json glob does not bring it (serde_json has no `JsonValue`), and a user import
/// or item of the name gives neither.
#[rstest::rstest]
#[case::sea_orm_glob_alone("use sea_orm::*;", true, Some("sea_orm::JsonValue"))]
#[case::serde_json_glob_alone("use serde_json::*;", false, None)]
#[case::crate_glob_alone("use crate::prelude::*;", false, None)]
#[case::crate_glob_and_serde_json_glob("use crate::prelude::*; use serde_json::*;", false, None)]
#[case::user_import_beside_sea_orm_glob(
    "use crate::models::JsonValue; use sea_orm::*;",
    false,
    None
)]
#[case::item_beside_sea_orm_glob("pub struct JsonValue; use sea_orm::*;", false, None)]
fn a_plain_module_json_value_decision_matches_the_pre_round_104_lookup(
    #[case] src: &str,
    #[case] imports: bool,
    #[case] target: Option<&str>,
) {
    let collector = collect(src);
    let scopes = root();
    assert_eq!(
        collector.imports_json_value(Some(scopes.as_slice())),
        imports,
        "{src}"
    );
    let resolved = collector
        .bare_json_value_target(&scopes)
        .map(|path| quote::quote!(#path).to_string().replace(' ', ""));
    assert_eq!(resolved.as_deref(), target, "{src}");
}
