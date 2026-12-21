use syn::ext::IdentExt;
use vespera_core::schema::{Schema, SchemaRef, SchemaType};

use super::super::{
    request_view::{current_side, in_request_view},
    serde_attrs::{
        SerdeSide, extract_aliases, extract_field_rename_for, rename_variant,
        strip_raw_prefix_owned,
    },
};

/// Parse a simple enum (all unit variants) to a string schema with enum values.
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
    enum_item: &syn::ItemEnum,
    description: Option<String>,
    rename_all: Option<&str>,
) -> Schema {
    let request = in_request_view();
    let mut enum_values = Vec::with_capacity(enum_item.variants.len());
    let mut catch_all = false;

    for variant in enum_item
        .variants
        .iter()
        .filter(|variant| !super::variant::is_variant_omitted(variant))
    {
        if request && super::variant::is_other_variant(variant) {
            catch_all = true;
            continue;
        }
        enum_values.extend(
            variant_keys(variant, rename_all)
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

/// Get the variant key (name after rename transformations) on the serde side
/// of the view being built.
pub(super) fn get_variant_key(variant: &syn::Variant, rename_all: Option<&str>) -> String {
    let variant_name = strip_raw_prefix_owned(variant.ident.unraw().to_string());

    extract_field_rename_for(&variant.attrs, current_side())
        .unwrap_or_else(|| rename_variant(&variant_name, rename_all))
}

/// Every name the variant is identified by in the view being built: its key
/// and, in the request view, its `#[serde(alias)]` names.
pub(super) fn variant_keys(variant: &syn::Variant, rename_all: Option<&str>) -> Vec<String> {
    let mut keys = vec![get_variant_key(variant, rename_all)];
    if in_request_view() {
        keys.extend(extract_aliases(&variant.attrs));
    }
    keys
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
            let _ = attr.parse_nested_meta(|meta| {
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
/// `#[repr(..)]` integer type: `Deserialize_repr` rejects every value outside
/// it, and the bounds are a superset of the real discriminants.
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
        minimum: bounds.map(|(low, _)| low),
        maximum: bounds.map(|(_, high)| high),
        ..Schema::integer()
    })
}

/// The range of the integer type named by a `#[repr(..)]` attribute, as
/// `(minimum, maximum)`. `None` without one. The bounds are `f64` (the schema
/// field's type): a 64-bit maximum rounds up, so the range stays a superset.
fn repr_range(attrs: &[syn::Attribute]) -> Option<(f64, f64)> {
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

/// The bounds of a Rust integer type name (`usize` as 64-bit, the widest
/// platform case). The `as f64` casts round the 64- and 128-bit limits, and
/// the rounding only moves a maximum up, which is what a superset needs.
#[allow(clippy::cast_precision_loss)]
fn integer_range(name: &str) -> Option<(f64, f64)> {
    Some(match name {
        "u8" => (0.0, f64::from(u8::MAX)),
        "u16" => (0.0, f64::from(u16::MAX)),
        "u32" => (0.0, f64::from(u32::MAX)),
        "u64" | "usize" => (0.0, u64::MAX as f64),
        "u128" => (0.0, u128::MAX as f64),
        "i8" => (f64::from(i8::MIN), f64::from(i8::MAX)),
        "i16" => (f64::from(i16::MIN), f64::from(i16::MAX)),
        "i32" => (f64::from(i32::MIN), f64::from(i32::MAX)),
        "i64" | "isize" => (i64::MIN as f64, i64::MAX as f64),
        "i128" => (i128::MIN as f64, i128::MAX as f64),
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
    /// rejects anything outside it). Literal discriminants keep the list and
    /// no bounds; a repr-less enum (not valid `serde_repr`) gets none either.
    #[rstest]
    #[case::one_computed_u8(
        "#[derive(Serialize_repr)] #[repr(u8)] enum E { A = BASE, B = 3 }",
        Some((0.0, 255.0))
    )]
    #[case::all_computed_u32(
        "#[derive(Serialize_repr)] #[repr(u32)] enum E { A = X + 1, B = Y }",
        Some((0.0, 4_294_967_295.0))
    )]
    #[case::computed_i16(
        "#[derive(Serialize_repr)] #[repr(i16)] enum E { A = BASE, B }",
        Some((-32_768.0, 32_767.0))
    )]
    #[case::computed_i64_maximum_rounds_up(
        "#[derive(Serialize_repr)] #[repr(i64)] enum E { A = BASE }",
        Some((-9_223_372_036_854_775_808.0, 9_223_372_036_854_775_808.0))
    )]
    #[case::repr_among_other_attributes(
        "#[derive(Serialize_repr)] #[repr(C, u8)] enum E { A = BASE }",
        Some((0.0, 255.0))
    )]
    #[case::computed_u16(
        "#[derive(Serialize_repr)] #[repr(u16)] enum E { A = BASE }",
        Some((0.0, 65_535.0))
    )]
    #[case::computed_u64(
        "#[derive(Serialize_repr)] #[repr(u64)] enum E { A = BASE }",
        Some((0.0, 2f64.powi(64)))
    )]
    #[case::computed_usize_as_64_bit(
        "#[derive(Serialize_repr)] #[repr(usize)] enum E { A = BASE }",
        Some((0.0, 2f64.powi(64)))
    )]
    #[case::computed_u128(
        "#[derive(Serialize_repr)] #[repr(u128)] enum E { A = BASE }",
        Some((0.0, 2f64.powi(128)))
    )]
    #[case::computed_i8(
        "#[derive(Serialize_repr)] #[repr(i8)] enum E { A = BASE }",
        Some((-128.0, 127.0))
    )]
    #[case::computed_i32(
        "#[derive(Serialize_repr)] #[repr(i32)] enum E { A = BASE }",
        Some((-2_147_483_648.0, 2_147_483_647.0))
    )]
    #[case::computed_isize_as_64_bit(
        "#[derive(Serialize_repr)] #[repr(isize)] enum E { A = BASE }",
        Some((-2f64.powi(63), 2f64.powi(63)))
    )]
    #[case::computed_i128(
        "#[derive(Serialize_repr)] #[repr(i128)] enum E { A = BASE }",
        Some((-2f64.powi(127), 2f64.powi(127)))
    )]
    #[case::repr_of_a_non_integer_type_has_no_bounds(
        "#[derive(Serialize_repr)] #[repr(char)] enum E { A = BASE }",
        None
    )]
    #[case::literal_discriminants_keep_the_list(
        "#[derive(Serialize_repr)] #[repr(u8)] enum E { A = 1, B }",
        None
    )]
    #[case::no_repr_no_bounds("#[derive(Serialize_repr)] enum E { A = BASE }", None)]
    fn non_literal_discriminants_are_bounded_by_the_repr(
        #[case] src: &str,
        #[case] bounds: Option<(f64, f64)>,
    ) {
        let item: syn::ItemEnum = syn::parse_str(src).unwrap();
        let schema = parse_enum_to_schema(
            &item,
            &HashSet::<String>::new(),
            &HashMap::<String, String>::new(),
        );
        assert_eq!(schema.minimum.zip(schema.maximum), bounds, "{src}");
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
