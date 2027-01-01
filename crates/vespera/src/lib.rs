//! **FastAPI-like developer experience for Rust.** Zero-config OpenAPI 3.1
//! generation for [Axum](https://docs.rs/axum).
//!
//! Vespera discovers your route handlers at compile time (one file under
//! `src/routes/` per URL segment), turns your Rust types into JSON Schema via
//! [`#[derive(Schema)]`](macro@Schema), writes `openapi.json`, and serves
//! Swagger UI / ReDoc — all from a single [`vespera!`] call.
//!
//! # Quick start
//!
//! ```toml
//! [dependencies]
//! vespera = "0.11"
//! tokio = { version = "1", features = ["full"] }
//! serde = { version = "1", features = ["derive"] }
//! ```
//!
//! ```text
//! src/
//! ├── main.rs
//! └── routes/
//!     ├── mod.rs      // pub mod users;
//!     └── users.rs
//! ```
//!
//! **`src/routes/users.rs`** — handlers are `pub async fn` with
//! [`#[vespera::route]`](macro@route):
//!
//! ```
//! use serde::{Deserialize, Serialize};
//! use vespera::Schema;
//! use vespera::axum::{Json, extract::Path};
//!
//! #[derive(Serialize, Deserialize, Schema)]
//! pub struct User {
//!     pub id: u32,
//!     pub name: String,
//! }
//!
//! /// Get user by ID
//! #[vespera::route(get, path = "/{id}", tags = ["users"])]
//! pub async fn get_user(Path(id): Path<u32>) -> Json<User> {
//!     Json(User { id, name: "Alice".into() })
//! }
//! ```
//!
//! **`src/main.rs`** (`ignore`d here because [`vespera!`] scans the caller's
//! `src/routes/` directory at compile time):
//!
//! ```ignore
//! mod routes;
//!
//! use vespera::{Serve, vespera};
//!
//! #[tokio::main]
//! async fn main() -> std::io::Result<()> {
//!     vespera!(openapi = "openapi.json", title = "My API", docs_url = "/docs")
//!         .serve("0.0.0.0:3000")
//!         .await
//! }
//! ```
//!
//! Only files under the scanned folder (`src/routes/`, or `dir = "..."`) are
//! discovered: a `#[vespera::route]` fn in any other file is a plain handler,
//! neither mounted nor in the spec, so mount it yourself.
//!
//! # Request validation
//!
//! Field constraints in `#[schema(...)]` are emitted into the OpenAPI document
//! **and** compiled into a runtime validator, which the [`Validated`]
//! extractor runs before your handler (failures become
//! `422 Unprocessable Entity` with an `{"errors":[{"message","path"}]}` body).
//! No extra dependency is needed — see [`Validated`] for details.
//!
//! # Cargo features
//!
//! | Feature | Default | Adds |
//! |---|---|---|
//! | `validation` | yes | [`Validated`] / [`ValidatedWith`] and the `#[derive(Schema)]`-generated validator |
//! | `mimalloc` | yes | mimalloc as the JNI cdylib's global allocator (no-op unless `jni` is enabled — an `ffi`-only cdylib keeps the system allocator) |
//! | `multipart` | yes | `multipart` — `TypedMultipart`, `#[derive(Multipart)]`, `schema_type!(..., multipart)` (adds tempfile + multer) |
//! | `cron` | no | `#[vespera::cron("...")]` jobs (evaluated in UTC) and the `cron` scheduler module (croner 5 adds no proc-macro dependencies) |
//! | `cron-tz` | no | `#[vespera::cron("...", tz = "Asia/Seoul")]` — IANA time zones for cron jobs (implies `cron`, adds chrono-tz) |
//! | `mcp` | no | `mcp()`: the routes flagged `#[vespera::route(.., mcp)]` are the tools of an MCP server, for AI clients |
//! | `mcp-events` | no | `mcp_events`: the clients of the MCP server are told when something happens, by signed webhooks (implies `mcp`, adds rustls and hyper's client) |
//! | `ws` | no | WebSockets: axum's `WebSocketUpgrade` extractor (`axum::extract::ws`) |
//! | `inprocess` | no | `inprocess` — drive a `Router` in-process without a TCP socket |
//! | `jni` | no | `jni`, `jni_app!` / `jni_apps!` — embed the app in a Java/Spring host |
//! | `ffi` | no | `ffi_app!` / `ffi_apps!` + the C ABI (`inprocess::ffi`, header `vespera.h`) — embed the app in a C/C++, Go, Python, .NET or Node host |
//! | `tracing` | no | `tracing` spans/events for in-process / JNI dispatch (`vespera.dispatch` span, error/panic events), cron diagnostics (target `vespera::cron`) instead of stderr, and multipart temp-file failure sources (target `vespera::multipart`); with `inprocess` / `jni` it also turns on `matched-path` |
//! | `matched-path` | no | axum's `MatchedPath` extractor (`axum::extract::MatchedPath`); axum then boxes it into every routed request |
//! | `original-uri` | no | axum's `OriginalUri` extractor (`axum::extract::OriginalUri`); axum then clones the request URI into every request |
//!
//! See the [repository README](https://github.com/dev-five-git/vespera#readme)
//! and the [documentation site](https://vespera.devfive.kr) for the full guide.

#![cfg_attr(docsrs, feature(doc_cfg))]

// Re-export vespera_core types so users don't need to depend on vespera_core directly
pub mod schema {
    pub use vespera_core::schema::*;
}

pub mod route {
    pub use vespera_core::route::*;
}

pub mod openapi {
    pub use vespera_core::openapi::*;
}

/// Swagger UI / ReDoc pages served by `vespera!(docs_url = ..., redoc_url = ...)`
/// (pinned, SRI-checked assets; spec escaped for the inline `<script>`).
pub mod docs {
    pub use vespera_core::docs::*;
}

/// Runtime of the generated `docs_url` / `redoc_url` / `spec_url` routes
/// (gzip negotiation, `ETag` / `304`). Not public API: only `vespera!` output
/// names it.
#[doc(hidden)]
pub mod __docs;

/// Runtime of the generated router: one call per route. Not public API: only
/// `vespera!` output names it.
#[doc(hidden)]
pub mod __router;

// Re-export OpenApi directly for convenience (used by merge feature)
pub use vespera_core::openapi::OpenApi;

// Re-export macros from vespera_macro
pub use vespera_macro::{Schema, export_app, route, schema, schema_type, vespera};

/// `#[vespera::cron("...")]` — a scheduled job started by `vespera!`.
#[cfg(feature = "cron")]
#[cfg_attr(docsrs, doc(cfg(feature = "cron")))]
pub use vespera_macro::cron;

// Without the `cron` feature `#[vespera::cron]` still resolves, but to a
// stand-in attribute that expands to a `compile_error!` naming the feature
// (instead of `vespera!` later emitting an unresolved `vespera::cron::...`).
#[cfg(not(feature = "cron"))]
#[doc(hidden)]
pub use vespera_macro::cron_feature_disabled as cron;

/// `#[derive(Multipart)]` — typed `multipart/form-data` extraction for
/// `multipart::TypedMultipart` (also emitted by `schema_type!(..., multipart)`).
#[cfg(feature = "multipart")]
#[cfg_attr(docsrs, doc(cfg(feature = "multipart")))]
pub use vespera_macro::Multipart;

// Without the `multipart` feature `#[derive(Multipart)]` still resolves, but to
// a stand-in derive that expands to a `compile_error!` naming the feature.
#[cfg(not(feature = "multipart"))]
#[doc(hidden)]
pub use vespera_macro::MultipartFeatureDisabled as Multipart;

/// Marker trait implemented by every `#[derive(Schema)]` type.
///
/// The derive macro auto-implements this trait, which is intentionally
/// empty — it carries no methods.  Its purpose is to anchor the
/// compile-time leaf-type assertions emitted by `#[derive(Schema)]`:
/// for every named field of a struct whose type is not a builtin OpenAPI
/// primitive, not `serde_json::Value`, and not marked `#[schema(any)]`, the
/// derive has the compiler check `T: ::vespera::Schema` for the
/// field's leaf type.  An unbound leaf — typically a custom struct
/// that forgot its own `#[derive(Schema)]` — becomes a compile error
/// at the field site instead of silently emitting `{type:object}`
/// into the OpenAPI document.  Enum variant fields and tuple-struct
/// fields are not asserted: a struct's unnamed fields and an enum's
/// variant fields get no such compile-time check.
///
/// Users normally never name this trait directly — `#[derive(Schema)]`
/// is the entire user surface.  If you intentionally want a field to
/// stay as opaque `{type:object}` (arbitrary JSON), mark it with
/// `#[schema(any)]` to skip the assertion AND lock the schema to
/// `object`.  `serde_json::Value` fields (and SeaORM's `Json` /
/// `JsonValue` aliases) are allowlisted automatically.  A field with
/// `#[schema(value_type = T)]` asserts `T` instead of its own type, and a
/// field converted by `#[serde(with = "..")]` is documented from its codec
/// (a well-known module such as `chrono::serde::ts_seconds`, a string type as
/// `string`) and not asserted; any other codec without `value_type` is a
/// compile error (its wire shape is unknown).
///
/// The trait and the `vespera::Schema` derive macro share the same
/// name but live in different namespaces (trait vs. derive-macro), so
/// the existing `#[derive(Schema)]` syntax continues to work
/// unchanged.
// `#[diagnostic::on_unimplemented]` on the trait names the fix for a map leaf that
// the derive asserts (R111-A): a `serde_json::Map` / `serde_json::Value` / SeaORM
// `JsonValue` is documented as a JSON object or value only when it is written by its
// name (`serde_json::Map<String, T>`, `sea_orm::JsonValue`) or imported under that
// name, so a renamed import or a glob vespera cannot read is asserted instead. The last
// one names the fix for a `type` alias: the derive reads those of its own crate, and the
// compiler names what the alias stands for, not the alias.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not implement `vespera::Schema`",
    label = "this type has no `Schema` impl",
    note = "`#[derive(Schema)]` on a struct or enum gives it one",
    note = "a `serde_json::Map` / `serde_json::Value` / SeaORM `JsonValue` is a JSON object or value only when written by its full path (`serde_json::Map<String, T>`, `serde_json::Value`, `sea_orm::JsonValue`) or imported under its own name; a renamed import (`use serde_json::Map as M;`) or a glob of a module vespera cannot read is asserted, so write the full path instead",
    note = "a `type` alias of another crate, or one that a macro writes, is not read: write the type it stands for in the field (`BTreeMap<String, String>`, not `other::Names`)"
)]
pub trait Schema {}

/// A type the schema of another one documents. To name it is to assert its [`Schema`] impl,
/// which is what `#[derive(Schema)]` does for each type of the user's in a field.
#[doc(hidden)]
pub struct __FieldType<T: Schema>(core::marker::PhantomData<T>);

/// A type `#[route(responses = [(404, NotFound)])]` documents, asserted like a
/// [`__FieldType`].
#[doc(hidden)]
pub struct __ResponseType<T: Schema + ?Sized>(pub core::marker::PhantomData<T>);

// Re-export serde_json for merge feature (runtime spec merging)
pub use serde_json;

// Re-export chrono for schema_type! datetime conversion
// This allows generated types to use chrono::DateTime without users adding chrono dependency
pub use chrono;

// Native multipart form data extraction (replaces axum_typed_multipart)
#[cfg(feature = "multipart")]
#[cfg_attr(docsrs, doc(cfg(feature = "multipart")))]
pub mod multipart;

// Re-export tempfile for schema_type! multipart mode (NamedTempFile)
#[cfg(feature = "multipart")]
#[cfg_attr(docsrs, doc(cfg(feature = "multipart")))]
pub use tempfile;

#[cfg(feature = "cron")]
#[cfg_attr(docsrs, doc(cfg(feature = "cron")))]
pub mod cron;

// Re-export tokio for cron scheduler spawning
#[cfg(feature = "cron")]
#[cfg_attr(docsrs, doc(cfg(feature = "cron")))]
pub use tokio;

// Keeps the optional `tracing` dependency referenced when `cron` is off. The
// `cron` diagnostics are the other `tracing` users here; the `multipart` error
// reporting (default feature) also calls `::tracing` directly, so with that
// feature enabled this line is redundant but harmless.
#[cfg(all(feature = "tracing", not(feature = "cron")))]
use tracing as _;

// Re-export axum for convenience
pub mod axum {
    pub use axum::*;
}

pub mod axum_extra {
    pub use axum_extra::*;
}

/// A router wrapper that defers merging until `with_state()` is called.
///
/// This is necessary because in Axum, routers can only be merged when they have
/// the same state type. By deferring the merge, we ensure that:
/// 1. The base router's `.with_state()` is called first, converting it to `Router<()>`
/// 2. Then the child routers (also `Router<()>`) are merged
///
/// This wrapper is returned by `vespera!()` when the `merge` parameter is used.
pub struct VesperaRouter<S>
where
    S: Clone + Send + Sync + 'static,
{
    base: axum::Router<S>,
    /// Routers to merge after `with_state()` is called
    merge_fns: Vec<fn() -> axum::Router<()>>,
    /// Layers deferred until **after** child routers are merged.
    ///
    /// Axum's `Router::layer` only wraps the routes present at call
    /// time, so applying a layer eagerly to `base` would leave
    /// `merge`d child routes un-layered (CORS / auth / trace silently
    /// skipped on merged routes).  Storing the layer as a closure and
    /// replaying it in `with_state()` after the merge guarantees it
    /// covers every route.  Each closure captures only the layer value
    /// (`L: Send + Sync`), so the boxed trait object stays `Send + Sync`
    /// and `VesperaRouter` keeps its previous auto-trait bounds.
    layers: Vec<Box<dyn FnOnce(axum::Router) -> axum::Router + Send + Sync>>,
}

impl<S> VesperaRouter<S>
where
    S: Clone + Send + Sync + 'static,
{
    /// Create a `VesperaRouter` from a base router and the child-app router
    /// factories to merge into it.
    ///
    /// This is invoked by the `vespera!` macro when the `merge = [...]`
    /// parameter is used; it is rarely constructed directly. Both the merge of
    /// the child routers and any [`layer`](Self::layer) added afterwards are
    /// **deferred** until [`with_state`](Self::with_state): Axum can only merge
    /// routers that share a state type, so the base router's state must be
    /// applied first. When a `vespera!` app has no `merge` entries the macro
    /// returns a plain `axum::Router` instead of this wrapper.
    #[must_use]
    pub fn new(base: axum::Router<S>, merge_fns: Vec<fn() -> axum::Router<()>>) -> Self {
        Self {
            base,
            merge_fns,
            layers: Vec::new(),
        }
    }

    /// Provide the state for the router and merge all child routers.
    ///
    /// This is equivalent to calling `Router::with_state()` and then merging
    /// all the child routers.
    ///
    /// After calling `with_state()`, the router's state type becomes `()` because
    /// the state has been provided. Child routers (also `Router<()>`) can then be merged.
    pub fn with_state(self, state: S) -> axum::Router<()> {
        // First, apply the state to convert Router<S> to Router<()>
        let mut router: axum::Router<()> = self.base.with_state(state);

        // Then merge all child routers (they are Router<()> which can be merged
        // into Router<()> without issues)
        for merge_fn in self.merge_fns {
            router = router.merge(merge_fn());
        }

        // Finally replay the deferred layers AFTER the merge so they wrap
        // both the base routes and every merged child route.  Applied in
        // insertion order, preserving Axum's "last layer is outermost"
        // semantics identical to chained `Router::layer` calls.
        for apply in self.layers {
            router = apply(router);
        }

        router
    }

    /// Add a layer to the router.
    ///
    /// The layer is **deferred** and applied in [`with_state`](Self::with_state)
    /// after child routers are merged, so it covers merged routes as well as
    /// the base router.
    #[must_use]
    pub fn layer<L>(mut self, layer: L) -> Self
    where
        L: tower_layer::Layer<axum::routing::Route> + Clone + Send + Sync + 'static,
        L::Service: tower_service::Service<axum::extract::Request> + Clone + Send + Sync + 'static,
        <L::Service as tower_service::Service<axum::extract::Request>>::Response:
            axum::response::IntoResponse + 'static,
        <L::Service as tower_service::Service<axum::extract::Request>>::Error:
            Into<std::convert::Infallible> + 'static,
        <L::Service as tower_service::Service<axum::extract::Request>>::Future: Send + 'static,
    {
        self.layers
            .push(Box::new(move |router: axum::Router| router.layer(layer)));
        self
    }
}

// Re-export tower_layer and tower_service for the layer method
pub use tower_layer;
pub use tower_service;

/// Runtime validation — private re-export of `garde` used by the
/// `#[derive(Schema)]` codegen.  Users never reference this module
/// directly; it exists so the macro-emitted impl bodies stay inside the
/// `vespera` namespace and so we retain the freedom to swap the
/// validator backend later without touching user code.
#[cfg(feature = "validation")]
#[doc(hidden)]
pub mod __validation;

/// Write one diagnostic line to stderr, or drop it when stderr cannot be
/// written (a supervisor closed its read end).  Not `eprintln!`, which panics
/// then: that would end a cron job's schedule, or poison a validation regex,
/// over a message.
#[cfg(all(
    not(feature = "tracing"),
    any(feature = "cron", feature = "mcp-events", feature = "validation")
))]
fn warn(message: &str) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr(), "vespera: {message}");
}

/// Unit-test subscriber for the `tracing` diagnostics (tracing builds only).
#[cfg(all(test, feature = "tracing"))]
mod tracing_probe;
/// [`Validated<T>`] extractor — wraps any axum extractor and runs
/// `garde::Validate` on the inner payload before the handler is called.
/// Failure produces `422 Unprocessable Entity` with a JSON error envelope.
#[cfg(feature = "validation")]
mod validated;
#[cfg(feature = "validation")]
#[cfg_attr(docsrs, doc(cfg(feature = "validation")))]
pub use validated::{
    ValidatePayload, ValidatePayloadWith, Validated, ValidatedWith, ValidationContext,
};

/// In-process dispatch — drive an axum Router without a TCP socket.
#[cfg(feature = "inprocess")]
#[cfg_attr(docsrs, doc(cfg(feature = "inprocess")))]
pub use vespera_inprocess as inprocess;

#[cfg(feature = "mcp")]
mod mcp;
#[cfg(feature = "mcp-events")]
#[cfg_attr(docsrs, doc(cfg(feature = "mcp-events")))]
pub use mcp::events as mcp_events;
#[cfg(feature = "mcp")]
#[cfg_attr(docsrs, doc(cfg(feature = "mcp")))]
pub use mcp::{McpConfig, mcp};
#[cfg(feature = "mcp-events")]
#[cfg_attr(docsrs, doc(cfg(feature = "mcp-events")))]
pub use vespera_macro::mcp_events;

/// One-liner `Router::serve(addr)` extension — see [`serve::Serve`].
pub mod serve;
pub use serve::Serve;

/// JNI bridge — call Rust axum apps from Java.
#[cfg(feature = "jni")]
#[cfg_attr(docsrs, doc(cfg(feature = "jni")))]
pub use vespera_jni as jni;

/// Generate the `JNI_OnLoad` export that registers your app
/// (single-app, default).
///
/// ```ignore
/// vespera::jni_app!(create_app);
/// ```
#[cfg(feature = "jni")]
#[cfg_attr(docsrs, doc(cfg(feature = "jni")))]
#[macro_export]
macro_rules! jni_app {
    ($factory:expr) => {
        $crate::jni::jni_app!($factory);
    };
}

/// Generate the `JNI_OnLoad` export that registers **multiple named
/// apps** for multi-app routing.  See [`vespera_jni::jni_apps!`] for
/// details.  Header-less requests go to the `"_default"` entry (without
/// one they answer `404`).
///
/// ```ignore
/// vespera::jni_apps! {
///     "_default" => create_app,
///     "admin"    => admin_app,
///     "public"   => public_app,
/// }
/// ```
#[cfg(feature = "jni")]
#[cfg_attr(docsrs, doc(cfg(feature = "jni")))]
#[macro_export]
macro_rules! jni_apps {
    ( $( $name:literal => $factory:expr ),+ $(,)? ) => {
        $crate::jni::jni_apps! {
            $( $name => $factory ),+
        }
    };
}

/// Export the C ABI's `vespera_init` registering your app as the default
/// app (feature `ffi`) — embed the app in a C/C++, Go, Python, .NET or Node
/// host.  The other C symbols (`vespera_dispatch`, `vespera_free`, …) are
/// exported by [`inprocess::ffi`]; the header is `vespera_inprocess`'s
/// `include/vespera.h` ([`inprocess::ffi::HEADER`]).
///
/// ```ignore
/// vespera::ffi_app!(create_app);
/// ```
#[cfg(feature = "ffi")]
#[cfg_attr(docsrs, doc(cfg(feature = "ffi")))]
#[macro_export]
macro_rules! ffi_app {
    ($factory:expr) => {
        $crate::inprocess::ffi_app!($factory);
    };
}

/// Export the C ABI's `vespera_init` registering **multiple named apps**
/// (feature `ffi`; the C twin of `jni_apps!`).  The wire header's `"app"`
/// field selects one per request.
///
/// ```ignore
/// vespera::ffi_apps! {
///     "_default" => create_app,
///     "admin"    => admin_app,
/// }
/// ```
#[cfg(feature = "ffi")]
#[cfg_attr(docsrs, doc(cfg(feature = "ffi")))]
#[macro_export]
macro_rules! ffi_apps {
    ( $( $name:literal => $factory:expr ),+ $(,)? ) => {
        $crate::inprocess::ffi_apps! {
            $( $name => $factory ),+
        }
    };
}
