---
name: vespera
description: Build APIs with Vespera - FastAPI-like DX for Rust/Axum. Covers route handlers, Schema derivation, and OpenAPI generation.
---

# Vespera Usage Guide

Vespera = FastAPI DX for Rust. Zero-config OpenAPI 3.1 generation via compile-time macro scanning.

## API Naming Contract (MANDATORY)

API fields and query params are camelCase; ERD columns stay snake_case; drafts carry both (name + column).
For example, the API field `imageUrl` maps to the ERD column `image_url`.
Request, response and query structs must use `#[serde(rename_all = "camelCase")]`;
use `rename_all = "camelCase"` with `schema_type!` as well. Keep multipart
`#[form_data(field_name = "imageUrl")]` aligned with the same wire name.
Different casing is a contract violation, not an equivalent spelling.

## Quick Start

Dependencies: `vespera` (the only Vespera crate you depend on; axum is re-exported
as `vespera::axum`), plus `garde` (for `Validate`), `serde` (derive) and `tokio`
(`#[tokio::main]`).

```rust
use vespera::{vespera, Serve, Schema, Validated, axum::Json};
use vespera::axum::extract::Path;
use serde::{Deserialize, Serialize};
use garde::Validate;

// 1. Custom types — derive Schema for OpenAPI inclusion.
//    Add `garde::Validate` to opt into 422 validation.
#[derive(Serialize, Deserialize, Schema, Validate)]
pub struct CreateUser {
    #[garde(length(min = 3, max = 32))]
    pub name: String,
    #[garde(email)]
    pub email: String,
}

// 2. Route handlers — MUST be `pub async fn`.
#[vespera::route(get, path = "/{id}", tags = ["users"])]
pub async fn get_user(Path(id): Path<u32>) -> Json<CreateUser> {
    Json(CreateUser { name: format!("user{id}"), email: format!("user{id}@example.com") })
}

// 3. Validated extractor → automatic 422 on bad input.
#[vespera::route(post, tags = ["users"])]
pub async fn create_user(
    Validated(Json(req)): Validated<Json<CreateUser>>,
) -> Json<&'static str> {
    // `req` already passed validation. Failures never reach here.
    Json("ok")
}

// 4. Main — one-liner `.serve()` from the `Serve` extension trait.
#[tokio::main]
async fn main() -> std::io::Result<()> {
    vespera!(
        openapi  = "openapi.json", // writes file at compile time
        title    = "My API",
        version  = "1.0.0",
        license  = "MIT",          // info.license (SPDX; exclusive with license_url); also
                                   // description, summary, terms_of_service,
                                   // contact_{name,url,email}. A non-SPDX license uses
                                   // license_name + license_url instead of license
        docs_url = "/docs",        // Swagger UI (pinned + SRI-checked assets)
        redoc_url = "/redoc",      // ReDoc alternative
        spec_url = "/openapi.json" // raw spec as application/json
    )
    .serve("0.0.0.0:3000")
    .await
}
```

---

## Request Validation (`Validated<T>` → `422`)

Wrap any extractor with `Validated<...>` to enforce `garde::Validate` **before**
the handler runs. Vespera converts validation failures into a canonical
`422 Unprocessable Entity` response — no per-handler error mapping.

```rust
use vespera::{Validated, axum::Json};

#[vespera::route(post)]
pub async fn create(
    Validated(Json(req)): Validated<Json<CreateUser>>,
) -> Json<&'static str> {
    Json("ok")
}
```

**Response on validation failure (status `422`, content-type `application/json`):**

```json
{
  "errors": [
    { "path": "name",  "message": "length is lower than 3" },
    { "path": "email", "message": "not a valid email" }
  ]
}
```

### Supported wrappers

| Wrapper | Validates |
|---|---|
| `Validated<Json<T>>` | JSON body |
| `Validated<Form<T>>` | URL-encoded form body |
| `Validated<Query<T>>` | URL query string |
| `Validated<Path<T>>` | Path parameters |

### Requirements

- `T` (or the inner type of `Json<T>`, `Form<T>`, …) must implement
  `garde::Validate<Context = ()>`.
- Derive `garde::Validate` and annotate fields with `#[garde(...)]` rules
  (`length`, `email`, `range`, `pattern`, custom, …).
- Vespera's `#[derive(Schema)]` continues to drive the OpenAPI spec — the two
  derives compose cleanly on the same struct, and `#[derive(Schema)]`
  maps these `#[garde(...)]` rules to JSON Schema keywords:
  `length(chars, ..)` → `minLength`/`maxLength` (default byte-mode string
  `length` only maps `min = 1`), `length` on `Vec`/maps → `minItems`/
  `minProperties`…, `range` → `minimum`/`maximum`, `email`/`url`/`ipv4`/
  `ipv6`/`ip` → `format` (`ip` = `anyOf`; `format` is annotation-only under
  OpenAPI 3.1, so schema validators do not enforce it, but garde still does),
  `pattern`/`prefix`/`suffix`/
  `contains`/`ascii` → `pattern` (+`allOf`), `inner(..)` → `items`, `required` on
  an `Option` → `required` and not nullable in requests (responses keep `null`).
  Explicit `#[schema(...)]` keywords win. Not documented: `alphanumeric`,
  `custom`, `matches`, `credit_card`, `phone_number`, `dive`, `if`, consts.
  `Query<T>` / `Path<T>` struct parameters carry the same constraints.
- Or skip garde entirely: a runtime `#[schema(...)]` rule (`min_length`,
  `format = "email"`, …) makes `#[derive(Schema)]` generate the impl. A
  rule-less struct or an enum has none, so `Validated<Json<T>>` with it fails at
  the argument with `` `T` cannot be validated by `Validated` / `ValidatedWith` ``.
- Any `Validated` / `ValidatedWith` argument documents the `422` response,
  even after a plain `Path<T>` argument.

### Context-aware validation (`ValidatedWith<C, T>`)

For `#[garde(context(C))]` rules, use `ValidatedWith<C, T>`. The context is
borrowed from the router state via `vespera::ValidationContext<C>`. A state of
type `C` implements this automatically; otherwise implement it for your state:

```rust
impl vespera::ValidationContext<TagPolicy> for Arc<AppState> {
    fn validation_context(&self) -> &TagPolicy { &self.tag_policy }
}

#[vespera::route(post)]
pub async fn create(post: ValidatedWith<TagPolicy, Json<TaggedPost>>) -> &'static str {
    let Json(_post) = post.into_inner(); // a two-field tuple whose PhantomData field is private, so destructure with into_inner() or go through Deref
    "ok"
}
```

The spec documents the same body, parameters and `422` as for `Validated`.

### JNI / Binary wire integration

When a `Validated` rejection crosses the JNI boundary, the JSON envelope
(`{"errors":[...]}`) is **hoisted** into the binary wire-format header as
`"validation_errors": [...]`. Java decoders inspect the field directly
without re-parsing the body. See
`crates/vespera/tests/jni_validation.rs` for the pinned contract.

---

## One-Liner Server Startup (`Serve`)

`vespera::Serve` is an extension trait on `axum::Router`. It replaces the
standard `TcpListener::bind` + `axum::serve(...)` dance with a single chained
call:

```rust
use vespera::{vespera, Serve};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    vespera!(title = "My API")
        .serve("0.0.0.0:3000")
        .await
}
```

- `addr` accepts anything `tokio::net::ToSocketAddrs` accepts — strings
  (`"0.0.0.0:3000"`), tuples (`("127.0.0.1", 8080)`), `SocketAddr`, etc.
- Works on **any** `axum::Router`, including the output of `Router::merge`,
  `Router::nest`, or `vespera!(...)` itself.
- Returns `std::io::Result<()>` — propagate with `?` from `main`.
- Handlers can extract `ConnectInfo<SocketAddr>` (the router is served with
  `into_make_service_with_connect_info`).
- `.serve_with_graceful_shutdown(addr, signal)` stops accepting connections
  once `signal` resolves and waits for in-flight requests (with the `cron`
  feature it also stops the cron scheduler; see below).
- `.serve_listener(listener)` / `.serve_listener_with_graceful_shutdown(listener, signal)`
  serve a `tokio::net::TcpListener` you already bound (port `0` in tests — read
  `listener.local_addr()` first, no bind-drop-rebind race — or a socket tuned
  with `tokio::net::TcpSocket`). Custom `Serve` implementors must provide them
  (added in 0.8).

```rust
let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
println!("listening on {}", listener.local_addr()?);
vespera!(title = "My API").serve_listener(listener).await
```

---

## Cron Jobs (`#[vespera::cron]`)

Feature `cron`. Put the attribute on any `pub async fn` with **no
parameters** that returns `()` and is neither generic nor `unsafe`, in any
module of the crate (a free function, not an associated fn or a fn nested in
another fn's body); each of these is a compile error otherwise. A job that can
fail handles (or logs) its error itself: `-> Result<..>` is rejected.
`vespera!()` discovers and starts it once per process. Expressions have 6 fields (`sec min hour day month weekday`,
optional trailing year) and are validated at compile time.

```rust
#[vespera::cron("0 */5 * * * *")]                       // UTC (default)
pub async fn cleanup() {}

#[vespera::cron("0 0 9 * * Mon-Fri", tz = "Asia/Seoul")] // needs feature `cron-tz`
pub async fn morning_report() {}

#[vespera::cron("0 * * * * *", overlap = "skip")]       // no self-overlap
pub async fn reindex() {}
```

- **Time zone:** UTC unless `tz = "Area/City"` (IANA, case-sensitive, checked
  at compile time). `tz` requires `features = ["cron", "cron-tz"]`; without
  `cron-tz` it is a compile error.
- **Overlap:** default `"allow"` (a slow run may overlap the next one);
  `"skip"` skips and logs a tick while the previous run is still going.
- **Panics:** logged via `tracing` (target `vespera::cron`, ERROR) with the `tracing` feature, otherwise to stderr; the schedule keeps going.
- **Shutdown:** `vespera::cron::shutdown()` stops new runs (process-wide,
  permanent); `vespera::cron::shutdown_and_wait(timeout).await` also waits for
  in-flight runs. `serve_with_graceful_shutdown` calls both (10 s grace).

---

## MCP Tools (`#[vespera::route(.., mcp)]`)

Feature `mcp`. A flagged route is a REST endpoint and a tool of an MCP server:

```rust
/// Get a user by ID
#[vespera::route(get, path = "/{id}", mcp)]        // tool `get_user`
pub async fn get_user(Path(id): Path<u32>) -> Json<User> { /* ... */ }

#[vespera::route(post, mcp = "create_user")]       // named (A-Z a-z 0-9 _ - ., up to 128)
pub async fn create(Validated(Json(req)): Validated<Json<CreateUser>>) -> Json<User> { /* ... */ }

let app = vespera!(title = "My API").with_state(state).layer(auth);
let app = vespera::mcp(app, "/mcp");               // LAST: after with_state and layer
```

- **Name** = `mcp = "..."` or the operationId; **description** = the doc comment:
  write it for the model that picks the tool.
- **Arguments** = path and query parameters, and the request body as `body`.
  Header and cookie parameters are none: a call has the headers of the MCP request.
- **A call is a request** through the whole app: state, layers, extractors and
  `Validated` apply. A failure is told to the model with its status and body; a
  `401` (or `403` with `WWW-Authenticate`) is answered to the client.
- **Compile errors:** the flag without the feature, a multipart / binary request
  body, a `text/event-stream` response, a WebSocket, two tools of one name.
- A path rule in front of the app (nginx, Spring Security) sees `POST /mcp` only.
- `vespera::McpConfig::new("/mcp").allow_origin("https://app.example.com")` lets a
  web page use the server; without it a request with an `Origin` header is refused.

### Events (feature `mcp-events`)

Tells subscribed AI clients by signed webhook when something happens:

```rust
/// A task was assigned to you.                     // the description a client reads
#[derive(Serialize, Schema)]
pub struct TaskAssigned { key: String, project_id: Uuid }

impl Event for TaskAssigned {
    const NAME: &'static str = "task.assigned";
    type Arguments = TaskFilter;                    // `Deserialize + Schema` struct, or `()`
    fn matches(&self, filter: &TaskFilter) -> bool { /* ... */ }
}

let events = Events::new(vespera::mcp_events![TaskAssigned(TaskFilter)], store);
let app = vespera!().merge(mcp_events::subscriber(who)).layer(auth).with_state(state);
let app = vespera::mcp(app, McpConfig::new("/mcp").events(events));
```

- `who` is a handler returning `Principal` (or a `Result` with one), behind the layers.
- `events.emit([user_id], Occurrence { id, at, event })` **after the commit**, and only to
  users who may know of it. `id` is stable: the same for the same occurrence.
- `store` implements `Store` (`put`, `remove`, `of`) over the database; `MemoryStore` is for
  tests. The JSON of a `Subscription` holds a signing secret: encrypt it.
- Waiting retries are in memory and lost at a restart: clients must still reconcile.
- `events.revoke(principal)` when a user loses access; `allow_loopback()` exists in debug
  builds only (tests).
- The modules of the event types have to be declared above the one that calls
  `mcp_events!`.

---

## WebSockets (`WebSocketUpgrade`)

Feature `ws` turns on `vespera::axum::extract::ws`:

```rust
use vespera::axum::{extract::ws::{Message, WebSocketUpgrade}, response::Response};

/// Send every text message back
#[vespera::route(get, path = "/echo")]             // a WebSocket is always a `get` route
pub async fn echo(ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(|mut socket| async move {
        while let Some(Ok(message)) = socket.recv().await {
            let Message::Text(text) = message else { continue };
            if socket.send(Message::Text(text)).await.is_err() { break; }
        }
    })
}
```

- Documented as a `GET` with a `101` response. Describe the messages in the doc
  comment: OpenAPI has no place for them.
- Other extractors and layers work as on any route. Refuse a client by returning a
  response (`401`) instead of `ws.on_upgrade(..)`.
- **Compare the `Origin` header** before trusting a cookie: CORS does not apply.
- A graceful shutdown does not wait for open WebSockets.
- Test over a real listener with a client (`tokio-tungstenite`): a request without a
  connection (`oneshot`, the C ABI) gets a `426`.
- Spring Boot passes WebSockets on with `features = ["jni", "ws"]`; no Java code.
  Pages of another origin get a `403` there unless
  `vespera.bridge.websocket.allowed-origins` names them.
- **Compile errors:** any method but `get`, a `status = N`, the `mcp` flag.

---

## Type Mapping Reference

| Rust Type | OpenAPI Schema | Notes |
|-----------|----------------|-------|
| `String`, `&str` | `string` | |
| `i8`-`i128`, `u8`-`u128` | `integer` | |
| `f32`, `f64` | `number` | |
| `bool` | `boolean` | |
| `Vec<T>` | `array` + items | |
| `BTreeSet<T>`, `HashSet<T>` | `array` + items; `uniqueItems: true` in responses only | Set types. Request views omit `uniqueItems`: serde reads a duplicate and drops it |
| `Option<T>` | T, nullable | Required in responses (serde writes `null`), optional in request bodies |
| `HashMap<K,V>` | `object` + additionalProperties | `propertyNames` for a key that is not just any string: integers, `bool`, `char`, `Uuid`, dates, unit enums, newtypes of these |
| `Uuid` | `string` + `format: uuid` | |
| `Decimal` | `string` + `format: decimal` | |
| `NaiveDate` | `string` + `format: date` | |
| `NaiveTime`, `NaiveDateTime`, bare sea-orm `DateTime` / `Time` | `string` | No offset, so no `time` / `date-time` format (RFC 3339 requires one) |
| `PrimitiveDateTime`, `OffsetDateTime`, `time::Date`, `time::Time` | `string` (no `format`) — always, whatever the crate's features. Correct only with the `time` crate's `serde-human-readable` feature; without it the wire is an array of numbers (its tuple encoding) | The `time` crate's own encoding, not RFC 3339. For the other shape, use `#[schema(value_type = ..)]` or `#[serde(with = ..)]` |
| `DateTime<Tz>`, `DateTimeWithTimeZone`, `DateTimeUtc`, `DateTimeLocal` | `string` + `format: date-time` | |
| `FieldData<NamedTempFile>` | `string` + `format: binary` | File upload field; any other `FieldData<T>` is documented as its `T` |
| `Ipv4Addr` / `Ipv6Addr` | `string` + `format: ipv4` / `ipv6` | |
| `IpAddr`, `SocketAddr` (+`V4`/`V6`), `PathBuf`, `Box<Path>` | `string` | serde writes them as strings |
| `PhantomData<T>` | `null` | A request must have the key; `#[serde(skip)]` leaves it out |
| `url::Url` | `string` + `format: uri` | |
| `serde_json::Value`, SeaORM `Json` / `JsonValue` | `{}` | Any JSON value (a `Json<T>` with a type argument is axum's wrapper) |
| field `#[schema(value_type = T)]` | `T`'s schema | Use with `#[serde(with = ..)]` etc. |
| field `#[serde(with / serialize_with / deserialize_with)]` without `value_type` | Three-way rule, per side the codec applies to: (1) a well-known codec (chrono `ts_*`, `time` rfc3339 / iso8601 / timestamp, `humantime_serde`, `serde_with` `display_fromstr`, `serde_bytes`) documents the shape it writes / reads; (2) a string type (`String`, `&str`, `Cow<str>`, `Box<str>`, `Arc<str>`, or an `Option` of one) is a `string`; (3) any other codec is a compile error on the `#[serde(..)]` attribute | Add `#[schema(value_type = T)]` to document the field as `T`, or `#[schema(any)]` for `{}`. The compile error is a 0.x minor change (see the CHANGELOG "Serde codecs" entry) |
| container `#[serde(into = "T")]` / `from` / `try_from` | `T` for responses / requests | Other direction keeps the fields (`{Name}Input`); container `#[schema(value_type = T)]` = both |
| `std::time::Duration` | `object` `{secs, nanos}` | serde's std shape; request views are `anyOf` that object or a `[secs, nanos]` array; bare `Duration` (no crate path) and other qualified `Duration`s (`time::`) → `{}` (bare one with a description) |
| `chrono::Duration` / `chrono::TimeDelta` (qualified) | `array` `[secs: int64, nanos: int32]` | chrono's serde tuple, `0 <= nanos < 1e9` |
| `()` | empty response | `200` without `content` (use `status = 204` for No Content) |
| Custom struct | `$ref` | Must derive Schema |
| `type` alias of the crate | The type it stands for | An alias of another crate is a compile error in a field: write the type out |

## Extractor Mapping Reference

| Axum Extractor | OpenAPI Location | Notes |
|----------------|------------------|-------|
| `Path<T>` | path parameter | T can be tuple or struct (struct fields matched by serde name); `{*rest}` → `{rest}`; a tuple longer than the route's params (nest prefix) is aligned from the end; `file-{name}` ok, `{name}.png` is a compile error |
| `Query<T>` | query parameters | Struct fields become params; skip/flatten honoured; `Vec<T>` → `style: form, explode: true` |
| `Json<T>` | requestBody | application/json |
| `Form<T>` | requestBody; query parameters on `GET` / `HEAD` | application/x-www-form-urlencoded; on `GET` / `HEAD` axum reads the query string, so the fields become query params |
| `TypedMultipart<T>` | requestBody | multipart/form-data — typed with schema |
| `Multipart` | requestBody | multipart/form-data — untyped, generic object |
| `Option<Json<T>>` | requestBody | `required: false` |
| `Bytes` / `Body` | requestBody | application/octet-stream binary |
| `State<T>` | **ignored** | Internal, not API |
| `Extension<T>` | **ignored** | Internal, not API |
| `TypedHeader<T>` | header parameter | Named after `T`, never the binding: known `headers::*` wire name (`UserAgent` → `User-Agent`), else `T` in kebab-case (`XRequestId` → `x-request-id`); `Authorization` / `Accept` / `Content-Type` omitted |
| `Result<E, Rejection>` | same as `E` | still required; handler gets the rejection |
| `WebSocketUpgrade` | `101` response instead of the `200` | feature `ws`; behind a `Result` the `200` stays beside it |
| `HeaderMap` | **ignored** | Too dynamic |

`TypedMultipart<T>`, `#[derive(Multipart)]` and `schema_type!(..., multipart)` need
the `multipart` feature. It is on by default; with `default-features = false`
add `features = ["multipart"]` (without it `#[derive(Multipart)]` is a compile
error naming the feature).

---

## Security Schemes & OAuth2 Scopes

```rust
vespera!(
    security_schemes = [
        { name = "bearerAuth", type = "http", scheme = "bearer" },
        { name = "oauth2", type = "oauth2", flows = {
            client_credentials = {
                token_url = "https://auth.example.com/token",
                scopes = { "read:users" = "Read users" },
            },
        } },
        { name = "oidc", type = "openIdConnect",
          open_id_connect_url = "https://auth.example.com/.well-known/openid-configuration" }
    ],
)

#[vespera::route(get, security = ["bearerAuth"])]                       // no scopes
#[vespera::route(get, security = [("oauth2", ["read:users"])])]         // → [{"oauth2":["read:users"]}]
#[vespera::route(get, security = [["apiKey", ("oauth2", ["read:users"])]])] // AND group
#[vespera::route(get, security = [])]                                   // explicitly public
```

- Flows: `implicit` (`authorization_url`), `password` / `client_credentials`
  (`token_url`), `authorization_code` (both); `refresh_url` optional.
- Compile errors: unknown scheme, `oauth2` without `flows`, missing flow URL,
  a scope no flow of that `oauth2` scheme declares.
- Runtime (feature `inprocess`): `principal.require_scopes(&["read:users"])?`
  → `403` + `WWW-Authenticate: Bearer error="insufficient_scope", scope="read:users"`
  (the `scope` parameter lists the required scopes the principal lacks, in
  the order passed; scopes it already holds are left out).

---

## Route Handler Requirements

```rust
// ❌ Private fn with #[route] - compile error ("function must be public")
#[route(path = "/users")]
async fn get_users() -> Json<Vec<User>> { ... }

// ❌ Non-async fn with #[route] - compile error ("function must be async")
#[route(path = "/users")]
pub fn get_users() -> Json<Vec<User>> { ... }

// ✅ Must be pub async fn
#[route(path = "/users")]
pub async fn get_users() -> Json<Vec<User>> { ... }

// A fn WITHOUT #[route] is not a route at all, whatever its visibility or asyncness.
```

---

## File Structure → URL Mapping

```
src/routes/
├── mod.rs           → /              (root routes)
├── users.rs         → /users
├── posts.rs         → /posts
└── admin/
    ├── mod.rs       → /admin
    └── stats.rs     → /admin/stats
```

Only files under the scanned folder are discovered. A `#[route]` function in any
other file (e.g. `src/handlers.rs`) is a plain handler: it is not mounted or
documented, so mount it yourself.

Handler path is: `{file_path} + {#[route] path}`

```rust
// In src/routes/users.rs
#[vespera::route(get, path = "/{id}")]
pub async fn get_user(...) // → GET /users/{id}
```

---

## Serde Integration

Vespera respects serde attributes:

```rust
#[derive(Serialize, Deserialize, Schema)]
#[serde(rename_all = "camelCase")]  // ✅ Respected in schema
pub struct UserResponse {
    user_id: u32,        // → "userId" in JSON Schema
    
    #[serde(rename = "fullName")]  // ✅ Respected
    name: String,        // → "fullName" in JSON Schema
    
    #[serde(default)]    // ✅ Optional in request bodies (`UserResponseInput`, see below)
    bio: Option<String>,
    
    #[serde(skip)]       // ✅ Excluded from schema
    internal_id: u64,
}
```

---

## Debugging Tips

### Schema Not Appearing

1. Check `#[derive(Schema)]` on the type
2. Check type is used in a route handler's input/output
3. Check for generic types - all type params need Schema

```rust
// Generic types need Schema on all params
#[derive(Schema)]
struct Paginated<T: Schema> {  // T must also derive Schema
    items: Vec<T>,
    total: u32,
}
```

### Macro Expansion

```bash
# See what vespera! generates
cargo expand

# Validate OpenAPI output
npx @apidevtools/swagger-cli validate openapi.json
```

---

## Environment Variables

| Variable | Purpose | Default |
|----------|---------|---------|
| `VESPERA_DIR` | Route folder name | `routes` |
| `VESPERA_OPENAPI` | OpenAPI output path | none |
| `VESPERA_TITLE` | API title | `API` |
| `VESPERA_VERSION` | API version | `CARGO_PKG_VERSION` |
| `VESPERA_DOCS_URL` | Swagger UI path | none |
| `VESPERA_REDOC_URL` | ReDoc path | none |
| `VESPERA_SPEC_URL` | Raw OpenAPI JSON path (`application/json`) | none |
| `VESPERA_SERVER_URL` | Server URL | none (`servers` omitted → same origin) |
| `VESPERA_SERVER_DESCRIPTION` | Description of the `VESPERA_SERVER_URL` server (ignored without it) | none |
| `VESPERA_TARGET_DIR` | Override the directory of vespera's build cache (relative: against the workspace root) | the target directory of the running cargo build |

Every variable in this table treats a value that is set but empty as unset.

---

## schema_type! Macro (RECOMMENDED)

> **ALWAYS prefer `schema_type!` over manually defining request/response structs.**
> 
> Benefits:
> - Single source of truth (your model)
> - Auto-generated `From` impl for easy conversion (sources without relation fields; a SeaORM source with relations gets an async `from_model` instead)
> - Automatic type resolution (enums, custom types → absolute paths)
> - SeaORM relation support (HasOne, BelongsTo, HasMany)
> - No manual field synchronization

### Best Practices

| DO | DON'T |
|----|-------|
| Use `pick` to select only needed fields | Define manual structs that duplicate Model fields |
| Use `omit` to exclude sensitive fields | Use `name` parameter unnecessarily |
| Use full `crate::models::...` paths | Rely on implicit module resolution |
| Define schema near route handlers | Scatter schemas across unrelated files |

**Primary Parameters (USE THESE):**
- `pick = [...]` - Allowlist: include ONLY these fields
- `omit = [...]` - Denylist: exclude these fields
- `omit_default` - Auto-omit fields with DB defaults (auto-increment primary_key, default_value, default_expr)

**Advanced Parameters (USE SPARINGLY):**
- `partial` - For PATCH endpoints only
- `rename` - Only when API naming differs from model
- `add` - Only when truly new fields needed (breaks `From` impl)
- `name` - **AVOID** unless same-file Model reference (see below)

### Why Not Manual Structs?

```rust
// ❌ BAD: Manual struct definition - requires sync with Model
#[derive(Serialize, Deserialize, Schema)]
pub struct UserResponse {
    pub id: i32,
    pub name: String,
    pub email: String,
    // Forgot to add new field? Schema out of sync!
}

// ✅ GOOD: Derive from Model - always in sync
schema_type!(UserResponse from crate::models::user::Model, omit = ["password_hash"]);
```

### Basic Syntax

```rust
// Pick specific fields
schema_type!(CreateUserRequest from crate::models::user::Model, pick = ["name", "email"]);

// Omit specific fields
schema_type!(UserResponse from crate::models::user::Model, omit = ["password_hash", "internal_id"]);

// Add new fields (NOTE: no From impl generated when using add)
schema_type!(UpdateUserRequest from crate::models::user::Model, pick = ["name"], add = [("id": i32)]);

// Rename Rust fields; the JSON key stays `id`
schema_type!(UserDTO from crate::models::user::Model, rename = [("id", "user_id")]);

// Partial updates (all fields become Option<T>)
schema_type!(UserPatch from crate::models::user::Model, partial);

// Partial updates (specific fields only)
schema_type!(UserContactPatch from crate::models::user::Model, partial = ["name", "email"]);

// Auto-omit fields with DB defaults (auto-increment primary_key, default_value = "...", default_expr = "...")
schema_type!(CreatePostRequest from crate::models::post::Model, omit_default);

// Combine omit_default with add
schema_type!(CreateItemRequest from crate::models::item::Model, omit_default, add = [("tags": Vec<String>)]);

// Custom serde rename strategy: only for a documented external wire format;
// API DTOs stay camelCase (see the API Naming Contract)
schema_type!(UserSnakeCase from crate::models::user::Model, rename_all = "snake_case");

// Custom OpenAPI schema name
schema_type!(Schema from Model, name = "UserSchema");

// Skip Schema derive (won't appear in OpenAPI)
schema_type!(InternalDTO from Model, ignore);

// Disable Clone derive
schema_type!(LargeResponse from SomeType, clone = false);
```

### Same-File Model Reference (When to Use `name`)

> **The `name` parameter is ONLY needed for same-file Model references.**
> For cross-file references, use full paths and descriptive struct names instead.

When defining Schema in the same file as Model (common for SeaORM entities):

```rust
// In src/models/user.rs
use serde::{Deserialize, Serialize};

pub struct Model {
    pub id: i32,
    pub name: String,
    pub status: UserStatus,  // Custom enum - auto-resolved to absolute path
}

// The generated type derives Clone, Serialize, Deserialize and Schema: so must
// the types of its fields.
#[derive(Clone, Serialize, Deserialize, vespera::Schema)]
pub enum UserStatus { Active, Inactive }

// ✅ CORRECT: Same-file reference - use `name` for OpenAPI schema name
vespera::schema_type!(Schema from Model, name = "UserSchema");

// ❌ WRONG: Using `name` for cross-file reference
// schema_type!(Schema from crate::models::user::Model, name = "UserResponse");
// ✅ CORRECT: Use descriptive struct name instead
// schema_type!(UserResponse from crate::models::user::Model, omit = ["password"]);
```

**Why avoid `name` for cross-file references?**
- The struct name itself becomes the OpenAPI schema name
- `UserResponse` is clearer than `Schema` with `name = "UserResponse"`
- Less parameters = less complexity

### Cross-File References

Reference structs from other files using full module paths:

```rust
// In src/routes/users.rs
use vespera::schema_type;

// Reference model from src/models/user.rs
schema_type!(CreateUserRequest from crate::models::user::Model, pick = ["name", "email"]);
```

The macro reads the source file at compile time - no special annotations needed on the source struct.

### Auto-Generated From Impl

When `add` is NOT used and the new type keeps no relation fields (and every source field is readable from the call site), `schema_type!` generates a `From` impl for easy conversion:

```rust
// This:
schema_type!(UserResponse from crate::models::user::Model, omit = ["password_hash"]);

// Generates:
pub struct UserResponse { id, name, email, created_at }

impl From<crate::models::user::Model> for UserResponse {
    fn from(source: crate::models::user::Model) -> Self {
        Self { id: source.id, name: source.name, ... }
    }
}

// Usage:
let model: Model = db.find_user(id).await?;
Json(model.into())  // Easy conversion!
```

**Note:** `From` is NOT generated when `add` is used (can't auto-populate added fields), or when the new type keeps relation fields (HasOne / BelongsTo, a `pick`ed HasMany). From a SeaORM model such a type gets instead `async fn from_model(model, db: &DatabaseConnection) -> Result<Self, DbErr>`, which loads the relations: `MemoResponse::from_model(model, &db).await?`.

### Parameters

**Recommended (Primary):**

| Parameter | Description | Example |
|-----------|-------------|---------|
| `pick` | Include only these fields | `pick = ["name", "email"]` |
| `omit` | Exclude these fields | `omit = ["password"]` |
| `omit_default` | Auto-omit fields with DB defaults | `omit_default` (bare keyword) |

**Situational (Use When Needed):**

| Parameter | Description | When to Use |
|-----------|-------------|-------------|
| `partial` | Make fields optional | PATCH endpoints only |
| `rename` | Rename fields | API naming differs from model |
| `rename_all` | Serde rename strategy | `"camelCase"` for API DTOs; another casing only for a documented external wire format |
| `add` | Add new fields | New fields not in model (breaks `From` impl) |
| `multipart` | Derive `Multipart` | Multipart form-data endpoints |

**Avoid (Special Cases Only):**

| Parameter | Description | When to Use |
|-----------|-------------|-------------|
| `name` | Custom OpenAPI schema name | **Same-file Model reference only** |
| `ignore` | Skip Schema derive | Internal DTOs not for OpenAPI |
| `clone` | Control Clone derive | Large structs where Clone is expensive |

### SeaORM Integration (RECOMMENDED)

`schema_type!` has first-class SeaORM support with automatic relation handling:

```rust
// src/models/memo.rs
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[sea_orm::model]
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "memo")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub title: String,
    pub user_id: i32,
    pub status: MemoStatus,                      // Custom enum
    pub created_at: DateTimeWithTimeZone,        // → chrono::DateTime<FixedOffset>
    #[sea_orm(belongs_to, from = "user_id", to = "id")]
    pub user: BelongsTo<super::user::Entity>,    // → Box<UserSchema>
    #[sea_orm(has_many)]
    pub comments: HasMany<super::comment::Entity>, // → left out unless picked
}

#[derive(
    Clone, Debug, PartialEq, EnumIter, DeriveActiveEnum, Serialize, Deserialize, vespera::Schema,
)]
#[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "memo_status")]
pub enum MemoStatus {
    #[sea_orm(string_value = "draft")]
    Draft,
    #[sea_orm(string_value = "published")]
    Published,
    #[sea_orm(string_value = "archived")]
    Archived,
}

// Generates Schema with proper types - no imports needed!
vespera::schema_type!(Schema from Model, name = "MemoSchema");

impl ActiveModelBehavior for ActiveModel {}
```

**Automatic Type Conversions:**

| SeaORM Type | Generated Type | Notes |
|-------------|---------------|-------|
| `HasOne<Entity>` / `BelongsTo<Entity>` | `Box<Schema>` or `Option<Box<Schema>>` | Optional when there may be no related row: the key column (`from = ".."`) is an `Option`, the key is on the other table (`has_one`), or the field is a `BelongsTo<Option<Entity>>` |
| `HasMany<Entity>` | `Vec` of the entity's columns, without its own relations | Only when `pick`ed; excluded otherwise |
| `DateTimeWithTimeZone` | `vespera::chrono::DateTime<FixedOffset>` | No SeaORM import needed |
| Custom enums | `crate::module::EnumName` | Auto-resolved to absolute path |

**Circular Reference Handling:** Automatically detected and handled by inlining fields.

**Database Defaults in OpenAPI:** Fields with `#[sea_orm(default_value = "...")]` or `#[sea_orm(default_expr = "...")]`, and an auto-increment primary key (the single primary key of a non-`String` / non-`Uuid` type, or one marked `auto_increment = true`; a `String` / `Uuid` or composite key gets none), automatically get `default` values in the generated OpenAPI schema. SQL functions like `NOW()` and `gen_random_uuid()` are mapped to type-appropriate defaults.

**Required Logic:** the response view requires every field serde writes (`Option<T>` included — it is written as `null`, with a nullable type); `skip_serializing_if` fields are not required (with `Option::is_none` / `#[skip_serializing_none]` the type is also not nullable — `null` is never written) and `skip_serializing` fields are absent. Request views make `Option<T>` and `#[serde(default)]` fields optional.

**Request views (`{Name}Input`):** when serde reads a type differently than it writes it (`#[serde(default)]` on a field or the container, one-sided `skip_deserializing` / `skip_serializing`, `rename(deserialize = ..)` / `rename_all(deserialize = ..)` differing from the serialize side, a container `into` / `from` / `try_from` documented through a different type per direction, a `with` / `serialize_with` / `deserialize_with` codec whose documented shape differs between the two sides (a well-known or string codec documents its shape on the side it changes, so the request view differs only when the response and request shapes differ; see the serde table row above), an `Option<T>` field (required and nullable in responses, optional in requests; required in both when a custom deserializer reads it), a `HashSet` / `BTreeSet` (`uniqueItems` is response-only), a `Decimal` (request also accepts a JSON number), a `std::time::Duration` (request also accepts a `[secs, nanos]` array), or a field type that itself has an input view), request bodies (`Json` / `Form` / `TypedMultipart`) reference an extra `{Name}Input` component: defaulted fields are optional, `skip_deserializing` fields are absent, keys use the deserialize name. `{Name}` stays the response view. Nothing extra is emitted when both views are identical or no request body uses the type; a type only request bodies reach (no response, directly or transitively) keeps its name — `{Name}` is then its request view, no `{Name}Input`. `#[schema(name = "X")]` gives `XInput`; if that name is taken, `XInput2`, `XInput3`, ….

### Same-File Relation Adapters

When a route file defines a local response DTO for a relation, Vespera can preserve unchanged handler code while still generating the right OpenAPI.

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

Ok(ArticleResponse {
    user: user.into(),
    category: category.into(),
    article_review_users,
    ..Default::default() // the remaining fields; list them instead if the struct has no Default
})
```

Rules:

- Only applies to single-value relations (`HasOne` / `BelongsTo`)
- Must be opted in explicitly with `relation_adapters = [("field", AdapterStruct)]`
- The adapter struct name is used verbatim; Vespera does not infer adapter names by convention
- Entries naming a missing, repeated, excluded or non-`HasOne`/`BelongsTo` field are compile errors
- Missing explicitly named adapter structs are compile errors
- Vespera generates local compile adapters so `Option<Model>.into()` works without changing the route
- OpenAPI references the adapter DTO's own schema (`UserInArticle`, `CategoryInArticle`), honoring any `#[schema(name = "...")]` override
- Single-value relations not listed in `relation_adapters` keep the default base-schema relation type
- `HasMany` relations remain excluded by default unless explicitly `pick`ed (`add` does not include them)

### Complete Example

```rust
// ============================================
// src/models/user.rs (SeaORM entity)
// ============================================
use sea_orm::entity::prelude::*;

#[sea_orm::model]
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "users")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub name: String,
    pub email: String,
    pub password_hash: String,  // Never expose!
    pub created_at: DateTimeWithTimeZone,
}

// ✅ Same-file: use `name` parameter for OpenAPI schema name
vespera::schema_type!(Schema from Model, name = "UserSchema", omit = ["password_hash"]);

impl ActiveModelBehavior for ActiveModel {}

// ============================================
// src/routes/users.rs (Route handlers)
// ============================================
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, IntoActiveModel, Set};
use vespera::axum::{extract::{Path, State}, http::StatusCode, Json};
use vespera::schema_type;
use crate::models::user::Entity as User;

// ✅ Cross-file: use descriptive struct names + pick/omit
// NO `name` parameter needed - struct name = OpenAPI schema name
schema_type!(CreateUserRequest from crate::models::user::Model, pick = ["name", "email"]);
schema_type!(UserResponse from crate::models::user::Model, omit = ["password_hash"]);
schema_type!(UserPatch from crate::models::user::Model, omit = ["password_hash", "id"], partial);

#[vespera::route(get, path = "/{id}")]
pub async fn get_user(
    Path(id): Path<i32>,
    State(db): State<DatabaseConnection>,
) -> Result<Json<UserResponse>, StatusCode> {
    let user = User::find_by_id(id)
        .one(&db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;  // Missing row -> 404
    Ok(Json(user.into()))  // From impl handles conversion
}

#[vespera::route(patch, path = "/{id}")]
pub async fn patch_user(
    Path(id): Path<i32>,
    State(db): State<DatabaseConnection>,
    Json(patch): Json<UserPatch>,  // All fields are Option<T>
) -> Result<Json<UserResponse>, StatusCode> {
    let user = User::find_by_id(id)
        .one(&db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;  // Missing row -> 404
    let mut active = user.into_active_model();
    if let Some(name) = patch.name {
        active.name = Set(name);
    }
    if let Some(email) = patch.email {
        active.email = Set(email);
    }
    let updated = active
        .update(&db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(updated.into()))  // From impl handles conversion
}
```

### Multipart Mode (`multipart`)

Generate `Multipart` structs from existing multipart request types:

```rust
use vespera::multipart::{FieldData, TypedMultipart};
use vespera::{Multipart, Schema};
use vespera::tempfile::NamedTempFile;

// Base multipart struct (manually defined)
#[derive(Multipart, Schema)]
pub struct CreateUploadRequest {
    pub name: String,
    #[form_data(limit = "10MiB")]
    pub thumbnail: Option<FieldData<NamedTempFile>>,
    #[form_data(limit = "50MiB")]
    pub document: Option<FieldData<NamedTempFile>>,
    pub tags: Option<String>,
}

// Derive a partial update struct via schema_type!
// - Derives Multipart (not serde)
// - All fields become Option<T> (partial); a repeated part, Vec<T>, stays as it is
// - "document" field excluded
// - #[form_data(limit = "10MiB")] preserved from source
schema_type!(PatchUploadRequest from CreateUploadRequest, multipart, partial, omit = ["document"]);
```

**What `multipart` mode changes:**

| Aspect | Normal Mode | Multipart Mode |
|--------|------------|----------------|
| Derives | `Serialize`, `Deserialize` | `Multipart` |
| Struct attrs | `#[serde(rename_all = ...)]`, default `camelCase` | The same from the macro or the source; with neither the raw field names |
| Field attrs | `#[serde(...)]` preserved | `#[form_data(...)]` preserved |
| Relation fields | Included (BelongsTo/HasOne) | **Skipped** (can't represent in forms) |
| `From` impl | Auto-generated | **Not generated** |

**OpenAPI rename alignment:** The schema parser reads `#[form_data(field_name = "...")]` and `#[serde(rename_all = "...")]` for multipart structs, ensuring OpenAPI field names match runtime multipart parsing.

**Dependencies required in your Cargo.toml:**
```toml
vespera = "0.11"                # multipart support (incl. `vespera::tempfile`) is in the default features
```

### Quick Reference

```rust
// ✅ RECOMMENDED PATTERNS
schema_type!(CreateUserRequest from crate::models::user::Model, pick = ["name", "email"]);
schema_type!(CreatePostRequest from crate::models::post::Model, omit_default);
schema_type!(UserResponse from crate::models::user::Model, omit = ["password_hash"]);
schema_type!(UserListItem from crate::models::user::Model, pick = ["id", "name"]);

// ✅ MULTIPART PATTERNS
schema_type!(PatchUpload from CreateUploadRequest, multipart, partial);
schema_type!(SmallUpload from CreateUploadRequest, multipart, omit = ["document"]);

// ⚠️ USE SPARINGLY
schema_type!(UserPatch from crate::models::user::Model, partial);  // PATCH only
schema_type!(Schema from Model, name = "UserSchema");              // Same-file only

// ❌ AVOID
schema_type!(Schema from crate::models::user::Model, name = "UserResponse");  // Use struct name!
```

---

## Merging Multiple Vespera Apps

Combine routes and OpenAPI specs from multiple apps at compile time.

### export_app! Macro

Export an app for merging:

```rust
// Child crate (e.g., third/src/lib.rs)
mod routes;

// Basic - scans "routes" folder by default
vespera::export_app!(ThirdApp);

// Or a custom directory (one export per name and crate)
// vespera::export_app!(ThirdApp, dir = "api");
```

Generates:
- `ThirdApp::OPENAPI_SPEC: &'static str` - OpenAPI JSON
- `ThirdApp::router() -> Router` - Axum router

### merge Parameter

Merge child apps in parent:

```rust
let app = vespera!(
    openapi = "openapi.json",
    docs_url = "/docs",
    merge = [third::ThirdApp, other::OtherApp]
)
.with_state(state);
```

**What happens:**
1. Child routers merged into parent router
2. OpenAPI specs merged (paths, schemas, tags)
3. Swagger UI shows all routes (and `spec_url`, if set, serves the merged spec)

### How It Works (Compile-Time)

```
Child compilation (export_app!):
  1. Scan routes/ folder
  2. Generate OpenAPI spec
  3. Write to target/vespera/export/<crate>/<App>.openapi.json

Parent compilation (vespera! with merge):
  1. Generate parent OpenAPI spec
  2. Read child specs from target/vespera/export/<crate>/
  3. Merge all specs together
  4. Write merged openapi.json
```
