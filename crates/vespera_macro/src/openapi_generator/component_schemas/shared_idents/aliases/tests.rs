//! A name that is a `type` alias is documented as the type it stands for would be,
//! written in its place.

use std::fs;

use rstest::rstest;
use serde_json::{Value, json};

use super::super::tests::{Crate, krate};
use super::super::tests_ambiguous::Route;
use super::super::{Meaning, SharedIdents};
use super::*;
use crate::env_access::{COMPILER_ARGS_KEY, test_env};
use crate::openapi_generator::component_schemas::request_types::request_types;
use crate::openapi_generator::shared_ident_key;
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::file_cache::{bump_epoch, facet_parses};

/// The aliases the cases use. `a::Page<T>`, `a::Item` and `b::Page<T>` (`RowPage`) are
/// documented (`super::tests`).
const IDS: &str = r#"
use crate::a::{Item, Page};
use crate::b::Page as Rows;
use axum::Json as Body;

pub type UserId = i64;
pub type r#Type = UserId;
pub type Tags = Vec<UserId>;
pub type Named<'a> = &'a str;
pub type Pair<A, B = Vec<A>> = (A, B);
pub type Wrapped<T> = Option<T>;
pub type Items = Page<Item>;
pub type RowsOf<T> = Rows<T>;
pub type Both = (Items, RowsOf<Item>);
pub type Sent<T> = Body<T>;
pub type Block<const N: usize> = [u8; N];
pub type Call = dyn Fn() + Send;
#[cfg(feature = "wide")]
pub type Width = u64;
#[cfg(not(feature = "wide"))]
pub type Width = u32;
#[cfg(feature = "wide")]
pub type Wide = u64;

pub type C1 = C2;
pub type C2 = C3;
pub type C3 = C4;
pub type C4 = C5;
pub type C5 = C6;
pub type C6 = C7;
pub type C7 = C8;
pub type C8 = u8;
pub type C0 = C1;
pub type Round = Trip;
pub type Trip = Vec<Round>;

pub type T1<X> = (X, X, X, X, X, X, X, X);
pub type T2 = T1<T1<T1<UserId>>>;
pub type D1 = (UserId, UserId, UserId, UserId, UserId, UserId, UserId, UserId);
pub type D2 = (D1, D1, D1, D1, D1, D1, D1, D1);
pub type D3 = (D2, D2, D2, D2, D2, D2, D2, D2);

pub mod inner {
    pub type UserId = String;
    pub type Up = super::UserId;
    pub type Here = self::UserId;
}
"#;

const LINKED: &str = "rustc\n--extern\nother=libother.rlib\n--extern\naxum=libaxum.rlib";

const PRELUDE: &str = "pub use crate::ids::UserId;\npub use crate::ids::Tags as Labels;\n";

/// [`krate`] with `files` beside its own, declared by the crate root.
fn krate_with(files: &[(&str, &str)]) -> Crate {
    let krate = krate();
    let src = krate.temp.path().join("src");
    let mut root = fs::read_to_string(src.join("lib.rs")).unwrap();
    for (name, text) in files {
        fs::write(src.join(format!("{name}.rs")), text).unwrap();
        root.extend(["pub mod ", name, ";\n"]);
    }
    fs::write(src.join("lib.rs"), root).unwrap();
    bump_epoch();
    krate
}

fn aliased() -> Crate {
    krate_with(&[("ids", IDS), ("prelude_ids", PRELUDE)])
}

/// The document of a handler taking and returning `ty`, written below `scope`.
fn of_type(krate: &Crate, scope: &str, ty: &str) -> Value {
    let signature = format!("async fn four (Json (body) : Json < {ty} >) -> Result < {ty} , u8 >");
    let route = Route::new(scope, &signature);
    route.document(krate, krate.structs(Vec::new())).unwrap()
}

/// `ty` is documented as `written` is.
#[rstest]
#[case::import("use crate::ids::UserId;", "UserId", "i64")]
#[case::path("", "crate :: ids :: UserId", "i64")]
#[case::relative_path("", "super :: super :: ids :: UserId", "i64")]
#[case::imported_module("use crate::ids;", "ids :: UserId", "i64")]
#[case::renamed_module("use crate::ids as names;", "Vec < names :: UserId >", "Vec < i64 >")]
#[case::renamed("use crate::ids::UserId as Uid;", "Uid", "i64")]
#[case::renamed_twice("use crate::prelude_ids::Labels as Marks;", "Marks", "Vec < i64 >")]
#[case::glob("use crate::ids::*;", "UserId", "i64")]
#[case::re_export("use crate::prelude_ids::UserId;", "UserId", "i64")]
#[case::re_exported_glob("use crate::prelude_ids::*;", "Labels", "Vec < i64 >")]
#[case::own("type Count = u8;", "Count", "u8")]
#[case::own_path("type Count = u8;", "self :: Count", "u8")]
#[case::raw("use crate::ids::r#Type;", "r#Type", "i64")]
#[case::of_an_alias("use crate::ids::Tags;", "Tags", "Vec < i64 >")]
#[case::inline("use crate::ids::inner::UserId;", "UserId", "String")]
#[case::inline_super("use crate::ids::inner::Up;", "Up", "i64")]
#[case::inline_self("use crate::ids::inner::Here;", "Here", "String")]
#[case::lifetime("use crate::ids::Named;", "Named < 'static >", "& 'static str")]
#[case::elided_lifetime("use crate::ids::Named;", "Named", "& str")]
#[case::argument("use crate::ids::Pair;", "Pair < u8 , bool >", "(u8 , bool)")]
#[case::default("use crate::ids::Pair;", "Pair < u8 >", "(u8 , Vec < u8 >)")]
#[case::argument_is_an_alias(
    "use crate::ids::{Pair, UserId};",
    "Pair < UserId >",
    "(i64 , Vec < i64 >)"
)]
#[case::optional("use crate::ids::Wrapped;", "Wrapped < u8 >", "Option < u8 >")]
#[case::documented(
    "use crate::ids::Items;",
    "Items",
    "crate :: a :: Page < crate :: a :: Item >"
)]
#[case::renamed_type(
    "use crate::ids::{Items, RowsOf};",
    "RowsOf < Items >",
    "crate :: b :: Page < crate :: a :: Page < crate :: a :: Item > >"
)]
#[case::nested(
    "use crate::ids::Both;",
    "Both",
    "(crate :: a :: Page < crate :: a :: Item > , crate :: b :: Page < crate :: a :: Item >)"
)]
#[case::as_deep_as_it_goes("use crate::ids::C1;", "C1", "u8")]
fn an_alias_is_documented_as_its_type(
    #[case] scope: &str,
    #[case] ty: &str,
    #[case] written: &str,
) {
    let krate = aliased();
    let document = of_type(&krate, scope, ty);
    assert_eq!(document, of_type(&krate, "", written));
    assert_ne!(document, of_type(&krate, "", "Nothing"));
}

/// One that nothing can be written in the place of is documented as any value.
#[rstest]
#[case::chain_of_nine("use crate::ids::C0;", "C0")]
#[case::constant("use crate::ids::Block;", "Block < 4 >")]
#[case::unsized_type("use crate::ids::Call;", "Call")]
#[case::undecided_twins("use crate::ids::Width;", "Width")]
#[case::undecided("use crate::ids::Wide;", "Wide")]
#[case::too_many_arguments("use crate::ids::UserId;", "UserId < u8 >")]
#[case::missing_argument("use crate::ids::Pair;", "Pair")]
#[case::not_declared("use crate::ids::UserId; use crate::ids::Gone;", "Gone")]
#[case::another_crates("use other::UserId;", "UserId")]
#[case::a_type_of_that_name("pub struct UserId;", "UserId")]
fn an_alias_left_as_written_is_any_value(#[case] scope: &str, #[case] ty: &str) {
    let krate = aliased();
    let document = of_type(&krate, scope, ty);
    assert_eq!(document, of_type(&krate, "", "Nothing"));
}

/// A cycle (which rustc refuses) and one that grows beyond all bounds end.
#[rstest]
#[case::cycle("Round")]
#[case::wide("T2")]
#[case::wide_and_deep("D3")]
fn the_expansion_ends(#[case] ty: &str) {
    let krate = aliased();
    let document = of_type(&krate, "use crate::ids::*;", ty);
    assert!(document["paths"]["/four"]["post"].is_object());
}

/// Under rustc every `#[cfg]` is decided: the twin the build keeps is the one meant.
#[rstest]
#[case::off("", "u32")]
#[case::on("\n--cfg\nfeature=\"wide\"", "u64")]
fn cfg_twins_are_the_one_the_build_keeps(#[case] features: &str, #[case] written: &str) {
    let krate = aliased();
    let args = format!("rustc\n--crate-name\nkrate{features}");
    let _args = test_env::set_var(COMPILER_ARGS_KEY, args);
    bump_epoch();
    let document = of_type(&krate, "use crate::ids::Width;", "Width");
    assert_eq!(document, of_type(&krate, "", written));
}

/// Every place of a handler that names a type: a path, a query, a header, a whole
/// parameter, a body, a response and the `responses` of the attribute.
#[test]
fn every_place_of_a_handler() {
    let krate = krate_with(&[(
        "ids",
        "use axum::extract::{Path, Query as Asked};\n\
         pub type UserId = i64;\npub type Filter = crate::a::Item;\n\
         pub type ById = Path<UserId>;\npub type Search<T> = Asked<T>;\n\
         pub type Missing = crate::a::Item;\npub type Text = String;\n",
    )]);
    let _linked = test_env::set_var(COMPILER_ARGS_KEY, LINKED);
    let document = |scope, signature, responses| {
        let route = Route {
            path: "/four/{id}",
            scope,
            signature,
            responses,
        };
        route.document(&krate, krate.structs(Vec::new())).unwrap()
    };
    let expected = document(
        "",
        "async fn four (Path (id) : Path < i64 > , Query (q) : Query < crate :: a :: Item > , \
         TypedHeader (h) : TypedHeader < UserAgent > , Json (b) : Json < i64 >) \
         -> Json < Vec < i64 > >",
        &[(404, "crate :: a :: Item")],
    );
    let operation = &expected["paths"]["/four/{id}"]["post"];
    assert_eq!(operation["parameters"].as_array().unwrap().len(), 3);
    let arguments = document(
        "use crate::ids::{Filter, Missing, UserId};",
        "async fn four (Path (id) : Path < UserId > , Query (q) : Query < Filter > , \
         TypedHeader (h) : TypedHeader < UserAgent > , Json (b) : Json < UserId >) \
         -> Json < Vec < UserId > >",
        &[(404, "Missing")],
    );
    assert_eq!(arguments, expected);
    let whole = document(
        "use crate::ids::{ById, Filter, Search, UserId};",
        "async fn four (Path (id) : ById , Asked (q) : Search < Filter > , \
         TypedHeader (h) : TypedHeader < UserAgent > , Json (b) : Json < UserId >) \
         -> Json < Vec < UserId > >",
        &[(404, "crate :: ids :: Missing")],
    );
    assert_eq!(whole, expected);
}

/// The fields of a type, and the types its attributes name, are read in its module.
/// An alias of an `Option` makes a field as optional as the `Option` would: serde fills
/// a missing key from the type, not from its name.
#[test]
fn every_place_of_a_definition() {
    let krate = krate_with(&[
        ("ids", IDS),
        (
            "order",
            "use crate::ids::*;\nuse crate::ids::Tags as Labels;\ntype Own<T> = Vec<T>;\n\
             mod inner { type Own<T> = Option<T>; }\n",
        ),
        ("plain", ""),
    ]);
    let document = |file: &str, fields: &str| {
        let order = krate.schema(
            &format!("src/{file}.rs"),
            "Order",
            "Order",
            &format!("# [serde (rename_all = \"camelCase\")] pub struct Order {{ {fields} }}"),
        );
        let signature = "async fn four (Json (o) : Json < Order >) -> Json < Order >";
        let route = Route::new("", signature);
        route.document(&krate, krate.structs(vec![order])).unwrap()
    };
    let aliases = document(
        "order",
        "pub user_id : UserId , pub labels : Labels , pub note : Wrapped < String > , \
         # [serde (default)] pub own : Own < UserId > , pub items : Items , \
         # [schema (value_type = UserId)] pub raw : Raw , \
         pub map : HashMap < String , Pair < UserId > >",
    );
    let written = document(
        "plain",
        "pub user_id : i64 , pub labels : Vec < i64 > , pub note : Option < String > , \
         # [serde (default)] pub own : Vec < i64 > , pub items : crate :: a :: Page < crate :: a :: Item > , \
         # [schema (value_type = i64)] pub raw : Raw , \
         pub map : HashMap < String , (i64 , Vec < i64 >) >",
    );
    assert_eq!(aliases, written);
    let request = &aliases["components"]["schemas"]["OrderInput"];
    assert_eq!(request["properties"]["userId"]["format"], json!("int64"));
    assert_eq!(
        request["required"],
        json!(["userId", "labels", "items", "raw", "map"])
    );
    // A member flattened through an alias shows its keys.
    let flattened = document("order", "# [serde (flatten)] pub items : Items");
    let written = "# [serde (flatten)] pub items : crate :: a :: Page < crate :: a :: Item >";
    assert_eq!(flattened, document("plain", written));
    assert_ne!(
        flattened,
        document("plain", "# [serde (flatten)] pub items : Nothing")
    );
}

/// A name of an alias that a type parameter around the use has too is written by its
/// path. Where it has none (a macro may have made it) the alias stays.
#[rstest]
#[case::resolved(
    "use crate::a::Item;\npub type Rows = Vec<Item>;\n",
    "Vec < crate :: a :: Item >"
)]
#[case::nested(
    "use crate::a::Item;\npub type One<X> = (X, Item);\npub type Rows = Vec<One<u8>>;\n",
    "Vec < (u8 , crate :: a :: Item) >"
)]
#[case::parameter_of_an_alias(
    "use crate::a::Item;\ntype Two<X> = (X, Item);\ntype Swap<Item> = Two<Item>;\n\
     pub type Rows = Swap<u8>;\n",
    "(u8 , crate :: a :: Item)"
)]
#[case::unknown("pub type Rows = Vec<Item>;\n", "Unknown")]
fn a_parameter_captures_no_name_of_an_alias(#[case] ids: &str, #[case] written: &str) {
    let krate = krate_with(&[("ids", ids), ("lists", "use crate::ids::Rows;\n")]);
    let document = |rows: &str| {
        let list = krate.schema(
            "src/lists.rs",
            "List",
            "List",
            &format!("pub struct List < Item > {{ pub item : Item , pub rows : {rows} }}"),
        );
        let route = Route::new("", "async fn four () -> Json < List < bool > >");
        route.document(&krate, krate.structs(vec![list])).unwrap()
    };
    assert_eq!(document("Rows"), document(written));
}

/// A name of an alias means what it does in the module of the alias, whatever the
/// document has under that name: a type without a schema, another crate's, and one two
/// renamed types share are not mistaken for a documented one.
#[rstest]
#[case::undocumented("pub struct Item;\npub type Rows = Vec<Item>;\n", "Vec < Unknown >")]
#[case::another_crates("use other::Item;\npub type Rows = Vec<Item>;\n", "Vec < Unknown >")]
#[case::another_crates_by_a_path("pub type Rows = Vec<other::Item>;\n", "Vec < Unknown >")]
#[case::by_a_path("pub type Rows = Vec<crate::local::Page>;\n", "Vec < Unknown >")]
#[case::renamed(
    "use crate::b::Item;\npub type Rows = Vec<Item>;\n",
    "Vec < crate :: b :: Item >"
)]
#[case::inline(
    "pub mod inner { pub struct Item; pub type Rows = Vec<Item>; }\npub use inner::Rows;\n",
    "Vec < Unknown >"
)]
fn the_names_of_an_alias_are_those_of_its_module(#[case] ids: &str, #[case] written: &str) {
    let krate = krate_with(&[("ids", ids)]);
    let _linked = test_env::set_var(COMPILER_ARGS_KEY, LINKED);
    let document = of_type(&krate, "use crate::ids::Rows;", "Rows");
    assert_eq!(document, of_type(&krate, "", written));
}

/// A name nothing resolves, of an alias, is no error where it was none before: the alias
/// stays as written.
#[test]
fn an_ambiguous_name_of_an_alias_is_refused_nowhere() {
    let krate = krate_with(&[("ids", "made! {}\npub type Rows = Vec<Item>;\n")]);
    let item = |module: &str, name: &str| {
        let definition = format!("# [schema (name = \"{name}\")] pub struct Item {{ a : u8 }}");
        krate.schema(&format!("src/{module}.rs"), "Item", name, &definition)
    };
    let structs = || vec![item("a", "ItemA"), item("b", "ItemB")];
    let document = |scope, ty: &str| {
        let signature = format!("async fn four () -> Json < {ty} >");
        Route::new(scope, &signature).document(&krate, structs())
    };
    let rows = document("use crate::ids::Rows;", "Rows").unwrap();
    assert_eq!(rows, document("", "Unknown").unwrap());
    assert!(
        document("", "Vec < Item >").is_err(),
        "written there it is refused"
    );
}

/// An alias called like a documented type is the type it stands for, where its module
/// is the one meant, and one called like a type the parser knows stays that type.
#[rstest]
#[case::documented_name("pub type Item = u8;\n", "use crate::ids::Item;", "Item", "u8")]
#[case::documented_name_by_a_glob("pub type Item = u8;\n", "use crate::ids::*;", "Item", "u8")]
#[case::with_arguments(
    "pub type Page = crate::a::Page<u8>;\n",
    "use crate::ids::Page;",
    "Page",
    "crate :: a :: Page < u8 >"
)]
#[case::the_documented_one(
    "pub type Item = u8;\n",
    "use crate::a::Item;",
    "Item",
    "crate :: a :: Item"
)]
#[case::known_name("pub type Uuid = u8;\n", "use crate::ids::Uuid;", "Uuid", "Uuid")]
// Nothing is written in the place of one the macro cannot decide about: it is followed to
// the documented type of its path.
#[case::undecided(
    "#[cfg(feature = \"wide\")]\npub type Item = crate::b::Item;\n",
    "use crate::ids::Item;",
    "Item",
    "crate :: b :: Item"
)]
fn an_alias_that_shares_its_name(
    #[case] ids: &str,
    #[case] scope: &str,
    #[case] ty: &str,
    #[case] written: &str,
) {
    let krate = krate_with(&[("ids", ids)]);
    let document = of_type(&krate, scope, ty);
    assert_eq!(document, of_type(&krate, "", written));
}

/// The names [`Aliases::of`] finds for a handler with `signature` in a file with
/// `scope`, sorted.
fn found(krate: &Crate, scope: &str, signature: &str) -> Vec<String> {
    let file = krate.temp.path().join("src/routes/one.rs");
    fs::write(&file, scope).unwrap();
    bump_epoch();
    let route = StoredRouteInfo {
        fn_name: "one".to_owned(),
        file_path: Some(file.display().to_string()),
        fn_sig_str: signature.to_owned(),
        ..StoredRouteInfo::default()
    };
    let structs = krate.structs(Vec::new());
    let shared = SharedIdents::of_crate(&structs, [file.as_path()], &[route]);
    let mut names: Vec<String> = shared.aliases.keys().cloned().collect();
    names.sort_unstable();
    names
}

/// Only an alias the document may show is looked at, with the ones it leads to: not the
/// state of a handler, not a name that is a part of another one, none of another file.
#[rstest]
#[case::used("use crate::ids::Tags;", "fn f (a : Json < Tags >)", &["Tags", "UserId"])]
#[case::renamed("use crate::ids::Tags as T;", "fn f (a : Json < T >)", &["T", "Tags", "UserId"])]
#[case::state("use crate::ids::Tags;", "fn f (a : State < Tags >)", &[])]
#[case::state_by_a_path("", "fn f (a : State < crate :: ids :: Tags >)", &[])]
#[case::extension("use crate::ids::Tags;", "fn f (a : Extension < Tags > , b : u8)", &[])]
#[case::state_and_body(
    "use crate::ids::Tags;",
    "fn f (a : State < Tags > , b : Json < Tags >)",
    &["Tags", "UserId"]
)]
#[case::a_type_ending_in_state("use crate::ids::Tags;", "fn f (a : AState < Tags >)", &["Tags", "UserId"])]
#[case::part_of_a_name("use crate::ids::Tags;", "fn f (a : Json < Tagsy > , bTags : u8)", &[])]
#[case::not_in_scope("use crate::other::Kind;", "fn f (a : Json < Tags >)", &[])]
#[case::none("", "fn f (a : Json < u8 >)", &[])]
#[case::unstored(
    "use crate::ids::Tags;\n#[vespera::route(get)] pub async fn two() -> Json<Tags> {}",
    "fn f ()",
    &["Tags", "UserId"]
)]
#[case::unstored_state(
    "use crate::ids::Tags as T;\n#[vespera::route(get)] pub async fn two(State(s): State<T>) {}",
    "fn f ()",
    &["T", "Tags", "UserId"]
)]
#[case::stored_only(
    "use crate::ids::Tags;\n#[vespera::route(get)] pub async fn one(s: State<Tags>) {}",
    "fn f ()",
    &[]
)]
fn only_an_alias_the_document_shows_is_looked_at(
    #[case] scope: &str,
    #[case] signature: &str,
    #[case] expected: &[&str],
) {
    assert_eq!(found(&aliased(), scope, signature), expected);
}

/// A documented type called `State` is no extractor.
#[test]
fn a_state_of_the_user_is_shown() {
    let krate = aliased();
    let state = krate.schema(
        "src/a.rs",
        "State",
        "State",
        "pub struct State < T > { pub t : T }",
    );
    let file = krate.temp.path().join("src/routes/one.rs");
    fs::write(&file, "use crate::ids::UserId;").unwrap();
    bump_epoch();
    let route = StoredRouteInfo {
        file_path: Some(file.display().to_string()),
        fn_sig_str: "fn f () -> Json < State < UserId > >".to_owned(),
        ..StoredRouteInfo::default()
    };
    let structs = [state];
    // A stored handler without a file tells nothing.
    let routes = [StoredRouteInfo::default(), route];
    let shared = SharedIdents::of_crate(&structs, [file.as_path()], &routes);
    // One of each module.
    assert_eq!(shared.alias("UserId"), ["i64", "String"]);
    assert_eq!(shared.alias("Tags"), [] as [&str; 0]);
}

/// A crate without a root on disk (and one whose module a macro declares) is asked for
/// the aliases of the files the document is read off.
#[test]
fn a_file_no_module_declares_tells_its_own() {
    let krate = krate();
    assert_eq!(
        found(&krate, "type Count = u8;", "fn f (a : Json < Count >)"),
        ["Count"]
    );
    let elsewhere = tempfile::tempdir().unwrap();
    let _manifest = test_env::set_var("CARGO_MANIFEST_DIR", elsewhere.path());
    assert_eq!(
        found(&krate, "type Count = u8;", "fn f (a : Json < Count >)"),
        ["Count"]
    );
    // Without a crate no file has a module: the name is known, not what it stands for.
    let _none = test_env::remove_var("CARGO_MANIFEST_DIR");
    assert_eq!(
        found(&krate, "type Count = u8;", "fn f (a : Json < Count >)"),
        ["Count"]
    );
}

/// The route-cache key holds what an alias called like a documented type stands for in
/// the module of each route file.
#[test]
fn the_key_holds_an_alias_that_shares_its_name() {
    let krate = krate_with(&[("ids", "")]);
    let src = krate.temp.path().join("src");
    let file = src.join("routes/one.rs");
    fs::write(&file, "use crate::ids::Item;").unwrap();
    let structs = krate.structs(Vec::new());
    let structs: Vec<&StructMetadata> = structs.iter().collect();
    let key = |ids: &str| {
        fs::write(src.join("ids.rs"), ids).unwrap();
        bump_epoch();
        shared_ident_key(&structs, Some((&[file.as_path()], &[])))
    };
    let first = key("pub type Item = u8;\n");
    let held = |entry: &String| entry.contains("\u{0}Item\u{0}crate::ids::Item = ");
    assert!(first.iter().any(held), "{first:?}");
    assert_eq!(first, key("// Moved.\npub type Item = u8;\n"));
    assert_ne!(first, key("pub type Item = u16;\n"));
}

/// Following an import of a handler's file to an alias parses the file of the alias
/// alone. One a file imports twice, or may have from a glob, takes the scope of the
/// module, which is read off a parse of its file.
#[rstest]
#[case::one_import("use crate::ids::UserId;", 1)]
#[case::relative("use super::super::ids::UserId;", 1)]
#[case::glob("use crate::ids::*;", 2)]
#[case::gated(
    "#[cfg(feature = \"x\")] use crate::ids::UserId;\n\
     #[cfg(not(feature = \"x\"))] use crate::prelude_ids::UserId;",
    3
)]
fn an_import_is_followed_without_a_parse_of_its_file(#[case] scope: &str, #[case] parses: usize) {
    let krate = aliased();
    let file = krate.temp.path().join("src/routes/one.rs");
    fs::write(&file, scope).unwrap();
    bump_epoch();
    // The crate root and `routes/mod.rs` tell where the modules are.
    let module = file_module(&file).unwrap();
    let route = StoredRouteInfo {
        file_path: Some(file.display().to_string()),
        fn_sig_str: "fn f (a : Json < UserId >)".to_owned(),
        ..StoredRouteInfo::default()
    };
    let before = facet_parses();
    let shared = SharedIdents::of_crate(&[], [file.as_path()], &[route]);
    let meaning = shared.meaning(&["UserId".to_owned()], &module);
    assert!(matches!(meaning, Meaning::Alias(..)));
    assert_eq!(facet_parses() - before, parses);
}

/// A type only the target of an alias names is one a request reaches.
#[test]
fn a_request_reaches_through_an_alias() {
    let krate = krate_with(&[(
        "ids",
        "pub type Ids = Vec<Entry>;\npub type Entry = crate::a::Item;\npub struct Other;\n",
    )]);
    let file = krate.temp.path().join("src/routes/one.rs");
    fs::write(&file, "use crate::ids::Ids;").unwrap();
    bump_epoch();
    let signature = "fn f (a : Json < Ids >)";
    let route = StoredRouteInfo {
        file_path: Some(file.display().to_string()),
        fn_sig_str: signature.to_owned(),
        ..StoredRouteInfo::default()
    };
    let mut metadata = crate::metadata::CollectedMetadata::new();
    metadata.structs = vec![
        krate.schema("src/a.rs", "Item", "Item", "pub struct Item { pub a : u8 }"),
        krate.schema("src/a.rs", "Lone", "Lone", "pub struct Lone { pub a : u8 }"),
    ];
    let shared = SharedIdents::of_crate(&metadata.structs, [file.as_path()], &[route]);
    let reached = request_types(&metadata, &[signature.into()], &shared);
    assert_eq!(reached, [true, false]);
    let reached = request_types(&metadata, &[signature.into()], &SharedIdents::default());
    assert_eq!(reached, [false, false]);
}

/// The route-cache key follows every alias to its end, for a stored handler, a type and
/// a handler that is documented off its file; one the document does not show is none of
/// its business.
#[rstest]
#[case::stored("fn one (a : Json < Tags >)", "", "")]
#[case::unstored("", "#[vespera::route(get)] pub async fn two(a: Json<Tags>) {}", "")]
#[case::response(
    "",
    "#[vespera::route(get, responses = [(404, Tags)])] pub async fn two() {}",
    ""
)]
#[case::definition("", "", "pub struct Tagged { pub tags : crate :: ids :: Tags }")]
fn the_key_holds_what_an_alias_stands_for(
    #[case] stored: &str,
    #[case] handler: &str,
    #[case] definition: &str,
) {
    let krate = krate();
    let src = krate.temp.path().join("src");
    let file = src.join("routes/one.rs");
    let mut route = format!("use crate::ids::Tags;\n{handler}\n");
    if !stored.is_empty() {
        route.push_str("#[vespera::route(post)] pub async fn one(a: Json<Tags>) {}\n");
    }
    fs::write(&file, route).unwrap();
    let mut root = fs::read_to_string(src.join("lib.rs")).unwrap();
    root.push_str("pub mod ids;\n");
    fs::write(src.join("lib.rs"), root).unwrap();
    let routes = [StoredRouteInfo {
        fn_name: "one".to_owned(),
        file_path: Some(file.display().to_string()),
        fn_sig_str: stored.to_owned(),
        ..StoredRouteInfo::default()
    }];
    let tagged = krate.schema("src/a.rs", "Tagged", "Tagged", definition);
    let key = |ids: &str| {
        fs::write(src.join("ids.rs"), ids).unwrap();
        bump_epoch();
        let routes = &routes[..usize::from(!stored.is_empty())];
        shared_ident_key(&[&tagged], Some((&[file.as_path()], routes)))
    };
    let ids = "pub type Tags = Vec<Tag>;\npub type Tag = u8;\n";
    let first = key(ids);
    assert_eq!(first, key(&format!("// Moved.\n{ids}type State = u8;\n")));
    assert_ne!(first, key(&ids.replace("u8", "u16")));
}

/// An import of the same name in an inline module is another one, and a type of that
/// name makes the import one of a value.
#[test]
fn what_the_imports_of_a_file_tell() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    let _manifest = test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    fs::write(src.join("lib.rs"), "mod one;\n").unwrap();
    let file = src.join("one.rs");
    let of = |text: &str| {
        fs::write(&file, text).unwrap();
        bump_epoch();
        let scope = Scope::of(&file).unwrap();
        let names = HashMap::from([("Id".to_owned(), Vec::new())]);
        imported(&[scope], &names).remove(&["crate".to_owned(), "one".to_owned()][..])
    };
    let path = |path: &str| {
        let path = path.split("::").map(str::to_owned).collect();
        Some(HashMap::from([("Id".to_owned(), path)]))
    };
    assert_eq!(of("use crate::ids::Id;"), path("crate::ids::Id"));
    assert_eq!(
        of("use self::ids::{Id, Other};"),
        path("crate::one::ids::Id")
    );
    assert_eq!(of("use crate::ids::Uid as Id;"), path("crate::ids::Uid"));
    assert_eq!(
        of("use crate::ids::Id; mod a { use b::Id; use c::*; }"),
        path("crate::ids::Id")
    );
    for text in [
        "use ids::Id;",
        "type Id = u8;",
        "use crate::ids::Id; use super::Id;",
        "use crate::ids::Id; struct Id;",
        "use crate::ids::Id; use crate::a::*;",
        "mod a { use crate::ids::Id; }",
        "use crate::ids::Other;",
    ] {
        assert_eq!(of(text), None, "{text}");
    }
}
