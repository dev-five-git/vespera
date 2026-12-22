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
//! - [`process_derive_schema`] - Process the derive macro input and register the type

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

use crate::metadata::StructMetadata;
use crate::parser::{extract_default, strip_raw_prefix_owned};
use crate::schema_macro::file_cache::{FileFingerprint, get_file_fingerprint};

use macro_items::{generator_names, macro_counts};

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

static DEFAULT_FUNCTION_CACHE: LazyLock<Mutex<HashMap<PathBuf, DefaultFunctionCacheEntry>>> =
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
            return Err(());
        }
        bucket.insert(name, metadata);
        Ok(())
    })
}

/// The `(line, column)` of an item's ident, when its span reports one.
///
/// On rustc 1.88+ (the crate's MSRV) proc-macro2 enables real `Span::start`,
/// so a derive's input reports its position there. `None` is the answer for a
/// span without a line (line 0: a dummy span, or a toolchain older than 1.88,
/// where `Span::start` is a dummy), which is why the identity keeps a token
/// fallback (R23-SM1). Re-parsed text (the fallback parser) always carries real
/// positions.
fn ident_position(ident: &syn::Ident) -> Option<(usize, usize)> {
    #[cfg(test)]
    if HIDE_POSITIONS.with(std::cell::Cell::get) {
        return None;
    }
    let start = ident.span().start();
    (start.line != 0).then_some((start.line, start.column))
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
fn source_suffix<S: AsRef<str>>(ident: &syn::Ident, item_tokens: impl FnOnce() -> S) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    if let Some((line, column)) = ident_position(ident) {
        return format!("{line}:{column}");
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
    call_site_file: Option<&Path>,
) -> Option<String> {
    call_site_file.map(|path| {
        format!(
            "{}::{}@{}",
            path.display(),
            input.ident,
            source_suffix(&input.ident, || {
                quote::ToTokens::to_token_stream(input).to_string()
            })
        )
    })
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

/// Count struct/enum items named `ident` ANYWHERE in `items`: inline modules,
/// fn bodies, impl / trait blocks, const / static initializers, and any other
/// nested block that can declare items.  Items (and inline modules) whose
/// `#[cfg]` is known to be false are not counted (L5, round 18: an inactive
/// cfg twin hid a move or a stale entry).
fn count_items_named(items: &[syn::Item], ident: &str) -> usize {
    count_named(items, ident).0
}

/// The literal struct / enum declarations of `ident` in `items` (the first
/// value) and the macro items whose tokens declare it (the second): a macro may
/// declare a same-named item the literal scan cannot see (R43-SM-L1). The two
/// are kept apart because `stale` reads a `schema_type!` invocation naming the
/// DTO as "still declared", which a macro item is not for a move.
fn count_named(items: &[syn::Item], ident: &str) -> (usize, usize) {
    count_named_with(items, ident, &generator_names(items))
}

/// [`count_named`] with the file-local generators given: a module's invocation
/// may name a generator defined outside the module (a top-level `macro_rules!`
/// is textually visible inside `mod first`, R52-SM0-L1), so the caller passes
/// the generators of the whole file.
// The visitor below is one override per item kind (the `let` case included,
// R79-SMI-L1), so the body runs past the line cap.
#[allow(clippy::too_many_lines)]
fn count_named_with(items: &[syn::Item], ident: &str, generators: &[String]) -> (usize, usize) {
    use crate::schema_macro::cfg_eval::{compiled_out, expr_compiled_out};
    struct Counter<'a> {
        ident: &'a str,
        count: usize,
        macros: usize,
        generators: &'a [String],
    }
    impl<'ast> syn::visit::Visit<'ast> for Counter<'_> {
        fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
            if !compiled_out(&item.attrs) {
                self.count += usize::from(item.ident == self.ident);
                syn::visit::visit_item_struct(self, item);
            }
        }
        fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
            if !compiled_out(&item.attrs) {
                self.count += usize::from(item.ident == self.ident);
                syn::visit::visit_item_enum(self, item);
            }
        }
        fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_mod(self, item);
            }
        }
        // Items whose bodies can declare more items (S20-0-2, round 20): a
        // `#[cfg]` that is false on the fn / impl / trait / const / static
        // hides everything inside it too.
        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_fn(self, item);
            }
        }
        fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_impl(self, item);
            }
        }
        fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_trait(self, item);
            }
        }
        fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_const(self, item);
            }
        }
        fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_item_static(self, item);
            }
        }
        // A macro item (an item-position invocation or a `macro_rules!`
        // definition) may declare a same-named item the literal scan cannot
        // see: counted apart (R43-SM-L1), see [`count_named`]. Statement-
        // position invocations inside fn bodies count the same way (R44-SM0-L1).
        fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
            if !compiled_out(&item.attrs) {
                self.macros += usize::from(macro_counts(&item.mac, self.ident, self.generators));
            }
        }
        fn visit_stmt_macro(&mut self, stmt: &'ast syn::StmtMacro) {
            if !compiled_out(&stmt.attrs) {
                self.macros += usize::from(macro_counts(&stmt.mac, self.ident, self.generators));
            }
        }
        // Expression-position invocations (a block tail `{ gen!(struct X) }`
        // without `;`, or `let _ = gen!(..);`) declare the same way (R72-SM-L1).
        // Not recursed into: the macro's tokens are not parsed as expressions.
        fn visit_expr_macro(&mut self, expr: &'ast syn::ExprMacro) {
            if !compiled_out(&expr.attrs) {
                self.macros += usize::from(macro_counts(&expr.mac, self.ident, self.generators));
            }
        }
        // A `let` statement's initialiser is visited as an expression, so a
        // false `#[cfg]` on the `let` hides what it declares (R79-SMI-L1).
        fn visit_local(&mut self, local: &'ast syn::Local) {
            if !compiled_out(&local.attrs) {
                syn::visit::visit_local(self, local);
            }
        }
        // A `match` arm and a struct-literal field carry their `#[cfg]` on the
        // arm / field, so a false one hides the items in its body (R91-SMB0-L1).
        fn visit_arm(&mut self, arm: &'ast syn::Arm) {
            if !compiled_out(&arm.attrs) {
                syn::visit::visit_arm(self, arm);
            }
        }
        fn visit_field_value(&mut self, field: &'ast syn::FieldValue) {
            if !compiled_out(&field.attrs) {
                syn::visit::visit_field_value(self, field);
            }
        }
        // A non-macro expression statement (`#[cfg(any())] { struct X; }`, an
        // `if` / `match` / loop) carries its `#[cfg]` on the expression, so a
        // false one hides what it contains (R80-SMB0-L1).
        fn visit_expr(&mut self, expr: &'ast syn::Expr) {
            if !expr_compiled_out(expr) {
                syn::visit::visit_expr(self, expr);
            }
        }
        // The associated items of an impl / trait block (R21-SM0-1, round 21):
        // a false `#[cfg]` on a method or associated const hides what its body
        // declares, like a free fn does.
        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_impl_item_fn(self, item);
            }
        }
        fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_trait_item_fn(self, item);
            }
        }
        fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_impl_item_const(self, item);
            }
        }
        fn visit_trait_item_const(&mut self, item: &'ast syn::TraitItemConst) {
            if !compiled_out(&item.attrs) {
                syn::visit::visit_trait_item_const(self, item);
            }
        }
    }
    let mut counter = Counter {
        ident,
        count: 0,
        macros: 0,
        generators,
    };
    for item in items {
        syn::visit::Visit::visit_item(&mut counter, item);
    }
    (counter.count, counter.macros)
}

/// Builds derive metadata while preserving the invariant that source identity is
/// attached only when the caller supplies the macro call-site file explicitly.
fn build_struct_metadata(
    input: &syn::DeriveInput,
    schema_name: String,
    call_site_file: Option<&Path>,
) -> StructMetadata {
    // The stored text is parsed later by the `vespera!` expansion, which may sit
    // in another file: its type paths must name what the declaring file meant
    // (its crate aliases resolved here, R82-P4-L1).
    let mut declared = input.clone();
    crate::schema_assertions::resolve_file_aliases(&mut declared, call_site_file);
    let metadata = StructMetadata::new(schema_name, quote::quote!(#declared).to_string());
    match derive_source_identity(input, call_site_file) {
        Some(identity) => metadata.with_source_identity(identity),
        None => metadata,
    }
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
    let identity = proc_macro2::Span::call_site().local_file().map(|file| {
        format!(
            "{}::{ident}@{}",
            file.display(),
            source_suffix(ident, || definition.as_str())
        )
    });
    let mut metadata = StructMetadata::new(name.to_string(), definition);
    metadata.explicit_schema_name = true;
    let rust_ident = syn::ext::IdentExt::unraw(ident).to_string();
    metadata.rust_ident = (rust_ident != name).then_some(rust_ident);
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
        attr.parse_nested_meta(|meta| {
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

#[derive(Clone)]
struct DefaultFunctionCacheEntry {
    fingerprint: FileFingerprint,
    /// `Arc` so a cache hit hands back a single pointer-clone instead of
    /// deep-cloning the whole `field -> default JSON` map on every derive that
    /// shares a file (the previous `BTreeMap` clone copied every entry).
    values: Arc<BTreeMap<String, serde_json::Value>>,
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

/// Process derive input and return metadata + expanded code
pub fn process_derive_schema(
    input: &syn::DeriveInput,
) -> (Option<StructMetadata>, proc_macro2::TokenStream) {
    let name = &input.ident;

    // Parse every field's `#[schema(...)]` constraints ONCE here and thread the
    // resulting slice into the supplement emitter (and, behind the `validation`
    // feature gate, into garde's `Validate` emitter). The previous codepath
    // re-ran `try_extract_schema_constraints` per field inside each callee — two
    // walks by default, three with `validation` on — for byte-identical output.
    let mut field_constraints: Vec<crate::parser::schema::schema_attrs::SchemaConstraints> =
        Vec::new();
    if let syn::Data::Struct(data_struct) = &input.data
        && let syn::Fields::Named(fields_named) = &data_struct.fields
    {
        field_constraints.reserve(fields_named.named.len());
        for field in &fields_named.named {
            match crate::parser::schema::schema_attrs::try_extract_schema_constraints(&field.attrs)
            {
                Ok(constraints) => field_constraints.push(constraints),
                Err(error) => return (None, error.to_compile_error()),
            }
        }
    }
    // Every other `#[schema(...)]` the schema parser reads (the container,
    // tuple-struct positions, enum variant fields) is checked too: there a
    // malformed recognized key would silently drop every constraint of that
    // attribute.
    let positional: Vec<&syn::Field> = match &input.data {
        syn::Data::Struct(data) if !matches!(data.fields, syn::Fields::Named(_)) => {
            data.fields.iter().collect()
        }
        syn::Data::Enum(data) => data.variants.iter().flat_map(|v| v.fields.iter()).collect(),
        _ => Vec::new(),
    };
    if let Err(error) = std::iter::once(input.attrs.as_slice())
        .chain(positional.iter().map(|field| field.attrs.as_slice()))
        .try_for_each(|attrs| {
            crate::parser::schema::schema_attrs::try_extract_schema_constraints(attrs).map(drop)
        })
    {
        return (None, error.to_compile_error());
    }

    // A custom serde codec whose wire shape is unknown and not overridden by
    // `#[schema(value_type = ..)]` is a compile error on the field.
    if let Some(error) = crate::parser::schema::wire_override::derive_codec_error(input) {
        return (None, error.to_compile_error());
    }
    // Check for custom schema settings from #[schema(...)] attributes in one pass.
    let schema_attr = match collect_schema_attribute_summary(&input.attrs) {
        Ok(summary) => summary,
        Err(error) => return (None, error.to_compile_error()),
    };
    // Enum shapes serde cannot represent (e.g. an internally tagged newtype
    // variant wrapping a scalar) are compile errors, not dropped variants.
    if let syn::Data::Enum(data_enum) = &input.data {
        let enum_item = syn::ItemEnum {
            attrs: input.attrs.clone(),
            vis: input.vis.clone(),
            enum_token: data_enum.enum_token,
            ident: input.ident.clone(),
            generics: input.generics.clone(),
            brace_token: data_enum.brace_token,
            variants: data_enum.variants.clone(),
        };
        if let Err(error) = crate::parser::validate_enum_for_schema(&enum_item) {
            return (None, error.to_compile_error());
        }
    }
    // Unraw'd like every other schema name (`struct r#type` is `type`).
    let rust_name = strip_raw_prefix_owned(name.to_string());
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
    if let Some(Err(error)) = component_key.map(|key| require_component_key(key, name.span())) {
        return (None, error.to_compile_error());
    }
    let has_explicit_schema_name = schema_attr.name.is_some();
    let schema_name = schema_attr.name.unwrap_or_else(|| rust_name.clone());

    // Extract default values from serde(default = "fn_name") attributes at derive time.
    // Span::call_site().local_file() returns None in unit tests — the map/unwrap_or_default
    // chain ensures the line is always executed even when the closure is not entered.
    let call_site_file = proc_macro2::Span::call_site().local_file();
    let field_defaults = call_site_file
        .as_deref()
        .map(|file_path| extract_field_defaults_from_path(input, file_path))
        .unwrap_or_default();

    if let Err(error) = check_derive_input(input, &field_defaults, call_site_file.as_deref()) {
        return (None, error.to_compile_error());
    }
    // Schema-derived types appear in OpenAPI spec (include_in_openapi: true)
    let repr_input = serde_repr::with_serde_repr_derives(input, call_site_file.as_deref())
        .or_else(|| serde_repr::with_multipart_vec_defaults(input, call_site_file.as_deref()));
    // Applied on top of the copies above: a struct can need several.
    let serialized = serde_repr::with_serialize_derive(
        repr_input.as_ref().unwrap_or(input),
        call_site_file.as_deref(),
    );
    let repr_input = serialized.or(repr_input);
    let mut metadata = build_struct_metadata(
        repr_input.as_ref().unwrap_or(input),
        schema_name,
        call_site_file.as_deref(),
    );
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

    // When the `validation` feature is enabled on `vespera_macro`,
    // additionally emit `impl ::vespera::__validation::garde::Validate
    // for #StructName { ... }` so the field-level `#[schema(...)]`
    // constraints carry runtime checks alongside their OpenAPI metadata.
    // The emit function returns an empty `TokenStream` when no field
    // requests a runtime rule or when the feature is off.
    let garde = crate::garde_emit::emit_garde_validate(input, &field_constraints);
    // Emit the `::vespera::Schema` marker impl + per-field
    // `T: ::vespera::Schema` leaf assertions: a field of a custom type
    // that forgot its own `#[derive(Schema)]` becomes a compile error
    // instead of a silent `{type:"object"}` in the spec. Additive — it
    // does not change the emitted OpenAPI bytes for any field.
    let supplements = crate::schema_assertions::emit_schema_supplements(input, &field_constraints);
    let expanded = quote::quote! {
        #garde
        #supplements
    };
    (Some(metadata), expanded)
}

/// Extract default values from `#[serde(default = "fn_name")]` attributes
/// using the given source file path.
///
/// Separated from [`process_derive_schema`] (which passes the call-site
/// file) for testability: `Span::call_site().local_file()`
/// returns `None` in unit tests, so this function accepts the path directly.
pub fn extract_field_defaults_from_path(
    input: &syn::DeriveInput,
    file_path: &Path,
) -> BTreeMap<String, serde_json::Value> {
    let mut defaults = BTreeMap::new();

    let fields = match &input.data {
        syn::Data::Struct(data) => match &data.fields {
            syn::Fields::Named(named) => &named.named,
            _ => return defaults,
        },
        _ => return defaults,
    };

    // Each function is looked up from the struct's own module (see
    // `default_fns`): a bare name in the inline `mod` declaring the struct,
    // a `crate::..` path (what `schema_type!` re-roots a source field's
    // function to) in that module.
    let struct_name = strip_raw_prefix_owned(input.ident.to_string());
    let line = input.ident.span().start().line;
    for (ident, field) in fields.iter().filter_map(|f| Some((f.ident.as_ref()?, f))) {
        // The Multipart derive fills a `#[form_data(default)]` field with
        // `Default::default()`, whatever serde default it also names.
        if form_data_default_wins(field) {
            // The derive sits on the struct, so the call site is its module.
            let module = crate::schema_macro::call_site_module().unwrap_or_default();
            if let Some(value) =
                crate::schema_macro::type_utils::get_type_default(&field.ty, &module)
            {
                defaults.insert(strip_raw_prefix_owned(ident.to_string()), value);
            }
            continue;
        }
        if let Some(Some(fn_path)) = crate::parser::extract_default(&field.attrs)
            && let Some(value) =
                default_fns::resolve_default_fn(&fn_path, &struct_name, line, file_path)
                    .or_else(|| default_fns::std_type_default(&fn_path, &field.ty))
        {
            defaults.insert(strip_raw_prefix_owned(ident.to_string()), value);
        }
    }
    defaults
}

/// A multipart field whose `#[form_data(default)]` decides the missing-part
/// value (`Default::default()`) over its serde default.
fn form_data_default_wins(field: &syn::Field) -> bool {
    extract_default(&field.attrs).is_some()
        && crate::multipart_impl::has_form_data_default(&field.attrs)
}

/// Static checks of a derive input before any metadata is built.
///
/// Without the call-site file no `default = "fn"` function can be looked up,
/// so those defaults are skipped (left undocumented); a bare `#[serde(default)]`
/// is still checked against the type's static default.
/// Same-named items of this file that derive different serde / Multipart sets
/// cannot be told apart without a reported position (a span without a line,
/// R23-SM1): an error beats copying one of their derive sets onto the other.
fn check_derive_input(
    input: &syn::DeriveInput,
    field_defaults: &BTreeMap<String, serde_json::Value>,
    call_site_file: Option<&Path>,
) -> Result<(), syn::Error> {
    validate_serde_default_values(input, field_defaults, call_site_file.is_some())?;
    serde_repr::ambiguous_declaration(input, call_site_file).map_or(Ok(()), Err)
}

/// `file_known`: the call-site file is known, so `default = "fn"` values
/// could be resolved (without it they are not checked).
fn validate_serde_default_values(
    input: &syn::DeriveInput,
    field_defaults: &BTreeMap<String, serde_json::Value>,
    file_known: bool,
) -> Result<(), syn::Error> {
    let fields = match &input.data {
        syn::Data::Struct(data) => match &data.fields {
            syn::Fields::Named(named) => &named.named,
            _ => return Ok(()),
        },
        _ => return Ok(()),
    };

    let mut errors: Option<syn::Error> = None;
    for field in fields {
        let Some(default_kind) = extract_default(&field.attrs) else {
            continue;
        };
        // Never read from the wire (`skip` / `skip_deserializing`): there is
        // no request property whose default could be documented.
        let skip = crate::parser::schema::extract_serde_skip_flags(&field.attrs);
        if skip.skip || skip.skip_deserializing {
            continue;
        }
        // `#[form_data(default)]`: the type's `Default` is the value.
        let default_kind = default_kind.filter(|_| !form_data_default_wins(field));
        if has_schema_default(&field.attrs)
            || (default_kind.is_some() && !file_known)
            || serde_default_is_resolvable(field, default_kind.as_ref(), field_defaults)
        {
            continue;
        }

        let field_name = field.ident.as_ref().map_or_else(
            || "unknown".to_string(),
            |ident| strip_raw_prefix_owned(ident.to_string()),
        );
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

fn serde_default_is_resolvable(
    field: &syn::Field,
    default_kind: Option<&String>,
    field_defaults: &BTreeMap<String, serde_json::Value>,
) -> bool {
    if default_kind.is_some() {
        return field.ident.as_ref().is_some_and(|ident| {
            field_defaults.contains_key(&strip_raw_prefix_owned(ident.to_string()))
        });
    }
    let module = crate::schema_macro::call_site_module().unwrap_or_default();
    crate::schema_macro::type_utils::get_type_default(&field.ty, &module).is_some()
}

/// A `#[schema(default ...)]` key on the field, wherever it sits in the list.
fn has_schema_default(attrs: &[syn::Attribute]) -> bool {
    crate::parser::schema::extract_schema_default(attrs).is_some()
}

fn cached_default_functions(file_path: &Path) -> Option<Arc<BTreeMap<String, serde_json::Value>>> {
    // Fingerprint via the SHARED per-epoch file cache: this populates the
    // epoch cache so the `get_parsed_file` below reuses it instead of issuing
    // a second `fs::metadata` syscall (the previous direct `fs::metadata` here
    // double-stat'd every derive with function defaults). The mtime+len
    // fingerprint also matches the file-content cache, so a size-changing
    // timestamp-preserving edit invalidates this cache too.
    let fingerprint = get_file_fingerprint(file_path)?;
    if let Some(values) = DEFAULT_FUNCTION_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(file_path)
        .and_then(|entry| (entry.fingerprint == fingerprint).then(|| Arc::clone(&entry.values)))
    {
        return Some(values);
    }

    let file_ast = crate::schema_macro::file_cache::get_parsed_file(file_path)?;
    let values = Arc::new(extract_default_functions_from_file(&file_ast));
    DEFAULT_FUNCTION_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            file_path.to_path_buf(),
            DefaultFunctionCacheEntry {
                fingerprint,
                values: Arc::clone(&values),
            },
        );
    Some(values)
}

/// The literal defaults of `file_ast`'s functions, keyed by their qualified name
/// (`name` at the file's top level, `inner::name` inside `mod inner`). Only what
/// `default_fns` resolves to one function in one active module is kept: a name
/// with several active items in its module is a cfg twin pair, and a module
/// name with several active declarations is a twin module, neither entered
/// (both are left to the parse-based lookup, which reports them as ambiguous).
fn extract_default_functions_from_file(
    file_ast: &syn::File,
) -> BTreeMap<String, serde_json::Value> {
    let mut values = BTreeMap::new();
    collect_module_defaults(&file_ast.items, "", &mut values);
    values
}

/// [`extract_default_functions_from_file`] for the items of the module `module`
/// (`""` = the file's top level), recursing into its unique inline modules.
fn collect_module_defaults(
    items: &[syn::Item],
    module: &str,
    values: &mut BTreeMap<String, serde_json::Value>,
) {
    use crate::schema_macro::cfg_eval::compiled_out;
    let active_fns: Vec<&syn::ItemFn> = items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Fn(func) if !compiled_out(&func.attrs) => Some(func),
            _ => None,
        })
        .collect();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for func in &active_fns {
        *counts
            .entry(strip_raw_prefix_owned(func.sig.ident.to_string()))
            .or_default() += 1;
    }
    for func in active_fns {
        let name = strip_raw_prefix_owned(func.sig.ident.to_string());
        if counts.get(&name) != Some(&1) {
            continue;
        }
        if let Some(value) = crate::openapi_generator::extract_default_value_from_function(func) {
            values.insert(qualified_name(module, &name), value);
        }
    }
    let active_mods: Vec<&syn::ItemMod> = items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Mod(module) if !compiled_out(&module.attrs) => Some(module),
            _ => None,
        })
        .collect();
    let mut module_counts: BTreeMap<String, usize> = BTreeMap::new();
    for item in &active_mods {
        *module_counts
            .entry(strip_raw_prefix_owned(item.ident.to_string()))
            .or_default() += 1;
    }
    for item in active_mods {
        let name = strip_raw_prefix_owned(item.ident.to_string());
        if module_counts.get(&name) != Some(&1) {
            continue;
        }
        if let Some((_, inner)) = &item.content {
            collect_module_defaults(inner, &qualified_name(module, &name), values);
        }
    }
}

/// `name` qualified by the module path `module` (`""` = the top level), the key
/// [`extract_default_functions_from_file`] stores a default under.
fn qualified_name(module: &str, name: &str) -> String {
    if module.is_empty() {
        name.to_owned()
    } else {
        format!("{module}::{name}")
    }
}

mod default_fns;
mod macro_items;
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
mod tests_twins_and_raw;

#[cfg(test)]
mod tests_stale;
