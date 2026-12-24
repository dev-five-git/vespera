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
//!    field is still asserted), this module emits one clause of the type's
//!    single hidden impl:
//!
//!    ```ignore
//!    impl ::vespera::__Documents for #Ident
//!    where
//!        ::vespera::__FieldType<#leaf_ty>:, // one clause per leaf
//!    {
//!    }
//!    ```
//!
//!    `__FieldType<T: Schema>` is well formed only for a type with a `Schema`
//!    impl, and rustc checks a clause that names no parameter where it stands.
//!    The clause carries the span of its leaf, so the compile error points at
//!    that type in the offending field — a forgotten `#[derive(Schema)]` on a
//!    custom type becomes a loud build break instead of a silent
//!    `{type:"object"}` in `openapi.json`. An impl has no body, and no item
//!    beside it: of 3000 structs with three such fields `cargo check` takes
//!    20 MB for the impls, where a function per field took 174.
//!
//! Both supplements are additive: they do not change the generated
//! OpenAPI byte for any non-opaque field.

use std::borrow::Cow;
use std::collections::HashSet;

use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::visit::Visit;
use syn::{GenericArgument, PathArguments, Type};

use crate::parser::is_known_type_name;
use crate::parser::schema::{
    SerdeSide, attribute_types, declared_projection_error, extract_skip, is_builtin_openapi_type,
    is_chrono_time_delta_path, parameter_bounds, schema_attrs::extract_schema_constraints,
};
use crate::schema_impl::checked::{Checked, SerdeKeys, documented_type};
use crate::schema_macro::module_scope::{MAX_ALIAS_DEPTH, MAX_ALIAS_EXPANSIONS, type_arguments};
use crate::schema_macro::{is_crate_local_root, is_extern_crate};

mod map_leaf;
#[cfg(test)]
pub use map_leaf::with_test_call_site_aliases;
use map_leaf::{
    BareNames, InheritedName, Named, ScopeFacts, inherited_errors, is_serde_json_map_leaf,
    named_by_the_file, std_aliases, through_crate_alias, unshadowed,
};
pub use map_leaf::{ItemSite, UseCollector, call_site_path, with_declaring_item};

/// Emit BOTH the marker-trait impl AND the per-field leaf-type
/// assertions for `input` — the single entry point called from
/// `schema_impl::derive_schema`.
///
/// `checked` is what the checks of the derive read off its attributes (the
/// constraints and serde keys of each field), `site` what its source file says
/// about it.
#[must_use]
pub fn emit_schema_supplements(
    input: &syn::DeriveInput,
    checked: &Checked,
    site: &ItemSite,
) -> TokenStream {
    let mut supplements = emit_marker_impl(input);
    // `extend` with one stream joins it in one step; with its tokens it takes them apart.
    supplements.extend([emit_field_assertions(input, checked, site)]);
    supplements.extend(ambiguous_projection(input).map(|error| error.to_compile_error()));
    supplements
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
    let bounds = parameter_bounds(&input.generics);
    // Only several bounds can disagree, and only a bound's own arguments
    // (`T: Iterator<Item = T::Item>`) can lead back to its parameter.
    let refusable = |bounds: &Vec<syn::Path>| {
        bounds.len() > 1
            || bounds
                .iter()
                .flat_map(|bound| &bound.segments)
                .any(|segment| !segment.arguments.is_none())
    };
    if !bounds.iter().any(refusable) {
        return None;
    }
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

/// Assert `T: ::vespera::Schema` for each non-exempt leaf type of every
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
/// - Leaf is a `type` alias of this crate (`type OrderId = i64;`): the leaves of what
///   it stands for are asserted instead (see `Leaves::through_alias`).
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
/// container override, and structs where every leaf is exempt.
fn emit_field_assertions(
    input: &syn::DeriveInput,
    checked: &Checked,
    site: &ItemSite,
) -> TokenStream {
    // Every generic parameter kind: a type `T`, a const `N`, a lifetime
    // (`"'a"`) — none of them is in scope in a module-level assertion. One
    // named like an alias of the file shadows it (`struct Holder<Text> { t: Text }`
    // with `use std::ffi::OsString as Text;`), so that alias is left out (R96-M4-L1).
    let generics: HashSet<String> = input
        .generics
        .params
        .iter()
        .map(|param| match param {
            syn::GenericParam::Type(t) => t.ident.to_string(),
            syn::GenericParam::Const(c) => c.ident.to_string(),
            syn::GenericParam::Lifetime(l) => format!("'{}", l.lifetime.ident),
        })
        .collect();
    let mut leaves = Leaves::new(&generics, site);

    let overrides = [SerdeSide::Serialize, SerdeSide::Deserialize]
        .map(|side| checked.container_override(&input.attrs, side));
    for ty in overrides.iter().flatten() {
        leaves.document(ty, false);
    }
    let fields_documented = overrides.iter().any(Option::is_none);
    if fields_documented
        && let syn::Data::Struct(data) = &input.data
        && let syn::Fields::Named(named) = &data.fields
    {
        // `Checked::read` keeps exactly one entry per named field, in declaration
        // order, so `zip` yields the full pairing.
        let read = checked.fields.iter().zip(&checked.keys);
        for (field, (constraints, keys)) in named.named.iter().zip(read) {
            if let Some(documented) = documented_type(field, constraints, *keys) {
                leaves.document(documented, std::ptr::eq(documented, &raw const field.ty));
            }
        }
    }

    // Tuple-struct fields and enum variant payloads are documented too. Their leaves
    // are not asserted, but the inherited-name refusal still applies (R101-SCOPE-1).
    if fields_documented && !site.facts.inherited.is_empty() {
        for field in other_documented_fields(&input.data) {
            leaves.refuse_inherited(field);
        }
    }
    leaves.items(input)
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

/// The first and the last token of a path.
type Place = [Span; 2];

/// A path in a documented type.
#[derive(Clone, Copy)]
struct Leaf<'t> {
    ty: &'t Type,
    path: &'t syn::Path,
    /// Its last segment.
    segment: &'t syn::PathSegment,
}

impl Leaf<'_> {
    fn place(self) -> Place {
        let colons = self.path.leading_colon.map(|colons| colons.spans[0]);
        let first = colons.unwrap_or_else(|| self.path.segments[0].ident.span());
        let last = match &self.segment.arguments {
            PathArguments::AngleBracketed(arguments) => arguments.gt_token.span,
            _ => self.segment.ident.span(),
        };
        [first, last]
    }
}

/// The leaf types of one derive that need a `Schema` impl, and the errors of the fields that
/// name a type the derive cannot follow.
struct Leaves<'s> {
    generics: &'s HashSet<String>,
    /// Where the names of the types are looked up.
    site: &'s ItemSite,
    /// The bare names that are serde_json's / SeaORM's items.
    bare: BareNames,
    /// The file's crate aliases, without the ones a generic parameter shadows.
    aliases: Cow<'s, [(String, String)]>,
    /// Those of them that name a `std` / `core` item.
    std_items: Vec<(String, String)>,
    /// The bare names that stand for a full path, without the ones a generic parameter
    /// shadows.
    targets: Cow<'s, [(String, String)]>,
    inherited: &'s [InheritedName],
    /// The leaves found in the type being documented, and what an error about each points at.
    found: Vec<(Type, Place)>,
    /// The alias that type names, while the leaves of what it stands for are read.
    alias: Place,
    /// Whether that type, or the alias of it being read, holds its leaves inside another one: a
    /// container, a tuple, a reference.
    within: bool,
    /// How many aliases that type was looked through on the way to where it is being read.
    depth: usize,
    /// How many aliases it may still be looked through.
    expansions: usize,
    /// The leaves to assert of the types the fields are declared with, as [`field_type`]s.
    declared: Vec<syn::Path>,
    /// Those of the types an attribute names.
    named: Vec<syn::Path>,
    /// The compile errors of the refused fields.
    refused: TokenStream,
}

impl<'s> Leaves<'s> {
    fn new(generics: &'s HashSet<String>, site: &'s ItemSite) -> Self {
        let facts: &ScopeFacts = &site.facts;
        let shadowed = |name: &str| generics.contains(name);
        let aliases = unshadowed(&facts.aliases, shadowed);
        Self {
            generics,
            site,
            bare: facts.bare,
            std_items: std_aliases(&aliases),
            aliases,
            targets: unshadowed(&facts.targets, shadowed),
            inherited: &facts.inherited,
            found: Vec::new(),
            alias: [Span::call_site(); 2],
            within: false,
            depth: 0,
            expansions: MAX_ALIAS_EXPANSIONS,
            declared: Vec::new(),
            named: Vec::new(),
            refused: TokenStream::new(),
        }
    }

    /// Asserts the leaves of a type the schema documents: the one a field is `declared` with,
    /// or one an attribute names. A type that roots an inherited name is refused by that error
    /// alone: its leaves are not asserted too (they would name the glob's item).
    fn document(&mut self, ty: &Type, declared: bool) {
        if self.refuse(ty) {
            return;
        }
        self.expansions = MAX_ALIAS_EXPANSIONS;
        self.read(ty);
        let asserted = if declared {
            &mut self.declared
        } else {
            &mut self.named
        };
        let found = self.found.drain(..);
        asserted.extend(found.map(|(leaf, place)| field_type(leaf, place)));
    }

    /// Collects the leaves of `ty`, a type as the file writes it.
    fn read(&mut self, ty: &Type) {
        // The type as the stored derive text reads it: a renamed serde_json / SeaORM leaf
        // (`use serde_json::Map as M;`) is its full path, so it is not asserted, and a
        // `std` / `core` item alias (`Map` for `use std::collections::HashMap as Map;`) is
        // the item, so its container unwrapping and builtin check see the std name.
        self.walk(&named_by_the_file(ty, &self.std_items, &self.targets));
    }

    /// Refuses each type path of `ty` that roots a name an ancestor module's glob brings in
    /// (see `map_leaf::inherited_errors`); `true` when there is one.
    fn refuse(&mut self, ty: &Type) -> bool {
        // Hardly a module has one.
        if self.inherited.is_empty() {
            return false;
        }
        let errors = inherited_errors(ty, self.generics, self.inherited);
        self.refused
            .extend(errors.iter().map(syn::Error::to_compile_error));
        !errors.is_empty()
    }

    /// The inherited-name refusal for one field of [`other_documented_fields`], by the type
    /// that documents it.
    fn refuse_inherited(&mut self, field: &syn::Field) {
        let constraints = extract_schema_constraints(&field.attrs);
        if let Some(documented) = documented_type(field, &constraints, SerdeKeys::of(&field.attrs))
        {
            self.refuse(documented);
        }
    }

    /// Collects the leaves of `ty` to assert.
    ///
    /// Recursively unwraps the "transparent for schema" containers
    /// (`Vec<_>`, `Option<_>`, `Box<_>`, `HashSet<_>`, `BTreeSet<_>`,
    /// `HashMap<_, V>`, `BTreeMap<_, V>`) down to the LEAF types that
    /// the assertion should fire on.  Maps are walked by the VALUE type (the key
    /// is the JSON object key, a string by convention).
    ///
    /// References, slices, arrays, tuples, parentheses and `macro_rules!`
    /// `$t:ty` groups are walked into like the generator does (a tuple is a
    /// fixed-length array of its elements, `[T; N]` / `&[T]` an array of `T`,
    /// `&T` is `T`), so an underived custom type there is still a compile error
    /// instead of a silent `{}`.  Shapes with no JSON form of their own
    /// (function pointers, `impl Trait`, `dyn Trait`, `!`) have no leaf.
    fn walk(&mut self, ty: &Type) {
        match ty {
            // A qualified projection (`<IntoIter<u8> as Iterator>::Item`) is any
            // value in the schema (`conversion`), and rustc resolves it only at the
            // use site: its last ident is the projected name, not the resolved type,
            // so it has no `Schema` impl to assert.
            Type::Path(type_path) if type_path.qself.is_none() => {
                let path = &type_path.path;
                if let Some(segment) = path.segments.last() {
                    self.walk_path(Leaf { ty, path, segment });
                }
            }
            Type::Reference(inner) => self.walk_into(&inner.elem),
            Type::Slice(inner) => self.walk_into(&inner.elem),
            Type::Array(inner) => self.walk_into(&inner.elem),
            Type::Paren(inner) => self.walk(&inner.elem),
            Type::Group(inner) => self.walk(&inner.elem),
            Type::Tuple(tuple) => tuple.elems.iter().for_each(|elem| self.walk_into(elem)),
            _ => {}
        }
    }

    /// [`Self::walk`] for the `inner` type of another one.
    fn walk_into(&mut self, inner: &Type) {
        self.within = true;
        self.walk(inner);
    }

    /// [`Self::walk`] for a path.
    fn walk_path(&mut self, leaf: Leaf<'_>) {
        let segment = leaf.segment;
        // The name is spelled once: comparing a compiler ident with a string spells it
        // again each time.
        let name = segment.ident.to_string();
        let name = name.as_str();
        let inner = match name {
            // `type_argument` skips lifetimes, so `Cow<'a, T>` yields `T`.
            "Vec" | "VecDeque" | "LinkedList" | "BinaryHeap" | "Option" | "Box" | "Arc" | "Rc"
            | "Cow" | "NonZero" | "HashSet" | "BTreeSet" => type_argument(segment, 0),
            "HashMap" | "BTreeMap" => type_argument(segment, 1),
            _ => return self.classify(leaf, name),
        };
        if let Some(inner) = inner {
            self.walk_into(inner);
        }
    }

    /// Asserts `leaf`, whose last segment is called `name`, unless it is exempt.
    fn classify(&mut self, leaf: Leaf<'_>, name: &str) {
        // Every classifier below reads the leaf through the call-site crate
        // aliases (`sj::Value` with `use vespera::serde_json as sj;` is
        // serde_json's `Value`); the assertion names the leaf as written, except
        // a std alias, which is already the std path (see `document`).
        let resolved = &*through_crate_alias(leaf.ty, &self.aliases);
        // A builtin-named leaf is the builtin only when it is bare or an
        // external crate's path; a user module's `api::Header` is a type of
        // its own, so it is checked like any other custom leaf.
        // `PhantomData<T>` has no `Schema` impl (std type), and serde writes it
        // as a unit (`null`): it is exempt here, not in the conversion builtin
        // list (`is_builtin_openapi_type`), whose leaf arms must stay in sync.
        if (is_builtin_openapi_type(name) || name == "PhantomData")
            && !is_user_module_path(resolved)
        {
            return;
        }
        // A `serde_json::Map<String, V>` is a JSON object whose members are
        // `V` (the conversion documents that), so `V`'s leaves are asserted
        // instead of the map itself.
        if is_serde_json_map_leaf(resolved, self.bare) {
            if let Some(value) = type_argument(leaf.segment, 1) {
                self.walk_into(value);
            }
            return;
        }
        // `chrono::TimeDelta` is documented as its tuple by the conversion (a
        // path rooted at `chrono`, see `is_chrono_time_delta_path`), so it has
        // no `Schema` impl to assert; a bare `TimeDelta` is a user type.
        let chrono_time_delta = matches!(resolved, Type::Path(path)
            if path.path.segments.len() > 1 && is_chrono_time_delta_path(&path.path))
            && !is_user_module_path(resolved);
        if !chrono_time_delta
            && !is_serde_json_value_leaf(resolved)
            && !is_bare_json_value_leaf(resolved, self.bare)
            && !type_contains_generic(leaf.ty, self.generics)
            && !self.through_alias(leaf, name)
        {
            // What an alias stands for is written elsewhere: here is its name.
            let place = if self.depth == 0 {
                leaf.place()
            } else {
                self.alias
            };
            self.found.push((leaf.ty.clone(), place));
        }
    }

    /// Collects the leaves of what `leaf`, whose last segment is called `name`, stands for
    /// when it is a `type` alias of the crate; `false` when it is none. rustc
    /// reads the alias as its type, which has a `Schema` impl only when it is one of the
    /// crate's own: `OrderId` for an `i64` has none.
    fn through_alias(&mut self, leaf: Leaf<'_>, name: &str) -> bool {
        // A name the parser knows is the type it knows in the document too.
        let looked = self.depth < MAX_ALIAS_DEPTH && self.expansions > 0;
        if !looked || is_known_type_name(name) {
            return false;
        }
        let Some(Named { alias, site }) = self.site.alias_of(leaf.path, name) else {
            return false;
        };
        self.expansions -= 1;
        let arguments = type_arguments(&leaf.segment.arguments);
        let Some(site) = site else {
            // Its names are the ones the item sees.
            let Some(ty) = alias.given(arguments, |_| {}) else {
                return false;
            };
            let before = self.found.len();
            let named_by_the_item = self.depth == 0;
            if named_by_the_item {
                self.within = false;
                self.alias = leaf.place();
            }
            self.depth += 1;
            self.read(&ty);
            self.depth -= 1;
            // A type of the crate alone has the alias for a name; in a body its own may be that
            // of another type.
            if named_by_the_item && !self.within && self.found.len() > before {
                self.found.truncate(before);
                self.found.push((leaf.ty.clone(), self.alias));
            }
            return true;
        };
        let none = HashSet::new();
        let mut there = Leaves::new(&none, &site);
        (there.depth, there.expansions) = (self.depth + 1, self.expansions);
        // The text is one of a type.
        if let Ok(ty) = syn::parse_str::<Type>(&alias.target) {
            there.read(&ty);
        }
        self.expansions = there.expansions;
        // The names of another module cannot be written here. A type of the crate alone has
        // the alias for a name; of one inside another type only what the use gives it does.
        let parameter = |(found, _): &(Type, Place)| {
            let called = |name: &str| matches!(found, Type::Path(ty) if ty.path.is_ident(name));
            alias.parameters.iter().position(|(name, _)| called(name))
        };
        if let [own] = there.found.as_slice()
            && !there.within
            && parameter(own).is_none()
        {
            self.found.push((leaf.ty.clone(), leaf.place()));
        } else {
            let given = there.found.iter().filter_map(parameter);
            let given = given.filter_map(|at| arguments.get(at));
            given.for_each(|argument| self.walk_into(argument));
        }
        true
    }

    /// The errors, and the items that assert the leaves collected: an impl for `input` with a
    /// clause per leaf of its fields. What an attribute names stands in a body instead: the
    /// type may leave a lifetime out there (`#[schema(value_type = Borrowed)]`), which a
    /// clause may not.
    fn items(self, input: &syn::DeriveInput) -> TokenStream {
        let Self {
            declared,
            named,
            refused: mut items,
            ..
        } = self;
        if !named.is_empty() {
            items.extend([quote! { const _: () = { #(let _: #named;)* }; }]);
        }
        if !declared.is_empty() {
            let name = &input.ident;
            let (impl_generics, ty_generics, clauses) = input.generics.split_for_impl();
            let own = clauses.into_iter().flat_map(|clauses| &clauses.predicates);
            items.extend([quote! {
                #[automatically_derived]
                impl #impl_generics ::vespera::__Documents for #name #ty_generics
                where #(#own,)* #(#declared:,)* {}
            }]);
        }
        items
    }
}

/// `::vespera::__FieldType<leaf>`, a type the compiler finds at `place`: an error about it
/// points at the user's type. The names in it are the derive's, so no lint takes the path for
/// one the user wrote.
///
/// Built as a path, whose tokens join those around it one by one (a stream among them is a copy
/// and a join, both the compiler's work).
fn field_type(leaf: Type, [first, last]: Place) -> syn::Path {
    let derive = Span::call_site();
    let mut segments = ["vespera", "__FieldType"]
        .map(|name| syn::PathSegment::from(syn::Ident::new(name, derive)));
    segments[1].arguments = PathArguments::AngleBracketed(syn::AngleBracketedGenericArguments {
        colon2_token: None,
        lt_token: syn::Token![<](derive),
        args: std::iter::once(GenericArgument::Type(leaf)).collect(),
        gt_token: syn::Token![>](last),
    });
    syn::Path {
        leading_colon: Some(syn::Token![::](first)),
        segments: segments.into_iter().collect(),
    }
}

/// The `nth` type argument of `segment` (lifetimes and constants do not count).
fn type_argument(segment: &syn::PathSegment, nth: usize) -> Option<&Type> {
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    args.args
        .iter()
        .filter_map(|arg| match arg {
            GenericArgument::Type(inner) => Some(inner),
            _ => None,
        })
        .nth(nth)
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
                let name = first.ident.to_string();
                self.found |= name == "Self" || self.names.contains(&name);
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
    // Leaves reaching here are always paths (`Leaves::walk`), but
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
fn is_bare_json_value_leaf(ty: &Type, bare: BareNames) -> bool {
    bare.json_value && matches!(ty, Type::Path(type_path) if type_path.path.is_ident("JsonValue"))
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
    let Some(last) = segments.last() else {
        return false;
    };
    // Most leaves end here, before any other segment is spelled.
    let last = last.ident.to_string();
    if last != "JsonValue" && last != "Value" {
        return false;
    }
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
    if last == "JsonValue" {
        let sea_orm = external && segments.iter().any(|segment| segment.ident == "sea_orm");
        return serde_json || sea_orm;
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
mod tests_aliases;

#[cfg(test)]
mod tests_emission;

#[cfg(test)]
mod tests_unnamed;
