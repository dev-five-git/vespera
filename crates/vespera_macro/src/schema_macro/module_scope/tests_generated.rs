//! The types a `schema_type!` item writes into its module: no file shows them.

use rstest::rstest;

use super::module_items::generated_dto;
use super::*;
use crate::schema_macro::type_utils::resolve_type_to_absolute_path;

#[rstest]
#[case::plain("schema_type!(UserDto from crate::User);", Some(("UserDto", "UserDto_")))]
#[case::by_path("vespera::schema_type! { Dto from User, pick = [\"id\"] }", Some(("Dto", "Dto_")))]
#[case::named("schema_type!(Schema from Model, name = \"User\");", Some(("Schema", "User_")))]
#[case::unsafe_name("schema_type!(Dto from User, name = \"a.b\");", Some(("Dto", "a_u2e_b_")))]
#[case::raw("schema_type!(r#type from User);", Some(("type", "type_")))]
#[case::a_field_called_name(
    "schema_type!(Dto from User, rename = [(\"name\", \"title\")], add = [(\"name\": String)]);",
    Some(("Dto", "Dto_"))
)]
#[case::other_macro("println!(\"name\");", None)]
#[case::no_dto("schema_type!();", None)]
#[case::no_macro("struct Dto;", None)]
fn a_schema_type_item_writes_a_dto(#[case] item: &str, #[case] expected: Option<(&str, &str)>) {
    let found = generated_dto(&syn::parse_str(item).unwrap(), 0);
    let found = found.as_ref();
    let names = found.map(|dto| (&*dto.name, &*dto.inline_types));
    assert_eq!(names, expected);
}

/// The input a relation reads of its target's DTO: what stands between the macro's
/// braces, wherever the item stands in its file and whatever stands around it.
#[rstest]
#[case::plain("", "\n")]
#[case::carriage_returns("", "\r\n")]
#[case::byte_order_mark("\u{feff}", "\n")]
#[case::shebang("#!/usr/bin/env 한글\n", "\n")]
fn the_input_of_a_generated_dto_is_read_where_it_is_written(
    #[case] head: &str,
    #[case] newline: &str,
) {
    let source = "//! Docs, 한글.
#[cfg(any())] schema_type!(Dto from Dropped);
pub struct Model { pub id: i32 }
/* why */ vespera::schema_type! { Dto from Model, /* é */ omit = [\"id\"] } fn after() {}
schema_type!(r#type from self::Model, add = [(\"note\": Option<String>)]);
#[cfg(feature = \"x\")] schema_type!(Twin from Model);
#[cfg(not(feature = \"x\"))] schema_type!(Twin from Other);
pub mod inner { schema_type![Nested from super::Model]; }"
        .replace('\n', newline);
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "pub mod models;").unwrap();
    let models = dir.path().join("src/models.rs");
    std::fs::write(models, format!("{head}{source}")).unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    file_cache::bump_epoch();
    let input = |module: &str, dto| {
        let module: Vec<String> = module.split("::").map(str::to_string).collect();
        dto_input(&module, dto)
    };
    let models = |dto| input("crate::models", dto);
    assert_eq!(
        models("Dto").as_deref().map(str::trim),
        Some("Dto from Model, /* é */ omit = [\"id\"]")
    );
    let raw = "r#type from self::Model, add = [(\"note\": Option<String>)]";
    assert_eq!(models("r#type").as_deref(), Some(raw));
    assert_eq!(models("type").as_deref(), Some(raw));
    assert_eq!(models("Twin").as_deref(), Some("Twin from Model"));
    let nested = input("models::inner", "Nested");
    assert_eq!(nested.as_deref(), Some("Nested from super::Model"));
    // A struct of the file, a DTO of another module, a module that is not there.
    for (module, none) in [
        ("crate::models", "Model"),
        ("crate::models", "Nested"),
        ("crate::nowhere", "Dto"),
    ] {
        assert_eq!(input(module, none), None, "{none}");
    }
}

/// A field typed with such a DTO, in a module whose one external glob import
/// used to be asked for the name (`sea_orm::UserDto`: E0425), or in one that
/// imports the DTO's module with a glob.
#[rstest]
#[case::dto("crate::dto", "UserDto", "crate :: dto :: UserDto")]
#[case::inline_relation_type("crate::dto", "User_memos", "crate :: dto :: User_memos")]
#[case::adapter(
    "crate::dto",
    "__Vespera4_User_memo_Relation",
    "crate :: dto :: __Vespera4_User_memo_Relation"
)]
#[case::compiled_out("crate::dto", "Off", "sea_orm :: Off")]
#[case::not_written_here("crate::dto", "Other_item", "sea_orm :: Other_item")]
#[case::through_a_glob("crate::page", "UserDto", "crate :: dto :: UserDto")]
#[case::raw("crate::dto", "r#type", "crate :: dto :: r#type")]
#[case::inline_relation_type_of_a_raw_dto("crate::dto", "type_Memos", "crate :: dto :: type_Memos")]
#[case::raw_through_a_glob("crate::page", "r#type", "crate :: dto :: r#type")]
#[case::in_a_gated_module("crate::gated", "Active", "crate :: gated :: Active")]
#[case::in_a_compiled_out_module("crate::gated", "Gone", "sea_orm :: Gone")]
fn a_generated_type_resolves_to_its_module(
    #[case] module: &str,
    #[case] name: &str,
    #[case] expected: &str,
) {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    for (file, content) in [
        (
            "lib.rs",
            "pub mod dto;\npub mod page;\n\
             #[cfg(any())]\npub mod gated { use sea_orm::*; schema_type!(Gone from crate::User); }\n\
             #[cfg(not(any()))]\npub mod gated { use sea_orm::*; schema_type!(Active from crate::User); }",
        ),
        (
            "dto.rs",
            "use sea_orm::*;\nschema_type!(UserDto from crate::User, name = \"User\");\n#[cfg(any())]\nschema_type!(Off from crate::User);\nschema_type!(r#type from crate::User);",
        ),
        ("page.rs", "use crate::dto::*;"),
    ] {
        std::fs::write(dir.path().join("src").join(file), content).unwrap();
    }
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    file_cache::bump_epoch();
    let module: Vec<String> = module.split("::").map(str::to_string).collect();
    let ty: syn::Type = syn::parse_str(name).unwrap();
    assert_eq!(
        resolve_type_to_absolute_path(&ty, &module).to_string(),
        expected
    );
}
