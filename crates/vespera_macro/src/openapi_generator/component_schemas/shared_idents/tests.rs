use std::fs;

use rstest::rstest;

use super::*;
use crate::openapi_generator::try_generate_openapi_doc_with_metadata;
use crate::route_impl::StoredRouteInfo;

/// A crate with two `Page<T>` / `Item` pairs (`a`: plain names, `b`: renamed
/// to `RowPage` / `RowItem`), a crate-root `Item` renamed `RootItem`, and
/// modules importing them in different ways.
struct Crate {
    temp: tempfile::TempDir,
    _manifest: crate::env_access::test_env::EnvGuard,
}

const FILES: &[(&str, &str)] = &[
    (
        "src/lib.rs",
        "pub mod a;\npub mod b;\npub mod uses_a;\npub mod uses_b;\npub mod none;\n\
         pub mod rooted;\npub mod routes;\npub struct Item;\n\
         pub mod reexport;\npub mod uses_reexport;\npub mod parent;\npub mod local;\n\
         pub mod cycle_a;\npub mod cycle_b;\npub mod uses_cycle;\npub mod uses_external;\n\
         pub mod hops;\npub mod uses_hops;\npub mod models;\npub mod team;\npub mod prelude;\n\
         pub mod uses_prelude;\n",
    ),
    ("src/models.rs", "pub struct User;\n"),
    ("src/team.rs", "use crate::models::User as Member;\n"),
    ("src/prelude.rs", "pub use crate::models::User as U;\n"),
    (
        "src/uses_prelude.rs",
        "use crate::prelude::U;\nuse crate::prelude::U as Lead;\n",
    ),
    // Twelve re-exports in a row, down to `b::Page`.
    (
        "src/hops.rs",
        "pub mod h0 { pub use super::h1::Page; }\npub mod h1 { pub use super::h2::Page; }\n\
         pub mod h2 { pub use super::h3::Page; }\npub mod h3 { pub use super::h4::Page; }\n\
         pub mod h4 { pub use super::h5::Page; }\npub mod h5 { pub use super::h6::Page; }\n\
         pub mod h6 { pub use super::h7::Page; }\npub mod h7 { pub use super::h8::Page; }\n\
         pub mod h8 { pub use super::h9::Page; }\npub mod h9 { pub use super::h10::Page; }\n\
         pub mod h10 { pub use super::h11::Page; }\npub mod h11 { pub use crate::b::Page; }\n",
    ),
    ("src/uses_hops.rs", "use crate::hops::h0::Page;\n"),
    (
        "src/a.rs",
        "pub struct Page<T> { pub items: Vec<T> }\npub struct Item;\n",
    ),
    (
        "src/b.rs",
        "pub struct Page<T> { pub rows: Vec<T> }\npub struct Item;\n",
    ),
    ("src/uses_a.rs", "use crate::a::{Item, Page};\n"),
    ("src/uses_b.rs", "use crate::b::{Item, Page};\n"),
    ("src/none.rs", "\n"),
    ("src/rooted.rs", "use crate::Item;\n"),
    ("src/reexport.rs", "pub use crate::b::{Item, Page};\n"),
    (
        "src/uses_reexport.rs",
        "use crate::reexport::Page;\nuse crate::b as m;\nuse crate::reexport as r;\n",
    ),
    ("src/parent.rs", "use crate::b::Page;\npub mod child;\n"),
    ("src/parent/child.rs", "use super::Page;\n"),
    ("src/local.rs", "pub struct Page;\n"),
    ("src/cycle_a.rs", "pub use crate::cycle_b::Page;\n"),
    ("src/cycle_b.rs", "pub use crate::cycle_a::Page;\n"),
    ("src/uses_cycle.rs", "use crate::cycle_a::Page;\n"),
    ("src/uses_external.rs", "use external::Page;\n"),
    (
        "src/routes/mod.rs",
        "pub mod one;\npub mod two;\npub mod three;\n",
    ),
    (
        "src/routes/three.rs",
        "use crate::models::User as UserModel;\nuse crate::models::Missing as Gone;\n",
    ),
    (
        "src/routes/one.rs",
        "use crate::a::Page;\nuse crate::a::Item;\n",
    ),
    ("src/routes/two.rs", "use crate::b::{Item, Page};\n"),
];

fn krate() -> Crate {
    let temp = tempfile::TempDir::new().unwrap();
    for (file, content) in FILES {
        let path = temp.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    crate::schema_macro::file_cache::bump_epoch();
    Crate {
        temp,
        _manifest: manifest,
    }
}

impl Crate {
    /// A documented struct declared in `file` (at its first line) as
    /// `rust_ident`, registered as `name`.
    fn schema(&self, file: &str, rust_ident: &str, name: &str, definition: &str) -> StructMetadata {
        let identity = format!(
            "{}::{rust_ident}@1:1",
            self.temp.path().join(file).display()
        );
        let mut meta = StructMetadata::new(name.to_string(), definition.to_string())
            .with_source_identity(identity);
        meta.rust_ident = (rust_ident != name).then(|| rust_ident.to_string());
        meta
    }

    /// The two pairs, the root `Item` and `extra`.
    fn structs(&self, extra: Vec<StructMetadata>) -> Vec<StructMetadata> {
        let mut structs = vec![
            self.schema(
                "src/a.rs",
                "Page",
                "Page",
                "pub struct Page < T > { pub items : Vec < T > }",
            ),
            self.schema(
                "src/a.rs",
                "Item",
                "Item",
                "pub struct Item { pub a_field : u32 }",
            ),
            self.schema(
                "src/b.rs",
                "Page",
                "RowPage",
                "# [schema (name = \"RowPage\")] pub struct Page < T > { pub rows : Vec < T > }",
            ),
            self.schema(
                "src/b.rs",
                "Item",
                "RowItem",
                "# [schema (name = \"RowItem\")] pub struct Item { pub b_field : String }",
            ),
            self.schema(
                "src/lib.rs",
                "Item",
                "RootItem",
                "# [schema (name = \"RootItem\")] pub struct Item { pub root : bool }",
            ),
        ];
        structs.extend(extra);
        structs
    }
}

fn module(path: &str) -> Vec<String> {
    path.split("::").map(str::to_string).collect()
}

/// Only an ident at least two declarations of different modules share is
/// shared: `cfg` twins of one path and a single declaration are not.
#[test]
fn shared_idents_are_the_ones_two_modules_declare() {
    let krate = krate();
    let shared = SharedIdents::of(&krate.structs(Vec::new()));
    assert!(!shared.is_empty());
    let mut idents: Vec<&str> = shared.idents.iter().map(String::as_str).collect();
    idents.sort_unstable();
    assert_eq!(idents, ["Item", "Page"]);
    assert_eq!(shared.paths["crate::b::Page"], "RowPage");
    assert_eq!(shared.paths["crate::Item"], "RootItem");

    let twins = [
        krate.schema("src/a.rs", "Page", "Page", "pub struct Page ;"),
        krate.schema("src/a.rs", "Page", "PageTwin", "pub struct Page ;"),
        krate.schema("src/b.rs", "Item", "Item", "pub struct Item ;"),
        // No identity and no recorded ident: declared nowhere this can tell.
        StructMetadata::new("Loose".to_string(), "pub struct Loose ;".to_string()),
    ];
    assert!(SharedIdents::of(&twins).is_empty());
}

/// A bare shared ident is named through the scope of the module that writes
/// it; its generic arguments too. What the scope cannot pin down stays bare.
#[rstest]
#[case::import_of_the_renamed_one(
    "crate::uses_b",
    "Page<Item>",
    Some("crate :: b :: Page < crate :: b :: Item >")
)]
#[case::import_of_the_plain_one(
    "crate::uses_a",
    "Vec<Page<u8>>",
    Some("Vec < crate :: a :: Page < u8 > >")
)]
#[case::no_import("crate::none", "Page<Item>", None)]
#[case::crate_root_declaration("crate::rooted", "Vec<Item>", Some("Vec < RootItem >"))]
#[case::already_qualified("crate::uses_b", "crate::a::Page<u8>", None)]
#[case::leading_colon("crate::uses_b", "::Page", None)]
#[case::qualified_self(
    "crate::uses_b",
    "<Page as Trait>::Out",
    Some("< crate :: b :: Page as Trait > :: Out")
)]
#[case::not_named("crate::uses_b", "Vec<u8>", None)]
#[case::named_only_in_a_longer_ident("crate::uses_b", "PageSize", None)]
#[case::not_a_type("crate::uses_b", "Page<", None)]
#[case::re_export("crate::uses_reexport", "Page<u8>", Some("crate :: b :: Page < u8 >"))]
#[case::import_of_the_parent_module(
    "crate::parent::child",
    "Page<u8>",
    Some("crate :: b :: Page < u8 >")
)]
#[case::super_path(
    "crate::parent::child",
    "super::Page<u8>",
    Some("crate :: b :: Page < u8 >")
)]
#[case::self_path("crate::uses_b", "self::Item", Some("crate :: b :: Item"))]
#[case::renamed_module("crate::uses_reexport", "m::Item", Some("crate :: b :: Item"))]
#[case::renamed_re_exporting_module(
    "crate::uses_reexport",
    "Vec<r::Page<u8>>",
    Some("Vec < crate :: b :: Page < u8 > >")
)]
#[case::path_of_a_re_export("crate::none", "crate::reexport::Item", Some("crate :: b :: Item"))]
#[case::path_of_a_crate_root_declaration("crate::none", "crate::Item", Some("RootItem"))]
#[case::uses_naming_each_other("crate::uses_cycle", "Page<u8>", None)]
#[case::a_long_chain_of_re_exports(
    "crate::uses_hops",
    "Page<u8>",
    Some("crate :: b :: Page < u8 >")
)]
#[case::an_undocumented_local_type("crate::local", "Page", None)]
#[case::an_external_item("crate::uses_external", "Page", None)]
#[case::arguments_before_the_last_segment("crate::uses_b", "Wrapper<u8>::Page", None)]
fn bare_shared_idents_are_named_through_the_module_scope(
    #[case] module_path: &str,
    #[case] ty: &str,
    #[case] expected: Option<&str>,
) {
    let krate = krate();
    let shared = SharedIdents::of(&krate.structs(Vec::new()));
    assert_eq!(
        shared.qualify_type(ty, &module(module_path)).as_deref(),
        expected
    );
}

/// A crate-root declaration has no module-scoped key, so it is named by its
/// schema name: only when that is an identifier, and not a shared one itself.
#[rstest]
#[case::not_an_identifier("Root.Item")]
#[case::a_shared_ident_itself("Page")]
fn a_crate_root_declaration_without_a_usable_name_stays_bare(#[case] name: &str) {
    let krate = krate();
    let mut structs = krate.structs(Vec::new());
    structs[4] = krate.schema(
        "src/lib.rs",
        "Item",
        name,
        "pub struct Item { pub root : bool }",
    );
    let shared = SharedIdents::of(&structs);
    assert_eq!(shared.qualify_type("Item", &module("crate::rooted")), None);
}

/// A signature is rewritten only when it names a shared ident; a type
/// parameter of that name is the parameter, not the import.
#[test]
fn signatures_are_rewritten_only_when_they_name_a_shared_ident() {
    let krate = krate();
    let shared = SharedIdents::of(&krate.structs(Vec::new()));
    let uses_b = module("crate::uses_b");
    let sig = |text: &str| syn::parse_str::<syn::Signature>(text).unwrap();
    let rewritten = shared
        .qualify_signature(
            &sig("async fn two(body: Json<Item>) -> Json<Page<u8>>"),
            &uses_b,
        )
        .map(|sig| quote::ToTokens::to_token_stream(&sig).to_string())
        .unwrap();
    assert!(
        rewritten.contains("Json < crate :: b :: Item >"),
        "{rewritten}"
    );
    assert!(
        rewritten.contains("crate :: b :: Page < u8 >"),
        "{rewritten}"
    );
    assert!(
        shared
            .qualify_signature(&sig("async fn plain() -> u8"), &uses_b)
            .is_none()
    );
    assert!(
        shared
            .qualify_signature(&sig("async fn generic<Item>(item: Item)"), &uses_b)
            .is_none()
    );
    assert!(
        SharedIdents::default()
            .qualify_signature(&sig("async fn two() -> Page<u8>"), &uses_b)
            .is_none()
    );
}

/// A struct's definition is resolved in its own module; the metadata is
/// borrowed while nothing changes.
#[test]
fn definitions_are_resolved_in_their_own_module() {
    let krate = krate();
    let holder = |file: &str, definition: &str| krate.schema(file, "Holder", "Holder", definition);
    let resolved = |extra: StructMetadata| {
        let metadata = CollectedMetadata {
            structs: krate.structs(vec![extra]),
            ..CollectedMetadata::new()
        };
        let shared = SharedIdents::of(&metadata.structs);
        match shared.qualified(&metadata) {
            Cow::Borrowed(_) => None,
            Cow::Owned(owned) => owned.structs.last().map(|meta| meta.definition.clone()),
        }
    };

    let in_b = resolved(holder(
        "src/uses_b.rs",
        "# [serde (rename = \"Item\")] pub struct Holder { pub item : Item , pub page : Page < Item > }",
    ))
    .unwrap();
    assert!(in_b.contains("pub item : crate :: b :: Item"), "{in_b}");
    assert!(
        in_b.contains("crate :: b :: Page < crate :: b :: Item >"),
        "{in_b}"
    );
    assert!(
        in_b.contains("rename = \"Item\""),
        "attributes are left alone: {in_b}"
    );

    let an_enum = resolved(holder("src/uses_a.rs", "pub enum Holder { One (Item) }")).unwrap();
    assert!(an_enum.contains("One (crate :: a :: Item)"), "{an_enum}");

    // Its own type parameter, a module without the import, an item that is
    // neither a struct nor an enum, a text that does not parse, a struct with
    // no known module: nothing changes.
    for unchanged in [
        holder(
            "src/uses_b.rs",
            "pub struct Holder < Item > { pub item : Item }",
        ),
        holder("src/none.rs", "pub struct Holder { pub item : Item }"),
        holder("src/uses_b.rs", "pub type Holder = Item ;"),
        holder("src/uses_b.rs", "pub struct Holder { pub item : Item"),
        holder("src/uses_b.rs", "pub struct Holder { pub id : u8 }"),
        StructMetadata::new(
            "Loose".to_string(),
            "pub struct Loose { pub item : Item }".to_string(),
        ),
    ] {
        assert_eq!(resolved(unchanged), None);
    }
    let lone = CollectedMetadata::new();
    assert!(matches!(
        SharedIdents::default().qualified(&lone),
        Cow::Borrowed(_)
    ));
}

/// The key material lists the declarations and each definition naming a shared
/// ident: as stored for the record's key, as resolved for its value (which
/// follows the import, not the stored text).
#[test]
fn key_material_follows_the_import() {
    let krate = krate();
    let holder = krate.schema(
        "src/uses_a.rs",
        "Holder",
        "Holder",
        "pub struct Holder { pub item : Item }",
    );
    let structs = krate.structs(vec![holder]);
    let route = krate.temp.path().join("src/routes/two.rs");
    let material = |resolved: bool| {
        crate::schema_macro::file_cache::bump_epoch();
        let all: Vec<&StructMetadata> = structs.iter().collect();
        let routes = [route.as_path()];
        crate::openapi_generator::shared_ident_key(&all, resolved.then_some((&routes[..], &[])))
    };
    let stored = material(false);
    let resolved = material(true);
    assert!(
        stored
            .iter()
            .any(|item| item.ends_with("pub struct Holder { pub item : Item }"))
    );
    assert!(
        resolved
            .iter()
            .any(|item| item.contains("crate :: a :: Item"))
    );
    assert!(stored.contains(&"crate::b::Page\u{0}RowPage".to_string()));
    // A handler signature is resolved in its route file's module: how each
    // shared name resolves there is part of the resolved material only.
    let in_route = "crate::routes::two\u{0}Item\u{0}crate::b::Item".to_string();
    assert!(resolved.contains(&in_route), "{resolved:?}");
    assert!(!stored.contains(&in_route));

    fs::write(
        krate.temp.path().join("src/uses_a.rs"),
        "use crate::b::{Item, Page};\n",
    )
    .unwrap();
    assert_eq!(material(false), stored, "the stored text is the same");
    let moved = material(true);
    assert_ne!(moved, resolved);
    assert!(moved.iter().any(|item| item.contains("crate :: b :: Item")));

    // The route file's own import decides its part, a name it writes without an
    // import resolves to nothing, and one it does not write has no part.
    fs::write(&route, "use crate::a::Page;\nfn one(_: Item) {}\n").unwrap();
    let rerouted = material(true);
    assert!(rerouted.contains(&"crate::routes::two\u{0}Page\u{0}crate::a::Page".to_string()));
    let of_item = "crate::routes::two\u{0}Item\u{0}".to_string();
    assert!(rerouted.contains(&of_item));
    fs::write(&route, "use crate::a::Page;\n").unwrap();
    assert!(!material(true).contains(&of_item));

    let one = [&structs[0]];
    assert_eq!(
        crate::openapi_generator::shared_ident_key(&one, Some((&[route.as_path()], &[]))),
        Vec::<String>::new()
    );
}

/// End to end: handlers importing `b::Page` / `b::Item` under their bare names
/// are documented with the `b` types, a `responses = [..]` entry too, and a
/// struct field resolves in the struct's own module.
#[test]
fn the_document_follows_each_use_sites_imports() {
    let krate = krate();
    let user = krate.schema(
        "src/none.rs",
        "User",
        "User",
        "pub struct User { pub id : u32 }",
    );
    let holder = krate.schema(
        "src/uses_b.rs",
        "Holder",
        "Holder",
        "pub struct Holder { pub item : Item }",
    );
    let metadata = {
        let mut metadata = CollectedMetadata::new();
        metadata.structs = krate.structs(vec![user, holder]);
        for (name, typed) in [
            ("one", None),
            (
                "two",
                Some(vec![
                    (404u16, "Item".to_string()),
                    (409u16, "User".to_string()),
                ]),
            ),
        ] {
            let file = krate.temp.path().join(format!("src/routes/{name}.rs"));
            let mut route: crate::metadata::RouteMetadata = serde_json::from_value(serde_json::json!({
                "method": "get", "path": format!("/{name}"), "function_name": name,
                "module_path": format!("routes::{name}"), "file_path": file.display().to_string(),
            }))
            .unwrap();
            route.typed_responses = typed;
            metadata.routes.push(route);
        }
        metadata
    };
    let storage: Vec<StoredRouteInfo> = ["one", "two"]
        .iter()
        .map(|name| StoredRouteInfo {
            fn_name: (*name).to_string(),
            method: Some("get".to_string()),
            file_path: Some(
                krate
                    .temp
                    .path()
                    .join(format!("src/routes/{name}.rs"))
                    .display()
                    .to_string(),
            ),
            fn_sig_str: format!("async fn {name} () -> Json < Page < User > >"),
            ..Default::default()
        })
        .collect();

    let doc =
        try_generate_openapi_doc_with_metadata(None, None, None, None, &metadata, None, &storage)
            .expect("the document builds");
    let json = serde_json::to_value(&doc).unwrap();
    let body = |path: &str, status: &str| {
        json["paths"][path]["get"]["responses"][status]["content"]["application/json"]["schema"]
            .clone()
    };
    assert!(
        body("/one", "200")["properties"]["items"].is_object(),
        "{}",
        body("/one", "200")
    );
    assert!(
        body("/two", "200")["properties"]["rows"].is_object(),
        "{}",
        body("/two", "200")
    );
    assert_eq!(body("/two", "404")["$ref"], "#/components/schemas/RowItem");
    assert_eq!(body("/two", "409")["$ref"], "#/components/schemas/User");
    assert_eq!(
        json["components"]["schemas"]["Holder"]["properties"]["item"]["$ref"],
        "#/components/schemas/RowItem"
    );
}

/// A stored signature naming a shared ident by a path, and its `responses`
/// types, are part of the resolved key material as the handler's module
/// resolves them: the re-export the path passes through decides.
#[test]
fn stored_signatures_are_keyed_as_their_module_resolves_them() {
    let krate = krate();
    let structs = krate.structs(Vec::new());
    let all: Vec<&StructMetadata> = structs.iter().collect();
    let file = |name: &str| krate.temp.path().join(format!("src/{name}.rs"));
    let stored = |name: &str, file_path: Option<&str>, sig: &str, responses: &[&str]| {
        let responses: Vec<(u16, String)> = responses
            .iter()
            .map(|ty| (404, (*ty).to_string()))
            .collect();
        StoredRouteInfo {
            fn_name: name.to_string(),
            file_path: file_path.map(|name| file(name).display().to_string()),
            fn_sig_str: sig.to_string(),
            typed_responses: (!responses.is_empty()).then_some(responses),
            ..Default::default()
        }
    };
    let routes = [
        stored(
            "by_path",
            Some("uses_reexport"),
            "async fn by_path () -> Json < r :: Page < u8 > >",
            &["m :: Item", "u8"],
        ),
        stored(
            "no_file",
            None,
            "async fn no_file () -> Json < Page < u8 > >",
            &[],
        ),
        stored(
            "unnamed",
            Some("uses_b"),
            "async fn unnamed () -> u8",
            &["u8"],
        ),
        stored(
            "unparsable",
            Some("uses_b"),
            "async fn unparsable ( -> Page",
            &["Item"],
        ),
    ];
    let material = || {
        crate::schema_macro::file_cache::bump_epoch();
        let files = [file("uses_reexport")];
        let files = [files[0].as_path()];
        crate::openapi_generator::shared_ident_key(&all, Some((&files[..], &routes[..])))
    };
    let of = |material: &[String], name: &str| -> Vec<String> {
        let resolved = |item: &String| {
            let mut parts = item.split('\u{0}');
            (parts.nth(1) == Some(name)).then(|| parts.next().unwrap_or_default().to_string())
        };
        material.iter().filter_map(resolved).collect()
    };
    let first = material();
    assert_eq!(
        of(&first, "by_path"),
        [
            "async fn by_path () -> Json < crate :: b :: Page < u8 > >",
            "crate :: b :: Item"
        ]
    );
    assert_eq!(of(&first, "unparsable"), ["crate :: b :: Item"]);
    assert!(of(&first, "no_file").is_empty() && of(&first, "unnamed").is_empty());

    // The re-export the path goes through names the other declaration.
    fs::write(file("reexport"), "pub use crate::a::{Item, Page};\n").unwrap();
    assert_eq!(
        of(&material(), "by_path")[0],
        "async fn by_path () -> Json < crate :: a :: Page < u8 > >"
    );
}

/// An import that renames a documented type (`use crate::models::User as
/// UserModel;`) makes the new name resolve to that type's declaration, in the
/// module that imports it. A name that renames nothing documented, a module
/// that does not import the rename and a crate without one are left alone.
#[test]
fn an_import_renaming_a_documented_type_is_resolved() {
    let krate = krate();
    let user = krate.schema(
        "src/models.rs",
        "User",
        "User",
        "pub struct User { pub id : u32 }",
    );
    let structs = krate.structs(vec![user]);
    let file = |name: &str| krate.temp.path().join(name);
    let files = [
        file("src/routes/three.rs"),
        file("src/team.rs"),
        file("src/prelude.rs"),
        file("src/uses_prelude.rs"),
        file("src/missing.rs"),
    ];
    let with = |files: &[std::path::PathBuf]| {
        let files = files.iter().map(std::path::PathBuf::as_path);
        SharedIdents::of(&structs).with_renames(&structs, files)
    };
    let shared = with(&files);
    let named = |module_path: &str, ty: &str| shared.qualify_type(ty, &module(module_path));
    let user = Some("crate :: models :: User");
    assert_eq!(
        named("crate::routes::three", "Vec<UserModel>").as_deref(),
        Some("Vec < crate :: models :: User >")
    );
    assert_eq!(named("crate::team", "Member").as_deref(), user);
    // A re-export under another name, and a rename of that name.
    assert_eq!(named("crate::uses_prelude", "U").as_deref(), user);
    assert_eq!(named("crate::uses_prelude", "Lead").as_deref(), user);
    assert_eq!(named("crate::routes::three", "Gone"), None);
    assert_eq!(named("crate::none", "UserModel"), None);

    // Without a file that renames one, nothing but the shared idents is named.
    let plain = with(&[file("src/none.rs")]);
    assert_eq!(plain.idents.len(), 2);
    assert_eq!(
        plain.qualify_type("UserModel", &module("crate::routes::three")),
        None
    );
    // A crate that shares no ident either stays empty.
    let alone = SharedIdents::of(&structs[..1])
        .with_renames(&structs[..1], [file("src/none.rs").as_path()]);
    assert!(alone.is_empty());
}

/// End to end: a handler's request body and response, and a struct field,
/// written with the new name of a renamed import are documented as the type
/// it renames (they were any value, `{}`), and the rename is part of the
/// resolved key material.
#[test]
fn the_document_follows_a_renamed_import() {
    let krate = krate();
    let user = krate.schema(
        "src/models.rs",
        "User",
        "User",
        "pub struct User { pub id : u32 }",
    );
    let team = krate.schema(
        "src/team.rs",
        "Team",
        "Team",
        "pub struct Team { pub lead : Member , pub all : Vec < Member > }",
    );
    let three = krate.temp.path().join("src/routes/three.rs");
    let mut metadata = CollectedMetadata::new();
    metadata.structs = krate.structs(vec![user, team]);
    metadata.routes.push(
        serde_json::from_value(serde_json::json!({
            "method": "post", "path": "/three", "function_name": "three",
            "module_path": "routes::three", "file_path": three.display().to_string(),
        }))
        .unwrap(),
    );
    let storage = [StoredRouteInfo {
        fn_name: "three".to_string(),
        method: Some("post".to_string()),
        file_path: Some(three.display().to_string()),
        fn_sig_str:
            "async fn three (Json (body) : Json < UserModel >) -> Json < Vec < UserModel > >"
                .to_string(),
        ..Default::default()
    }];

    let doc =
        try_generate_openapi_doc_with_metadata(None, None, None, None, &metadata, None, &storage)
            .expect("the document builds");
    let json = serde_json::to_value(&doc).unwrap();
    let user = "#/components/schemas/User";
    let operation = &json["paths"]["/three"]["post"];
    let content = |part: &serde_json::Value| part["content"]["application/json"]["schema"].clone();
    assert_eq!(content(&operation["requestBody"])["$ref"], user);
    assert_eq!(
        content(&operation["responses"]["200"])["items"]["$ref"],
        user
    );
    let team = &json["components"]["schemas"]["Team"]["properties"];
    assert_eq!(team["lead"]["$ref"], user);
    assert_eq!(team["all"]["items"]["$ref"], user);

    // The key: the stored signature and the definition as resolved, which
    // follow the import the rename is written with.
    let all: Vec<&StructMetadata> = metadata.structs.iter().collect();
    let material = || {
        crate::schema_macro::file_cache::bump_epoch();
        crate::openapi_generator::shared_ident_key(&all, Some((&[three.as_path()], &storage)))
    };
    let first = material();
    let resolved =
        |material: &[String], text: &str| material.iter().any(|item| item.contains(text));
    assert!(
        resolved(&first, "Json < crate :: models :: User >"),
        "{first:?}"
    );
    assert!(
        resolved(&first, "pub lead : crate :: models :: User"),
        "{first:?}"
    );
    fs::write(&three, "use crate::a::Item as UserModel;\n").unwrap();
    let second = material();
    assert!(
        resolved(&second, "Json < crate :: a :: Item >"),
        "{second:?}"
    );
}
