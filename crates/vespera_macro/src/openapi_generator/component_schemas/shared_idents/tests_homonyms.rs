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
use crate::openapi_generator::{SharedIdents, shared_ident_key};
use crate::route_impl::StoredRouteInfo;
use crate::schema_impl::{current_crate_schemas, register_schema};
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

/// The types two modules declare alike (`src/a.rs` and `file`, which holds `text`),
/// registered in that order or the other: the ones of the last are stored.
fn alike(krate: &Crate, file: &str, text: &str, items: &[(&str, &str)], last: bool) {
    fs::write(krate.temp.path().join(file), text).unwrap();
    bump_epoch();
    let mut files = ["src/a.rs", file];
    if last {
        files.reverse();
    }
    for file in files {
        for (name, definition) in items {
            let item = krate.schema(file, name, name, definition);
            register_schema((*name).to_string(), item).unwrap();
        }
    }
}

/// What the storage has of the crate, sorted.
fn stored() -> Vec<StructMetadata> {
    let mut structs: Vec<StructMetadata> = current_crate_schemas().values().cloned().collect();
    structs.sort_by(|a, b| a.name.cmp(&b.name));
    structs
}

/// Two route files that each write one DTO for themselves declare one component: a use
/// of either is documented, whichever of them the storage has.
#[rstest]
#[case::the_files_own("src/routes/four.rs", "pub struct Item { pub a : u32 }", "Item")]
#[case::by_self(
    "src/routes/four.rs",
    "pub struct Item { pub a : u32 }",
    "self :: Item"
)]
#[case::imported("src/b.rs", "use crate::b::Item;", "Item")]
#[case::renamed("src/b.rs", "use crate::b::Item as Other;", "Other")]
#[case::by_path("src/b.rs", "", "crate :: b :: Item")]
fn a_type_two_modules_declare_alike_is_documented(
    #[case] file: &str,
    #[case] scope: &str,
    #[case] ty: &str,
    #[values(true, false)] last: bool,
) {
    let krate = krate();
    let item = "pub struct Item { pub a : u32 }";
    alike(&krate, file, item, &[("Item", item)], last);
    let signature = format!("async fn four (Json (b) : Json < {ty} >) -> Json < Vec < {ty} > >");
    let document = Route::new(scope, &signature).document(&krate, stored());
    let document = document.unwrap();
    let operation = &document["paths"]["/four"]["post"];
    let reference = json!({ "$ref": "#/components/schemas/Item" });
    assert_eq!(content(&operation["requestBody"]), &reference, "{document}");
    let response = content(&operation["responses"]["200"]);
    assert_eq!(response["items"], reference, "{document}");
}

/// Types naming each other are alike when all of them are; one whose text names another
/// type in its own module is not the documented one, and is said to be none.
#[rstest]
#[case::each_other("pub struct Row;", json!({ "$ref": "#/components/schemas/Left" }), None)]
#[case::another_type("use crate::b::Row;", json!({}), Some(
    "`crate::routes::four::Right` (`crate::a::Right` is `Right`), \
     `crate::routes::four::Left` (`crate::a::Left` is `Left`)"
))]
fn alike_is_what_names_the_same_types(
    #[case] row: &str,
    #[case] expected: Value,
    #[case] apart: Option<&str>,
) {
    let krate = krate();
    let left = "pub struct Left { pub right : Option < Box < Right > > }";
    let right = "pub struct Right { pub left : Option < Box < Left > > , pub row : Row }";
    let four = format!("{left}\n{right}\n{row}\n");
    let own = format!("{left}\n{right}\npub struct Row;\n");
    fs::write(krate.temp.path().join("src/a.rs"), own).unwrap();
    fs::write(krate.temp.path().join("src/b.rs"), "pub struct Row;\n").unwrap();
    let mut items = vec![("Left", left), ("Right", right)];
    let declared = row.starts_with("pub struct");
    if declared {
        items.push(("Row", "pub struct Row ;"));
    }
    alike(&krate, "src/routes/four.rs", &four, &items, true);
    let mut structs = stored();
    if !declared {
        structs.push(krate.schema("src/a.rs", "Row", "Row", "pub struct Row ;"));
    }
    let other = "# [schema (name = \"RowOfB\")] pub struct Row { pub b : u32 }";
    structs.push(krate.schema("src/b.rs", "Row", "RowOfB", other));
    let route = Route::new(&four, "async fn four () -> Json < Left >");
    let document = route.document(&krate, structs.clone()).unwrap();
    let response = &document["paths"]["/four"]["post"]["responses"]["200"];
    assert_eq!(content(response), &expected, "{document}");

    let file = krate.temp.path().join("src/routes/four.rs");
    let shared = SharedIdents::of_crate(&structs, [file.as_path()], &[]);
    let expected = apart.map(|types| {
        format!(
            "warning: vespera: two types share a schema name and are written alike, but name \
             different types: {types}. The OpenAPI document describes the one in parentheses; \
             wherever the other is used it is any value (`{{}}`). Give one of them a name of its \
             own: `#[schema(name = ..)]`."
        )
    });
    assert_eq!(shared.apart_warning(), expected);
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
