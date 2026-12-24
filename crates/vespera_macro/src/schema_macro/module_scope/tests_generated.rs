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
    let found = generated_dto(&syn::parse_str(item).unwrap());
    let found = found.as_ref().map(|(dto, prefix)| (&**dto, &**prefix));
    assert_eq!(found, expected);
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
