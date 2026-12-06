//! R111-A: a crate glob (`use crate::models::*;`) decides a bare `Map` / `JsonValue` by
//! its module when that module has a body in this file, and a glob that cannot be
//! followed (a module in another file, an external crate) does not exempt the name, so
//! its `Schema` assertion stays (loud, never a silent serde_json reading).

use syn::visit::Visit;

use super::{DeriveSite, UseCollector};

fn collect(src: &str) -> UseCollector {
    let file = syn::parse_str::<syn::File>(src).expect("the source parses");
    let mut collector = UseCollector::default();
    collector.visit_file(&file);
    collector
}

/// The scope chain of the derive `Page` of `src` (declared at the root in these cases).
fn page_scopes(collector: &UseCollector) -> Vec<Vec<String>> {
    collector
        .scopes_of(&DeriveSite::named("Page"))
        .expect("the derive is declared")
}

#[rstest::rstest]
#[case::own_map_of_the_followed_module(
    "mod models { pub struct Map; } use crate::models::*; pub struct Page;",
    false
)]
#[case::followed_re_export_of_serde_map(
    "mod models { pub use serde_json::Map; } use crate::models::*; pub struct Page;",
    true
)]
#[case::followed_serde_glob(
    "mod models { pub use serde_json::*; } use crate::models::*; pub struct Page;",
    true
)]
#[case::followed_renamed_serde_map_binds_nothing(
    "mod models { pub use serde_json::Map as Json; } use crate::models::*; pub struct Page;",
    false
)]
#[case::followed_other_crate_map_is_not_serde(
    "mod models { pub use crate::other::Map; } use crate::models::*; pub struct Page;",
    false
)]
#[case::empty_followed_module_asserts(
    "mod models { } use crate::models::*; pub struct Page;",
    false
)]
#[case::module_in_another_file_asserts("mod models; use crate::models::*; pub struct Page;", false)]
#[case::unfollowable_crate_glob_asserts("use crate::prelude::*; pub struct Page;", false)]
#[case::unfollowable_sea_orm_glob_asserts("use sea_orm::prelude::*; pub struct Page;", false)]
#[case::ancestor_cycle_terminates(
    "mod a { pub use crate::b::*; } mod b { pub use crate::a::*; } use crate::a::*; pub struct Page;",
    false
)]
#[case::glob_back_to_the_parent_is_not_followed(
    "mod models { pub use super::*; } use crate::models::*; pub struct Page;",
    false
)]
fn a_followed_crate_glob_decides_the_bare_map(#[case] src: &str, #[case] exempt: bool) {
    let collector = collect(src);
    let scopes = page_scopes(&collector);
    assert_eq!(
        collector.imports_serde_json_map(Some(scopes.as_slice())),
        exempt,
        "{src}"
    );
    assert_eq!(collector.binds_bare_map(&scopes), exempt, "{src}");
}

#[rstest::rstest]
#[case::followed_re_export_of_sea_orm_json_value(
    "mod models { pub use sea_orm::JsonValue; } use crate::models::*; pub struct Page;",
    true,
    Some("sea_orm::JsonValue")
)]
#[case::followed_own_json_value(
    "mod models { pub struct JsonValue; } use crate::models::*; pub struct Page;",
    false,
    None
)]
#[case::module_in_another_file_asserts(
    "mod models; use crate::models::*; pub struct Page;",
    false,
    None
)]
fn a_followed_crate_glob_decides_the_bare_json_value(
    #[case] src: &str,
    #[case] imports: bool,
    #[case] target: Option<&str>,
) {
    let collector = collect(src);
    let scopes = page_scopes(&collector);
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

/// A chain of `links` modules, each gluing the next by a glob, ending at serde_json's `Map`
/// (`links` is the number of globs the derive follows to reach it).
fn glob_chain(links: usize) -> String {
    use std::fmt::Write as _;
    let mut src = String::new();
    for index in 0..links {
        let _ = write!(src, "mod m{index} {{ pub use crate::m{}::*; }} ", index + 1);
    }
    let _ = write!(
        src,
        "mod m{links} {{ pub use serde_json::Map; }} use crate::m0::*; pub struct Page;"
    );
    src
}

#[test]
fn a_glob_chain_is_followed_up_to_the_depth_limit() {
    let within = collect(&glob_chain(3));
    let scopes = page_scopes(&within);
    assert!(within.imports_serde_json_map(Some(scopes.as_slice())));

    let beyond = collect(&glob_chain(20));
    let scopes = page_scopes(&beyond);
    assert!(!beyond.imports_serde_json_map(Some(scopes.as_slice())));
}
