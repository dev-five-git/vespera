//! What the head of a path names: a module, a crate or a type, never a
//! function, constant or static of that name; and where a leading run of
//! `self` / `super` ends up.

use rstest::rstest;

use super::tests_round92::{segs, temp_crate};
use super::*;

/// A handler named like the crate it takes a type from (`pub async fn uuid()`
/// beside `use uuid::Uuid;`): functions and constants live in the value
/// namespace, so whatever goes on after a `use` path's first segment, or
/// globs it, is the crate's. It read as `crate::routes::uuid::Uuid`, a path
/// that does not exist (E0433 in the generated code).
#[rstest]
#[case::named("use uuid::Uuid;", "Uuid", "uuid::Uuid")]
#[case::renamed("use uuid::Uuid as Id;", "Id", "uuid::Uuid")]
#[case::grouped("use uuid::{Uuid, v4::Gen};", "Gen", "uuid::v4::Gen")]
#[case::the_module("use uuid::v4::{self};", "v4", "uuid::v4")]
#[case::the_crate("use uuid::{self as ids};", "ids::Uuid", "uuid::Uuid")]
#[case::a_constant("use LIMIT::Max;", "Max", "LIMIT::Max")]
#[case::a_static("use STATE::Kind;", "Kind", "STATE::Kind")]
fn a_path_head_is_no_function(#[case] import: &str, #[case] name: &str, #[case] expected: &str) {
    let items = "pub async fn uuid() -> u8 { 0 }\nconst LIMIT: u8 = 1;\nstatic STATE: u8 = 1;";
    let routes = format!("{import}\n{items}");
    let (_dir, _guard) = temp_crate(&[("lib.rs", "pub mod routes;"), ("routes.rs", &routes)]);
    let module = segs("crate::routes");
    assert_eq!(
        resolve_name(&segs(name), &module),
        Resolved::Path(segs(expected))
    );
}

/// The glob of such a crate is the crate's too, and so is a glob of a local
/// module that a function shares its name with.
#[test]
fn a_glob_of_a_function_is_a_glob_of_the_module_or_crate() {
    let routes = "use uuid::*;\nuse kinds::*;\npub fn uuid() {}\npub fn kinds() {}\n\
        pub mod kinds { pub struct Kind; }";
    let (_dir, _guard) = temp_crate(&[("lib.rs", "pub mod routes;"), ("routes.rs", routes)]);
    let scope = module_scope(&segs("crate::routes")).unwrap();
    assert_eq!(scope.globs, [segs("uuid"), segs("crate::routes::kinds")]);
}

/// A lone name is imported from every namespace: an item of this module or
/// one a glob brings in, a type or a value.
#[test]
fn a_lone_name_is_an_item_of_any_namespace() {
    let dto = "use super::shared::*;\nuse page as first_page;\nuse size as page_size;\n\
        use Kind as Sort;\nfn page() -> u32 { 1 }";
    let (_dir, _guard) = temp_crate(&[
        ("lib.rs", "pub mod dto;\npub mod shared;"),
        ("dto.rs", dto),
        (
            "shared.rs",
            "pub fn size() -> u32 { 20 }\npub enum Kind { A }",
        ),
    ]);
    let module = segs("crate::dto");
    let value = |name: &str| resolve_value_name(&segs(name), &module);
    assert_eq!(
        value("first_page"),
        Resolved::Path(segs("crate::dto::page"))
    );
    assert_eq!(
        value("page_size"),
        Resolved::Path(segs("crate::shared::size"))
    );
    let kind = Resolved::Path(segs("crate::shared::Kind"));
    assert_eq!(resolve_name(&segs("Sort"), &module), kind);
}

/// `self::super::x` is `super::x` (rustc accepts it; a `super` left in the
/// middle of the path named no module).
#[rstest]
#[case::own("self", "crate::a::b")]
#[case::parent("self::super", "crate::a")]
#[case::parents("self::super::super", "crate")]
#[case::plain("super::super", "crate")]
#[case::past_the_root("super::super::super", "crate")]
fn a_relative_run_is_folded_as_a_whole(#[case] run: &str, #[case] expected: &str) {
    let module = segs("crate::a::b");
    let path = segs(&format!("{run}::shared::Kind"));
    let (base, rest) = relative_base(&path, &module);
    assert_eq!(
        (base.join("::").as_str(), rest),
        (expected, &segs("shared::Kind")[..])
    );

    // In a `use` and in a type, through the module tree.
    let import = format!("use {run}::shared::Kind;");
    let shared = "pub struct Kind;";
    let b = format!("{import} pub mod shared {{ {shared} }}");
    let a = format!("pub mod b; pub mod shared {{ {shared} }}");
    let lib = format!("pub mod a; pub mod shared {{ {shared} }}");
    let (_dir, _guard) = temp_crate(&[("lib.rs", &lib), ("a/mod.rs", &a), ("a/b.rs", &b)]);
    let kind = Resolved::Path(segs(&format!("{expected}::shared::Kind")));
    assert_eq!(resolve_name(&segs("Kind"), &module), kind);
    assert_eq!(resolve_name(&path, &module), kind);
}
