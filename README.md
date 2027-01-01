# Vespera

**FastAPI-like developer experience for Rust.** Zero-config OpenAPI 3.1 generation for Axum.

[![Crates.io](https://img.shields.io/crates/v/vespera.svg)](https://crates.io/crates/vespera)
[![Documentation](https://docs.rs/vespera/badge.svg)](https://docs.rs/vespera)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/dev-five-git/vespera/blob/main/LICENSE)
[![CI](https://img.shields.io/github/actions/workflow/status/dev-five-git/vespera/CI.yml?branch=main&label=CI)](https://github.com/dev-five-git/vespera/actions)
[![Codecov](https://img.shields.io/codecov/c/github/dev-five-git/vespera)](https://codecov.io/gh/dev-five-git/vespera)

```rust
// That's it. Swagger UI at /docs, OpenAPI at openapi.json
let app = vespera!(openapi = "openapi.json", docs_url = "/docs");
```

## Why Vespera?

| Feature | Vespera | Manual Approach |
|---------|---------|-----------------|
| Route registration | Automatic (file-based) | Manual `Router::new().route(...)` |
| OpenAPI spec | Generated at compile time | Hand-written or runtime generation |
| Schema extraction | From Rust types (`#[derive(Schema)]`) | Manual JSON Schema |
| **Request validation** | **`Validated<T>` extractor → auto `422`** | Manual checks in every handler |
| **Server startup** | **`.serve("0.0.0.0:3000")` one-liner** | `TcpListener::bind` + `axum::serve` |
| **MCP server for AI clients** | **`mcp` flag on a route** (feature `mcp`) | A second server to write and keep in step |
| Swagger UI | Built-in | Separate setup |
| Type safety | Compile-time verified | Runtime errors |

## Quick Start

### 1. Add Dependencies

```toml
[dependencies]
vespera = "0.11"
tokio = { version = "1", features = ["full"] }
serde = { version = "1", features = ["derive"] }
```

> Vespera re-exports axum as `vespera::axum`, so you do not need a direct
> `axum` dependency (the re-export keeps the version in sync).

> **MSRV:** Rust 1.88 (edition 2024), checked in CI.

### 2. Create Route Handler

```
src/
├── main.rs
└── routes/
    ├── mod.rs
    └── users.rs
```

**`src/routes/mod.rs`**:
```rust
pub mod users;
```

**`src/routes/users.rs`**:
```rust
use serde::{Deserialize, Serialize};
use vespera::Schema;
use vespera::axum::{Json, extract::Path};

#[derive(Serialize, Deserialize, Schema)]
pub struct User {
    pub id: u32,
    pub name: String,
}

/// Get user by ID
#[vespera::route(get, path = "/{id}", tags = ["users"])]
pub async fn get_user(Path(id): Path<u32>) -> Json<User> {
    Json(User { id, name: "Alice".into() })
}

/// Create a new user
#[vespera::route(post, tags = ["users"])]
pub async fn create_user(Json(user): Json<User>) -> Json<User> {
    Json(user)
}
```

### 3. Setup Main

**`src/main.rs`**:
```rust
mod routes;

use vespera::{Serve, vespera};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    println!("Swagger UI: http://localhost:3000/docs");
    vespera!(
        openapi = "openapi.json",
        title = "My API",
        docs_url = "/docs"
    )
    .serve("0.0.0.0:3000")
    .await
}
```

> `.serve(addr)` is a vespera-provided extension trait on `axum::Router` — it
> replaces the usual `TcpListener::bind` + `axum::serve(...)` dance with a
> single chained call. `addr` accepts anything `tokio::net::ToSocketAddrs`
> takes (strings, tuples, `SocketAddr`). Handlers can extract
> `ConnectInfo<SocketAddr>`, and `.serve_with_graceful_shutdown(addr, signal)`
> stops accepting connections once `signal` resolves. To serve a listener you
> bound yourself (port `0` in tests — read `listener.local_addr()` first — or a
> socket tuned with `tokio::net::TcpSocket`), use `.serve_listener(listener)` /
> `.serve_listener_with_graceful_shutdown(listener, signal)`.

### 4. Run

```bash
cargo run
# Open http://localhost:3000/docs
```

---

## Core Concepts

### File-Based Routing

File structure maps to URL paths automatically:

```
src/routes/
├── mod.rs           → /
├── users.rs         → /users
├── posts.rs         → /posts
└── admin/
    ├── mod.rs       → /admin
    └── stats.rs     → /admin/stats
```

`snake_case` file and folder names become `kebab-case` URL segments
(`user_groups.rs` → `/user-groups`). An explicit `#[route(path = "...")]`
suffix is appended verbatim (not kebab-cased) to the file-derived base: in `users.rs`, `path = "/my_route"` serves `/users/my_route`, and only a root `mod.rs` (empty base) serves `/my_route`. axum
catch-all segments (`path = "/files/{*rest}"`) are documented as
`/files/{rest}` with a `rest` path parameter. The axum 0.7 notation is
accepted and normalized at compile time (`:id` → `{id}`, `*rest` →
`{*rest}`, styles may be mixed); a malformed path (unbalanced braces, empty
`{}` / `:`, a duplicate parameter, a catch-all before the last segment, text
after a parameter in its segment such as `{name}.png`, which axum's router
cannot match) is a compile error on the path literal. A static prefix is fine
(`/report-{year}` documents `year`); escaped literal braces `{{` / `}}` are not
parameters and are documented percent-encoded (`%7B` / `%7D`). axum matches the
path of a request as it was sent, and browsers percent-encode a brace, a space
or a character outside ASCII first, so a route with one is served under both
spellings (`path = "/한글"` also as `/%ED%95%9C%EA%B8%80`).

A route file is normally a module of the route folder (`mod users;` in
`routes/mod.rs`). One that a `#[path]` declaration outside the folder loads
(`#[path = "routes/admin.rs"] mod admin;` in `src/lib.rs`) keeps its URL, by
its place in the folder, and is called through the module that declares it
(`crate::admin`).

A route, or a route module, behind `#[cfg(feature = "..")]` is documented and
served when that feature is enabled for the build, and left out of both when
it is not: the macro reads the feature set the compiler was given, so it does
not matter whether the module is declared before or after `vespera!`. A gate
the macro cannot evaluate (`unix`, `target_os = ".."`, a custom `--cfg`) is
left to the compiler: the route is served when it is compiled in, and the
OpenAPI document leaves it out. `#[cfg(test)]` / `#[cfg(not(test))]` routes
follow the rules under [Multiple OpenAPI Files](#multiple-openapi-files) instead,
and so does a gate that mixes `test` with features: with `mock` off,
`any(test, feature = "mock")` is a test-only gate, and
`not(any(test, feature = "mock"))` one whose route `cargo build` and
`cargo test` both document.

### Route Handlers

Handlers must be `pub async fn` with the `#[vespera::route]` attribute:

```rust
// GET /users (default method)
#[vespera::route]
pub async fn list_users() -> Json<Vec<User>> { ... }

// POST /users
#[vespera::route(post)]
pub async fn create_user(Json(user): Json<User>) -> Json<User> { ... }

// GET /users/{id}
#[vespera::route(get, path = "/{id}")]
pub async fn get_user(Path(id): Path<u32>) -> Json<User> { ... }

// Full options
#[vespera::route(
    put,
    path = "/{id}",
    tags = ["users"],
    operation_id = "updateUser",
    summary = "Update a user",
    description = "Update user",
    deprecated
)]
pub async fn update_user(...) -> ... { ... }

// Override or require auth for one operation in OpenAPI
#[vespera::route(get, path = "/me", tags = ["users"], security = ["bearerAuth"])]
pub async fn current_user(...) -> ... { ... }

// Declare headers consumed by custom extractors so they appear in OpenAPI.
// Authentication belongs in `security = [...]` (OpenAPI tools ignore an
// `Authorization` header parameter), so this example uses a custom header.
#[vespera::route(
    get,
    security = ["bearerAuth"],
    headers = [
        { name = "X-Api-Key", required = true, description = "Tenant API key" },
        { name = "X-Trace-Id" }
    ]
)]
pub async fn custom_auth_user(...) -> ... { ... }

// Operation-level examples attach to requestBody / 200 response media types
#[vespera::route(
    post,
    request_example = r#"{"name":"Alice"}"#,
    response_example = r#"{"id":1,"name":"Alice"}"#
)]
pub async fn create_user(...) -> ... { ... }
```

### Schema Derivation

Derive `Schema` on types used in request/response bodies:

```rust
#[derive(Serialize, Deserialize, vespera::Schema)]
#[serde(rename_all = "camelCase")]  // Serde attributes are respected
pub struct CreateUserRequest {
    pub user_name: String,          // → "userName" in OpenAPI
    pub email: String,
    #[serde(default)]
    pub bio: Option<String>,        // Optional field
}
```

When serde reads a type differently than it writes it — `#[serde(default)]`,
one-sided `skip_deserializing` / `skip_serializing`, or
`rename(deserialize = "..")` — request bodies reference a separate
`{Name}Input` component (defaulted fields optional, `skip_deserializing`
fields absent, deserialize names), FastAPI-style, while responses keep
`{Name}`. Types whose two views are identical get no extra component, and a
type that is only read (no response reaches it) keeps its own name: `{Name}`
is then its request view and no `{Name}Input` is emitted.
`#[schema(name = "X")]` yields `XInput`; if that name is already taken the
first free `XInput2`, `XInput3`, … is used.

#### Custom serde conversions (`#[schema(value_type = T)]`)

serde attributes that hand a value to your own code change its wire shape,
so vespera never documents the declared Rust type for them:

```rust
#[derive(Serialize, Deserialize, vespera::Schema)]
pub struct Event {
    /// `ts_seconds` writes an integer, not a date-time string.
    #[serde(with = "vespera::chrono::serde::ts_seconds")]
    #[schema(value_type = i64)]
    pub created_at: DateTime<Utc>,
    // A codec on a non-string type needs value_type: without the
    // `#[schema(value_type = String)]` line below, this field is a compile error.
    #[serde(with = "my_hex")]
    #[schema(value_type = String)]
    pub checksum: Vec<u8>,
}

#[derive(Clone, Serialize, Deserialize, vespera::Schema)]
#[serde(into = "String", try_from = "String")] // documented as `string`
pub struct Rgb { pub r: u8, pub g: u8, pub b: u8 }
```

| Attribute | Documented as |
|---|---|
| field `#[schema(value_type = T)]` | `T`'s schema (constraints such as `minimum` still apply) |
| field `#[serde(with / serialize_with / deserialize_with)]` on a well-known codec module (table below) | the shape the codec writes / reads: `chrono::serde::ts_seconds` → `integer`, `time::serde::rfc3339` → `string` (`date-time`), … |
| field with a codec on a string type (`String`, `&str`, `Cow<str>`, `Box<str>`, `Arc<str>`, or an `Option` of one), no table match | `string` (`null` allowed for `Option`), assuming the codec keeps the value a string (trimming, lower-casing, empty as `None`) |
| field with any other codec, no `value_type` | **compile error** on the serde attribute: its wire shape is unknown; add `#[schema(value_type = ..)]` (e.g. `String`, or `serde_json::Value` for any JSON) |
| field `#[schema(any)]` | `{}` (any JSON value), no error |
| container `#[serde(into = "T")]` | responses use `T`; requests keep the fields (`{Name}Input`) |
| container `#[serde(from = "T")]` / `try_from` | requests use `T` (`{Name}Input`); responses keep the fields |
| container `#[schema(value_type = T)]` | `T` in both directions (wins over `into` / `from`) |

A codec applies only on the side it names: `with` affects both views,
`serialize_with` only responses, `deserialize_with` only requests. The other
view documents the field's Rust type as usual. An `Option` read by a custom
deserializer is `required` in requests, as in serde.

Well-known codec modules (matched on the full path; `_option` variants also
accept `null`; `serialize_with` / `deserialize_with` paths are matched on the
module, the final fn segment removed):

| Codec | Documented as |
|---|---|
| `chrono::serde::ts_seconds`, `ts_milliseconds`, `ts_microseconds`, `ts_nanoseconds` (and `*_option`) | `integer` (`int64`) / `integer` or `null` |
| `time::serde::rfc3339` (and `::option`) | `string`, `format: date-time` / `null` |
| `time::serde::iso8601` (and `::option`) | `string` (no `format`: its six-digit signed year is not RFC 3339) / `string` or `null` |
| `time::serde::timestamp` (and `::option`) | `integer` / `integer` or `null` |
| `humantime_serde` (and `humantime_serde::option`) | `string` / `string` or `null` |
| `serde_with::rust::display_fromstr` | `string` |
| `serde_bytes` | array of integers `0..=255` (what `serde_json` writes) |

The table matches from the first segment naming a table crate, so a re-export
prefix is skipped: `vespera::chrono::serde::ts_seconds` matches like
`chrono::serde::ts_seconds`. A bare single-segment name such as `serde_bytes` or
`humantime_serde` in `#[serde(with = "...")]` is trusted as the external crate: a
crate-local module with the same bare name gets the table's shape too. Spell a
local module with a path (`crate::codecs::serde_bytes`), or document the field
with `#[schema(value_type = ..)]`. A path that does not end in a table entry needs
`value_type`.

The derive's `Schema` assertion checks `T` instead of the field type, and
skips a field whose type is never documented (`with` without `value_type`).
SeaORM's `Json` / `JsonValue` columns are aliases of `serde_json::Value` and
are documented as `{}` (any JSON value, not just objects); a `Json<T>` with a
type argument is axum's wrapper, not a JSON value.

### Request Validation (`Validated<T>` → `422`)

`Validated<T>` wraps any axum extractor (`Json`, `Form`, `Query`, `Path`) and
runs the inner type's `garde::Validate` impl **before** the handler is
called. Validation failures are converted to **`422 Unprocessable Entity`**
with a canonical JSON envelope — no manual error mapping per handler.

The recommended way to declare constraints is `#[schema(...)]` on a
`#[derive(Schema)]` type. The derive generates the validator itself (no
`garde` dependency in your `Cargo.toml`), and the same constraints appear in
the generated OpenAPI schema (`minLength`, `pattern`, `format`, `minimum`, …):

```rust
use serde::Deserialize;
use vespera::{Schema, Validated, axum::Json};

#[derive(Deserialize, Schema)]
pub struct CreateUser {
    #[schema(min_length = 3, max_length = 32, pattern = "^[a-z0-9_]+$")]
    pub username: String,
    #[schema(format = "email")]
    pub email: String,
    #[schema(minimum = 18, maximum = 120)]
    pub age: u8,
}

#[vespera::route(post, tags = ["users"])]
pub async fn create_user(
    Validated(Json(req)): Validated<Json<CreateUser>>,
) -> Json<&'static str> {
    // `req` has already passed validation.
    Json("ok")
}
```

| `#[schema(...)]` key | OpenAPI | Runtime check |
|---|---|---|
| `min_length` / `max_length` | `minLength` / `maxLength` | yes |
| `pattern = "..."` | `pattern` (regex compiled at compile time by the validator's own builder: an invalid pattern, or one too large to compile such as `^\p{L}{5000}$`, is a compile error; `\d` `\w` `\s` `\b` match as in ECMA-262 — ASCII digits / word characters — which is what the published `pattern` means, while `\p{..}` and `(?i)` stay Unicode) | yes |
| `format = "email"` / `"url"` / `"uri"` / `"ipv4"` / `"ipv6"` / `"ip"` | `format` | yes |
| `minimum` / `maximum` | `minimum` / `maximum` | yes (inclusive) |
| `min_items` / `max_items` | `minItems` / `maxItems` | yes |
| `dive` | — | validates a nested `Schema` field |
| `exclusive_minimum` / `exclusive_maximum` / `multiple_of` / `unique_items` / `format = "uuid"` | emitted | no (annotation only) |
| `value_type = T` | `T`'s schema (see [Custom serde conversions](#custom-serde-conversions-schemavalue_type--t)) | no |

**Alternative — `garde` directly.** If you need garde rules that
`#[schema(...)]` does not cover (custom validators, contexts), derive
`garde::Validate` yourself. This requires your own dependency on
**garde 0.23** (the version `Validated` is built against):

```toml
[dependencies]
garde = { version = "0.23", features = ["derive", "email"] }
```

```rust
use garde::Validate;

#[derive(serde::Deserialize, vespera::Schema, Validate)]
pub struct CreateUser {
    #[garde(length(min = 3, max = 32))]
    pub username: String,
    #[garde(email)]
    pub email: String,
}
```

Use one approach per type: runtime `#[schema(...)]` constraints *and*
`#[derive(garde::Validate)]` on the same struct both implement
`garde::Validate` and fail to compile (`E0119`).

`#[derive(Schema)]` documents every `#[garde(...)]` rule that has a
deterministic JSON Schema equivalent, so the spec documents these constraints
(object properties and `Query<T>` / `Path<T>` struct parameters alike):

| `#[garde(...)]` rule | OpenAPI |
|---|---|
| `length(chars, min, max)` on a string | `minLength` / `maxLength` |
| `length(min, max)` on a string in the default `simple` (byte) mode, or `bytes` / `graphemes` / `utf16` | only `min = 1` → `minLength: 1` (JSON Schema counts code points; other bounds are skipped) |
| `length(min, max)` on a `Vec` / set / map | `minItems` / `maxItems`, `minProperties` / `maxProperties` |
| `range(min, max)` / `range(equal)` (numeric literals) | `minimum` / `maximum` |
| `email` / `url` / `ipv4` / `ipv6` / `ip` | `format: email` / `uri` / `ipv4` / `ipv6` / `anyOf` of both |
| `pattern("...")` / `prefix("x")` / `suffix("x")` / `contains("x")` / `ascii` | `pattern` (literals escaped; extra patterns as `allOf`) |
| `inner(...)` on `Vec<T>` / `[T; N]` (on `Option<T>`: the value) | the rules on `items` |
| `required` on `Option<T>` | `required` and never `null` in request bodies and parameters; a response may still hold `null` |

`format` values are annotations under OpenAPI 3.1, so a schema validator does
not enforce them; the `422` still runs the garde check.

Rules on an `Option<T>` field constrain the non-null value. A keyword the
field's `#[schema(...)]` sets wins over the derived one, and type-implied bounds
(`u32` → `minimum: 0`) are only tightened. Not documented (no exact
equivalent): `alphanumeric` (Unicode), `credit_card`, `phone_number`, `matches`,
`custom`, `dive`, `if`, non-literal arguments (consts, static regexes), and
byte / grapheme / UTF-16 length bounds above 1. Prefer `length(chars, ...)` when
the bound should appear in the spec.

**Failure response (`HTTP/1.1 422 Unprocessable Entity`):**

```json
{
  "errors": [
    { "path": "username", "message": "length is lower than 3" },
    { "path": "email",    "message": "not a valid email" }
  ]
}
```

Works with every common extractor — same `422` envelope on the wire:

| Extractor | Validates |
|---|---|
| `Validated<Json<T>>` | JSON body |
| `Validated<Form<T>>` | URL-encoded form body |
| `Validated<Query<T>>` | URL query parameters |
| `Validated<Path<T>>` | Path parameters |

Every route with a `Validated<...>` / `ValidatedWith<...>` argument documents the
`422` response in the OpenAPI spec, wherever the argument sits in the signature
(e.g. after a plain `Path<T>`).

`T` must implement `garde::Validate`. `#[derive(Schema)]` generates that impl
only for a struct with named fields and at least one runtime `#[schema(...)]`
rule. A rule-less struct or an enum inside `Validated` is a compile error at the
argument (`` `T` cannot be validated by `Validated` / `ValidatedWith` ``): add a
rule, derive `garde::Validate` yourself, or take the plain extractor.

Input that is well-formed but does not deserialize into `T` — a wrong JSON
type, a missing field, an unparsable query/form/path value — is reported
through the **same `422` envelope**, with `path` pointing at the offending
field (e.g. `"age"`, `"tags[1]"`). Malformed JSON syntax (`400`), a missing
or unsupported `Content-Type` (`415`) and body-limit errors keep axum's
default rejection.

**Non-finite floats:** `Query` / `Form` / `Path` (and multipart text fields)
parse `f32` / `f64` with `str::parse`, which accepts `NaN`, `inf` and
`-infinity` (JSON bodies cannot carry them). Only a float field with a
`#[schema(minimum = ..)]` / `#[schema(maximum = ..)]` bound rejects a
non-finite value (`"not a finite number"`, `422`); an unbounded float field
hands `NaN` / `±inf` to the handler. Give the field a bound, or reject it with
`#[garde(custom(..))]` (an error unless `value.is_finite()`).

#### Context-aware validation (`ValidatedWith<C, T>`)

`ValidatedWith<C, T>` works like `Validated<T>`, but validates with a context
`C` borrowed from the router state. Use it for garde rules declared with
`#[garde(context(C))]`. The state provides the context through
`vespera::ValidationContext<C>`: state that *is* `C` gets this for free,
and app state can expose a field without cloning it per request:

```rust
use std::sync::Arc;
use vespera::{Schema, ValidatedWith, ValidationContext, axum::Json};

pub struct TagPolicy { pub required_prefix: String }
pub struct AppState { pub tag_policy: TagPolicy }

impl ValidationContext<TagPolicy> for Arc<AppState> {
    fn validation_context(&self) -> &TagPolicy { &self.tag_policy }
}

#[derive(serde::Deserialize, Schema, garde::Validate)]
#[garde(context(TagPolicy as policy))]
pub struct TaggedPost {
    #[garde(custom(|tags: &Vec<String>, policy: &TagPolicy| {
        if tags.iter().all(|t| t.starts_with(&policy.required_prefix)) { Ok(()) }
        else { Err(garde::Error::new("bad tag prefix")) }
    }))]
    pub tags: Vec<String>,
}

#[vespera::route(post)]
pub async fn create_post(post: ValidatedWith<TagPolicy, Json<TaggedPost>>) -> &'static str {
    let Json(_post) = post.into_inner();
    "ok"
}
```

`ValidatedWith` wraps the same extractors as `Validated` and answers the same
`422` envelope. The spec documents the wrapped body or query parameters plus the
`422` response. The context never appears in the spec. Keep `#[schema(...)]` rules off a type that
derives `garde::Validate` itself (`E0119`).

Under JNI, the same `422` body is **hoisted** into the binary wire header as
`"validation_errors": [...]` — Java decoders consume validation errors
without parsing the body. See [`crates/vespera/tests/jni_validation.rs`](https://github.com/dev-five-git/vespera/blob/main/crates/vespera/tests/jni_validation.rs).

### Security Schemes

Declare OpenAPI security schemes in `vespera!`, then attach requirements to
routes with `security = [...]`. Each route entry becomes an OpenAPI security
requirement object (with scopes for `("oauth2", ["read:users"])`, see below);
use `security = []` on a route to emit an explicit unauthenticated operation.

```rust
let app = vespera!(
    openapi = "openapi.json",
    docs_url = "/docs",
    security_schemes = [
        { name = "bearerAuth", type = "http", scheme = "bearer", bearer_format = "JWT" },
        { name = "apiKey", type = "apiKey", in = "header", header_name = "X-API-Key" },
        { name = "basicAuth", type = "http", scheme = "basic" }
    ],
    security = ["bearerAuth"] // optional document-level default
);

#[vespera::route(get, path = "/me", security = ["bearerAuth"])]
pub async fn current_user(...) -> ... { ... }

#[vespera::route(get, path = "/health", security = [])]
pub async fn health() -> &'static str { "ok" }
```

Supported `type` values match OpenAPI's camelCase wire names: `"apiKey"`,
`"http"`, `"mutualTLS"`, `"oauth2"`, and `"openIdConnect"`. The DSL uses
`header_name` for the OpenAPI api-key `name` field so it does not conflict with
the security scheme entry name.

#### OAuth2 / OpenID Connect scopes

An `oauth2` scheme declares its `flows` (`implicit`, `password`,
`client_credentials`, `authorization_code`) with the URLs OpenAPI requires for
each flow and a `scopes` map; an `openIdConnect` scheme takes its discovery
URL. Requirements name scopes as a `("scheme", ["scope", ...])` tuple:

```rust
let app = vespera!(
    openapi = "openapi.json",
    security_schemes = [
        {
            name = "oauth2",
            type = "oauth2",
            flows = {
                authorization_code = {
                    authorization_url = "https://auth.example.com/authorize",
                    token_url = "https://auth.example.com/token",
                    refresh_url = "https://auth.example.com/refresh", // optional
                    scopes = { "read:users" = "Read users", "write:users" = "Modify users" },
                },
                client_credentials = {
                    token_url = "https://auth.example.com/token",
                    scopes = { "read:users" = "Read users" },
                },
            },
        },
        {
            name = "oidc",
            type = "openIdConnect",
            open_id_connect_url = "https://auth.example.com/.well-known/openid-configuration"
        },
        { name = "apiKey", type = "apiKey", in = "header", header_name = "X-API-Key" },
        { name = "bearerAuth", type = "http", scheme = "bearer", bearer_format = "JWT" }
    ],
    security = [("oauth2", ["read:users"])] // document-level default
);

// Alternatives (OR): an oauth2 token with `read:users`, or an OIDC login.
#[vespera::route(get, path = "/users", security = [("oauth2", ["read:users"]), ("oidc", ["openid"])])]
pub async fn list_users() -> ... { ... }

// AND group: an API key *and* an oauth2 token with `write:users`.
#[vespera::route(post, path = "/users", security = [["apiKey", ("oauth2", ["write:users"])]])]
pub async fn create_user() -> ... { ... }

// `[]` as an alternative makes authentication optional (`{}` in OpenAPI).
#[vespera::route(get, path = "/feed", security = ["bearerAuth", []])]
pub async fn feed() -> ... { ... }
```

```json
"security": [{ "oauth2": ["read:users"] }, { "oidc": ["openid"] }]
```

Checked at compile time: an `oauth2` scheme without `flows`, a flow missing
`authorization_url` / `token_url`, `flows` on a non-`oauth2` scheme, and a
requirement asking an `oauth2` scheme for a scope that none of its flows
declares are all compile errors. (OpenID Connect scopes live in the discovery
document and other scheme types take free-form role names, so those are not
checked.)

The scopes only *document* the requirement. When the host forwards the granted
scopes as `vespera::inprocess::Principal` authorities (feature `inprocess`),
`principal.require_scopes(&["read:users"])?` enforces them (an authority
`read:users` or Spring Security's `SCOPE_read:users` both count), answering `403`
with `WWW-Authenticate: Bearer error="insufficient_scope", scope="..."`.

### Supported Extractors

| Extractor | OpenAPI Mapping |
|-----------|-----------------|
| `Path<T>` | Path parameters |
| `Query<T>` | Query parameters |
| `Json<T>` | Request body (application/json) |
| `Form<T>` | Request body (application/x-www-form-urlencoded); on `GET` / `HEAD` query parameters (axum reads the query string there) |
| `TypedMultipart<T>` | Request body (multipart/form-data) — typed with schema |
| `Multipart` | Request body (multipart/form-data) — untyped, generic object |
| `TypedHeader<T>` | Header parameter named after `T` (never the argument binding): the wire name for known `headers::*` types (`UserAgent` → `User-Agent`), otherwise `T` in kebab-case (`XRequestId` → `x-request-id`); `Authorization` / `Accept` / `Content-Type` are omitted (OpenAPI forbids them as header parameters) |
| `Result<E, Rejection>` | Same as `E` (still required) — the handler receives the rejection |
| `WebSocketUpgrade` | No parameter: the response is `101` instead of `200` ([WebSockets](#websockets), feature `ws`) |
| `State<T>` | Ignored (internal) |

### Multipart Form Data

#### Typed Multipart (Recommended)

Upload files using vespera's built-in `TypedMultipart` extractor (the
`multipart` cargo feature — **on by default**; with `default-features = false`
add `features = ["multipart"]`, otherwise `#[derive(Multipart)]` is a compile
error naming the feature):

```rust
use vespera::multipart::{FieldData, TypedMultipart};
use vespera::{Multipart, Schema};
use vespera::tempfile::NamedTempFile;

#[derive(Multipart, Schema)]
pub struct CreateUploadRequest {
    pub name: String,
    #[form_data(limit = "10MiB")]
    pub file: Option<FieldData<NamedTempFile>>,
}

#[vespera::route(post, tags = ["uploads"])]
pub async fn create_upload(
    TypedMultipart(req): TypedMultipart<CreateUploadRequest>,
) -> Json<UploadResponse> { ... }
```

Vespera automatically generates `multipart/form-data` content type in OpenAPI, and maps `FieldData<NamedTempFile>` to `{ "type": "string", "format": "binary" }`.

#### Raw Multipart (Untyped)

For dynamic multipart handling where the fields aren't known at compile time, use axum's built-in `Multipart` extractor:

```rust
use vespera::axum::extract::{Multipart, multipart::MultipartError};

#[vespera::route(post, tags = ["uploads"], error_status = [400, 413])]
pub async fn upload(mut multipart: Multipart) -> Result<Json<UploadResponse>, (StatusCode, String)> {
    // A malformed or oversized body is the client's error: answer it, do not panic
    let reject = |e: MultipartError| (e.status(), e.body_text());
    while let Some(field) = multipart.next_field().await.map_err(reject)? {
        let name = field.name().unwrap_or("unknown").to_string();
        let data = field.bytes().await.map_err(reject)?;
        // Process each field dynamically...
    }
    Ok(Json(UploadResponse { success: true }))
}
```

This generates a `multipart/form-data` request body with a generic `{ "type": "object" }` schema in OpenAPI, since the fields are not statically known.

### Error Handling

```rust
#[derive(Serialize, Schema)]
pub struct NotFoundError {
    pub message: String,
}

#[vespera::route(get, path = "/{id}", responses = [(404, NotFoundError)])]
pub async fn get_user(Path(id): Path<u32>) -> Result<Json<User>, (StatusCode, Json<NotFoundError>)> {
    if id == 0 {
        return Err((StatusCode::NOT_FOUND, Json(NotFoundError { message: "Not found".into() })));
    }
    Ok(Json(User { id, name: "Alice".into() }))
}
```

Use `responses = [(status, Type)]` to document typed error bodies. `Type` may be
a bare type name or a path such as `crate::errors::NotFoundError`; the path is
resolved like any other type reference, so a `#[schema(name = "...")]` rename is
honoured and a module qualifier picks between same-named types. When two
documented types share a Rust name (`a::Page`, and `b::Page` renamed with
`#[schema(name = "RowPage")]`, or both renamed), a bare
`Page` means the one the module writing it imports, in a handler signature, a
`responses` entry and a struct field alike. A documented type imported under
another name (`use crate::models::User as UserModel;`) is documented as that
type wherever the new name is written; the rename must be written in a route
file or in a file that declares a documented type (a rename made only in some
other module and imported from there is documented as any value, `{}`). So is a
type nothing documents (another crate's, or one without `#[derive(Schema)]`)
that goes by the name of a documented one: `shared::Page` is not `models::Page`,
unless it comes in through a glob import, which does not tell. An axum
extractor or a standard type imported under another name (`use
axum::extract::Path as AxumPath;`) is documented as what it is. A bare name that two renamed types
share is a compile error where the imports do not tell which one it means (an
import a macro writes): write the module-qualified path. A JSON `$ref` to that schema is emitted
under that status; a type defined elsewhere (a merged child app) is referenced by
its last path segment. `error_status = [400, 404]` remains available for schema-less extra
error statuses; when both are present, a typed `responses` entry wins for the
same status code.

#### Explicit error responses are authoritative (no auto-`400`)

By default a handler returning `Result<_, E>` (or `Result<_, (StatusCode, E)>`)
infers a single `400` error response, because the macro cannot read the runtime
`StatusCode`. **As soon as you declare any explicit error response** — via
`responses = [(code, Type)]` and/or `error_status = [code, ...]` — that explicit
set becomes authoritative and the inferred `400` is dropped (the success
response is untouched), *unless* `400` is itself among the declared codes:

```rust
// Handler returns (StatusCode::INTERNAL_SERVER_ERROR, Json<ErrorResponse>).
// Declaring responses = [(500, ...)] yields exactly { 200, 500 } — no spurious 400.
#[vespera::route(responses = [(500, ErrorResponse)])]
pub async fn fail() -> Result<&'static str, (StatusCode, Json<ErrorResponse>)> { ... }
```

A plain `Result<_, E>` with **no** error annotations keeps the inferred `400`,
so existing routes are unaffected.

#### Non-`200` success status (`status = <u16>`)

Use `status = <u16>` to override the inferred `200` success key with any `2xx`
code (a non-`2xx` value is a compile error). No-body statuses (`204`, `205`)
emit a success response with no `content`:

```rust
// 204 success + 404 error (text/plain) — no 200, no 400.
#[vespera::route(delete, path = "/{id}", status = 204, error_status = [404])]
pub async fn delete_item(Path(id): Path<i64>) -> Result<StatusCode, (StatusCode, String)> { ... }
```

---

## `vespera!` Macro Reference

```rust
let app = vespera!(
    dir = "routes",                    // Route folder (default: "routes")
    openapi = "openapi.json",          // Output path, relative to the crate dir (written at compile time)
    title = "My API",                  // OpenAPI info.title
    version = "1.0.0",                 // OpenAPI info.version (default: CARGO_PKG_VERSION)
    description = "Pet store API",     // OpenAPI info.description (default: Cargo.toml description)
    summary = "Pets",                  // OpenAPI info.summary
    terms_of_service = "https://example.com/terms",  // info.termsOfService (http(s) URL)
    contact_name = "API Team",         // info.contact.name
    contact_url = "https://example.com/support",     // info.contact.url (http(s) URL)
    contact_email = "api@example.com", // info.contact.email
    license = "MIT OR Apache-2.0",     // info.license.identifier (SPDX); also the name
                                       //   unless license_name is set
    // license_name = "Proprietary", license_url = "https://example.com/license",
                                       //   non-SPDX license: name + url (excludes `license`)
    docs_url = "/docs",                // Swagger UI endpoint
    redoc_url = "/redoc",              // ReDoc endpoint
    spec_url = "/openapi.json",        // Raw OpenAPI JSON endpoint (application/json)
    servers = [                        // OpenAPI servers
        { url = "https://api.example.com", description = "Production" },
        { url = "http://localhost:3000", description = "Development" }
    ],
    security_schemes = [               // OpenAPI components.securitySchemes
        { name = "bearerAuth", type = "http", scheme = "bearer", bearer_format = "JWT" },
        { name = "apiKey", type = "apiKey", in = "header", header_name = "X-API-Key" }
    ],
    security = ["bearerAuth"],         // Optional document-level security
    tags = [                            // OpenAPI top-level tag descriptions
        { name = "users", description = "User operations" },
        { name = "admin", description = "Admin operations" }
    ],
    merge = [crate1::App1, crate2::App2]  // Merge child vespera apps
);
```

### API info

`description`, `summary`, `terms_of_service`, `contact_name`, `contact_url`,
`contact_email`, `license`, `license_name` and `license_url` fill the OpenAPI
3.1 `info` object. They have no environment-variable fallback.

- `license` is an SPDX expression and becomes `info.license.identifier` (and the
  `name`, unless `license_name` overrides it).
- A non-SPDX license uses `license_name` + `license_url`. OpenAPI 3.1 makes
  `identifier` and `url` mutually exclusive, so `license` together with
  `license_url`, or `license_url` without `license_name`, is a compile error.
- `terms_of_service`, `contact_url` and `license_url` must be `http(s)://` URLs
  and `contact_email` must look like an address (compile errors otherwise).
- Without `description`, `info.description` is the crate's `description` from
  `Cargo.toml`.

### Documentation endpoints

`docs_url`, `redoc_url` and `spec_url` are opt-in `GET` routes; each must start
with `/` and they must not share a path (both are compile errors).

- `docs_url` serves Swagger UI and `redoc_url` serves ReDoc. The pages load
  `swagger-ui-dist` / `redoc` from unpkg at **exact pinned versions with
  Subresource Integrity** (`integrity` + `crossorigin="anonymous"`), so a
  tampered CDN file is refused by the browser. The spec is embedded in the page
  and escaped for the `<script>` context, so `</script>` or `<!--` in a
  description or example cannot break the page. The renderers are public as
  `vespera::docs::{swagger_ui_html, redoc_html}` if you want to serve a page
  yourself (pinned versions: `vespera::docs::SWAGGER_UI_VERSION` /
  `REDOC_VERSION`).
- `spec_url` serves the generated OpenAPI document (including `merge`d apps)
  as `application/json` for client generators and API gateways. The docs pages
  keep embedding the spec rather than fetching `spec_url`, so they also work
  when the router is nested under a prefix.
- All three answer with a strong `ETag` (`If-None-Match` → `304`) and, when
  the request's `Accept-Encoding` prefers gzip (q-values honoured, `gzip;q=0`
  refuses it), with `Content-Encoding: gzip` and a tag of its own; every
  response carries `Vary: accept-encoding`. In an optimised build
  (`--release`, any `opt-level` but `0`) `vespera!` compresses the documents
  **at compile time** (deterministic gzip embedded next to the spec, so the
  binary compresses nothing at runtime; a 96 KB spec, such as
  `axum-example`'s, adds about 14 KB of read-only data). An unoptimised build
  does not spend its compile time on that, and with `merge = [...]` the spec is
  only known at runtime: there each document is compressed once, on its first
  gzip request, to the same bytes. A request without `Accept-Encoding` — such as the in-process JNI / C ABI
  dispatch, or springdoc's in-process spec fetch — gets the plain document.

## `#[vespera::route]` Macro Reference

| Parameter | Description |
|-----------|-------------|
| HTTP method | `get`, `post`, `put`, `patch`, `delete`, `head`, `options`, or `trace` (default: `get`) |
| `path` | Route suffix appended to the file-based path |
| `tags` | OpenAPI operation tags, e.g. `tags = ["users"]` |
| `operation_id` | OpenAPI operationId override, e.g. `operation_id = "getUser"`; defaults to the Rust function name |
| `summary` | OpenAPI operation summary, e.g. `summary = "Get a user"`; otherwise the first paragraph of the doc comment (none when `description` is given: the doc comment is then ignored) |
| `description` | OpenAPI operation description; otherwise the doc comment after its first paragraph (the whole doc comment when `summary` is given) |
| `status` | Success-response status override (must be `2xx`), e.g. `status = 204`; re-keys the inferred `200` response (no body for `204`/`205`) |
| `error_status` | Extra error status codes to include in OpenAPI responses; declaring any makes the explicit error set authoritative (see below) |
| `responses` | Typed error responses, e.g. `responses = [(404, NotFoundError), (400, crate::errors::BadRequestError)]`; declaring any makes the explicit error set authoritative (see below) |
| `security` | Per-operation security requirements, e.g. `security = ["bearerAuth"]` or with OAuth2 scopes `security = [("oauth2", ["read:users"])]` (an inner `[...]` is an AND group); `security = []` emits explicit no auth |
| `headers` | Header parameters consumed by custom extractors, e.g. `headers = [{ name = "X-Api-Key", required = true, description = "Tenant API key" }]`; `required` defaults to `false`. Document `Authorization` through `security = [...]` instead: OpenAPI tools ignore an `Authorization` header parameter |
| `request_example` | Operation-level request body example as a JSON string; invalid JSON is emitted as a JSON string value |
| `response_example` | Operation-level `200` response example as a JSON string; invalid JSON is emitted as a JSON string value |
| `deprecated` | Bare flag marking the OpenAPI operation as deprecated |
| `mcp` | The route is a tool of the app's [MCP server](#mcp-server) too, named after its `operation_id`, or as `mcp = "tool_name"` says (needs the `mcp` feature) |

Argument names are matched case-sensitively and must be lowercase
(`summary = "..."`; `Summary = "..."` is an unknown-argument error). Only HTTP
method names are case-insensitive (`GET` is accepted as `get`), and the
lowercase spelling is the documented one.

## `export_app!` Macro Reference

Export a vespera app for merging into other apps:

```rust
// Basic usage (scans "routes" folder by default)
vespera::export_app!(MyApp);

// Or a custom directory (one export per name and crate)
// vespera::export_app!(MyApp, dir = "api");
```

Generates a struct with:
- `MyApp::OPENAPI_SPEC: &'static str` - The OpenAPI JSON spec
- `MyApp::router() -> Router` - Function returning the Axum router

| Parameter | Description |
|-----------|-------------|
| `dir` | Route folder to scan (default `routes`, or `VESPERA_DIR`) |
| `prefix` | Static URL path the app is exported under (`prefix = "/api/v1"`); the app's components get a namespace derived from it |

`prefix` is a static path: no whitespace, query, fragment, `.` / `..` or empty
segments, and no `:`, `*`, `{` or `}`. The namespace drops a leading `/api`
and is PascalCase (`/api/media-library` -> `MediaLibrary`), so two apps merged
under different prefixes keep their same-named components apart. Merging two
apps whose same-named components differ is a compile error.

### Environment Variable Fallbacks

These parameters fall back to an environment variable when the macro does
not set them (the API-info, `security_schemes` / `security` and `merge`
parameters have no fallback):

| Parameter | Environment Variable |
|-----------|---------------------|
| `dir` | `VESPERA_DIR` |
| `openapi` | `VESPERA_OPENAPI` |
| `title` | `VESPERA_TITLE` |
| `version` | `VESPERA_VERSION` |
| `docs_url` | `VESPERA_DOCS_URL` |
| `redoc_url` | `VESPERA_REDOC_URL` |
| `spec_url` | `VESPERA_SPEC_URL` |
| `servers` | `VESPERA_SERVER_URL` + `VESPERA_SERVER_DESCRIPTION` |

**Priority**: Macro parameter > Environment variable > Default

An environment variable that is set but empty counts as unset (`VESPERA_DOCS_URL=` is the same as not setting it).

Without `servers` the document has no `servers` entry, so clients use the origin that serves it. `info.description` defaults to the crate's `description` from `Cargo.toml`.

---

## `schema_type!` Macro

Generate request/response types from existing structs. Perfect for creating API types from database models.

### Basic Usage

```rust
use vespera::schema_type;

// Pick specific fields only
schema_type!(CreateUserRequest from crate::models::user::Model, pick = ["name", "email"]);

// Omit specific fields  
schema_type!(UserResponse from crate::models::user::Model, omit = ["password_hash"]);

// Add new fields
schema_type!(UpdateUserRequest from crate::models::user::Model, pick = ["name"], add = [("id": i32)]);
```

### Same-File Model Reference

When the model is in the same file, you can use a simple name with `name` parameter:

```rust
// In src/models/user.rs
pub struct Model {
    pub id: i32,
    pub name: String,
    pub email: String,
}

// Simple `Model` path works when using `name` parameter
vespera::schema_type!(Schema from Model, name = "UserSchema");
```

The macro infers the module path from the file location, so relation types like `HasOne<super::user::Entity>` are resolved correctly.

### Cross-File References

Reference structs from other files using full module paths:

```rust
// In src/routes/users.rs - references src/models/user.rs
schema_type!(UserResponse from crate::models::user::Model, omit = ["password_hash"]);
```

### Auto-Generated `From` Impl

When `add` is NOT used and the new type has no relation fields, a `From` impl is automatically generated (every source field it copies must be readable from the call site):

```rust
schema_type!(UserResponse from crate::models::user::Model, omit = ["password_hash"]);

// Now you can do:
let model: Model = db.find_user(id).await?;
Json(model.into())  // Automatic conversion!
```

A type that keeps relation fields of a SeaORM model gets `async fn from_model(model, db: &DatabaseConnection) -> Result<Self, DbErr>` instead, which loads the related rows: `Schema::from_model(memo, &db).await?`.

### Partial Updates (PATCH)

Use `partial` to make fields optional for PATCH-style updates:

```rust
// All fields become Option<T>
schema_type!(UserPatch from User, partial);

// Only specific fields become Option<T>
schema_type!(UserContactPatch from User, partial = ["name", "email"]);
```

SeaORM relation fields (`HasOne` / `HasMany` / `BelongsTo`) keep their
converted shape: `partial` (all fields) leaves them as they are, and naming
one in `partial = [..]` is a compile error — `omit` it or `add` the patch
field instead.

### Serde Rename All

Apply serde rename_all strategy:

```rust
// Convert field names to camelCase in JSON
schema_type!(UserDTO from User, rename_all = "camelCase");

// Available: "camelCase", "snake_case", "PascalCase", "SCREAMING_SNAKE_CASE", etc.
```

### Omit Fields with Database Defaults (`omit_default`)

Automatically omit fields that have database-level defaults — perfect for create DTOs where the database handles `id`, `created_at`, etc.:

```rust
// src/models/post.rs
use sea_orm::entity::prelude::*;

#[sea_orm::model]
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "posts")]
pub struct Model {
    #[sea_orm(primary_key)]             // ← has default (auto-increment)
    pub id: i32,
    pub title: String,
    pub content: String,
    #[sea_orm(default_value = "NOW()")]  // ← has default (SQL function)
    pub created_at: DateTimeWithTimeZone,
}

impl ActiveModelBehavior for ActiveModel {}

// src/routes/posts.rs
// Omits `id` (primary_key) and `created_at` (default_value) automatically
schema_type!(CreatePostRequest from crate::models::post::Model, omit_default);
// Generated struct only has: title, content
```

`omit_default` detects fields with:
- `#[sea_orm(primary_key)]` — auto-increment IDs, following SeaORM: the single primary key of a non-`String` / non-`Uuid` type, or one marked `auto_increment = true` (natural `String` / `Uuid` keys and composite keys are client-supplied and kept)
- `#[sea_orm(default_value = "...")]` — SQL defaults like `NOW()`, `gen_random_uuid()`, literals
- `#[sea_orm(default_expr = "...")]` — SeaORM 2 expression defaults like `Expr::current_timestamp()`

Can be combined with other parameters:

```rust
// omit_default + add extra fields
schema_type!(CreateItemRequest from Model, omit_default, add = [("tags": Vec<String>)]);
```

### Database Defaults in OpenAPI

Fields with database defaults automatically get `default` values in the generated OpenAPI schema:

| SeaORM Attribute | OpenAPI Default |
|-----------------|-----------------|
| `primary_key` (i32/i64, single key) | `0` |
| `primary_key, auto_increment = true` (Uuid) | `"00000000-0000-0000-0000-000000000000"` |
| `default_value = "NOW()"` on `DateTimeWithTimeZone` / `DateTime<FixedOffset>` | `"1970-01-01T00:00:00+00:00"` |
| `default_value = "NOW()"` on `DateTimeUtc` / `DateTime<Utc>` | `"1970-01-01T00:00:00Z"` |
| `default_value = "NOW()"` on `NaiveDateTime` / bare `DateTime` | `"1970-01-01T00:00:00"` |
| `default_value = "NOW()"` on `DateTimeLocal` / `DateTime<Local>` | no `default` (depends on the machine's zone) |
| `default_value = "gen_random_uuid()"` | `"00000000-0000-0000-0000-000000000000"` |
| `default_value = "true"` | `true` (literal passthrough) |

> **Note:** In responses every field serde writes is `required` — defaulted fields, and `Option<T>` too (written as `null`, its type is nullable); only `skip_serializing_if` fields are optional — with `Option::is_none` (or serde_with's `#[skip_serializing_none]`) also not nullable, since `null` is never written — and `skip_serializing` fields are absent. In request bodies (`{Name}Input`, or `{Name}` for a request-only type) `#[serde(default)]` and `Option<T>` fields are optional (an `Option<T>` with `#[garde(required)]` is not).

### SeaORM Integration

`schema_type!` has first-class support for SeaORM models with relations (the
SeaORM 2 entity format, `#[sea_orm::model]`):

```rust
// src/models/memo.rs
use sea_orm::entity::prelude::*;

#[sea_orm::model]
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "memos")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub title: String,
    pub user_id: i32,
    #[sea_orm(belongs_to, from = "user_id", to = "id")]
    pub user: BelongsTo<super::user::Entity>,      // → Box<UserSchema>
    #[sea_orm(has_many)]
    pub comments: HasMany<super::comment::Entity>, // → left out unless `pick`ed
}

// Generates Schema with proper relation types
vespera::schema_type!(Schema from Model, name = "MemoSchema");

impl ActiveModelBehavior for ActiveModel {}
```

**Relation Type Conversions:**

| SeaORM Type | Generated Schema Type |
|-------------|----------------------|
| `HasOne<Entity>` / `BelongsTo<Entity>` | `Box<Schema>`, or `Option<Box<Schema>>` when there may be no related row: the key column (`from = ".."`) is an `Option`, the key is on the other table (`has_one`), or the field is a `BelongsTo<Option<Entity>>` |
| `HasMany<Entity>` | Left out unless `pick`ed; then a `Vec` of the entity's columns, without its own relations |
| `DateTimeWithTimeZone` | `vespera::chrono::DateTime<FixedOffset>` |

**Circular Reference Handling:** When schemas reference each other (e.g., User ↔ Memo), the macro automatically detects and handles circular references by inlining fields to prevent infinite recursion.

### Same-File Relation Adapters

For response DTOs that live in the same route file, `schema_type!` can now keep the handler code unchanged even when a SeaORM relation should be exposed through a custom local DTO.

Example:

```rust
#[derive(Serialize, vespera::Schema)]
#[serde(rename_all = "camelCase")]
pub struct UserInArticle {
    pub id: Uuid,
    pub name: String,
    pub email: String,
    pub profile_image: Option<String>,
}

#[derive(Serialize, vespera::Schema)]
#[serde(rename_all = "camelCase")]
pub struct CategoryInArticle {
    pub id: i64,
    pub name: String,
    pub parent_category_id: Option<i64>,
    pub is_active: bool,
    pub is_menu: bool,
}

schema_type!(
    ArticleResponse from crate::models::article::Model,
    relation_adapters = [
        ("user", UserInArticle),
        ("category", CategoryInArticle),
    ],
    add = [("article_review_users": Vec<ArticleReviewUserInArticle>)]
);

// Partial excerpt: the handler's existing `.into()` conversions for `user` and
// `category` keep working unchanged. The remaining ArticleResponse fields are
// set exactly as the handler already sets them and are elided here.
Ok(ArticleResponse {
    user: user.into(),
    category: category.into(),
    article_review_users,
    /* other fields */
})
```

How it works:

- `relation_adapters = [("field", AdapterStruct)]` is an explicit opt-in for single-value relation fields (`HasOne` / `BelongsTo`)
- The adapter struct name is used verbatim; Vespera does not infer adapter names by convention
- If an explicitly named adapter struct cannot be found in the same file, compilation fails instead of silently falling back
- An entry that names a missing field, repeats a field, names a field `omit` / `pick` excludes, or names something other than an included `HasOne` / `BelongsTo` relation is a compile error pointing at the entry
- Vespera generates local compile adapters so `Option<Model>.into()` works unchanged in the handler
- The internal `__Vespera…Relation` wrapper type stays private to Rust typing
- OpenAPI references the **adapter DTO's own schema** (`UserInArticle`, `CategoryInArticle`) — so the documented response shape matches exactly what the handler serializes, instead of over-promising the base relation schema (`UserSchema`, `CategorySchema`)

Use this when you want route-local response DTOs for single-value relations without rewriting the route construction logic. Relation fields not listed in `relation_adapters` keep the default base-schema relation type.

### Multipart Mode

Generate `Multipart` structs from existing types using the `multipart` keyword:

```rust
#[derive(vespera::Multipart, vespera::Schema)]
pub struct CreateUploadRequest {
    pub name: String,
    #[form_data(limit = "10MiB")]
    pub file: Option<FieldData<NamedTempFile>>,
    pub description: Option<String>,
}

// Generates a Multipart struct (no serde derives), all fields Optional
schema_type!(PatchUploadRequest from CreateUploadRequest, multipart, partial, omit = ["file"]);
```

When `multipart` is enabled:
- Derives `Multipart` instead of `Serialize`/`Deserialize`
- Copies only the `#[serde(...)]` keys the `Multipart` derive honours: the field's `default` / `default = "fn"` / `skip` / `skip_deserializing` / `alias` and the container's `default` / `deny_unknown_fields`; `#[serde(rename_all = "...")]` is emitted with the macro's `rename_all` or the source's (with neither the fields keep their raw names, not `camelCase`)
- Marks bare `Vec<T>` fields `#[form_data(default)]` (no parts = `[]`, so the schema does not require them); `partial` leaves them as they are
- Preserves `#[form_data(...)]` attributes from source struct
- Skips SeaORM relation fields (nested objects can't be represented in multipart forms)
- Does not generate `From` impl

### Validation Rules of the Source

`schema_type!` carries the source's `#[garde(...)]` rules onto the fields it keeps (under `partial` they move into `inner(..)`), and the generated type then derives `garde::Validate`. When the source derives `Schema`, a field's `custom(..)` rule runs in the source's module: the derive writes a hidden associated function for it (`__vespera_garde_<field>_<n>`, `#[doc(hidden)]`, as visible as the field and `pub(crate)` at most) and the generated type calls that function, so the rule may name private items, macros, traits and imports of its own module. The names starting with `__vespera_garde_` are reserved for these functions.

A rule is copied instead, with the paths it names re-rooted at the source module, when the source does not derive `Schema` (or derives it under a `cfg_attr`, under a name that reaches the module through a glob import or a re-export, or below an attribute macro such as `#[sea_orm::model]` while the generated type is expanded before the source: the macro may rewrite the struct before its derive sees it; `serde_with`'s `#[serde_as]` and `#[skip_serializing_none]` and `#[typeshare]` are known not to), when the rule reads what only garde's own function gives it (a sibling field, the name of `context(Ctx as name)`, `self`, `Self::Context` or `<Self>::Context`, a `return` outside a closure), when it sits under `inner(..)` and neither the field's type (`Vec`, `Option`, an array, a slice) nor the first parameter of its closure says what it checks, when the field or the struct has a `garde` attribute under a `cfg_attr`, when the generated type's module cannot read the field, and for the container's own rules and the expression arguments of `length` / `range` / `pattern` / `contains` / `prefix` / `suffix` / `if(cond = ..)`. A type generated from a generated type goes through the first type's functions when the crate root cannot name the first type's source (a private module on its path); with `ignore` on the first type it has none, and the source must then be nameable from the second type's module. A rule that is not an expression is reported twice, by garde and by rustc where the function is written. A copied rule must name items the generated type's module can read (a private one is a compile error that names it), and what the source text does not show is not resolved for it: an item a macro generates, a trait only the source module imports, a name the generated type's module defines again.

### Parameters

| Parameter | Description |
|-----------|-------------|
| `pick` | Include only specified fields |
| `omit` | Exclude specified fields |
| `rename` | Rename fields: `rename = [("old", "new")]`; the JSON key stays the old one (the renamed field keeps the source's serde key: explicit `#[serde(rename)]`, else the DTO's `rename_all`) |
| `add` | Add new fields (disables auto `From` impl) |
| `clone` | Control Clone derive (default: true) |
| `partial` | Make fields optional: `partial` or `partial = ["field1"]` |
| `name` | Custom OpenAPI schema name: `name = "UserSchema"` |
| `rename_all` | Serde rename strategy: `rename_all = "camelCase"`; defaults to the source's `#[serde(rename_all)]`, else `"camelCase"` (a source without one serializes `snake_case` keys, its DTO `camelCase` ones) |
| `relation_adapters` | Expose a `HasOne` / `BelongsTo` relation through a DTO of the same file: `relation_adapters = [("user", UserInArticle)]` (see [Same-File Relation Adapters](#same-file-relation-adapters)) |
| `ignore` | Skip Schema derive (bare keyword, no value) |
| `multipart` | Derive `Multipart` instead of serde (bare keyword) |
| `omit_default` | Auto-omit fields with DB defaults: `primary_key`, `default_value`, `default_expr` (bare keyword) |
| `relation_adapters` | Replace a `HasOne` / `BelongsTo` relation by an adapter DTO: `relation_adapters = [("user", UserInArticle)]` |

---

## `schema!` Macro

Get a `Schema` value at runtime with optional field filtering. Useful for programmatic schema access.

```rust
use vespera::{Schema, schema};

#[derive(Schema)]
pub struct User {
    pub id: i32,
    pub name: String,
    pub password: String,
}

// Full schema
let full: vespera::schema::Schema = schema!(User);

// With fields omitted
let safe: vespera::schema::Schema = schema!(User, omit = ["password"]);

// With only specified fields
let summary: vespera::schema::Schema = schema!(User, pick = ["id", "name"]);
```

`pick` / `omit` names (in `schema!` and `schema_type!` alike) resolve with one rule: a name is the **Rust identifier** of a serialized field (one not `#[serde(skip)]` / `skip_serializing`) if one such field has it; otherwise it is that field's **serde JSON name** (the `rename` / `rename_all` the schema documents, e.g. `"userName"` for `user_name` under `rename_all = "camelCase"`). A serde-skipped field's identifier takes no name from another field's JSON name. Fields a `cfg` removes are not candidates. Three cases are compile errors: a name that selects no field, a name that selects only a `#[serde(skip)]` / `skip_serializing` field, and a JSON name shared by two fields (name one of them by its Rust identifier). `rename`, `partial`, `add` and `relation_adapters` always take Rust identifiers. `rename`, `partial` and `relation_adapters` accept the name of a field a `cfg` removes in the current build (for example a `feature`-gated field with the feature off): the entry has no effect in that build.

> **Note:** For creating request/response types, use `schema_type!` instead - it generates actual struct types with `From` impl.

---

## Cron Jobs

Schedule background tasks with `#[vespera::cron]`. A tiny built-in tokio scheduler (one task per job, [croner](https://crates.io/crates/croner) for expression parsing) runs them.

### Enable Feature

```toml
[dependencies]
vespera = { version = "0.11", features = ["cron"] }
```

`cron` pulls in croner 5, which has no proc-macro dependencies (no `derive_builder`, no second `syn`), so it adds little to clean builds.

### Define Cron Jobs

Place `#[vespera::cron("...")]` on a free `pub async fn` with zero parameters that returns `()` and whose future is `Send` (both are checked at the job). The function can live in any module of the crate — no special directory required; a crate that only uses `export_app!` starts its jobs when a parent merges its `router()`.

```rust
// src/cron/cleanup.rs, src/tasks.rs, or even src/routes/users.rs — anywhere works
#[vespera::cron("1/10 * * * * *")]
pub async fn cleanup_sessions() {
    println!("Running cleanup every 10 seconds");
}

#[vespera::cron("0 0 * * * *")]
pub async fn hourly_report() {
    println!("Running hourly report");
}
```

### How It Works

1. `#[cron("...")]` registers the job at compile time (like `#[route]`)
2. `vespera!()` auto-discovers all registered cron jobs — no extra parameters needed
3. The scheduler starts when the app starts, once per process however often the
   router is built: the jobs spawn onto the ambient Tokio runtime; in a JNI or
   `vespera_init` library they go to the shared host runtime; anywhere else (for
   example a plain `#[test]`) they run on a dedicated `vespera-cron` thread
4. A job whose expression never fires again (for example a fixed year that has
   passed) stops, logging a `vespera:` line to stderr that names the job and
   its expression (a WARN event on target `vespera::cron` with the `tracing`
   feature); the other jobs keep running

```rust
// No cron-specific config — just works
let app = vespera!(docs_url = "/docs");
```

### Cron Expression Format

Uses 6-field cron expressions (`sec min hour day month weekday`):

| Expression | Schedule |
|-----------|----------|
| `0 */5 * * * *` | Every 5 minutes |
| `0 0 * * * *` | Every hour |
| `0 0 0 * * *` | Daily at midnight |
| `1/10 * * * * *` | Every 10 seconds |
| `0 30 9 * * Mon-Fri` | Weekdays at 9:30 AM |

Expressions are validated at compile time by the very parser the runtime
scheduler uses ([croner](https://crates.io/crates/croner) 5: `L`, `W`, `#`,
`?`, names and an optional trailing year are supported; each name only in its own field, `MON` in the weekday field and `JAN` in the month field, and a bare `L` in the weekday field is rejected), so an accepted
expression can never fail at startup. When both day-of-month and
day-of-week are restricted, **both** must match (AND, not the classic cron OR).

### Time Zones (default: UTC)

Expressions are evaluated in **UTC** unless the job names an IANA time zone
with `tz`. Time zones need the opt-in `cron-tz` feature (it adds
[chrono-tz](https://crates.io/crates/chrono-tz) and its embedded tz database,
~7 MB of generated source, which is why it is not part of `cron`):

```toml
vespera = { version = "0.11", features = ["cron", "cron-tz"] }
```

```rust
// 09:00 in Seoul every day (00:00 UTC)
#[vespera::cron("0 0 9 * * *", tz = "Asia/Seoul")]
pub async fn morning_report() {}
```

The name is checked at compile time (exact, case-sensitive IANA names such as
`"Asia/Seoul"`, `"America/New_York"`, `"UTC"`); using `tz` without the
`cron-tz` feature is a compile error. Daylight-saving transitions follow
croner: a fixed-time job whose time falls into a spring-forward gap runs right
after the gap (a 02:30 job runs at 03:00 when 02:00 jumps to 03:00), and runs
once in a fall-back overlap (at the first 01:30). The first valid time after a gap counts only if it still matches the job's day, month and year fields. When the gap ends at midnight (the whole day is skipped, as in `America/Nuuk` on 30 March 2024), a daily job runs at 00:00 on the next day, and a job restricted to the skipped day has no run that month.

### Overlapping Runs

By default every tick starts a run, so a job that takes longer than its
interval overlaps itself (`overlap = "allow"`). With `overlap = "skip"`, a tick
is skipped — and logged (stderr, or a WARN event on target `vespera::cron` with the
`tracing` feature) — while the previous run of the same job is
still going:

```rust
#[vespera::cron("0 */5 * * * *", overlap = "skip")]
pub async fn reindex() {}
```

### Panics and Shutdown

- Every run is supervised: a panicking job is logged to stderr
  (``vespera: cron job `module::function` panicked: …``) and its schedule keeps
  going. With the `tracing` feature, cron diagnostics are `tracing` events on
  target `vespera::cron` instead (panic / unschedulable job at ERROR, overlap
  skip and a job with no further occurrence at WARN).
- `vespera::cron::shutdown()` stops scheduling new runs (process-wide, for
  good); `vespera::cron::shutdown_and_wait(timeout).await` additionally waits
  up to `timeout` for in-flight runs and returns whether they all finished.
- `serve_with_graceful_shutdown(addr, signal)` does this for you: no new runs
  start once `signal` resolves, and after the server drained, in-flight runs
  get up to `vespera::cron::DEFAULT_SHUTDOWN_GRACE` (10 s).
- In a JNI library the jobs run on the shared JNI runtime and stop (in-flight
  runs are cancelled) with `VesperaBridge.shutdown(...)` / `shutdown0`.

### Requirements

- Functions must be `pub async fn`
- Functions must take **no parameters** (no `State`, no extractors)
- The `cron` feature must be enabled (`cron-tz` too for `tz = "..."`)

---

## WebSockets

The `ws` feature turns on axum's WebSocket extractor:

```toml
vespera = { version = "0.11", features = ["ws"] }
```

```rust
use vespera::axum::{
    extract::ws::{Message, WebSocketUpgrade},
    response::Response,
};

/// Send every text message back
#[vespera::route(get, path = "/echo")]
pub async fn echo(ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(|mut socket| async move {
        while let Some(Ok(message)) = socket.recv().await {
            if let Message::Text(text) = message
                && socket.send(Message::Text(text)).await.is_err()
            {
                break;
            }
        }
    })
}
```

A WebSocket starts as a `GET` request, so this is a route like any other: `State`,
`Path`, `Query` and `TypedHeader` work beside `WebSocketUpgrade`, layers run first,
and a handler that answers `401` instead of `on_upgrade` opens nothing. The
document lists it as a `GET` with a `101` response. OpenAPI cannot describe the
messages: write them in the doc comment.

- **Check the `Origin` header** before you trust a cookie. A browser opens a
  WebSocket from any page and sends your site's cookies along, and CORS does not
  apply to it.
- **A graceful shutdown** does not wait for open WebSockets. To say goodbye to the
  clients first, tell the handlers yourself, with a `tokio::sync::watch` in the
  state for example.
- **Behind Spring Boot** WebSockets work too, with `features = ["jni", "ws"]` and
  nothing to write in Java
  ([vespera-bridge](https://github.com/dev-five-git/vespera/tree/main/libs/vespera-bridge#websockets)).
  Any other request without a connection of its own (the C ABI, `oneshot` in a
  test) is answered `426`.
- It is a compile error to give the route another method than `get`, the `mcp` flag
  or a `status`.

---

## MCP Server

The REST API can be an [MCP](https://modelcontextprotocol.io) server as well, so
that AI clients (Claude, ChatGPT, Cursor, ...) use its routes as tools. Flag the
routes with `mcp`:

```toml
vespera = { version = "0.11", features = ["mcp"] }
```

```rust
/// Get a user by ID
#[vespera::route(get, path = "/{id}", mcp)]
pub async fn get_user(Path(id): Path<u32>) -> Json<User> { ... }

#[vespera::route(post, mcp = "create_user")] // a tool name other than the operationId
pub async fn create(Validated(Json(req)): Validated<Json<CreateUser>>) -> Json<User> { ... }
```

and say where the server is, **last**, after `with_state` and `layer`:

```rust
let app = vespera!(docs_url = "/docs").with_state(state).layer(auth);
let app = vespera::mcp(app, "/mcp");
```

A client connects to the URL of that path (transport "Streamable HTTP"):

```bash
claude mcp add --transport http my-api http://localhost:3000/mcp
```

### Tools

A tool is made at compile time from the route's part of the OpenAPI document:

| Of a tool | Comes from |
|-----------|------------|
| Name | `mcp = "..."`, else the `operation_id` (the function name unless you set one) |
| Description | The doc comment (`summary` and `description`) |
| Arguments | The path and query parameters, and the request body as the argument `body`, with the types, limits and descriptions the document has |
| Hints | The HTTP method: `GET` is read-only, `PUT` and `DELETE` can be repeated |
| Result | The response body as text; an image or audio as such |

An answer other than a success is a failed call with the status and the body, so a
model reads the `errors` of a `422` and tries again.

The tools of an app merged with `merge = [...]` are served by the app that merges
it. Two tools of the same name are a compile error in one app, and a panic at
startup when they are in two merged apps.

### A Call Is a Request

Calling a tool sends the route the request an HTTP client would send, through the
whole app you gave to `vespera::mcp`: its state, its layers, the validation. So
what protects the API protects the tools:

- **Headers** of the MCP request (`Authorization`, `Cookie`, ...) are the headers
  of the call. That is why a header or cookie parameter is no argument of a tool:
  the client sets it, not the model.
- **`401`**, or `403` with a `WWW-Authenticate` header, is answered to the client
  itself, which can then sign in.
- **The list of tools** is fetched through the same layers, with a
  `GET /__vespera/mcp` before each message (your access log shows it). A client
  that a layer refuses does not see the tools either.

A rule on **paths in front of the app** (nginx, Spring Security) sees only
`POST /mcp`: a rule for `/admin/**` there does not cover a tool of `/admin/users`.
Check such rights in the app, or do not flag the route.

### Events

AI clients can also be **told** when something happens in the app, instead of asking
again and again (the MCP [events](https://modelcontextprotocol.io) extension, SEP-3415).
Turn on the feature `mcp-events`, and say what can happen: an event is a type, whose
doc comment and fields are what a client sees of it.

```toml
vespera = { version = "0.11", features = ["mcp", "mcp-events"] }
```

```rust
/// A task was assigned to you.
#[derive(Serialize, Schema)]
pub struct TaskAssigned { key: String, project_id: Uuid }

#[derive(Deserialize, Schema)]
pub struct TaskFilter {
    /// Only the tasks of this project.
    project_id: Option<Uuid>,
}

impl Event for TaskAssigned {
    const NAME: &'static str = "task.assigned";
    type Arguments = TaskFilter; // what a subscription can be narrowed with, or `()`
    fn matches(&self, filter: &TaskFilter) -> bool {
        filter.project_id.is_none_or(|id| id == self.project_id)
    }
}

/// Who subscribes. It runs behind the layers of the app, which sign the client in.
async fn who(Extension(user): Extension<User>) -> Principal {
    Principal::new(user.id)
}

let events = Events::new(vespera::mcp_events![TaskAssigned(TaskFilter)], store);
let app = vespera!(docs_url = "/docs")
    .merge(mcp_events::subscriber(who)) // before the layers
    .layer(auth)
    .with_state(AppState { events: events.clone(), .. });
let app = vespera::mcp(app, McpConfig::new("/mcp").events(events));
```

Then tell the users an event concerns, **after the commit** of what made it happen:

```rust
state.events.emit([assignee.id], Occurrence { id: change.id.to_string(), at: change.at, event });
```

A client subscribes with the URL it wants to be called at, and gets signed webhooks
([Standard Webhooks](https://www.standardwebhooks.com)). vespera does the rest:

- **The URL** has to be `https` and public. It is checked again at every connection, which
  goes to the address that was checked; redirects and proxies are not followed. Before the
  first webhook the receiver has to repeat a random text, so nobody can send them to
  somebody else.
- **A subscription ends** after an hour unless the client renews it (24 hours at most).
  With `events.revoke(principal)` you end those of a user that lost its access.
- **A webhook that fails** is tried five times within 15 minutes.

Where the subscriptions are kept is yours: implement `Store` (three methods) over your
database, one row for each. Its JSON holds the signing secret, so encrypt it.
`MemoryStore` is for tests and small apps.

> **What may be lost.** The webhooks that wait for another attempt are in memory: they are
> gone when the server restarts, and nothing can be asked for again. A client that must
> not miss anything still has to compare with a tool call now and then.

A few things to know:

- `emit` tells whomever you name, so name only those who may know of it now.
- In a layer that lets only listed paths through, add `GET /__vespera/mcp/subscriber`.
- With `merge = [...]`, merge the subscriber after `with_state`.
- The types of the events are in the `components` of the OpenAPI document too, like every
  type with `#[derive(Schema)]`.
- A container needs the certificate authorities (`apk add ca-certificates`).
- `events.allow_loopback()` lets a test receive webhooks on `127.0.0.1`. A release build
  does not have the method.
- Only webhooks (`events/list`, `events/subscribe`, `events/unsubscribe`): no polling and no
  streams.

### Limits

- Tools and events: no resources, prompts or sessions, and answers are plain JSON, not
  an event stream. The protocol revisions are `2026-07-28`, `2025-11-25`,
  `2025-06-18` and `2025-03-26`.
- A route with a multipart or binary request body, or with a `text/event-stream`
  response, and a WebSocket cannot be a tool: the flag is a compile error there. A
  route that the OpenAPI document leaves out (behind `#[cfg(unix)]`, for example) is
  none either.
- A response over 16 MiB is a failed call.
- A web page cannot use the server (a request with an `Origin` header is refused)
  unless you name it:
  `vespera::mcp(app, vespera::McpConfig::new("/mcp").allow_origin("https://app.example.com"))`.

---

## Advanced Usage

### Adding State

```rust
let app = vespera!(docs_url = "/docs")
    .with_state(AppState { db: pool });
```

### Adding Middleware

```rust
let app = vespera!(docs_url = "/docs")
    .layer(CorsLayer::permissive())
    .layer(TraceLayer::new_for_http());
```

### Multiple OpenAPI Files

```rust
let app = vespera!(
    openapi = ["openapi.json", "docs/api-spec.json"]
);
```

Relative paths resolve against the crate's `CARGO_MANIFEST_DIR` (the directory holding its `Cargo.toml`), so workspace members write next to their own manifest. vespera's build cache lives under the target directory of the running cargo build (read off rustc's `--out-dir`, so dependencies and a relative `CARGO_TARGET_DIR` agree with the parent crate); set `VESPERA_TARGET_DIR` to override it. The OpenAPI document never describes `#[cfg(test)]`-only routes or schemas, so `cargo build`, `cargo test` and rust-analyzer write the same file for those items. The exception is `#[cfg(not(test))]` code: a `#[cfg(not(test))]` schema, and the production twin of a `#[cfg(test)]` route, do not exist in the test build, so its document can differ from the one `cargo build` writes.

#### Build cache and file timestamps (`VESPERA_CACHE_VERIFY`)

To keep warm rebuilds fast, vespera's build cache does not read a file whose metadata still matches what it recorded (modification time, length and, on Unix, the change time and inode). Metadata alone is not trusted where it could hide an edit:

- a file modified within 2 seconds of the build that read it is recorded as *unverified* and compared by **content hash** on later builds, until one of them finds it old enough (the same rule git uses for its index: two writes within one timestamp tick of a FAT or network filesystem look identical otherwise);
- a file whose metadata changed while its content did not (`touch`, a restore) is verified by content hash and keeps its cache entry;
- on Unix, a rewrite that restores the old modification time (`cp -p`, `rsync -t`, `touch -r`, tar) still changes the change time, so it is seen. Windows exposes no such stamp to stable Rust.

What metadata cannot tell on any platform is a tool that pins **every** timestamp to a constant (some build sandboxes and reproducible-build setups), or — on Windows — a same-length rewrite whose modification time is restored long after the build. For those, set

```bash
VESPERA_CACHE_VERIFY=content cargo build
```

and every cache entry is verified by content hash on every build (each route, schema and module file is read once per build; nothing is trusted by metadata). Deleting `target/vespera` resets the cache at any time.

#### Faster builds of your crate

Two settings only your own workspace can make:

- **Edits in a crate of several hundred routes.** A dev build runs macros unoptimised, and most of their time is spent in the parser crates below them. Optimising those makes a build after an edit about 3 seconds faster in a crate of 500 routes (26.6 s to 23.4 s) and 1 second in one of 200, for about 4 seconds more in a clean build:

  ```toml
  [profile.dev.package]
  syn = { opt-level = 1 }
  quote = { opt-level = 1 }
  proc-macro2 = { opt-level = 1 }
  serde_derive = { opt-level = 1 }
  ```

  Optimising `vespera_macro` too, or every macro and build script (`[profile.dev.build-override]`), gains nothing more and adds 40 seconds or more to a clean build.
- **Clean builds.** The `url` rule of garde brings the ICU4X Unicode tables. `cargo update -p idna_adapter --precise 1.1.0` picks the `unicode-rs` ones instead, a choice the `idna` crate offers: 16 crates and about 2 seconds less.

### Custom Route Folder

```rust
// Scans src/api/ instead of src/routes/
let app = vespera!("api");

// Or explicitly
let app = vespera!(dir = "api");
```

Only files under that folder are discovered. A `#[vespera::route]` function in any other file (e.g. `src/handlers.rs`) is a plain handler: it is neither mounted nor in the spec, so mount it yourself.

A binary of the package can have route files of its own: `vespera!(dir = "bin/server/routes")` in `src/bin/server/main.rs` serves `src/bin/server/routes/`.

A handler may be written by a `macro_rules!` of another file, under a name of its own too (`crud!(User);` in `src/routes/users.rs`): it is a route of the file that calls the macro. What the call hands to the macro (a name, a path, a type) tells `vespera!` which file that is. Match it as `ident`, `literal`, `ty` or `path`: the compiler does not say where a `tt` comes from that the macro writes twice or hands on to another macro. A macro that is given nothing cannot write a route, nor can one that is called in an inline `mod { .. }`, and the build says so in a warning.

### Merging Multiple Vespera Apps

Combine routes and OpenAPI specs from multiple vespera apps at compile time:

**Child app (e.g., `third` crate):**
```rust
// src/lib.rs
mod routes;

// Export app for merging (dir defaults to "routes")
vespera::export_app!(ThirdApp);

// Or with custom directory
// vespera::export_app!(ThirdApp, dir = "api");
```

**Parent app:**
```rust
// src/main.rs
use vespera::vespera;

let app = vespera!(
    openapi = "openapi.json",
    docs_url = "/docs",
    merge = [third::ThirdApp]  // Merges router AND OpenAPI spec
)
.with_state(app_state);
```

This automatically:
- Merges all routes from child apps into the parent router
- Combines OpenAPI specs (paths, schemas, tags) into a single spec
- Makes Swagger UI show all routes from all apps

Overlap checks see only a child's ungated routes. A `#[cfg]`-gated route of a
child is mounted when its feature is on, but the child's exported spec leaves
it out, so a parent route that overlaps it is not reported at compile time:
the overlap panics when the merged router is built (a documented limit).

---

## Type Mapping

| Rust Type | OpenAPI Schema |
|-----------|----------------|
| `String`, `&str` | `string` |
| `i32`, `u64`, etc. | `integer` |
| `f32`, `f64` | `number` |
| `bool` | `boolean` |
| `Vec<T>` | `array` with items |
| `Option<T>` | nullable T |
| `HashMap<K, V>` | `object` with additionalProperties; `propertyNames` says which keys the server reads when `K` is not just any string (an integer, `bool`, `char`, `Uuid`, a date, a unit enum, a newtype of one of these) |
| `BTreeSet<T>`, `HashSet<T>` | `array`; `uniqueItems: true` in responses only (request views omit it) |
| `Uuid` | `string` with `format: uuid` |
| `Decimal` | `string` with `format: decimal` |
| `NaiveDate` | `string` with `format: date` |
| `NaiveTime`, `NaiveDateTime`, bare sea-orm `DateTime` / `Time` | `string` (no offset, so no `time` / `date-time` format) |
| `PrimitiveDateTime`, `OffsetDateTime`, `time::Date`, `time::Time` | `string` with no `format` (the `time` crate's own encoding, not RFC 3339) — always, whatever the crate's features. Correct only when the `time` crate has its `serde-human-readable` feature; otherwise the wire is an array of numbers (its tuple encoding). For the other shape, use `#[schema(value_type = ..)]` or `#[serde(with = ..)]` |
| `DateTime<Tz>`, `DateTimeWithTimeZone`, `DateTimeUtc`, `DateTimeLocal` | `string` with `format: date-time` |
| `FieldData<NamedTempFile>` | `string` with `format: binary` (any other `FieldData<T>`: as its `T`) |
| `Ipv4Addr` / `Ipv6Addr` | `string` with `format: ipv4` / `ipv6` |
| `IpAddr`, `SocketAddr` (`V4` / `V6`), `PathBuf`, `Box<Path>` | `string` |
| `PhantomData<T>` | `null` |
| `url::Url` | `string` with `format: uri` |
| `serde_json::Value` | `{}` (any JSON value) |
| `std::time::Duration` / `core::time::Duration` | `object` `{secs, nanos}` (serde's std shape); request views are `anyOf` that object or a `[secs, nanos]` array (serde reads both) |
| bare `Duration` (no crate path; could be std's or `time`'s) | `{}` with a description — write the full path or add `#[schema(value_type = T)]` |
| qualified `chrono::Duration` / `chrono::TimeDelta` | `array` `[secs: int64, nanos: int32]` with `0 <= nanos < 1e9` (chrono's serde tuple) |
| other qualified `Duration` (`time::`) | `{}` — no single serde shape; annotate explicitly |
| Custom struct | `$ref` to components/schemas |
| `type` alias of the crate | the type it stands for (one of another crate cannot be read and is a compile error in a field: write the type out) |

Request / response bodies follow what axum actually sends:

| Handler type | OpenAPI |
|--------------|---------|
| `Path<Struct>` | one path parameter per `{name}`, typed by the field with that serde name |
| `Path<(A, B, ..)>` longer than the route's own `{params}` | the route's parameters are typed by the LAST elements (leading ones come from a `Router::nest("/{tenant}", ..)` prefix) |
| `Query<Struct>` | one query parameter per field; `#[serde(skip)]` / `skip_deserializing` fields are omitted, `#[serde(flatten)]` structs are expanded and a flattened enum is one object parameter (its properties are the query keys); `Vec<T>` fields use `style: form, explode: true` (repeated keys need `axum_extra::extract::Query`) |
| `Option<Json<T>>` | `requestBody.required: false` |
| `Bytes` / `BytesMut` / `Body` argument | `application/octet-stream` binary request body |
| `impl IntoResponse`, `Response`, `Redirect` | description-only response (no `content`) |
| `Html<T>` | `text/html` string |
| `Bytes`, `Vec<u8>`, `&[u8]` return | `application/octet-stream` binary |
| `String` / `&str` return | `text/plain` |

Serde container attributes are honoured: enum `rename_all` renames variants and
`rename_all_fields` renames struct-variant fields, `deny_unknown_fields` emits
`additionalProperties: false` (unless the struct flattens), and a
`#[serde(flatten)] Option<T>` contributes `T`'s fields as optional.

---

## JNI / Java Integration

Embed your Vespera router inside a Java/Spring application — no TCP, no JSON envelope overhead.

```rust
// Cargo.toml
// vespera = { version = "0.11", features = ["jni"] }

pub fn create_app() -> axum::Router {
    vespera!(title = "My API")
}

vespera::jni_app!(create_app);
```

```java
@SpringBootApplication
public class MyApp {
    public static void main(String[] args) {
        VesperaBridge.init("my_rust_lib");
        SpringApplication.run(MyApp.class, args);
    }
}
```

> Do **not** add `com.devfive.vespera.bridge` to `@ComponentScan` — the bridge is
> registered by Spring Boot autoconfiguration. Scanning it picks the controller
> up as a plain `@RestController`, which fails to construct and bypasses
> `vespera.bridge.controller-enabled`.

The `VesperaProxyController` auto-registers as a catch-all and forwards every HTTP request through a length-prefixed **binary wire format** (`[u32 BE | UTF-8 JSON header | raw body]`) — multipart uploads, PDFs, and images travel raw, with zero base64 overhead.

The user Spring Security (or the servlet container) authenticated reaches Rust through a trusted side channel — the wire header's `principal` field, which only the bridge writes and a client cannot forge with a header:

```rust
use vespera::inprocess::Principal;

#[vespera::route(get)]
pub async fn me(principal: Principal) -> String { // 401 when anonymous; Option<Principal> never rejects
    format!("{} {:?}", principal.name, principal.authorities)
}
```

`Principal` is a shared handle (an `Arc` around `PrincipalData`, whose fields
it derefs to): extracting it — as `Principal`, `Option<Principal>` or
`Extension<Principal>` — copies nothing. Build one with
`Principal::from(PrincipalData { name, authorities, attributes })`.

### Rust-side observability (`tracing` feature)

```toml
vespera = { version = "0.11", features = ["jni", "tracing"] }
```

With the opt-in `tracing` feature every in-process / JNI dispatch runs inside a
`vespera.dispatch` span (INFO) with the fields `mode` (`bytes` / `async` /
`direct` / `streaming` / `bidirectional`), `method`, `route` (the matched axum route
template such as `/users/{id}` — never the concrete path or query, so
secrets in path segments do not reach your logs; unset when no route
matched), `app`, `status`, `duration_ms` and `panicked`. Synthesised error
responses emit an event — WARN for malformed wire (`400`), size limits
(`413`), too many headers (`431`), runtime shut down / overloaded (`503`),
deadline (`504`) and other `4xx`; ERROR for engine `5xx` and for a panic that
unwinds out of a dispatch. Install any subscriber (e.g.
`tracing_subscriber::fmt().init()`) in your library's init code. Without the
feature there is no `tracing` dependency and no instrumentation code. Multipart
temp-file I/O failures (a full disk, for example) are an ERROR event on target
`vespera::multipart`. With `inprocess` / `jni`, `tracing` turns on axum's
`matched-path` (the `route` field reads it), so every routed request then
carries a `MatchedPath` extension.

### axum's `MatchedPath` / `OriginalUri`

vespera builds axum without its `matched-path` and `original-uri` features:
with either on, axum inserts a boxed request extension into every routed
request (three allocations, about 128 bytes, per request together, measured on
the in-process dispatch), whether a handler reads it or not. To extract
`vespera::axum::extract::MatchedPath` or `OriginalUri`, enable the vespera
feature of the same name:

```toml
vespera = { version = "0.11", features = ["matched-path", "original-uri"] }
```

See [`libs/vespera-bridge`](https://github.com/dev-five-git/vespera/tree/main/libs/vespera-bridge) for the Java library docs and [`examples/rust-jni-demo`](https://github.com/dev-five-git/vespera/tree/main/examples/rust-jni-demo) for a complete end-to-end demo.

## C ABI (C/C++, Go, Python, .NET, Node)

The `ffi` feature exposes the same in-process dispatch through a stable C ABI, so any
host that can load a shared library embeds the app without HTTP or a JVM:

```rust
// Cargo.toml: vespera = { version = "0.11", features = ["ffi"] }, crate-type = ["cdylib"]
pub fn create_app() -> axum::Router {
    vespera!(title = "My API")
}

vespera::ffi_app!(create_app); // or ffi_apps! { "_default" => create_app, "admin" => admin_app }
```

The default `mimalloc` feature installs mimalloc as the global allocator only in `jni`
builds; an `ffi`-only cdylib keeps the system allocator (declare your own
`#[global_allocator]` if you want a different one).

```c
#include <string.h>
#include "vespera.h" /* crates/vespera_inprocess/include/vespera.h */

int main(void) {
    if (vespera_init() != VESPERA_OK) return 1;

    const char head[] = "{\"v\":1,\"method\":\"GET\",\"path\":\"/health\"}";
    uint32_t n = sizeof head - 1;
    uint8_t req[4 + sizeof head];
    req[0] = n >> 24; req[1] = n >> 16; req[2] = n >> 8; req[3] = n;
    memcpy(req + 4, head, n);

    uint8_t *resp; size_t resp_len;
    vespera_dispatch(req, 4 + n, &resp, &resp_len); /* wire response, Rust-owned */
    /* ... read [u32 BE len | JSON header {"status",...} | body] ... */
    vespera_free(resp, resp_len);

    vespera_shutdown(5000);
    return 0;
}
```

| Symbol | Purpose |
|---|---|
| `vespera_init()` | register the app(s) + start the shared runtime; idempotent (emitted by `ffi_app!` / `ffi_apps!`) |
| `vespera_dispatch(req, len, &out, &out_len)` | wire in → Rust-allocated wire out; buffered, so it waits for the whole response body; release with `vespera_free(out, out_len)` |
| `vespera_dispatch_into(req, len, buf, cap, &written)` | wire out written into your buffer; `VESPERA_OVERFLOW` sets `written` to the size that run needed (a retry runs the handler again: send non-idempotent requests through `vespera_dispatch`); a `cap` below `VESPERA_MIN_OUT_BYTES` (1024) answers `VESPERA_OVERFLOW` with `written = 1024` without running the handler (a NULL `out` with a non-zero `cap` is `VESPERA_ERR_INVALID_ARGUMENT`, checked first) |
| `vespera_dispatch_async(req, len, callback, user_data)` | returns without waiting for the handler; `callback(user_data, resp, resp_len)` runs once, possibly on another thread and possibly before the call returns (never hold a lock across the call that the callback takes), and owns `resp`; early rejections arrive inline on the calling thread: over the in-flight cap (default 4096) `503`, NULL request `400`, too large `413`, shut down `503` |
| `vespera_shutdown(timeout_ms)` | drain in-flight work, stop the runtime for good (later dispatches answer `503`); pending async callbacks get a `503` on a runtime worker, possibly after it returns |
| `vespera_configure_*(value)` | set runtime / limit knobs before `vespera_init`: `worker_threads`, `max_blocking_threads`, `max_request_bytes`, `max_buffered_response_bytes`, `dispatch_timeout_ms`, `async_max_in_flight`, `default_json_content_type` (`0` = an untyped request body is not given `application/json`, recommended for browser-facing apps; default on); `VESPERA_ERR_TOO_LATE` once already fixed |

The C ABI has no streaming entry point: `vespera_dispatch`, `vespera_dispatch_into` and `vespera_dispatch_async` all wait for the whole response body. An endless `text/event-stream` therefore never returns until the buffered-response cap or the dispatch timeout (`vespera_configure_dispatch_timeout_ms`, off by default) ends it; `vespera_dispatch_async` holds one shared in-flight permit meanwhile, and `vespera_dispatch_into` answers `500` for a `text/event-stream` response without draining it. Stream SSE from a JVM host through a streaming dispatch mode instead.

Request and response use the [binary wire format](https://github.com/dev-five-git/vespera/blob/main/crates/vespera_inprocess/AGENTS.md#binary-wire-format); every HTTP-expressible
failure (malformed wire `400`, unknown app `404`, too large `413`, handler panic `500`, shut down `503`)
is a normal wire response returning `VESPERA_OK`. Negative codes mean API misuse
(`VESPERA_ERR_INVALID_ARGUMENT`) or init failures. All functions are thread-safe; panics never unwind
across the ABI. Don't call the synchronous functions from an async-completion callback (it runs on a
runtime worker, or inline on the calling thread for an early rejection). Runtime sizing and limits come from the `vespera_configure_*` functions (call them before
`vespera_init`) or else the same `VESPERA_*` environment variables as JNI (`VESPERA_RUNTIME_WORKERS`,
`VESPERA_ASYNC_MAX_IN_FLIGHT`, ...). The async in-flight cap is one counter shared with JNI `dispatchAsync`.
A handler that still blocks its worker thread when `vespera_shutdown` times out is abandoned: its async
callback never runs and its `user_data` is not released. A cdylib may
use both `jni_apps!` and `ffi_apps!` — [`examples/rust-jni-demo`](https://github.com/dev-five-git/vespera/tree/main/examples/rust-jni-demo) does, and
[`ffi/ctypes_demo.py`](https://github.com/dev-five-git/vespera/blob/main/examples/rust-jni-demo/ffi/ctypes_demo.py) drives it from Python (CI runs it
against the release cdylib on Linux, macOS and Windows, calling every `vespera.h` function, and compiles the header as C99 and C++).

## Project Structure

```
vespera/
├── crates/
│   ├── vespera/              # Main crate - re-exports everything
│   ├── vespera_core/         # OpenAPI types and abstractions
│   ├── vespera_macro/        # Proc-macros (compile-time magic)
│   ├── vespera_inprocess/    # In-process axum dispatch + binary wire API
│   └── vespera_jni/          # JNI glue (Runtime + JNI symbol)
├── libs/
│   ├── vespera-bridge/       # Java library (kr.devfive:vespera-bridge)
│   └── vespera-bridge-gradle-plugin/  # Gradle plugin (kr.devfive.vespera-bridge)
├── examples/
│   ├── axum-example/         # Standalone OpenAPI server
│   ├── rust-jni-demo/        # Rust + Spring Boot JNI integration
│   ├── third/                # Child app merged into axum-example
│   └── testkit/              # In-process test client used by the examples
└── benches/                  # Compile-time macro benchmarks (not default members)
```

## Examples

Each example has integration tests (`cargo test -p <name>`) that run against
the generated router, so they double as executable documentation.

| Example | Demonstrates |
|---------|--------------|
| [`axum-example`](https://github.com/dev-five-git/vespera/tree/main/examples/axum-example) | File-based routing (`routes/foo`, `routes/path`), `#[derive(Schema)]` (generics, enums, `#[serde(flatten)]`, std/`url` string types), `schema_type!` (`pick` / `omit` / `rename` / `add` / `partial` / `multipart` / `omit_default`, SeaORM relations in `models/`), `Json` / `Form` / `Query` / `Path` / `TypedHeader` / `TypedMultipart` / raw `Multipart` extractors, binary / HTML / text bodies, typed error responses (`responses`, `error_status`, `status = 204`), `Validated<Json \| Query \| Form \| Path>` and `ValidatedWith` (`routes/validated.rs`), security schemes + `security = [...]` and operation metadata (`operation_id`, `summary`, `description`, `response_example`, `deprecated` — `routes/secured.rs`), top-level tag descriptions, `Sse<S>` (`routes/events.rs`), a WebSocket (`routes/ws.rs`), `docs_url` / `redoc_url` / `spec_url`, `merge = [ThirdApp]`, layers + state, `#[vespera::cron]` jobs, MCP tools (`mcp` in `routes/users.rs`, `vespera::mcp` in `lib.rs`), and `serve_with_graceful_shutdown` (`main.rs`) |
| [`third`](https://github.com/dev-five-git/vespera/tree/main/examples/third) | A child app exported with `export_app!` and merged by `axum-example` |
| [`rust-jni-demo`](https://github.com/dev-five-git/vespera/tree/main/examples/rust-jni-demo) | Embedding in Spring Boot: `jni_apps!` multi-app routing (`_default` + `admin`, one OpenAPI file per app), urlencoded forms, Latin-1 header round-trips, `ConnectInfo` / scheme forwarding, streaming + `text/event-stream` responses, and `.serve(addr)` standalone mode (`main.rs`); the Java side lives in `java/` |
| [`testkit`](https://github.com/dev-five-git/vespera/tree/main/examples/testkit) | The tiny in-process (`tower::oneshot`) test client the examples' tests use |

---

## Contributing

```bash
git clone https://github.com/dev-five-git/vespera.git
cd vespera

# Build & test
cargo build
cargo test --workspace

# Lint gates (also enforced in CI: fmt, clippy, oxlint)
bun install --frozen-lockfile
bun run lint

# Supply-chain check (cargo install cargo-deny --locked)
cargo deny check

# Run example
cd examples/axum-example
cargo run
# → http://localhost:3000/docs
```

See [SKILL.md](https://github.com/dev-five-git/vespera/blob/main/SKILL.md) for development guidelines and architecture details.

---

## Comparison

### vs. utoipa

- **Vespera**: Zero-config, file-based routing, compile-time generation
- **utoipa**: Manual annotations, more control, works with any router

### vs. aide

- **Vespera**: Automatic discovery, built-in Swagger UI
- **aide**: More flexible, supports multiple doc formats

### vs. paperclip

- **Vespera**: Axum-first, modern OpenAPI 3.1
- **paperclip**: Actix-focused, OpenAPI 2.0/3.0

---

## Security

Report vulnerabilities privately — see [SECURITY.md](https://github.com/dev-five-git/vespera/blob/main/SECURITY.md). Releases
carry signed GitHub build-provenance and CycloneDX SBOM attestations; verify a
downloaded artifact with:

```bash
gh attestation verify vespera-<version>.crate --repo dev-five-git/vespera
gh attestation verify vespera-bridge-<version>.jar --repo dev-five-git/vespera \
  --predicate-type https://cyclonedx.org/bom
```

---

## License

Apache-2.0

---

## Acknowledgments

Inspired by [FastAPI](https://fastapi.tiangolo.com/)'s developer experience and [Next.js](https://nextjs.org/)'s file-based routing.
