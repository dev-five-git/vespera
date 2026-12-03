//! R65-SM3-B3-L1: an adapter's generated `From<Model>` reads only fields the
//! related model has and the call site can read; anything else is refused at
//! the adapter, not left as a raw `E0609` / `E0616` in the macro output.

use std::collections::HashMap;

use quote::quote;

use super::*;
use crate::metadata::StructMetadata;
use crate::schema_macro::seaorm::RelationFieldInfo;
use crate::schema_macro::set_test_call_site_module;

/// A crate whose related `models/user.rs` is `user`.
fn user_crate(user: &str) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    let models = dir.path().join("src").join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("user.rs"), user).unwrap();
    dir
}

fn user_relation() -> RelationFieldInfo {
    RelationFieldInfo {
        field_name: syn::Ident::new("user", proc_macro2::Span::call_site()),
        relation_type: "HasOne".to_string(),
        schema_path: quote!(crate::models::user::Schema),
        is_optional: true,
        inline_type_info: None,
        relation_enum: None,
        fk_column: None,
        fk_optional: true,
        fk_to: None,
        via_rel: None,
        adapter: false,
    }
}

/// The helpers of the `UserInArticle` adapter (`dto`) of the crate `dir`, for
/// a call site in `crate::routes`: the generated text, or its error.
fn adapter(dir: &tempfile::TempDir, dto: &str) -> syn::Result<String> {
    let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let _call_site = set_test_call_site_module("crate::routes");
    let storage = HashMap::from([(
        "UserInArticle".to_string(),
        StructMetadata::new("UserInArticle".to_string(), dto.to_string()),
    )]);
    maybe_generate_same_file_relation_override(
        &syn::Ident::new("ArticleResponse", proc_macro2::Span::call_site()),
        "user",
        &syn::Ident::new("UserInArticle", proc_macro2::Span::call_site()),
        &user_relation(),
        &storage,
        true,
    )
    .map(|(_, helpers)| helpers.to_string())
}

/// A DTO field the related model does not have is refused at the adapter,
/// naming the field (the `source.name` read of `From<Model>` would not compile).
#[test]
fn adapter_field_the_model_lacks_is_refused() {
    let dir = user_crate("pub struct Model {\n    pub id: i32,\n}\n");
    let error = adapter(
        &dir,
        "pub struct UserInArticle { pub id: i32, pub name: String }",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("has no field `name`"), "{error}");
    assert!(error.contains("UserInArticle"), "{error}");
}

/// A model field the call site cannot read (private to `models::user`) is
/// refused at the adapter, not left to `E0616` in the generated read.
#[test]
fn adapter_field_the_call_site_cannot_read_is_refused() {
    let dir = user_crate("pub struct Model {\n    pub id: i32,\n    secret: String,\n}\n");
    let error = adapter(
        &dir,
        "pub struct UserInArticle { pub id: i32, pub secret: String }",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("`secret`"), "{error}");
    assert!(error.contains("not readable"), "{error}");
}

/// The fields the model has and the call site reads are accepted.
#[test]
fn adapter_fields_of_the_model_are_accepted() {
    let dir = user_crate("pub struct Model {\n    pub id: i32,\n    pub name: String,\n}\n");
    let helpers = adapter(
        &dir,
        "pub struct UserInArticle { pub id: i32, pub name: String }",
    );
    assert!(helpers.is_ok(), "{helpers:?}");
}

/// R66-S3-M1: a DTO field a known-false `cfg` removes is not read by the
/// generated `From`, so a model that lacks it is accepted; with the feature on
/// the field is read and the missing model field is still refused.
#[test]
fn adapter_field_cfg_removed_from_the_dto_is_not_checked() {
    let dir = user_crate(
        "pub struct Model {
    pub id: i32,
}
",
    );
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc
--crate-name
x
",
    );
    let helpers = adapter(
        &dir,
        "pub struct UserInArticle { pub id: i32, #[cfg(feature = \"pg\")] pub extra: String }",
    );
    assert!(helpers.is_ok(), "{helpers:?}");
}

#[test]
fn adapter_field_cfg_on_in_the_dto_is_still_checked() {
    let dir = user_crate(
        "pub struct Model {
    pub id: i32,
}
",
    );
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc
--crate-name
x
--cfg
feature=\"pg\"",
    );
    let error = adapter(
        &dir,
        "pub struct UserInArticle { pub id: i32, #[cfg(feature = \"pg\")] pub extra: String }",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("has no field `extra`"), "{error}");
}

/// A related type that is not a path (`[u8; 2]`) names no model, so the
/// adapter check leaves it to rustc (R65-SM3-B3-L1).
#[test]
fn a_non_path_related_type_names_no_model() {
    let array: syn::Type = syn::parse_str("[u8; 2]").unwrap();
    assert!(related_model_struct(&array).is_none());
}
