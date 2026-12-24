//! Round-68 (R68-SM4-L2): every `sea_orm` reader takes a
//! `cfg_attr(p, sea_orm(..))` whose predicate is not statically false, as it
//! takes a plain `#[sea_orm(..)]`, and skips one that is statically false.

use rstest::rstest;
use syn::parse::Parser;

use super::*;

/// The named field `src` (an attribute list and a field).
fn field(src: &str) -> syn::Field {
    syn::Field::parse_named.parse_str(src).unwrap()
}

#[rstest]
#[case::belongs_to_from_read(
    "#[cfg_attr(all(), sea_orm(belongs_to, from = \"user_id\", to = \"id\"))] pub user: BelongsTo<X>",
    Some("user_id")
)]
#[case::belongs_to_from_gated_off(
    "#[cfg_attr(any(), sea_orm(belongs_to, from = \"user_id\"))] pub user: BelongsTo<X>",
    None
)]
fn belongs_to_from_reads_cfg_attr(#[case] src: &str, #[case] expected: Option<&str>) {
    let field = field(src);
    let from = extract_belongs_to_from_field(&SeaOrmAttrs::read(&field.attrs), &syn::Fields::Unit);
    assert_eq!(from.as_deref(), expected);
}

#[rstest]
#[case::primary_key_read("#[cfg_attr(all(), sea_orm(primary_key))] pub id: i32", true)]
#[case::primary_key_gated_off("#[cfg_attr(any(), sea_orm(primary_key))] pub id: i32", false)]
#[case::primary_key_undecided_counts(
    "#[cfg_attr(feature = \"r68_undecided\", sea_orm(primary_key))] pub id: i32",
    true
)]
fn primary_key_reads_cfg_attr(#[case] src: &str, #[case] expected: bool) {
    let field = field(src);
    assert_eq!(is_sea_orm_primary_key(&field.attrs), expected);
    assert_eq!(
        has_sea_orm_primary_key(&SeaOrmAttrs::read(&field.attrs), &field.ty, &|| 1),
        expected
    );
}

#[rstest]
#[case::default_value_read("#[cfg_attr(all(), sea_orm(default_value = 5))] pub n: i32", Some("5"))]
#[case::default_value_gated_off("#[cfg_attr(any(), sea_orm(default_value = 5))] pub n: i32", None)]
fn default_value_reads_cfg_attr(#[case] src: &str, #[case] expected: Option<&str>) {
    let field = field(src);
    assert_eq!(
        extract_sea_orm_default_value(&SeaOrmAttrs::read(&field.attrs)).as_deref(),
        expected
    );
}

#[rstest]
#[case::database_default_read(
    "#[cfg_attr(all(), sea_orm(default_expr = \"NOW()\"))] pub t: i32",
    true
)]
#[case::database_default_gated_off(
    "#[cfg_attr(any(), sea_orm(default_expr = \"NOW()\"))] pub t: i32",
    false
)]
fn database_default_reads_cfg_attr(#[case] src: &str, #[case] expected: bool) {
    let field = field(src);
    let sea_orm = SeaOrmAttrs::read(&field.attrs);
    assert_eq!(has_sea_orm_database_default(&sea_orm), expected);
}

/// A model whose two key fields are `a` (under `gate`) and `b`.
#[rstest]
#[case::gated_key_counts("all()", 2)]
#[case::gated_off_key_does_not_count("any()", 1)]
fn primary_key_count_reads_cfg_attr(#[case] gate: &str, #[case] expected: usize) {
    let text = format!(
        "pub struct Model {{ #[cfg_attr({gate}, sea_orm(primary_key))] pub a: i32, #[sea_orm(primary_key)] pub b: i32 }}"
    );
    let source: syn::ItemStruct = syn::parse_str(&text).unwrap();
    let sea_orm = SeaOrmAttrs::of_fields(&source.fields);
    assert_eq!(primary_key_count(&text, &source.fields, &sea_orm), expected);
}

/// Named fields of a `struct` item, for the key-count cases.
fn named_fields(source: &str) -> syn::Fields {
    let item: syn::ItemStruct = syn::parse_str(source).unwrap();
    item.fields
}

// R21-SM3-03 (round 21): a key a statically false `#[cfg]` removes is not
// counted; a `#[cfg]` twin under one name counts once; a tuple field has no
// name and counts none.
#[rstest]
#[case::one_key("pub struct M { #[sea_orm(primary_key)] pub id: i32 }", 1)]
#[case::inactive_key_not_counted(
    "pub struct M { #[sea_orm(primary_key)] pub id: i32, #[cfg(any())] #[sea_orm(primary_key)] pub legacy_key: i32 }",
    1
)]
#[case::active_second_key_counted(
    "pub struct M { #[sea_orm(primary_key)] pub id: i32, #[cfg(all())] #[sea_orm(primary_key)] pub legacy_key: i32 }",
    2
)]
#[case::cfg_twin_counts_once(
    "pub struct M { #[cfg(unix)] #[sea_orm(primary_key)] pub id: i32, #[cfg(not(unix))] #[sea_orm(primary_key)] pub id: i32 }",
    1
)]
// R31-SM4-L1: a key removed through `cfg_attr(p, cfg(q))` is not counted.
#[case::cfg_attr_inactive_key_not_counted(
    "pub struct M { #[sea_orm(primary_key)] pub id: i32, #[cfg_attr(all(), cfg(any()))] #[sea_orm(primary_key)] pub legacy_id: i32 }",
    1
)]
#[case::cfg_attr_active_key_counted(
    "pub struct M { #[sea_orm(primary_key)] pub id: i32, #[cfg_attr(all(), cfg(all()))] #[sea_orm(primary_key)] pub legacy_id: i32 }",
    2
)]
#[case::cfg_attr_only_key_removed(
    "pub struct M { #[cfg_attr(all(), cfg(any()))] #[sea_orm(primary_key)] pub id: i32 }",
    0
)]
#[case::tuple_field_counts_none("pub struct M(#[sea_orm(primary_key)] pub i32);", 0)]
fn primary_key_count_skips_statically_inactive_keys(#[case] source: &str, #[case] expected: usize) {
    let fields = named_fields(source);
    let sea_orm = SeaOrmAttrs::of_fields(&fields);
    assert_eq!(primary_key_count(source, &fields, &sea_orm), expected);
}
