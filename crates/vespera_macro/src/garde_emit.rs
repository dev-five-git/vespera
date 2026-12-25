//! Code generation for `impl ::vespera::__validation::garde::Validate`.
//!
//! When the `validation` feature is enabled on `vespera_macro`,
//! `#[derive(Schema)]` calls [`emit_garde_validate`] to produce a
//! token stream containing the `Validate` trait implementation.  The
//! generated code references garde indirectly via the facade module
//! `::vespera::__validation::garde::...` so user crates never need to
//! depend on `garde` directly.
//!
//! ## Limitations (v1)
//!
//! - **Enums**: no `Validate` impl is emitted.
//! - **Generic / lifetime-parameterised structs**: if the struct has a
//!   runtime validation rule that serde reads and also any generic parameter,
//!   the macro emits a `compile_error!` rather than guessing at trait bounds.
//!   A rule only on a serde-skipped field gets an empty impl, and
//!   annotation-only constraints never error.
//! - **Tuple / unit structs**: no `Validate` impl is emitted.
//! - **`format = "uuid"`**: produces an OpenAPI annotation only; garde
//!   has no built-in UUID validator, and we don't synthesise one.
//! - **`exclusive_minimum` / `exclusive_maximum`**: OpenAPI annotation
//!   only; garde's `range` rule is inclusive on both sides.
//! - **`multiple_of`**: OpenAPI annotation only; no garde counterpart.
//! - **`unique_items`**: OpenAPI annotation only.

// `TokenStream` and `DeriveInput` are used by both the `validation`-on
// and `validation`-off stubs of `emit_garde_validate` below, so they
// stay outside any `cfg` gate.  Everything else is only referenced from
// the `#[cfg(feature = "validation")]` code path and would trip
// `-D unused-imports` when this crate is built with default features
// (e.g. during `cargo publish --dry-run`).
use proc_macro2::TokenStream;
use syn::DeriveInput;

// `Checked` appears in the public signature of `emit_garde_validate`, so it
// must be in scope in BOTH the `validation`-on and `validation`-off arms — the
// off-arm signature still names the type even though it ignores the argument.
use crate::schema_impl::checked::Checked;

#[cfg(feature = "validation")]
use crate::parser::schema::schema_attrs::SchemaConstraints;
#[cfg(feature = "validation")]
use crate::schema_impl::checked::SerdeKeys;
#[cfg(feature = "validation")]
use crate::tree_walk::nested_meta;
#[cfg(feature = "validation")]
use proc_macro2::{Literal, Span};
#[cfg(feature = "validation")]
use quote::quote;
#[cfg(feature = "validation")]
use syn::{Data, Type};

/// Public entry point used by `derive_schema`.
///
/// When `validation` is **off** on `vespera_macro`, this expands to an
/// empty stub via the `#[cfg(...)]` switch at the bottom of this file.
///
/// `checked` is what the derive read off the attributes (one entry per named
/// field, in declaration order): no attribute is walked again for a field
/// without a rule.
#[cfg(feature = "validation")]
#[must_use]
pub fn emit_garde_validate(input: &DeriveInput, checked: &Checked) -> TokenStream {
    // Only structs with named fields are validated (`checked` has no entry for another
    // field); everything else produces an empty token stream so the derive remains a no-op.
    let Data::Struct(data) = &input.data else {
        return TokenStream::new();
    };
    // A rule on a serde-skipped field is never checked (see `read`), but the impl
    // is still emitted when such a rule exists: its body is empty, and that impl is
    // what lets `Validated<Json<S>>` accept the struct. A struct with no runtime
    // rule at all gets no impl, so `Validated` rejects it at compile time
    // (`crates/vespera/tests/ui/validated_payload_without_validate.rs`): its
    // annotation-only constraints (example / read_only / write_only / unique_items /
    // exclusive bounds / multiple_of / format=uuid) still made it into the schema via
    // the OpenAPI path.
    if !checked
        .fields
        .iter()
        .any(SchemaConstraints::has_runtime_rule)
    {
        return TokenStream::new();
    }
    // The fields serde reads that have a rule. serde never reads a skipped field (it
    // holds its default): a rule on it would reject every request.
    let mut read: Vec<(&syn::Field, &SchemaConstraints)> = Vec::new();
    let mut unchecked: Vec<TokenStream> = Vec::new();
    for (field, (constraints, keys)) in data
        .fields
        .iter()
        .zip(checked.fields.iter().zip(&checked.keys))
    {
        if constraints.has_runtime_rule() && !(keys.has(SerdeKeys::SKIP) && skipped_on_read(field))
        {
            read.push((field, constraints));
        } else {
            unchecked.extend(field.ident.as_ref().map(borrowed));
        }
    }
    // The impl reads the other fields too: validating a value uses all of it, so a field
    // the handler ignores gets no `dead_code` warning because another one has a rule.
    let unchecked = (!unchecked.is_empty()).then(|| quote! { let _ = (#(#unchecked,)*); });

    // Bail with a clear compile error for generic types — supporting
    // them properly would require synthesising `where` bounds based on
    // which generic parameters appear in validated field types.  Out
    // of scope for v1.  Only a rule serde reads needs those bounds: when
    // every rule sits on a skipped field, the empty impl below is emitted
    // with the struct's generics (no bounds are needed for an empty body).
    if !read.is_empty() && !input.generics.params.is_empty() {
        let msg = format!(
            "vespera::Schema validation does not yet support generic / \
             lifetime-parameterised types (struct `{}`).  Move the \
             `#[schema(...)]` constraints to a non-generic wrapper, or \
             open an issue if you need this.",
            input.ident,
        );
        return quote! { ::std::compile_error!(#msg); };
    }

    // Error paths name the field as the CLIENT sent it: serde's deserialize
    // side (`rename(deserialize = ..)` / `rename_all`, raw `r#` stripped) —
    // the same resolution the request-view schema documents.
    let container = checked.container_keys;
    let rename_all = if container.has(SerdeKeys::RENAME) {
        crate::parser::extract_rename_all_for(&input.attrs, crate::parser::SerdeSide::Deserialize)
    } else {
        None
    };
    // A `#[serde(transparent)]` struct IS its one field on the wire: like a
    // flattened field, its errors keep the parent's path (`""`, or
    // `contact` — not `contact.value`).
    let transparent = container.has(SerdeKeys::TRANSPARENT)
        && crate::parser::schema::extract_transparent(&input.attrs);
    // The keys any field has: what none of them names is asked of no field.
    let keys = checked.keys.iter().copied();
    let keys = keys.fold(SerdeKeys::default(), SerdeKeys::union);
    let checks = read.into_iter().filter_map(|(field, constraints)| {
        let ident = field.ident.as_ref()?;
        let name = ident.to_string();
        // A flattened field's keys sit at the parent's level on the
        // wire, so its errors keep the parent's path.
        let flattened =
            keys.has(SerdeKeys::FLATTEN) && crate::parser::schema::extract_flatten(&field.attrs);
        let segment = (!transparent && !flattened).then(|| {
            let renamed = keys.has(SerdeKeys::RENAME).then(|| {
                crate::parser::extract_field_rename_for(
                    &field.attrs,
                    crate::parser::SerdeSide::Deserialize,
                )
            });
            renamed.flatten().unwrap_or_else(|| {
                crate::parser::rename_field(
                    &crate::parser::strip_raw_prefix_owned(name.clone()),
                    rename_all.as_deref(),
                )
            })
        });
        Some(emit_field_checks(field, ident, &name, segment, constraints))
    });

    let struct_ident = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    // No lint attribute: an `allow` is refused in a crate that forbids the lint, and
    // none is needed, for every token of the body is the derive's own (no lint is
    // reported in another crate's macro).
    quote! {
        #[automatically_derived]
        impl #impl_generics ::vespera::__validation::garde::Validate for #struct_ident #ty_generics #where_clause {
            type Context = ();

            fn validate_into(
                &self,
                __garde_user_ctx: &(),
                __garde_path: &mut dyn ::core::ops::FnMut() -> ::vespera::__validation::garde::Path,
                __garde_report: &mut ::vespera::__validation::garde::Report,
            ) {
                #unchecked
                #(#checks)*
            }
        }
    }
}

#[cfg(not(feature = "validation"))]
#[must_use]
pub fn emit_garde_validate(_input: &DeriveInput, _checked: &Checked) -> TokenStream {
    TokenStream::new()
}

/// Whether serde never reads `field` (`skip` / `skip_deserializing`): a rule
/// on it is never checked.
#[cfg(feature = "validation")]
fn skipped_on_read(field: &syn::Field) -> bool {
    let skip = crate::parser::schema::extract_serde_skip_flags(&field.attrs);
    skip.skip || skip.skip_deserializing
}

/// `&self.field`: a field is read through `self`, never bound to a name of its own. A
/// pattern `Self { max }` reads a constant, a static or a unit struct called `max` where
/// the struct is declared (every column struct a `dsl::*` glob brings in). Its ident takes
/// the derive's span, so no lint is reported for it.
#[cfg(feature = "validation")]
fn borrowed(ident: &syn::Ident) -> TokenStream {
    let mut member = ident.clone();
    member.set_span(Span::call_site());
    quote! { &self.#member }
}

/// The statements that check the field `ident` (`name` as text), whose errors are
/// reported under `segment` (`None`: at the parent's path).
///
/// A rule is one call: `field(report, path, "segment", rule::apply(&self.field, args))`.
#[cfg(feature = "validation")]
fn emit_field_checks(
    field: &syn::Field,
    ident: &syn::Ident,
    name: &str,
    segment: Option<String>,
    constraints: &SchemaConstraints,
) -> TokenStream {
    // Every `Option` layer: `Option<Option<i32>>` still ranges as an `i32`.
    let mut innermost = &field.ty;
    let mut option_layers = 0_usize;
    while let Some(inner) = crate::schema_macro::type_utils::option_inner(innermost) {
        innermost = inner;
        option_layers += 1;
    }
    let whole = borrowed(ident);
    let rules = Rules {
        name,
        span: ident.span(),
        segment,
        value: if option_layers == 0 {
            whole.clone()
        } else {
            quote! { __garde_value }
        },
    };
    let mut checks = rules.emit(constraints, innermost, &field.attrs);
    // Each layer is peeled by its own `if let`, so the rules see the innermost value.
    for layer in (0..option_layers).rev() {
        let layer = if layer == 0 {
            whole.clone()
        } else {
            quote! { __garde_value }
        };
        checks = quote! {
            if let ::std::option::Option::Some(__garde_value) = #layer { #checks }
        };
    }
    checks
}

/// The rules of one field: what each of their calls says besides the rule.
#[cfg(feature = "validation")]
struct Rules<'a> {
    /// The field's name, for the messages of the refused declarations.
    name: &'a str,
    /// Where those are reported.
    span: Span,
    /// The field's own segment in the error paths; `None` keeps the parent's path.
    segment: Option<String>,
    /// The (borrowed) value the rules read.
    value: TokenStream,
}

#[cfg(feature = "validation")]
impl Rules<'_> {
    /// Every rule of `c`, in a fixed order: the one its errors are reported in.
    fn emit(&self, c: &SchemaConstraints, ty: &Type, attrs: &[syn::Attribute]) -> TokenStream {
        // A length window with no value in it (`min_length > max_length`) rejects
        // every value at runtime while the schema advertises it: a compile error.
        let inverted = inverted_length(c.min_length, c.max_length, "min_length", "max_length")
            .or_else(|| inverted_length(c.min_items, c.max_items, "min_items", "max_items"));
        let mut checks = inverted.map_or_else(
            || {
                self.emit_values(c, ty, attrs)
                    .unwrap_or_else(|(checks, msg)| {
                        let refused = self.refused(&msg);
                        quote! { #checks #refused }
                    })
            },
            |msg| self.refused(&msg),
        );
        if c.dive == Some(true) {
            checks.extend([self.dive()]);
        }
        checks
    }

    /// The compile error of a declaration no value satisfies.
    fn refused(&self, msg: &str) -> TokenStream {
        let msg = format!("vespera: `#[schema(...)]` on field `{}`: {msg}", self.name);
        syn::Error::new(self.span, msg).to_compile_error()
    }

    /// The rules of `c` that read the value itself. `Err`: those before a range that no
    /// value satisfies, and what is wrong with it.
    fn emit_values(
        &self,
        c: &SchemaConstraints,
        ty: &Type,
        attrs: &[syn::Attribute],
    ) -> Result<TokenStream, (TokenStream, String)> {
        let mut checks = TokenStream::new();
        // ── String length (min_length / max_length → length::chars) ───────
        if c.min_length.is_some() || c.max_length.is_some() {
            let window = length_window(c.min_length, c.max_length);
            checks.extend([self.rule(&quote!(length::chars), &window)]);
        }
        // ── Array length (min_items / max_items → length::simple) ─────────
        if c.min_items.is_some() || c.max_items.is_some() {
            let window = length_window(c.min_items, c.max_items);
            checks.extend([self.rule(&quote!(length::simple), &window)]);
        }
        // ── Numeric range (minimum / maximum → range::apply) ──────────────
        if c.minimum.is_some() || c.maximum.is_some() {
            match self.range(c, ty, attrs) {
                Ok(range) => checks.extend([range]),
                Err(msg) => return Err((checks, msg)),
            }
        }
        // ── Pattern (pattern = "..." → a static compiled on first use) ────
        if let Some(pattern) = &c.pattern {
            // Compile the user-supplied regex at MACRO-EXPANSION time with the
            // builder the validator calls (`pattern::pattern_error` →
            // `vespera_core::pattern::build`: ECMA-262 `\d` `\w` `\s` `\b`, same
            // limits), so a pattern that is invalid, or valid but too large to
            // compile, becomes a COMPILE error naming the field instead of a
            // field whose validator rejects every value at run time.
            checks.extend([pattern::pattern_error(pattern, self.name).map_or_else(
                || {
                    let rule = self.rule(&quote!(pattern), &quote!((&__VESPERA_PATTERN,)));
                    // A block of its own: the field may have another static of the name.
                    quote! {
                        {
                            static __VESPERA_PATTERN: ::vespera::__validation::Pattern =
                                ::vespera::__validation::Pattern::new(#pattern);
                            #rule
                        }
                    }
                },
                |msg| quote! { ::std::compile_error!(#msg); },
            )]);
        }
        // ── Format-driven rules (email / uri / ipv4 / ipv6 / ip) ──────────
        let ip = |kind: &str| {
            let kind = syn::Ident::new(kind, Span::call_site());
            let kind = quote!((::vespera::__validation::garde::rules::ip::IpKind::#kind,));
            self.rule(&quote!(ip), &kind)
        };
        match c.format.as_deref() {
            Some("email") => checks.extend([self.rule(&quote!(email), &quote!(()))]),
            Some("uri" | "url") => checks.extend([self.rule(&quote!(url), &quote!(()))]),
            Some("ipv4") => checks.extend([ip("V4")]),
            Some("ipv6") => checks.extend([ip("V6")]),
            Some("ip") => checks.extend([ip("Any")]),
            // "uuid" / "date" / "date-time" / "byte" / "binary" /
            // "password" / "hostname" / "regex" → OpenAPI annotation
            // only; no garde counterpart.  Silently skip.
            _ => {}
        }
        Ok(checks)
    }

    /// The statement that checks garde's rule `module` with `args`.
    fn rule(&self, module: &TokenStream, args: &TokenStream) -> TokenStream {
        self.report(&self.apply(module, args))
    }

    /// garde's rule `module` applied to the value: a `garde::Result`.
    fn apply(&self, module: &TokenStream, args: &TokenStream) -> TokenStream {
        let value = &self.value;
        quote! { ::vespera::__validation::garde::rules::#module::apply(#value, #args) }
    }

    /// The statement that reports the `garde::Result` `checked` at the field's path.
    fn report(&self, checked: &TokenStream) -> TokenStream {
        self.segment.as_ref().map_or_else(
            || {
                quote! {
                    ::vespera::__validation::flattened(__garde_report, __garde_path, #checked);
                }
            },
            |segment| {
                quote! {
                    ::vespera::__validation::field(__garde_report, __garde_path, #segment, #checked);
                }
            },
        )
    }

    /// The `garde::Validate::validate_into` call of a field annotated with
    /// `#[schema(dive)]`.
    ///
    /// Garde's runtime `Validate` impls for `Option<T>`, `Vec<T>`,
    /// `HashMap<K, V>`, and `BTreeMap<K, V>` automatically unwrap /
    /// iterate, so the emitted call is identical regardless of container —
    /// it dispatches to the appropriate impl by trait resolution and the
    /// runtime pushes the right path components (`name`, `tags[0]`,
    /// `m["key"]`, …).
    fn dive(&self) -> TokenStream {
        let value = &self.value;
        let path = self.segment.as_ref().map_or_else(
            || quote! { __garde_path },
            |segment| quote! { &mut ::vespera::__validation::nested(__garde_path, #segment) },
        );
        quote! {
            ::vespera::__validation::garde::Validate::validate_into(
                #value, __garde_user_ctx, #path, __garde_report,
            );
        }
    }

    /// The statement that checks the `minimum` / `maximum` of a value of type `ty`, or what
    /// is wrong with them.
    fn range(
        &self,
        c: &SchemaConstraints,
        ty: &Type,
        attrs: &[syn::Attribute],
    ) -> Result<TokenStream, String> {
        let kind = rust_numeric_kind(ty);
        let kind = kind.as_deref();
        // The runtime bound is the documented one: past 2^53 the constraint copy
        // is rounded outward (see `schema_attrs::outward_bound`), and `loosen`
        // below keeps the exact literal only where it is looser, so the validator
        // accepts exactly the advertised range.
        let (minimum, maximum) = (c.minimum, c.maximum);
        let exact = if literals_matter(kind, [minimum, maximum]) {
            ExactBounds::from_attrs(attrs)
        } else {
            ExactBounds::default()
        };
        let min = numeric_some(minimum, exact.minimum, Bound::Min, kind)?;
        let max = numeric_some(maximum, exact.maximum, Bound::Max, kind)?;
        empty_integer_range(kind, minimum, maximum, &exact)
            .or_else(|| float_range_unsatisfiable(kind, minimum, maximum))
            .or_else(|| literal_range_unsatisfiable(kind, &exact))
            .map_or(Ok(()), Err)?;

        let value = &self.value;
        let mut checked = self.apply(&quote!(range), &quote!((#min, #max)));
        // What is refused before the rule is asked, the first check last: each wraps the
        // result of the ones after it.
        if kind.is_none() {
            // An alias pair crossing once rounded holds no value (`range_inverted`).
            if let (Some(min), Some(max)) = (minimum, maximum) {
                checked = refused_first(
                    &quote!(::vespera::__validation::range_inverted(#value, #min, #max)),
                    &checked,
                );
            }
            // An aliased field's fractional bound saturates into its type's range
            // (`minimum = 300.5` on `type Small = u8` would admit `255`); reject a
            // bound no value of the type reaches before the range rule runs.
            // A literal wider than `i128` takes the `f64` path too, so it is
            // checked here as well: `minimum = 2e38` on `type Small = u8` would
            // otherwise saturate to `255`.
            let fractional = |bound: Option<f64>, exact: &Option<ExactInt>| {
                bound.filter(|_| !exact.as_ref().is_some_and(alias_literal_used))
            };
            let low = fractional(minimum, &exact.minimum);
            let high = fractional(maximum, &exact.maximum);
            if low.is_some() || high.is_some() {
                let some = |bound: Option<f64>| {
                    bound.map_or_else(
                        || quote!(::std::option::Option::None),
                        |bound| quote!(::std::option::Option::Some(#bound)),
                    )
                };
                let (low, high) = (some(low), some(high));
                checked = refused_first(
                    &quote!(::vespera::__validation::range_unsatisfiable(#value, #low, #high)),
                    &checked,
                );
            }
        }
        // `garde`'s range rule admits `NaN` (every comparison with it is
        // false); a float field, or one whose type the macro cannot see
        // through, rejects a non-finite value first.
        if matches!(kind, None | Some("f32" | "f64")) {
            checked = refused_first(
                &quote!(::vespera::__validation::non_finite(#value)),
                &checked,
            );
        }
        Ok(self.report(&checked))
    }
}

/// The `garde::Result` that is `refusal`'s error (an `Option<garde::Error>`) when it has
/// one, else `checked`.
#[cfg(feature = "validation")]
fn refused_first(refusal: &TokenStream, checked: &TokenStream) -> TokenStream {
    quote! { ::vespera::__validation::refused_first(#refusal, #checked) }
}

// ── helpers ──────────────────────────────────────────────────────────

/// The `(min, max)` of a length rule. A missing upper bound is the TARGET's
/// `usize::MAX` — never the host's value baked in as a literal
/// (`18446744073709551615usize` does not compile for 32-bit targets).
#[cfg(feature = "validation")]
fn length_window(min: Option<usize>, max: Option<usize>) -> TokenStream {
    let min = min.unwrap_or(0);
    max.map_or_else(
        || quote! { (#min, ::core::primitive::usize::MAX) },
        |max| quote! { (#min, #max) },
    )
}

/// An integer-literal `#[schema(minimum / maximum = ...)]` bound exactly as
/// written (`-0` is non-negative).
#[cfg(feature = "validation")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ExactInt {
    negative: bool,
    magnitude: u128,
}

#[cfg(feature = "validation")]
impl std::fmt::Display for ExactInt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sign = if self.negative { "-" } else { "" };
        write!(f, "{sign}{}", self.magnitude)
    }
}

#[cfg(feature = "validation")]
impl ExactInt {
    /// `5` / `-5` (an integer literal, optionally negated); `None` for
    /// floats and anything else.
    fn from_expr(expr: &syn::Expr) -> Option<Self> {
        let (negative, expr) = match expr {
            syn::Expr::Unary(syn::ExprUnary {
                op: syn::UnOp::Neg(_),
                expr,
                ..
            }) => (true, &**expr),
            expr => (false, expr),
        };
        let syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Int(lit),
            ..
        }) = expr
        else {
            return None;
        };
        // A trailing `key = -7` reaches us as ONE negative literal (syn's
        // attribute value parser reads `-7` as a `Lit`), not as a negation.
        let digits = lit.base10_digits();
        let (negative_literal, digits) = digits
            .strip_prefix('-')
            .map_or((false, digits), |digits| (true, digits));
        let magnitude = digits.parse::<u128>().ok()?;
        Some(Self {
            negative: negative != negative_literal && magnitude != 0,
            magnitude,
        })
    }
}

/// Whether a rule of a field of the numeric type `kind` (`None`: one the macro cannot see
/// through) can depend on how its `bounds` are written, so that the attributes have to be
/// read again for their literals: a known float takes the `f64` copies, and an integer
/// takes the literal a copy below 2^53 is the exact value of.
#[cfg(feature = "validation")]
fn literals_matter(kind: Option<&str>, bounds: [Option<f64>; 2]) -> bool {
    const EXACT: f64 = 9_007_199_254_740_992.0;
    kind.is_none_or(|kind| {
        integer_range(kind).is_some() && bounds.into_iter().flatten().any(|v| v.abs() >= EXACT)
    })
}

/// The integer-literal `minimum` / `maximum` of a field's `#[schema(...)]`
/// attributes (the parsed [`SchemaConstraints`] only keeps an `f64` copy).
#[cfg(feature = "validation")]
#[derive(Debug, Default, PartialEq, Eq)]
struct ExactBounds {
    minimum: Option<ExactInt>,
    maximum: Option<ExactInt>,
}

#[cfg(feature = "validation")]
impl ExactBounds {
    /// Walks the attributes exactly like `try_extract_schema_constraints`
    /// (every key's payload consumed, a `value_type` read as a type, the
    /// last `minimum` / `maximum` winning), so the exact bound always
    /// belongs to the `f64` the parsed constraints carry.
    fn from_attrs(attrs: &[syn::Attribute]) -> Self {
        let mut bounds = Self::default();
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("schema")) {
            // The derive already rejected a malformed attribute.
            let _ = nested_meta(attr, &mut |meta| {
                let slot = if meta.path.is_ident("minimum") {
                    &mut bounds.minimum
                } else if meta.path.is_ident("maximum") {
                    &mut bounds.maximum
                } else {
                    if meta.path.is_ident("value_type") {
                        meta.value()?.parse::<syn::Type>()?;
                    } else if meta.input.peek(syn::token::Paren) {
                        meta.input.parse::<proc_macro2::Group>()?;
                    } else if let Ok(value) = meta.value() {
                        value.parse::<syn::Expr>()?;
                    }
                    return Ok(());
                };
                *slot = ExactInt::from_expr(&meta.value()?.parse()?);
                Ok(())
            });
        }
        bounds
    }

    /// The looser of the exact bound and the documented (`f64`) one `v`,
    /// within the type's range: past 2^53 the OpenAPI document can only
    /// carry a rounded value, and a client sending that advertised bound
    /// must not be rejected.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn loosen(
        exact: ExactInt,
        v: f64,
        bound: Bound,
        (type_min, type_max): (i128, u128),
    ) -> ExactInt {
        // `as` saturates: an out-of-range `f64` lands at the `u128` edge and
        // is clamped below.
        let doc = ExactInt {
            negative: v < 0.0,
            magnitude: v.abs() as u128,
        };
        let looser = match bound {
            Bound::Min => exact.min(doc),
            Bound::Max => exact.max(doc),
        };
        let lowest = ExactInt {
            negative: type_min < 0,
            magnitude: type_min.unsigned_abs(),
        };
        let highest = ExactInt {
            negative: false,
            magnitude: type_max,
        };
        looser.clamp(lowest, highest)
    }
}

#[cfg(feature = "validation")]
impl Ord for ExactInt {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self.negative, other.negative) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (false, false) => self.magnitude.cmp(&other.magnitude),
            (true, true) => other.magnitude.cmp(&self.magnitude),
        }
    }
}

#[cfg(feature = "validation")]
impl PartialOrd for ExactInt {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Which side of a `range` rule a bound sits on: an integer field rounds a
/// fractional bound INWARD (`minimum` up, `maximum` down), so the runtime rule
/// accepts exactly the integers the declared real interval contains.
#[cfg(feature = "validation")]
#[derive(Clone, Copy)]
enum Bound {
    Min,
    Max,
}

/// Inclusive value range of a Rust integer type, as `(min, max)`.
/// `isize` / `usize` use the 64-bit range (the host cannot know the target's
/// pointer width; a too-large literal still fails the target's own compile).
#[cfg(feature = "validation")]
const fn integer_range(kind: &str) -> Option<(i128, u128)> {
    Some(match kind.as_bytes() {
        b"i8" => (i8::MIN as i128, i8::MAX as u128),
        b"i16" => (i16::MIN as i128, i16::MAX as u128),
        b"i32" => (i32::MIN as i128, i32::MAX as u128),
        b"i64" | b"isize" => (i64::MIN as i128, i64::MAX as u128),
        b"i128" => (i128::MIN, i128::MAX as u128),
        b"u8" => (0, u8::MAX as u128),
        b"u16" => (0, u16::MAX as u128),
        b"u32" => (0, u32::MAX as u128),
        b"u64" | b"usize" => (0, u64::MAX as u128),
        b"u128" => (0, u128::MAX),
        _ => return None,
    })
}

/// The bound of a direct float field (`f32` / `f64`) as an `Option` value:
/// `f64` takes the documented bound as is, `f32` the one [`f32_bound`] makes of
/// it. A bound past the `f32` range is an error (`Err`).
#[cfg(feature = "validation")]
fn float_some(kind: &str, v: f64, bound: Bound, key: &str) -> Result<TokenStream, String> {
    if kind != "f32" {
        return Ok(quote! { ::std::option::Option::Some(#v) });
    }
    #[allow(clippy::cast_possible_truncation)]
    let nearest = v as f32;
    // A bound past `f32::MAX` (or below `f32::MIN`) casts to an infinity: the
    // validator would then reject every finite value, so it is refused with
    // the integer path's "does not fit" wording. The written bound is checked
    // too: one just past `f32::MAX` still rounds to a finite `f32::MAX`, and
    // the inward step would overshoot it to infinity.
    if !nearest.is_finite() || !(f64::from(f32::MIN)..=f64::from(f32::MAX)).contains(&v) {
        return Err(format!(
            "`{key} = {v}` does not fit the field type `f32` (range {}..={})",
            f32::MIN,
            f32::MAX
        ));
    }
    let literal = Literal::f32_suffixed(f32_bound(v, bound));
    Ok(quote! { ::std::option::Option::Some(#literal) })
}

/// The message for an integer field whose declared interval holds no value:
/// `minimum` above `maximum` once the fractional bounds round inward
/// (`minimum = 2.5, maximum = 2.7` on `i32` is `3..=2`). Garde's range rule
/// would reject every value, so the declaration is a compile error. An integer
/// literal bound is compared exactly; the check runs after `numeric_some`, so
/// an out-of-range bound keeps its own error.
#[cfg(feature = "validation")]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn empty_integer_range(
    kind: Option<&str>,
    minimum: Option<f64>,
    maximum: Option<f64>,
    exact: &ExactBounds,
) -> Option<String> {
    let kind = kind.filter(|kind| integer_range(kind).is_some())?;
    let (minimum, maximum) = minimum.zip(maximum)?;
    let whole = |value: f64| ExactInt {
        negative: value < 0.0,
        magnitude: value.abs() as u128,
    };
    let lower = exact.minimum.unwrap_or_else(|| whole(minimum.ceil()));
    let upper = exact.maximum.unwrap_or_else(|| whole(maximum.floor()));
    (lower > upper).then(|| {
        format!(
            "`minimum` ({lower}) is above `maximum` ({upper}) for the field type `{kind}`, so no value satisfies the range"
        )
    })
}

/// Whether an alias bound's integer literal is emitted as an `i128` literal
/// (`i128::MIN`'s magnitude for a negative one); a wider one takes the `f64`
/// path instead, which the check `Rules::range` emits (the
/// `range_unsatisfiable` call) then covers.
#[cfg(feature = "validation")]
fn alias_literal_used(exact: &ExactInt) -> bool {
    let limit = if exact.negative {
        i128::MIN.unsigned_abs()
    } else {
        i128::MAX.unsigned_abs()
    };
    exact.magnitude <= limit
}

/// Render one `range` bound in the field's own type.
///
/// Integer fields get a range-checked, suffixed integer literal (a bound the
/// type cannot hold is a compile error rather than a wrapping `as` cast);
/// float fields keep the declared value (see `float_some`); unknown types (an
/// alias) convert every bound through `vespera::__validation::RangeBound`,
/// which rounds a fractional bound inward for an integer target and keeps it
/// for a float one, and takes an integer literal in the target's own type.
#[cfg(feature = "validation")]
fn numeric_some(
    value: Option<f64>,
    exact: Option<ExactInt>,
    bound: Bound,
    numeric_kind: Option<&str>,
) -> Result<TokenStream, String> {
    let Some(v) = value else {
        return Ok(quote! { ::std::option::Option::None });
    };
    let key = match bound {
        Bound::Min => "minimum",
        Bound::Max => "maximum",
    };
    // `v` is finite: `schema_attrs` rejects a non-finite bound at parse time.
    let Some(kind) = numeric_kind else {
        // Unknown numeric kind (a type alias, a newtype): every bound goes
        // through `RangeBound`, typed by the field. An integer literal is
        // passed as `RangeBound::Literal` (the integer type itself, so the
        // compiler still range-checks it; `i128` for a float, which a bare
        // unsuffixed `0` never infers as); a fractional one is rounded inward
        // for an integer target (an `as _` cast truncated `minimum = 0.5` on
        // `type Count = u32` to 0). A non-numeric field type is a compiler
        // error at the field.
        // A literal wider than `i128` cannot be the `i128` literal a float
        // alias takes (rustc: "literal out of range for i128"); such a bound
        // goes through the documented `f64` like a fractional one does.
        if let Some(exact) = exact.filter(alias_literal_used) {
            // The documented `f64` travels with the literal, so the validator
            // loosens to it exactly like a known integer type does. (A negative
            // literal on an unsigned alias is rustc's E0600, not the vespera
            // message: the macro cannot see the alias target.)
            let literal: TokenStream = exact
                .to_string()
                .parse()
                .expect("an integer literal is a valid token stream");
            let lower = matches!(bound, Bound::Min);
            return Ok(
                quote! { ::std::option::Option::Some(<_ as ::vespera::__validation::RangeBound>::exact_within(#literal, #v, #lower)) },
            );
        }
        let convert = match bound {
            Bound::Min => quote!(min),
            Bound::Max => quote!(max),
        };
        return Ok(
            quote! { ::std::option::Option::Some(<_ as ::vespera::__validation::RangeBound>::#convert(#v)) },
        );
    };
    let Some((type_min, type_max)) = integer_range(kind) else {
        return float_some(kind, v, bound, key);
    };
    if let Some(exact) = exact {
        // An integer literal bound keeps every digit: the `f64` copy loses
        // precision past 2^53 (`i64::MAX` would read as 2^63 and "not fit").
        let fits = if exact.negative {
            exact.magnitude <= type_min.unsigned_abs()
        } else {
            exact.magnitude <= type_max
        };
        if !fits {
            return Err(format!(
                "`{key} = {exact}` does not fit the field type `{kind}` (range {type_min}..={type_max})"
            ));
        }
        let exact = ExactBounds::loosen(exact, v, bound, (type_min, type_max));
        let literal: TokenStream = format!("{exact}{kind}")
            .parse()
            .expect("an integer literal with a type suffix is a valid token stream");
        return Ok(quote! { ::std::option::Option::Some(#literal) });
    }
    // `+ 0.0` turns a `-0.0` (`minimum = -0.5` rounded up) into `0.0`, so no
    // `-0u32` literal is ever emitted.
    let rounded = match bound {
        Bound::Min => v.ceil() + 0.0,
        Bound::Max => v.floor() + 0.0,
    };
    // Every integer type's MIN is a power of two (exact as f64), so the lower
    // bound compares in the float domain; the upper one compares as `u128`
    // (`as` saturates, hence the explicit 2^128 guard).
    // `f64` cannot hold `u64::MAX` / `i64::MAX`: those round up to 2^64 /
    // 2^63 (`type_max as f64`), so a float MAXIMUM that rounds to the type's
    // maximum is that maximum (emitted as the exact integer, never 2^64). A
    // float MINIMUM that rounds there is unsatisfiable (`minimum = 2^64` admits
    // no `u64`), so it keeps the "does not fit" error. On `u128` the maximum
    // 2^128 is `u128::MAX` (every value satisfies it) and the minimum 2^128 is
    // an error, the same rule. Exact equality on purpose: a value above the
    // rounded maximum (2^65 on `u64`) is not the maximum.
    #[allow(clippy::float_cmp, clippy::cast_precision_loss)]
    let at_max = matches!(bound, Bound::Max) && rounded == type_max as f64;
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let fits = (rounded < 340_282_366_920_938_463_463_374_607_431_768_211_456.0 || at_max)
        && rounded >= type_min as f64
        && (rounded < 0.0 || at_max || rounded as u128 <= type_max);
    if !fits {
        return Err(format!(
            "`{key} = {v}` does not fit the field type `{kind}` (range {type_min}..={type_max})"
        ));
    }
    let digits = if at_max {
        type_max.to_string()
    } else {
        format!("{rounded:.0}")
    };
    let literal: TokenStream = format!("{digits}{kind}")
        .parse()
        .expect("an integer literal with a type suffix is a valid token stream");
    Ok(quote! { ::std::option::Option::Some(#literal) })
}

#[cfg(feature = "validation")]
fn rust_numeric_kind(ty: &Type) -> Option<String> {
    let last = crate::schema_macro::type_utils::last_path_segment(ty)?;
    let name = last.ident.to_string();
    matches!(
        name.as_str(),
        "i8" | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
    )
    .then_some(name)
}

#[cfg(feature = "validation")]
mod pattern;
#[cfg(feature = "validation")]
mod range_unsatisfiable;
#[cfg(feature = "validation")]
use range_unsatisfiable::{
    f32_bound, float_range_unsatisfiable, inverted_length, literal_range_unsatisfiable,
};

// ── tests ────────────────────────────────────────────────────────────

#[cfg(all(test, feature = "validation"))]
mod tests;
#[cfg(all(test, feature = "validation"))]
mod tests_wire;
