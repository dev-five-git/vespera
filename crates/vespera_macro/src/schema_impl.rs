//! Schema derive macro implementation.
//!
//! This module implements the `#[derive(Schema)]` derive macro that registers
//! types for `OpenAPI` schema generation.
//!
//! # Overview
//!
//! The `#[derive(Schema)]` macro registers a struct or enum for inclusion in the `OpenAPI` spec.
//! It stores metadata about the type which is later used by the `vespera!` macro to generate
//! the `OpenAPI` components/schemas section.
//!
//! # Global Schema Storage
//!
//! This module uses a global [`SCHEMA_STORAGE`] mutex to collect all schema types across
//! a crate at compile time. This is necessary because proc-macros are invoked independently,
//! so we need a shared location to gather all types before generating the final `OpenAPI` spec.
//!
//! # Custom Schema Names
//!
//! By default, the `OpenAPI` schema name matches the struct name. You can customize it:
//!
//! ```ignore
//! #[derive(Schema)]
//! #[schema(name = "CustomSchemaName")]
//! pub struct MyType { ... }
//! ```
//!
//! # Key Functions
//!
//! - [`extract_schema_name_attr`] - Extract custom name from `#[schema]` attribute
//! - [`derive_schema`] - Process the derive macro input: the metadata to register, and the items

use crate::gather::Gather as _;
use std::{
    cell::OnceCell,
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, LazyLock, Mutex},
};

use proc_macro2::{LineColumn, TokenStream};

use crate::metadata::StructMetadata;
use crate::parser::{extract_default, strip_raw_prefix_owned};
use crate::schema_assertions::ItemSite;
use crate::tree_walk::nested_meta;

use checked::{Checked, SerdeKeys};
use default_fns::DefaultFns;
use item_count::{count_items_named, count_named, count_named_with};
use macro_items::generator_names;

/// Per-crate registry of `#[derive(Schema)]` metadata.
///
/// The OUTER key is [`current_crate_key`] (the consuming crate's
/// `CARGO_MANIFEST_DIR`); the inner map is `schema name -> metadata` exactly
/// as before. Scoping by crate stops a long-lived rust-analyzer proc-macro
/// server — which expands MANY crates in ONE process — from leaking crate
/// A's schemas into crate B's generated `openapi.json`. A plain `cargo build`
/// runs each crate in its own process, so the outer map only ever holds one
/// bucket there; the scoping matters only for the shared-server (IDE) case.
type SchemaBucket = Arc<HashMap<String, StructMetadata>>;
type SchemaStorage = HashMap<String, SchemaBucket>;

pub static SCHEMA_STORAGE: LazyLock<Mutex<SchemaStorage>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Crate-identity key for the process-global metadata registries
/// ([`SCHEMA_STORAGE`], `ROUTE_STORAGE`, `CRON_STORAGE`).
///
/// Uses `CARGO_MANIFEST_DIR` (set per-crate by cargo, and re-set per expanded
/// crate by the rust-analyzer proc-macro server). When unset — a non-cargo
/// invocation — all entries share one empty-string bucket, i.e. the prior
/// un-scoped global behaviour, which is correct for that single-build case.
#[must_use]
pub fn current_crate_key() -> String {
    crate::schema_macro::file_cache::get_manifest_dir().unwrap_or_default()
}

/// Run `f` against the current crate's schema bucket, creating it when absent.
///
/// Centralises the three invariants every mutating access to [`SCHEMA_STORAGE`]
/// must uphold — poison-tolerant locking, per-crate scoping via
/// [`current_crate_key`], and copy-on-write mutation of the [`Arc`] bucket —
/// exactly as [`crate::macro_storage::register`] does for the `Vec`-bucket
/// registries. Read-only snapshotting deliberately does NOT go through here:
/// [`current_crate_schemas`] must not create a bucket.
fn with_current_crate_bucket<R>(f: impl FnOnce(&mut HashMap<String, StructMetadata>) -> R) -> R {
    let mut guard = SCHEMA_STORAGE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(Arc::make_mut(
        guard
            .entry(current_crate_key())
            .or_insert_with(|| Arc::new(HashMap::new())),
    ))
}

/// Register a `#[derive(Schema)]` metadata entry for the current crate.
///
/// Returns `Err(())` when a DIFFERENT source item is already registered under
/// `name` for THIS crate (the silent duplicate-schema-name footgun) so the
/// caller can raise a spanned compile error. Re-registration from the same
/// source identity replaces the previous metadata, which keeps long-lived
/// proc-macro servers correct across IDE edits.
///
/// Accepted without an error even though the item differs (R28-SM0-L2): an
/// identical definition (same-named items of different modules, kept as
/// variants, see `variants`), and a stored item that moved within its file or
/// left it (an IDE rename / move). The stored item is then replaced.
pub fn register_schema(name: String, metadata: StructMetadata) -> Result<(), ()> {
    stale::record(metadata.source_identity.as_deref());
    with_current_crate_bucket(|bucket| {
        if let Some(existing) = bucket.get(&name) {
            let same_identity = existing.source_identity.is_some()
                && existing.source_identity == metadata.source_identity;
            let same_definition = existing.definition == metadata.definition;
            let moved = !same_identity
                && is_same_item_moved(
                    existing.source_identity.as_deref(),
                    metadata.source_identity.as_deref(),
                );
            if same_definition || same_identity || moved {
                // Two items of different modules with one definition: the
                // storage keeps the last, `schema!` reads each by module.
                if !same_identity && !moved && existing.source_identity.is_some() {
                    variants::record(&name, existing);
                    variants::record(&name, &metadata);
                } else if same_identity || moved {
                    variants::update(&name, existing, &metadata)?;
                }
                bucket.insert(name, metadata);
                return Ok(());
            }
            // Same-named variants edited alike, the stored one first; or the
            // stored item left its file (an IDE rename / move).
            if variants::converge(&name, &metadata) || stale::left_its_file(existing) {
                bucket.insert(name, metadata);
                return Ok(());
            }
            // One macro calls both so: the author has no name to change where it is
            // called. The document shows the last one.
            if metadata.name_in_macro.is_some() && existing.name_in_macro == metadata.name_in_macro
            {
                eprintln!("{}", same_macro_warning(&name));
                bucket.insert(name, metadata);
                return Ok(());
            }
            return Err(());
        }
        bucket.insert(name, metadata);
        Ok(())
    })
}

/// The warning for two types a macro calls `name` in two modules.
fn same_macro_warning(name: &str) -> String {
    format!(
        "warning: vespera: a macro writes several types with the schema name `{name}` and \
         other fields; the OpenAPI document describes the last one wherever one of them is \
         used. Let the macro give each its own name: `#[schema(name = ..)]`."
    )
}

/// The position of an item's ident, when its span reports one.
///
/// On rustc 1.88+ (the crate's MSRV) proc-macro2 enables real `Span::start`,
/// so a derive's input reports its position there. `None` is the answer for a
/// span without a line (line 0: a dummy span, or a toolchain older than 1.88,
/// where `Span::start` is a dummy), which is why the identity keeps a token
/// fallback (R23-SM1). Re-parsed text (the fallback parser) always carries real
/// positions.
fn ident_position(ident: &syn::Ident) -> Option<LineColumn> {
    #[cfg(test)]
    if HIDE_POSITIONS.with(std::cell::Cell::get) {
        return None;
    }
    let start = crate::schema_macro::crate_layout::item_position(ident.span());
    (start.line != 0).then_some(start)
}

// Test seam: unit tests parse with a fallback parser that always reports real
// positions, so a span without a line (what a pre-1.88 toolchain reports) is
// simulated here instead.
#[cfg(test)]
thread_local! {
    static HIDE_POSITIONS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Hides item positions (as a span without a line does) until dropped.
#[cfg(test)]
pub struct PositionsHidden;

#[cfg(test)]
impl Drop for PositionsHidden {
    fn drop(&mut self) {
        HIDE_POSITIONS.with(|hidden| hidden.set(false));
    }
}

/// Start hiding item positions for the guard's lifetime.
#[cfg(test)]
pub fn hide_positions() -> PositionsHidden {
    HIDE_POSITIONS.with(|hidden| hidden.set(true));
    PositionsHidden
}

/// The disambiguating part of an item's source identity: its `line:column`
/// when the span reports one, else a hash of the item's own tokens (R23-SM1).
/// Two same-named items of one file with different bodies then keep distinct
/// identities where no position is reported (a span without a line). The tokens
/// are only built (`item_tokens`) when no position is reported.
fn source_suffix<S: AsRef<str>>(
    position: Option<LineColumn>,
    item_tokens: impl FnOnce() -> S,
) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    if let Some(at) = position {
        return format!("{}:{}", at.line, at.column);
    }
    let mut hasher = DefaultHasher::new();
    item_tokens().as_ref().hash(&mut hasher);
    format!("tokens:{:016x}", hasher.finish())
}

/// Source identity of a derive: `file::Ident@line:column` (or `@tokens:..`
/// without a reported position, see [`source_suffix`]).
///
/// The suffix distinguishes two same-named items in different inline `mod`s
/// of ONE file (`file::Ident` alone collided, so the second silently replaced
/// the first instead of raising the duplicate-name error).
fn derive_source_identity(
    input: &syn::DeriveInput,
    position: Option<LineColumn>,
    call_site_file: &Path,
) -> String {
    format!(
        "{}::{}@{}",
        call_site_file.display(),
        input.ident,
        source_suffix(position, || {
            quote::ToTokens::to_token_stream(input).to_string()
        })
    )
}

/// Two identities that differ only in their `@line:column` suffix are the
/// SAME item that moved (an IDE edit re-expanding in a long-lived
/// proc-macro server) unless the file really contains more than one item of
/// that name (same-named structs in different inline `mod`s). The file is
/// re-read to tell the two apart; an unreadable file keeps the lenient
/// "moved" interpretation.
fn is_same_item_moved(existing: Option<&str>, incoming: Option<&str>) -> bool {
    let (Some(existing), Some(incoming)) = (existing, incoming) else {
        return false;
    };
    let base = |identity: &str| {
        identity
            .rsplit_once('@')
            .map_or_else(|| identity.to_string(), |(base, _)| base.to_string())
    };
    let existing_base = base(existing);
    if existing_base != base(incoming) {
        return false;
    }
    let Some((file, ident)) = existing_base.rsplit_once("::") else {
        return false;
    };
    // Exactly one item of that name → it moved.  Zero means the item could not
    // be located (e.g. generated by a macro), which is ambiguous: keep the
    // strict `line:column` identity rather than assume a move.
    crate::schema_macro::file_cache::get_parsed_file(Path::new(file)).is_none_or(|parsed| {
        // A macro item declaring the ident may add one more (R43-SM-L1, R44-SM0-L1).
        count_named(&parsed.items, ident) == (1, 0)
    })
}

/// Builds derive metadata while preserving the invariant that source identity is
/// attached only when the caller supplies the macro call-site file explicitly.
/// `declared` becomes the item the stored text spells.
fn build_struct_metadata(
    declared: &mut syn::DeriveInput,
    schema_name: String,
    call_site_file: Option<&Path>,
    site: &ItemSite,
) -> StructMetadata {
    let identity =
        call_site_file.map(|file| derive_source_identity(declared, site.position(), file));
    // The stored text is parsed later by the `vespera!` expansion, which may sit
    // in another file: its type paths must name what the declaring file meant
    // (its crate aliases resolved here, R82-P4-L1).
    let definition = site.name_the_files_items(declared);
    let definition = crate::source_tokens::without_dollar_crate(definition, declared);
    let mut metadata = StructMetadata::new(schema_name, definition);
    metadata.name_in_macro = crate::schema_macro::crate_layout::name_in_macro();
    // No call-site file (unit tests): no identity.
    identity
        .into_iter()
        .fold(metadata, StructMetadata::with_source_identity)
}

/// A custom schema name must match the OpenAPI component-key pattern
/// `^[a-zA-Z0-9.\-_]+$` (the `components.schemas` key it becomes).
pub fn require_component_key(name: &str, span: proc_macro2::Span) -> syn::Result<()> {
    if !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Ok(());
    }
    Err(syn::Error::new(
        span,
        format!(
            "schema name \"{name}\" must match `^[a-zA-Z0-9.\\-_]+$` (it is a `components.schemas` key): rename the type or use `#[schema(name = \"..\")]` with letters, digits, `.`, `-` or `_`"
        ),
    ))
}

/// The metadata `schema_type!(Dto from .., ignore, name = "DtoSchema")`
/// pre-registers, built like the derive's for `#[schema(name = ..)]`: the
/// name is the author's (never namespaced by `export_app!`), the Rust ident
/// aliases it (`Json<Dto>` → `$ref: DtoSchema`), and the macro call site is
/// its source identity.
pub fn named_type_metadata(name: &str, ident: &syn::Ident, definition: String) -> StructMetadata {
    let identity = crate::schema_macro::crate_layout::call_site_file().map(|file| {
        format!(
            "{}::{ident}@{}",
            file.display(),
            source_suffix(ident_position(ident), || definition.as_str())
        )
    });
    let mut metadata = StructMetadata::new(name.to_string(), definition);
    metadata.explicit_schema_name = true;
    let rust_ident = syn::ext::IdentExt::unraw(ident).to_string();
    metadata.rust_ident = (rust_ident != name).then_some(rust_ident);
    metadata.name_in_macro = crate::schema_macro::crate_layout::name_in_macro();
    // No call-site file (unit tests): no identity.
    identity
        .into_iter()
        .fold(metadata, StructMetadata::with_source_identity)
}

/// The spanned `compile_error!` for a conflicting `Schema` name. The
/// `#[derive(Schema)]` and the `schema_type!(.., ignore)` pre-registration
/// share it, so either expansion order reports the same error.
#[must_use]
pub fn duplicate_name_error(name: &str, span: proc_macro2::Span) -> syn::Error {
    syn::Error::new(
        span,
        format!(
            "duplicate vespera Schema name `{name}` -- two different struct \
             definitions both register under the same OpenAPI schema name. \
             The later definition would silently overwrite the earlier one \
             in the generated `openapi.json`. Rename one of the structs, or \
             annotate one with `#[schema(name = \"OtherName\")]` to give \
             them distinct OpenAPI names."
        ),
    )
}

/// Register the `schema_type!(.., ignore)` pre-registration (R28-MR2-1). The
/// emitted struct carries no `#[derive(Schema)]`, so this is its only
/// registration, and it follows the derive's duplicate-name rule: a different
/// definition already under the name is a [`duplicate_name_error`], an
/// identical one stays a no-op.
pub fn register_ignored_schema(
    metadata: StructMetadata,
    span: proc_macro2::Span,
) -> syn::Result<()> {
    let name = metadata.name.clone();
    register_schema(name.clone(), metadata).map_err(|()| duplicate_name_error(&name, span))
}

/// Snapshot of the current crate's registered schemas — a cheap `Arc` clone of
/// this crate's bucket, so consumers never deep-clone every stored definition.
#[must_use]
pub fn current_crate_schemas() -> Arc<HashMap<String, StructMetadata>> {
    SCHEMA_STORAGE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&current_crate_key())
        .cloned()
        .unwrap_or_else(|| Arc::new(HashMap::new()))
}

#[derive(Default)]
struct SchemaAttributeSummary {
    name: Option<String>,
    has_ref_override: bool,
}

/// Parse the container-level `#[schema(...)]` attributes.
///
/// `name` / `ref` must be string literals; any malformed attribute is a
/// spanned compile error (previously the parse result was discarded with
/// `let _ =`, silently ignoring e.g. `#[schema(name = Foo)]`). Unknown keys
/// are tolerated (their `= value` / `(...)` payload is consumed) because
/// field-level keys share the `schema` attribute namespace.
fn collect_schema_attribute_summary(
    attrs: &[syn::Attribute],
) -> syn::Result<SchemaAttributeSummary> {
    let mut summary = SchemaAttributeSummary::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("schema")) {
        if matches!(attr.meta, syn::Meta::Path(_)) {
            // Bare `#[schema]` carries no settings.
            continue;
        }
        let mut attr_name = None;
        nested_meta(attr, &mut |meta| {
            if meta.path.is_ident("name") {
                // A repeated key inside one attribute is refused, as serde
                // refuses it; only a key across attributes keeps the first.
                if attr_name.is_some() {
                    return Err(meta.error("duplicate `name` in `#[schema(..)]`"));
                }
                let lit: syn::LitStr = meta.value()?.parse()?;
                if lit.value().is_empty() {
                    return Err(syn::Error::new_spanned(
                        &lit,
                        "`#[schema(name = ..)]` is the OpenAPI component name: it must not be empty",
                    ));
                }
                attr_name = Some(lit.value());
            } else if meta.path.is_ident("ref") {
                summary.has_ref_override = true;
                meta.value()?.parse::<syn::LitStr>()?;
            } else if meta.path.is_ident("value_type") {
                // A type (`Vec<Wire>`), which the `Expr` arm below would reject.
                meta.value()?.parse::<syn::Type>()?;
            } else if meta.input.peek(syn::Token![=]) {
                meta.value()?.parse::<syn::Expr>()?;
            } else if meta.input.peek(syn::token::Paren) {
                meta.input.parse::<proc_macro2::Group>()?;
            }
            Ok(())
        })?;
        if summary.name.is_none() {
            summary.name = attr_name;
        }
    }
    Ok(summary)
}

/// Extract custom schema name from #[schema(name = "...")] attribute.
///
/// A malformed `#[schema(..)]` yields `None` here rather than an error. That
/// is safe for the `schema_type!` callers: `schema` is only a helper attribute
/// of `derive(Schema)`, so a source type that carries one without deriving
/// `Schema` is already rejected by rustc ("cannot find attribute"), and a
/// deriving source reports the same malformed attribute from the derive.
pub fn extract_schema_name_attr(attrs: &[syn::Attribute]) -> Option<String> {
    collect_schema_attribute_summary(attrs).ok()?.name
}

/// Processes the input of a `#[derive(Schema)]`: the metadata to register (`None` with the
/// `compile_error!` of a refused input), and the items to emit.
pub fn derive_schema(input: syn::DeriveInput) -> (Option<StructMetadata>, TokenStream) {
    // The field-level `custom(..)` garde rules as hidden functions of the
    // type, which a `schema_type!` DTO names instead of copying the rule
    // (nothing for a struct without such a rule). Written when the derive is
    // refused too: a DTO that reads the struct from its file names them, and
    // would add an E0599 per rule to the error reported here.
    let (rule_fns, rule_fn_names) = rule_fns::emit(&input);
    let (metadata, mut expanded) = match derive_schema_items(input) {
        Ok((mut metadata, items, names_deprecated)) => {
            metadata.rule_fns = rule_fn_names;
            if names_deprecated {
                return (Some(metadata), allowing_deprecated(&items, &rule_fns));
            }
            (Some(metadata), items)
        }
        Err(error) => (None, error.to_compile_error()),
    };
    // `extend` with one stream joins it in one step; with its tokens it takes them apart.
    expanded.extend([rule_fns]);
    (metadata, expanded)
}

/// The items of a derive that names something deprecated (`Checked::names_deprecated`), without
/// the lint. They name the type and its fields' types by the user's own tokens, so rustc reports
/// each as a use of the user's, at the type that is deprecated and at a field that allows it.
///
/// `rule_fns` is a constant already: an `impl` inside two of them is what rustc's
/// `non_local_definitions` reports.
fn allowing_deprecated(items: &TokenStream, rule_fns: &TokenStream) -> TokenStream {
    let allow = quote::quote! { #[allow(deprecated)] };
    let rule_fns = (!rule_fns.is_empty()).then(|| quote::quote! { #allow #rule_fns });
    quote::quote! {
        #allow
        const _: () = { #items };
        #rule_fns
    }
}

/// [`derive_schema`] of a copy of `input`.
#[cfg(test)]
pub fn process_derive_schema(input: &syn::DeriveInput) -> (Option<StructMetadata>, TokenStream) {
    derive_schema(input.clone())
}

/// The `struct`, `enum` or `union` of the item (`crate_layout::place_at`).
pub fn keyword(input: &syn::DeriveInput) -> proc_macro2::Span {
    match &input.data {
        syn::Data::Struct(data) => data.struct_token.span,
        syn::Data::Enum(data) => data.enum_token.span,
        syn::Data::Union(data) => data.union_token.span,
    }
}

/// [`derive_schema`] without the hidden rule functions, the first refusal as an error; and
/// whether the items name something deprecated.
fn derive_schema_items(
    mut input: syn::DeriveInput,
) -> syn::Result<(StructMetadata, TokenStream, bool)> {
    // Every `#[schema(..)]` list is parsed once here, and the steps below ask an
    // attribute question only where some list can answer it.
    let checked = Checked::read(&input)?;
    // A custom serde codec whose wire shape is unknown and not overridden by
    // `#[schema(value_type = ..)]` is a compile error on the field.
    if checked.has_codec
        && let Some(error) = crate::parser::schema::wire_override::derive_codec_error(&input)
    {
        return Err(error);
    }
    // Check for custom schema settings from #[schema(...)] attributes in one pass.
    let schema_attr = collect_schema_attribute_summary(&input.attrs)?;
    // Enum shapes serde cannot represent (an internally tagged newtype variant
    // wrapping a scalar) are compile errors, not dropped variants. Only a tag
    // makes one.
    if let syn::Data::Enum(data_enum) = &input.data
        && checked.container_keys.has(SerdeKeys::TAG)
    {
        crate::parser::validate_enum_for_schema(&syn::ItemEnum {
            attrs: input.attrs.clone(),
            vis: input.vis.clone(),
            enum_token: data_enum.enum_token,
            ident: input.ident.clone(),
            generics: input.generics.clone(),
            brace_token: data_enum.brace_token,
            variants: data_enum.variants.clone(),
        })?;
    }
    // Unraw'd like every other schema name (`struct r#type` is `type`).
    let ident = input.ident.to_string();
    let rust_name = strip_raw_prefix_owned(ident.clone());
    // The schema name is the `components.schemas` key: a value outside the
    // OpenAPI key pattern would otherwise reach the document unchecked. The
    // default is the Rust ident (R29-SM0-L2: a non-ASCII ident such as `회원`
    // compiles, so it is checked too), but `#[schema(ref = ..)]` keeps the
    // type out of `components`, so only an explicit name is checked then
    // (R30-SM-L1).
    let component_key = schema_attr
        .name
        .as_deref()
        .or((!schema_attr.has_ref_override).then_some(rust_name.as_str()));
    component_key.map_or(Ok(()), |key| require_component_key(key, input.ident.span()))?;

    // The file the derive stands in (none in unit tests: a fallback span has no
    // file), and what it says about the item.
    let call_site_file = crate::schema_macro::crate_layout::call_site_file();
    let site = call_site_file
        .as_deref()
        .map_or_else(ItemSite::default, |file| {
            ItemSite::of(&ident, ident_position(&input.ident), file)
        });
    if !site.is_declared() {
        // A macro writes it: the others of the call stand where its name does.
        crate::schema_macro::crate_layout::tell_the_call();
    }
    // Extract default values from serde(default = "fn_name") attributes at derive time.
    let defaulted = defaulted_fields(&input, &checked);
    let mut field_defaults = BTreeMap::new();
    if !defaulted.is_empty() {
        let types = TypeDefaults::of(&site);
        if let Some(file_path) = call_site_file.as_deref() {
            let line = site.position().map_or(0, |name| name.line);
            let functions = DefaultFns::of(&rust_name, line, file_path);
            field_defaults = extract_field_defaults(&defaulted, &types, &functions);
        }
        validate_serde_defaults(
            &defaulted,
            &field_defaults,
            &types,
            call_site_file.is_some(),
        )?;
    }
    serde_repr::ambiguous_declaration(&input, &site).map_or(Ok(()), Err)?;

    // When the `validation` feature is enabled on `vespera_macro`,
    // additionally emit `impl ::vespera::__validation::garde::Validate
    // for #StructName { ... }` so the field-level `#[schema(...)]`
    // constraints carry runtime checks alongside their OpenAPI metadata.
    // The emit function returns an empty `TokenStream` when no field
    // requests a runtime rule or when the feature is off.
    let mut expanded = crate::garde_emit::emit_garde_validate(&input, &checked);
    // Emit the `::vespera::Schema` marker impl + per-field
    // `T: ::vespera::Schema` leaf assertions: a field of a custom type
    // that forgot its own `#[derive(Schema)]` becomes a compile error
    // instead of a silent `{type:"object"}` in the spec. Additive — it
    // does not change the emitted OpenAPI bytes for any field.
    let supplements = crate::schema_assertions::emit_schema_supplements(&input, &checked, &site);
    expanded.extend([supplements]);

    // The input is spelled last: it becomes the item the stored text names, so no
    // step copies it. Schema-derived types appear in the OpenAPI document
    // (include_in_openapi: true) unless they refer to another one.
    serde_repr::add_source_derives(&mut input, checked.container_keys, &site);
    let has_explicit_schema_name = schema_attr.name.is_some();
    let schema_name = schema_attr.name.unwrap_or_else(|| rust_name.clone());
    let mut metadata =
        build_struct_metadata(&mut input, schema_name, call_site_file.as_deref(), &site);
    if has_explicit_schema_name {
        metadata.explicit_schema_name = true;
        if rust_name != metadata.name {
            metadata.rust_ident = Some(rust_name);
        }
    }
    if schema_attr.has_ref_override {
        metadata.include_in_openapi = false;
    }
    metadata.field_defaults = field_defaults;
    Ok((metadata, expanded, checked.names_deprecated))
}

/// A named field with a serde default.
struct Defaulted<'f> {
    field: &'f syn::Field,
    /// The function of a `default = "fn"`; `None` for the type's `Default`: a bare
    /// `default`, and any on a `#[form_data(default)]` field.
    function: Option<String>,
    /// `#[form_data(default)]`: the Multipart derive fills the field with
    /// `Default::default()`, whatever serde default it also names.
    form_data: bool,
    /// Whether serde never reads the field (`skip` / `skip_deserializing`): there is no
    /// request property whose default could be documented.
    unread: bool,
}

impl Defaulted<'_> {
    /// The field's name, the key of its default.
    fn name(&self) -> String {
        self.field.ident.as_ref().map_or_else(
            || "unknown".to_string(),
            |ident| strip_raw_prefix_owned(ident.to_string()),
        )
    }
}

/// The fields of a struct with a serde default. Only those `checked` found the key on are
/// asked for one.
fn defaulted_fields<'f>(input: &'f syn::DeriveInput, checked: &Checked) -> Vec<Defaulted<'f>> {
    let syn::Data::Struct(data) = &input.data else {
        return Vec::new();
    };
    data.fields
        .iter()
        .zip(&checked.keys)
        .filter(|(_, keys)| keys.has(SerdeKeys::DEFAULT))
        .filter_map(|(field, keys)| {
            let function = extract_default(&field.attrs)?;
            let form_data = crate::multipart_impl::has_form_data_default(&field.attrs);
            let unread = keys.has(SerdeKeys::SKIP) && {
                let skip = crate::parser::schema::extract_serde_skip_flags(&field.attrs);
                skip.skip || skip.skip_deserializing
            };
            Some(Defaulted {
                field,
                function: function.filter(|_| !form_data),
                form_data,
                unread,
            })
        })
        .into_list()
}

/// What `Default::default()` is for the field types of one derive, where it is known.
struct TypeDefaults<'s> {
    site: &'s ItemSite,
    /// The module the types are written in, looked up for the first type that needs it.
    module: OnceCell<Vec<String>>,
}

impl<'s> TypeDefaults<'s> {
    const fn of(site: &'s ItemSite) -> Self {
        Self {
            site,
            module: OnceCell::new(),
        }
    }

    /// The value for a field of type `ty` (see `get_type_default`).
    ///
    /// Nearly every such type starts with a name its file leaves alone (`Vec`, `bool`,
    /// `std`): it reads the same in any module, so none is looked for. Finding the module
    /// and confirming its scope cost more than the rest of the derive.
    fn value(&self, ty: &syn::Type) -> Option<serde_json::Value> {
        let unbound = matches!(ty, syn::Type::Path(path) if path.path.segments.first().is_some_and(|root| {
            let root = strip_raw_prefix_owned(root.ident.to_string());
            !crate::schema_macro::is_crate_local_root(&root) && self.site.leaves_unbound(&root)
        }));
        let module: &[String] = if unbound {
            &[]
        } else {
            self.module
                .get_or_init(|| crate::schema_macro::call_site_module().unwrap_or_default())
        };
        crate::schema_macro::type_utils::get_type_default(ty, module)
    }
}

/// The defaults the `fields` of a struct document: the value a `default = "fn"` names, and
/// the type's own on a `#[form_data(default)]` field. One whose value is not known is left
/// out.
///
/// Each function is looked up from the struct's own module (see `default_fns`): a bare name
/// in the inline `mod` declaring the struct, a `crate::..` path (what `schema_type!` re-roots
/// a source field's function to) in that module.
fn extract_field_defaults(
    fields: &[Defaulted],
    types: &TypeDefaults,
    functions: &DefaultFns,
) -> BTreeMap<String, serde_json::Value> {
    let mut defaults = BTreeMap::new();
    for defaulted in fields {
        let ty = &defaulted.field.ty;
        let value = match &defaulted.function {
            Some(function) => functions
                .value(function)
                .or_else(|| default_fns::std_type_default(function, ty, types)),
            None if defaulted.form_data => types.value(ty),
            None => None,
        };
        if let Some(value) = value {
            defaults.insert(defaulted.name(), value);
        }
    }
    defaults
}

/// The `#[serde(default ..)]` fields whose default cannot be documented, as one error.
///
/// Without the call-site file no `default = "fn"` function can be looked up,
/// so those defaults are skipped (left undocumented); a bare `#[serde(default)]`
/// is still checked against the type's static default.
///
/// `file_known`: the call-site file is known, so `default = "fn"` values
/// could be resolved (without it they are not checked).
fn validate_serde_defaults(
    fields: &[Defaulted],
    field_defaults: &BTreeMap<String, serde_json::Value>,
    types: &TypeDefaults,
    file_known: bool,
) -> Result<(), syn::Error> {
    let mut errors: Option<syn::Error> = None;
    for defaulted in fields.iter().filter(|defaulted| !defaulted.unread) {
        let field = defaulted.field;
        let known = || match defaulted.function {
            Some(_) => !file_known || field_defaults.contains_key(&defaulted.name()),
            None => types.value(&field.ty).is_some(),
        };
        if has_schema_default(&field.attrs) || known() {
            continue;
        }

        let field_name = defaulted.name();
        let error = syn::Error::new_spanned(
            field,
            format!(
                "cannot statically determine the OpenAPI default for field `{field_name}` which has `#[serde(default = ...)]` (or bare `#[serde(default)]`); add an explicit `#[schema(default = \"...\")]`"
            ),
        );
        if let Some(existing) = &mut errors {
            existing.combine(error);
        } else {
            errors = Some(error);
        }
    }

    errors.map_or(Ok(()), Err)
}

/// [`extract_field_defaults`] for a struct of the file at `file_path`, as a derive whose
/// place in it is not known.
#[cfg(test)]
pub fn extract_field_defaults_from_path(
    input: &syn::DeriveInput,
    file_path: &Path,
) -> BTreeMap<String, serde_json::Value> {
    let checked = Checked::read(input).unwrap();
    let fields = defaulted_fields(input, &checked);
    let site = ItemSite::default();
    let name = strip_raw_prefix_owned(input.ident.to_string());
    let functions = DefaultFns::of(&name, input.ident.span().start().line, file_path);
    extract_field_defaults(&fields, &TypeDefaults::of(&site), &functions)
}

/// [`validate_serde_defaults`] for the fields of `input`, as a derive whose place in its file
/// is not known.
#[cfg(test)]
fn validate_serde_default_values(
    input: &syn::DeriveInput,
    field_defaults: &BTreeMap<String, serde_json::Value>,
    file_known: bool,
) -> Result<(), syn::Error> {
    let checked = Checked::read(input).unwrap();
    let fields = defaulted_fields(input, &checked);
    let site = ItemSite::default();
    validate_serde_defaults(
        &fields,
        field_defaults,
        &TypeDefaults::of(&site),
        file_known,
    )
}

/// A `#[schema(default ...)]` key on the field, wherever it sits in the list.
fn has_schema_default(attrs: &[syn::Attribute]) -> bool {
    crate::parser::schema::extract_schema_default(attrs).is_some()
}

pub mod checked;
mod default_fns;
mod item_count;
mod macro_items;
mod rule_fns;
pub use rule_fns::emit as emit_rule_fns;
pub mod serde_repr;
mod stale;
pub mod variants;

#[cfg(test)]
#[path = "schema_impl/tests.rs"]
mod tests;

#[cfg(test)]
mod tests_identity;

#[cfg(test)]
mod tests_ignored;

#[cfg(test)]
mod tests_wire_override;

#[cfg(test)]
mod tests_defaults;

#[cfg(test)]
mod tests_type_defaults;

#[cfg(test)]
mod tests_twins_and_raw;

#[cfg(test)]
mod tests_stale;
