use crate::gather::Gather as _;
use crate::tree_walk::nested_meta;
use syn::ext::IdentExt;
use vespera_core::schema::{Schema, SchemaRef, SchemaType};

use super::{
    super::{
        request_view::{current_side, in_request_view},
        serde_attrs::{SerdeEnumRepr, SerdeKeys, SerdeSide},
    },
    representations::tag_value_schema,
    variant::WireVariant,
};

/// The string schema with enum values of a simple enum (all unit `variants`).
///
/// In the request view a `#[serde(other)]` variant makes serde accept ANY
/// string (an unknown name deserializes as that variant), and each variant
/// also accepts its `#[serde(alias)]` names. The response view lists the
/// serialized names only (the `other` variant writes its own name).
///
/// serde_json would also read a unit variant from the map form
/// `{"Red": null}`; the request view deliberately leaves it out here (unlike
/// a mixed enum, see `representations::parse_externally_tagged_enum`): an
/// all-unit enum is also a query / path / form / map-key value, where only
/// the string is readable, and listing the map form would give every such
/// enum a separate `{Name}Input` component for an input no client sends.
pub(super) fn parse_unit_enum_to_schema(
    variants: &[WireVariant<'_>],
    description: Option<String>,
    rename_all: Option<&str>,
) -> Schema {
    let request = in_request_view();
    let mut enum_values = Vec::with_capacity(variants.len());
    let mut catch_all = false;

    for variant in variants {
        if request && variant.is_other() {
            catch_all = true;
            continue;
        }
        enum_values.extend(
            variant
                .wire_names(rename_all)
                .into_iter()
                .map(serde_json::Value::String),
        );
    }

    // Only the catch-all is readable: any string.
    if catch_all && enum_values.is_empty() {
        return Schema {
            description,
            ..Schema::string()
        };
    }
    if catch_all {
        return Schema {
            description,
            one_of: Some(vec![
                SchemaRef::Inline(Box::new(Schema {
                    r#enum: Some(enum_values.clone()),
                    ..Schema::string()
                })),
                SchemaRef::Inline(Box::new(other_tag_schema(enum_values))),
            ]),
            ..Schema::default()
        };
    }

    Schema {
        schema_type: Some(SchemaType::String),
        description,
        // Never empty: an enum without emitted variants is `{not: {}}`
        // (see `parse_enum_to_schema`).
        r#enum: Some(enum_values),
        ..Schema::string()
    }
}

/// `{type: string, not: {enum: known}}` — the names a `#[serde(other)]`
/// variant is deserialized from (any string when no other name is known: an
/// empty `enum` is not valid JSON Schema).
pub(super) fn other_tag_schema(known: Vec<serde_json::Value>) -> Schema {
    if known.is_empty() {
        return Schema::string();
    }
    Schema {
        not: Some(SchemaRef::Inline(Box::new(Schema {
            r#enum: Some(known),
            ..Schema::default()
        }))),
        ..Schema::string()
    }
}

/// Whether the enum derives `serde_repr`'s impl for `side`:
/// `Serialize_repr` (serialize) / `Deserialize_repr` (deserialize), by any
/// path (`serde_repr::Serialize_repr`).
///
/// `#[derive(Schema)]` cannot see derives listed in its own `#[derive(..)]`
/// attribute, so it copies them from the source file into the stored
/// definition (see `schema_impl::serde_repr::with_serde_repr_derives`).
pub fn derives_serde_repr(attrs: &[syn::Attribute], side: SerdeSide) -> bool {
    let wanted = match side {
        SerdeSide::Serialize => "Serialize_repr",
        SerdeSide::Deserialize => "Deserialize_repr",
    };
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("derive"))
        .any(|attr| {
            let mut found = false;
            let _ = nested_meta(attr, &mut |meta| {
                found |= meta
                    .path
                    .segments
                    .last()
                    .is_some_and(|seg| seg.ident.unraw() == wanted);
                Ok(())
            });
            found
        })
}

/// A `serde_repr` enum on the current side is its integer discriminant:
/// `{type: integer, enum: [..]}`. Explicit discriminants are taken literally
/// (`= 3`, `= -1`), implicit ones count up from the previous variant (`0`
/// for the first). serde attributes (`rename`, `skip`) do not apply, except
/// `#[serde(other)]`, which makes the request view accept any integer. A
/// discriminant that is not an integer literal (`= BASE + 1`) cannot be
/// evaluated here, so the schema is `{type: integer}` bounded by the
/// `#[repr(..)]` integer type where that range is exact in a JSON number (see
/// [`integer_range`]): `Deserialize_repr` rejects every value outside it, and
/// the bounds are a superset of the real discriminants.
pub(super) fn parse_serde_repr_enum(
    enum_item: &syn::ItemEnum,
    description: Option<String>,
) -> Option<Schema> {
    // An enum without variants has no value on any side: the general path
    // documents it as `{not: {}}` (an integer schema would accept every value).
    if !derives_serde_repr(&enum_item.attrs, current_side())
        || enum_item.variants.is_empty()
        || !enum_item
            .variants
            .iter()
            .all(|variant| matches!(variant.fields, syn::Fields::Unit))
    {
        return None;
    }
    // `Deserialize_repr` reads any unknown discriminant as the
    // `#[serde(other)]` variant, so every integer is accepted.
    if in_request_view()
        && enum_item
            .variants
            .iter()
            .any(super::variant::is_other_variant)
    {
        return Some(Schema {
            description,
            ..Schema::integer()
        });
    }
    let mut next = Some(0_i128);
    let mut values = Some(Vec::with_capacity(enum_item.variants.len()));
    for variant in &enum_item.variants {
        let value = variant
            .discriminant
            .as_ref()
            .map_or(next, |(_, expr)| integer_literal(expr));
        next = value.and_then(|value| value.checked_add(1));
        match (value.and_then(json_integer), values.as_mut()) {
            (Some(json), Some(list)) => list.push(json),
            _ => values = None,
        }
    }
    // Without the discriminant list the `#[repr]` width is the only bound.
    let bounds = if values.is_none() {
        repr_range(&enum_item.attrs)
    } else {
        None
    };
    Some(Schema {
        description,
        r#enum: values.filter(|values| !values.is_empty()),
        minimum: bounds.and_then(|(low, _)| low),
        maximum: bounds.and_then(|(_, high)| high),
        ..Schema::integer()
    })
}

/// The schema the names of a map match whose keys are `enum_item`, with the
/// container `keys`: the `component` of the enum when it is one of strings, the
/// text of its discriminants when it is a `serde_repr` one. `None` for an enum
/// that is no string on the current side: serde_json refuses to write it as a
/// key.
pub(in crate::parser::schema) fn map_key_names(
    enum_item: &syn::ItemEnum,
    keys: &SerdeKeys,
    component: impl FnOnce() -> SchemaRef,
) -> Option<SchemaRef> {
    if let Some(repr) = parse_serde_repr_enum(enum_item, None) {
        let names = repr.r#enum?.iter().map(ToString::to_string).into_list();
        return Some(SchemaRef::Inline(Box::new(tag_value_schema(names))));
    }
    let of_strings = matches!(keys.enum_repr(), SerdeEnumRepr::ExternallyTagged)
        && enum_item
            .variants
            .iter()
            .filter_map(|variant| WireVariant::new(variant, SerdeKeys::of(&variant.attrs)))
            .all(|variant| variant.is_wire_unit() && !variant.keys.untagged);
    of_strings.then(component)
}

/// The range of the integer type named by a `#[repr(..)]` attribute, as
/// `(minimum, maximum)` (see [`integer_range`]). `None` without one.
fn repr_range(attrs: &[syn::Attribute]) -> Option<Bounds> {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("repr"))
        .filter_map(|attr| attr.meta.require_list().ok())
        .flat_map(|list| list.tokens.clone())
        .find_map(|token| match token {
            proc_macro2::TokenTree::Ident(ident) => integer_range(&ident.to_string()),
            _ => None,
        })
}

/// A `(minimum, maximum)` pair, each only when it is exact.
type Bounds = (Option<f64>, Option<f64>);

/// The bounds of a Rust integer type name, each given only when a JSON number
/// (an `f64`) holds it exactly: the 8-, 16- and 32-bit limits. A 64- or 128-bit
/// limit is not an `f64` (`u64::MAX as f64` is 2^64, one past the type), so
/// such a type keeps the bound a plain field of it publishes: `minimum: 0` for
/// an unsigned one, none for a signed one (`usize` / `isize` like the 64-bit
/// types).
fn integer_range(name: &str) -> Option<Bounds> {
    let exact = |low: i32, high: u32| (Some(f64::from(low)), Some(f64::from(high)));
    Some(match name {
        "u8" => exact(0, u32::from(u8::MAX)),
        "u16" => exact(0, u32::from(u16::MAX)),
        "u32" => exact(0, u32::MAX),
        "u64" | "usize" | "u128" => (Some(0.0), None),
        "i8" => exact(i8::MIN.into(), i8::MAX.unsigned_abs().into()),
        "i16" => exact(i16::MIN.into(), i16::MAX.unsigned_abs().into()),
        "i32" => exact(i32::MIN, i32::MAX.unsigned_abs()),
        "i64" | "isize" | "i128" => (None, None),
        _ => return None,
    })
}

/// `value` as a JSON number (`None` outside the `i64` / `u64` range).
fn json_integer(value: i128) -> Option<serde_json::Value> {
    i64::try_from(value)
        .map(serde_json::Value::from)
        .ok()
        .or_else(|| u64::try_from(value).ok().map(serde_json::Value::from))
}

/// The value of an integer literal discriminant, `-` prefix included.
fn integer_literal(expr: &syn::Expr) -> Option<i128> {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Int(int),
            ..
        }) => int.base10_parse().ok(),
        syn::Expr::Unary(syn::ExprUnary {
            op: syn::UnOp::Neg(_),
            expr,
            ..
        }) => integer_literal(expr).map(|value| -value),
        syn::Expr::Paren(paren) => integer_literal(&paren.expr),
        syn::Expr::Group(group) => integer_literal(&group.expr),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use rstest::rstest;

    use super::super::{super::request_view::with_request_view, parse_enum_to_schema};

    fn schema_json(src: &str, request: bool) -> String {
        let item: syn::ItemEnum = syn::parse_str(src).unwrap();
        let build = || {
            parse_enum_to_schema(
                &item,
                &HashSet::<String>::new(),
                &HashMap::<String, String>::new(),
            )
        };
        let schema = if request {
            with_request_view(build)
        } else {
            build()
        };
        serde_json::to_string(&schema).unwrap()
    }

    /// `serde_repr` enums are their integer discriminant on the side that
    /// derives it; the other side keeps serde's variant names.
    #[rstest]
    #[case::implicit(
        "serde_repr_implicit",
        "#[derive(Serialize_repr)] #[repr(u8)] enum E { A, B, C }",
        false
    )]
    #[case::explicit_and_increment(
        "serde_repr_explicit",
        "#[derive(serde_repr::Serialize_repr)] #[repr(i16)] enum E { A = -2, B, C = 10, D }",
        false
    )]
    #[case::ignores_serde_renames(
        "serde_repr_ignores_renames",
        r#"#[derive(Serialize_repr)] #[serde(rename_all = "lowercase")] enum E { #[serde(rename = "x")] A = 1, B }"#,
        false
    )]
    #[case::non_literal_discriminant(
        "serde_repr_non_literal",
        "#[derive(Serialize_repr)] #[repr(u8)] enum E { A = BASE, B }",
        false
    )]
    #[case::request_side_without_deserialize_repr(
        "serde_repr_request_names",
        "#[derive(Serialize_repr)] #[repr(u8)] enum E { A, B }",
        true
    )]
    #[case::request_side_deserialize_repr(
        "serde_repr_request_integer",
        "#[derive(Deserialize_repr)] #[repr(u8)] enum E { A = 3, B }",
        true
    )]
    // `Deserialize_repr` reads any unknown discriminant as the
    // `#[serde(other)]` variant; the response still lists the discriminants.
    #[case::request_side_other(
        "serde_repr_request_other",
        "#[derive(Serialize_repr, Deserialize_repr)] #[repr(u8)] enum E { A = 3, #[serde(other)] Unknown }",
        true
    )]
    #[case::response_side_other(
        "serde_repr_response_other",
        "#[derive(Serialize_repr, Deserialize_repr)] #[repr(u8)] enum E { A = 3, #[serde(other)] Unknown }",
        false
    )]
    #[case::response_side_deserialize_repr_only(
        "serde_repr_response_names",
        "#[derive(Deserialize_repr)] #[repr(u8)] enum E { A = 3, B }",
        false
    )]
    fn serde_repr_enums(#[case] snapshot: &str, #[case] src: &str, #[case] request: bool) {
        insta::assert_snapshot!(snapshot, schema_json(src, request));
    }

    /// A discriminant that is not a literal leaves the value list unknown, so
    /// the `#[repr]` width bounds the schema (the derived `Deserialize_repr`
    /// rejects anything outside it) wherever a JSON number holds the bound
    /// exactly: a 64- or 128-bit type keeps what a plain field of it has
    /// (`minimum: 0` unsigned, nothing signed). Literal discriminants keep the
    /// list and no bounds; a repr-less enum (not valid `serde_repr`) gets none.
    #[rstest]
    #[case::one_computed_u8(
        "#[derive(Serialize_repr)] #[repr(u8)] enum E { A = BASE, B = 3 }",
        (Some(0.0), Some(255.0))
    )]
    #[case::all_computed_u32(
        "#[derive(Serialize_repr)] #[repr(u32)] enum E { A = X + 1, B = Y }",
        (Some(0.0), Some(4_294_967_295.0))
    )]
    #[case::computed_i16(
        "#[derive(Serialize_repr)] #[repr(i16)] enum E { A = BASE, B }",
        (Some(-32_768.0), Some(32_767.0))
    )]
    #[case::computed_i64_has_no_exact_bound(
        "#[derive(Serialize_repr)] #[repr(i64)] enum E { A = BASE }",
        (None, None)
    )]
    #[case::repr_among_other_attributes(
        "#[derive(Serialize_repr)] #[repr(C, u8)] enum E { A = BASE }",
        (Some(0.0), Some(255.0))
    )]
    #[case::computed_u16(
        "#[derive(Serialize_repr)] #[repr(u16)] enum E { A = BASE }",
        (Some(0.0), Some(65_535.0))
    )]
    #[case::computed_u64(
        "#[derive(Serialize_repr)] #[repr(u64)] enum E { A = BASE }",
        (Some(0.0), None)
    )]
    #[case::computed_usize_as_64_bit(
        "#[derive(Serialize_repr)] #[repr(usize)] enum E { A = BASE }",
        (Some(0.0), None)
    )]
    #[case::computed_u128(
        "#[derive(Serialize_repr)] #[repr(u128)] enum E { A = BASE }",
        (Some(0.0), None)
    )]
    #[case::computed_i8(
        "#[derive(Serialize_repr)] #[repr(i8)] enum E { A = BASE }",
        (Some(-128.0), Some(127.0))
    )]
    #[case::computed_i32(
        "#[derive(Serialize_repr)] #[repr(i32)] enum E { A = BASE }",
        (Some(-2_147_483_648.0), Some(2_147_483_647.0))
    )]
    #[case::computed_isize_as_64_bit(
        "#[derive(Serialize_repr)] #[repr(isize)] enum E { A = BASE }",
        (None, None)
    )]
    #[case::computed_i128(
        "#[derive(Serialize_repr)] #[repr(i128)] enum E { A = BASE }",
        (None, None)
    )]
    #[case::repr_of_a_non_integer_type_has_no_bounds(
        "#[derive(Serialize_repr)] #[repr(char)] enum E { A = BASE }",
        (None, None)
    )]
    #[case::literal_discriminants_keep_the_list(
        "#[derive(Serialize_repr)] #[repr(u8)] enum E { A = 1, B }",
        (None, None)
    )]
    #[case::no_repr_no_bounds("#[derive(Serialize_repr)] enum E { A = BASE }", (None, None))]
    fn non_literal_discriminants_are_bounded_by_the_repr(
        #[case] src: &str,
        #[case] bounds: (Option<f64>, Option<f64>),
    ) {
        let item: syn::ItemEnum = syn::parse_str(src).unwrap();
        let schema = parse_enum_to_schema(
            &item,
            &HashSet::<String>::new(),
            &HashMap::<String, String>::new(),
        );
        assert_eq!((schema.minimum, schema.maximum), bounds, "{src}");
    }

    /// Parenthesised and invisible-group (`macro_rules!` `$e:expr`)
    /// discriminants are evaluated through to their literal.
    #[rstest]
    #[case::paren(syn::parse_quote!((-4)), Some(-4))]
    #[case::group(
        syn::Expr::Group(syn::ExprGroup {
            attrs: Vec::new(),
            group_token: syn::token::Group::default(),
            expr: Box::new(syn::parse_quote!(7)),
        }),
        Some(7)
    )]
    #[case::path(syn::parse_quote!(BASE), None)]
    fn integer_literal_unwraps_parens_and_groups(
        #[case] expr: syn::Expr,
        #[case] expected: Option<i128>,
    ) {
        assert_eq!(super::integer_literal(&expr), expected);
    }

    /// The request (`{Name}Input`) view of an enum follows the deserialize
    /// side: sided renames, `skip_deserializing` vs `skip_serializing`
    /// variants, and struct-variant field defaults.
    #[rstest]
    #[case::sided_rename_all(
        "enum_view_sided_rename_all",
        r#"#[serde(rename_all(serialize = "UPPERCASE", deserialize = "lowercase"))] enum E { Alpha, Beta }"#
    )]
    #[case::sided_variant_rename(
        "enum_view_sided_variant_rename",
        r#"enum E { #[serde(rename(serialize = "out", deserialize = "in"))] A, B }"#
    )]
    #[case::one_sided_skips(
        "enum_view_one_sided_skips",
        "enum E { A, #[serde(skip_serializing)] ReadOnly, #[serde(skip_deserializing)] WriteOnly }"
    )]
    #[case::variant_field_default(
        "enum_view_variant_field_default",
        "enum E { A { #[serde(default)] x: u8, y: u8 } }"
    )]
    #[case::sided_rename_all_fields(
        "enum_view_sided_rename_all_fields",
        r#"#[serde(tag = "t", rename_all_fields(serialize = "camelCase", deserialize = "SCREAMING_SNAKE_CASE"))] enum E { A { field_one: u8 } }"#
    )]
    fn enum_views_follow_serde_side(#[case] snapshot: &str, #[case] src: &str) {
        insta::assert_snapshot!(
            snapshot,
            format!(
                "response: {}\nrequest:  {}",
                schema_json(src, false),
                schema_json(src, true)
            )
        );
    }
}
