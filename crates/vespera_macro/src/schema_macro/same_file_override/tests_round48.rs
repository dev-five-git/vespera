//! Round-48 same-file adapter fixes: a nested `cfg_attr(q, ..)` under a
//! `cfg_attr(p, ..)` is read under `all(p, q)` by every reader of the DTO's
//! attributes (the proxy's serde copy, the conversion keys, the derive check,
//! the schema name and the undecided-predicate refusal), not only by the
//! unresolved-path scan (R48-SM3-L1).

use super::adapter_ref::schema_ref_name;
use super::derives::derives_schema;
use super::*;

fn dto(source: &str) -> syn::ItemStruct {
    syn::parse_str(source).unwrap()
}

/// The proxy copy of one field keeps its `serde` items under the predicate
/// they are read under, one `cfg_attr` per predicate. Items it cannot read
/// (a bare `serde`, an unparseable list) and non-serde items contribute
/// nothing.
#[test]
fn proxy_copy_groups_items_per_predicate_and_skips_the_rest() {
    let item = dto(
        "struct Dto { #[cfg_attr(all(), serde(rename = \"uid\"), serde(default))] #[cfg_attr(all(), schema(description = \"x\"), serde(alias = \"id\"))] #[cfg_attr(all(), serde)] #[cfg_attr(all(), serde(= 1))] pub user_id: i32 }",
    );
    let field = item.fields.iter().collect::<Vec<_>>();
    let proxy = proxy_fields(&field)
        .into_iter()
        .map(|tokens| tokens.to_string())
        .collect::<String>();
    assert!(proxy.contains("rename"), "{proxy}");
    assert!(proxy.contains("default"), "{proxy}");
    assert!(proxy.contains("alias"), "{proxy}");
    assert!(!proxy.contains("description"), "{proxy}");
    // Both `all()` attributes of the field share one `cfg_attr`.
    assert_eq!(proxy.matches("cfg_attr").count(), 1, "{proxy}");
}

/// `#[cfg_attr(all(), cfg_attr(all(), serde(rename = "uid")))]` reaches the
/// proxy's copy of the field (the wrapper deserialized `user_id` before, so
/// the payload failed).
#[test]
fn nested_cfg_attr_serde_rename_reaches_the_proxy_field() {
    let item = dto(
        "struct Dto { #[cfg_attr(all(), cfg_attr(all(), serde(rename = \"uid\")))] pub user_id: i32 }",
    );
    let field = item.fields.iter().collect::<Vec<_>>();
    let proxy = proxy_fields(&field)
        .into_iter()
        .map(|tokens| tokens.to_string())
        .collect::<String>();
    assert!(proxy.contains("rename"), "{proxy}");
}

/// A nested `from` under an active outer predicate is the DTO's conversion.
#[test]
fn nested_cfg_attr_conversion_key_is_honoured() {
    let item = dto(
        "#[cfg_attr(all(), cfg_attr(all(), serde(try_from = \"Raw\")))] struct Dto { id: i32 }",
    );
    let serde = dto_serde(&item);
    assert!(serde.convert_from.is_some_and(|(try_from, _)| try_from));
}

/// The nested `derive(vespera::Schema)` counts; a nested false one does not.
#[test]
fn nested_cfg_attr_derive_is_read_under_the_combined_predicate() {
    let derived =
        dto("#[cfg_attr(all(), cfg_attr(all(), derive(vespera::Schema)))] struct S { id: i32 }");
    assert!(derives_schema(&derived.attrs));
    let gated_off =
        dto("#[cfg_attr(all(), cfg_attr(any(), derive(vespera::Schema)))] struct S { id: i32 }");
    assert!(!derives_schema(&gated_off.attrs));
}

/// The nested `schema(name = ..)` names the component when both predicates
/// are statically active.
#[test]
fn nested_cfg_attr_schema_name_is_read_under_the_combined_predicate() {
    let active =
        dto("#[cfg_attr(all(), cfg_attr(all(), schema(name = \"Named\")))] struct Dto { id: i32 }");
    assert_eq!(schema_ref_name(None, &active, "Dto"), "Named");
    let inactive =
        dto("#[cfg_attr(all(), cfg_attr(any(), schema(name = \"Named\")))] struct Dto { id: i32 }");
    assert_eq!(schema_ref_name(None, &inactive, "Dto"), "Dto");
}

/// An undecided nested predicate that sets a schema name is refused, like a
/// top-level undecided one; a combined-false one is not.
#[test]
fn nested_undecided_cfg_attr_naming_is_refused() {
    let ident: syn::Ident = syn::parse_quote!(Adapter);
    let undecided =
        dto("#[cfg_attr(all(), cfg_attr(unix, schema(name = \"Named\")))] struct Dto { id: i32 }");
    assert!(adapter_ref::reject_undecided_cfg_attr("field", &ident, &undecided).is_err());
    let false_outer =
        dto("#[cfg_attr(any(), cfg_attr(unix, schema(name = \"Named\")))] struct Dto { id: i32 }");
    assert!(adapter_ref::reject_undecided_cfg_attr("field", &ident, &false_outer).is_ok());
}
