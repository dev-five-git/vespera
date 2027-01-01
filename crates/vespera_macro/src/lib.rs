//! Vespera macro implementation crate.
//!
//! This crate contains all the proc-macros for Vespera:
//! - `#[vespera::route(...)]` - Mark a function as a route handler
//! - `#[derive(Schema)]` - Register a type for `OpenAPI` schema generation
//! - `schema!(...)` - Get `OpenAPI` schema at compile time
//! - `vespera!(...)` - Generate Axum router with `OpenAPI`
//! - `export_app!(...)` - Export router for merging
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────┐
//! │ Compile-time (vespera! macro)                                    │
//! ├─────────────────────────────────────────────────────────────────┤
//! │ 1. Scan src/routes/ for .rs files              [collector]       │
//! │ 2. Parse #[route] attributes                   [args, route]     │
//! │ 3. Extract handler signatures                  [parser]          │
//! │ 4. Convert Rust types → JSON Schema            [parser/schema]   │
//! │ 5. Build OpenAPI document                      [openapi_gen]     │
//! │ 6. Write openapi.json to disk                  [vespera_impl]    │
//! │ 7. Generate Axum Router TokenStream            [router_codegen]  │
//! │ 8. Inject Swagger/ReDoc HTML routes           [router_codegen]  │
//! └─────────────────────────────────────────────────────────────────┘
//!
//! # Module Organization
//!
//! - `args` - Parse `#[route(...)]` attribute arguments
//! - `collector` - Filesystem scanning and route discovery
//! - `cron_impl` - `#[cron(...)]` attribute macro implementation
//! - `env_access` - The only environment reads (thread-local overrides in tests)
//! - `error` - Unified error handling
//! - `file_utils` - Path normalization and file fingerprints
//! - `garde_emit` - `garde::Validate` impls from `#[schema(...)]` rules
//! - `http` - HTTP method constants and validation
//! - `macro_storage` - Shared per-crate storage for `#[route]` / `#[cron]` metadata
//! - `mcp` - MCP tools of the routes flagged `mcp`
//! - `metadata` - Type definitions for collected metadata
//! - `method` - HTTP method token stream generation
//! - `multipart_impl` - `#[derive(Multipart)]` implementation
//! - `openapi_generator` - OpenAPI spec assembly
//! - `parser` - Type extraction and schema generation
//! - `route` - Route information structures
//! - `route_impl` - Route attribute macro implementation
//! - `router_codegen` - Router and macro input parsing
//! - `schema_assertions` - Compile-time `Schema` assertions from `#[derive(Schema)]`
//! - `schema_impl` - Schema derive macro implementation
//! - `schema_macro` - `schema!` / `schema_type!` macro implementation
//! - `security` - Route security requirements vs declared schemes and scopes
//! - `vespera_impl` - Main macro orchestration

mod args;
mod cargo_bins;
mod collector;
mod cron_impl;
mod env_access;
mod error;
mod file_utils;
mod garde_emit;
mod gather;
mod http;
mod macro_storage;
mod mcp;
mod metadata;
mod method;
mod openapi_generator;

mod multipart_impl;
mod parser;
mod route;
mod route_impl;
mod router_codegen;
mod schema_assertions;
mod schema_impl;
mod schema_macro;
mod security;
mod source_tokens;
mod tree_walk;
mod trust;
mod vespera_impl;

use proc_macro::TokenStream;

use crate::{
    router_codegen::{AutoRouterInput, ExportAppInput, process_vespera_input},
    vespera_impl::{process_export_app, process_vespera_macro},
};

/// route attribute macro
#[cfg(not(tarpaulin_include))]
#[proc_macro_attribute]
pub fn route(attr: TokenStream, item: TokenStream) -> TokenStream {
    let _timed =
        schema_macro::file_cache::profile::time(schema_macro::file_cache::profile::Macro::Route);
    route_impl::route_attribute(attr.into(), item.into()).into()
}

/// cron attribute macro
///
/// Mark a function as a cron job with the given cron expression.
///
/// The expression is evaluated in **UTC** unless `tz = "Area/City"` names an
/// IANA time zone (needs the `cron-tz` feature; unknown names are compile
/// errors).  `overlap = "skip"` skips a tick while the previous run of the
/// same job is still going (default `"allow"`: runs may overlap).
///
/// # Example
/// ```ignore
/// #[vespera::cron("0 */5 * * * *")]
/// pub async fn cleanup_sessions() {
///     println!("Running cleanup");
/// }
///
/// #[vespera::cron("0 0 9 * * Mon-Fri", tz = "Asia/Seoul", overlap = "skip")]
/// pub async fn morning_report() {}
/// ```
#[cfg(not(tarpaulin_include))]
#[proc_macro_attribute]
pub fn cron(attr: TokenStream, item: TokenStream) -> TokenStream {
    let _timed =
        schema_macro::file_cache::profile::time(schema_macro::file_cache::profile::Macro::Cron);
    cron_impl::cron_attribute(attr.into(), item.into()).into()
}

/// Stand-in for `#[vespera::cron]` re-exported by `vespera` when its `cron`
/// feature is off: the function is kept, no job is registered, and a
/// `compile_error!` names the feature instead of a later unresolved
/// `vespera::cron::start_once_for_crate` inside `vespera!`'s expansion.
#[doc(hidden)]
#[cfg(not(tarpaulin_include))]
#[proc_macro_attribute]
pub fn cron_feature_disabled(_attr: TokenStream, item: TokenStream) -> TokenStream {
    cron_impl::feature_disabled_error(item.into()).into()
}

/// Derive macro for Schema
///
/// Supports `#[schema(name = "CustomName")]` attribute to set custom `OpenAPI` schema name.
///
/// # Duplicate schema name detection
///
/// `SCHEMA_STORAGE` is keyed by the OpenAPI schema name (struct ident by
/// default, or `#[schema(name = "...")]` if specified).  When two
/// **different** struct definitions register under the same name, only
/// the last one would survive in `openapi.json` — a silent footgun
/// that has bitten real users.  This derive therefore checks the
/// storage before inserting and emits a `compile_error!` so the
/// conflict surfaces at build time instead of at spec-generation time.
///
/// Identical re-registrations (e.g. incremental rebuilds running the
/// same derive twice) are idempotent: the definition token-stream
/// matches and the second call is a no-op.
#[cfg(not(tarpaulin_include))]
#[proc_macro_derive(Schema, attributes(schema, serde))]
pub fn derive_schema(input: TokenStream) -> TokenStream {
    let _timed = schema_macro::file_cache::profile::time(
        schema_macro::file_cache::profile::Macro::DeriveSchema,
    );
    schema_macro::file_cache::bump_epoch();

    let input = syn::parse_macro_input!(input as syn::DeriveInput);
    let span = input.ident.span();
    schema_macro::crate_layout::place_at(span, schema_impl::keyword(&input), || {
        quote::ToTokens::to_token_stream(&input)
    });
    let (metadata, expanded) = schema_impl::derive_schema(input);
    let Some(metadata) = metadata else {
        return TokenStream::from(expanded);
    };
    let name = metadata.name.clone();

    // Register into the current crate's bucket (see `current_crate_key`).
    // `Err` means a DIFFERENT definition is already registered under this name
    // for this crate — surface it as a hard compile error rather than the
    // silent last-write-wins overwrite that would hide a schema from the
    // generated `openapi.json`.
    if schema_impl::register_schema(name.clone(), metadata).is_err() {
        // The derive's other output (the `garde::Validate` impl, the
        // `Schema` marker, the leaf assertions) stays: without it every
        // later `Validated<T>` / `T: Schema` use adds a cascade of
        // "trait bound not satisfied" errors next to this one.
        let err = schema_impl::duplicate_name_error(&name, span).to_compile_error();
        return TokenStream::from(quote::quote! { #err #expanded });
    }

    TokenStream::from(expanded)
}

/// Derive macro for `Multipart` with serde attribute support.
///
/// This is vespera's re-implementation of `axum_typed_multipart`'s derive macro
/// that natively supports `#[serde(rename_all)]` and `#[serde(rename)]` for
/// field name resolution in multipart form data.
///
/// # Supported Attributes
///
/// **Struct-level:**
/// - `#[serde(rename_all = "camelCase")]` — rename all fields (highest priority)
/// - `#[try_from_multipart(rename_all = "camelCase")]` — fallback rename
/// - `#[try_from_multipart(strict)]` — reject unknown/duplicate fields
/// - `#[serde(deny_unknown_fields)]` — reject unknown (and nameless) parts
///   (`400`), matching the closed request schema
///
/// **Field-level:**
/// - `#[form_data(field_name = "...")]` — explicit field name override
/// - `#[serde(rename = "...")]` — serde field rename
/// - `#[form_data(limit = "10MiB")]` — field size limit
/// - `#[form_data(default)]` — use `Default::default()` when missing
#[cfg(not(tarpaulin_include))]
#[proc_macro_derive(Multipart, attributes(serde, form_data, try_from_multipart))]
pub fn derive_multipart(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as syn::DeriveInput);
    TokenStream::from(multipart_impl::process_derive(&input))
}

/// Stand-in for the `Multipart` derive, re-exported by `vespera` as
/// `vespera::Multipart` when its `multipart` feature is **off**: it accepts the
/// same helper attributes and expands to a single `compile_error!` naming the
/// feature, so `#[derive(Multipart)]` — also emitted by
/// `schema_type!(..., multipart)` — fails with an actionable message instead of
/// an unresolved `vespera::multipart::...` path inside generated code.
#[doc(hidden)]
#[cfg(not(tarpaulin_include))]
#[proc_macro_derive(
    MultipartFeatureDisabled,
    attributes(serde, form_data, try_from_multipart)
)]
pub fn derive_multipart_feature_disabled(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as syn::DeriveInput);
    TokenStream::from(multipart_impl::feature_disabled_error(&input))
}

/// Generate an `OpenAPI` Schema from a type with optional field filtering.
///
/// This macro creates a `vespera::schema::Schema` struct at compile time
/// from a type that has `#[derive(Schema)]`.
///
/// # Syntax
///
/// ```ignore
/// // Full schema (all fields)
/// let user_schema = schema!(User);
///
/// // Schema with fields omitted
/// let response_schema = schema!(User, omit = ["password", "internal_id"]);
///
/// // Schema with only specified fields (pick)
/// let summary_schema = schema!(User, pick = ["id", "name"]);
/// ```
///
/// # Parameters
///
/// - `Type`: The type to generate schema for (must have `#[derive(Schema)]`)
/// - `omit = [...]`: Optional list of field names to exclude from the schema
/// - `pick = [...]`: Optional list of field names to include (excludes all others)
///
/// A name is the Rust identifier of a serialized field (one not
/// `#[serde(skip)]` / `skip_serializing`), or else the serde JSON name of a
/// serialized field (the `rename` / `rename_all` the schema documents); a name
/// that is both selects the Rust identifier. A serde-skipped field's identifier
/// takes no name from another field's JSON name. A JSON name shared by two
/// fields is a compile error, and so is a name no emitted field carries.
///
/// Note: `omit` and `pick` cannot be used together.
///
/// # Example
///
/// ```ignore
/// use vespera::{Schema, schema};
///
/// #[derive(Schema)]
/// struct User {
///     pub id: i32,
///     pub name: String,
///     pub email: String,
///     pub password: String,  // sensitive!
/// }
///
/// // For API responses, omit password
/// let response_schema = schema!(User, omit = ["password"]);
///
/// // For list endpoints, only return summary fields
/// let list_schema = schema!(User, pick = ["id", "name"]);
/// ```
#[cfg(not(tarpaulin_include))]
#[proc_macro]
pub fn schema(input: TokenStream) -> TokenStream {
    let _timed =
        schema_macro::file_cache::profile::time(schema_macro::file_cache::profile::Macro::Schema);
    schema_macro::file_cache::bump_epoch();

    let tokens = input.clone();
    let input = syn::parse_macro_input!(input as schema_macro::SchemaInput);
    let name = input.first_span();
    schema_macro::crate_layout::place_at(name, name, || tokens.into());

    let storage = schema_impl::current_crate_schemas();

    match schema_macro::generate_schema_code(&input, &storage) {
        Ok(tokens) => TokenStream::from(tokens),
        Err(e) => e.to_compile_error().into(),
    }
}

/// Lists the events of an MCP endpoint, for `vespera::mcp_events::Events::new`.
///
/// ```ignore
/// vespera::mcp_events![TaskAssigned(TaskFilter), ProjectClosed]
/// ```
///
/// Each is a type with `vespera::mcp_events::Event`; in parentheses stands its
/// `Arguments` type, nothing when that is `()`. Both need `#[derive(vespera::Schema)]`:
/// what a client is told of them is made of their fields and doc comments, like the
/// schemas of the OpenAPI document. Like `vespera!`, the macro knows the types of the
/// modules declared above the one that calls it.
#[cfg(feature = "mcp-events")]
#[cfg(not(tarpaulin_include))]
#[proc_macro]
pub fn mcp_events(input: TokenStream) -> TokenStream {
    let _timed =
        schema_macro::file_cache::profile::time(schema_macro::file_cache::profile::Macro::Schema);
    schema_macro::file_cache::bump_epoch();
    let events = syn::parse_macro_input!(input as mcp::EventList);
    let schemas = schema_impl::current_crate_schemas();
    mcp::event_types(&events, &schemas)
        .unwrap_or_else(|error| error.to_compile_error())
        .into()
}

/// Generate a new struct type derived from an existing type with field filtering.
///
/// This macro creates a new struct at compile time by picking or omitting fields
/// from an existing type that has `#[derive(Schema)]`.
///
/// # Syntax
///
/// ```ignore
/// // Pick specific fields
/// schema_type!(CreateUserRequest from User, pick = ["name", "email"]);
///
/// // Omit specific fields
/// schema_type!(UserResponse from User, omit = ["password", "internal_id"]);
///
/// // Without Clone derive
/// schema_type!(UserUpdate from User, pick = ["name"], clone = false);
/// ```
///
/// # Parameters
///
/// - `NewTypeName`: The name of the new struct to generate
/// - `from SourceType`: The source type to derive from (must have `#[derive(Schema)]`)
/// - `pick = [...]`: List of field names to include (excludes all others)
/// - `omit = [...]`: List of field names to exclude
///   (`pick` and `omit` names resolve as `schema!` resolves them: the Rust
///   identifier of a serialized field first, else the serde JSON name of a
///   serialized field; a name that selects no field, only a serde-skipped
///   field, or a JSON name shared by two fields is a compile error.
///   `rename`, `partial` and `relation_adapters` take Rust identifiers only;
///   a name of a field a `cfg` removes in this build is accepted and has no
///   effect there. `add` names new fields.)
/// - `clone = bool`: Whether to derive Clone (default: true)
/// - `partial`: Make all fields `Option<T>` (fields already `Option<T>` are unchanged)
/// - `partial = [...]`: Make only listed fields `Option<T>`
///
/// Note: `omit` and `pick` cannot be used together.
///
/// # Example
///
/// ```ignore
/// use vespera::{Schema, schema_type};
///
/// #[derive(Schema)]
/// pub struct User {
///     pub id: i32,
///     pub name: String,
///     pub email: String,
///     pub password: String,
/// }
///
/// // Generate CreateUserRequest with only name and email
/// schema_type!(CreateUserRequest from User, pick = ["name", "email"]);
///
/// // Generate UserPublic without password
/// schema_type!(UserPublic from User, omit = ["password"]);
///
/// // Now use in handlers:
/// pub async fn create_user(Json(req): Json<CreateUserRequest>) -> Json<UserPublic> {
///     // ...
/// }
/// ```
#[cfg(not(tarpaulin_include))]
#[proc_macro]
pub fn schema_type(input: TokenStream) -> TokenStream {
    let _timed = schema_macro::file_cache::profile::time(
        schema_macro::file_cache::profile::Macro::SchemaType,
    );
    schema_macro::file_cache::bump_epoch();

    let tokens = input.clone();
    let mut input = syn::parse_macro_input!(input as schema_macro::SchemaTypeInput);
    let name = input.new_type.span();
    let from = input.spans.from.unwrap_or(name);
    let told = schema_macro::crate_layout::place_at(name, from, || tokens.into());
    // The name of a `schema_type!` is in no declaration of the file, whoever writes it.
    schema_macro::crate_layout::tell_the_call();
    if let schema_macro::crate_layout::Told::Token(given) = told {
        // The derive on the type asks where its name stands.
        input.new_type.set_span(name.located_at(given));
    }
    let ignore_schema = input.ignore_schema;

    let (tokens, generated_metadata) = {
        let storage = schema_impl::current_crate_schemas();
        match schema_macro::generate_schema_type_code(&input, &storage) {
            Ok(result) => result,
            Err(e) => return e.to_compile_error().into(),
        }
    };

    // The emitted token stream contains a struct with
    // `#[derive(Schema)]`; that derive macro registers the schema into
    // `SCHEMA_STORAGE` on its own.  We only need to pre-register here
    // when `ignore_schema` is set, because in that case the emitted
    // struct does NOT carry `#[derive(Schema)]` and would otherwise
    // be invisible to the OpenAPI generator.
    //
    // Pre-registering in the non-ignore path would cause the
    // duplicate-name check in `derive_schema` to fire on every
    // `schema_type!` call — the macro's own pre-insert collides with
    // the derive's later insert because the two `StructMetadata`
    // definitions are textually different (the pre-registered one is
    // synthesised by `schema_macro`; the derive-emitted one is the
    // expanded struct token stream).
    // The pre-registration follows the derive's duplicate-name rule (R28-MR2-1):
    // a conflicting definition is the same compile error. The struct is still
    // emitted, so later uses of the type add no cascade.
    if ignore_schema
        && let Some(metadata) = generated_metadata
        && let Err(err) =
            schema_impl::register_ignored_schema(metadata, proc_macro2::Span::call_site())
    {
        let err = err.to_compile_error();
        return TokenStream::from(quote::quote! { #err #tokens });
    }
    TokenStream::from(tokens)
}

#[cfg(not(tarpaulin_include))]
#[proc_macro]
pub fn vespera(input: TokenStream) -> TokenStream {
    let _timed =
        schema_macro::file_cache::profile::time(schema_macro::file_cache::profile::Macro::Vespera);
    schema_macro::file_cache::bump_epoch();

    let input = syn::parse_macro_input!(input as AutoRouterInput);
    // Capture the `dir = "..."` literal span (or the macro call site when
    // `dir` is omitted) before `process_vespera_input` consumes `input`, so a
    // "route folder not found" diagnostic points at the offending argument
    // rather than the whole `vespera!` invocation.
    let folder_span = input
        .dir
        .as_ref()
        .map_or_else(proc_macro2::Span::call_site, syn::LitStr::span);
    let processed = process_vespera_input(input);
    // Per-crate snapshots (see `schema_impl::current_crate_key`): a shared
    // rust-analyzer proc-macro server never leaks another crate's schemas /
    // routes into this `vespera!` expansion.
    let schema_storage = schema_impl::current_crate_schemas();
    let route_storage = route_impl::current_crate_routes();

    match process_vespera_macro(&processed, &schema_storage, &route_storage, folder_span) {
        Ok(tokens) => tokens.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

/// Export a vespera app as a reusable component.
///
/// Generates a struct with:
/// - `OPENAPI_SPEC: &'static str` - The `OpenAPI` JSON spec
/// - `router() -> Router` - Function returning the Axum router
///
/// # Example
/// ```ignore
/// // Simple - uses "routes" folder by default
/// vespera::export_app!(MyApp);
///
/// // Custom directory and explicit public route prefix
/// vespera::export_app!(MyApp, dir = "api");
/// vespera::export_app!(MyPlugin, prefix = "/api/media-library");
/// // The latter emits routes under /api/media-library and namespaces generated
/// // component schemas (for example Item -> MediaLibraryItem). A conventional
/// // leading /api is omitted from the PascalCase schema namespace. An explicit
/// // #[schema(name = "SharedThing")] remains global and is not namespaced.
///
/// // Generates:
/// // pub struct MyApp;
/// // impl MyApp {
/// //     pub const OPENAPI_SPEC: &'static str = "...";
/// //     pub fn router() -> axum::Router { ... }
/// // }
/// ```
///
#[cfg(not(tarpaulin_include))]
#[proc_macro]
pub fn export_app(input: TokenStream) -> TokenStream {
    let _timed = schema_macro::file_cache::profile::time(
        schema_macro::file_cache::profile::Macro::ExportApp,
    );
    schema_macro::file_cache::bump_epoch();

    let ExportAppInput { name, dir, prefix } = syn::parse_macro_input!(input as ExportAppInput);
    // Capture the `dir = "..."` literal span (or the macro call site when
    // `dir` is omitted) before `dir` is consumed below, so a "route folder
    // not found" diagnostic points at the offending argument.
    let folder_span = dir
        .as_ref()
        .map_or_else(proc_macro2::Span::call_site, syn::LitStr::span);
    let dir_from_env = dir.is_none();
    let folder_name = match dir {
        Some(dir) => dir.value(),
        None => match crate::env_access::non_empty_var("VESPERA_DIR") {
            Ok(value) => value.unwrap_or_else(|| "routes".to_string()),
            Err(err) => return err.to_compile_error().into(),
        },
    };
    if let Err(err) = router_codegen::validate_route_dir(&folder_name, "export_app!", folder_span) {
        let err = if dir_from_env {
            crate::env_access::env_error(&err, "VESPERA_DIR")
        } else {
            err
        };
        return err.to_compile_error().into();
    }
    let prefix = prefix.map_or_else(String::new, |value| value.value());
    let schema_storage = schema_impl::current_crate_schemas();
    let Ok(manifest_dir) = crate::env_access::var("CARGO_MANIFEST_DIR") else {
        return syn::Error::new(proc_macro2::Span::call_site(), "export_app! macro: CARGO_MANIFEST_DIR is not set. This macro must be used within a cargo build.").to_compile_error().into();
    };

    let route_storage = route_impl::current_crate_routes();

    match process_export_app(
        &name,
        &folder_name,
        &schema_storage,
        &manifest_dir,
        &route_storage,
        &prefix,
        folder_span,
    ) {
        Ok(tokens) => tokens.into(),
        Err(e) => e.to_compile_error().into(),
    }
}
