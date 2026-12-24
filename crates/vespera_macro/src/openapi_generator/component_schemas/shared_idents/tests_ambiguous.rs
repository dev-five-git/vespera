//! A Rust ident only renamed types declare (`a::Item` is `ItemA`, `b::Item` is
//! `ItemB`): a use the scope that writes it resolves is documented as the type
//! it names, any other use is refused, and none is ever documented as the
//! wrong one.

use std::collections::HashMap;
use std::fs;

use rstest::rstest;
use serde_json::{Value, json};

use super::tests::{Crate, krate};
use crate::env_access::{COMPILER_ARGS_KEY, test_env};
use crate::metadata::{CollectedMetadata, StructMetadata};
use crate::openapi_generator::{
    SharedIdents, shared_ident_key, try_generate_openapi_doc_with_metadata,
};
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::file_cache::bump_epoch;

/// `a::Item` (`ItemA`, field `a`), `b::Item` (`ItemB`, field `b`) and `extra`.
fn items(krate: &Crate, extra: Vec<StructMetadata>) -> Vec<StructMetadata> {
    let item = |module: &str, name: &str| {
        krate.schema(
            &format!("src/{module}.rs"),
            "Item",
            name,
            &format!("# [schema (name = \"{name}\")] pub struct Item {{ pub {module} : u32 }}"),
        )
    };
    let mut structs = vec![item("a", "ItemA"), item("b", "ItemB")];
    structs.extend(extra);
    structs
}

/// The one route of a crate, `POST {path}`: the text of `src/routes/four.rs`
/// above the handler, the handler's signature and its `responses`.
pub(super) struct Route<'a> {
    pub(super) path: &'a str,
    pub(super) scope: &'a str,
    pub(super) signature: &'a str,
    pub(super) responses: &'a [(u16, &'a str)],
}

impl<'a> Route<'a> {
    pub(super) fn new(scope: &'a str, signature: &'a str) -> Self {
        Self {
            path: "/four",
            scope,
            signature,
            responses: &[],
        }
    }

    /// The document of the crate with `structs`, or why it is refused.
    pub(super) fn document(
        &self,
        krate: &Crate,
        structs: Vec<StructMetadata>,
    ) -> Result<Value, String> {
        self.documented(krate, structs, true)
    }

    /// [`Self::document`], where the `#[route]` of the handler is expanded after
    /// `vespera!`: nothing is `stored` of it, and it is documented off its file.
    pub(super) fn documented(
        &self,
        krate: &Crate,
        structs: Vec<StructMetadata>,
        stored: bool,
    ) -> Result<Value, String> {
        let routes = krate.temp.path().join("src/routes");
        fs::write(
            routes.join("mod.rs"),
            "pub mod four;\npub use crate::b::Item;\n",
        )
        .unwrap();
        let file = routes.join("four.rs");
        let written = format!(
            "{}\n#[vespera::route(post)] pub {} {{}}",
            self.scope, self.signature
        );
        let text = if stored { self.scope } else { &written };
        fs::write(&file, text).unwrap();
        bump_epoch();
        let mut metadata = CollectedMetadata::new();
        metadata.structs = structs;
        let mut route: crate::metadata::RouteMetadata = serde_json::from_value(json!({
            "method": "post", "path": self.path, "function_name": "four",
            "module_path": "routes::four", "file_path": file.display().to_string(),
        }))
        .unwrap();
        let responses = self.responses.iter();
        let responses: Vec<_> = responses.map(|(at, ty)| (*at, (*ty).to_string())).collect();
        route.typed_responses = (!responses.is_empty()).then_some(responses);
        let storage = StoredRouteInfo {
            fn_name: "four".to_string(),
            method: Some("post".to_string()),
            file_path: Some(file.display().to_string()),
            fn_sig_str: self.signature.to_string(),
            typed_responses: route.typed_responses.clone(),
            ..Default::default()
        };
        metadata.routes.push(route);
        let storage = if stored { vec![storage] } else { Vec::new() };
        let asts = (!stored).then(|| {
            let file = (file.display().to_string(), syn::parse_file(text).unwrap());
            HashMap::from([file])
        });
        try_generate_openapi_doc_with_metadata(None, None, None, None, &metadata, asts, &storage)
            .map(|doc| serde_json::to_value(&doc).unwrap())
            .map_err(|error| error.to_string())
    }
}

/// The schema `part` (a request body, a response) documents as JSON.
fn content(part: &Value) -> &Value {
    &part["content"]["application/json"]["schema"]
}

fn reference(name: &str) -> Value {
    json!({ "$ref": format!("#/components/schemas/{name}") })
}

/// A handler signature naming `Item` through its module's scope is documented
/// as the declaration that scope means.
#[rstest]
#[case::an_import("use crate::b::Item;", "Item", "ItemB")]
#[case::the_other_import("use crate::a::Item;", "Item", "ItemA")]
#[case::a_renamed_import("use crate::b::Item as Other;", "Other", "ItemB")]
#[case::super_path("", "super :: Item", "ItemB")]
#[case::a_glob("use super::*;", "Item", "ItemB")]
#[case::a_re_export("use crate::reexport::Item;", "Item", "ItemB")]
#[case::an_imported_module("use crate::a as m;", "m :: Item", "ItemA")]
#[case::a_crate_path("", "crate :: a :: Item", "ItemA")]
fn a_use_the_scope_resolves_is_documented(
    #[case] scope: &str,
    #[case] ty: &str,
    #[case] expected: &str,
) {
    let krate = krate();
    let signature = format!("async fn four (Json (body) : Json < {ty} >) -> Json < {ty} >");
    let document = Route::new(scope, &signature)
        .document(&krate, items(&krate, Vec::new()))
        .unwrap();
    let operation = &document["paths"]["/four"]["post"];
    assert_eq!(content(&operation["requestBody"]), &reference(expected));
    assert_eq!(
        content(&operation["responses"]["200"]),
        &reference(expected)
    );
}

/// So are a `responses = [..]` entry, a struct field and the types a struct's
/// attributes name (each in the module of the struct).
#[test]
fn responses_fields_and_attribute_types_are_resolved_too() {
    let krate = krate();
    let documented = |file: &str, name: &str, definition: &str| {
        krate.schema(&format!("src/{file}.rs"), name, name, definition)
    };
    let extra = vec![
        documented(
            "uses_b",
            "Field",
            "pub struct Field { pub item : Item , pub all : Vec < Item > }",
        ),
        documented("uses_a", "Tuple", "pub enum Tuple { One (Item) }"),
        documented(
            "uses_b",
            "Given",
            "pub struct Given { # [schema (value_type = Vec < Item >)] pub item : Raw }",
        ),
        documented(
            "uses_b",
            "Wire",
            "# [serde (into = \"Item\" , from = \"Item\")] pub struct Wire { pub raw : u8 }",
        ),
    ];
    let document = Route {
        responses: &[(404, "Item"), (409, "crate :: b :: Item")],
        ..Route::new("use crate::a::Item;", "async fn four () -> Json < u8 >")
    }
    .document(&krate, items(&krate, extra))
    .unwrap();
    let responses = &document["paths"]["/four"]["post"]["responses"];
    assert_eq!(content(&responses["404"]), &reference("ItemA"));
    assert_eq!(content(&responses["409"]), &reference("ItemB"));
    let schemas = &document["components"]["schemas"];
    assert_eq!(
        schemas["Field"]["properties"]["item"],
        reference("ItemB"),
        "{schemas}"
    );
    assert_eq!(
        schemas["Field"]["properties"]["all"]["items"],
        reference("ItemB")
    );
    assert_eq!(
        schemas["Tuple"]["oneOf"][0]["properties"]["One"],
        reference("ItemA"),
        "{schemas}"
    );
    assert_eq!(
        schemas["Given"]["properties"]["item"]["items"],
        reference("ItemB")
    );
    assert!(
        schemas["Wire"].to_string().contains("schemas/ItemB"),
        "{schemas}"
    );
}

/// A use no scope pins down (a macro-made import, an item of a crate nothing
/// says is linked) is refused, wherever it stands: the message names the type
/// and where it is used.
#[rstest]
#[case::signature(
    "signature",
    "crate::imports!();",
    "async fn four () -> Json < Item >",
    &[],
    None
)]
#[case::external_import(
    "external_import",
    "use external::Item;",
    "async fn four (Json (body) : Json < Vec < Item > >) -> u8",
    &[],
    None
)]
#[case::responses(
    "responses",
    "crate::imports!();",
    "async fn four () -> u8",
    &[(404, "Item")],
    None
)]
#[case::field(
    "field",
    "",
    "async fn four () -> u8",
    &[],
    Some("pub struct Holder { pub item : Option < Item > }")
)]
#[case::attribute_type(
    "attribute_type",
    "",
    "async fn four () -> u8",
    &[],
    Some("pub struct Holder { # [schema (value_type = Item)] pub item : Raw }")
)]
fn a_use_nothing_resolves_is_refused(
    #[case] name: &str,
    #[case] scope: &str,
    #[case] signature: &str,
    #[case] responses: &[(u16, &str)],
    #[case] holder: Option<&str>,
) {
    let krate = krate();
    let holder = holder.map(|definition| {
        // `src/none.rs` imports nothing.
        krate.schema("src/none.rs", "Holder", "Holder", definition)
    });
    let error = Route {
        responses,
        ..Route::new(scope, signature)
    }
    .document(&krate, items(&krate, holder.into_iter().collect()))
    .unwrap_err();
    let root = krate.temp.path().display().to_string();
    let error = error.replace(&root, "<crate>").replace('\\', "/");
    insta::assert_snapshot!(format!("refused_{name}"), error);
}

/// An item of a linked crate is no use of the documented types: two renamed
/// `Query` types leave axum's extractor alone.
#[test]
fn an_item_of_a_linked_crate_is_not_refused() {
    let krate = krate();
    let _linked = test_env::set_var(COMPILER_ARGS_KEY, "rustc\n--extern\naxum=libaxum.rlib");
    let mut structs = items(&krate, Vec::new());
    for meta in &mut structs {
        meta.rust_ident = Some("Query".to_string());
        meta.definition = meta.definition.replace("struct Item", "struct Query");
        meta.source_identity = meta
            .source_identity
            .take()
            .map(|identity| identity.replace("::Item@", "::Query@"));
    }
    structs.push(krate.schema(
        "src/none.rs",
        "Filter",
        "Filter",
        "pub struct Filter { pub page : u32 }",
    ));
    for scope in ["use axum::extract::Query;", "use ::axum::extract::Query;"] {
        let route = Route::new(
            scope,
            "async fn four (Query (filter) : Query < Filter >) -> u8",
        );
        let document = route.document(&krate, structs.clone()).unwrap();
        let parameters = &document["paths"]["/four"]["post"]["parameters"];
        assert_eq!(parameters[0]["name"], "page", "{document}");
        assert_eq!(parameters[0]["in"], "query");
    }
}

/// A path through a module nothing resolves names no documented type: any
/// value, never the first of the two.
#[test]
fn a_path_nothing_resolves_is_any_value() {
    let krate = krate();
    let route = Route::new("", "async fn four () -> Json < Vec < made :: Item > >");
    let document = route.document(&krate, items(&krate, Vec::new())).unwrap();
    let body = content(&document["paths"]["/four"]["post"]["responses"]["200"]);
    assert_eq!(body["items"], json!({}));
}

/// Each of the two types means itself by its own ident and by `Self`, also
/// where its module is not known (both made by one macro: one position).
#[rstest]
#[case::placed("src/a.rs", "src/b.rs")]
#[case::one_position("src/none.rs", "src/none.rs")]
fn each_type_names_itself(#[case] first: &str, #[case] second: &str) {
    let krate = krate();
    let node = |file: &str, name: &str| {
        krate.schema(
            file,
            "Node",
            name,
            &format!(
                "# [schema (name = \"{name}\")] pub struct Node {{ pub next : Vec < Node > , \
                 pub own : Vec < Self > , # [schema (value_type = Vec < Node >)] pub given : Raw }}"
            ),
        )
    };
    let structs = vec![node(first, "NodeA"), node(second, "NodeB")];
    let route = Route::new("", "async fn four () -> u8");
    let document = route.document(&krate, structs).unwrap();
    for name in ["NodeA", "NodeB"] {
        let properties = &document["components"]["schemas"][name]["properties"];
        for field in ["next", "own", "given"] {
            assert_eq!(
                properties[field]["items"],
                reference(name),
                "{name}.{field}"
            );
        }
    }
}

/// An editor's expansion gives no source positions: nothing can be resolved
/// there, so nothing is refused (and nothing is named).
#[test]
fn without_source_positions_nothing_is_refused() {
    let krate = krate();
    for identity in [None, Some("src/a.rs::Item@tokens:0011223344556677")] {
        let mut structs = items(&krate, Vec::new());
        for meta in &mut structs {
            meta.source_identity = identity.map(str::to_string);
        }
        let route = Route::new("use crate::b::Item;", "async fn four () -> Json < Item >");
        let document = route.document(&krate, structs).unwrap();
        let body = content(&document["paths"]["/four"]["post"]["responses"]["200"]);
        assert_eq!(body, &json!({}));
    }
}

/// The two types at the crate root and in a module, whatever the root one is
/// called: a name that is no identifier, or the ident of another pair.
#[rstest]
#[case::not_an_identifier("Root.Item")]
#[case::another_shared_ident("Page")]
fn a_crate_root_declaration_is_named_by_its_path(#[case] name: &str) {
    let krate = krate();
    let root = krate.schema(
        "src/lib.rs",
        "Item",
        name,
        &format!("# [schema (name = \"{name}\")] pub struct Item {{ pub root : bool }}"),
    );
    let page = krate.schema(
        "src/b.rs",
        "Page",
        "RowPage",
        "# [schema (name = \"RowPage\")] pub struct Page { pub rows : u8 }",
    );
    let mut structs = items(&krate, vec![page]);
    structs[0] = root;
    let route = Route {
        responses: &[(404, "crate :: b :: Page")],
        ..Route::new("use crate::Item;", "async fn four () -> Json < Item >")
    };
    let document = route.document(&krate, structs).unwrap();
    let responses = &document["paths"]["/four"]["post"]["responses"];
    assert_eq!(content(&responses["200"]), &reference(name));
    assert_eq!(content(&responses["404"]), &reference("RowPage"));
}

/// A renamed type may take the schema name `User` from the struct `User`,
/// itself renamed: `User` in Rust code is never the schema of that name.
#[rstest]
#[case::imported("use crate::a::User;")]
#[case::import_nothing_resolves("crate::imports!();")]
fn a_schema_named_like_another_types_ident_is_not_that_type(#[case] scope: &str) {
    let krate = krate();
    let structs = vec![
        krate.schema(
            "src/a.rs",
            "User",
            "UserRow",
            "# [schema (name = \"UserRow\")] pub struct User { pub row : u32 , \
             pub friend : Option < Box < User > > }",
        ),
        krate.schema(
            "src/b.rs",
            "UserDto",
            "User",
            "# [schema (name = \"User\")] pub struct UserDto { pub dto : u32 }",
        ),
    ];
    let route = Route {
        responses: &[(404, "UserDto")],
        ..Route::new(scope, "async fn four () -> Json < User >")
    };
    let document = route.document(&krate, structs).unwrap();
    let responses = &document["paths"]["/four"]["post"]["responses"];
    assert_eq!(content(&responses["200"]), &reference("UserRow"));
    assert_eq!(content(&responses["404"]), &reference("User"));
    let friend = &document["components"]["schemas"]["UserRow"]["properties"]["friend"];
    assert!(
        friend.to_string().contains("schemas/UserRow\""),
        "{document}"
    );
}

/// The route-cache key covers what a use means: a definition refused, resolved
/// and resolved otherwise, and what the name means in each route file.
#[test]
fn the_key_tells_a_refused_use_from_a_resolved_one() {
    let krate = krate();
    let holder = krate.schema(
        "src/none.rs",
        "Holder",
        "Holder",
        "pub struct Holder { pub item : Item }",
    );
    let structs = items(&krate, vec![holder]);
    let four = krate.temp.path().join("src/routes/four.rs");
    let stored = [StoredRouteInfo {
        fn_name: "four".to_string(),
        file_path: Some(four.display().to_string()),
        fn_sig_str: "async fn four () -> Json < Item >".to_string(),
        typed_responses: Some(vec![(404, "Vec < Item >".to_string())]),
        ..Default::default()
    }];
    let key = |none: &str, four_text: &str| {
        fs::write(krate.temp.path().join("src/none.rs"), none).unwrap();
        fs::write(&four, four_text).unwrap();
        bump_epoch();
        let all: Vec<&StructMetadata> = structs.iter().collect();
        shared_ident_key(&all, Some((&[four.as_path()], &stored)))
    };
    let refused = key("", "crate::imports!();");
    assert_eq!(
        refused
            .iter()
            .filter(|entry| entry.contains("ambiguous type `Item`"))
            .count(),
        3,
        "the definition, the signature and the response: {refused:?}"
    );
    let resolved = key("use crate::b::Item;", "crate::imports!();");
    assert_ne!(refused, resolved);
    assert_ne!(resolved, key("use crate::a::Item;", "crate::imports!();"));
    let in_route = key("use crate::b::Item;", "use crate::b::Item;");
    assert_ne!(resolved, in_route);
    assert_ne!(
        in_route,
        key("use crate::b::Item;", "use ::elsewhere::Item;")
    );
}

/// A type a macro writes is in no text of its module: a name the text does not explain
/// is that type, in the handler and in the types beside it.
#[rstest]
#[case::bare("Item", "Written")]
#[case::by_self("self :: Item", "Written")]
#[case::another_module("crate :: b :: Item", "ItemB")]
fn a_type_a_macro_writes_in_the_module_is_meant(#[case] ty: &str, #[case] expected: &str) {
    let krate = krate();
    let written = |name: &str, schema: &str, definition: &str| {
        krate.schema("src/routes/four.rs", name, schema, definition)
    };
    let extra = vec![
        written(
            "Item",
            "Written",
            "# [schema (name = \"Written\")] pub struct Item { pub c : u32 }",
        ),
        written(
            "Page",
            "Page",
            "pub struct Page { pub items : Vec < Item > }",
        ),
    ];
    let signature = format!("async fn four (Json (body) : Json < Page >) -> Json < {ty} >");
    let document = Route::new("items!(c);", &signature)
        .document(&krate, items(&krate, extra))
        .unwrap();
    let operation = &document["paths"]["/four"]["post"];
    assert_eq!(
        content(&operation["responses"]["200"]),
        &reference(expected)
    );
    let page = &document["components"]["schemas"]["Page"];
    assert_eq!(page["properties"]["items"]["items"], reference("Written"));
}

/// A crate whose module `crate::team` loads each of `files` from `src/odd/place`.
fn moved<const N: usize>(files: [(&str, &str); N]) -> Crate {
    let krate = krate();
    let source = krate.temp.path().join("src");
    fs::create_dir_all(source.join("odd/place")).unwrap();
    let mut team = String::new();
    for (name, text) in files {
        fs::write(source.join(format!("odd/place/{name}.rs")), text).unwrap();
        team += &format!("#[path = \"odd/place/{name}.rs\"]\npub mod {name};\n");
    }
    fs::write(source.join("team.rs"), team).unwrap();
    bump_epoch();
    krate
}

/// The types a type names are those its module means, wherever its file is: `super` is
/// another module there than above the file.
#[test]
fn a_type_of_a_moved_module_names_the_types_of_the_module() {
    let krate = moved([(
        "one",
        "use super::super::a::Item as Mine;\npub struct Page;",
    )]);
    let page = krate.schema(
        "src/odd/place/one.rs",
        "Page",
        "Page",
        "pub struct Page { pub mine : Mine }",
    );
    let structs = items(&krate, vec![page]);
    let shared = SharedIdents::of_crate(&structs, [], &[]);
    let definition = shared.qualify_definition(&structs[2]).unwrap();
    let expected = "pub struct Page { pub mine : crate :: a :: Item }";
    assert_eq!(definition.as_deref(), Some(expected));
}

/// So it is in a module a `#[path]` loads from another place on disk, by which the type is
/// registered. Two types of the name in one module tell nothing.
#[test]
fn a_type_a_macro_writes_in_a_moved_module_is_meant() {
    let krate = moved([("one", "rows!(1);"), ("two", "rows!(2);")]);
    let row = |file: &str, schema: &str| {
        let definition = format!("# [schema (name = \"{schema}\")] pub struct Row {{ a : u8 }}");
        krate.schema(file, "Row", schema, &definition)
    };
    let mut structs = vec![
        row("src/odd/place/one.rs", "RowOne"),
        row("src/odd/place/two.rs", "RowTwo"),
    ];
    let meant = |structs: &[StructMetadata], name: &str| {
        let shared = SharedIdents::of(structs);
        let module = ["crate", "team", name].map(str::to_owned);
        shared.qualify_type("Vec<Row>", &module)
    };
    for name in ["one", "two"] {
        let expected = format!("Vec < crate :: odd :: place :: {name} :: Row >");
        assert_eq!(meant(&structs, name).unwrap(), Some(expected));
    }
    structs.push(row("src/odd/place/two.rs", "RowThree"));
    let refused = meant(&structs, "two").unwrap_err();
    assert!(refused.to_string().contains("ambiguous type `Row`"));
}

/// Two types of one name in two functions of a module are two types at one path: a use
/// nothing tells apart is refused, not taken for the last of them.
#[test]
fn two_types_of_one_module_are_not_taken_for_each_other() {
    let krate = krate();
    let local = |schema: &str| {
        let definition = format!("# [schema (name = \"{schema}\")] struct Item {{ c : u32 }}");
        krate.schema("src/routes/four.rs", "Item", schema, &definition)
    };
    let extra = vec![
        local("InOne"),
        local("InTwo"),
        krate.schema(
            "src/routes/four.rs",
            "Page",
            "Page",
            "struct Page { item : Item }",
        ),
    ];
    let error = Route::new(
        "fn one() {} fn two() {}",
        "async fn four () -> Json < Page >",
    )
    .document(&krate, items(&krate, extra))
    .unwrap_err();
    assert!(error.contains("ambiguous type `Item`"), "{error}");
}
