//! A type nothing documents, called like a documented one (another crate's `Item`,
//! or one of the crate without a schema, beside a documented `a::Item`): a use of
//! it is any value, never the documented type, and every use of the documented
//! type stays one.

use std::fs;

use rstest::rstest;
use serde_json::{Value, json};

use super::tests::{Crate, krate};
use super::tests_ambiguous::Route;
use crate::env_access::{COMPILER_ARGS_KEY, test_env};
use crate::metadata::StructMetadata;
use crate::openapi_generator::shared_ident_key;
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::file_cache::bump_epoch;

const LINKED: &str = "rustc\n--extern\nother=libother.rlib\n--extern\naxum=libaxum.rlib\n\
                      --extern\nvespera=libvespera.rlib";

/// The documented `a::Item`, `Thing` of `src/odd/place.rs` (the module
/// `team::thing`, by a `#[path]`) and `extra`, in a crate that calls itself `api`.
fn documented(krate: &Crate, extra: Vec<StructMetadata>) -> Vec<StructMetadata> {
    for (file, text) in [
        ("src/none.rs", "pub use other::Item;\n"),
        ("src/reexport.rs", "pub use crate::a::Item;\n"),
        (
            "src/team.rs",
            "#[path = \"odd/place.rs\"]\npub mod thing;\npub type Same = crate::a::Item;\n",
        ),
        ("src/odd/place.rs", "pub struct Thing;\n"),
    ] {
        let file = krate.temp.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    let root = krate.temp.path().join("src/lib.rs");
    let modules = fs::read_to_string(&root).unwrap();
    fs::write(root, format!("extern crate self as api;\n{modules}")).unwrap();
    let mut structs = vec![
        krate.schema(
            "src/a.rs",
            "Item",
            "Item",
            "pub struct Item { pub a : u32 }",
        ),
        krate.schema(
            "src/odd/place.rs",
            "Thing",
            "Thing",
            "pub struct Thing { pub odd : u32 }",
        ),
    ];
    structs.extend(extra);
    structs
}

fn content(part: &Value) -> &Value {
    &part["content"]["application/json"]["schema"]
}

/// The handler's operation in the document of `documented` and `extra`.
fn operation(krate: &Crate, route: &Route<'_>, extra: Vec<StructMetadata>) -> (Value, Value) {
    let _linked = test_env::set_var(COMPILER_ARGS_KEY, LINKED);
    let document = route.document(krate, documented(krate, extra)).unwrap();
    let operation = document["paths"][route.path]["post"].clone();
    (operation, document["components"]["schemas"].clone())
}

/// However a handler names a type nothing documents, it is any value.
#[rstest]
#[case::another_crates("use other::Item;", "Item")]
#[case::from_the_crate_list("use ::other::{Item, Thing};", "Item")]
#[case::under_the_name("use other::Row as Item;", "Item")]
#[case::by_path("", "other :: Item")]
#[case::by_an_imported_module("use other::dto;", "dto :: Item")]
#[case::by_a_renamed_crate("use other as o;\nuse o::dto as d;", "d :: Item")]
#[case::re_exported("use crate::none::Item;", "Item")]
#[case::re_exported_by_path("use crate::none;", "none :: Item")]
#[case::without_a_schema("use crate::b::Item;", "Item")]
#[case::without_a_schema_by_path("", "crate :: b :: Item")]
#[case::of_the_parent_module("", "super :: Item")]
#[case::imported_from_the_parent("use super::Item;", "Item")]
fn a_type_nothing_documents_is_any_value(#[case] scope: &str, #[case] ty: &str) {
    let krate = krate();
    let signature = format!("async fn four (Json (b) : Json < {ty} >) -> Json < Vec < {ty} > >");
    let (operation, _) = operation(&krate, &Route::new(scope, &signature), Vec::new());
    assert_eq!(
        content(&operation["requestBody"]),
        &json!({}),
        "{operation}"
    );
    let response = content(&operation["responses"]["200"]);
    assert_eq!(response["items"], json!({}), "{operation}");
}

/// So is one a handler nothing is stored of names: it is read off its file. The
/// documented type is found there as before.
#[rstest]
#[case::by_path("", "other::Item", json!({}))]
#[case::without_a_schema_by_path("", "crate::b::Item", json!({}))]
#[case::imported("use other::Item;", "Item", json!({}))]
#[case::the_documented_one("", "crate::a::Item", json!({ "$ref": "#/components/schemas/Item" }))]
fn a_handler_documented_off_its_file_names_it(
    #[case] scope: &str,
    #[case] ty: &str,
    #[case] expected: Value,
) {
    let krate = krate();
    let _linked = test_env::set_var(COMPILER_ARGS_KEY, LINKED);
    let signature = format!("async fn four(Json(b): Json<{ty}>) -> Json<Vec<{ty}>>");
    let route = Route::new(scope, &signature);
    let structs = documented(&krate, Vec::new());
    let document = route.documented(&krate, structs, false).unwrap();
    let operation = &document["paths"]["/four"]["post"];
    assert_eq!(content(&operation["requestBody"]), &expected, "{operation}");
    let response = content(&operation["responses"]["200"]);
    assert_eq!(response["items"], expected, "{operation}");
}

/// So is one the route file itself declares, a struct or an alias of such a type, and
/// one an extractor or a bare return type names gives what an unknown type gives there.
/// An alias of a type the document knows is that type.
#[rstest]
#[case::declared("pub struct Item { pub own : bool }", "Json < Item >", Some(json!({})))]
#[case::alias("type Item = other::Row;", "Json < Item >", Some(json!({})))]
#[case::scalar_alias(
    "type Item = bool;",
    "Json < Item >",
    Some(json!({ "type": "boolean" }))
)]
#[case::bare("use other::Item;", "Item", None)]
#[case::generic("use other::Item;", "Json < Item < u8 > >", Some(json!({})))]
fn a_response_of_such_a_type_is_no_documented_one(
    #[case] scope: &str,
    #[case] ty: &str,
    #[case] expected: Option<Value>,
) {
    let krate = krate();
    let signature = format!("async fn four () -> {ty}");
    let (operation, _) = operation(&krate, &Route::new(scope, &signature), Vec::new());
    let response = &operation["responses"]["200"];
    match expected {
        Some(schema) => assert_eq!(content(response), &schema, "{operation}"),
        None => assert!(response.get("content").is_none(), "{operation}"),
    }
}

/// A path, a query and a header of such a type are documented as an unknown
/// type's: the placeholder, nothing, and any value under the binding's name.
#[test]
fn parameters_of_such_a_type_are_unknown() {
    let krate = krate();
    let route = Route {
        path: "/four/{id}",
        ..Route::new(
            "use other::Item;",
            "async fn four (Path (id) : Path < Item > , Query (q) : Query < Item > , \
             Header (h) : Header < Item >) -> u8",
        )
    };
    let (operation, _) = operation(&krate, &route, Vec::new());
    let parameters = operation["parameters"].as_array().unwrap();
    let documented = |name: &str| parameters.iter().find(|p| p["name"] == name).unwrap();
    assert_eq!(parameters.len(), 2, "{operation}");
    assert_eq!(documented("id")["schema"], json!({ "type": "string" }));
    assert_eq!(documented("h")["schema"], json!({}));
}

/// The documented type is documented wherever it is the one meant: by its own
/// import and path, re-exported, through an alias and in the module a `#[path]`
/// declares.
#[rstest]
#[case::imported("use crate::a::Item;\nuse other::Row;", "Item", "Item")]
#[case::by_path("use other::Item;", "crate :: a :: Item", "Item")]
#[case::re_exported("use crate::reexport::Item;", "Item", "Item")]
#[case::re_exported_by_path("use crate::reexport as r;", "r :: Item", "Item")]
#[case::renamed("use other::Item;\nuse crate::a::Item as Own;", "Own", "Item")]
#[case::alias("type Item = crate::a::Item;", "Item", "Item")]
#[case::another_modules_alias("use crate::team::Same as Item;", "Item", "Item")]
#[case::path_module("use crate::team::thing::Thing;", "Thing", "Thing")]
#[case::by_the_crates_own_name("", ":: api :: a :: Item", "Item")]
#[case::imported_by_the_crates_own_name("use ::api::a::Item;", "Item", "Item")]
#[case::renamed_from_the_crates_own_name("use ::api::a::Item as Own;", "Own", "Item")]
#[case::a_module_of_the_crates_own_name("use ::api::a as m;", "m :: Item", "Item")]
#[case::alias_by_the_crates_own_name("type Item = ::api::a::Item;", "Item", "Item")]
#[case::nothing_tells("crate::imports!();", "Item", "Item")]
fn the_documented_type_stays_documented(
    #[case] scope: &str,
    #[case] ty: &str,
    #[case] expected: &str,
) {
    let krate = krate();
    let signature = format!("async fn four (Json (b) : Json < {ty} >) -> Json < {ty} >");
    let (operation, _) = operation(&krate, &Route::new(scope, &signature), Vec::new());
    let reference = json!({ "$ref": format!("#/components/schemas/{expected}") });
    assert_eq!(
        content(&operation["requestBody"]),
        &reference,
        "{operation}"
    );
    assert_eq!(content(&operation["responses"]["200"]), &reference);
}

/// The derive a route file imports (`use vespera::Schema;`) is not the type a
/// model file declares with `schema_type!(Schema from Model, name = ..)`, whose
/// text shows no such item.
#[rstest]
#[case::by_path("use vespera::Schema;", "crate :: a :: Schema")]
#[case::by_module("use vespera::Schema;\nuse crate::a;", "a :: Schema")]
#[case::renamed("use vespera::Schema;\nuse crate::a::Schema as User;", "User")]
fn the_derive_is_no_type_of_that_name(#[case] scope: &str, #[case] ty: &str) {
    let krate = krate();
    let extra = vec![
        krate.schema(
            "src/a.rs",
            "Schema",
            "UserSchema",
            "# [schema (name = \"UserSchema\")] pub struct Schema { pub id : u32 }",
        ),
        krate.schema(
            "src/b.rs",
            "Memo",
            "Memo",
            "pub struct Memo { pub user : Option < Box < super :: a :: Schema > > }",
        ),
    ];
    let signature = format!("async fn four (Json (b) : Json < {ty} >) -> Json < Vec < {ty} > >");
    let (operation, schemas) = operation(&krate, &Route::new(scope, &signature), extra);
    let user = json!({ "$ref": "#/components/schemas/UserSchema" });
    assert_eq!(content(&operation["requestBody"]), &user, "{operation}");
    let response = content(&operation["responses"]["200"]);
    assert_eq!(response["items"], user);
    let field = &schemas["Memo"]["properties"]["user"];
    assert!(
        field.to_string().contains("schemas/UserSchema\""),
        "{schemas}"
    );
}

/// `responses` entries, struct fields (those of an inline module too) and
/// generic arguments are resolved the same way.
#[test]
fn responses_and_fields_are_resolved_too() {
    let krate = krate();
    let holder = |file: &str, line: usize, name: &str, field: &str| {
        let definition =
            format!("pub struct {name} {{ pub item : {field} , pub kept : crate :: a :: Item }}");
        let mut meta = krate.schema(file, name, name, &definition);
        meta.source_identity = meta
            .source_identity
            .map(|identity| identity.replace("@1:1", &format!("@{line}:1")));
        meta
    };
    fs::write(
        krate.temp.path().join("src/local.rs"),
        "use other::Item;\npub struct Outer;\nmod nested {\n    use crate::a::Item;\n    pub struct Inner;\n}\n",
    )
    .unwrap();
    let extra = vec![
        holder("src/local.rs", 2, "Outer", "Item"),
        holder("src/local.rs", 5, "Inner", "Item"),
        holder("src/rooted.rs", 1, "Rooted", "Option < other :: Item >"),
    ];
    let route = Route {
        responses: &[(404, "Item"), (409, "crate :: a :: Item"), (410, "Unknown")],
        ..Route::new(
            "use other::Item;",
            "async fn four () -> Json < Vec < Item > >",
        )
    };
    let (operation, schemas) = operation(&krate, &route, extra);
    let documented = json!({ "$ref": "#/components/schemas/Item" });
    let responses = &operation["responses"];
    assert_eq!(content(&responses["404"]), &json!({}), "{operation}");
    assert_eq!(content(&responses["409"]), &documented);
    // A type of a merged app is only a name here.
    assert_eq!(
        content(&responses["410"]),
        &json!({ "$ref": "#/components/schemas/Unknown" })
    );
    let field = |name: &str, field: &str| schemas[name]["properties"][field].clone();
    assert_eq!(field("Outer", "item"), json!({}), "{schemas}");
    assert_eq!(field("Inner", "item"), documented, "{schemas}");
    assert!(
        !field("Rooted", "item").to_string().contains("$ref"),
        "{schemas}"
    );
    for name in ["Outer", "Inner", "Rooted"] {
        assert_eq!(field(name, "kept"), documented, "{schemas}");
    }
}

/// A documented type called like one of axum's or serde's leaves those alone.
#[test]
fn a_known_type_of_that_name_is_itself() {
    let krate = krate();
    let json = krate.schema(
        "src/b.rs",
        "Json",
        "Json",
        "pub struct Json { pub b : u32 }",
    );
    let route = Route::new(
        "use axum::Json;",
        "async fn four (Json (b) : Json < Item >) -> Json < crate :: b :: Json >",
    );
    let (operation, _) = operation(&krate, &route, vec![json]);
    assert_eq!(
        content(&operation["requestBody"]),
        &json!({ "$ref": "#/components/schemas/Item" }),
        "{operation}"
    );
    assert_eq!(
        content(&operation["responses"]["200"]),
        &json!({ "$ref": "#/components/schemas/Json" })
    );
}

/// What such a name means is part of the route-cache key; a crate whose names
/// mean one type each has none, however it imports and re-exports them.
#[test]
fn the_key_covers_the_names_an_undocumented_type_goes_by() {
    let krate = krate();
    let _linked = test_env::set_var(COMPILER_ARGS_KEY, LINKED);
    let structs = documented(&krate, Vec::new());
    let routes = krate.temp.path().join("src/routes");
    fs::write(routes.join("mod.rs"), "pub mod four;\n").unwrap();
    let four = routes.join("four.rs");
    let key = |text: &str, signature: &str| {
        fs::write(&four, text).unwrap();
        bump_epoch();
        let stored = [StoredRouteInfo {
            fn_name: "four".to_string(),
            file_path: Some(four.display().to_string()),
            fn_sig_str: signature.to_string(),
            ..Default::default()
        }];
        let all: Vec<&StructMetadata> = structs.iter().collect();
        shared_ident_key(&all, Some((&[four.as_path()], &stored)))
    };
    let of = |text: &str| key(text, "async fn four () -> Json < Item >");
    for usual in [
        "use crate::a::Item;",
        "use crate::reexport::Item;",
        "use crate::a::*;",
        "use other::Row;",
        "",
    ] {
        assert_eq!(of(usual), Vec::<String>::new(), "{usual}");
    }
    let foreign = of("use other::Item;");
    assert!(
        foreign
            .iter()
            .any(|entry| entry.contains(":: other :: Item")),
        "{foreign:?}"
    );
    assert_ne!(foreign, of("use other::dto::Item;"));
    assert_ne!(foreign, of("use crate::b::Item;"));
    assert_ne!(
        key("", "async fn four () -> Json < other :: Item >"),
        Vec::<String>::new()
    );
}
