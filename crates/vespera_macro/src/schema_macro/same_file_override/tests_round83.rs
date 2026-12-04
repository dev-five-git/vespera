//! Round 83 (R83-SM3-L1): a raw identifier as the last segment of a relation's
//! schema path (`super::x::r#type`) keeps its `r#` prefix through the
//! `Schema` -> `Model` rename, which `Ident::new` refused (a proc-macro panic).

use super::*;

/// R83-SM3-L1: a keyword-named entity (`r#type`) with no `Schema` suffix is
/// renamed to the same raw ident instead of panicking the proc macro.
#[test]
fn related_model_type_keeps_a_raw_keyword_segment_raw() {
    let ty = related_model_type_from_schema_path(&quote!(super::x::r#type))
        .expect("a raw keyword path resolves to a model type");
    assert_eq!(
        quote!(#ty).to_string(),
        quote!(super::x::r#type).to_string()
    );
}

/// R83-SM3-L1: a raw `…Schema` ident is renamed to its `…Model` twin with the
/// `r#` prefix dropped, so the rebuilt ident is a plain identifier.
#[test]
fn related_model_type_renames_a_raw_schema_ident() {
    let ty = related_model_type_from_schema_path(&quote!(crate::models::r#UserSchema))
        .expect("a raw schema path resolves to a model type");
    assert_eq!(
        quote!(#ty).to_string(),
        quote!(crate::models::UserModel).to_string(),
    );
}

/// R83-SM3-L1: the explicit-adapter path reaches the same rename through a
/// relation whose entity is keyword-named (`HasOne<super::x::r#type>`).
#[test]
fn explicit_adapter_model_type_accepts_a_keyword_named_entity() {
    let rel_info = RelationFieldInfo {
        field_name: syn::Ident::new("owner", proc_macro2::Span::call_site()),
        relation_type: "HasOne".to_string(),
        schema_path: quote!(super::x::r#type),
        is_optional: true,
        inline_type_info: None,
        relation_enum: None,
        fk_column: None,
        fk_optional: true,
        fk_to: None,
        via_rel: None,
        adapter: false,
    };
    let adapter = syn::Ident::new("Owner", proc_macro2::Span::call_site());
    let ty = explicit_adapter_model_type("owner", &adapter, "Owner", &rel_info)
        .expect("a keyword-named entity resolves to its model type");
    assert_eq!(
        quote!(#ty).to_string(),
        quote!(super::x::r#type).to_string()
    );
}
