# VESPERA PROJECT KNOWLEDGE BASE

**Generated:** 2026-03-21
**Branch:** main

> This file is the **single source of truth** for repository conventions.
> `CLAUDE.md` is intentionally a one-line redirect (`@AGENTS.md`) — never duplicate
> guidance into CLAUDE.md. Area detail lives in the per-directory `AGENTS.md` files listed under
> AREA GUIDES; keep it there, not here (this file is loaded into every session).

## OVERVIEW

Vespera is a fully automated OpenAPI 3.1 engine for Axum - delivers FastAPI-like DX to Rust. Zero-config route discovery via compile-time macro scanning.

Also provides in-process dispatch (`vespera_inprocess` crate) and JNI integration (`vespera_jni` crate) for embedding Rust axum apps inside Java/Spring applications without HTTP overhead, plus a stable C ABI (`vespera_inprocess::ffi`, feature `ffi`) for non-JVM hosts (C/C++, Go, Python ctypes, .NET, Node).

## AREA GUIDES (read before working there)

Detail that only matters inside one area lives next to it. Each directory below has an
`AGENTS.md` plus a one-line `CLAUDE.md` (`@AGENTS.md`), so Claude Code loads it when it
works with files there; any other agent must read it first.

| Working in | Read | Holds |
|---|---|---|
| `crates/vespera`, `crates/vespera_core` | `crates/vespera/AGENTS.md` | user-facing capabilities, feature flags, key files (docs routes, cron, multipart, gzip) |
| `crates/vespera_macro` | `crates/vespera_macro/AGENTS.md` | macro internals, caches, `schema_type!` reference, key files |
| `crates/vespera_inprocess` | `crates/vespera_inprocess/AGENTS.md` | binary wire format, Rust dispatch API, C ABI, multi-app routing, key files |
| `crates/vespera_jni` | `crates/vespera_jni/AGENTS.md` | JNI dispatch modes / symbols, shutdown, streaming tuning, limits & deadline table, key files |
| `libs/vespera-bridge`, `libs/vespera-bridge-gradle-plugin`, `examples/rust-jni-demo/java` | `libs/vespera-bridge/AGENTS.md` | Spring autoconfigure, WebFlux, Java key files, Java test gates |
| `apps/landing`, `e2e/*` | `apps/landing/AGENTS.md` | Next.js / devup-ui rules, bun test preloads |
| `.github/`, release or CI questions | `.github/AGENTS.md` | every CI gate, what is and is not a release gate, attestation flow |

A wire-format, limit or dispatch-mode change touches Rust and Java: read the
`vespera_inprocess`, `vespera_jni` and bridge guides together.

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
| MCP server (`#[route(.., mcp)]`) | `crates/vespera_macro/src/mcp/`, `crates/vespera/src/mcp/` | Tools from the OpenAPI document at compile time; endpoint and calls at runtime |
| MCP events (`mcp_events!`) | `crates/vespera_macro/src/mcp/events.rs`, `crates/vespera/src/mcp/events/` | Schemas at compile time; subscriptions and signed webhooks at runtime |
| Test new features | `examples/axum-example/` | Add route, run example |
| In-process dispatch | `crates/vespera_inprocess/src/dispatch.rs` | RequestEnvelope → Router → ResponseEnvelope; wire + direct-write entry points |
| Wire header parse/serialize | `crates/vespera_inprocess/src/wire/` | Hand-rolled `header_read` (request parse) + `header_write` (response serialize); byte-identical to serde_json, whose twins are kept private (`*_serde`) for the criterion A/B |
| WebSockets | `crates/vespera_macro/src/parser/websocket.rs` (document), `crates/vespera_inprocess/src/ws.rs`, `crates/vespera_jni/src/jni_impl_ws.rs`, `WebSocketTunnel.java` | axum's extractor on its own server; behind Spring the server speaks the protocol and messages cross JNI |
| App factory (FFI pattern) | `crates/vespera_inprocess/src/registry.rs` | register_app(), resolve_app_router() |
| JNI integration | `crates/vespera_jni/src/jni_impl.rs` | re-exports the shared runtime (`vespera_inprocess::runtime`), JNI symbol export; `jni_app!` / `jni_apps!` in `crates/vespera_jni/src/lib.rs` |
| C ABI (non-JVM hosts) | `crates/vespera_inprocess/src/ffi.rs` + `include/vespera.h` | `extern "C"` symbols, `ffi_app!`/`ffi_apps!`; keep the header and `tests/ffi_header.rs` in sync |
| Shared host runtime | `crates/vespera_inprocess/src/runtime.rs` | lazy build, leases, hooks, shutdown (JNI re-exports it) |
| Java bridge library | `libs/vespera-bridge/` | com.devfive.vespera.bridge package |
| JNI demo (Rust) | `examples/rust-jni-demo/src/` | Routes + vespera::jni_app! |
| JNI demo (Java) | `examples/rust-jni-demo/java/` | Spring Boot proxy app |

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

Feature flags (table with what each adds: `crates/vespera/AGENTS.md`): `inprocess`, `jni`, `ffi`, `mimalloc` (default), `multipart` (default), `validation` (default), `cron`, `tracing`, `cron-tz`, `mcp`, `mcp-events`, `ws`, `matched-path`, `original-uri`.

## REPOSITORY SHAPE

Vespera is a **hybrid monorepo** with two workspaces co-located at the repo root:

| Workspace | Manager | Members | Purpose |
|---|---|---|---|
| Cargo (`Cargo.toml`) | cargo | `crates/*`, `examples/*`, `benches/*` — `default-members` = `crates/*` + `examples/*` (the compile-time benches build only with `--workspace` / `-p`) | OpenAPI engine, proc-macros, JNI bridge |
| Bun (`package.json`) | bun | `apps/*` (currently only `apps/landing`), `e2e/*` (`e2e/devup-api`, `e2e/mcp-events`) | Marketing/docs site (Next.js); E2E checks with the clients others wrote |

`bun run ...` operates on the Node side; `cargo ...` on the Rust side. Many root
scripts deliberately cross the boundary — e.g., `prelint` runs `cargo
clippy/fmt --check` **before** oxlint touches JS (clippy also type-checks, so no separate `cargo check`).

### Common Commands

```bash
# --- Rust side ---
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

### Where Tests Live

| Concern | Location |
|---|---|
| Macro unit + snapshot tests | inline `#[cfg(test)]` modules and sidecar `tests*.rs` under `crates/vespera_macro/src/` (+ `insta` snapshots in each module's `snapshots/`) |
| Macro compile-fail diagnostics | `crates/vespera_macro/tests/ui/` + `crates/vespera/tests/ui/` (trybuild, `trybuild_diagnostics.rs`; regenerate `.stderr` with `TRYBUILD=overwrite`, then review) |
| Wire parser fuzzing | `fuzz/` (cargo-fuzz, own workspace: `wire_dispatch`, differential `wire_header_parse` vs the serde twin); Java: `WireHeaderReaderFuzzTest` (seeded) |
| Validated/422 contract | `crates/vespera/tests/validated_extractor.rs`, `crates/vespera/tests/jni_validation.rs`: envelope built via `#[derive(Serialize)]` structs (not `serde_json::json!`); exact bytes locked by `insta::assert_snapshot!` in `validated_extractor.rs` |
| Core unit tests | `crates/vespera_core/src/**` inline `#[cfg(test)]` |
| JNI end-to-end | `examples/rust-jni-demo` (Rust + Java + Gradle); WebFlux: `java/demo-reactive-app` (`ReactiveProxyE2ETest`, real cdylib, no servlet API) |
| Front tests | `apps/landing/src/__tests__/` (`bun test` + `bun-test-env-dom`) |
| OpenAPI → TS client E2E | `e2e/devup-api/` (`bun test`): `examples/axum-example/openapi.json` → `@devup-api/generator` (pinned) → `df/api.d.ts` (gitignored) → `tsc --noEmit` over `src/calls.ts` (positive calls + `@ts-expect-error` precision probes), plus `@devup-api/fetch` requests against a stubbed `fetch`. Known generator gaps are listed at the top of `src/calls.ts` |
| MCP events → their receivers E2E | `e2e/mcp-events/` (`bun test`): builds and runs `examples/axum-example` with cargo, subscribes through the transport of `@modelcontextprotocol/client` (pinned to the version OpenClaw has) and verifies the webhooks with `standardwebhooks` |

> **Front tests need the bun preloads** (`bunfig.toml`, mirrored at the repo root and in `apps/landing/`): see `apps/landing/AGENTS.md`.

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
- **One version for every package**: the five `vespera*` crates, `vespera-bridge` and the Gradle plugin always share a version, and the crates require each other at exactly that version (`=` in the root `[workspace.dependencies]`; changepacks rewrites it): the macro writes code for the `vespera` it was released with. List **all seven** packages in every `.changepacks/changepack_log_*.json` with the **same** level (0.x: breaking = `Minor`); `bun scripts/check-version-alignment.ts` (CI lint job) fails otherwise. The documented version pins (landing site + `REPO_DOCS` in `scripts/check-version-alignment.ts`: root / bridge / JNI-demo READMEs, `SKILL.md`, the `vespera` crate docs) are checked by the same script and follow automatically: the release job's version-PR step runs `bun scripts/sync-landing-versions.ts` (plus `cargo update --workspace`) on `changepacks/main` and dispatches CI on it, so the version PR carries checks before it is merged.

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

# CI gates, release / attestation flow, branch coverage: .github/AGENTS.md
cargo deny check                                   # local equivalent of `deny`
cargo +nightly-2026-08-29 miri nextest run -p vespera_inprocess --features ffi --lib \
  --target x86_64-unknown-linux-gnu                # local `miri` (Linux target: tokio's
                                                   # Windows IOCP driver is unsupported)
RUSTFLAGS="--cfg vespera_loom" CARGO_TARGET_DIR=target/loom \
  cargo test --release -p vespera_inprocess --features runtime --lib loom_  # local `loom`
cargo +1.88 check --all-features -p vespera -p vespera_core -p vespera_macro \
  -p vespera_inprocess -p vespera_jni              # local equivalent of `msrv`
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
