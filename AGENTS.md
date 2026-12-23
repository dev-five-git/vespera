# VESPERA PROJECT KNOWLEDGE BASE

**Generated:** 2026-03-21
**Branch:** main

> This file is the **single source of truth** for repository conventions.
> `CLAUDE.md` is intentionally a one-line redirect (`@AGENTS.md`) — never duplicate
> guidance into CLAUDE.md.

## OVERVIEW

Vespera is a fully automated OpenAPI 3.1 engine for Axum - delivers FastAPI-like DX to Rust. Zero-config route discovery via compile-time macro scanning.

Also provides in-process dispatch (`vespera_inprocess` crate) and JNI integration (`vespera_jni` crate) for embedding Rust axum apps inside Java/Spring applications without HTTP overhead, plus a stable C ABI (`vespera_inprocess::ffi`, feature `ffi`) for non-JVM hosts (C/C++, Go, Python ctypes, .NET, Node).

### Headline Capabilities (2026)

| Capability | Where | Notes |
|---|---|---|
| **`#[derive(Schema)]` → OpenAPI 3.1** | `vespera_macro::Schema` | Rust types become JSON Schema at compile time, including serde renames, `Option<T>` as `type:[...,"null"]` / nullable `$ref` as `anyOf`, schema-level `examples:[...]` (not singular `example`), `Vec<T>`, SeaORM relations |
| **`Validated<T>` extractor + auto-`422`** | `vespera::Validated`, `crates/vespera/src/validated.rs` | Wraps `Json`/`Form`/`Query`/`Path` and runs `garde::Validate` before the handler — rejection is **`422 Unprocessable Entity`** with `{"errors":[{"message","path"}]}` JSON envelope |
| **OAuth2 / OIDC scopes** | `vespera!(security_schemes = [{ type = "oauth2", flows = {...} }])`, `#[route(security = [("oauth2", ["read:users"])])]` | Flows (`implicit` / `password` / `client_credentials` / `authorization_code` + `scopes`) and `openIdConnect` emit `components.securitySchemes`; requirements may carry scopes, AND groups (`[["apiKey", ("oauth2", [...])]]`) and an optional-auth `[[]]` (an empty alternative; `security = []` is the explicit no-auth form). Compile errors for unknown schemes and for scopes no flow declares (`vespera_macro/src/security.rs` + `router_codegen/security_dsl.rs`); runtime `Principal::require_scopes` → `403` `insufficient_scope` |
| **`schema_type! { ... }`** | `vespera_macro::schema_type` | Derive request/response DTOs from existing structs (`pick` / `omit` / `partial` / `add` / `multipart` / `omit_default`) — first-class SeaORM relation support |
| **One-liner `.serve(addr)`** | `vespera::Serve` (`crates/vespera/src/serve.rs`) | Extension trait on `axum::Router` — `create_app().serve("0.0.0.0:3000").await` replaces 3 lines of `TcpListener::bind` + `axum::serve` boilerplate; `serve_listener(listener)` / `serve_listener_with_graceful_shutdown` take a pre-bound `tokio::net::TcpListener` (port 0 in tests, no rebind race) |
| **Binary wire format (JNI)** | `vespera_inprocess` | `[u32 BE len | UTF-8 JSON header | raw body]` — multipart / PDFs / images travel as raw bytes; **`422` validation errors hoisted** into the wire header as `"validation_errors": [...]` so Java decoders never special-case error shapes |
| **Multi-app routing (JNI/FFI)** | `vespera::jni_apps! { "_default" => app, "admin" => admin_app }` | Wire header carries optional `"app"` field; Java side picks per request via `X-Vespera-App` header (configurable via `AppNameResolver`) |
| **Zero-config Spring autoconfigure** | `libs/vespera-bridge/.../VesperaBridgeAutoConfiguration` | `VesperaProxyController` + `AppNameResolver` + `DispatchModeResolver` + `PrincipalResolver` beans auto-registered; replace any of them via `@ConditionalOnMissingBean`; native settings / `library-name` / `VesperaClient` live in the web-agnostic `VesperaBridgeCoreAutoConfiguration` (non-web apps get them too) |
| **WebFlux proxy** | `libs/vespera-bridge/.../VesperaBridgeReactiveAutoConfiguration` | REACTIVE web apps (WebFlux compile-only, never transitive): `VesperaReactiveProxyHandler` dispatches via `dispatchAsync` (no event-loop blocking; Mono cancel → future cancel → native `cancel0`), aggregated body capped by `max-buffered-request-bytes` (`413`), `text/event-stream`/NDJSON `Accept` (and a bodyless GET with no / wildcard `Accept` — body held in Java for its `Content-Length` until the Rust body would wait, buffered fallback when the pool is full) streamed through `dispatchStreamingWithHeader` on a dedicated bounded `VesperaStreamingExecutor` (`vespera.bridge.reactive-streaming.max-threads` / `max-queued`, saturation → `503` before commit, closed with the context); reuses `HeaderPolicy`, app allowlist, principal (`exchange.getPrincipal()`), include/exclude patterns, `vespera.bridge.*`, observers/metrics |
| **GraalVM native image** | `libs/vespera-bridge/src/main/resources/META-INF/native-image/kr.devfive/vespera-bridge/` | Bridge JAR ships `jni-config.json` (every JNI class/method/`ThrowNew` exception `crates/vespera_jni` + the `jni` crate's internal bindings look up), `resource-config.json` (`native/<platform>/<lib>`, `vespera-bridge.properties`), `reflect-config.json` (`Thread.isVirtual`); Spring AOT via `@ImportRuntimeHints`: `VesperaBridgeRuntimeHints` (servlet autoconfiguration only — proxy method) + servlet-free `VesperaSecurityRuntimeHints` (both servlet and WebFlux autoconfigurations — Spring Security authorities; the anonymous-token check compares class names, so it needs no hint and fails closed) + `VesperaSpringdocRuntimeHints` (springdoc autoconfiguration — the programmatically registered `VesperaOpenApiDocsController#openApi` of group mode, merge mode's `SwaggerJson31` method handles). `NativeImageMetadataTest` scans the Rust sources so a new JNI lookup without metadata fails `./gradlew test`; demo-app opt-in `-PnativeImage :demo-app:nativeCompile` + `scripts/native-image-smoke.sh`; manual `native-image.yml` workflow |
| **Programmatic Java client** | `libs/vespera-bridge/.../VesperaClient` | `VesperaClient.create().get("/users/42").send()` → `VesperaResponse` (status / headers / raw body / hoisted `422` errors) in-process, no HTTP; SYNC / ASYNC / streamed-upload paths; autoconfigured bean independent of `controller-enabled` |
| **C ABI for non-JVM hosts** | `vespera::ffi_app!` / `ffi_apps!` + `vespera_inprocess::ffi` (feature `ffi`) | `vespera_init` / `vespera_dispatch` / `vespera_dispatch_into` / `vespera_dispatch_async` / `vespera_free` / `vespera_shutdown` / `vespera_abi_version` + `vespera_configure_*` (runtime / limits / deadline / async cap, first-wins, `VESPERA_ERR_TOO_LATE`); hand-written header `crates/vespera_inprocess/include/vespera.h` (locked by `tests/ffi_header.rs`); same wire format + shared runtime as JNI |
| **Cron jobs** | `#[vespera::cron("...")]` | Auto-discovered like routes (`CRON_STORAGE` + a module-tree scan fallback in `vespera_impl/cron_discovery.rs` for jobs expanded after `vespera!`, matched per function; one `#[cron]` per function, a repeated one is a compile error; the same tree places stored jobs, so crate-root (`src/lib.rs` / `main.rs`) and inline-`mod` jobs get their real path); started once per process (each job once, however many `vespera!` invocations the crate has) via `vespera::cron::start_once_for_crate` — on the current Tokio runtime; in a host-loaded library (`JNI_OnLoad`, or `vespera_init` from `ffi_app!`) on the shared host runtime via `vespera_inprocess::runtime::on_shared_runtime` (`host_loaded()`) (honours `configureRuntime`, stops on `shutdown0`; `VesperaBridge.init()` starts the runtime when jobs wait); otherwise a dedicated `vespera-cron` thread (plain `#[test]`); jobs sleep until the wall clock reaches the occurrence; croner 5, shared parser in `vespera_core::cron`. **UTC by default**; `tz = "Asia/Seoul"` needs the opt-in `cron-tz` feature (chrono-tz; name checked at compile time, `tz` without the feature is a compile error); `overlap = "allow"` (default) / `"skip"`; every run is supervised (panics logged via `tracing` target `vespera::cron` (ERROR) with the `tracing` feature, otherwise to stderr via `eprintln!`; schedule continues); `cron::shutdown()` / `shutdown_and_wait(timeout)` stop scheduling process-wide and for good, and `serve_with_graceful_shutdown` calls both (10 s grace) |
| **Per-platform native jars** | Gradle plugin `vespera { nativeJarPlatforms; nativeJarsDir; bundleNative }` (`libs/vespera-bridge-gradle-plugin/.../NativeJars.kt`) | One classifier jar per platform (`myapp-native-0.1.0-linux-x86_64.jar` = `native/<platform>/<lib>` + its generated `.sha256` sidecar (a `.sha256` from the source directory is never copied), packaged from CI-matrix artifacts) + a `vesperaNative` `maven-publish` publication; consumers `runtimeOnly("<g>:<a>:<v>:<platform>")` with `bundleNative=false`; loader errors list the platforms the classpath bundles vs the host (`BundledNativeIndex`); user CI template `.github/workflow-templates/vespera-native-jars.yml` (not used by vespera's own CI) |
| **Kotlin extensions** | `libs/vespera-bridge/src/main/kotlin/.../VesperaKotlin.kt` | Inside the same `vespera-bridge` JAR (no extra artifact): `suspend fun VesperaRequest.sendAwait()` (coroutine cancellation cancels the future → native cancel-on-disconnect), `client.get(path) { header(..); query(..) }` receiver DSL, `Pair` vararg `query`/`headers`. kotlin-stdlib / kotlinx-coroutines are `compileOnly` (`kotlin.stdlib.default.dependency=false`) → POM stays empty; JSpecify `@NullMarked`/`@Nullable` (compileOnly) on the client API |

## STRUCTURE

```
vespera/
├── crates/
│   ├── vespera/              # Public API - re-exports everything
│   │   └── src/lib.rs        # Core re-exports (no transport deps)
│   ├── vespera_core/         # OpenAPI types, route/schema abstractions
│   ├── vespera_macro/        # Proc-macros (main logic lives here)
│   ├── vespera_inprocess/    # In-process dispatch (transport-agnostic)
│   │   ├── src/lib.rs        # dispatch(), register_app(), dispatch_from_bytes()
│   │   ├── src/wire/         # hand-rolled wire-header parse (header_read) + serialize (header_write)
│   │   ├── src/runtime.rs    # shared host runtime (feature `runtime`) used by JNI + C ABI
│   │   ├── src/ffi.rs        # stable C ABI (feature `ffi`) + ffi_app!/ffi_apps!
│   │   └── include/vespera.h # hand-written C header for the ffi symbols
│   └── vespera_jni/          # JNI bridge (depends on vespera_inprocess)
│       ├── src/jni_impl.rs   # re-exports the shared runtime (`vespera_inprocess::runtime`), JNI symbol export (`jni_app!` / `jni_apps!` live in `src/lib.rs`)
│       └── src/streaming_closures.rs  # Streaming closure factories + JMethodID cache
├── libs/
│   └── vespera-bridge/       # Java library (com.devfive.vespera.bridge)
│       └── src/main/java/com/devfive/vespera/bridge/
│           ├── VesperaBridge.java          # Public bridge facade + dispatch helpers
│           ├── VesperaNativeLoader.java    # Native library extraction/loading
│           ├── WireHeaderStringSupport.java # Wire-header JSON/string helpers
│           ├── RequestShape.java           # Request body/idempotency classifier
│           └── VesperaProxyController.java # Auto-configured Spring proxy
├── examples/
│   ├── axum-example/         # Standard axum server demo
│   ├── testkit/              # Tiny in-process test client (tower oneshot) for the examples' integration tests
│   └── rust-jni-demo/        # JNI + standalone server demo
│       ├── src/              # Rust: routes, create_app(), jni_app!
│       └── java/demo-app/    # Java: Spring Boot proxy (servlet)
│       └── java/demo-reactive-app/ # Java: Spring WebFlux proxy E2E (no servlet API)
```

## WHERE TO LOOK

| Task | Location | Notes |
|------|----------|-------|
| Add new macro feature | `crates/vespera_macro/src/` | Main macro in `lib.rs` |
| Modify OpenAPI output | `crates/vespera_macro/src/openapi_generator.rs` | JSON generation |
| Add route parser feature | `crates/vespera_macro/src/parser/` | Type extraction logic |
| Change schema generation | `crates/vespera_macro/src/parser/schema/` | Rust→JSON Schema |
| Modify route attribute | `crates/vespera_macro/src/args.rs` | `#[route]` parsing |
| Modify schema_type! macro | `crates/vespera_macro/src/schema_macro/` | Type derivation & SeaORM support |
| Add core types | `crates/vespera_core/src/` | OpenAPI spec types |
| Test new features | `examples/axum-example/` | Add route, run example |
| In-process dispatch | `crates/vespera_inprocess/src/dispatch.rs` | RequestEnvelope → Router → ResponseEnvelope; wire + direct-write entry points |
| Wire header parse/serialize | `crates/vespera_inprocess/src/wire/` | Hand-rolled `header_read` (request parse) + `header_write` (response serialize); byte-identical to serde_json, whose twins are kept private (`*_serde`) for the criterion A/B |
| App factory (FFI pattern) | `crates/vespera_inprocess/src/registry.rs` | register_app(), resolve_app_router() |
| `crates/vespera_inprocess/src/bounded.rs` | ~514 | Resource bounds shared by every dispatch path: per-dispatch `Deadline`, the capped buffered-response sink (`max_buffered_response_bytes`), the bounded `422` body prefetch for `validation_errors` hoisting |
| `crates/vespera_inprocess/src/park.rs` | ~490 | Tokio-free `Parker`: a thread's private wake-up flag (`AtomicBool` + `thread::park`; a token stolen by foreign `park` code inside the polled future costs a spurious loop, never a lost wake); parked on by `RuntimeLease::block_on` and the request producer; `spin(keep_spinning)` watches the flag without parking, `park_timeout` gives up after a duration without consuming a wake, and the per-thread `set_spin_waits` flag (set by a request body while the producer it started feeds it) tells the host driver to spin; loom models under `--cfg vespera_loom` (a wake is never lost at a plain, a spinning or a backed-off wait; a cached `Waker` outlives its thread) |
| `crates/vespera_inprocess/src/runtime/host.rs` | ~540 | The host driver loop of `RuntimeLease::block_on`: `HostParker` (the thread-local parker + its `Waker`), the producer spin (`PRODUCER_WAIT_SPIN`, 50 µs) with its per-dispatch exponential back-off (after `n` spins in a row that caught nothing the next `2^n - 1` waits, up to 63, park at once: 256 uploads fed at 1 ms per chunk cost 3.3 s of CPU spinning on every wait, 1.3 s backed off, 1.1 s without a spin), and the foreign-context check (a drive that has waited `FOREIGN_CONTEXT_PATIENCE` = 100 ms looks at the thread's Tokio context once and panics with `FOREIGN_CURRENT_THREAD_MSG` when it is another current-thread runtime's `block_on`, where nothing the dispatch waits on can advance; a current-thread runtime the thread only holds an `EnterGuard` of is left alone, however slow the handler — `blocks_its_runtime` asks `inside_a_scheduler` first (one poll of `tokio::task::yield_now` with a waker of its own: a scheduler loop on the thread keeps the waker for its next turn, anywhere else it is woken at once — no panic, so the refusal is the dispatch's only one; the waker is released on the scheduler's next turn or dropped when the refusal unwinds; Tokio behaviour, not a documented contract — the test `tokio_hands_a_yield_to_the_scheduler_and_to_nothing_else` fails by name when a Tokio upgrade changes it), then `block_in_place` (documented to panic where blocking is forbidden: the `LocalSet` cases, one probe panic; where it does not panic inside a multi-thread `block_on` it leaves the rest of that ONE poll without a coop budget, Tokio's own behaviour for any `block_in_place` there, reached once per shutdown / once per drive that outwaited the patience); `shutdown_runtime` uses the same probe (`must_not_block_here`); `Waits::wait_checking` takes the patience and the check as parameters so the unit tests need no timing) |
| `crates/vespera_inprocess/src/streaming/shared.rs` | ~190 | `BidiShared`: ONE allocation per bidirectional dispatch for everything the body, the producer, the dispatcher and the closer share (inline gate, cap latch, clean-end flag, producer `JoinHandle` + parker + slot waiter under one mutex); the finish protocol (`finish` stores `finished` then unparks the registered producer / wakes a slot waiter) |
| `crates/vespera_inprocess/src/cancel.rs` | ~400 | `cancellable` / `cancel`: sharded token registry (64 shards: 16 made threads collide on a shard lock, ~2x the registry cost at 16 threads) for host-driven cancellation (tokens claimed in per-thread blocks of 1024) (registered before spawn, deregistered on drop) — backs JNI `AsyncDispatch.cancel0`; `hostpath` bench `scaling cancellable` measures it |
| JNI integration | `crates/vespera_jni/src/jni_impl.rs` | re-exports the shared runtime (`vespera_inprocess::runtime`), JNI symbol export; `jni_app!` / `jni_apps!` in `crates/vespera_jni/src/lib.rs` |
| C ABI (non-JVM hosts) | `crates/vespera_inprocess/src/ffi.rs` + `include/vespera.h` | `extern "C"` symbols, `ffi_app!`/`ffi_apps!`; keep the header and `tests/ffi_header.rs` in sync |
| Shared host runtime | `crates/vespera_inprocess/src/runtime.rs` | lazy build, leases, hooks, shutdown (JNI re-exports it) |
| Java bridge library | `libs/vespera-bridge/` | com.devfive.vespera.bridge package |
| JNI demo (Rust) | `examples/rust-jni-demo/src/` | Routes + vespera::jni_app! |
| JNI demo (Java) | `examples/rust-jni-demo/java/` | Spring Boot proxy app |

## KEY COMPONENTS

> Paths are repository-relative so each row is directly `Test-Path`-able; line
> counts are approximate and drift between refreshes.

| File | Lines | Role |
|------|-------|------|
| `crates/vespera_macro/src/lib.rs` | ~510 | Proc-macro entry points: `vespera!`, `export_app!`, `#[route]`, `#[derive(Schema)]` (each timed for `VESPERA_PROFILE`, see `schema_macro/file_cache/profile.rs`) |
| `crates/vespera_macro/src/schema_macro/` | split modules | `schema_type!` macro, SeaORM relation handling |
| `crates/vespera_macro/src/parser/schema/` | split modules | Rust struct/enum/type → JSON Schema conversion |
| `crates/vespera_macro/src/parser/parameters.rs` | ~270 | Extract path/query/header params from handlers |
| `crates/vespera_macro/src/openapi_generator.rs` | ~940 | OpenAPI doc assembly |
| `crates/vespera_macro/src/vespera_impl/docs_gzip.rs` | ~190 | Compile-time gzip bundle of the served documents (`spec_url` spec, Swagger UI / ReDoc pages rendered with `vespera_core::docs`): `vespera_gzip-<tag>-<key>.bin` sidecar (3 length-prefixed slots), content-addressed by a key over the spec hash, served slots, gzip level and page templates; cache fields `docs_gzip_key` / `docs_gzip_fingerprint`; none for a merging `vespera!` |
| `crates/vespera/src/__docs.rs` | ~330 | Runtime of the docs routes: `CachedDocument` (identity + gzip representation, strong `ETag` each, `If-None-Match` → `304`, `Vary: accept-encoding`, cached `Content-Length`), `accepts_gzip` (RFC 9110 q-values), `Precompressed::parse` (const), `Gzip::{Static,Lazy}`, `CachedDocument::prepare` (builds a not-yet-built `Gzip::Lazy` document — the runtime-merged spec and its gzip, ~2 ms for a 208 KiB spec — with `spawn_blocking` instead of on the polling worker; a no-op for a non-empty `Static` / already built / outside a runtime; the gzip of a served document whose compile-time slot is empty is built there too; the generated handler awaits it before `respond`; only the first request for a representation starts the build task; requests that arrive during the build wait for it asynchronously (`Built`, woken by `Release`) instead of blocking their worker on the document's `OnceLock` in `respond`, so a burst of first requests costs one pool thread and no worker; a task still queued after `QUEUE_GRACE` (50 ms: the pool is saturated) is taken over by the next request, which builds in place and releases the waiting ones). The `304` keeps `Content-Length` (hyper drops it on HTTP/1 by itself; removing it would make axum insert `content-length: 0`, which in-process and HTTP/2 clients would see) |
| `crates/vespera_core/src/gzip.rs` | ~216 | Deterministic gzip (`miniz_oxide` deflate, level 6, `MTIME` 0, `OS` 255, own slicing-by-8 CRC-32; `gzip_micro_bench` times it) shared by the macro and the runtime |
| `crates/vespera_macro/src/collector.rs` | ~900 | Filesystem route scanning (per-file facts: `collector/file_facts.rs`) |
| `crates/vespera_macro/src/schema_macro/file_cache/` | split modules | Compile-time caches: content / fingerprint cache (`file_cache.rs`), `derived` per-content values, `tracked` dependency records, `shared` cross-thread values, `facets` (one fallback parse per file), worker snapshots (`share`), `sweep`, `profile` (`VESPERA_PROFILE` counters + per-macro totals); see `crates/vespera_macro/AGENTS.md` |
| `crates/vespera/src/cron.rs` | ~900 | `#[vespera::cron]` scheduler: one task per job, UTC / `tz`, `Overlap::{Allow,Skip}`, supervised runs, in-flight counting for `shutdown` / `shutdown_and_wait`; `start_jobs` uses the current Tokio runtime unless it is the shared host runtime after its shutdown (an entered host thread still finds that one as current: `is_stopped_host_runtime`) |
| `crates/vespera/src/multipart/eof_guard.rs` | ~180 | `EofGuard`: the body adapter every typed multipart extraction reads through. multer 3.1 polls the stream twice in one call while it looks for the first boundary and reports `incomplete multipart stream` when the second poll sees the end, without parsing the data that poll delivered; the guard reports an end that directly follows a data frame one poll later (`tests/multipart_split_points.rs`) |
| `crates/vespera_inprocess/src/lib.rs` | ~208 | Crate root: module wiring + public re-exports + `#[doc(hidden)]` `bench_support` (modularized — logic lives in the files below) |
| `crates/vespera_inprocess/src/wire.rs` | ~724 | Binary wire frame split/parse + 422 validation-error hoisting; `parse_wire_header` / `write_wire_header_into{,_slice}` delegate to the hand-rolled `wire/` submodules (serde_json twins retained private as `*_serde` for the criterion A/B) |
| `crates/vespera_inprocess/src/wire/header_read.rs` | ~879 | Hand-rolled request-header JSON reader → `WireRequestHeader<'a>`: borrow-when-plain / own-when-escaped `Cow`, UTF-16 surrogate decode, any key order + unknown-skip + dup-reject, never panics (byte-behaviour-identical to the serde derive) |
| `crates/vespera_inprocess/src/wire/header_write.rs` | ~656 | Hand-rolled response-header JSON serializer: `serde_json`-exact escape table + `\u00XX`, sorted `HeaderMap`, metadata, `validation_errors`; one `JsonSink` serves the `Vec` and overflow-counting `&mut [u8]` paths (byte-identical to `serde_json`) |
| `crates/vespera_inprocess/src/dispatch.rs` | ~981 | Public dispatch entry points: text envelope API, binary wire API, direct-write (`dispatch_into`) API; the owned / borrowed wire preludes build the request synchronously (`prepare_owned_request`), so the parsed header is not held across the router await; past 16 KiB of body (`SHARE_HEADER_MAX_BODY`) the owned ones copy the header region first, so kept `HeaderValue` / `Uri` clones do not pin the input |
| `crates/vespera_inprocess/src/internal.rs` | ~798 (+ `internal_tests.rs`) | Request building + router oneshot + response collection (malformed path/header → 400) |
| `crates/vespera_inprocess/src/streaming.rs` | ~974 | Response / header-callback / bidirectional streaming; `RequestChunk`/`StreamAbort` error-aware request body; bounded `ChannelBody` |
| `crates/vespera_inprocess/src/streaming/producer.rs` | ~630 | `ChannelBody` (bounded mpsc request body), lazily spawned `spawn_blocking` producer + producer-slot semaphore, `RequestSourceCloser` (also marks the dispatch finished: a body that outlived it — moved into a detached task — never starts the producer, its next poll is a `StreamAbort`; an already started producer stops pulling and gives up a send blocked on the full channel (`send_frame`), dropping its sender; the wait is `BidiShared::wait_unless_finished`, loom-modelled on the real `BidiShared` in `streaming/shared.rs`), bounded producer join (128 spin hints for a producer that is about to exit, then the 2 s timer) |
| `crates/vespera_inprocess/src/streaming/inline_pull.rs` | ~185 | Small-body fast path: on a multi-thread runtime's `block_on` caller thread (no task id; never on a current-thread runtime, whose `block_on` thread is its only worker), no dispatch timeout, before the handler returns — the first request pulls run inline (under `block_in_place`, so Tokio blocking APIs work in the pull), up to the body's inline budget: 3 by default (a body of up to two chunks never starts the producer); with a raised `streaming_inline_pulls` cap (`config/inline_pulls.rs`, `VESPERA_STREAMING_INLINE_PULLS`, `0` = off, max 4096) a body that declares its `Content-Length` gets `ceil(len / chunk) + 1` pulls up to the cap and is read inline whole. Caveat: an inline read blocks inside `poll_frame`, so a handler's own `tokio::time::timeout` around one of those inline reads cannot fire until the host source returns — with a raised cap that is every read of such a body, which is why the cap is opt-in (read in a spawned task, set the cap to `0` or set a dispatch timeout to avoid it) |
| `crates/vespera_inprocess/src/obs.rs` | ~427 | Feature `tracing` only: `instrument` (span + per-poll panic guard + duration), `TracedApp` (registry entry: plain router + `route_layer` twin recording `MatchedPath` as `route`), `record_request` / `record_status` (current `vespera.dispatch` span only), `error_response` (event per synthesised error status, hooked into `error_wire`), `stream_outcome` (in-span: post-header body error → ERROR `500`; sink stopped / client gone → `status = 499` + DEBUG only) |
| `crates/vespera_inprocess/src/registry.rs` | ~337 | App registration + lock-free default-app `OnceLock` + lock-free named-app `ArcSwap<HashMap<String, Router>>` (copy-on-write `rcu` on register) |
| `crates/vespera_inprocess/benches/dispatch/serde_ab.rs` | ~294 | Criterion A/B helpers comparing serde_json vs hand-rolled wire-header paths |
| `crates/vespera_jni/src/lib.rs` | ~211 | Crate root: module wiring, `jni_app!` / `jni_apps!` macros, `jni` / `vespera_inprocess` re-exports, optional mimalloc `#[global_allocator]` |
| `crates/vespera_jni/src/jni_impl.rs` | ~713 | JNI glue: re-exports the shared runtime from `vespera_inprocess::runtime` (the runtime itself is not built here) + the sync (`dispatchBytes`) and response / bidirectional streaming `Java_...` symbols; shared helpers the sibling `jni_impl_*` modules import |
| `crates/vespera_jni/src/jni_impl_async.rs` | ~538 | `AsyncDispatch.{dispatch0,cancel0}` (behind `VesperaBridge.dispatchAsync`): in-flight permit, cancellable spawned dispatch, always-complete contract; `AsyncCompletion` (exactly-once completion, `503` on drop) shared with `jni_impl_park.rs` |
| `crates/vespera_inprocess/src/direct.rs` | ~519 | DIRECT write: `finish_resumable` (reads at most one body frame past `out` and keeps it, a `422` first prefetches up to the 64 KiB hoist bound plus one frame; `text/event-stream` handed over), `PendingDirectResponse` (`write_into` is deadline-bounded; `stream` is not: no total deadline once the header is delivered), legacy exact-size `finish_direct_write` (a `text/event-stream` response, any status, is answered with a bounded `500` naming the streaming mode without polling the body; the resumable tail or a streaming dispatch mode delivers one); every body DIRECT writes or counts (all statuses, exact-length or not, first write and `write_into`) is capped by `max_buffered_response_bytes` like the buffered path (`500`), only `stream` is uncapped |
| `crates/vespera_jni/src/jni_impl_direct.rs` | ~560 | `dispatchDirect0` symbol + its `jint` overflow/unrepresentable sentinel protocol; `run_direct_symbol` shared buffer validation; `run_address_symbol` for the address natives (outer panic guard: a panic in the panic-wire landing pad zeroes the handle area and throws `RuntimeException` instead of unwinding into the JVM) and their trust-boundary statement in the module docs (package-private callers only; the bridge JAR should be `Sealed: true`) |
| `crates/vespera_jni/src/jni_impl_park.rs` | ~159 | `AsyncDispatch.dispatchPollFirst0` (virtual-thread `ParkingDispatch`): poll the dispatch once on the caller under the runtime context (no-op waker); ready → inline wire, pending → spawn the half-polled future, a worker completes the `CompletableFuture`; holds the async in-flight permit + `RuntimeLease` throughout
| `crates/vespera_inprocess/src/runtime.rs` | ~950 | Feature `runtime`: the shared host runtime for JNI + C ABI — worker / blocking-pool knobs, lazy build, `RuntimeLease` in-flight counting through `LeaseGate` (count + shut-down flag, striped per host thread), `RuntimeLease::block_on` (behind `block_on_shared_runtime`; shadows `Handle::block_on` for `lease.block_on(..)` callers): on a thread outside any Tokio context the future is polled inside the shared runtime's context and the thread parks on its own `park::Parker` (kept with its `Waker` in a thread-local) — no runtime RNG-seed mutex, no per-call parker, no reference count touched per dispatch. **The host thread stays entered**: its first drive enters the context and forgets the guard (entering per dispatch cloned + dropped the runtime handle, two writes to one process-wide reference count), so between dispatches `Handle::try_current()` on that thread answers the shared runtime — visible only to code linked into the same library; another runtime's `block_on` / nested guards stack on top and restore it; a dispatch made while such a foreign guard is active on an already entered thread is polled under that context (a multi-thread one completes; under a current-thread one a dispatch that waits is refused with a panic after 100 ms, see `runtime/host.rs`, instead of hanging); `is_shared_runtime(handle)` tells the (possibly stopped) shared runtime from another one; `shutdown_runtime` from an entered idle host thread still drains synchronously, and from an entered thread with another runtime's context on top it goes to the background thread like on any thread inside a Tokio context (`must_not_block_here`; Tokio refuses to stop a runtime from inside a `block_on`), as it does with the shared context back on top inside a section that must not block (`host::blocks_its_runtime`), while inside the shared runtime's own `Handle::block_on` it stays synchronous (`block_in_place` around the stop). The refusal finds the foreign `block_on` without a panic (`host::inside_a_scheduler`: one poll of `yield_now` with its own waker; `block_in_place` only as the fallback for a `LocalSet`), so it is the dispatch's only panic — one hook call, one message, also under `panic = "abort"`. No coop budget (an always-ready Tokio source never forces a yield, so neither a handler timeout nor the dispatch deadline fires until the handler yields — `yield_now` or a spawned task; the driver cannot add one), Tokio blocking APIs allowed inside; while the thread waits on a request producer it started it spins up to `PRODUCER_WAIT_SPIN` (50 µs) before parking, backing off when the spins catch nothing (`runtime/host.rs`); inside a Tokio context on a thread not entered that way, or nested in the thread's own drive, it IS `Handle::block_on` (worker → panic → host `500`), graceful `shutdown_runtime` / `shutdown_runtime_then(timeout, cleanup)` (drain, then `cleanup` inside the runtime's context, then `shutdown_timeout`; background thread when called inside a runtime), `on_shared_runtime` hooks (cron), `mark_host_loaded` / `host_loaded`; `vespera_jni` re-exports it (its `shutdown_runtime` adds the DIRECT-stash cleanup) |
| `crates/vespera_inprocess/src/runtime/gate.rs` | ~300 | Tokio-free `LeaseGate` (runtime lease count + shut-down bit, striped over 16 cache-line-padded words picked per host thread: one `fetch_add` on the thread's stripe to enter, a lease releases the stripe it took even when dropped elsewhere, `fetch_or` on every stripe to close, drain = sum); atomics swap to loom under `--cfg vespera_loom` (unit-test build only) and its `loom_*` models live here |
| `crates/vespera_jni/src/jni_impl_direct_stash.rs` | ~815 (tests in `jni_impl_direct_stash_tests.rs`) | DIRECT overflow stash (`BTreeMap` + a `(stashed at, token)` `BTreeSet` expiry index, so a sweep pops only the expired prefix; configurable ceilings `vespera_inprocess::direct_stash_{max_entries,max_bytes,ttl}` (`config/direct_stash.rs`; defaults 4096 entries / 4 x `max_buffered_response_bytes` (1 GiB when unlimited) / 30 s; `vespera.direct.stash.*`, `VESPERA_DIRECT_STASH_*`, `vespera.bridge.native.direct-stash-*`), an exact-length response counted at its full `required_bytes()` (its body may sit in memory unread), else at its held bytes, live entries never evicted early, a sweeper task on the shared runtime expires entries without a further stash access; a response dropped by a redemption native (`discard0`, the sweeps of `fetchAt0` / `stream0`) is dropped inside the runtime context (`drop_in_runtime`: a body's `Drop` may `tokio::spawn`), and the shutdown's `clear_stash` runs inside the context too (`shutdown_runtime_then` calls its cleanup after the drain, before the runtime stops); an entry whose handle has to be withdrawn because the symbol's outer guard caught a panic after the stash put (`discard_orphan`: the token noted by `stash_overflow_noting`) is released at once instead of at its TTL, as is one a panicking `fetchAt0` had put back; a fresh overflow past a ceiling (or after the shutdown closed the stash) answers `500` with `"handler_ran":"true"` metadata (`vespera_inprocess::handler_ran_error_wire`: the handler ran, never retry blindly; Java: `VesperaResponse.handlerRan()`, proxy WARN for unsafe methods)) + `DirectStash.{dispatchResumableAt0,fetchAt0,discard0}` (address-taking: the pooled buffers' native addresses are resolved once per allocation by `DirectStash.address0` and cached in `BridgeThreadState`, so the hot path makes no JNI call; safety argument on `run_address_symbol` in `jni_impl_direct.rs`) (`DirectStash.stream0` is in `jni_impl_streaming_header.rs`); handle = 8-byte BE token + flags byte (`FLAG_EXACT`, `FLAG_STREAM`) in `out[0..9]` |
| `crates/vespera_inprocess/src/runtime/in_flight.rs` | ~236 | Tokio-free `InFlightCap` admission protocol + the async in-flight cap (`async_max_in_flight` / `set_async_max_in_flight` / `try_acquire_async_permit` / `async_overloaded_wire`) shared by JNI `dispatchAsync` and C `vespera_dispatch_async` (ONE counter); atomics swap to loom under `--cfg vespera_loom` (unit-test build only) and its `loom_*` model lives here; `vespera_jni` re-exports the knobs |
| `crates/vespera_inprocess/src/ffi.rs` | ~734 | Feature `ffi`: stable C ABI — `vespera_dispatch` (Rust-allocated `Box<[u8]>` out, `vespera_free`; buffered, so it waits for the whole body and an endless `text/event-stream` never returns until the buffered-response cap or the dispatch timeout ends it), `vespera_dispatch_into` (`VESPERA_OVERFLOW` + required size; an `out` below `MIN_DIRECT_OUT_BYTES` answered `VESPERA_OVERFLOW` + 1024 without dispatching; overlapping buffers rejected; a `text/event-stream` response answers a bounded `500` without polling the body), `vespera_dispatch_async` (async in-flight permit first — over the shared cap the callback gets an inline `503`; callback once with the whole buffered body, so an endless stream holds the permit until the cap or timeout; `503` from `Drop` when the task is dropped at shutdown), `vespera_shutdown`, `vespera_abi_version`, `vespera_configure_*` (sidecar `ffi/configure.rs`: forwards to the existing `set_*` setters, `VESPERA_OK` / `VESPERA_ERR_TOO_LATE` / `VESPERA_ERR_PANIC`), `ffi_app!` / `ffi_apps!` (emit `vespera_init` → `__init`); every entry point that can run user code or the runtime is `catch_unwind`-guarded (`vespera_free` and `vespera_abi_version`, which cannot panic, are not); header `include/vespera.h` (`ffi::HEADER`) |
| `crates/vespera_jni/src/jni_impl_streaming_header.rs` | ~799 | The two `*WithHeader` streaming symbols (response-only and bidirectional) |
| `crates/vespera_jni/src/jni_impl_support.rs` | ~390 | Per-symbol setup routines (only the bidirectional `InputStream` is promoted to a global ref; push / header / close use the caller's local refs) + abort/panic-policy helpers shared by the streaming symbols |
| `crates/vespera_jni/src/jni_impl_streaming_buffer.rs` | ~800 | Per-thread reusable Java chunk `byte[]` pool + lease, sized to the traffic (push starts at 16 KiB and `LocalPush` grows it to the power of two holding a frame, capped at the chunk size; pull sized from the request `Content-Length` by `pull_buffer_len`, so one-chunk bodies stay one read; a slot that 8 dispatches in a row needed at most half of is dropped; an array above 64 KiB (`MAX_RETAINED_STREAMING_BUFFER_BYTES`) is kept only through a JNI **weak** global ref, so a thread that streamed once pins at most 64 KiB per direction and a larger array is reused until a GC clears it; the request `Content-Length` scan uses `memchr::memmem`) (a panicking dispatch discards the cached slot, so the next one installs a fresh pooled buffer); the TLS destructor makes no JNI call — it parks the array's ref (strong or weak) in a graveyard freed by `drain_graveyard`, which every dispatch symbol calls (streaming checkouts, `dispatchBytes0`, `dispatch0`, `dispatchPollFirst0`, the DIRECT natives; one relaxed load when empty) (deliberately leaked if even the burial fails) |
| `crates/vespera_jni/src/jni_impl_config.rs` | ~373 | `configure*0` JNI hooks (runtime workers + max blocking threads, streaming chunk/channel, request / streaming-request / buffered-response limits, dispatch timeout, async in-flight cap) applied before the first dispatch; each returns `jboolean` (false = too late / not applied) |
| `crates/vespera_jni/src/jni_buf.rs` | ~170 | Zero-fill-free, in-bounds `GetByteArrayRegion` read (one raw call, no exception check) into a `Vec<u8>`'s uninitialised spare capacity; the JNI-free `fill_spare` (reserve → raw fill → `set_len`) half is Miri-tested |
| `crates/vespera_jni/src/raw_jni.rs` | ~310 | Thin audited wrappers over the raw JNI function table for the hot paths (`GetArrayLength`, `NewByteArray`, in-bounds `Set/GetByteArrayRegion`, `DeleteLocalRef`, `Call{Void,Int,Boolean}MethodA` + exactly ONE `ExceptionCheck` (cleared → `Thrown`), `GetDirectBuffer{Address,Capacity}`) under one module invariant (`CLEAN`: no helper or caller returns with a pending exception, which makes the `jni` crate's pre/post checks redundant). Raw calls: SYNC 10 → 4, DIRECT 8 → 4, async completion ~16 → 6, push segment 9 → 3, flush hint 6 → 2, pull chunk ~8 → 4, header callback ~15 → 5 |
| `crates/vespera_jni/src/streaming_closures.rs` | ~806 | `OnceLock<MethodCache>` (`JMethodID` + pinning `Global<JClass>` for `InputStream.read`/`close`, `OutputStream.write`/`flush`, `Consumer.accept`, `CompletableFuture.complete`; resolved by the streaming setup / first completion, by-name `call_method` fallback when resolution failed) + the callbacks: caller-thread ones on the native method's own env (`LocalEnv`, `!Send` — `vespera_inprocess` takes them as `FnMut`/`FnOnce` with no `Send`, so only the root future `block_on` polls calls them; `local_env_is_not_send` asserts it) with the caller's LOCAL refs: `deliver_header_local`, `close_input_stream_local` and the `LocalPush` sink (`streaming_push.rs`); off-thread ones on `Global`s through `with_cached_daemon_raw_env`: `make_pull_closure` (`spawn_blocking`) and `complete_future` (async completion, deletes its one `byte[]` local instead of a local frame) |
| `crates/vespera_jni/src/streaming_push.rs` | ~304 | `LocalPush` response sink (child of `streaming_closures`): per segment `SetByteArrayRegion` + `CallVoidMethodA` + one `ExceptionCheck`, flush hint `CallVoidMethodA` + one check; grows its array within a dispatch (`grown_push_len`) and reports it to the pool (`finish` → `PushReport`); `write_segments` latches the optional `reached` `Cell` |
| `crates/vespera_jni/src/daemon_env.rs` | ~220 | `with_cached_daemon_raw_env(jvm, cb)` — resolves the current OS thread's `JNIEnv` via `GetEnv` on **every** call (a borrowed env is never cached — a host thread may detach/reattach) and only remembers its **own** daemon attachment in a `thread_local!`: unattached Tokio/`spawn_blocking` threads are attached once via `AttachCurrentThreadAsDaemon` and detached in the TLS `Drop` on thread exit; already-attached JVM threads are borrowed and never detached. Hands the callback the raw `JNIEnv` (no `AttachGuard`, no local frame) for the two off-thread callbacks (request pull, async completion); the callback must leave no exception pending (debug-asserted), a panic is scrubbed and resumed |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/WireHeaderReader.java` | ~989 | Zero-copy absolute-index reader applying wire-header status/headers straight from a pooled direct `ByteBuffer`; a pooled (per-thread) reader keeps the non-canonical header names it has seen in a 32-slot direct-mapped table (`WireHeaderStringSupport.learnedKey`, names up to 64 bytes), so an application's own response header names are one String per thread, not one per response |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaProxyController.java` | ~949 | Catch-all Spring proxy: servlet request → wire bytes → chosen `DispatchMode` → `ResponseEntity` (static ASYNC helpers — `DeferredResult`, failure mapping, capped entity — in `AsyncProxyResponses.java`) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaProxyMultipartResolver.java` / `MultipartBodySupport.java` | ~158 / ~124 | `multipartResolver` decorator (installed by a BPP, `vespera.bridge.multipart-passthrough`): `isMultipart` false for requests the handler mappings give to the proxy, so their raw multipart body reaches Rust and Spring's size limits skip them; a multipart body consumed before the proxy → `500` + one-time WARN (never forwarded empty) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaBridge.java` | ~999 | Public bridge facade: `native` methods bound to the fixed JNI symbol names, init/shutdown state, dispatch API (argument checks in `BridgeInputChecks`, library loading in `VesperaNativeLoader`) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaWireCodec.java` | ~956 | Pure-Java wire request encoding + response decoding (`DecodedResponse`) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaDirectBufferPool.java` | ~876 | Per-thread direct `ByteBuffer` pool, adaptive retention (grow to the power of two that holds the need; shrink only through `BridgeThreadState.Decay`; the floor buffers are kept as spares so a shrink to the floor allocates nothing), overflow policy behind `dispatchDirectPooled` (a stash fetch whose grown buffer cannot be allocated — direct memory exhausted — keeps the entry and hands it to the proxy to stream; an expired entry is a `ResponseLostException` → `handler_ran`; the fetch / re-dispatch code lives in `DirectOverflow.java`, ~125), `PooledBody` (a request body written straight into the pooled request buffer behind the encoded header); an encode that fails after the buffers were taken (the request buffer cannot grow, a body that ends early) hands them over like a finished dispatch (`abandon`), so the thread never stays leased out of the sweeper's reach |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/DirectBodyCopy.java` / `DirectRequestBody.java` / `ServletByteBufferRead.java` | ~139 / ~128 / ~105 | Body copies between the pooled direct buffers and the servlet streams, neither allocating a body-sized array: response out (`writeDirectBody`: Servlet 6.1 `write(ByteBuffer)`, else the fixed 16 KiB per-thread scratch; a heap response is written from its array) and request in (`readInto`). `DirectRequestBody` is the DIRECT request body of a platform thread when `ProxyRequestBody.singleCopy` accepts it (declared length within the gates, not form / multipart): read from the servlet stream straight into the pooled request buffer (2 KiB POST: 2,464 → 448 B per request, `ProxyAllocationBudgetTest`); a short body is `400` and an `IOException` propagates as itself, both before anything is dispatched; a fallback that needs the array (`toBytes()`: heap fallback reads it, a re-dispatch copies it back out of the buffer). `ServletByteBufferRead`: Servlet 6.1 `ServletInputStream.read(ByteBuffer)` by method handle, only for a stream class that overrides it (Tomcat 11 `CoyoteInputStream`); `-Dvespera.direct.servletByteBufferRead=false` disables. **Tomcat leaves the buffer flipped onto the bytes it stored** (position restored, limit behind them) where the API's default advances the position, so `readInto` trusts only the returned count and sets the window before every call (`TomcatDirectBodyTest`: real embedded Tomcat, POST bodies of 1 B – 250 KB, and the gzip measurement of the response side) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/BridgeThreadState.java` | ~494 | The bridge's ONE per-thread holder (`ThreadLocal`): encode buffer, response-header scratch + pooled reader / accumulator, DIRECT request (8 KiB floor) / response (16 KiB floor) buffers, body scratch; `Decay`: a grown buffer shrinks only after a quiet period — every use for ≥ 30 s **and** ≥ 64 uses needed ≤ ¼ of it — to the power of two ≥ 2× their high water, never below the floor; a shrink followed by a regrow doubles the next quiet period (up to 8 min). A replaced direct buffer is freed only by GC and the proxy allocates too little heap to trigger one, so the policy must not replace per large response (`DirectPoolChurnTest`: `[100 KiB, 8 × 1 KiB] × 100` allocates the grown buffer once; a forked `-XX:MaxDirectMemorySize=32m -XX:+DisableExplicitGC` JVM runs 5000 cycles). `clock` / `directAllocator` / `addressResolver` are per-thread test seams. **Idle threads:** the decay only runs on the owner's dispatches, so a thread that stops dispatching would keep its grown buffers for good (measured: 16 idle threads after one 3 MiB response each = 64 MiB of direct memory). `DirectIdleSweep` (row below) swaps the floor spares back in for a thread whose buffers stayed parked for `vespera.direct.idleReleaseMillis`; safety is the `lease` / `park` hand-over on the `gate` field (owner `lease`s before it reads the pool = one owner-only field read at the floors, a CAS while a buffer is grown; parks with an ordered store when the outermost pooled dispatch ends; the sweeper claims only a park stamp it saw unchanged for the whole idle period, by CAS under the state's monitor, so exactly one of lease / claim wins and no cached native address is used outside a lease). A DIRECT proxy request looks it up once (`DirectModeDispatcher`); virtual threads never create one (header encode sizes from a static hint) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/DirectIdleSweep.java` | ~361 | Releases grown pooled direct buffers of threads that stopped dispatching: weak registry of the `BridgeThreadState`s that parked a grown buffer, one low-priority daemon thread `vespera-direct-sweep` (started by the first park, ends when nothing is watched, `IDLE / 4` capped at 5 s between passes), idle period `vespera.direct.idleReleaseMillis` (default 60 s, 100 ms – 1 day, `0` = off). A swept thread that is swept again within 4 idle periods doubles its period (up to 16 min), one that held halves it: no allocate / drop churn for a thread that needs its buffer every few minutes. Released = unreachable (freed by the next GC that processes the cleaner; never freed explicitly, a reader may still hold the buffer). `drain()` (the last Spring context released its lease, or `VesperaBridge.shutdown`): every parked pair is released at once for 5 s and the thread ends as soon as nothing is watched, instead of lingering for up to the backed-off idle period with the class loader of a stopped web application. `DirectIdleReleaseTest` (hand-over stress, back-off, `BufferPoolMXBean` before / after), `DirectIdleHandOverTest` (cached addresses under a sweeper that claims every park, an owner that comes back mid-swap blocks until it is complete, failed encodes, a thread that ends, drain) |
| `libs/vespera-bridge/bench/ProxyPathBench.java` | ~420 | Proxy-path bench (servlet DIRECT / SYNC around the native call, 12-header browser GET + 2 KiB JSON POST): ns/op, bytes/op, and under Epsilon GC objects/op per class (`-Dbench.pure=true` runs without the cdylib) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/HeaderPolicy.java` | ~660 | Hop-by-hop / proxy-owned header filtering for request and response forwarding |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaBridgeAutoConfiguration.java` | ~380 | Spring Boot autoconfigure (SERVLET, after the core one): controller + `AppNameResolver` + `DispatchModeResolver` beans, all `@ConditionalOnMissingBean` |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaBridgeCoreAutoConfiguration.java` | ~79 | Web-agnostic autoconfigure (no web condition, also `web-application-type=none`): `vesperaBridgeNativeSettings` (`vespera.bridge.native.*` + `library-name` init; its destroy method releases the context's lease on the shared runtime, and the last live context to close applies a pending `shutdown-on-close` stop), `vesperaClient`; the servlet / WebFlux configurations run after it and their proxies depend on the native settings bean |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaBridgeReactiveAutoConfiguration.java` | ~157 | WebFlux autoconfigure (`REACTIVE` + `DispatcherHandler`/Reactor on classpath): `ReactiveAppNameResolver`, `ReactivePrincipalResolver`, `VesperaReactiveProxyHandler`, `VesperaReactiveHandlerMapping` (order `LOWEST_PRECEDENCE - 10`), `VesperaReactivePreflightFilter` (`cors=rust`), all `@ConditionalOnMissingBean` |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaReactiveProxyHandler.java` | ~958 | WebFlux `WebHandler`: aggregate body (`DataBufferUtils.join`, `413`) → wire → `dispatchAsync` (`doOnCancel` cancels the future; observers see `499`) or header-first streaming via `outputStreamPublisher` on the `VesperaStreamingExecutor` (saturated → `503`); a post-header `VesperaStreamAbortedException` answers the proxy `500` (`panic in Rust engine` / `response body stream error`, panicked flag) with the Rust headers discarded while uncommitted, else aborts the connection (servlet parity, `ReactiveStreamAbortTest`); package-private `Transport` seam for tests; a `java.lang.Error` inside a streamed body (`StreamFatal`) ends the stream like any other failure (proxy `500` while uncommitted, else an aborted connection; observers run) and is rethrown on the streaming thread after its slot is freed (`ReactiveStreamFatalTest`); a buffered response over the Java-side `max-buffered-response-bytes` cap flags `handler_ran` for the WARN line; streamed body buffers go out as `ReactiveBodyGroups` flush groups (~110 lines: one group per buffer, registered until subscribed; the writer cancelling or the body failing releases the buffers of the groups still queued in reactor-netty's 32-group `concatMap`, which a plain `Mono.just(buffer)` leaked — `ReactiveStreamBufferLeakTest`); an `Error` a body write died of inside the native call (cleared there, reported as a plain abort) is kept by `ChunkedSink` and handled as the `StreamFatal` it is; `discardRustOutput` is exact on every path without a header snapshot (removes one occurrence per value Rust added, restores CORS values Rust replaced) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaStreamingExecutor.java` | ~537 | Dedicated bounded pool for the WebFlux proxy's blocking streamed responses: own lock-based `Workers` pool (daemon `vespera-streaming-N`, a task goes to an idle thread first and a thread starts only when none is idle, 60 s idle timeout, unbounded queue) + `Semaphore` admission of `max-threads + max-queued`; `tryReserve()` → `Reservation` (one task, slot freed when it ends or via `cancel()` while it has not started running — a stream cancelled while queued is removed from the queue and skipped if a worker already took it, so a disconnected client never reaches Rust); `close()` on context close; `tryReserve()` is lock-free (volatile closed flag + semaphore), `Reservation.rethrowAfterRun(Error)` |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/ReactiveProxyResponse.java` / `ReactiveHeaderSource.java` | ~208 / ~169 | Reactive response writer (wire header → `ServerHttpResponse`, CORS / request-id ownership, zero-copy body, `discardRustOutput` restores the pre-Rust header snapshot for a proxy error) and request header/`remote_addr`/`scheme` source; servlet-free (verified by `ReactiveNoServletClasspathTest`); `remote_addr` text cached per resolved client address (1024-slot direct-mapped cache) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/ReactiveFormBodySupport.java` | ~320 | WebFlux twin of `FormBodySupport`: a form-urlencoded body a `WebFilter` consumed via `exchange.getFormData()` (Spring Security `CsrfWebFilter`) is rebuilt from the cached form instead of forwarding an empty body (`ReactiveFormBodyTest`, reactor-netty) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaClient.java` | ~427 | Programmatic in-process client facade (`create()` / `forApp(name)` / `get`/`post`/...): no HTTP, no proxy; package-private `Transport` seam (native impl checks `isInitialized`; unit tests fake it) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaRequest.java` | ~1000 | Client request builder: percent-encoded query, lower-cased headers, raw json/text/form/bytes/`InputStream` bodies, app, `remote_addr`/`scheme`; `send()` SYNC (`ParkingDispatch`), `sendAsync()` ASYNC, `InputStream` body → `dispatchFullStreaming`; encodes via `VesperaWireCodec`; the `sendAsync` future lives in `ClientAsyncSend.java` (~164: an executor that rejects the decode task hands it to `CompletableFuture.defaultExecutor()`, so dependent stages stay off the Tokio worker, and decodes on the completing thread only if that refuses too; the decode is O(wire header), the body is a view; completing the future from outside with a value — `completeOnTimeout`, `complete` — cancels the native task like a failure does), the `InputStream`-body wrappers in `ClientStreamedBody.java` (~243: the collector of the streamed response is flat up to 1 MiB, then 1 MiB chunks that `array()` copies once into the body's exact size (about 2× the body allocated, not 3×, `ClientStreamedResponseTest`), capped at the buffered-response cap `VesperaNativeConfig.bufferedResponseCap()` — the bidirectional native path applies none — and a stream the handler never read stays open and sendable); `sendAsync` uses `AsyncDispatch.ListeningFuture` (a `CancellingFuture` that calls its one listener itself, no `whenComplete` stage; `CancellingFuture` also cancels the native task on `obtrudeException`) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/ParkingDispatch.java` | ~83 | Virtual-thread SYNC: poll-first `AsyncDispatch.dispatchPollFirst0`, else park on the `CompletableFuture` so the carrier is never pinned (`vespera.virtualThread.pollFirst`) |
| `libs/vespera-bridge/src/main/kotlin/com/devfive/vespera/bridge/VesperaKotlin.kt` | ~96 | Kotlin client extensions (`sendAwait` via `kotlinx.coroutines.future.await`, request DSL); compiled at language/API 2.0 (`-Xsuppress-version-warnings`) so Kotlin 1.9+ consumers read it; tests in `src/test/kotlin` over the fake `Transport`; `NoSpringClasspathTest` proves the Java client runs without Kotlin on the classpath |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaResponse.java` | ~278 | Client response: status, headers (case-insensitive), body bytes/string (content-type charset), hoisted `validationErrors()`, `panicked()`; never parses domain JSON. Transport failures → `VesperaClientException` (statuses are responses) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaBridgeProperties.java` | ~926 | `vespera.bridge.*` configuration properties backing the autoconfigured defaults |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaSpringdocAutoConfiguration.java` | ~147 | Optional springdoc-openapi integration (compile-only springdoc dep): Rust `spec_url` documents fetched in-process via `VesperaOpenApiSource`; `group` mode = per-app Swagger UI definition at `/v3/api-docs/vespera/<app>` (`VesperaOpenApiDocsController` + `VesperaSwaggerUiUrls`), `merge` mode = `VesperaOpenApiMerger` `OpenApiCustomizer` (links no Jackson: tree work on `OpenApiJson`, swagger's `Json31` mapper via `SwaggerJson31` method handles, so swagger-core 2.2.x / Jackson 2 (springdoc 2.x, ≤ 3.2.0) and swagger-core 3 / Jackson 3 (springdoc 3.2.1+) both work — `testBoot3` / `test` / `testSwaggerCore3`; a failed merge, `LinkageError` included, is a WARN, never a broken `/v3/api-docs`); props `vespera.bridge.springdoc.*` (`VesperaSpringdocProperties`); merge mode parses with `OpenApiJson` (nesting bound `MAX_DEPTH` = 128 enforced by the parser, the only source of a tree, so every later recursive pass is bounded; a deeper document, or a `StackOverflowError`, skips that app with one WARN; numbers keep their text and are compared numerically only when a `BigDecimal` can hold them; a Link Object's `parameters` / `requestBody` are data, never `$ref`-rewritten; `VesperaSpringdocMergeRobustnessTest`) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/SpringdocUiPaths.java` | ~85 | Implicit proxy excludes for springdoc's Swagger UI (`springdoc.swagger-ui.path` + `<parent>/swagger-ui/**`, WebFlux also `<springdoc.webjars.prefix>/swagger-ui/**`) when the springdoc UI `SwaggerConfig` is a bean and `springdoc.swagger-ui.enabled` != false — otherwise the `/**` proxy beats springdoc-ui's resource handler; merged into `exclude-patterns` for the servlet path mappings / preflight mapping and the WebFlux mapping / preflight filter |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/SmartDispatchModeResolver.java` | ~309 | Autoconfigured default `DispatchModeResolver` choosing DIRECT / SYNC / streaming per request |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/WireHeaderStringSupport.java` | ~333 | Shared Java helpers for wire-header UTF-8 strings and JSON escaping |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaNativeLoader.java` | ~659 | Native library lookup/extraction/loading for the bridge facade (`loadNativeLibrary`: bundled first, then system path, behind the `NativeLibraryLoader` test seam); `loadFromSystemPath` combines a bundled miss + `java.library.path` failure into one error; the `.sha256` sidecar (`NativeDigestSidecar`: `sha256sum` line + `# vespera-native size=<bytes> crc32=<8 hex>`) is trusted only against the JAR entry's size and CRC-32 — a stale one (signed / stripped / shaded after bundling) logs a WARNING and the resource is hashed (`NativeStaleSidecarTest`); a stale sidecar without the size / CRC line is only found by extracting: the extracted bytes are then published under their own digest (no second read of the resource) and `StaleSidecarNote.java` (~79: `<lib>.sidecar-stale`, keyed on the JAR entry's size + CRC-32, carries no digest) makes later starts skip the sidecar instead of writing the library out again; the private-directory / ACL checks live in `NativeExtractionDir.java` (~401); `NativeCacheSweep.java` (~340): `.vespera-in-use` marker + shared file lock held while loaded, content-addressed directories unused for `vespera.native.unusedDays` (30) and owned by this user are removed, on the low-priority daemon thread `vespera-native-sweep` with the legacy temp-dir cleanup (`NativeExtractionSweep.startBackground`), never inside `init`; claims and sweeps of one JVM are serialised across class loaders by one interned-string monitor (file locks are per JVM: a second channel would skip the gate and, on POSIX, drop the other's lock when closed), and an extraction a concurrent sweep pulled the directory from (`NoSuchFileException`) is repeated once (`extractAndClaim`) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/BridgeInputChecks.java` | ~80 | Caller-side argument checks for the `VesperaBridge` entry points (request method/path/headers, `configureStreaming` ranges, direct-buffer validation incl. the read-only `out` guard) run before encoding or crossing JNI |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/BundledNativeIndex.java` | ~200 | Failure-path diagnostics: lists `native/<platform>/<file>` across classpath jars/dirs (+ known-platform probes) so a missing library names the platforms found vs the host |
| `libs/vespera-bridge-gradle-plugin/src/main/kotlin/kr/devfive/vespera/NativeJars.kt` | ~103 | `nativeJar<Platform>` classifier jar tasks + `nativeJars` + the `vesperaNative` Maven publication |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaBridgeRuntimeHints.java` / `VesperaSecurityRuntimeHints.java` / `VesperaSpringdocRuntimeHints.java` | ~31 / ~48 / ~59 | Spring AOT `RuntimeHintsRegistrar`s (native image): servlet-only `VesperaProxyController#proxy`; servlet-free Spring Security `getAuthorities`/`getAuthority` when present (imported by both the servlet and the WebFlux autoconfiguration); springdoc group mode's programmatically registered `VesperaOpenApiDocsController#openApi(String)` + merge mode's `Json31#mapper` / `ObjectMapper#readValue(String, Class)` / `#writeValueAsString` (Jackson 2 and 3, when present) (imported by `VesperaSpringdocAutoConfiguration`); JNI/resources live in the static `META-INF/native-image/kr.devfive/vespera-bridge/*-config.json` |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/ServletByteBufferWrite.java` | ~101 | Servlet 6.1 `ServletOutputStream.write(ByteBuffer)` probed once by method handle (no compile dependency; Servlet 6.0 / Boot 3 declines): the DIRECT body goes straight from the pooled direct buffer to a stream class that overrides it (Tomcat 11 `CoyoteOutputStream` copies once into its own buffer, or hands a large chunk to the socket uncopied), else the per-thread heap scratch (fixed 16 KiB, looped); `-Dvespera.direct.servletByteBufferWrite=false` disables. With compression on (`vespera.bridge.container-compression`, default = `server.compression.enabled`) only a body that fits the response buffer takes this path: Tomcat hands a larger one to `GzipOutputFilter` as direct slices and that filter allocates a `byte[]` per slice (about the body size in garbage per response), so it goes through the scratch instead (`ProxyOutputStream.tryWriteBuffer`). Reached in an autoconfigured app through `VesperaProxyHandlerAdapter`, which hands the proxy the container's response (`ProxyOutputStream` forwards the buffer; Spring's lifecycle wrapper stream, which the handler-method adapter passes, does not override the method). Streaming chunks stay `byte[]` (they already arrive as heap arrays) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/ProxyRequestBody.java` | ~333 | Buffered request-body reading of the servlet proxy: `max-buffered-request-bytes` cap, single-array / frame bounds, consumed form / multipart recovery, short-body detection, single-copy read of the servlet stream straight into the wire request array |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaProxyHandlerAdapter.java` | ~243 | Calls the proxy directly (`proxyContainerResponse`) instead of through `RequestMappingHandlerAdapter` where provably equivalent (`vespera.bridge.fast-handler-adapter`): exact controller class, built-in resolver (never ASYNC), no applicable `@ModelAttribute` advice, no other `HandlerAdapter` bean that supports the proxy's handler method, every `RequestMappingHandlerAdapter` bean exactly that class with Spring's own servlet request / response argument resolvers first for the proxy's parameters and default `WebContentGenerator` settings; mapping, interceptors, CORS and exception resolvers unchanged. The proxy gets the container's response, not Spring's lifecycle wrapper: `ProxyOutputStream` (~105) reproduces that wrapper's failure behaviour for a never-async request (`AsyncRequestNotUsableException` with Spring's messages, unusable after a failure; `ProxyContainerResponseTest` compares both wrappers operation by operation on both Spring lines) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/ExposedByteArrayOutputStream.java` | ~198 | Wire-header encode buffer exposing its backing array (no `toByteArray` copy); also the `HeaderSink` and the header-name scratch |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/ProxyRejection.java` | ~28 | Stackless client-triggerable proxy rejection (`400`, `404` outside `exposed-apps`, `413`) answered as a plain-text `ProxyErrors` response |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/VesperaBridgeContextCloseCleanup.java` | ~54 | Context-close half of `VesperaBridgeThreadLocalCleanup` for embedded servers (no `ServletRequestListener`, so Tomcat builds no per-request events) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/ReactiveProxyCall.java` | ~255 | Per-request state and buffered-path callbacks of one WebFlux proxy exchange (one object instead of a capturing lambda per Reactor stage) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/ReactiveAccept.java` | ~247 | Allocation-free `Accept` classification of the WebFlux proxy, identical to `SmartDispatchModeResolver` over the joined value |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/ReactiveRequestBody.java` | ~215 | Aggregated WebFlux request body (owned `DataBuffer` copied once into the wire, or a `byte[]`), released exactly once |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/ReactiveHeaderLines.java` | ~41 | Raw request-header field lines on Spring Framework 6.2 and 7 (`HttpHeaders.get` has different descriptors), no reflection |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/OpenApiJson.java` | ~555 | Jackson-independent JSON tree for `VesperaOpenApiMerger` (number text preserved, compared by value) |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/SwaggerJson31.java` | ~94 | swagger-core `Json31` mapper reached through method handles, so springdoc merge mode works with Jackson 2 and 3 |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/NativeDigestSidecar.java` | ~107 | Reads the Gradle plugin's `native/<platform>/<lib>.sha256` sidecar so a warm `init` verifies the cached extraction without hashing the bundled resource |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/WireHeaderSinks.java` | ~38 | Optional `WireHeaderReader.apply` sink capabilities: `FlagSink` (`panicked` / `handler_ran` metadata flags) and `ContentLengthSink` |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/DirectStash.java` | ~210 | Natives of the DIRECT overflow stash over cached pooled-buffer addresses (`address0`, `dispatchResumableAt0`, `fetchAt0`, `stream0`, `discard0`); the address safety contract lives in its class docs |
| `libs/vespera-bridge/src/main/java/com/devfive/vespera/bridge/RequestShape.java` | ~100 | Java request body/idempotency classifier used by smart dispatch-mode selection |

## CRATE DEPENDENCY GRAPH

```
vespera (OpenAPI framework)
  ├── vespera_core
  ├── vespera_macro
  ├── vespera_inprocess (optional, feature = "inprocess")
  └── vespera_jni (optional, feature = "jni", implies "inprocess")

vespera_inprocess (transport layer — no JNI deps)
  ├── axum (direct — owns Router re-export)
  ├── bytes (Bytes for zero-copy body handling)
  ├── http, http-body-util, tower
  ├── serde, serde_json
  └── tokio (rt + rt-multi-thread + sync + time — Runtime param of dispatch_from_bytes, channels,
             `Deadline` / timeouts, `block_in_place` for inline request pulls; the multi-thread
             host runtime itself with feature `runtime` / `ffi`)

vespera_jni (JNI glue — thin layer)
  ├── vespera_inprocess (via workspace, features connect-info + runtime)
  ├── jni
  └── tokio (rt-multi-thread, time — spawn / timeouts; `sync` is dev-only; the shared runtime is built in `vespera_inprocess::runtime`)

rust-jni-demo (example — depends on vespera (features jni, ffi) plus serde, serde_json, futures-util, tokio; no axum / vespera_jni / vespera_inprocess)
  └── vespera = { features = ["jni", "ffi"] }
```

## USER-FACING API

Users depend on `vespera` only. Internal crates are never depended on directly.

```toml
# Cargo.toml — the only dependency needed
[dependencies]
vespera = { version = "...", features = ["jni"] }
```

```rust
// lib.rs — all imports come from vespera
use vespera::{axum, vespera};

pub fn create_app() -> axum::Router {
    vespera!(title = "My API", version = "1.0.0")
}

vespera::jni_app!(create_app);
```

Feature flags:

| Feature | Re-exports | Adds |
|---------|-----------|------|
| `inprocess` | `vespera::inprocess` (= `vespera_inprocess`) | dispatch, register_app, envelopes; enables `vespera_inprocess/connect-info` (`remote_addr` wire field → `ConnectInfo<SocketAddr>`, which needs `axum/tokio`) |
| `jni` | `vespera::jni` (= `vespera_jni`) + implies `inprocess` | jni_app!, JNI symbol (shares the `vespera_inprocess` runtime) |
| `ffi` | `vespera::ffi_app!` / `ffi_apps!`, `vespera::inprocess::ffi` + implies `inprocess` (`vespera_inprocess/ffi` → `runtime`) | stable C ABI exported from the cdylib (`vespera_dispatch` & co.); shares the host runtime with `jni`, so one cdylib can serve both (`rust-jni-demo` does) |
| `mimalloc` (default) | (with `jni`) mimalloc as the cdylib's `#[global_allocator]` | measured -15~19% on sync/direct dispatch vs Windows HeapAlloc (`libs/vespera-bridge/docs/jni-before-after-2026-06-11.md`); weak no-op without `jni` — an `ffi`-only cdylib keeps the system allocator |
| `multipart` (default) | `vespera::multipart` (`TypedMultipart`, `FieldData`), `vespera::tempfile` | `#[derive(Multipart)]` / `schema_type!(..., multipart)` runtime + deps (tempfile, axum/axum-extra multer multipart, `http-body` (already in axum's tree), tokio rt); without it `vespera::Multipart` is a stand-in derive (`vespera_macro::MultipartFeatureDisabled`) whose `compile_error!` names the feature (trybuild `tests/ui/multipart_needs_feature.rs`, run under `--no-default-features`) |
| `validation` (default) | `vespera::Validated` | `#[derive(Schema)]` also emits `garde::Validate` when a field carries a runtime `#[schema(...)]` rule (a rule-less struct gets none); `Validated<T>` extractor + 422 envelope; `#[schema(pattern)]` is matched with ECMA-262 `\d` `\w` `\s` `\b` (ASCII classes, ECMA whitespace — what the published JSON Schema `pattern` promises; `vespera_core::pattern` (feature `pattern`, on with `validation`) rewrites them through the `regex-syntax` AST; `.`, `(?i)` folding and `\p{..}` stay regex semantics). ONE builder, `vespera_core::pattern::build` (ECMA respelling + `SIZE_LIMIT` / `DFA_SIZE_LIMIT`, as-written fallback for `(?-u)\s`), is called by the macro at expansion (`garde_emit/pattern.rs`: an invalid or over-limit pattern such as `^\p{L}{5000}$` is a compile error, trybuild `schema_pattern_too_large`) and by the generated validator (`__validation::compile_pattern`), both tested against `pattern::AGREEMENT_CASES`; should the two still disagree (different `regex` releases) the runtime rejects every value with the usual `422` and logs one ERROR (target `vespera::validation`) instead of panicking; a direct `regex` dependency with `unicode` + the cheap `perf-*` engines (no `perf-dfa`), because garde asks for `regex` with only `std` and `\p{..}` / `(?i)` need the Unicode tables (`tests/pattern_unicode.rs`, also run under `--no-default-features --features validation` by the CI `features` job) |
| `cron` | `vespera::cron` | `#[vespera::cron("...")]` jobs (UTC), started once per process by `vespera!`; without it `#[vespera::cron]` is a stand-in attribute (`vespera_macro::cron_feature_disabled`) whose `compile_error!` names the feature (trybuild `tests/ui/cron_needs_feature.rs`, run when `cron` is off); croner 5 adds no proc-macro dependencies (no `derive_builder`, no second `syn`) |
| `tracing` | (no API) forwards to `vespera_inprocess/tracing` | `vespera.dispatch` span per wire dispatch (`mode`/`method`/`route` (axum `MatchedPath` template, e.g. `/users/{id}` — never the concrete path, so path-segment secrets and per-id cardinality stay out of logs; unset when no route matched; recorded by a `route_layer` on a per-app twin router the registry hands out only while the span is recording, so the no-subscriber dispatch is unchanged; enables `axum/matched-path`)/`app`/`status`/`duration_ms`/`panicked`) + WARN/ERROR events from `error_wire` (400/413/431/503/504/5xx; other 4xx as WARN `request rejected`) and on panic unwinding out of a dispatch poll; cron diagnostics via `tracing` (target `vespera::cron`) instead of `eprintln!`; multipart temp-file I/O failures (`Other` errors, e.g. a full disk) as an ERROR event on target `vespera::multipart`; an uncompilable `#[schema(pattern)]` as an ERROR event on target `vespera::validation` (stderr without the feature). Off: no dep, `traced!` expands to the bare body. On in workspace test builds via `examples/testkit` (dev-dep) so tarpaulin covers it |
| `cron-tz` | (with `cron`) `tz = "Area/City"` support | chrono-tz IANA database (opt-in: ~7 MB generated source) |
| `matched-path` | `vespera::axum::extract::MatchedPath` | forwards `axum/matched-path` (off by default: with it axum boxes a `MatchedPath` extension into every routed request, in-process / JNI dispatch included; `tracing` + `inprocess` turns it on through `vespera_inprocess/tracing`) |
| `original-uri` | `vespera::axum::extract::OriginalUri` | forwards `axum/original-uri` (off by default: with it axum clones the request `Uri` into a boxed extension on every request; with `matched-path` together measured +3 allocations / +128 B per dispatch) |

## JNI ARCHITECTURE

```
Java (Spring Boot)              Rust (cdylib)           vespera crates
─────────────────              ──────────────          ─────────────────
VesperaBridge.init()       →   JNI_OnLoad             vespera_inprocess::register_app()
    ↓                              ↓
VesperaBridge.dispatchBytes() → JNI symbol            vespera_inprocess::dispatch_from_bytes()
    ↓                              ↓                        ↓
VesperaProxyController         catch_unwind           router.oneshot(request)
    ↓                              ↓                        ↓
ResponseEntity                 binary wire response   axum handlers
   (String OR byte[])          [u32 BE | JSON | body]
```

### Binary Wire Format

Both request and response use the same layout:

```
bytes 0..4    : u32 BE = header_json byte length N
bytes 4..4+N  : UTF-8 JSON
                  (request)  { "v":1, "method", "path",
                               "query"?, "headers"?, "app"?,
                               "remote_addr"?, "scheme"?,
                               "principal"? }
                  (response) { "v":1, "status", "headers",
                               "metadata", "validation_errors"? }
bytes 4+N..   : raw body bytes (UTF-8 text or binary —
                no encoding applied)
```

- No base64 — multipart uploads / PDFs / images travel as raw bytes.
- Request `query` (no leading `?`) is appended to `path`: with `?` when `path` has no query of its own, with `&` when it does (`/items?page=2` + `limit=10` → `/items?page=2&limit=10`), with nothing when `path` ends in `?` / `&`. The Java bridge embeds the query in `path`; both forms (and both at once) are valid (`crates/vespera_inprocess/tests/query_join.rs`).
- `"v":1` is the protocol version; mismatched versions get a `400` wire response.
- The non-panic failure modes (malformed wire, no app registered, over-cap request, timeout, …) return a valid length-prefixed wire response, so the Java decoder never has to special-case errors. A handler panic becomes a `500` wire with `"panicked":"true"` only on the JNI and C ABI entry points (`vespera_jni` / `ffi`, which catch the unwind). The Rust `dispatch_*` and `dispatch_*streaming*` functions do not catch it (no `catch_unwind` in `dispatch.rs`; the streaming entry points in `streaming.rs` document this on their `on_header` contract): it unwinds to the caller, which must catch it itself.
- `validation_errors` is an optional array hoisted from 422 JSON bodies (`{"errors":[...]}`) — original body preserved verbatim alongside.
- Optional request fields `remote_addr` (`ip:port`) and `scheme` (`http`/`https`) become the `ConnectInfo<SocketAddr>` and `http::uri::Scheme` request extensions (unparseable values are ignored; the URI stays origin-form). The Java proxy fills them from the servlet request.
- Optional request field `principal` (`null` | `{"name", "authorities"?: [string], "attributes"?: {string:string}}`) is the **trusted side channel** for the authenticated caller: only the host writes it (Java: `PrincipalResolver` bean, default `ServletPrincipalResolver` = `getUserPrincipal()` + Spring Security authorities read reflectively; `vespera.bridge.forward-principal=false` disables), never from client headers. Dispatch inserts it as the `vespera_inprocess::Principal` request extension (also `RequestEnvelope::principal` on the text API) — `Principal` is an `Arc` handle around `PrincipalData` (the fields; `Deref`), so every extraction is one refcount bump, never a field copy; the parser builds the `Arc` once; the `Principal` extractor rejects `401` when absent (`Option<Principal>` / `Extension<Principal>` also work). Parsed by `wire/header_read/principal.rs` (child module extending `Parser`; serde twin `bench_serde::de_opt_principal`), `authorities` / `attributes` capped at `MAX_PRINCIPAL_ENTRIES` = 1024 each (`400`); the Java encoder (`VesperaWireCodec.writePrincipal`) forwards at most `VesperaPrincipal.MAX_ENTRIES` (= 1024, mirrors the Rust constant) of each and logs a one-time `System.Logger` WARNING when it truncates, so an over-privileged user is not answered `400` on every request.
- `metadata` stays a string→string map; a Rust panic answers `500` with `"panicked":"true"` in it (`vespera_inprocess::panic_error_wire`), which the bridge uses for WARN logs, `DispatchEvent.panicked` and the Micrometer `outcome=PANIC` tag.
- **Header values use a Latin-1 mapping** (`crates/vespera_inprocess/src/header_latin1.rs`, documented on the Java side in `WireHeaderStringSupport`): servlet containers expose header bytes as ISO-8859-1 strings, so each byte travels as the JSON char `U+0000–U+00FF`. Request: a value whose chars are all `≤ U+00FF` maps back to one byte per char, so UTF-8 text in `U+0080..=U+00FF` (e.g. `café`) is re-encoded, not recovered; only a value with a char above `U+00FF` keeps its UTF-8 bytes (non-servlet producers). Response: every value byte (including `obs-text ≥ 0x80`, formerly rendered as `""`) becomes one char, so `HttpServletResponse.addHeader` restores the raw bytes. ASCII is byte-identical (`wire_contract.rs`); the serde A/B twin applies the same mapping.
- **A request body without `Content-Type` is given `content-type: application/json`** (`build_axum_request_inner` in `internal.rs`): every buffered / DIRECT / response-streaming path when the body is non-empty, the bidirectional path unless the headers declare `content-length: 0` (its body is not visible up front, so a chunked body still defaults). **CSRF implication:** axum's `Json<T>` content-type check then no longer stops a cross-site "simple" request — a browser can POST an untyped `Blob` (no `Content-Type`, no preflight) with the victim's cookies. Behind the bridge, rely on Spring Security CSRF protection, `SameSite` session cookies, or an `Origin` / `Sec-Fetch-Site` / custom-header check — never on a handler-side `Content-Type` check, which sees the defaulted value (bridge README, *Spring Security*). The default is a process-wide knob (default `true`, see the limits table): browser-facing apps should set `vespera.bridge.native.default-json-content-type=false` / `VesperaBridge.configureDefaultJsonContentType(false)` / `vespera_configure_default_json_content_type(0)` / `VESPERA_DEFAULT_JSON_CONTENT_TYPE=false`, so `Json<T>` answers an untyped body `415` (`tests/default_json_content_type_off.rs`).

### JNI Dispatch Modes (seven dispatch symbols + `configure*0` hooks)

**Shutdown hook:** `shutdown0(long timeoutMillis)` (Java `VesperaBridge.shutdown(Duration)`, Rust `vespera_jni::shutdown_runtime`) shuts the shared Tokio runtime down once; afterwards every dispatch answers `503` (`RUNTIME_SHUT_DOWN_MSG`) and the runtime is never rebuilt. Spring calls it on context close only with `vespera.bridge.shutdown-on-close=true` and only for a library it loaded itself via `vespera.bridge.library-name`. The native library cannot be unloaded or loaded by a second class loader (redeploys need the shared container lib or a JVM restart).

| Symbol | Java native | Mode | Memory |
|---|---|---|---|
| `Java_...dispatchBytes0` | `byte[] dispatchBytes(byte[])` (public Java wrapper passing `wireRequest.length`: no `GetArrayLength`) | sync | full body (buffered: an endless `text/event-stream` never returns; SSE belongs on `STREAMING`, which `SmartDispatchModeResolver` picks for `Accept: text/event-stream`) |
| `Java_...AsyncDispatch_{dispatch0,cancel0}` | `void dispatchAsync(CompletableFuture<byte[]>, byte[])` (public Java wrapper over package-private `AsyncDispatch`) | async, cancellable | full body |
| `Java_...dispatchStreaming` | `byte[] dispatchStreaming(byte[], OutputStream)` | sync response-streaming | chunk-bounded response |
| `Java_...dispatchFullStreaming` | `byte[] dispatchFullStreaming(byte[], InputStream, OutputStream)` | sync bidirectional streaming | chunk-bounded both directions |
| `Java_...dispatchStreamingWithHeader` | `void dispatchStreamingWithHeader(byte[], Consumer<byte[]>, OutputStream)` | sync response-streaming, header callback before first body byte | chunk-bounded response |
| `Java_...dispatchFullStreamingWithHeader` | `void dispatchFullStreamingWithHeader(byte[], Consumer<byte[]>, InputStream, OutputStream)` | sync bidirectional streaming, header callback | chunk-bounded both directions |
| `Java_...dispatchDirect0` | `int dispatchDirect(ByteBuffer, int, ByteBuffer)` (public validated wrapper over the private native) | sync, direct buffers | full body, zero Java heap arrays; the legacy direct-write tail answers a `text/event-stream` response with a bounded `500` without polling it (the `500` body is the crate-private Rust const `EVENT_STREAM_LEGACY_MSG` in `crates/vespera_inprocess/src/direct.rs`, produced Rust-side, not a Java symbol), so use the pooled `dispatchDirectPooled` (resumable stash) or a streaming mode |
| `Java_...DirectStash_{address0,dispatchResumableAt0,fetchAt0,stream0,discard0}` | package-private `DirectStash` (used by `dispatchDirectPooled`) | sync, pooled direct buffers by cached native address + overflow stash | an overflow keeps the finished response natively: fetched into a grown buffer or streamed (header-first) — the handler runs once |

All share the same wire format, registered router, and panic-safe `catch_unwind` discipline. **`DecodedResponse` (vespera-bridge 0.2.0, BREAKING):** `body()` now returns a read-only `java.nio.ByteBuffer` (zero-copy view over the wire bytes); `bodyBytes()` materialises an owned `byte[]` copy on demand — callers that previously used `body()` as `byte[]` must switch to `bodyBytes()`. The direct-buffer path (`dispatchDirect` + pooled `dispatchDirectPooled`, per-thread buffers starting at 16 KiB response / 8 KiB request, growing to `vespera.direct.maxBufferBytes` (4 MiB) and decaying back only after a quiet period (≥ 30 s and ≥ 64 dispatches that each used ≤ ¼ of them, backing off when a shrink is regrown; `BridgeThreadState.Decay`)) — a thread that stops dispatching altogether gives them back after `vespera.direct.idleReleaseMillis` (60 s, `DirectIdleSweep`) removes the two JNI region copies of `dispatchBytes`; on response overflow the raw `dispatchDirect0` returns `-(requiredSize)` (a retry re-runs the handler), while the pooled path uses `DirectStash.dispatchResumableAt0` (cached buffer addresses, no JNI buffer resolution): the finished response is stashed natively and fetched into a grown buffer (no re-run, any method); beyond the pool cap or for `text/event-stream` it raises `StashedOverflowException` and the proxy streams it from the stash. Spring autoconfigured default since vespera-bridge 0.2.0: `SmartDispatchModeResolver` (`Accept: text/event-stream` / NDJSON → `STREAMING`, small/bodyless safe (GET/HEAD/OPTIONS) → `DIRECT` ~2.2µs (on a virtual thread response-only `STREAMING`: the VT buffered path has no overflow stash), small unsafe (POST/PUT/PATCH/DELETE, idempotent or not, ≤ the 256 KiB SYNC gate) → `DIRECT` on a platform thread since 0.9.2 (the pooled resumable path runs the handler exactly once for any method: an overflow is fetched / streamed from the stash, a refused stash answers a complete `500` flagged `"handler_ran":"true"`, the legacy re-dispatch is safe-methods-only) and `SYNC` ~3.2µs on a virtual thread, else streaming ~24µs — a body that fits one 256 KiB chunk now takes the inline fast path, ~2.9µs (64 B) / ~4.6µs (64 KiB)); on virtual threads SYNC never blocks natively across a wait (`ParkingDispatch`): since 0.6 it is poll-first — `AsyncDispatch.dispatchPollFirst0` (`crates/vespera_jni/src/jni_impl_park.rs`) polls the dispatch once on the caller (ready → inline wire, pinned-call cost), and only a pending future moves to a Tokio worker while the virtual thread parks on a `CompletableFuture`; `-Dvespera.virtualThread.pollFirst=false` = old always `dispatchAsync` + `join()` (~11x p50, ~1/5 throughput for a non-waiting handler; `libs/vespera-bridge/docs/virtual-thread-park.md`, harness `bench/VirtualThreadParkBench.java`); the first poll runs **outside any Tokio task** (runtime context only) — `tokio::task::try_id()` is `None` until the handler's first wait, then the spawned task's id, and the handler may resume on another thread (`task_local!` scopes unaffected); handlers needing one stable task context opt out with `pollFirst=false`. The header-first streaming variants flush the Java `OutputStream` (empty-chunk hint) whenever the body would wait, and coalesce already-ready small frames up to the chunk size before crossing JNI. `shutdown0` drains in-flight dispatches (every mode holds a `RuntimeLease`) before stopping the runtime; a dropped `dispatchAsync` task completes its future with `503`. Opt out with `vespera.bridge.dispatch-mode=bidirectional-streaming` to restore the pre-0.2.0 default (`BidirectionalStreamingDispatchModeResolver`: provably bodyless requests — CL:0, or GET/HEAD/OPTIONS without CL/TE — downgrade to response-only `STREAMING` ~3x, 24.1→7.7µs; everything else streams both ways). `dispatchAsync` spawns the dispatch on Rust's shared Tokio runtime via `tokio::spawn` (a handler panic is caught in place by `FutureExt::catch_unwind` → the `500` panic wire, `"panicked":"true"`; the in-flight permit is released before ANY completion, on-thread rejections included, so an inline continuation that dispatches again never sees its own slot) and completes the `CompletableFuture` from a daemon-attached Tokio worker thread (`with_cached_daemon_raw_env` from `daemon_env.rs`, called from the `dispatchAsync` completion in `jni_impl_async.rs`: `GetEnv` first, `AttachCurrentThreadAsDaemon` only for unattached threads; the completion deletes its one `byte[]` local and leaves no exception pending). In-flight async dispatches are capped (`vespera.async.maxInFlight`, default 4096, 0 = unlimited) — over the cap the future completes immediately with a `503` wire. **Cancel-on-disconnect:** `AsyncDispatch.dispatch0` registers the spawned task with `vespera_inprocess::cancellable` (sharded token registry, registered before the spawn, deregistered when the future drops) and returns the token; `AsyncDispatch.linkCancellation` calls `cancel0(token)` when the Java future completes **exceptionally** (`cancel`, `orTimeout`, external `completeExceptionally` — the native side only ever completes normally), dropping the handler at its next poll and releasing the in-flight permit + `RuntimeLease` with the task; the proxy's ASYNC flow cancels on Spring async timeout / error / completion. Streaming modes stop on the first failed servlet write/flush (`LocalPush` → `ControlFlow::Break` → `StreamOutcome::SinkStopped`, body dropped before return). SYNC/DIRECT are not cancellable (disconnect only visible after the handler finished; `dispatch.timeoutMillis` is the bound). `dispatchBytes` / `dispatchDirect0` (SYNC/DIRECT) `block_on` the **same shared multi-thread runtime** from the Java caller thread, so pooled I/O resources (DB pools, HTTP clients) and detached `tokio::spawn` tasks behave identically in every dispatch mode (no per-thread runtime). `dispatchStreaming` drains the response body chunk-by-chunk via `http_body::Body::frame()` and writes each chunk to the Java `OutputStream`; it hoists 422 `validation_errors` like the buffered paths, and a body/sink failure — or a Rust panic (`VesperaStreamAbortedException.panicked()`) — after chunks were written surfaces as an `IOException` (Rust: `dispatch_streaming_with_outcome_async`) instead of a synthetic 500 after a partial body (same for `dispatchFullStreaming`, which drops the header-first dispatcher's empty flush hints: it never flushes the caller's stream mid-response, and a hint is not a delivered byte). `dispatchFullStreaming` adds request-side streaming: a `tokio::task::spawn_blocking` thread pulls chunks (default 256 KiB) from `InputStream.read(byte[])` and feeds them into axum via an `mpsc::channel`-backed `http_body::Body`, giving natural backpressure (bounded channel, default 4 slots) so 1 GiB uploads run in `O(chunk_size)` RAM (optional cap: `vespera.limits.maxStreamingRequestBytes`, default unlimited → `413`). Small-body fast path (`streaming/inline_pull.rs`): with no dispatch timeout, the first three pulls the handler makes **before returning its response** run inline on the multi-thread runtime's `block_on` (Java caller) thread, so a body that ends within them (up to two chunks + EOF) never starts the producer, channel or producer slot (Rust `bidirectional_small` bench, 64 B echo: ~10.5 → ~0.95 µs; JNI `dispatchFullStreaming` echo: 64 B ~18.9 → ~2.9 µs, 64 KiB ~24 → ~4.6 µs); pulls made while the response streams, inside a spawned task, or under a deadline always use the producer. When the handler responds early, the response waits at most ~2 s for the upload reader before detaching it.

**Streaming tuning (process-fixed after first dispatch):** chunk size via system property `vespera.streaming.chunkBytes` / env `VESPERA_STREAMING_CHUNK_BYTES` (default 256 KiB, clamped 4 KiB–8 MiB); channel capacity via `vespera.streaming.channelCapacity` / `VESPERA_STREAMING_CHANNEL_CAPACITY` (default 4, clamped 1–1024). The effective slot count is further capped so `chunkBytes * slots <= 64 MiB` (floor 1 slot; `vespera_inprocess::effective_streaming_channel_capacity`), so a large chunk gets fewer slots and peak buffered request memory stays bounded. Java API: `VesperaBridge.configureStreaming(chunkBytes, channelCapacity)` — pending-config pattern (call before `init()`; values stored pending and applied right after native load, before any dispatch; programmatic > sysprops > env > defaults). Rust-side setters: `vespera_inprocess::set_streaming_chunk_bytes` / `set_streaming_channel_capacity` (precedence: setter > env > default). The shared Tokio runtime's worker count is tunable the same way: `vespera.runtime.workerThreads` / `VESPERA_RUNTIME_WORKERS` (default: logical CPUs, clamped 1–1024) — cap it when JVM thread pools compete for the same cores; its blocking pool via `vespera.runtime.maxBlockingThreads` / `VESPERA_RUNTIME_MAX_BLOCKING_THREADS` (default 512, 1–8192).

**Limits & deadline (process-fixed after first dispatch; setter > sysprop > env > default):**

| Sysprop / env | Default | Effect |
|---|---|---|
| `vespera.limits.maxRequestBytes` / `VESPERA_MAX_REQUEST_BYTES` | 64 MiB (0 = unlimited) | buffered request size (wire header + body) cap → `413` |
| `vespera.limits.maxStreamingRequestBytes` / `VESPERA_MAX_STREAMING_REQUEST_BYTES` | 0 = unlimited | streamed request body cap → `413` |
| `vespera.limits.maxBufferedResponseBytes` / `VESPERA_MAX_BUFFERED_RESPONSE_BYTES` | 256 MiB | buffered response cap → `500` (grown with `try_reserve`; 422 hoist prefetch reads whole frames until the total exceeds 64 KiB, overshooting by at most one frame). Spring (`vespera.bridge.max-buffered-response-bytes`, default 64 MiB) forwards its own cap when neither this property, the sysprop, the env var nor `configureLimits` sets one, so the 256 MiB default applies only outside Spring (`VesperaBridgeProperties`) |
| `vespera.dispatch.timeoutMillis` / `VESPERA_DISPATCH_TIMEOUT_MS` | 0 = disabled | deadline → `504`: buffered/direct bound the whole dispatch; streaming modes bound only time-to-first-header (no total deadline once the header is committed) |
| `vespera.async.maxInFlight` / `VESPERA_ASYNC_MAX_IN_FLIGHT` | 4096 (0 = unlimited) | `dispatchAsync` + C `vespera_dispatch_async` concurrency (one shared counter, `vespera_inprocess::runtime::in_flight`) → `503` |
| `vespera.streaming.maxRequestProducers` / `VESPERA_MAX_STREAMING_REQUEST_PRODUCERS` | 256 (0 = unlimited) | concurrent bidirectional upload producers on the blocking pool; extra uploads wait for a slot |
| `vespera.streaming.inlinePulls` / `VESPERA_STREAMING_INLINE_PULLS` / `vespera_inprocess::set_streaming_inline_pulls` (Java: `VesperaBridge.configureStreamingInlinePulls(n)`, hook `VesperaNativeConfig.configureStreamingInlinePulls0`) | 3 (0 = off, max 4096) | cap on inline request-body pulls of a bidirectional dispatch; above 3 it applies to bodies that declare `Content-Length` (`ceil(len / chunk) + 1` pulls, so the producer never starts); opt-in because a handler-side timer cannot fire during an inline read |
| `vespera.request.defaultJsonContentType` / `VESPERA_DEFAULT_JSON_CONTENT_TYPE` | `true` | non-empty request body without `Content-Type` gets `content-type: application/json` (`vespera_inprocess::set_default_json_content_type`; read by every dispatch, so the first one fixes it); `false` recommended for browser-facing apps (CSRF, see the wire-format bullet) |
| (fixed) `MAX_REQUEST_HEADERS` | 1024 | more request headers → `431` (hand-rolled parser + `build_axum_request`) |

The text-envelope direct API (`RequestEnvelope` → `dispatch` / `dispatch_typed` / `dispatch_owned`) applies **neither** `dispatch_timeout` nor `max_request_bytes` (the caller already owns the whole body and the future); it does cap the header count (`431`) and the buffered response (`max_buffered_response_bytes` → `500`). Wrap it in `tokio::time::timeout` when a deadline is needed. DIRECT (`dispatchDirect0`) answers an `out` buffer below `vespera_inprocess::MIN_DIRECT_OUT_BYTES` (1 KiB) with `-(1024)` **without dispatching**, so every synthesized post-handler error wire (panic `500`, `504`, …, unit-tested to fit) lands in the buffer and a retry never re-runs a failing handler.

Java: `VesperaBridge.configureLimits(...)`, `configureDispatchTimeout(ms)`, `configureAsyncMaxInFlight(n)`, `configureMaxRequestProducers(n)`, `configureDefaultJsonContentType(bool)` (hook on `VesperaNativeConfig`, boolean sysprop; unset never crosses JNI), `configureRuntime(workers, maxBlocking)` — all return `boolean` (false + `System.Logger` warning when applied too late; `configureStreaming` stays `void` for 0.5.x binary compatibility); unset sentinels (`<= 0` runtime, `< 0` others) are never stored, so they never shadow sysprops; pending-config state lives in `VesperaNativeConfig`. Bridge JAR and cdylib must come from the same release (`configure*0` return `jboolean`). Spring: the same knobs under `vespera.bridge.native.*` (`worker-threads`, `max-blocking-threads`, `max-request-bytes`, `max-streaming-request-bytes`, `max-buffered-response-bytes`, `dispatch-timeout`, `async-max-in-flight`, `max-request-producers`, `streaming-inline-pulls`, `default-json-content-type`), forwarded by the `vesperaBridgeNativeSettings` bean before the proxy controller is created. `_default`-app dispatch resolves through a lock-free `OnceLock<Router>` fast path; named apps are also lock-free — a single `ArcSwap<HashMap<String, Router>>` load plus a hash lookup. The response wire header serializes straight from `http::HeaderMap` (zero per-header allocation) and request wire headers deserialize borrowing from the input buffer (`Cow`); both the response serialize and the request parse use **hand-rolled** writers/parsers (`wire/header_write.rs` / `wire/header_read.rs`) byte-identical to the prior `serde_json` path — the serde twins are retained private as `*_serde` for the same-run criterion A/B in `crates/vespera_inprocess/benches/dispatch.rs` (group `wire_header_serde`). The wire byte layout is locked by `crates/vespera_inprocess/tests/wire_contract.rs` and the hand-vs-serde round-trip property test in `wire.rs`.

### Rust Public API (vespera_inprocess)

| Function | Sig | Use |
|---|---|---|
| `register_app(F)` | sync | Register the default app (first-wins, BC) |
| `register_app_named(&str, F)` | sync | Register a named app for multi-app routing |
| `dispatch_from_bytes(Vec<u8>, &Runtime) -> Vec<u8>` | sync | FFI entry, blocks on runtime |
| `dispatch_from_bytes_async(Vec<u8>) -> Vec<u8>` (async) | async | inside an existing runtime |
| `dispatch_streaming_async<F>(Vec<u8>, F) -> Vec<u8>` (async) | response streaming async (422 hoisted) | `F: FnMut(&[u8]) -> ControlFlow<()>` body chunks |
| `dispatch_streaming_with_outcome_async<F>(Vec<u8>, F)` (async) | response streaming + outcome | distinguishes a mid-body abort/timeout from a completed response |
| `dispatch_streaming_with_header_async<H,F>(Vec<u8>, H, F)` (async) | response streaming, header callback first | `H: FnMut(&[u8])` fires before first body chunk |
| `dispatch_bidirectional_streaming<P,F>(Vec<u8>, P, F) -> Vec<u8>` (async) | bidirectional streaming | `P: FnMut() -> RequestChunk + Send + 'static`, `F: FnMut(&[u8]) -> ControlFlow<()>` |
| `dispatch_bidirectional_streaming_with_header<P,F,H>(Vec<u8>, P, F, H)` (async) | bidirectional streaming, header callback | header before first body chunk |
| `dispatch_into(Vec<u8>, &mut [u8], &Runtime) -> DirectWriteResult` | sync | direct-write FFI entry — wire response streamed straight into the caller's buffer (no response `Vec`); `Complete(n)` / `Overflow(exact_required)`; 422 materialised internally to keep `validation_errors` hoisting; a `text/event-stream` response answers a bounded `500` without polling the body (use `dispatch_into_async_borrowed_resumable` or a streaming dispatch) |
| `dispatch_into_async(Vec<u8>, &mut [u8]) -> DirectWriteResult` (async) | async | same, inside an existing runtime |
| `error_wire(u16, &str) -> Vec<u8>` | sync | wire-format error builder |
| `cancellable(F) -> (u64, impl Future<Output = Option<F::Output>>)` / `cancel(u64) -> bool` | sync | host-driven cancellation of a spawned dispatch (JNI `dispatchAsync` cancel) |
| `dispatch_typed(Router, &RequestEnvelope) -> ResponseEnvelope` | async | direct axum API (BC) |
| `runtime::{runtime, block_on_shared_runtime, shutdown_runtime, on_shared_runtime, ...}` | sync | feature `runtime`: the shared host runtime (JNI + C ABI) |

### C ABI (`vespera_inprocess::ffi`, feature `ffi`)

Header `crates/vespera_inprocess/include/vespera.h` (hand-written; `tests/ffi_header.rs` spells every `#[unsafe(no_mangle)]` fn under `src/` (incl. the `vespera_init` of `ffi_apps!`) and the `VesperaCallback` alias as C and requires that set to equal the header declarations, compares every `#define` with the Rust constants, and coerces each symbol to its C function-pointer type). `ffi_app!` / `ffi_apps!` (re-exported as `vespera::ffi_app!` / `ffi_apps!`, names checked at compile time like `jni_apps!`) emit `vespera_init` in the user's cdylib; the library exports the rest.

| Symbol | Contract |
|---|---|
| `int vespera_init(void)` | marks the host loaded (cron), registers the apps (first-wins → idempotent), builds the runtime; `VESPERA_ERR_REGISTRATION` / `_PANIC` / `_RUNTIME` |
| `int vespera_dispatch(req, len, uint8_t **out, size_t *out_len)` | always `VESPERA_OK` + wire response (`400` NULL/malformed, `404` app, `413`, `500` panic, `503` shut down) unless `out`/`out_len` NULL → `VESPERA_ERR_INVALID_ARGUMENT`; buffered: waits for the whole body (an endless `text/event-stream` never returns until the buffered-response cap or the dispatch timeout ends it; the C ABI has no streaming entry point) |
| `int vespera_dispatch_into(req, len, out, cap, size_t *written)` | `VESPERA_OK` (`*written` = n) / `VESPERA_OVERFLOW` (`*written` = size that run needed; each dispatching call runs the handler, so non-idempotent requests belong on `vespera_dispatch`); `cap < VESPERA_MIN_OUT_BYTES` (= `MIN_DIRECT_OUT_BYTES` = 1024; the `out` NULL with `cap` 0 size probe included) → `VESPERA_OVERFLOW` + `*written = 1024` **without dispatching**; `out` NULL with `cap != 0`, `cap > PTRDIFF_MAX` / overlapping buffers / `written` inside `req` or `out` → `VESPERA_ERR_INVALID_ARGUMENT` (checked first) (a `NULL` `req` with `len > 0` or a `len > PTRDIFF_MAX` is a `400` wire, never an overlap); a `text/event-stream` response (any status) answers a `500` wire response naming the streaming mode and its body is not read |
| `int vespera_dispatch_async(req, len, cb, user_data)` | `cb(user_data, resp, resp_len)` once (inline when rejected early — async in-flight cap `503`, `400`, `413`, shut down `503` — else on a worker; `503` on a worker when dropped by shutdown, possibly after `vespera_shutdown` returned; never when the handler still blocks its worker as the shutdown times out — `user_data` leaks); `cb` owns `resp`; buffered: `cb` receives the whole body, so an endless `text/event-stream` holds the async in-flight permit until the cap or the timeout |
| `void vespera_free(ptr, len)` | frees a response (`Box<[u8]>`); NULL no-op |
| `int vespera_shutdown(uint64_t timeout_ms)` | `shutdown_runtime`; `VESPERA_ERR_RUNTIME` when already shut down |
| `int vespera_configure_{worker_threads,max_blocking_threads,max_request_bytes,max_buffered_response_bytes,async_max_in_flight}(size_t)` / `vespera_configure_dispatch_timeout_ms(uint64_t)` / `vespera_configure_default_json_content_type(int)` (`0` = off) | C twins of the JNI `configure*0` hooks (same setters, clamping and `0` meanings; setter > env > default); call before `vespera_init`; `VESPERA_OK` / `VESPERA_ERR_TOO_LATE` (already fixed) / `VESPERA_ERR_PANIC`. No streaming knobs (the C ABI has no streaming entry point). Adding symbols / return codes does not bump `VESPERA_ABI_VERSION` (incompatible changes only) |

Sync symbols must not be called from a runtime worker (the `block_on` panic degrades to a `500` panic wire).

### Multi-app routing

**Use case**: multi-app is primarily a feature for **external-dispatcher scenarios** — JNI (Java host picks app per request via header), WebAssembly bridge, C FFI, or any in-process embedding where the host distinguishes between multiple independent vespera API surfaces.  For Rust **standalone** servers (`axum::serve(...)`), the native axum patterns (`Router::merge()`, `Router::nest()`) are more idiomatic for modularization — `register_app_named` adds no value when the same binary owns both the router registration and the HTTP entry point.

The wire header carries an optional `"app": "<name>"` field (default
omitted, or empty / whitespace-only after ASCII trimming → `"_default"` app; the name is trimmed before lookup).  Dispatch looks the name up in
`APP_ROUTERS: ArcSwap<HashMap<String, Router>>` — resolution is
lock-free (one atomic load + hash lookup) — and returns:

- 404 wire response if the (valid, trimmed) name is not registered
- 400 wire response if the (trimmed, non-empty) name fails validation (≤ 64 bytes, `[A-Za-z0-9_-]`)
- Otherwise the matching `Router` is cloned (Arc-backed) and dispatched

Two Rust-side macros assemble the single mandatory `JNI_OnLoad`:

```rust
vespera::jni_app!(create_app);                        // BC sugar for single default app

vespera::jni_apps! {                                  // multi-app primary API
    "_default" => create_app,
    "admin"    => admin_app,
    "public"   => public_app,
}
```

### Spring Boot autoconfigure (Java side)

`vespera-bridge` ships a Spring Boot autoconfiguration that wires up
`VesperaProxyController` + three strategy beans, all replaceable via
`@ConditionalOnMissingBean`:

- `AppNameResolver` (default: `HeaderAppNameResolver("X-Vespera-App", vespera.bridge.exposed-apps)`) — picks app per request. The header is client-controlled: `vespera.bridge.exposed-apps` allowlists selectable apps (others → proxy `404`, no dispatch; unset → one-time WARN on first non-default selection); the selection header is never forwarded to Rust
- `DispatchModeResolver` (default since vespera-bridge 0.2.0: `SmartDispatchModeResolver` — small/bodyless safe (GET/HEAD/OPTIONS) → `DIRECT` ~2.2µs (on a virtual thread response-only `STREAMING`: the VT buffered path has no overflow stash), small unsafe (POST/PUT/PATCH/DELETE, idempotent or not, ≤ 256 KiB) → `DIRECT` since 0.9.2 (handler runs once; `SYNC` ~3.2µs on a virtual thread), else `BIDIRECTIONAL_STREAMING` ~24µs, or ~3–5µs when the body fits one chunk (inline fast path); `vespera.bridge.dispatch-mode=bidirectional-streaming` restores pre-0.2.0 `BidirectionalStreamingDispatchModeResolver` — bodyless requests take response-only `STREAMING`, everything else bidirectional) — picks `DispatchMode`
- `PrincipalResolver` (default: `ServletPrincipalResolver`, or `PrincipalResolver.none()` with `vespera.bridge.forward-principal=false`) — the trusted principal forwarded in the `principal` wire field

Property `vespera.bridge.controller-enabled=false` disables the whole controller for BYO scenarios; `vespera.bridge.include-patterns` (default `/**`) / `exclude-patterns` (PathPattern) narrow the proxy's mapping instead — `VesperaProxyPathMappings` re-registers the `/**` `RequestMappingInfo` with the includes + an exclusion `RequestCondition` (no-op with the defaults), so excluded paths fall through to other handler mappings / static resources / `404`. The JAR ships `spring-configuration-metadata.json` (configuration processor + `additional-spring-configuration-metadata.json`; `ConfigurationMetadataTest` asserts every bound and `@ConditionalOnProperty` key is documented).  See [`libs/vespera-bridge/README.md`](libs/vespera-bridge/README.md#customization) for the customization recipes.

**WebFlux:** `VesperaBridgeReactiveAutoConfiguration` is the `REACTIVE` counterpart (the servlet one stays `SERVLET`-only; WebFlux/Reactor are `compileOnly` and `verifyPublishedPom` — finalizer of `test`, part of `check` — fails if the POM / module metadata declares any dependency). Strategy beans: `ReactiveAppNameResolver` (default `ReactiveHeaderAppNameResolver`, sharing `AppHeaderSelection` with the servlet resolver) and `ReactivePrincipalResolver` (default `ExchangePrincipalResolver`; reflective authorities in `SecurityAuthorities`). `VesperaReactiveHandlerMapping` reuses `ProxyPathPatterns.matches(PathContainer)`; `VesperaReactivePreflightFilter` routes CORS preflights to Rust (WebFlux never invokes a handler for them) unless the handler mappings would give the actual request (`Access-Control-Request-Method`, same path) to a Java handler — then Spring answers it with that handler's CORS config; the servlet `VesperaPreflightHandlerMapping` applies the same rule. `dispatch-mode`, `direct-retry-on-overflow`, `async-pool-size`, `clear-threadlocals-after-request` do not apply. Tests use `WebTestClient` / reactor-netty with a fake `Transport` and avoid the WebTestClient assertion DSL (binary-incompatible between Spring 6.2 and 7 under `testBoot3`) via `ReactiveTestSupport.call`. See the README `WebFlux` section.

### Rust side (example app — 2 lines of JNI code):
```rust
pub fn create_app() -> axum::Router { vespera!(...) }
vespera::jni_app!(create_app);
```

### Java side (user app — 1 meaningful line):
```java
VesperaBridge.init("rust_jni_demo");
SpringApplication.run(DemoApplication.class, args);
```

## SCHEMA_TYPE! MACRO

Generate request/response types from existing structs with powerful transformations.

### Key Features
- **Same-file Model reference**: `schema_type!(Schema from Model, name = "UserSchema")`
- **Cross-file reference**: `schema_type!(Response from crate::models::user::Model, omit = ["password"])`
- **SeaORM integration**: Automatic conversion of `HasOne`, `BelongsTo`, `HasMany` relations
- **Chrono conversion**: `DateTimeWithTimeZone` → `vespera::chrono::DateTime<FixedOffset>`
- **Circular reference handling**: Automatic detection and inline field generation

### Parameters
| Parameter | Description |
|-----------|-------------|
| `pick` | Include only specified fields |
| `omit` | Exclude specified fields |
| `rename` | Rename fields: `[("old", "new")]`; the JSON key stays the old one (the renamed field keeps the source's serde key: explicit `#[serde(rename)]`, else the DTO's `rename_all`) |
| `add` | Add new fields (disables auto `From`) |
| `clone` | Control Clone derive (default: true) |
| `partial` | Make fields optional for PATCH |
| `name` | Custom OpenAPI schema name |
| `rename_all` | Serde rename strategy (default: the source's, else `camelCase`) |
| `ignore` | Skip Schema derive |
| `multipart` | Derive `Multipart` instead of serde (no `From`, no relations; bare `Vec` fields get `#[form_data(default)]`) |
| `omit_default` | Drop fields with `sea_orm(default_value)` / `sea_orm(default_expr)` / an auto-increment primary key |
| `relation_adapters` | Replace a HasOne / BelongsTo relation by a wrapper type: `[("field", Wrapper)]` |

`From` (and a source container `#[serde(default)]`, kept as a DTO-building fn) is emitted only when no `add` / relation field is present and every source field is readable from the call site; a SeaORM source with relation fields gets an async `from_model(model, &DatabaseConnection)` instead (`generate_type.rs`, `from_model/`); `#[cfg]` twin fields keep their own `#[cfg]` on assignments and helpers.

## REPOSITORY SHAPE

Vespera is a **hybrid monorepo** with two workspaces co-located at the repo root:

| Workspace | Manager | Members | Purpose |
|---|---|---|---|
| Cargo (`Cargo.toml`) | cargo | `crates/*`, `examples/*`, `benches/*` — `default-members` = `crates/*` + `examples/*` (the compile-time benches build only with `--workspace` / `-p`) | OpenAPI engine, proc-macros, JNI bridge |
| Bun (`package.json`) | bun | `apps/*` (currently only `apps/landing`), `e2e/*` (currently only `e2e/devup-api`) | Marketing/docs site (Next.js); generated-client E2E checks |

`bun run ...` operates on the Node side; `cargo ...` on the Rust side. Many root
scripts deliberately cross the boundary — e.g., `prelint` runs `cargo
clippy/fmt --check` **before** oxlint touches JS (clippy also type-checks, so no separate `cargo check`).

### Common Commands

```bash
# --- Rust side ---
cargo build                           # Build all crates
cargo test --workspace                # All Rust tests
cargo test -p vespera_macro           # One crate
cargo test --test <name> -- <filter>  # Single integration test
cargo tarpaulin --out stdout          # Coverage (via `bun run posttest`)

# --- Lint / format (order matters — `prelint` runs Rust FIRST) ---
bun run lint                          # oxlint (after `cargo clippy` x6 — all-features + one no-default-features run per crate — + `cargo fmt --check`)
bun run lint:fix                      # oxlint --fix (after `cargo clippy --fix && cargo fmt`)

# --- Front-end workspace ---
bun run dev                           # `dev` in every workspace that has one (--if-present)
bun run build                         # `bun run -F ./apps/landing build`
cd apps/landing && bun dev            # Single-app dev (preferred per devfive-frontend)

# --- Tests (Bun side) ---
bun test                              # Front tests from the repo root
bun run test                          # Same, plus tarpaulin/doctests (posttest hook)
cd apps/landing && bun test           # Same tests from the app directory

# --- Release tooling ---
bun run changepacks                   # @changepacks/cli version bumps

# --- Cache differential (hit == miss) ---
# Cold, warm, mtime-reset and touched-file expansions of a crate must give the
# same tokens and the same openapi.json (`--each` touches every source file);
# a planted stale route cache must be detected (the negative control) and is
# removed however the script ends. Needs bash 4+ and GNU touch / sed (Linux,
# WSL, Git Bash; refused up front with the tools macOS ships). One run at a
# time per cache directory: a second run exits 2 while `<target>/vespera/
# .expand-diff.lock` exists.
scripts/expand-diff.sh examples/axum-example examples/rust-jni-demo
scripts/expand-diff.sh target/stress-app/r500   # after gen-stress-app.ps1 -Routes 500

# --- Perf regression triage ---
# Bisect ONE dependency across crates.io releases (exit 0 = good, non-zero = bad;
# Cargo.lock is restored afterwards). See the header of each script.
scripts/bisect-dep.sh <crate> <good> <bad> <probe command...>
./scripts/bisect-dep.ps1 -Crate <crate> -Good <v> -Bad <v> -Command '<probe>'
```

> **`prelint` gotcha:** any Rust warning fails the JS lint. Run `bun run
> lint:fix` to auto-resolve both sides.

### Frontend (`apps/landing`)

Next.js 16 App Router + React 19 + `@devup-ui/react` (build-time CSS-in-JS).
Theme tokens live in `apps/landing/devup.json` and use `$token` syntax in JSX
props only.

- `apps/landing/src/app/` holds **only** route files (`layout.tsx`, `page.tsx`,
  and route-local `_components/`) — shared components live in `src/components/`
  (per devfive-frontend conventions).
- Styling uses devup-ui shorthand props (`bg`, `p`, `w`, `_hover`,
  `[mobile,null,pc]` responsive arrays). Never `style={{...}}` or Tailwind.

### Where Tests Live

| Concern | Location |
|---|---|
| Macro unit + snapshot tests | inline `#[cfg(test)]` modules and sidecar `tests*.rs` under `crates/vespera_macro/src/` (+ `insta` snapshots in each module's `snapshots/`) |
| Macro compile-fail diagnostics | `crates/vespera_macro/tests/ui/` + `crates/vespera/tests/ui/` (trybuild, `trybuild_diagnostics.rs`; regenerate `.stderr` with `TRYBUILD=overwrite`, then review) |
| Wire parser fuzzing | `fuzz/` (cargo-fuzz, own workspace: `wire_dispatch`, differential `wire_header_parse` vs the serde twin); Java: `WireHeaderReaderFuzzTest` (seeded) |
| GraalVM metadata ↔ JNI lookups | `libs/vespera-bridge/src/test/java/com/devfive/vespera/bridge/NativeImageMetadataTest.java` (reads `crates/vespera_jni/src`: every `CachedMethod::resolve` / `call_method` / `throw_new` / `jni_str!` class must be in `jni-config.json`; any other JNI lookup API call fails until an extraction rule covers it; pins the audited `jni` crate version — on a bump re-trace with `-agentlib:native-image-agent` over the demo-app E2E suite) |
| Validated/422 contract | `crates/vespera/tests/validated_extractor.rs`, `crates/vespera/tests/jni_validation.rs`: envelope built via `#[derive(Serialize)]` structs (not `serde_json::json!`); exact bytes locked by `insta::assert_snapshot!` in `validated_extractor.rs` |
| Core unit tests | `crates/vespera_core/src/**` inline `#[cfg(test)]` |
| JNI end-to-end | `examples/rust-jni-demo` (Rust + Java + Gradle); WebFlux: `java/demo-reactive-app` (`ReactiveProxyE2ETest`, real cdylib, no servlet API) |
| Java proxy / client allocation budgets | `libs/vespera-bridge/src/test/java/com/devfive/vespera/bridge/*AllocationBudgetTest.java` (`AllocationBudget`: bytes per request on the calling thread via `ThreadMXBean.getThreadAllocatedBytes`, smallest of 5 rounds after warm-up, budget = value when written + 12 %; run in the ordinary `./gradlew test` on both Spring lines, `-Dvespera.allocBudget.print=true -i` prints the measured values): servlet DIRECT GET / 2 KiB POST through the real `VesperaProxyController.proxy` with the native call replaced by a canned wire copy (`ServletProxyFakes`, package-private seam constructor), WebFlux buffered GET / POST through `VesperaReactiveProxyHandler.handle` net of the mock-exchange harness, `VesperaClient` GET / POST over a fake `Transport`. The regression gate of the proxy-layer allocation work: `bench/ProxyPathBench.java`, `ControllerPathBenchTest`, `ReactiveProxyAllocBench`, `ClientAllocBench` are opt-in and run in no workflow |
| Front tests | `apps/landing/src/__tests__/` (`bun test` + `bun-test-env-dom`) |
| OpenAPI → TS client E2E | `e2e/devup-api/` (`bun test`): `examples/axum-example/openapi.json` → `@devup-api/generator` (pinned) → `df/api.d.ts` (gitignored) → `tsc --noEmit` over `src/calls.ts` (positive calls + `@ts-expect-error` precision probes), plus `@devup-api/fetch` requests against a stubbed `fetch`. Known generator gaps are listed at the top of `src/calls.ts` |

> **Front tests need the bun preloads.** `bunfig.toml` preloads
> `@devup-ui/bun-plugin` (without it every `@devup-ui/react` component throws
> `Cannot run on the runtime`) and `bun-test-env-dom` (happy-dom + readable HTML
> snapshots). Bun reads `bunfig.toml` only from the CWD, so the file is mirrored
> at the repo root and in `apps/landing/` — `bun test` works from either. The
> devup plugin also resolves `devup.json` / writes `df/` relative to the CWD;
> the root `devup.json` is a one-line `extends` of `apps/landing/devup.json` so
> both runs extract identical classes (the generated `df/` self-ignores).
> Components pulling context from `app/layout.tsx` (e.g. `useHeader`) must be
> wrapped in the same providers inside the test.

`insta` snapshots — run `cargo insta review` to accept drifts.

### Pre-Commit (Husky)

`bun run prepare` (run by `bun install`) installs husky, but the repository
ships **no** `.husky/` hook on purpose: `bun run lint` runs both full clippy
feature sets through `prelint`, minutes on a cold target dir (every fresh
worktree), far too slow for every commit. The gate is the CI `lint` job, which
runs the same commands (`cargo fmt --all --check`, both clippy sets,
`cargo doc`, version alignment, oxlint, `bun test`) on every PR; run
`bun run lint` (or `bun run lint:fix`) yourself before pushing. A local
`.husky/pre-commit` you add is honoured — never bypass hooks with
`--no-verify`; fix the underlying finding.

## CONVENTIONS

- **File size cap**: every source file stays ≤ 1000 lines. Unit tests live **inline** (`#[cfg(test)] mod tests`) whenever code + tests fit the cap; only when they don't, tests move to sidecar child modules (`<module>/tests.rs`, `<module>/tests_<topic>.rs` — `use super::*` semantics preserved). Token-stream assertions use rstest cases + insta snapshots (explicit per-case snapshot names; `prettyplease` for item output) instead of `contains` probes.
- **Rust 2024 edition** across all crates
- **Workspace dependencies**: Internal crates use `{ workspace = true }`
- **Test frameworks**: `rstest` for unit tests, `insta` for snapshots
- **No `build.rs`**: All code gen via proc-macros at compile time
- **No direct axum dep in examples**: Use `vespera::axum` re-export
- **No direct vespera_jni/vespera_inprocess dep**: Use `vespera` features (examples and user crates; the unpublished `fuzz/` harness depends on `vespera_inprocess` for its `bench_support` oracle)
- **Java package**: `com.devfive.vespera.bridge` (fixed for JNI symbol stability)
- **Java build**: Gradle (Kotlin DSL), published to Maven Central (`kr.devfive:vespera-bridge`, `kr.devfive:vespera-bridge-gradle-plugin`) via changepacks → `./gradlew publishToMavenCentral` (vanniktech maven-publish + GPG in-memory signing); both apply `org.cyclonedx.bom` (SBOM, see CI notes)
- **One version for every package**: the five `vespera*` crates, `vespera-bridge` and the Gradle plugin always share a version. List **all seven** packages in every `.changepacks/changepack_log_*.json` with the **same** level (0.x: breaking = `Minor`); `bun scripts/check-version-alignment.ts` (CI lint job) fails otherwise. The documented version pins (landing site + `REPO_DOCS` in `scripts/check-version-alignment.ts`: root / bridge / JNI-demo READMEs, `SKILL.md`, the `vespera` crate docs) are checked by the same script and follow automatically: the release job's version-PR step runs `bun scripts/sync-landing-versions.ts` (plus `cargo update --workspace`) on `changepacks/main` and dispatches CI on it, so the version PR carries checks before it is merged.

## ANTI-PATTERNS (THIS PROJECT)

- **NEVER** add `build.rs` - macro handles compile-time generation
- **NEVER** manually register routes - `vespera!` macro discovers them
- **NEVER** write OpenAPI JSON by hand - generated from code
- **NEVER** write JNI boilerplate in examples - use `vespera::jni_app!` macro
- **NEVER** parse domain JSON in Java - Spring is a proxy, Rust owns business logic
- **NEVER** depend on axum directly in examples - use `vespera::axum`
- **NEVER** depend on `vespera_jni` or `vespera_inprocess` directly - use `vespera` features (examples and user crates; the unpublished `fuzz/` harness depends on `vespera_inprocess` for its `bench_support` oracle)
- **NEVER** put transport logic in vespera core - use `vespera_inprocess` / `vespera_jni`
- Route functions **MUST** be `pub async fn`

## COMMANDS

```bash
# Development
cargo build                    # Build all crates
cargo test --workspace         # Run all tests
cargo test -p vespera_macro    # Test macros only
cargo test -p rust-jni-demo    # Test JNI demo

# Run axum example
cd examples/axum-example
cargo run                      # Starts server on :3000

# Run JNI demo (standalone Rust server)
cargo run -p rust-jni-demo     # Starts server on :3000

# Run JNI demo (Java + Rust)
# (demo resolves the bridge AND the Gradle plugin from mavenLocal — same as CI)
(cd libs/vespera-bridge-gradle-plugin && ./gradlew publishToMavenLocal)
(cd libs/vespera-bridge && ./gradlew publishToMavenLocal)
cargo build -p rust-jni-demo --release
cd examples/rust-jni-demo/java && ./gradlew :demo-app:bootJar
java -jar demo-app/build/libs/demo-app-0.1.0.jar

# Check generated OpenAPI
cat examples/axum-example/openapi.json

# Java side (the suites the jni-e2e CI job runs)
cd libs/vespera-bridge && ./gradlew test          # bridge unit suite
cd libs/vespera-bridge-gradle-plugin && ./gradlew test  # Gradle plugin suite
cd examples/rust-jni-demo/java && ./gradlew :demo-app:test  # JNI E2E

# CI: jni-e2e job (JDK 17 on ubuntu/windows/macos + ubuntu-24.04-arm +
# macos-15-intel; JDK 21/25 on ubuntu) runs the vespera-bridge
# unit suite AND the demo-app E2E tests (incl. StreamingClosureStressTest and
# StreamingBufferGcStressTest: a child JVM under -Xmx64m -Xcheck:jni streaming
# through the weakly held >64 KiB arrays under System.gc() pressure, with the
# JNI global / weak reference balance read from -Xlog:oopstorage+ref);
# the JDK 17 legs also run the vespera-bridge-gradle-plugin test suite.
# It is also the coverage for `crates/vespera_jni`, which tarpaulin excludes
# (`#![cfg(not(tarpaulin_include))]`) because its symbols need a live JVM.
# See .github/workflows/CI.yml

# Other CI gates (.github/workflows/CI.yml). The main-only changepacks release
# job, the only job that receives publish secrets, waits for exactly its `needs:`
# list: lint, msrv, deny, sbom, test, test-os, test-alpine, cache-differential,
# jni-e2e, miri, loom, features.
# The gates below that are not in that list are not release gates (see each
# entry: semver is PR-only; minimal-versions, fuzz-build and native-image are
# not gates; rust-branch-coverage is observational):
#   lint     cargo fmt --all --check + both clippy feature sets (= `prelint`:
#            `--all-targets --all-features`, then one no-default-features run
#            per package (`-p vespera`, `-p vespera_core`, `-p vespera_macro`,
#            `-p vespera_inprocess`, `-p vespera_jni`, five separate
#            invocations: a single multi-`-p` run unifies features across the
#            packages, so vespera_inprocess would be linted with vespera_jni's
#            connect-info + runtime on), never `--workspace`, whose feature
#            unification hides defaults-off builds),
#            bun install --frozen-lockfile, oxlint, bun test
#   msrv     cargo check --all-features on Rust 1.88 (`rust-version` in the root
#            Cargo.toml) for the 5 published crates — examples need newer Rust
#   deny     cargo deny check (deny.toml: advisories, licenses, bans, sources)
#   sbom     scripts/sbom.sh: CycloneDX SBOMs of all 7 packages (5 crates via a
#            hash-pinned cargo-cyclonedx; both Java libs via org.cyclonedx.bom
#            `cyclonedxDirectBom`), uploaded as the `sbom` workflow artifact
#   test-os  cargo test --workspace on windows-latest + macos-latest
#   test-alpine vespera_macro unit tests + axum-example in `rust:alpine` (a musl
#            build host: `std::env::args_os()` is empty inside a proc macro there,
#            see `env_access::process_args`) and its openapi.json unchanged
#   cache-differential scripts/expand-diff.sh over the two
#            example crates: cold, warm, mtime-reset and touched-file expansions
#            must give the same tokens and the same openapi.json (hit == miss),
#            and a planted stale route cache must NOT (its negative control: a
#            comparison that cannot fail proves nothing). A release gate since
#            the control exists: it builds two crates and compares files, no
#            timing and no network beyond the dependency fetch every job makes
#   semver   (PRs only, not a release gate) cargo-semver-checks per published
#            crate; release type is read from .changepacks/changepack_log_*.json,
#            so an intentional break must be declared as a Minor (0.x) / Major bump
#   miri     cargo miri nextest run (pinned nightly) over every vespera_inprocess
#            unit test + the JNI-free unsafe helpers of vespera_jni;
#            `#[cfg_attr(miri, ignore = "...")]` only for child-process or
#            pathologically slow tests (`.config/nextest.toml` default-miri)
#   loom     RUSTFLAGS="--cfg vespera_loom" cargo test --release --lib loom_
#            (LOOM_MAX_PREEMPTIONS=3) `-p vespera_inprocess --features
#            runtime`: runtime lease gate vs shutdown drain
#            (`runtime/gate.rs`) and the async in-flight cap shared by JNI and
#            the C ABI (`runtime/in_flight.rs`), the host-thread `Parker` (`park.rs`) and the
#            producer finish protocol on the real `BidiShared` (`streaming/shared.rs`). Custom cfg, NOT
#            `cfg(loom)` — that flips tokio into its own loom build
#   features per-package feature isolation (`-p`, never `--workspace`: the
#            examples' features unify into workspace builds): `cargo hack
#            check --each-feature --no-dev-deps` for vespera + vespera_inprocess
#            (RUSTFLAGS=-D warnings), `cargo test -p vespera
#            --no-default-features`, trybuild under `--features cron` /
#            `cron-tz` + `--no-default-features --features cron --lib cron`,
#            `cargo test -p vespera_inprocess --no-default-features` and
#            `--no-default-features --features ffi` — the only place the
#            feature-OFF UI cases (`cron_tz_needs_feature`,
#            `multipart_needs_feature`) and `time_zone_without_feature` run
#   bench           (bench.yml, PRs touching crates/**, Cargo.toml/.lock)
#                   criterion gate on the
#                   in-process hot path (+ streaming_path): merge base vs
#                   head, 5 interleaved paired rounds, FAIL iff median > +10%
#                   AND every round > +5% (scripts/bench-interleaved.sh; also
#                   fails when no bench could be compared — a gate that
#                   measured nothing; not timed at all when objcopy finds
#                   byte-identical code and data sections on both sides, e.g.
#                   a vespera_macro-only PR: both builds share one
#                   --remap-path-prefix set and one SOURCE_DATE_EPOCH, since C
#                   __TIME__ strings made every Linux pair differ)
#   jni-bench-gate  (jni-bench-gate.yml, PRs touching crates/vespera* /
#                   libs/vespera-bridge / rust-jni-demo's Rust side /
#                   Cargo.toml/.lock / its scripts) the same rule over real
#                   JNI dispatch: rust-jni-demo cdylib (pinned alignment
#                   RUSTFLAGS) + bridge JAR per side, one fresh JVM per side per
#                   round running libs/vespera-bridge/bench/JniDispatchBench.java
#                   (sync / direct / streaming GET, 64 KiB full-streaming POST,
#                   async GET, VesperaClient 16 KiB text echo); logic in
#                   scripts/jni-bench-interleaved.sh +
#                   scripts/jni-bench-compare.ts (unit-tested by `bun test`).
#                   Local: CARGO_JOBS=2 scripts/jni-bench-interleaved.sh origin/main
#                   jni-bench.yml stays nightly + informational (*BenchTest suite).
#   minimal-versions (not a release gate: transitive deps float, so an
#            upstream release can break it) workspace narrowed to crates/*,
#            `cargo +nightly-2026-08-29 update -Z direct-minimal-versions`, then
#            `cargo check --all-features` of the 5 published crates — keeps
#            direct-dependency lower bounds honest (tokio >= 1.55, what the
#            manifests ask for and the release the host-thread refusal probe
#            in `runtime/host.rs` is tested against (`task::try_id` alone
#            needs 1.41); proc-macro2 >= 1.0.100 for `Span::local_file`)
#   fuzz-build (not a release gate) `cargo fuzz build` of fuzz/ on pinned nightly
#   native-image (native-image.yml, workflow_dispatch only, never a gate)
#            GraalVM CE 25 `-PnativeImage :demo-app:nativeCompile` (bridge +
#            plugin as --include-build, no mavenLocal) + scripts/native-image-smoke.sh
#            (direct / overflow / sync / async-on-virtual-threads / SSE /
#            bidirectional / 422 / panic). Local Windows needs MSVC (vcvars64).
# Fuzz workflow (.github/workflows/fuzz.yml, weekly + workflow_dispatch, never a
# gate): runs every fuzz/ target for a bounded time (default 600 s each) and
# uploads crash reproducers; its `map-leaf-oracle` job runs the long (2500-case)
# rustc oracle of `vespera_macro` (`cargo test` runs a fixed-seed slice of 400). Dependabot (.github/dependabot.yml): weekly grouped
# minor/patch PRs for cargo, the three Gradle builds, bun and github-actions
# (dtolnay/rust-toolchain + changepacks/action are branch-pinned → ignored).
# Third-party actions are pinned to commit SHAs, the tarpaulin container to
# `<version>@sha256:<digest>`, and the Gradle wrappers twice: every job that
# runs a gradlew starts with gradle/actions/wrapper-validation (the committed
# gradle-wrapper.jar files) and each gradle-wrapper.properties carries the
# distribution's `distributionSha256Sum` (bump it with distributionUrl, from
# services.gradle.org/distributions/gradle-<v>-bin.zip.sha256). Workflows default to
# `permissions: contents: read`. After changepacks publishes (even partially),
# the release job runs scripts/release-artifacts.sh: it collects the published
# .crate files (sha256 checked against crates.io) + JARs and regenerates the
# SBOMs from the released commit in a temp worktree — that commit is the one
# every published crate's .cargo_vcs_info.json names (they must agree; HEAD
# only when no crate was published). Every per-package step (download,
# checksum, JAR, SBOM — scripts/sbom.sh also keeps going past a package it
# cannot describe) is isolated: a package that fails is skipped, the rest are
# still collected (the step output `any` is written on every exit), then
# uploaded as the `release-attestation-subjects` artifact. Only the separate `attest` job
# (needs: changepacks; no checkout) has `id-token: write` + `attestations: write` —
# the release job runs the unpinned changepacks CLI + build code and must not mint
# OIDC tokens. The `attest` job runs two shell steps besides GitHub's own actions
# (`actions/download-artifact` fetching `release-attestation-subjects`, and the
# attest actions): a manifest read that validates every row first (paths must be the
# names this script writes under artifacts/ and sbom/, no `..`, no absolute path,
# a missing file fails the job) and a best-effort SBOM upload to the releases. It runs
# actions/attest-build-provenance (all files) + one actions/attest SBOM
# attestation per package and attaches the SBOMs to the GitHub releases (best
# effort); "Re-run failed jobs" re-attests without publishing again.
# Re-attest an already published release (attest job never ran / failed for
# good, e.g. 0.6.0): .github/workflows/reattest.yml (workflow_dispatch on main,
# input `version`) runs `scripts/release-artifacts.sh --from-registries <v>`
# (downloads crates.io / Maven Central / Plugin Portal files with checksum
# checks; released commit = the seven changepacks tags `<name>(<path>)@<v>`,
# which must agree and match each crate's .cargo_vcs_info.json; SBOMs from the
# current scripts/sbom.sh on that commit), then a copy of the `attest` job
# (keep in sync). Verify with --signer-workflow .../reattest.yml (SECURITY.md).
# vespera-bridge also publishes its SBOM to Maven Central (classifier
# `cyclonedx`); the Gradle plugin's is NOT on its publication (the Plugin Portal
# rejects JSON artifacts). User-facing verification: SECURITY.md.
cargo deny check                                   # local equivalent of `deny`
cargo +nightly-2026-08-29 miri nextest run -p vespera_inprocess --features ffi --lib \
  --target x86_64-unknown-linux-gnu                # local `miri` (Linux target: tokio's
                                                   # Windows IOCP driver is unsupported)
RUSTFLAGS="--cfg vespera_loom" CARGO_TARGET_DIR=target/loom \
  cargo test --release -p vespera_inprocess --features runtime --lib loom_  # local `loom`
cargo +1.88 check --all-features -p vespera -p vespera_core -p vespera_macro \
  -p vespera_inprocess -p vespera_jni              # local equivalent of `msrv`

# Rust BRANCH coverage (observational — the rust-branch-coverage CI job, which
# never gates). tarpaulin cannot measure it at all: `--branch` is literally
# "NOT IMPLEMENTED". cargo-llvm-cov can, on nightly. Read it as a trend only —
# rust-lang/rust#124118 does not instrument `?`, `.await`, match arms /
# or-patterns, or ANY macro-expanded branch, so vespera_macro's generated code
# is dropped from the denominator rather than reported as uncovered.
# `--branch` goes on the instrumented run; `report` rejects it.
cargo +nightly llvm-cov --branch --workspace --no-fail-fast --no-report
cargo llvm-cov report --summary-only \
  --ignore-filename-regex '(benches|examples|vespera_jni)'
```

## NOTES

- Macro performs **filesystem I/O at compile time** - may affect IDE performance
- OpenAPI files are **regenerated on every build** when `openapi = "..."` specified
- `CARGO_MANIFEST_DIR` env var used to locate `src/routes/` folder
- Generic types in schemas require `#[derive(Schema)]` on all type params
- JNI native library can be bundled inside the fat JAR for single-file deployment
- `VesperaBridge.init()` auto-extracts bundled native lib to temp, falls back to system path
- JNI dispatch perf benchmarks: `libs/vespera-bridge/docs/jni-before-after-2026-06-11.md` (note: root `/docs` is gitignored); PR regression gate: `jni-bench-gate.yml` (harness `libs/vespera-bridge/bench/JniDispatchBench.java`)
- `target/vespera` build files of `vespera!` / `export_app!` (all best-effort caches, never `include_str!` inputs unless content-addressed): `routes-<tag>.cache` (header JSON line, then the metadata JSON; freshness decided on the header), `cron-<crate tag>.cache` (per-file `#[cron]` walk summaries with each file's fingerprint and content hash, invalidated as a whole by the `--cfg` set / `--test` / crate name / `--extern` names / macro build — `vespera_impl/cron_discovery/persist.rs`), `tags-<crate tag>.registry` (invocation tag → last day seen; tags unseen 30 days lose their files — `vespera_impl/tag_gc.rs`). `VESPERA_PROFILE=1` prints per-stage times plus work counters (`vespera_impl/profile.rs`). No record trusts mtime + length alone (`vespera_macro/src/trust.rs`): a file modified within 2 s of its reader is recorded unverified and compared by content hash (git's racy-timestamp rule), Unix fingerprints include ctime + inode, a hit that fell back to content restamps its record, and `VESPERA_CACHE_VERIFY=content` verifies everything by content (README, *Build cache and file timestamps*)
- `vespera_macro` file_cache: per-macro-invocation epoch caching of `fs::metadata` (`bump_epoch` called at every file-cache-reaching entry point — `vespera!`, `schema_type!`, `schema!`, `export_app!`, `#[derive(Schema)]`, `#[route]`, `#[cron]`); `collector.rs` clone-optimized
- `schema_type!` struct lookups through the module tree (a source in an inline `mod` or behind `#[path]`, a bare name the call site imports, a re-export) read one in-memory index per module (`crates/vespera_macro/src/schema_macro/module_scope/struct_index.rs`, no `target/vespera` file): the source file is parsed once per content, not once per call (300 DTOs of one 519 KB file: 320 parses and 51.3 s of `schema_type!` before, 22 parses and 1.1 s after)
