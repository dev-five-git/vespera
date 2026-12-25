//! SeaORM default-value attribute generation.
//!
//! Translates `#[sea_orm(default_value = ...)]` / `#[sea_orm(primary_key)]`
//! on source fields into `#[serde(default = "...")]` + `#[schema(default = "...")]`
//! attributes (plus companion default functions) on the generated struct.

use crate::gather::Gather as _;
use proc_macro2::TokenStream;
use quote::quote;

use super::cfg_eval::Predicate;
use super::field_attrs::{CarriedAttrs, schema_items};
use super::seaorm::{
    SeaOrmAttrs, default_literal_text, extract_sea_orm_default_expr_sql,
    extract_sea_orm_default_value, has_sea_orm_primary_key, is_sql_function_default,
};
use super::type_utils;
use crate::parser::extract_default;

mod instant;

/// Generate `#[serde(default = "...")]` and `#[schema(default = "...")]` attributes
/// from `#[sea_orm(default_value = ...)]` or `#[sea_orm(primary_key)]` on source fields.
///
/// Returns `(serde_default_attr, schema_default_attr)` as `TokenStream`s.
/// - `serde_default_attr`: `#[serde(default = "default_structname_field")]` for deserialization
/// - `schema_default_attr`: `#[schema(default = "value")]` for OpenAPI default value
///
/// Also generates a companion default function and appends it to `default_functions`.
///
/// Handles three categories of defaults:
/// 1. **Literal defaults** (`default_value = "42"`, `"draft"`, `0.7`):
///    Generates parse-based default function + schema default.
/// 2. **SQL function defaults** (`default_value = "NOW()"`, `"gen_random_uuid()"`):
///    Generates type-specific default function + schema default with type's zero value.
/// 3. **Primary key** (implicit auto-increment, see [`has_sea_orm_primary_key`]
///    — `primary_key_count` is the model's number of key columns):
///    Treated as having an implicit default — generates type-specific default.
///
/// Skips serde default generation when:
/// - The field is wrapped in `Option` (partial mode or already optional)
/// - The field already has `#[serde(default)]` (then only the bare
///   `#[schema(default)]` marker is emitted: serde applies the field's own
///   default, not the SeaORM one)
/// - For literal defaults: the field type doesn't implement `FromStr`
///
/// The field's defaults with no source module (a bare name is then trusted).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn generate_sea_orm_default_attrs(
    original_attrs: &[syn::Attribute],
    struct_name: &syn::Ident,
    field_name: &str,
    original_ty: &syn::Type,
    field_ty: &dyn quote::ToTokens,
    is_optional_or_partial: bool,
    primary_key_count: usize,
    default_functions: &mut Vec<TokenStream>,
) -> (TokenStream, TokenStream) {
    generate_sea_orm_default_attrs_in(
        original_attrs,
        &SeaOrmAttrs::read(original_attrs),
        struct_name,
        field_name,
        original_ty,
        field_ty,
        is_optional_or_partial,
        &|| primary_key_count,
        &[],
        default_functions,
    )
}

/// [`generate_sea_orm_default_attrs`] for a field of the source module
/// `source_module`: a bare `Date` / `Time` / `Uuid` is judged there
/// ([`default_alias_is_external`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn generate_sea_orm_default_attrs_in(
    original_attrs: &[syn::Attribute],
    sea_orm: &SeaOrmAttrs<'_>,
    struct_name: &syn::Ident,
    field_name: &str,
    original_ty: &syn::Type,
    field_ty: &dyn quote::ToTokens,
    is_optional_or_partial: bool,
    primary_key_count: &dyn Fn() -> usize,
    source_module: &[String],
    default_functions: &mut Vec<TokenStream>,
) -> (TokenStream, TokenStream) {
    // Don't generate defaults for optional/partial fields
    if is_optional_or_partial {
        return (quote! {}, quote! {});
    }

    // Check for sea_orm(default_value) and sea_orm(primary_key)
    let default_value = extract_sea_orm_default_value(sea_orm)
        .or_else(|| extract_sea_orm_default_expr_sql(sea_orm));
    let has_pk = has_sea_orm_primary_key(sea_orm, original_ty, primary_key_count);

    // No default source found
    if default_value.is_none() && !has_pk {
        return (quote! {}, quote! {});
    }

    // The field's own `#[serde(default)]` / `default = "fn"` is what serde
    // applies, so the SeaORM value must not be advertised: the bare
    // `#[schema(default)]` marker lets the DTO's `#[derive(Schema)]` document
    // the serde default instead (or none, when it cannot be resolved).
    if extract_default(original_attrs).is_some() {
        return (quote! {}, quote! { #[schema(default)] });
    }

    match &default_value {
        // Literal default (e.g., "42", "draft", "0.7")
        Some(value) if !is_sql_function_default(value) => {
            // No serde default can be generated for a non-primitive type, so
            // the literal is not advertised either: an OpenAPI default for a
            // field serde still requires (a missing key is a 422) was a lie
            // (R20-L1, round 20). Checked first: the documented-vs-literal
            // refusal below names a default serde fills, which is not the case
            // here (R69-SMB1-L1).
            if !is_parseable_type(original_ty, source_module) {
                return (quote! {}, quote! {});
            }
            // The serde default is this literal, so an unconditional documented
            // value that differs would advertise a default serde does not fill
            // (R65-SMD-L1): a compile error at the field, and no serde default.
            let kind = literal_kind(original_ty);
            if documented_default(original_attrs)
                .is_some_and(|documented| !same_default_literal(&documented, value, kind))
            {
                default_functions.push(
                    syn::Error::new_spanned(
                        original_ty,
                        format!(
                            "schema_type!: this field's `#[schema(default)]` value differs from its SeaORM `default_value = {value}`, which is the default serde fills: make them equal"
                        ),
                    )
                    .to_compile_error(),
                );
                return (quote! {}, quote! {});
            }
            let schema_default_attr = quote! { #[schema(default = #value)] };

            let fn_name = default_fn_name(struct_name, field_name);
            let fn_ident = syn::Ident::new(&fn_name, proc_macro2::Span::call_site());

            // Validate the literal against the field's type at macro-expansion
            // time: a malformed `default_value` (e.g. `"abc"` on an `i32`, or
            // `"300"` on a `u8`) becomes a COMPILE error pointing at the field
            // instead of the runtime panic the generated `#value.parse().unwrap()`
            // would raise the first time serde fills a missing field.  A valid
            // literal keeps the byte-identical prior `.parse().unwrap()` body, so
            // no currently-valid default changes behaviour.
            let fn_body = match validate_literal_default(value, original_ty) {
                Ok(()) => {
                    let guard = pointer_width_guard(value, original_ty);
                    quote! { #guard #value.parse().unwrap() }
                }
                Err(msg) => syn::Error::new_spanned(original_ty, msg).to_compile_error(),
            };

            default_functions.push(quote! {
                #[allow(non_snake_case)]
                pub(crate) fn #fn_ident() -> #field_ty {
                    #fn_body
                }
            });

            let serde_default_attr = quote! { #[serde(default = #fn_name)] };
            (serde_default_attr, schema_default_attr)
        }
        // SQL function default (NOW(), gen_random_uuid(), etc.) or primary_key auto-increment
        _ => {
            let Some((default_expr, schema_default_str)) =
                sql_function_default_for_type(original_ty)
                    .filter(|_| {
                        matches!(original_ty, syn::Type::Path(path) if default_alias_is_external(path, source_module))
                    })
            else {
                return (quote! {}, quote! {});
            };

            // The serde default is this type's value (epoch / zero), so a
            // documented value that differs is the same lie as in the literal
            // arm (R68-SMK-1); a machine-dependent value (`Local`, no text)
            // cannot be confirmed equal, so any documented value is refused.
            // Two date-times naming one instant are one value (R69-SMB1-L2).
            let kind = literal_kind(original_ty);
            if documented_default(original_attrs).is_some_and(|documented| {
                !schema_default_str.as_deref().is_some_and(|serde| {
                    same_default_literal(&documented, serde, kind)
                        || instant::same_instant(&documented, serde)
                })
            }) {
                default_functions.push(
                    syn::Error::new_spanned(
                        original_ty,
                        "schema_type!: this field's `#[schema(default)]` value differs from the default serde fills for its SeaORM default (`default_value` / `primary_key`): make them equal",
                    )
                    .to_compile_error(),
                );
                return (quote! {}, quote! {});
            }

            // A machine-dependent value (`Local`) advertises no OpenAPI
            // default, but the bare `#[schema(default)]` marker still tells
            // the DTO's `#[derive(Schema)]` the serde default is deliberate
            // (its generated fn is not in any source file to resolve).
            let schema_default_attr = schema_default_str.map_or_else(
                || quote! { #[schema(default)] },
                |value| quote! { #[schema(default = #value)] },
            );

            let fn_name = default_fn_name(struct_name, field_name);
            let fn_ident = syn::Ident::new(&fn_name, proc_macro2::Span::call_site());

            default_functions.push(quote! {
                #[allow(non_snake_case)]
                pub(crate) fn #fn_ident() -> #field_ty {
                    #default_expr
                }
            });

            let serde_default_attr = quote! { #[serde(default = #fn_name)] };
            (serde_default_attr, schema_default_attr)
        }
    }
}

/// How the documented and the SeaORM literal of a field are compared.
#[derive(Clone, Copy)]
enum LiteralKind {
    /// A string or integer field: the text as written.
    Text,
    /// `f32` / `f64`: two numbers equal as f64.
    Float,
    /// `Decimal`: two decimal texts with the same value (R71-SMD-L1).
    Decimal,
}

/// `f32` / `f64` by name: bare, or under `std::primitive` / `core::primitive`
/// (`std::primitive::f64` is the same float). A user type of that name
/// (`units::f64`) is not a float.
fn names_float(path: &syn::Path) -> bool {
    let names: Vec<String> = path
        .segments
        .iter()
        .map(|s| syn::ext::IdentExt::unraw(&s.ident).to_string())
        .into_list();
    let is_float = names
        .last()
        .is_some_and(|last| matches!(last.as_str(), "f32" | "f64"));
    let primitive_prefix = match names.as_slice() {
        [_] => true,
        [a, b, _] => (a == "std" || a == "core") && b == "primitive",
        _ => false,
    };
    is_float && primitive_prefix
}

fn literal_kind(ty: &syn::Type) -> LiteralKind {
    match ty {
        syn::Type::Path(path)
            if path
                .path
                .segments
                .last()
                .is_some_and(|last| last.ident == "Decimal") =>
        {
            LiteralKind::Decimal
        }
        syn::Type::Path(path) if names_float(&path.path) => LiteralKind::Float,
        _ => LiteralKind::Text,
    }
}

/// Whether the documented and the SeaORM literal name one value (R67-SM1-L1):
/// equal text, or, for a float field, two numbers equal as f64 (`5.0` = `5`,
/// `0.70` = `0.7`, `1e3` = `1000`), or, for a `Decimal`, the same decimal
/// value spelled differently (R71-SMD-L1). A string or integer field compares as written.
#[allow(clippy::float_cmp)]
fn same_default_literal(documented: &str, value: &str, kind: LiteralKind) -> bool {
    documented == value
        || match kind {
            LiteralKind::Text => false,
            // IEEE equality, so `-0.0` and `0.0` are one value (R74-SMD-L1).
            LiteralKind::Float => matches!(
                (documented.parse::<f64>(), value.parse::<f64>()),
                (Ok(a), Ok(b)) if a == b
            ),
            LiteralKind::Decimal => matches!(
                (normalised_decimal(documented), normalised_decimal(value)),
                (Some(a), Some(b)) if a == b
            ),
        }
}

/// The largest exponent (`e` / `E`) [`normalised_decimal`] shifts the point by.
/// A literal beyond it is not canonicalised, so no string is sized by it.
const MAX_DECIMAL_SHIFT: i64 = 1000;

/// `text` with the insignificant digits of a decimal removed, so one value has
/// one spelling: `0.70` and `0.7` -> `0.7`, `5.0` and `5` -> `5`, `-0` and `0` ->
/// `0`, `-.5` -> `-0.5`, `+5` -> `5`, `1e3` and `1000` -> `1000`, `1.5E-1` and
/// `0.15` -> `0.15`. Built as text (the exponent moves the decimal point), so no
/// decimal library is needed. `None` when `text` is not a plain decimal or its
/// exponent is beyond [`MAX_DECIMAL_SHIFT`]: the caller then compares as written.
fn normalised_decimal(text: &str) -> Option<String> {
    let text = text.trim();
    let negative = text.starts_with('-');
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (mantissa, exponent) = unsigned.find(['e', 'E']).map_or((unsigned, None), |at| {
        (&unsigned[..at], Some(&unsigned[at + 1..]))
    });
    let shift: i64 = match exponent {
        Some(exponent) => exponent.parse().ok()?,
        None => 0,
    };
    if !(-MAX_DECIMAL_SHIFT..=MAX_DECIMAL_SHIFT).contains(&shift) {
        return None;
    }
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits: String = whole.chars().chain(fraction.chars()).collect();
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // The decimal point sits after `point` digits of `digits`.
    let leading_zeros = digits.bytes().take_while(|&byte| byte == b'0').count();
    let point = i64::try_from(whole.len()).ok()? + shift - i64::try_from(leading_zeros).ok()?;
    let significant = digits[leading_zeros..].trim_end_matches('0');
    if significant.is_empty() {
        return Some("0".to_string());
    }
    // How far the point sits from the digits' edge (bounded by the shift).
    let magnitude = usize::try_from(point.unsigned_abs()).ok()?;
    let body = if point <= 0 {
        format!("0.{}{significant}", "0".repeat(magnitude))
    } else if magnitude >= significant.len() {
        format!("{significant}{}", "0".repeat(magnitude - significant.len()))
    } else {
        let (int, frac) = significant.split_at(magnitude);
        format!("{int}.{frac}")
    };
    Some(if negative { format!("-{body}") } else { body })
}

/// The value an unconditional `#[schema(default = X)]` of a field documents, as
/// text: a string literal's value, else the expression's tokens. `None` without
/// one (a bare `#[schema(default)]` documents the serde default instead).
fn documented_default(attrs: &[syn::Attribute]) -> Option<String> {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("schema"))
        .filter_map(schema_items)
        .flatten()
        .filter(|item| item.key == "default")
        .find_map(|item| match syn::parse2::<syn::Meta>(item.tokens).ok()? {
            syn::Meta::NameValue(nv) => Some(default_literal_text(&nv.value)),
            _ => None,
        })
}

/// A field's generated default fns, `#[allow(dead_code)]` where its serde
/// default is `cfg_attr`-gated: in the build where that override applies,
/// nothing references the fn (R30-SMB1-L1), and the consumer crate would warn.
pub(super) fn allow_unused_default_fns(
    functions: Vec<TokenStream>,
    carried: &CarriedAttrs,
) -> Vec<TokenStream> {
    if carried.cfg_serde_default_predicates().is_empty() {
        return functions;
    }
    functions
        .into_iter()
        .map(|function| quote! { #[allow(dead_code)] #function })
        .into_list()
}

/// Gates the SeaORM-derived `(serde, schema)` defaults on the field's
/// `cfg_attr` overrides. Where a `cfg_attr(P, serde(default ..))` holds,
/// serde applies the field's own default (the generated `default = ".."`
/// would be a second `default`, which serde rejects) and the bare
/// `#[schema(default)]` marker documents it; where a `cfg_attr(Q,
/// schema(default ..))` holds, that one documents the field. Without a
/// `Schema` derive (`schema_derived` false) the schema attribute would go to
/// the metadata, which reads no `cfg_attr`, so the SeaORM value could be
/// advertised while a cfg-gated serde default applies: it is dropped instead.
pub(super) fn gate_sea_orm_defaults(
    (serde_attr, schema_attr): (TokenStream, TokenStream),
    carried: &CarriedAttrs,
    schema_derived: bool,
) -> (TokenStream, TokenStream) {
    let serde_cfgs = carried.cfg_serde_default_predicates();
    if serde_cfgs.is_empty() || (serde_attr.is_empty() && schema_attr.is_empty()) {
        return (
            serde_attr,
            gate_attrs(schema_attr, &carried.schema_default_cfgs),
        );
    }
    let serde_attr = gate_attrs(serde_attr, &serde_cfgs);
    if !schema_derived {
        return (serde_attr, TokenStream::new());
    }
    let mut schema = gate_attrs(schema_attr, &serde_cfgs);
    schema.extend(quote! { #[cfg_attr(any(#(#serde_cfgs),*), schema(default))] });
    (serde_attr, gate_attrs(schema, &carried.schema_default_cfgs))
}

/// `#[a] #[b]` -> `#[cfg_attr(not(any(P, ..)), a)] ..`: the attributes
/// apply only where none of `predicates` holds (unchanged without any).
fn gate_attrs(attrs: TokenStream, predicates: &[Predicate]) -> TokenStream {
    if predicates.is_empty() {
        return attrs;
    }
    let attrs = syn::parse::Parser::parse2(syn::Attribute::parse_outer, attrs).unwrap_or_default();
    attrs
        .iter()
        .map(|attr| {
            let meta = &attr.meta;
            quote! { #[cfg_attr(not(any(#(#predicates),*)), #meta)] }
        })
        .collect()
}

/// The name of the serde default fn of `field_name` in the DTO `struct_name`.
/// The DTO name's length leads it, so the name decodes uniquely:
/// `Order_item` + `id` and `Order` + `item_id` both gave
/// `default_Order_item_id`, which two DTOs of one module declare twice
/// (E0428; R48-SM1-L1).
fn default_fn_name(struct_name: &syn::Ident, field_name: &str) -> String {
    let dto = unraw(struct_name);
    format!("default_{}_{dto}_{field_name}", dto.len())
}

/// `ident` without a raw `r#` prefix (it goes into generated fn names).
fn unraw(ident: &syn::Ident) -> String {
    crate::parser::strip_raw_prefix_owned(ident.to_string())
}

/// The default type names whose default expression (a chrono / uuid value, or
/// a `Decimal` literal) needs an ecosystem crate; a user type of one of these
/// names must not get that expression (`Decimal` is R32-SM1-L2).
const ECOSYSTEM_DEFAULT_NAMES: &[&str] = &[
    "DateTimeWithTimeZone",
    "DateTimeUtc",
    "DateTimeLocal",
    "DateTime",
    "NaiveDateTime",
    "NaiveDate",
    "Date",
    "NaiveTime",
    "Time",
    "Uuid",
    "Decimal",
];

/// Whether a SQL-default type named like a chrono / uuid type (`Date`,
/// `DateTime`, `Uuid`, ...) is the chrono / uuid / SeaORM type the default
/// expression is written for, rather than one of the source module's own
/// items (`enum Time`): the expression would not type-check there
/// (R24-SM1-L2, R25-SM1-L2). The path is judged through the module's scope
/// (R25-SM1-L1: `prelude::Date` after `use sea_orm::prelude;`); a bare name
/// the scope cannot pin down (a glob or prelude name) is trusted, as every
/// other default name is. A multi-segment path with an unknown root is
/// judged by its literal root, as before.
pub(super) fn default_alias_is_external(type_path: &syn::TypePath, module: &[String]) -> bool {
    let segments: Vec<String> = type_path
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .into_list();
    let name = segments.last().cloned().unwrap_or_default();
    if !ECOSYSTEM_DEFAULT_NAMES.contains(&name.as_str()) {
        return true;
    }
    // `vespera` re-exports chrono (`vespera::chrono`), so that root counts too.
    let external = |path: &[String]| {
        matches!(
            path.first().map(String::as_str),
            Some("chrono" | "uuid" | "sea_orm" | "rust_decimal")
        ) || (path.first().map(String::as_str) == Some("vespera")
            && path.get(1).map(String::as_str) == Some("chrono"))
    };
    match crate::schema_macro::module_scope::resolve_name(&segments, module) {
        crate::schema_macro::module_scope::Resolved::Path(path) => external(&path),
        crate::schema_macro::module_scope::Resolved::Unknown if segments.len() > 1 => {
            external(&segments)
        }
        crate::schema_macro::module_scope::Resolved::Unknown => true,
    }
}

/// Return a type-appropriate (Rust default expression, OpenAPI default string) pair
/// for fields with SQL function defaults or implicit auto-increment.
///
/// The Rust expression is used in the generated `#[serde(default = "fn")]` function body.
/// The OpenAPI string is used in `#[schema(default = "value")]`; `None` when the
/// value depends on the machine (a `Local` epoch carries the server's offset).
fn sql_function_default_for_type(original_ty: &syn::Type) -> Option<(TokenStream, Option<String>)> {
    let syn::Type::Path(type_path) = original_ty else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    let type_name = segment.ident.to_string();
    // `chrono::DateTime<Tz>` keeps its zone; SeaORM's bare `DateTime` alias
    // is the naive one.
    let zone = if let syn::PathArguments::AngleBracketed(args) = &segment.arguments
        && let Some(syn::GenericArgument::Type(syn::Type::Path(zone))) = args.args.first()
    {
        zone.path.segments.last().map(|s| s.ident.to_string())
    } else {
        None
    };
    let epoch = quote! { vespera::chrono::DateTime::<vespera::chrono::Utc>::UNIX_EPOCH };

    match (type_name.as_str(), zone.as_deref()) {
        ("DateTimeWithTimeZone", _) | ("DateTime", Some("FixedOffset")) => Some((
            quote! { #epoch.fixed_offset() },
            Some("1970-01-01T00:00:00+00:00".to_string()),
        )),
        ("DateTimeUtc", _) | ("DateTime", Some("Utc")) => {
            Some((epoch, Some("1970-01-01T00:00:00Z".to_string())))
        }
        ("DateTimeLocal", _) | ("DateTime", Some("Local")) => Some((
            quote! { #epoch.with_timezone(&vespera::chrono::Local) },
            None,
        )),
        ("DateTime" | "NaiveDateTime", None) => Some((
            quote! { vespera::chrono::NaiveDateTime::UNIX_EPOCH },
            Some("1970-01-01T00:00:00".to_string()),
        )),
        ("NaiveDate" | "Date", _) => Some((
            quote! { vespera::chrono::NaiveDate::default() },
            Some("1970-01-01".to_string()),
        )),
        ("NaiveTime" | "Time", _) => Some((
            quote! { vespera::chrono::NaiveTime::from_hms_opt(0, 0, 0).unwrap() },
            Some("00:00:00".to_string()),
        )),
        ("Uuid", _) => Some((
            quote! { Default::default() },
            Some("00000000-0000-0000-0000-000000000000".to_string()),
        )),
        (
            "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128"
            | "usize" | "f32" | "f64" | "Decimal",
            _,
        ) => Some((quote! { Default::default() }, Some("0".to_string()))),
        ("bool", _) => Some((quote! { Default::default() }, Some("false".to_string()))),
        ("String", _) => Some((quote! { Default::default() }, Some(String::new()))),
        _ => None,
    }
}

/// Check if a type is known to implement `FromStr` and can use `.parse().unwrap()`.
///
/// Returns true for primitive types, String, and Decimal (judged through the
/// source module, see [`default_alias_is_external`]: a user `Decimal` has no
/// `FromStr` to rely on, R32-SM1-L2).
/// Returns false for enums and unknown custom types.
pub(super) fn is_parseable_type(ty: &syn::Type, module: &[String]) -> bool {
    let syn::Type::Path(type_path) = ty else {
        return false;
    };
    let Some(segment) = type_path.path.segments.last() else {
        return false;
    };
    type_utils::PRIMITIVE_TYPE_NAMES.contains(&segment.ident.to_string().as_str())
        && default_alias_is_external(type_path, module)
}

/// Validate a literal `default_value` against the field's type **at
/// macro-expansion time**, mirroring exactly the runtime `#value.parse()`
/// the generated default function performs (no trimming — the generated
/// code does not trim either, so this predicts the runtime result precisely).
///
/// Returns `Err(msg)` when the literal cannot parse to the concrete field
/// type, so the caller emits a `compile_error!` (pointing at the field)
/// instead of generating a `.parse().unwrap()` that panics the first time
/// serde fills a missing field.  A non-finite float (`NaN`, `inf`, `-inf`, or a
/// literal overflowing `f32` / `f64` such as `1e400`) is refused too: the
/// schema would advertise `"NaN"` as a string and the value serializes as
/// `null` (R59-SMB1-L1).  Types whose `FromStr` cannot be faithfully
/// reproduced here return `Ok(())`:
/// - `String` — its `FromStr` is infallible.
/// - `Decimal` — needs the `rust_decimal` runtime crate; left to runtime.
/// - any non-primitive / unknown type — already gated out by
///   [`is_parseable_type`] before this is reached.
fn validate_literal_default(value: &str, ty: &syn::Type) -> Result<(), String> {
    let syn::Type::Path(type_path) = ty else {
        return Ok(());
    };
    let Some(segment) = type_path.path.segments.last() else {
        return Ok(());
    };
    let type_name = segment.ident.to_string();

    // Parse against the EXACT field type so a range violation (e.g. `"300"`
    // on a `u8`) is caught, not just a syntactic one.  The message carries
    // the offending value and type plus the underlying `FromStr` error — the
    // same error the runtime `.unwrap()` would have panicked with.
    macro_rules! check {
        ($t:ty) => {
            value
                .parse::<$t>()
                .map(|_| ())
                .map_err(|e| format!("invalid default_value {value:?} for `{type_name}`: {e}"))
        };
    }

    // A float must parse to a finite value (see the doc comment above).
    macro_rules! check_finite {
        ($t:ty) => {
            check!($t).and_then(|()| match value.parse::<$t>() {
                Ok(parsed) if parsed.is_finite() => Ok(()),
                _ => Err(format!(
                    "invalid default_value {value:?} for `{type_name}`: not a finite number"
                )),
            })
        };
    }

    match type_name.as_str() {
        "i8" => check!(i8),
        "i16" => check!(i16),
        "i32" => check!(i32),
        "i64" => check!(i64),
        "i128" => check!(i128),
        "isize" => check!(isize),
        "u8" => check!(u8),
        "u16" => check!(u16),
        "u32" => check!(u32),
        "u64" => check!(u64),
        "u128" => check!(u128),
        "usize" => check!(usize),
        "f32" => check_finite!(f32),
        "f64" => check_finite!(f64),
        "bool" => check!(bool),
        // `String::FromStr` is infallible; `Decimal` needs the runtime crate.
        // Everything else is gated out by `is_parseable_type` before this call.
        _ => Ok(()),
    }
}

/// `isize` / `usize` literals are checked at the proc-macro HOST's pointer
/// width; one outside the 16-bit range (the narrowest Rust target) also gets
/// a `const` assertion evaluated at the TARGET's width, so a `wasm32` build
/// of `"5000000000"` on a `usize` fails to compile instead of panicking in
/// the generated `.parse().unwrap()`. Empty for every other literal / type.
fn pointer_width_guard(value: &str, ty: &syn::Type) -> TokenStream {
    let syn::Type::Path(type_path) = ty else {
        return TokenStream::new();
    };
    let name = type_path.path.segments.last().map(|s| s.ident.to_string());
    let check = match name.as_deref() {
        Some("usize") => value
            .parse::<u128>()
            .ok()
            .filter(|n| u16::try_from(*n).is_err())
            .map(|n| {
                let lit = proc_macro2::Literal::u128_suffixed(n);
                quote! { #lit <= ::core::primitive::usize::MAX as u128 }
            }),
        Some("isize") => value
            .parse::<i128>()
            .ok()
            .filter(|n| i16::try_from(*n).is_err())
            .map(|n| {
                let lit = proc_macro2::Literal::i128_suffixed(n.abs());
                let lit = if n < 0 { quote!(-#lit) } else { quote!(#lit) };
                let (min, max) = (
                    quote!(::core::primitive::isize::MIN),
                    quote!(::core::primitive::isize::MAX),
                );
                quote! { #lit >= #min as i128 && #lit <= #max as i128 }
            }),
        _ => None,
    };
    check.map_or_else(TokenStream::new, |check| {
        let message = format!(
            "invalid default_value {value:?}: out of range for the target's `{}`",
            name.unwrap_or_default()
        );
        quote! { const _: () = ::core::assert!(#check, #message); }
    })
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_alias;
#[cfg(test)]
mod tests_allow;
#[cfg(test)]
mod tests_c2r2;
#[cfg(test)]
mod tests_round59;
#[cfg(test)]
mod tests_round65;
#[cfg(test)]
mod tests_round69;
#[cfg(test)]
mod tests_round72;
