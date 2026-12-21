//! Compile-time supplements emitted by `#[derive(Schema)]`.
//!
//! Every `#[derive(Schema)]` invocation produces two extra token
//! streams in addition to the metadata registration:
//!
//! 1. **A marker-trait impl** — `impl ::vespera::Schema for #Ident {}`
//!    (preserving the struct's generics).  The `Schema` trait is an
//!    intentionally empty marker defined in `vespera::lib.rs`; it
//!    coexists with the `vespera::Schema` derive macro because traits
//!    and macros live in separate namespaces.  This anchor lets the
//!    leaf-type assertions below resolve their `T: ::vespera::Schema`
//!    bound for every type that opted in via `#[derive(Schema)]`,
//!    whether the type lives in the user crate or in an external crate
//!    that the OpenAPI generator does not know about.
//!
//! 2. **Per-field leaf-type assertions** — for each field whose leaf
//!    type is NOT a recognized OpenAPI builtin (per
//!    [`is_builtin_openapi_type`]; a user module's `api::Header` is not one,
//!    so it is asserted), NOT `serde_json::Value`, NOT a `serde_json::Map`
//!    (its value type is asserted instead), NOT a
//!    generic type parameter of the current struct, NOT `PhantomData` (std's;
//!    see the exemptions of `emit_field_assertions`), and NOT marked
//!    with `#[schema(any)]` and no `value_type` (a `value_type` on an `any`
//!    field is still asserted), this module emits one block in the type's
//!    single `const _` item:
//!
//!    ```ignore
//!    const _: () = {
//!        {
//!            const fn __vespera_assert_schema<T: ::vespera::Schema>() {}
//!            let _ = __vespera_assert_schema::<#leaf_ty>;
//!        }
//!        // ... one block per asserted leaf
//!    };
//!    ```
//!
//!    Each block is `quote_spanned!`-ed at the field's span so the
//!    compile error points at the offending field — a forgotten
//!    `#[derive(Schema)]` on a custom type becomes a loud build break
//!    instead of a silent `{type:"object"}` in `openapi.json`.
//!
//! Both supplements are additive: they do not change the generated
//! OpenAPI byte for any non-opaque field.

use std::collections::HashSet;

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::spanned::Spanned;
use syn::visit::Visit;
use syn::{GenericArgument, PathArguments, Type};

use crate::parser::schema::{
    SerdeSide, attribute_types, declared_projection_error, extract_field_codec, extract_skip,
    is_builtin_openapi_type, is_chrono_time_delta_path, parameter_bounds,
    schema_attrs::{SchemaConstraints, extract_schema_constraints},
    wire_override::container_override_type,
};
use crate::schema_macro::{is_crate_local_root, is_extern_crate};

mod map_leaf;
#[cfg(test)]
pub use map_leaf::with_test_call_site_aliases;
use map_leaf::{
    BareImports, CrateAliasImport, DeriveSite, FieldResolver, InheritedNames, bare_imports,
    crate_alias_import, expand_std_aliases, inherited_errors, inherited_names,
    is_serde_json_map_leaf, through_crate_alias,
};
pub use map_leaf::{call_site_path, file_declarations, resolve_file_aliases, with_declaring_item};

/// Emit BOTH the marker-trait impl AND the per-field leaf-type
/// assertions for `input` — the single entry point called from
/// `process_derive_schema`.  Returns an empty `TokenStream` only when
/// the input shape would otherwise miscompile (e.g. parse-failed
/// `#[schema(...)]` attrs on a field — surfaced upstream as a
/// `compile_error!`).
///
/// `field_constraints` is the slice of already-parsed `#[schema(...)]`
/// values produced by `process_derive_schema` in a single walk; it is
/// indexed pairwise with `fields_named.named` inside
/// `emit_field_assertions`. Passing the slice avoids re-running
/// `try_extract_schema_constraints` here (the parser had already been
/// invoked once per field for validation).
#[must_use]
pub fn emit_schema_supplements(
    input: &syn::DeriveInput,
    field_constraints: &[SchemaConstraints],
) -> TokenStream {
    let marker = emit_marker_impl(input);
    let assertions = emit_field_assertions(input, field_constraints);
    let ambiguous =
        ambiguous_projection(input).map_or_else(TokenStream::new, |error| error.to_compile_error());
    quote! {
        #marker
        #assertions
        #ambiguous
    }
}

/// The error of the first projection of a generic parameter that the bounds
/// refuse (`struct Wrap<T: Iterator + IntoIterator> { x: T::Item }`: two known
/// declarers of different roots), in a field type or in a type an attribute
/// names (`value_type`, serde `into` / `from` / `try_from`, on the container,
/// a variant or a field: the types `SchemaDef` substitutes, which would
/// otherwise document `{}`). The same spanned error `schema!` /
/// `schema_type!` report for these bounds (`instantiate_with_bindings`), so the
/// derive refuses them too instead of silently documenting the field as `{}`
/// wherever `Wrap` is a response. A projection only non-std bounds could
/// declare is not refused here: a user supertrait may declare it, which the
/// derive cannot see, and rustc judges it (see `declared_projection_error`).
/// The ambiguity depends on the bounds alone, so the parameters stand for
/// themselves here.
fn ambiguous_projection(input: &syn::DeriveInput) -> Option<syn::Error> {
    let names: Vec<String> = input
        .generics
        .type_params()
        .map(|param| param.ident.to_string())
        .collect();
    let params: Vec<Type> = input
        .generics
        .type_params()
        .map(|param| {
            let ident = &param.ident;
            syn::parse_quote!(#ident)
        })
        .collect();
    let concrete: Vec<&Type> = params.iter().collect();
    let bounds = parameter_bounds(&input.generics);
    // A union is not checked (it has no schema to document).
    let mut attrs: Vec<&[syn::Attribute]> = vec![&input.attrs];
    let mut field_types: Vec<&Type> = Vec::new();
    match &input.data {
        syn::Data::Struct(data) => {
            for field in &data.fields {
                field_types.push(&field.ty);
                attrs.push(&field.attrs);
            }
        }
        syn::Data::Enum(data) => {
            for variant in &data.variants {
                attrs.push(&variant.attrs);
                for field in &variant.fields {
                    field_types.push(&field.ty);
                    attrs.push(&field.attrs);
                }
            }
        }
        syn::Data::Union(_) => return None,
    }
    let attribute_tys: Vec<Type> = attrs.into_iter().flat_map(attribute_types).collect();
    field_types
        .into_iter()
        .chain(&attribute_tys)
        .find_map(|ty| declared_projection_error(ty, &names, &concrete, &bounds))
}

/// Emit `impl ::vespera::Schema for #Ident {}`, preserving every
/// generic parameter, lifetime, and where clause on the input.  The
/// marker trait is empty, so the impl is unconditional — no synthetic
/// `where T: Schema` bound is added (that would over-constrain
/// existing generic structs).
fn emit_marker_impl(input: &syn::DeriveInput) -> TokenStream {
    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    quote! {
        #[automatically_derived]
        impl #impl_generics ::vespera::Schema for #name #ty_generics #where_clause {}
    }
}

/// Emit a `const _: () = { ... };` block per non-exempt leaf type of every
/// type the schema documents.  Exemptions:
///
/// - Field is marked `#[schema(any)]` with no `value_type` (entire field is
///   skipped; with a `value_type` the field is asserted as usual).
/// - Field has `#[schema(value_type = T)]`: `T`'s leaves are asserted
///   instead of the field type's.
/// - Field is converted by serde `with` (or both `serialize_with` and
///   `deserialize_with`) without a `value_type`: documented as any value, so
///   its Rust type is never consulted.
/// - Leaf path's last segment is a builtin OpenAPI ident
///   (per [`is_builtin_openapi_type`]) and the path is not a user-module path
///   (`api::Header` is a type of its own, asserted like any custom leaf).
/// - Leaf's last segment is `PhantomData` and the path is not a user-module
///   path: std's `PhantomData` has no `Schema` impl and serde writes it as a
///   unit.
/// - Leaf is `serde_json::Value` (bare `Value`, OR any path containing a
///   `serde_json` segment ending in `Value`; SeaORM's `JsonValue` under a
///   `sea_orm` path, or bare only when the derive's own module imports it from
///   serde_json / SeaORM, see [`is_bare_json_value_leaf`]).
/// - Leaf is `serde_json::Map<String, V>` (see [`is_serde_json_map_leaf`]:
///   a bare `Map` only when the derive's own module imports it from serde_json,
///   or through a crate alias that module declares; a glob of an ancestor
///   module is not followed, see `map_leaf::inherited_errors`):
///   the map itself is exempt, and its value type `V` is asserted like a
///   field type of its own.
/// - Leaf type's path references any generic parameter of the parent
///   struct — those can only be checked at the use site where the
///   generic is instantiated (the parent's marker impl is unconditional
///   so an unbound generic does not break the trait bound here).
///
/// Container-level `#[schema(value_type = T)]` / serde `into` / `from` /
/// `try_from` types are asserted too (structs and enums); when they cover
/// both directions the fields are never documented and are not asserted.
///
/// Returns an empty stream for non-named-field structs and enums without a
/// container override, and structs where every leaf is exempt — keeping the
/// existing emitted bytes for those cases byte-identical.
///
/// `field_constraints` is the pre-parsed `#[schema(...)]` slice (one
/// entry per named field, in declaration order). `process_derive_schema`
/// already collected it during the per-field validation walk, so
/// indexing pairwise with `fields_named.named` here removes a
/// duplicate parse pass over every field's attrs.
fn emit_field_assertions(
    input: &syn::DeriveInput,
    field_constraints: &[SchemaConstraints],
) -> TokenStream {
    // Every generic parameter kind: a type `T`, a const `N`, a lifetime
    // (`"'a"`) — none of them is in scope in a module-level assertion.
    let generic_idents: HashSet<String> = input
        .generics
        .params
        .iter()
        .map(|param| match param {
            syn::GenericParam::Type(t) => t.ident.to_string(),
            syn::GenericParam::Const(c) => c.ident.to_string(),
            syn::GenericParam::Lifetime(l) => format!("'{}", l.lifetime.ident),
        })
        .collect();

    // The inherited-name refusals, and the leaf assertions (gathered into one
    // `const _` item below).
    let mut blocks: Vec<TokenStream> = Vec::new();
    let mut assertions: Vec<TokenStream> = Vec::new();
    // Read at most once, and only when a bare `Map` leaf needs it.
    let bare = bare_imports(DeriveSite::of(&input.ident));
    // Likewise the call-site crate aliases (`use vespera::serde_json as sj;`).
    let aliases = crate_alias_import(&generic_idents, DeriveSite::of(&input.ident));
    // The names an ancestor's glob would bring in: a field that roots one is an error.
    let inherited = inherited_names(DeriveSite::of(&input.ident));
    // The field types as the stored derive text reads them: a renamed serde_json / SeaORM
    // leaf (`use serde_json::Map as M;`) is its full path, so it is not asserted.
    let site = DeriveSite::of(&input.ident);
    // The bare-name rewrites are read once for the derive, not once per field.
    let resolver = FieldResolver::for_derive(&generic_idents, &site);
    let overrides = [SerdeSide::Serialize, SerdeSide::Deserialize]
        .map(|side| container_override_type(&input.attrs, side));
    for ty in overrides.iter().flatten() {
        let ty = &resolver.resolve(ty);
        // A field that roots an inherited name is refused by that error alone: its
        // leaves are not asserted too (they would name the glob's item).
        if !push_inherited_errors(ty, &generic_idents, &inherited, &mut blocks) {
            push_leaf_assertions(
                ty,
                ty.span(),
                &generic_idents,
                &bare,
                &aliases,
                &mut assertions,
            );
        }
    }
    let fields_documented = overrides.iter().any(Option::is_none);
    if fields_documented
        && let syn::Data::Struct(data_struct) = &input.data
        && let syn::Fields::Named(fields_named) = &data_struct.fields
    {
        // `process_derive_schema` constructs `field_constraints` with exactly
        // one entry per named field, in declaration order, so `zip` yields
        // the full pairing.
        for (field, constraints) in fields_named.named.iter().zip(field_constraints) {
            // `#[schema(any)]` is the documented escape hatch — the field
            // explicitly opted out of type-driven schema generation, so
            // there's no leaf to assert. A `value_type` on the same field
            // wins over it (`any_decides`), so that type is still asserted.
            // Parse errors on `#[schema(...)]` are surfaced upstream by
            // `process_derive_schema`.
            // A fully `#[serde(skip)]`-ped field never reaches the schema
            // (a `PgPool` handle, a cache), so its type is never consulted.
            if constraints.any_decides() || extract_skip(&field.attrs) {
                continue;
            }
            let codec = extract_field_codec(&field.attrs);
            let documented = match &constraints.value_type {
                Some(value_type) => &value_type.0,
                None if codec.serialize && codec.deserialize => continue,
                None => &field.ty,
            };
            let documented = &resolver.resolve(documented);
            // Span the entire `const _ : () = { ... };` block to the
            // field's span (the design pins the diagnostic to the field,
            // not just its type, so `field.span()` covers the whole
            // `name: Type` declaration).
            if !push_inherited_errors(documented, &generic_idents, &inherited, &mut blocks) {
                push_leaf_assertions(
                    documented,
                    field.span(),
                    &generic_idents,
                    &bare,
                    &aliases,
                    &mut assertions,
                );
            }
        }
    }

    // Tuple-struct fields and enum variant payloads are documented too. Their leaves
    // are not asserted, but the inherited-name refusal still applies (R101-SCOPE-1).
    if fields_documented {
        for field in other_documented_fields(&input.data) {
            push_undocumented_inherited_error(field, &generic_idents, &inherited, &mut blocks);
        }
    }

    // One `const _` item holds every leaf assertion of the type: each keeps its
    // own block, generic fn and field span (the "required by a bound" note
    // points at that fn, so a shared fn would move it to another field).
    let assertions =
        (!assertions.is_empty()).then(|| quote! { const _: () = { #(#assertions)* }; });
    quote! { #(#blocks)* #assertions }
}

/// The fields `emit_field_assertions` does not walk as named struct fields: a
/// tuple struct's, and every field of every enum variant (named or not). A variant
/// the serde `skip` attribute drops is left out.
fn other_documented_fields(data: &syn::Data) -> Vec<&syn::Field> {
    match data {
        syn::Data::Struct(data_struct) if !matches!(data_struct.fields, syn::Fields::Named(_)) => {
            data_struct.fields.iter().collect()
        }
        syn::Data::Enum(data_enum) => data_enum
            .variants
            .iter()
            .filter(|variant| !extract_skip(&variant.attrs))
            .flat_map(|variant| variant.fields.iter())
            .collect(),
        _ => Vec::new(),
    }
}

/// The inherited-name refusal for one field of [`other_documented_fields`], with
/// the same exemptions as a named struct field (`skip`, `#[schema(any)]`, a serde
/// `with` pair, and the `value_type` that replaces the field type).
fn push_undocumented_inherited_error(
    field: &syn::Field,
    generic_idents: &HashSet<String>,
    inherited: &InheritedNames,
    blocks: &mut Vec<TokenStream>,
) {
    let constraints = extract_schema_constraints(&field.attrs);
    if extract_skip(&field.attrs) || constraints.any_decides() {
        return;
    }
    let codec = extract_field_codec(&field.attrs);
    let documented = match &constraints.value_type {
        Some(value_type) => &value_type.0,
        None if codec.serialize && codec.deserialize => return,
        None => &field.ty,
    };
    push_inherited_errors(documented, generic_idents, inherited, blocks);
}

/// Push a compile error for each type path of `ty` that roots a name an ancestor
/// module's glob brings in (see `map_leaf::inherited_errors`); `true` when there
/// is one.
fn push_inherited_errors(
    ty: &Type,
    generic_idents: &HashSet<String>,
    inherited: &InheritedNames,
    blocks: &mut Vec<TokenStream>,
) -> bool {
    let errors = inherited_errors(ty, generic_idents, inherited);
    let found = !errors.is_empty();
    blocks.extend(errors.iter().map(syn::Error::to_compile_error));
    found
}

/// Push one `T: ::vespera::Schema` assertion block per non-exempt leaf of `ty`
/// (the caller wraps them in one `const _` item).
fn push_leaf_assertions(
    ty: &Type,
    span: proc_macro2::Span,
    generic_idents: &HashSet<String>,
    bare: &BareImports,
    aliases: &CrateAliasImport,
    blocks: &mut Vec<TokenStream>,
) {
    // A `std` / `core` item alias (`Map` for `use std::collections::HashMap as
    // Map;`) is walked as the item, so its container unwrapping and builtin
    // check see the std name.
    let expanded = expand_std_aliases(ty, aliases);
    for (leaf, last_ident) in collect_leaf_custom_types(&expanded) {
        // Every classifier below reads the leaf through the call-site crate
        // aliases (`sj::Value` with `use vespera::serde_json as sj;` is
        // serde_json's `Value`); the assertion names the leaf as written, except
        // a std alias, which is already the std path (`expand_std_aliases`).
        let resolved = through_crate_alias(&leaf, aliases);
        // A `serde_json::Map<String, V>` is a JSON object whose members are
        // `V` (the conversion documents that), so `V`'s leaves are asserted
        // instead of the map itself.
        if is_serde_json_map_leaf(&resolved, bare) {
            if let Type::Path(type_path) = &leaf
                && let Some(segment) = type_path.path.segments.last()
                && let Some(value) = second_generic_type_arg(segment)
            {
                push_leaf_assertions(value, span, generic_idents, bare, aliases, blocks);
            }
            continue;
        }
        // A builtin-named leaf is the builtin only when it is bare or an
        // external crate's path; a user module's `api::Header` is a type of
        // its own, so it is checked like any other custom leaf.
        let builtin = is_builtin_openapi_type(&last_ident) && !is_user_module_path(&resolved);
        // `PhantomData<T>` has no `Schema` impl (std type), and serde writes it
        // as a unit (`null`): it is exempt here, not in the conversion builtin
        // list (`is_builtin_openapi_type`), whose leaf arms must stay in sync.
        let phantom = last_ident == "PhantomData" && !is_user_module_path(&resolved);
        // `chrono::TimeDelta` is documented as its tuple by the conversion (a
        // path rooted at `chrono`, see `is_chrono_time_delta_path`), so it has
        // no `Schema` impl to assert; a bare `TimeDelta` is a user type.
        let chrono_time_delta = matches!(&resolved, Type::Path(path) if is_chrono_time_delta_path(&path.path))
            && !is_user_module_path(&resolved);
        if type_contains_generic(&leaf, generic_idents)
            || builtin
            || phantom
            || chrono_time_delta
            || is_serde_json_value_leaf(&resolved)
            || is_bare_json_value_leaf(&resolved, bare)
        {
            continue;
        }
        // Each leaf's fn sits in a block of its own, so the assertions of one
        // type never collide.
        blocks.push(quote_spanned! { span =>
            {
                const fn __vespera_assert_schema<T: ::vespera::Schema>() {}
                let _ = __vespera_assert_schema::<#leaf>;
            }
        });
    }
}

/// Recursively unwrap the "transparent for schema" containers
/// (`Vec<_>`, `Option<_>`, `Box<_>`, `HashSet<_>`, `BTreeSet<_>`,
/// `HashMap<_, V>`, `BTreeMap<_, V>`) and return the LEAF type that
/// the assertion should fire on.  Maps return the VALUE type (the key
/// is the JSON object key, a string by convention).
///
/// References, slices, arrays, tuples, parentheses and `macro_rules!`
/// `$t:ty` groups are walked into like the generator does (a tuple is a
/// fixed-length array of its elements, `[T; N]` / `&[T]` an array of `T`,
/// `&T` is `T`), so an underived custom type there is still a compile error
/// instead of a silent `{}`.  Shapes with no JSON form of their own
/// (function pointers, `impl Trait`, `dyn Trait`, `!`) yield nothing.
/// Each leaf is paired with its final path ident.  The early returns below
/// reject the only shapes that lack one, so the caller never has to handle a
/// missing ident - the invariant lives here instead of as an unreachable
/// `else` branch at the call site.
fn collect_leaf_custom_types(ty: &Type) -> Vec<(Type, String)> {
    let type_path = match ty {
        // A qualified projection (`<IntoIter<u8> as Iterator>::Item`) is any
        // value in the schema (`conversion`), and rustc resolves it only at the
        // use site: its last ident is the projected name, not the resolved type,
        // so it has no `Schema` impl to assert.
        Type::Path(type_path) if type_path.qself.is_some() => return Vec::new(),
        Type::Path(type_path) => type_path,
        Type::Reference(inner) => return collect_leaf_custom_types(&inner.elem),
        Type::Slice(inner) => return collect_leaf_custom_types(&inner.elem),
        Type::Array(inner) => return collect_leaf_custom_types(&inner.elem),
        Type::Paren(inner) => return collect_leaf_custom_types(&inner.elem),
        Type::Group(inner) => return collect_leaf_custom_types(&inner.elem),
        Type::Tuple(tuple) => {
            return tuple
                .elems
                .iter()
                .flat_map(collect_leaf_custom_types)
                .collect();
        }
        _ => return Vec::new(),
    };
    let Some(segment) = type_path.path.segments.last() else {
        return Vec::new();
    };

    // Compare on the `syn::Ident` directly (PartialEq<str>) so this
    // hot per-field leaf walker doesn't allocate an owned `String` per
    // call — same pattern `is_serde_json_value_leaf` below uses for the
    // `Value` check.
    // `first_generic_type_arg` skips lifetimes, so `Cow<'a, T>` yields `T`.
    if segment.ident == "Vec"
        || segment.ident == "VecDeque"
        || segment.ident == "LinkedList"
        || segment.ident == "BinaryHeap"
        || segment.ident == "Option"
        || segment.ident == "Box"
        || segment.ident == "Arc"
        || segment.ident == "Rc"
        || segment.ident == "Cow"
        || segment.ident == "NonZero"
        || segment.ident == "HashSet"
        || segment.ident == "BTreeSet"
    {
        return first_generic_type_arg(segment)
            .map(collect_leaf_custom_types)
            .unwrap_or_default();
    }
    if segment.ident == "HashMap" || segment.ident == "BTreeMap" {
        return second_generic_type_arg(segment)
            .map(collect_leaf_custom_types)
            .unwrap_or_default();
    }
    vec![(ty.clone(), segment.ident.to_string())]
}

fn first_generic_type_arg(segment: &syn::PathSegment) -> Option<&Type> {
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    args.args.iter().find_map(|arg| {
        if let GenericArgument::Type(inner) = arg {
            Some(inner)
        } else {
            None
        }
    })
}

fn second_generic_type_arg(segment: &syn::PathSegment) -> Option<&Type> {
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    args.args
        .iter()
        .filter_map(|arg| {
            if let GenericArgument::Type(inner) = arg {
                Some(inner)
            } else {
                None
            }
        })
        .nth(1)
}

/// `true` when `ty` (anywhere inside it: nested `<...>` arguments, array
/// lengths, references, tuples) names one of the current item's generic
/// parameters (`T`, a const `N`, a lifetime `'a` — stored as `"'a"`) or
/// `Self`.  The assertions are module-level `const _` items, where none of
/// those is in scope (E0412 / E0425 / E0261 / E0411), and the marker impl is
/// unconditional (`impl<T> Schema for Foo<T> {}`), so such a leaf can only be
/// checked at its use site — it is skipped.
fn type_contains_generic(ty: &Type, generic_idents: &HashSet<String>) -> bool {
    struct Mentions<'a> {
        names: &'a HashSet<String>,
        found: bool,
    }
    impl<'ast> Visit<'ast> for Mentions<'_> {
        // Only the LEADING segment of a path can name a generic parameter
        // (`T`, `T::Assoc`, `Self::X`): a later segment is a module or item
        // (`models::User` is not the generic `User` of `struct Page<User>`).
        fn visit_path(&mut self, path: &'ast syn::Path) {
            if let Some(first) = path.segments.first() {
                self.found |=
                    first.ident == "Self" || self.names.contains(&first.ident.to_string());
            }
            syn::visit::visit_path(self, path);
        }
        fn visit_lifetime(&mut self, lifetime: &'ast syn::Lifetime) {
            self.found |= self.names.contains(&format!("'{}", lifetime.ident));
        }
    }
    let mut mentions = Mentions {
        names: generic_idents,
        found: false,
    };
    mentions.visit_type(ty);
    mentions.found
}

/// Whether `ty` is a path into a user module (`api::Header`, `crate::Date`,
/// `super::Uuid`) rather than a bare name or a path into a crate the builtin
/// types come from.  The decision is by origin, not by a list of crate names:
/// a multi-segment path is the user's when its root is `crate` / `self` /
/// `super`, or a name that is not an `--extern` crate of this compilation
/// (`api` in `api::Header` is a local module).  `std` / `core` / `alloc` are
/// never user paths, and neither is a path rooted at a dependency the compiler
/// links (`url::Url`, `http::StatusCode`, `tempfile::NamedTempFile`).
fn is_user_module_path(ty: &Type) -> bool {
    // Leaves reaching here are always paths (`collect_leaf_custom_types`), but
    // a non-path shape is still answered rather than trusted.
    let Type::Path(type_path) = ty else {
        return false;
    };
    let segments = &type_path.path.segments;
    if segments.len() < 2 {
        return false;
    }
    match segments[0].ident.to_string().as_str() {
        "crate" | "self" | "super" => true,
        "std" | "core" | "alloc" => false,
        root => !is_extern_crate(root),
    }
}

/// The bare `JsonValue` (SeaORM's alias of `serde_json::Value`) is exempt only
/// when the derive's own module binds it to that alias (`use sea_orm::JsonValue;`,
/// or a glob, see `UseCollector::imports_json_value`). Without the import a
/// user `JsonValue` type keeps its `Schema` assertion, like a bare `Map`.
fn is_bare_json_value_leaf(ty: &Type, bare: &BareImports) -> bool {
    matches!(ty, Type::Path(type_path) if type_path.path.is_ident("JsonValue")) && bare.json_value
}

/// `serde_json::Value` allowlist — bare `Value`, or any qualified path
/// whose final segment is `Value` and which contains a `serde_json`
/// segment somewhere (catches `serde_json::Value`, `::serde_json::Value`,
/// and `vespera::serde_json::Value` — vespera re-exports serde_json; a path
/// rooted at `crate` / `self` / `super` is not allowlisted).
fn is_serde_json_value_leaf(ty: &Type) -> bool {
    let Type::Path(type_path) = ty else {
        return false;
    };
    let segments = &type_path.path.segments;
    // Reject early on the trivial last-segment check so non-`Value`
    // leaves (the overwhelming common case) pay zero allocation.
    // `syn::Ident: PartialEq<str>` is a direct byte compare — no
    // intermediate `String`.
    let Some(last) = segments.last() else {
        return false;
    };
    // A path under a `crate` / `self` / `super` root names this crate's own
    // module, not the external crate: its `serde_json` segment does not count
    // (R62-MR4-L1), nor does its `sea_orm` one (R95-MR5-L3).
    let external = !segments
        .first()
        .is_some_and(|root| is_crate_local_root(&root.ident.to_string()));
    let serde_json = external && segments.iter().any(|segment| segment.ident == "serde_json");
    // SeaORM's `JsonValue` alias of `serde_json::Value` under a qualified path
    // (`sea_orm::JsonValue`); its `Json` alias is already a builtin ident. A
    // `JsonValue` under another path is a user type, not the alias. The bare
    // spelling is decided by `is_bare_json_value_leaf`.
    if last.ident == "JsonValue" {
        let sea_orm = external && segments.iter().any(|segment| segment.ident == "sea_orm");
        return serde_json || sea_orm;
    }
    if last.ident != "Value" {
        return false;
    }
    // Bare `Value` — allowlisted (matches design literal "match the
    // last segment `Value`").
    if segments.len() == 1 {
        return true;
    }
    // Multi-segment path: require a `serde_json` segment anywhere so
    // we don't allowlist an unrelated custom `foo::Bar::Value`.  This
    // catches `serde_json::Value` (2-segment, the canonical case),
    // `::serde_json::Value` (3-segment with leading colon stripped),
    // and `vespera::serde_json::Value` (3-segment re-export path). A
    // `crate::serde_json::Value` is the user's own module and is not.
    serde_json
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_unnamed;
