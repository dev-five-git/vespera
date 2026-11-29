//! Tests of the "Available fields" listing ([`super::listing`]).

use quote::quote;

use super::*;

/// R28-SM4-L1: the "Available fields" listing omits a field a statically
/// false `cfg` removes.
#[test]
fn cfg_disabled_fields_are_left_out_of_the_listing() {
    let struct_def: syn::ItemStruct =
        syn::parse_str("pub struct S { #[cfg(any())] gone: i32, id: i32 }").unwrap();
    let ty: syn::Type = syn::parse2(quote!(S)).unwrap();
    let omit = Some(vec!["nope".to_string()]);
    let err = resolve_filter_names("omit", omit.as_ref(), &struct_def, "S", &ty)
        .unwrap_err()
        .to_string();
    assert!(err.contains("\"id\""), "{err}");
    assert!(!err.contains("gone"), "{err}");
}

/// R31-SM5-L3 / R32-SM5-L2: a field whose serde JSON name differs from its
/// Rust identifier is listed under both spellings, each one a valid entry
/// on its own (`user_name (userName)` was not accepted verbatim).
#[test]
fn listing_shows_the_json_name_where_it_differs() {
    let struct_def: syn::ItemStruct = syn::parse_str(
            "#[derive(serde::Serialize)] #[serde(rename_all = \"camelCase\")] pub struct S { user_name: i32, id: i32 }",
        )
        .unwrap();
    let ty: syn::Type = syn::parse2(quote!(S)).unwrap();
    let omit = Some(vec!["nope".to_string()]);
    let err = resolve_filter_names("omit", omit.as_ref(), &struct_def, "S", &ty)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("Available fields: [\"id\", \"userName\", \"user_name\"]"),
        "{err}"
    );
}

/// R32-SM5-L1: the listing leaves out a field serde does not serialize,
/// since `pick` / `omit` refuse its name (`serde does not serialize it`).
#[test]
fn listing_leaves_out_serde_skipped_fields() {
    let struct_def: syn::ItemStruct = syn::parse_str(
            "#[derive(serde::Serialize)] pub struct S { id: i32, #[serde(skip)] hidden: i32, #[serde(skip_serializing)] quiet: i32 }",
        )
        .unwrap();
    let ty: syn::Type = syn::parse2(quote!(S)).unwrap();
    let omit = Some(vec!["nope".to_string()]);
    let err = resolve_filter_names("omit", omit.as_ref(), &struct_def, "S", &ty)
        .unwrap_err()
        .to_string();
    assert!(err.contains("Available fields: [\"id\"]"), "{err}");
    // The skipped name is still refused with its own diagnostic.
    let hidden = Some(vec!["hidden".to_string()]);
    let err = resolve_filter_names("omit", hidden.as_ref(), &struct_def, "S", &ty)
        .unwrap_err()
        .to_string();
    assert!(err.contains("serde does not serialize it"), "{err}");
}

/// R33-SM5-V1: `a` is serialized as `b`, but `b` names field `b` (the
/// Rust identifier wins), so the JSON name `b` of `a` is marked as
/// shadowed in the listing instead of reading as a plain `b`. `z` (the
/// JSON name of `b`) is an ordinary entry.
#[test]
fn listing_marks_a_json_name_shadowed_by_another_rust_ident() {
    let struct_def: syn::ItemStruct = syn::parse_str(
            "#[derive(serde::Serialize)] pub struct S { #[serde(rename = \"b\")] a: i32, #[serde(rename = \"z\")] b: i32 }",
        )
        .unwrap();
    let ty: syn::Type = syn::parse2(quote!(S)).unwrap();
    let omit = Some(vec!["nope".to_string()]);
    let err = resolve_filter_names("omit", omit.as_ref(), &struct_def, "S", &ty)
        .unwrap_err()
        .to_string();
    assert!(
            err.contains(
                "Available fields: [\"a\", \"b\", \"b (JSON name of `a`, shadowed by field `b`)\", \"z\"]"
            ),
            "{err}"
        );
    // The selection itself is unchanged: `b` is field `b`, `z` is its JSON
    // name, and `a` (the field the marked entry names) is still `a`.
    let picked = Some(vec!["b".to_string()]);
    let rust = resolve_filter_names("pick", picked.as_ref(), &struct_def, "S", &ty).unwrap();
    assert_eq!(rust, HashSet::from(["b".to_string()]));
}

/// R34-SM5-1: a `#[cfg]` twin's JSON name (its own Rust ident) is listed
/// plainly, not as shadowed by its sibling twin. Both twins are active
/// here, so the `other.rust != field.rust` guard is what keeps `id` from
/// reading as shadowed.
#[test]
fn cfg_twin_is_not_listed_as_shadowed() {
    let parsed: syn::ItemStruct =
        syn::parse_str("struct User { #[cfg(all())] id: i32, #[cfg(all())] id: i64 }").unwrap();
    assert_eq!(
        listed_source_field_names(&parsed),
        HashSet::from(["id".to_string()])
    );
}

/// R50-SM5-V1: a JSON name that two serialized fields share is refused as
/// ambiguous by `pick` / `omit`, so the listing marks it (once per field) instead
/// of listing it as a plain spelling of either one.
#[test]
fn listing_marks_a_json_name_shared_by_two_fields() {
    let struct_def: syn::ItemStruct = syn::parse_str(
        "#[derive(serde::Serialize)] pub struct S { #[serde(rename = \"v\")] x: i32, #[serde(rename = \"v\")] y: i32, id: i32 }",
    )
    .unwrap();
    let ty: syn::Type = syn::parse2(quote!(S)).unwrap();
    let omit = Some(vec!["nope".to_string()]);
    let err = resolve_filter_names("omit", omit.as_ref(), &struct_def, "S", &ty)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains(
            "Available fields: [\"id\", \"v (JSON name of `x`, also of `y`: ambiguous)\", \"v (JSON name of `y`, also of `x`: ambiguous)\", \"x\", \"y\"]"
        ),
        "{err}"
    );
    // The refusal the listing describes is the one `pick` gives the name.
    let picked = Some(vec!["v".to_string()]);
    let err = resolve_filter_names("pick", picked.as_ref(), &struct_def, "S", &ty)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("is the JSON name of more than one field"),
        "{err}"
    );
}

/// R51-SM5-L1: a JSON name that a serialized field's Rust identifier holds
/// resolves to that field first (`field_selection::select`), so the listing
/// lists it plainly; the other field's spelling is the one marked as shadowed,
/// not both as ambiguous.
#[test]
fn listing_does_not_mark_a_json_name_a_rust_identifier_holds() {
    let parsed: syn::ItemStruct = syn::parse_str(
        "#[derive(serde::Serialize)] pub struct S { name: i32, #[serde(rename = \"name\")] label: i32, id: i32 }",
    )
    .unwrap();
    assert_eq!(
        listed_source_field_names(&parsed),
        HashSet::from([
            "id".to_string(),
            "label".to_string(),
            "name".to_string(),
            "name (JSON name of `label`, shadowed by field `name`)".to_string(),
        ])
    );
}

/// R55-SM5-L1 (A): a JSON name `r#type` is the Rust identifier `type` to
/// `field_selection::select` (it drops the `r#`), so the listing marks it as
/// shadowed by the `type` field rather than listing it as a plain spelling.
/// `pick` of the same name selects that `type` field.
#[test]
fn raw_json_name_shadowed_by_a_rust_type_field_is_marked() {
    let struct_def: syn::ItemStruct = syn::parse_str(
        "#[derive(serde::Serialize)] pub struct S { #[serde(rename = \"r#type\")] kind: i32, r#type: i32, id: i32 }",
    )
    .unwrap();
    let ty: syn::Type = syn::parse2(quote!(S)).unwrap();
    let omit = Some(vec!["nope".to_string()]);
    let err = resolve_filter_names("omit", omit.as_ref(), &struct_def, "S", &ty)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("\"r#type (JSON name of `kind`, shadowed by field `type`)\""),
        "{err}"
    );
    assert!(!err.contains("\"r#type\""), "{err}");
    let picked = Some(vec!["r#type".to_string()]);
    let rust = resolve_filter_names("pick", picked.as_ref(), &struct_def, "S", &ty).unwrap();
    assert_eq!(rust, HashSet::from(["type".to_string()]));
}

/// R55-SM5-L1 (A, control): a raw JSON name with no Rust `type` field beside
/// it is no shadow, so it is listed plainly, as its own field's spelling.
#[test]
fn raw_json_name_without_a_rust_type_field_is_listed_plainly() {
    let struct_def: syn::ItemStruct = syn::parse_str(
        "#[derive(serde::Serialize)] pub struct S { #[serde(rename = \"r#type\")] kind: i32, id: i32 }",
    )
    .unwrap();
    let ty: syn::Type = syn::parse2(quote!(S)).unwrap();
    let omit = Some(vec!["nope".to_string()]);
    let err = resolve_filter_names("omit", omit.as_ref(), &struct_def, "S", &ty)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("Available fields: [\"id\", \"kind\", \"r#type\"]"),
        "{err}"
    );
}
