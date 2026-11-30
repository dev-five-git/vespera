//! Round-60 same-file adapter fix: under a DTO container `default` serde fills a
//! `skip` / `skip_deserializing` field from the container's value, so such a
//! field of a non-`Default` type gets no `Default` check (R60-SM5-L1).

use super::*;

/// R60-SM5-L1: `#[serde(default)]` on the DTO fills the skipped `secret` from
/// the DTO's `Default`, so `Secret` needs no check; a field-level bare `default`
/// still wins over the container and keeps its check.
#[test]
fn container_default_fills_a_skipped_field_without_a_default_check() {
    let dto: syn::ItemStruct = syn::parse_str(
        "#[serde(default)] pub struct ArticleAuthor { pub id: i32, \
         #[serde(skip)] pub secret: Secret, #[serde(default)] pub control: Control }",
    )
    .unwrap();
    let fields: Vec<&syn::Field> = dto.fields.iter().collect();
    let proxy_ident = syn::Ident::new("__VesperaProxy", proc_macro2::Span::call_site());
    let (_body, items) = deserialize_items(&dto.ident, &proxy_ident, &fields, &dto_serde(&dto));
    let items = items.to_string();
    assert!(
        !items.contains("assert_default :: < Secret >"),
        "container default must fill the skipped field: {items}"
    );
    assert!(
        items.contains("assert_default :: < Control >"),
        "bare field default control lost its check: {items}"
    );
}
