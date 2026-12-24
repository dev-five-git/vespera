//! The default a field's type gives it is the one its spelling has in the module
//! that declares the struct, and most of them are told without that module.

use rstest::rstest;
use serde_json::json;

use super::*;
use crate::metadata::StructMetadata;
use crate::schema_macro::{
    file_cache::{bump_epoch, facet_parses},
    storage_module_path,
};

/// The default of the type `ty` of a field of the `struct S` of `file`, and
/// whether a file was parsed to tell it.
fn default_in(file: &str, ty: &str) -> (Option<serde_json::Value>, bool) {
    let dir = tempfile::tempdir().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "mod own; mod types;").unwrap();
    let types = "pub struct Vec; pub type Day = chrono::NaiveDate; pub use uuid::Uuid;";
    std::fs::write(src.join("types.rs"), types).unwrap();
    let own = src.join("own.rs");
    std::fs::write(&own, file).unwrap();
    bump_epoch();
    let name = file.find("struct S").map_or(0, |at| at + "struct ".len());
    let meta = StructMetadata::new("S".to_owned(), String::new())
        .with_source_identity(format!("{}::S@1:{name}", own.display()));
    let ty: syn::Type = syn::parse_str(ty).unwrap();
    let before = facet_parses();
    let default = OwnTypes::of(&meta).default_of(&ty);
    let parsed = facet_parses() != before;
    // What the module of the struct says, whoever is asked.
    let module = storage_module_path(&meta).unwrap();
    assert_eq!(default, utils_get_type_default(&ty, &module));
    (default, parsed)
}

/// A name the file of the struct leaves alone is what it is anywhere: no file
/// is parsed for it. One the file binds, or may, is looked up in its module.
#[rstest]
#[case::list("struct S;", "Vec<Status>", Some(json!([])), false)]
#[case::optional("use serde::Serialize; struct S;", "Option<u8>", Some(json!(null)), false)]
#[case::flag("mod m { use super::*; } struct S;", "bool", Some(json!(false)), false)]
#[case::raw("struct S;", "r#String", None, false)]
#[case::path("struct S;", "std::collections::HashMap<String, u8>", Some(json!({})), false)]
#[case::crate_path("struct S;", "chrono::NaiveDate", Some(json!("1970-01-01")), false)]
#[case::no_path("struct S;", "(u8, u8)", None, false)]
#[case::own_list("use crate::types::Vec; struct S;", "Vec", None, true)]
#[case::own_crate("mod chrono {} struct S;", "chrono::NaiveDate", None, true)]
#[case::may_be_own("use crate::types::*; struct S;", "Vec", None, true)]
#[case::alias("use crate::types::Day; struct S;", "Day", Some(json!("1970-01-01")), true)]
#[case::re_export("struct S;", "crate::types::Uuid",
    Some(json!("00000000-0000-0000-0000-000000000000")), true)]
#[case::own_date("macros! { struct Date; } struct S;", "Date", Some(json!("1970-01-01")), true)]
#[case::not_placed("make! {}", "bool", Some(json!(false)), true)]
fn the_default_of_a_type_where_it_is_written(
    #[case] file: &str,
    #[case] ty: &str,
    #[case] default: Option<serde_json::Value>,
    #[case] parsed: bool,
) {
    assert_eq!(default_in(file, ty), (default, parsed));
}

/// A struct whose place is not known (`@tokens:..`, no identity) has the
/// defaults of its spellings.
#[test]
fn a_struct_without_a_place_has_the_defaults_of_its_spellings() {
    let ty: syn::Type = syn::parse_quote!(Vec<u8>);
    let meta = StructMetadata::new("S".to_owned(), String::new());
    assert_eq!(OwnTypes::of(&meta).default_of(&ty), Some(json!([])));
    for identity in [
        "own.rs::S@tokens:00ff",
        "own.rs::S@1",
        "own.rs@1:2",
        "own.rs",
    ] {
        let meta = meta.clone().with_source_identity(identity.to_owned());
        assert_eq!(
            OwnTypes::of(&meta).default_of(&ty),
            Some(json!([])),
            "{identity}"
        );
    }
}
