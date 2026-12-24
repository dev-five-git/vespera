//! Parser for the field-level `#[schema(...)]` attribute constraints.
//!
//! Unlike the struct-level `#[schema(name=..., ref=..., nullable)]` parsers in
//! [`super::serde_attrs`], this module reads the *validation* keys that may
//! appear on individual fields:
//!
//! ```ignore
//! #[derive(vespera::Schema)]
//! pub struct CreateUser {
//!     #[schema(min_length = 3, max_length = 32, pattern = "^[a-z]+$")]
//!     pub username: String,
//!
//!     #[schema(minimum = 0, maximum = 150)]
//!     pub age: u32,
//!
//!     #[schema(format = "email")]
//!     pub email: String,
//!
//!     #[schema(read_only, example = "abc-123")]
//!     pub id: String,
//! }
//! ```
//!
//! The extracted [`SchemaConstraints`] flow into two different consumers:
//!
//! 1. **OpenAPI emission** (`struct_schema::parse_struct_to_schema`): the
//!    constraints are merged into the per-field `Schema` literal so that
//!    `openapi.json` exposes `minLength`, `maxLength`, `pattern`, … on the
//!    field schemas.
//! 2. **`garde::Validate` emission** (`schema_impl::derive_schema`,
//!    behind the `validation` feature): the same constraints are translated
//!    into `garde::rules::*::apply` calls inside the generated `validate_into`
//!    method body.
//!
//! Keys that have no garde counterpart (`example`, `read_only`, `write_only`,
//! `unique_items`) are still parsed — they only affect OpenAPI output.
//! `value_type = T` swaps the documented schema for `T`'s (see
//! [`SchemaConstraints::value_type`] and `super::wire_override`).

use crate::tree_walk::nested_meta;
use std::cmp::Ordering;

use syn::{Attribute, Expr, ExprLit, Lit};

/// Field-level validation / documentation constraints carried by
/// `#[schema(...)]`.
///
/// Every field is `Option<_>` so an unset key means "no constraint".  The
/// shape mirrors the corresponding fields on
/// [`vespera_core::schema::Schema`] one-for-one — keep them in sync.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct SchemaConstraints {
    // ── string / array length ────────────────────────────────────────
    pub min_length: Option<usize>,
    pub max_length: Option<usize>,
    pub pattern: Option<String>,

    // ── numeric range ────────────────────────────────────────────────
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub exclusive_minimum: Option<bool>,
    pub exclusive_maximum: Option<bool>,
    pub multiple_of: Option<f64>,

    // ── array constraints ────────────────────────────────────────────
    pub min_items: Option<usize>,
    pub max_items: Option<usize>,
    pub unique_items: Option<bool>,

    // ── OpenAPI annotations (no runtime validation) ──────────────────
    pub format: Option<String>,
    pub example: Option<serde_json::Value>,
    pub read_only: Option<bool>,
    pub write_only: Option<bool>,

    // ── nested validation ───────────────────────────────────────────
    /// When `Some(true)`, the field is recursively validated by
    /// invoking `garde::Validate::validate_into` on its value.  The
    /// path of any reported error is prefixed with the field name
    /// (e.g. `"address.city"`), and garde's runtime impls for
    /// `Option`, `Vec`, `HashMap`, `BTreeMap` automatically handle
    /// unwrapping / iteration.  This corresponds to
    /// `#[garde(dive)]` semantics and is opt-in to avoid accidental
    /// trait-bound failures on field types that don't implement
    /// `garde::Validate` (e.g. `chrono::DateTime`, `uuid::Uuid`,
    /// most third-party newtypes).
    pub dive: Option<bool>,

    // ── schema-generation override ───────────────────────────────────
    /// When `Some(true)`, the field's OpenAPI schema is forced to the
    /// "any JSON value" schema `{}` regardless of its Rust type, AND the
    /// compile-time `#[derive(Schema)]` leaf-type assertion is skipped
    /// for this field.  Use this to opt a field out of strict
    /// "every-custom-type-must-derive-Schema" checking when the field
    /// is intentionally arbitrary / opaque JSON.  Bare form
    /// `#[schema(any)]` sets it to `true`; an explicit
    /// `#[schema(any = false)]` is also accepted. A `value_type` on the same
    /// field wins over it: the field is then documented by that type and its
    /// leaf assertion is not skipped (see [`SchemaConstraints::any_decides`]).
    pub any: Option<bool>,

    /// `#[schema(value_type = T)]`: document the field (or, on a container,
    /// the whole type) with `T`'s schema instead of the Rust type's. Needed
    /// whenever serde writes something other than the declared type —
    /// `#[serde(with = "..")]`, `serialize_with`, `into`, … — e.g.
    /// `#[serde(with = "chrono::serde::ts_seconds")] DateTime<Utc>` is an
    /// integer on the wire: `#[schema(value_type = i64)]`.
    pub value_type: Option<SchemaValueType>,
}

/// The `T` of `#[schema(value_type = T)]`.
///
/// A newtype so [`SchemaConstraints`] keeps its `Debug` / `PartialEq`
/// derives (syn only implements them on `syn::Type` with `extra-traits`);
/// both compare / print the type's tokens.
#[derive(Clone)]
pub struct SchemaValueType(pub syn::Type);

impl SchemaValueType {
    fn tokens(&self) -> String {
        quote::ToTokens::to_token_stream(&self.0).to_string()
    }
}

impl PartialEq for SchemaValueType {
    fn eq(&self, other: &Self) -> bool {
        self.tokens() == other.tokens()
    }
}

impl std::fmt::Debug for SchemaValueType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SchemaValueType({})", self.tokens())
    }
}

impl SchemaConstraints {
    /// `true` when no constraint keys were present on the field.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.min_length.is_none()
            && self.max_length.is_none()
            && self.pattern.is_none()
            && self.minimum.is_none()
            && self.maximum.is_none()
            && self.exclusive_minimum.is_none()
            && self.exclusive_maximum.is_none()
            && self.multiple_of.is_none()
            && self.min_items.is_none()
            && self.max_items.is_none()
            && self.unique_items.is_none()
            && self.format.is_none()
            && self.example.is_none()
            && self.read_only.is_none()
            && self.write_only.is_none()
            && self.dive.is_none()
            && self.any.is_none()
            && self.value_type.is_none()
    }

    /// `true` when the field is marked `#[schema(any)]` (intentionally
    /// opaque value — skips the derive-Schema leaf-type assertion AND
    /// overrides the emitted schema to the any-value `{}`).
    #[must_use]
    pub fn is_any(&self) -> bool {
        self.any == Some(true)
    }

    /// `true` when `#[schema(any)]` decides the field's schema: it is set and
    /// no `value_type` overrides it. The `value_type` wins over `any` (the
    /// module doc of `wire_override`), so every check that `any` suppresses
    /// (the emitted schema, the garde rules, the leaf assertion, the
    /// parameter, the flattened member) asks this instead of [`Self::is_any`].
    #[must_use]
    pub fn any_decides(&self) -> bool {
        self.is_any() && self.value_type.is_none()
    }

    /// `true` when at least one constraint produces a `garde` runtime rule
    /// (excludes pure-OpenAPI annotations such as `example` / `read_only` /
    /// `write_only` / `unique_items` / `exclusive_minimum` /
    /// `exclusive_maximum` / `multiple_of`, which have no garde counterpart).
    ///
    /// Consumed by `garde_emit::emit_garde_validate` (gated on the
    /// `validation` feature) and by the unit tests below.  When the macro
    /// crate is compiled with default features (e.g. during
    /// `cargo publish --dry-run`), the call site in `garde_emit` is
    /// stripped out and only the tests reference this method — so
    /// silence `dead_code` only in that configuration.
    #[must_use]
    #[cfg_attr(not(feature = "validation"), allow(dead_code))]
    pub fn has_runtime_rule(&self) -> bool {
        self.min_length.is_some()
            || self.max_length.is_some()
            || self.pattern.is_some()
            || self.minimum.is_some()
            || self.maximum.is_some()
            || self.min_items.is_some()
            || self.max_items.is_some()
            || matches!(
                self.format.as_deref(),
                Some("email" | "uri" | "url" | "ipv4" | "ipv6" | "ip")
            )
            || self.dive == Some(true)
    }
}

/// Extract all field-level `#[schema(...)]` validation / documentation
/// constraints from `attrs`.
///
/// Unknown keys are **silently ignored** so that struct-level keys
/// (`name`, `ref`, `nullable`) and future additions don't break this
/// parser when it walks a struct-level `#[schema(...)]` attribute.  A
/// **recognized** key with a malformed value is an error: silently dropping
/// known constraints makes both OpenAPI output and generated garde validators
/// lie about user intent.
///
/// This infallible reader is only reached for attributes that
/// [`try_extract_schema_constraints`] has already accepted: the derive entry
/// points run that check first and emit `compile_error!` on a malformed key.
/// For an attribute it rejects, this returns the default (no constraints at
/// all, valid keys included), so it must not be the first reader of an
/// attribute.
#[must_use]
pub fn extract_schema_constraints(attrs: &[Attribute]) -> SchemaConstraints {
    try_extract_schema_constraints(attrs).unwrap_or_default()
}

/// Fallible variant used by macro entry points to emit `compile_error!` for
/// malformed values of known `#[schema(...)]` keys.
pub fn try_extract_schema_constraints(attrs: &[Attribute]) -> syn::Result<SchemaConstraints> {
    let mut out = SchemaConstraints::default();
    for attr in attrs {
        if !attr.path().is_ident("schema") {
            continue;
        }
        nested_meta(attr, &mut |meta| {
            // ── string / array length ────────────────────────────────
            if meta.path.is_ident("min_length") {
                out.min_length = Some(parse_usize(&meta)?);
            } else if meta.path.is_ident("max_length") {
                out.max_length = Some(parse_usize(&meta)?);
            } else if meta.path.is_ident("pattern") {
                out.pattern = Some(parse_str(&meta)?);
            }
            // ── numeric range ────────────────────────────────────────
            else if meta.path.is_ident("minimum") {
                out.minimum = Some(parse_f64(&meta, "minimum", false)?);
            } else if meta.path.is_ident("maximum") {
                out.maximum = Some(parse_f64(&meta, "maximum", true)?);
            } else if meta.path.is_ident("exclusive_minimum") {
                out.exclusive_minimum = Some(parse_bool_or_default_true(&meta)?);
            } else if meta.path.is_ident("exclusive_maximum") {
                out.exclusive_maximum = Some(parse_bool_or_default_true(&meta)?);
            } else if meta.path.is_ident("multiple_of") {
                out.multiple_of = Some(parse_multiple_of(&meta)?);
            }
            // ── array constraints ────────────────────────────────────
            else if meta.path.is_ident("min_items") {
                out.min_items = Some(parse_usize(&meta)?);
            } else if meta.path.is_ident("max_items") {
                out.max_items = Some(parse_usize(&meta)?);
            } else if meta.path.is_ident("unique_items") {
                out.unique_items = Some(parse_bool_or_default_true(&meta)?);
            }
            // ── OpenAPI annotations ──────────────────────────────────
            else if meta.path.is_ident("format") {
                out.format = Some(parse_str(&meta)?);
            } else if meta.path.is_ident("example") {
                out.example = Some(parse_example_value(&meta)?);
            } else if meta.path.is_ident("read_only") {
                out.read_only = Some(parse_bool_or_default_true(&meta)?);
            } else if meta.path.is_ident("write_only") {
                out.write_only = Some(parse_bool_or_default_true(&meta)?);
            } else if meta.path.is_ident("dive") {
                // Opt-in recursive validation.  Mirrors `#[garde(dive)]`:
                // emits a `Validate::validate_into` call so nested
                // structs, `Vec<Validate>`, `Option<Validate>`,
                // `HashMap<_, Validate>` are validated transparently
                // and errors carry dotted paths like "address.city".
                out.dive = Some(parse_bool_or_default_true(&meta)?);
            } else if meta.path.is_ident("any") {
                // Bare `#[schema(any)]` (or explicit `any = true/false`)
                // opts the field out of strict schema enforcement: the
                // emitted schema is the any-value `{}` (intentionally
                // opaque arbitrary JSON), and the derive-Schema
                // compile-time leaf-type assertion is skipped for
                // this field. Use for fields whose Rust type is some
                // custom shape the OpenAPI document is meant to leave
                // unspecified.
                out.any = Some(parse_bool_or_default_true(&meta)?);
            } else if meta.path.is_ident("value_type") {
                // A type, not an expression: `Vec<String>` would not parse
                // as an `Expr` in the unknown-key branch below.
                out.value_type = Some(SchemaValueType(meta.value()?.parse()?));
            } else {
                // Unknown key — could be a struct-level key like `name`,
                // `ref`, `nullable`, `default` that lives on the same
                // `#[schema(...)]` attribute.  Consume any `= value` or
                // `(...)` payload so `parse_nested_meta` doesn't fail at
                // the trailing comma.
                if meta.input.peek(syn::token::Paren) {
                    meta.input.parse::<proc_macro2::Group>()?;
                } else if let Ok(value) = meta.value() {
                    let _: syn::Expr = value.parse()?;
                }
            }
            Ok(())
        })?;
    }
    Ok(out)
}

// ── primitive value helpers ──────────────────────────────────────────

fn parse_usize(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<usize> {
    let lit: syn::LitInt = meta.value()?.parse()?;
    lit.base10_parse::<usize>()
}

/// A finite numeric literal for `key`: `1e999` parses to infinity, which
/// JSON cannot hold (it would be documented as `null`). `upper` tells a maximum
/// from a minimum for an inexact integer literal ([`outward_bound`]).
fn parse_f64(meta: &syn::meta::ParseNestedMeta<'_>, key: &str, upper: bool) -> syn::Result<f64> {
    let expr: Expr = meta.value()?.parse()?;
    let value = expr_to_f64(&expr)?;
    if !value.is_finite() {
        return Err(syn::Error::new_spanned(
            expr,
            format!("`{key}` must be a finite number (got {value})"),
        ));
    }
    Ok(outward_bound(&expr, value, upper))
}

/// `multiple_of`: JSON Schema requires a number strictly greater than 0.
fn parse_multiple_of(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<f64> {
    parse_checked_f64(
        meta,
        "multiple_of",
        |value| value.is_finite() && value > 0.0,
        "a finite number greater than 0",
    )
}

/// A numeric literal for `key` that satisfies `valid` (else a spanned error
/// saying it must be `expected`).
fn parse_checked_f64(
    meta: &syn::meta::ParseNestedMeta<'_>,
    key: &str,
    valid: fn(f64) -> bool,
    expected: &str,
) -> syn::Result<f64> {
    let expr: Expr = meta.value()?.parse()?;
    let value = expr_to_f64(&expr)?;
    if valid(value) {
        return Ok(value);
    }
    Err(syn::Error::new_spanned(
        expr,
        format!("`{key}` must be {expected} (got {value})"),
    ))
}

/// `value`, the nearest `f64` to the numeric literal `expr`, moved outward when
/// that rounding is inexact: an integer past 2^53 can round toward the inside
/// of an inclusive bound (`max = 9007199254740993` would document
/// `9007199254740992`), so a maximum rounded down goes up (`upper`) and a
/// minimum rounded up goes down. An exact value, and any non-integer
/// expression, is returned as it is.
pub(super) fn outward_bound(expr: &Expr, value: f64, upper: bool) -> f64 {
    match integer_literal(expr) {
        Some((negative, magnitude)) => match cmp_exact(value, negative, magnitude) {
            Ordering::Less if upper => value.next_up(),
            Ordering::Greater if !upper => value.next_down(),
            _ => value,
        },
        None => value,
    }
}

/// Orders the finite `value` against the exact integer `-magnitude` when
/// `negative`, else `magnitude`. Every Rust integer literal has a magnitude
/// that fits `u128` (a negated `i128::MIN` is `2^127`), so no literal is out of
/// reach. `value` is integral (an inexact literal is past 2^53), so the cast is
/// exact below 2^128, and `value` at or past 2^128 is above every `u128`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)] // f64 <-> u128 on integral values
fn cmp_exact(value: f64, negative: bool, magnitude: u128) -> Ordering {
    let abs = value.abs();
    let by_magnitude = if abs >= u128::MAX as f64 {
        Ordering::Greater
    } else {
        (abs as u128).cmp(&magnitude)
    };
    if negative {
        by_magnitude.reverse()
    } else {
        by_magnitude
    }
}

/// The value of an integer literal as `(negative, magnitude)`: each leading
/// `-` flips the sign. `None` for a non-integer or a literal that does not fit
/// `u128`.
fn integer_literal(expr: &Expr) -> Option<(bool, u128)> {
    match expr {
        Expr::Lit(ExprLit {
            lit: Lit::Int(int), ..
        }) => int
            .base10_parse::<u128>()
            .ok()
            .map(|magnitude| (false, magnitude)),
        Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => {
            integer_literal(&unary.expr).map(|(negative, magnitude)| (!negative, magnitude))
        }
        _ => None,
    }
}

/// A numeric literal expression (`5`, `0.5`, `-10`, `-0.5`) as `f64`.
///
/// Shared with the `#[garde(range(...))]` reader in [`super::garde_rules`].
pub(super) fn expr_to_f64(expr: &Expr) -> syn::Result<f64> {
    match expr {
        Expr::Lit(ExprLit {
            lit: Lit::Float(f), ..
        }) => f.base10_parse::<f64>(),
        Expr::Lit(ExprLit {
            lit: Lit::Int(i), ..
        }) => i.base10_parse::<f64>(),
        // Allow `minimum = -5` etc. — negation parses as a unary expression.
        Expr::Unary(unary) => {
            if let syn::UnOp::Neg(_) = unary.op
                && let Expr::Lit(ExprLit { lit, .. }) = &*unary.expr
            {
                let positive = match lit {
                    Lit::Float(f) => f.base10_parse::<f64>()?,
                    Lit::Int(i) => i.base10_parse::<f64>()?,
                    other => {
                        return Err(syn::Error::new_spanned(
                            other,
                            "expected a numeric literal after `-`",
                        ));
                    }
                };
                return Ok(-positive);
            }
            Err(syn::Error::new_spanned(unary, "expected a numeric literal"))
        }
        other => Err(syn::Error::new_spanned(
            other,
            "expected a numeric literal (int or float)",
        )),
    }
}

fn parse_str(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<String> {
    let lit: syn::LitStr = meta.value()?.parse()?;
    Ok(lit.value())
}

/// Parse a boolean attribute that may also appear as a bare keyword.
///
/// `#[schema(read_only)]`         → `true`
/// `#[schema(read_only = true)]`  → `true`
/// `#[schema(read_only = false)]` → `false`
fn parse_bool_or_default_true(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<bool> {
    // Try to parse a value; if there is no `=` after the key, fall back to
    // `true` (bare-keyword form).
    let Ok(value) = meta.value() else {
        return Ok(true);
    };
    let lit: syn::LitBool = value.parse()?;
    Ok(lit.value)
}

/// Parse an `example = ...` value into a `serde_json::Value`.
///
/// Accepts string / integer / float / boolean literals, and `null`.  More
/// complex shapes (objects, arrays) are not supported in attribute form.
/// (`#[schema(default = ..)]` sets the OpenAPI `default`, not an example.)
fn parse_example_value(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<serde_json::Value> {
    let value = meta.value()?;
    let expr: Expr = value.parse()?;
    expr_to_json_value(&expr)
}

fn expr_to_json_value(expr: &Expr) -> syn::Result<serde_json::Value> {
    match expr {
        Expr::Lit(ExprLit { lit, .. }) => lit_to_json_value(lit),
        Expr::Unary(unary) => {
            if let syn::UnOp::Neg(_) = unary.op
                && let Expr::Lit(ExprLit { lit, .. }) = unary.expr.as_ref()
            {
                // Integers negate exactly (`-5` stays an integer and
                // `i64::MIN` round-trips).
                if let Lit::Int(int) = lit {
                    return int_to_json_value(int, true);
                }
                let positive = lit_to_json_value(lit)?;
                if let Some(n) = positive.as_f64() {
                    return Ok(serde_json::json!(-n));
                }
            }
            Err(syn::Error::new_spanned(
                expr,
                "expected a literal after `-`",
            ))
        }
        Expr::Path(path) if path.path.is_ident("null") => Ok(serde_json::Value::Null),
        other => Err(syn::Error::new_spanned(
            other,
            "expected a literal value (string / int / float / bool / null)",
        )),
    }
}

fn lit_to_json_value(lit: &Lit) -> syn::Result<serde_json::Value> {
    match lit {
        Lit::Str(s) => Ok(serde_json::Value::String(s.value())),
        Lit::Bool(b) => Ok(serde_json::Value::Bool(b.value)),
        Lit::Int(i) => int_to_json_value(i, false),
        Lit::Float(f) => finite_example(f.base10_parse::<f64>()?, f),
        other => Err(syn::Error::new_spanned(
            other,
            "unsupported literal type for `example`",
        )),
    }
}

/// A float `example` as JSON: JSON cannot hold a non-finite number
/// (`json!(f64::INFINITY)` is `null`), so `1e999` is a spanned error.
fn finite_example(value: f64, span: &impl quote::ToTokens) -> syn::Result<serde_json::Value> {
    if value.is_finite() {
        return Ok(serde_json::json!(value));
    }
    Err(syn::Error::new_spanned(
        span,
        "`example` must be a finite number",
    ))
}

/// An integer literal (negated when `negative`) as an exact JSON integer
/// (`i64`, else `u64`); a value outside both ranges becomes the nearest
/// float rather than a compile error (an error when even that overflows).
#[allow(clippy::cast_precision_loss)] // the nearest float is the intent
fn int_to_json_value(int: &syn::LitInt, negative: bool) -> syn::Result<serde_json::Value> {
    let Ok(value) = int.base10_parse::<i128>() else {
        let float = int.base10_parse::<f64>()?;
        return finite_example(if negative { -float } else { float }, int);
    };
    let value = if negative { -value } else { value };
    Ok(i64::try_from(value)
        .map(serde_json::Value::from)
        .or_else(|_| u64::try_from(value).map(serde_json::Value::from))
        .unwrap_or_else(|_| serde_json::json!(value as f64)))
}

// ── tests ────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    fn parse(attrs: &[Attribute]) -> SchemaConstraints {
        try_extract_schema_constraints(attrs).expect("schema attrs parse")
    }

    fn parse_err(attrs: &[Attribute]) -> syn::Error {
        try_extract_schema_constraints(attrs).expect_err("schema attrs must fail")
    }

    #[test]
    fn empty_attrs_produce_empty_constraints() {
        let c = parse(&[]);
        assert!(c.is_empty());
        assert!(!c.has_runtime_rule());
    }

    #[test]
    fn unrelated_attrs_are_ignored() {
        let c = parse(&[parse_quote!(#[serde(rename = "x")])]);
        assert!(c.is_empty());
    }

    #[test]
    fn struct_level_keys_are_ignored() {
        // `name`, `ref`, `nullable`, `default` are handled by other parsers;
        // this parser must walk the same `#[schema(...)]` attribute without
        // tripping on them.
        let c = parse(&[parse_quote!(#[schema(name = "Foo", nullable)])]);
        assert!(c.is_empty());
    }

    #[test]
    fn min_max_length_int_literals() {
        let c = parse(&[parse_quote!(#[schema(min_length = 3, max_length = 64)])]);
        assert_eq!(c.min_length, Some(3));
        assert_eq!(c.max_length, Some(64));
        assert!(c.has_runtime_rule());
    }

    #[test]
    fn pattern_str_literal() {
        let c = parse(&[parse_quote!(#[schema(pattern = "^[a-z]+$")])]);
        assert_eq!(c.pattern.as_deref(), Some("^[a-z]+$"));
    }

    #[test]
    fn minimum_maximum_accept_both_int_and_float() {
        let c1 = parse(&[parse_quote!(#[schema(minimum = 0, maximum = 150)])]);
        assert_eq!(c1.minimum, Some(0.0));
        assert_eq!(c1.maximum, Some(150.0));
        let c2 = parse(&[parse_quote!(#[schema(minimum = 0.5, maximum = 99.9)])]);
        assert_eq!(c2.minimum, Some(0.5));
        assert_eq!(c2.maximum, Some(99.9));
    }

    #[test]
    fn negative_minimum() {
        let c = parse(&[parse_quote!(#[schema(minimum = -10)])]);
        assert_eq!(c.minimum, Some(-10.0));
    }

    #[test]
    fn exclusive_bounds_default_to_true_when_bare() {
        let c = parse(&[parse_quote!(#[schema(exclusive_minimum, exclusive_maximum)])]);
        assert_eq!(c.exclusive_minimum, Some(true));
        assert_eq!(c.exclusive_maximum, Some(true));
    }

    #[test]
    fn exclusive_bounds_explicit_false() {
        let c = parse(&[parse_quote!(#[schema(exclusive_minimum = false)])]);
        assert_eq!(c.exclusive_minimum, Some(false));
    }

    #[test]
    fn multiple_of_float() {
        let c = parse(&[parse_quote!(#[schema(multiple_of = 0.25)])]);
        assert_eq!(c.multiple_of, Some(0.25));
    }

    #[test]
    fn min_max_items_with_unique() {
        let c = parse(&[parse_quote!(#[schema(min_items = 1, max_items = 5, unique_items)])]);
        assert_eq!(c.min_items, Some(1));
        assert_eq!(c.max_items, Some(5));
        assert_eq!(c.unique_items, Some(true));
    }

    #[test]
    fn format_strings() {
        let c = parse(&[parse_quote!(#[schema(format = "email")])]);
        assert_eq!(c.format.as_deref(), Some("email"));
        assert!(c.has_runtime_rule());

        let c2 = parse(&[parse_quote!(#[schema(format = "uuid")])]);
        // uuid has no garde rule — annotation only, no runtime rule.
        assert!(!c2.has_runtime_rule());
    }

    #[test]
    fn example_with_various_literal_kinds() {
        let c = parse(&[parse_quote!(#[schema(example = "hello")])]);
        assert_eq!(c.example, Some(serde_json::json!("hello")));

        let c = parse(&[parse_quote!(#[schema(example = 42)])]);
        assert_eq!(c.example, Some(serde_json::json!(42)));

        let c = parse(&[parse_quote!(#[schema(example = 2.5)])]);
        assert_eq!(c.example, Some(serde_json::json!(2.5)));

        let c = parse(&[parse_quote!(#[schema(example = true)])]);
        assert_eq!(c.example, Some(serde_json::json!(true)));

        let c = parse(&[parse_quote!(#[schema(example = -5)])]);
        assert_eq!(c.example, Some(serde_json::json!(-5)));
    }

    #[test]
    fn read_only_write_only_bare_and_explicit() {
        let c = parse(&[parse_quote!(#[schema(read_only, write_only = false)])]);
        assert_eq!(c.read_only, Some(true));
        assert_eq!(c.write_only, Some(false));
    }

    #[test]
    fn dive_bare_keyword_defaults_to_true() {
        let c = parse(&[parse_quote!(#[schema(dive)])]);
        assert_eq!(c.dive, Some(true));
        assert!(c.has_runtime_rule(), "dive should count as a runtime rule");
    }

    #[test]
    fn dive_explicit_false_disables_runtime_rule() {
        let c = parse(&[parse_quote!(#[schema(dive = false)])]);
        assert_eq!(c.dive, Some(false));
        assert!(
            !c.has_runtime_rule(),
            "dive = false must not register a runtime rule"
        );
    }

    #[test]
    fn dive_combines_with_other_constraints() {
        let c = parse(&[parse_quote!(#[schema(min_items = 1, max_items = 10, dive)])]);
        assert_eq!(c.min_items, Some(1));
        assert_eq!(c.max_items, Some(10));
        assert_eq!(c.dive, Some(true));
    }

    #[test]
    fn mixed_struct_and_field_keys_in_one_attr_are_partitioned_correctly() {
        // A user might write a single `#[schema(name = "...", min_length = 3)]`.
        // The struct-level `name` is ignored here; the field-level
        // `min_length` is parsed.
        let c = parse(&[parse_quote!(#[schema(name = "MyType", min_length = 3)])]);
        assert!(c.name_unaffected());
        assert_eq!(c.min_length, Some(3));
    }

    #[test]
    fn multiple_schema_attrs_accumulate() {
        let attrs: [Attribute; 2] = [
            parse_quote!(#[schema(min_length = 3)]),
            parse_quote!(#[schema(max_length = 32, format = "email")]),
        ];
        let c = parse(&attrs);
        assert_eq!(c.min_length, Some(3));
        assert_eq!(c.max_length, Some(32));
        assert_eq!(c.format.as_deref(), Some("email"));
    }

    impl SchemaConstraints {
        // helper for the partitioning test above — kept private to the
        // tests module so it doesn't pollute the public surface.
        fn name_unaffected(&self) -> bool {
            self.format.is_none() && self.example.is_none() && self.read_only.is_none()
        }
    }

    // ── extra coverage tests ─────────────────────────────────────────

    #[test]
    fn negative_float_minimum() {
        // Exercises the `Lit::Float` arm inside parse_f64's unary-minus
        // branch (not the Int arm that `negative_minimum` covers).
        let c = parse(&[parse_quote!(#[schema(minimum = -0.5)])]);
        assert_eq!(c.minimum, Some(-0.5));
    }

    #[test]
    fn example_negative_float_round_trips_as_f64() {
        // Negative float literal must serialize as a JSON number with
        // a fractional component — covers the `positive.as_f64()`
        // branch inside expr_to_json_value (the i64 fast path above
        // it is exercised separately by `example_with_various_...`).
        let c = parse(&[parse_quote!(#[schema(example = -2.5)])]);
        assert_eq!(c.example, Some(serde_json::json!(-2.5)));
    }

    /// Integer examples beyond `i64` stay exact `u64` JSON numbers (and
    /// `i64::MIN` an integer); anything wider falls back to a float.
    #[rstest::rstest]
    #[case::u64_max(parse_quote!(#[schema(example = 18446744073709551615)]), serde_json::json!(u64::MAX))]
    #[case::i64_min(parse_quote!(#[schema(example = -9223372036854775808)]), serde_json::json!(i64::MIN))]
    #[case::beyond_u64(parse_quote!(#[schema(example = 18446744073709551616)]), serde_json::json!(2_f64.powi(64)))]
    #[case::below_i64(parse_quote!(#[schema(example = -9223372036854775809)]), serde_json::json!(-(2_f64.powi(63))))]
    #[case::beyond_i128(parse_quote!(#[schema(example = 340282366920938463463374607431768211456)]), serde_json::json!(2_f64.powi(128)))]
    #[case::below_i128(parse_quote!(#[schema(example = -340282366920938463463374607431768211456)]), serde_json::json!(-(2_f64.powi(128))))]
    fn example_wide_integers(#[case] attr: Attribute, #[case] expected: serde_json::Value) {
        assert_eq!(parse(&[attr]).example, Some(expected));
    }

    #[test]
    fn example_null_literal_yields_json_null() {
        let c = parse(&[parse_quote!(#[schema(example = null)])]);
        assert_eq!(c.example, Some(serde_json::Value::Null));
    }

    /// L5: JSON cannot hold a non-finite number (`1e999` parses to infinity,
    /// documented as `null`), and JSON Schema's `multipleOf` must be > 0.
    #[rstest::rstest]
    #[case::minimum_infinite(parse_quote!(#[schema(minimum = 1e999)]), "`minimum` must be a finite number")]
    #[case::maximum_infinite(parse_quote!(#[schema(maximum = -1e999)]), "`maximum` must be a finite number")]
    #[case::multiple_of_infinite(parse_quote!(#[schema(multiple_of = 1e999)]), "`multiple_of` must be a finite number greater than 0")]
    #[case::multiple_of_zero(parse_quote!(#[schema(multiple_of = 0)]), "`multiple_of` must be a finite number greater than 0 (got 0)")]
    #[case::multiple_of_negative(parse_quote!(#[schema(multiple_of = -1)]), "`multiple_of` must be a finite number greater than 0 (got -1)")]
    fn non_finite_and_non_positive_numbers_are_rejected(
        #[case] attr: Attribute,
        #[case] message: &str,
    ) {
        let err = parse_err(&[attr]);
        assert!(err.to_string().contains(message), "{err}");
    }

    /// Round 18 L-2: a non-finite `example` (a float overflowing to infinity,
    /// or an integer literal too long even for `f64`) was documented as
    /// `null`, and its negation failed with "expected a literal after `-`".
    #[rstest::rstest]
    #[case::float_infinite("1e999".to_owned())]
    #[case::negative_float_infinite("-1e999".to_owned())]
    #[case::integer_infinite("9".repeat(400))]
    #[case::negative_integer_infinite(format!("-{}", "9".repeat(400)))]
    fn non_finite_example_is_rejected(#[case] value: String) {
        let input: syn::DeriveInput =
            syn::parse_str(&format!("#[schema(example = {value})] struct S;")).unwrap();
        let err = parse_err(&input.attrs);
        assert!(
            err.to_string()
                .contains("`example` must be a finite number"),
            "{err}"
        );
    }

    #[test]
    fn large_finite_examples_stay_numbers() {
        let c = parse(&[parse_quote!(#[schema(example = 1e300)])]);
        assert_eq!(c.example, Some(serde_json::json!(1e300)));
        let c =
            parse(&[parse_quote!(#[schema(example = -340282366920938463463374607431768211456)])]);
        assert_eq!(
            c.example,
            Some(serde_json::json!(-3.402_823_669_209_385e38))
        );
    }

    #[test]
    fn negative_non_literal_minimum_is_rejected() {
        let err = parse_err(&[parse_quote!(#[schema(minimum = -CONST)])]);
        assert!(err.to_string().contains("expected a numeric literal"));
    }

    #[test]
    fn non_unary_non_lit_minimum_expr_is_rejected() {
        let err = parse_err(&[parse_quote!(#[schema(minimum = foo())])]);
        assert!(err.to_string().contains("expected a numeric literal"));
    }

    #[test]
    fn non_neg_unary_minimum_expr_is_rejected() {
        let err = parse_err(&[parse_quote!(#[schema(minimum = !5)])]);
        assert!(err.to_string().contains("expected a numeric literal"));
    }

    #[test]
    fn negative_non_numeric_literal_minimum_is_rejected() {
        let c1 = parse_err(&[parse_quote!(#[schema(minimum = -true)])]);
        assert!(c1.to_string().contains("expected a numeric literal"));
        let c2 = parse_err(&[parse_quote!(#[schema(minimum = -"x")])]);
        assert!(c2.to_string().contains("expected a numeric literal"));
    }

    #[test]
    fn example_negative_non_lit_is_rejected() {
        let err = parse_err(&[parse_quote!(#[schema(example = -CONST)])]);
        assert!(err.to_string().contains("expected a literal"));
    }

    #[test]
    fn example_non_lit_non_path_is_rejected() {
        let err = parse_err(&[parse_quote!(#[schema(example = some_fn())])]);
        assert!(err.to_string().contains("expected a literal value"));
    }

    #[test]
    fn example_byte_string_literal_is_rejected() {
        let err = parse_err(&[parse_quote!(#[schema(example = b"bytes")])]);
        assert!(err.to_string().contains("unsupported literal type"));
    }

    #[test]
    fn unknown_key_with_value_is_consumed_without_error() {
        // The `else { ... }` branch inside `parse_nested_meta` must
        // consume any `= value` payload of an unrecognised key so
        // sibling keys still parse.  Pair an unknown key WITH a
        // recognised one to confirm the latter still lands.
        let c = parse(&[parse_quote!(#[schema(unknown_key = "value", min_length = 3)])]);
        assert_eq!(c.min_length, Some(3));
    }

    #[test]
    fn bare_unknown_key_does_not_panic() {
        // Bare keyword form of an unknown key — `meta.value()` will
        // return Err, the `if let Ok(value)` falls through, and
        // parse_nested_meta moves on.
        let c = parse(&[parse_quote!(#[schema(unknown_bare_kw, min_length = 3)])]);
        assert_eq!(c.min_length, Some(3));
    }

    #[test]
    fn unknown_key_with_list_payload_is_consumed() {
        // `#[schema(unknown(a, b = 1), min_length = 3)]`: the `(...)` payload
        // of an unrecognised key must not abort the walk.
        let c = parse(&[parse_quote!(#[schema(unknown(a, b = 1), min_length = 3)])]);
        assert_eq!(c.min_length, Some(3));
    }

    // ── `any` flag tests ────────────────────────────────────────────

    #[test]
    fn bare_any_defaults_to_true() {
        let c = parse(&[parse_quote!(#[schema(any)])]);
        assert_eq!(c.any, Some(true));
        assert!(c.is_any());
        // `any` is NOT a runtime rule — it's a schema-shape override.
        assert!(!c.has_runtime_rule());
    }

    #[test]
    fn any_explicit_false_disables_override() {
        let c = parse(&[parse_quote!(#[schema(any = false)])]);
        assert_eq!(c.any, Some(false));
        assert!(!c.is_any());
    }

    #[test]
    fn any_combines_with_other_constraints() {
        // `any` overrides the schema to object, but a user might still
        // ask for OpenAPI documentation annotations to ride along.
        let c = parse(&[parse_quote!(#[schema(any, read_only)])]);
        assert_eq!(c.any, Some(true));
        assert_eq!(c.read_only, Some(true));
    }

    #[test]
    fn is_empty_accounts_for_any() {
        let c = parse(&[parse_quote!(#[schema(any)])]);
        assert!(
            !c.is_empty(),
            "a field carrying only `#[schema(any)]` must not be reported empty"
        );
    }

    #[rstest::rstest]
    #[case("uri")]
    #[case("url")]
    #[case("ipv4")]
    #[case("ipv6")]
    #[case("ip")]
    fn garde_formats_are_runtime_rules(#[case] format: &str) {
        let item: syn::ItemStruct =
            syn::parse_str(&format!(r#"#[schema(format = "{format}")] struct Value;"#)).unwrap();
        assert!(parse(&item.attrs).has_runtime_rule());
    }

    // ── `value_type` ────────────────────────────────────────────────

    #[rstest::rstest]
    #[case::primitive("#[schema(value_type = i64)]", "SchemaValueType(i64)")]
    #[case::generic(
        "#[schema(value_type = Vec<String>, unique_items)]",
        "SchemaValueType(Vec < String >)"
    )]
    #[case::path(
        "#[schema(name = \"X\", value_type = crate::Wire)]",
        "SchemaValueType(crate :: Wire)"
    )]
    fn value_type_is_parsed_as_a_type(#[case] src: &str, #[case] expected: &str) {
        let item: syn::ItemStruct = syn::parse_str(&format!("{src} struct S;")).unwrap();
        let c = parse(&item.attrs);
        assert_eq!(format!("{:?}", c.value_type.as_ref().unwrap()), expected);
        assert!(!c.is_empty());
        assert!(!c.has_runtime_rule());
    }

    #[test]
    fn value_type_equality_compares_tokens() {
        let a = parse(&[parse_quote!(#[schema(value_type = Vec<i64>)])]);
        let b = parse(&[parse_quote!(#[schema(value_type = Vec < i64 >)])]);
        let c = parse(&[parse_quote!(#[schema(value_type = i64)])]);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn value_type_without_a_type_is_rejected() {
        let err = parse_err(&[parse_quote!(#[schema(value_type = 1)])]);
        assert!(err.to_string().contains("expected"), "{err}");
    }
}

#[cfg(test)]
mod tests_bounds;
