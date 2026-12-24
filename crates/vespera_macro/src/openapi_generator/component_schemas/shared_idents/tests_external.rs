//! A type of another crate imported under another name (`use
//! axum::extract::Path as AxumPath;`) is documented as the type it renames,
//! wherever a handler writes it.

use std::fs;

use rstest::rstest;
use serde_json::Value;

use super::tests::{Crate, krate};
use super::tests_ambiguous::Route;
use crate::env_access::{COMPILER_ARGS_KEY, test_env};
use crate::metadata::StructMetadata;
use crate::openapi_generator::shared_ident_key;
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::file_cache::bump_epoch;

const LINKED: &str = "rustc\n--extern\naxum=libaxum.rlib\n--extern\naxum_extra=libaxum_extra.rlib\n\
                      --extern\nuuid=libuuid.rlib\n--extern\nvespera=libvespera.rlib\n\
                      --extern\nother=libother.rlib";

/// `Filter` (a documented type of the crate) and `extra`.
fn filter(krate: &Crate, extra: Vec<StructMetadata>) -> Vec<StructMetadata> {
    let mut structs = vec![krate.schema(
        "src/models.rs",
        "Filter",
        "Filter",
        "pub struct Filter { pub page : u32 , pub q : Option < String > }",
    )];
    structs.extend(extra);
    structs
}

/// The operation of a handler in `scope`, with `signature`.
fn operation(krate: &Crate, structs: Vec<StructMetadata>, scope: &str, signature: &str) -> Value {
    let route = Route {
        path: "/four/{id}",
        ..Route::new(scope, signature)
    };
    let document = route.document(krate, structs).unwrap();
    document["paths"]["/four/{id}"]["post"].clone()
}

/// A handler written with the new names gives the operation of the one written
/// with the types' own names.
#[rstest]
#[case::json(
    "use axum::Json as AxumJson;",
    "async fn four (AxumJson (body) : AxumJson < Filter >) -> AxumJson < Vec < Filter > >",
    "async fn four (Json (body) : Json < Filter >) -> Json < Vec < Filter > >"
)]
#[case::path(
    "use ::axum::extract::Path as AxumPath;\nuse std::path::Path;",
    "async fn four (AxumPath (id) : AxumPath < u32 >) -> String",
    "async fn four (Path (id) : Path < u32 >) -> String"
)]
#[case::query_of_an_imported_module(
    "use vespera::axum;\nuse axum::extract::{Json, Query as Q};",
    "async fn four (Q (filter) : Q < Filter >) -> Json < u8 >",
    "async fn four (Query (filter) : Query < Filter >) -> Json < u8 >"
)]
#[case::wrapped(
    "use vespera::Validated as Checked;\nuse axum::Json as Body;",
    "async fn four (Checked (Body (body)) : Checked < Body < Filter > >) -> String",
    "async fn four (Validated (Json (body)) : Validated < Json < Filter > >) -> String"
)]
#[case::typed_header(
    "use axum_extra::{TypedHeader as Head, headers::UserAgent as Agent};",
    "async fn four (Head (agent) : Head < Agent >) -> String",
    "async fn four (TypedHeader (agent) : TypedHeader < UserAgent >) -> String"
)]
#[case::multipart(
    "use vespera::multipart::TypedMultipart as Upload;",
    "async fn four (Upload (body) : Upload < Filter >) -> String",
    "async fn four (TypedMultipart (body) : TypedMultipart < Filter >) -> String"
)]
#[case::response_parts(
    "use axum::{http::{HeaderMap as Headers, StatusCode as Status}, response::Html as Markup};",
    "async fn four () -> Result < (Headers , Markup < String >) , (Status , String) >",
    "async fn four () -> Result < (HeaderMap , Html < String >) , (StatusCode , String) >"
)]
#[case::scalar_and_container(
    "use uuid::Uuid as Id;\nuse std::collections::HashMap as Map;\nuse axum::extract::Path;",
    "async fn four (Path (id) : Path < Id >) -> Json < Map < String , Id > >",
    "async fn four (Path (id) : Path < Uuid >) -> Json < HashMap < String , Uuid > >"
)]
fn a_renamed_type_is_documented_as_the_type_it_renames(
    #[case] scope: &str,
    #[case] renamed: &str,
    #[case] plain: &str,
) {
    let krate = krate();
    let _linked = test_env::set_var(COMPILER_ARGS_KEY, LINKED);
    let of = |scope: &str, signature: &str| {
        operation(&krate, filter(&krate, Vec::new()), scope, signature)
    };
    assert_eq!(of(scope, renamed), of("", plain));
}

/// The crate's own types of those names stay apart: a documented `Json` or
/// `Path` is not what the renamed import means, and a rename of a crate's own
/// wrapper or of another crate's `Filter` documents neither.
#[test]
fn the_crates_own_types_are_not_the_renamed_ones() {
    let krate = krate();
    let _linked = test_env::set_var(COMPILER_ARGS_KEY, LINKED);
    let own = ["Json", "Path"].map(|name| {
        krate.schema(
            "src/models.rs",
            name,
            name,
            &format!("pub struct {name} {{ pub own : bool }}"),
        )
    });
    let structs = || filter(&krate, own.to_vec());
    let documented = operation(
        &krate,
        structs(),
        "use axum::{Json as AxumJson, extract::Path as AxumPath};\nuse crate::models::{Json, Path};",
        "async fn four (AxumPath (id) : AxumPath < u32 > , AxumJson (body) : AxumJson < Path >) \
         -> AxumJson < Json >",
    );
    let schema = |part: &Value| part["content"]["application/json"]["schema"]["$ref"].clone();
    assert_eq!(documented["parameters"][0]["schema"]["type"], "integer");
    assert_eq!(
        schema(&documented["requestBody"]),
        "#/components/schemas/Path"
    );
    assert_eq!(
        schema(&documented["responses"]["200"]),
        "#/components/schemas/Json"
    );

    fs::write(
        krate.temp.path().join("src/team.rs"),
        "pub struct Json<T>(pub T);\n",
    )
    .unwrap();
    let unknown = operation(
        &krate,
        structs(),
        "use crate::team::Json as TeamJson;\nuse other::{Filter as OtherFilter, Json as OtherJson};\n\
         use std::fmt::Write as _;",
        "async fn four (body : TeamJson < Filter >) -> (OtherFilter , OtherJson < Filter >)",
    );
    assert!(unknown.get("requestBody").is_none(), "{unknown}");
    assert!(
        unknown["responses"]["200"].get("content").is_none(),
        "{unknown}"
    );
}

/// What a renamed import means in each route file is part of the route-cache
/// key; a crate renaming nothing the document reads has none.
#[test]
fn the_key_covers_what_a_renamed_import_means() {
    let krate = krate();
    let _linked = test_env::set_var(COMPILER_ARGS_KEY, LINKED);
    let structs = filter(&krate, Vec::new());
    let four = krate.temp.path().join("src/routes/four.rs");
    fs::write(
        krate.temp.path().join("src/routes/mod.rs"),
        "pub mod four;\n",
    )
    .unwrap();
    let stored = [StoredRouteInfo {
        fn_name: "four".to_string(),
        file_path: Some(four.display().to_string()),
        fn_sig_str: "async fn four (body : Body < Filter >)".to_string(),
        ..Default::default()
    }];
    let key = |text: &str| {
        fs::write(&four, text).unwrap();
        bump_epoch();
        let all: Vec<&StructMetadata> = structs.iter().collect();
        shared_ident_key(&all, Some((&[four.as_path()], &stored)))
    };
    let json = key("use axum::Json as Body;");
    assert_ne!(json, Vec::<String>::new());
    assert_ne!(json, key("use axum::Form as Body;"));
    for unread in [
        "use axum::Json;",
        "use std::fmt::Write as _;",
        "use axum::serve as run;",
        "use axum::Json as _;",
    ] {
        assert_eq!(key(unread), Vec::<String>::new(), "{unread}");
    }
    assert_eq!(key("use axum::Json as Body;"), json);
}
