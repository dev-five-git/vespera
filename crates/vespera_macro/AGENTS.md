# VESPERA_MACRO CRATE

Proc-macro crate - all compile-time magic happens here.

## STRUCTURE

Every `mod` declared in `src/lib.rs` (the `mod` block after the crate docs)
appears below. A `.rs` file
followed by `+ dir/` is a module file with a sibling directory of child modules;
a bare `dir/` is a directory module with its own `mod.rs`.

```
vespera_macro/
├── src/
│   ├── lib.rs                    # Proc-macro entry points only (thin dispatch to *_impl)
│   ├── args.rs + args/           # #[route] attribute argument parsing (RouteArgs)
│   ├── cargo_bins.rs             # [[bin]] manifest reader (crate layout + result-alias binary roots)
│   ├── collector.rs + collector/ # Filesystem scanning, route discovery
│   ├── cron_impl.rs + cron_impl/ # #[cron("...")] attribute macro implementation
│   ├── env_access.rs             # The only environment reads (thread-local test overrides)
│   ├── error.rs                  # MacroResult<T> = Result<T, syn::Error>, err_call_site
│   ├── file_utils.rs             # Path manipulation utilities
│   ├── garde_emit.rs + garde_emit/ # Emit garde::Validate impls (feature = "validation")
│   ├── http.rs                   # HTTP method constants and validation
│   ├── macro_storage.rs + macro_storage/ # Per-crate storage for #[route] / #[cron] metadata
│   ├── metadata.rs               # RouteMetadata, StructMetadata types
│   ├── method.rs                 # HTTP method token stream generation
│   ├── multipart_impl/           # #[derive(Multipart)] implementation
│   ├── openapi_generator.rs + openapi_generator/ # OpenAPI JSON assembly
│   ├── parser/                   # Type extraction (see parser/AGENTS.md)
│   ├── route/                    # Route info extraction
│   ├── route_impl.rs + route_impl/ # #[route] attribute macro implementation
│   ├── router_codegen.rs + router_codegen/ # Macro input parsing + Router codegen
│   ├── schema_assertions.rs + schema_assertions/ # Marker impl + compile-time asserts from #[derive(Schema)]
│   ├── schema_impl.rs + schema_impl/ # #[derive(Schema)] implementation
│   ├── schema_macro/             # schema!/schema_type! macros, SeaORM, file_cache
│   ├── security.rs + security/   # Route security requirements vs declared schemes / OAuth2 scopes
│   └── vespera_impl.rs + vespera_impl/ # vespera!/export_app! orchestration
└── tests/                        # trybuild UI diagnostics (tests/ui/*.rs + .stderr)
```

Unit tests live **inline** (`#[cfg(test)] mod tests`) next to the code they
cover, per the repo-wide convention. When code and tests would exceed the
1000-line cap, the tests move to a sidecar child module instead (for example
`args/tests.rs`, `collector/tests.rs`, `garde_emit/tests_wire.rs`); `tests/`
holds only the trybuild compile-failure suite.

## WHERE TO LOOK

| Task | File | Function/Section |
|------|------|------------------|
| Add macro parameter | `router_codegen/input.rs` | `AutoRouterInput`, `parse()` impl |
| Add HTTP method | `method.rs` | `http_method_to_token_stream` |
| Change route scanning | `collector.rs` | `collect_metadata_from_files()` (`collect_metadata()` is `#[cfg(test)]`-only) |
| Modify OpenAPI output | `openapi_generator.rs` | `try_generate_openapi_doc_with_metadata()` (`generate_openapi_doc_with_metadata()` is its `#[cfg(test)]`-only unwrapping twin) |
| Change #[route] attrs | `args.rs` | `RouteArgs` struct |

## KEY FUNCTIONS

Files only, no line numbers (they drift with every edit; search for the name).

| Function | Location | Purpose |
|----------|----------|---------|
| `vespera()` | lib.rs | Main macro entry - orchestrates everything |
| `route()` | lib.rs | Attribute macro - validates handler functions (`route_impl::route_attribute`) |
| `derive_schema()` | lib.rs | Derive macro for Schema trait |
| `collect_metadata_from_files()` | collector.rs | Scans collected files, extracts route/struct info |
| `generate_router_code()` | router_codegen/generator.rs | Generates Axum Router TokenStream |

## COMPILE-TIME CACHES AND INDEXES

Where the macro keeps work between invocations (approximate line counts):

| File | Lines | Role |
|------|-------|------|
| `schema_macro/file_cache.rs` | ~940 | Content + mtime/len fingerprint cache, epochs (`bump_epoch`), `sources_stable` (inside rustc nothing changes) |
| `schema_macro/file_cache/derived.rs` | ~580 | `derived` (plain data per content version), `derived_cutoff` (early cut-off), `canonicalize_cached` + `with_canonical_log`, fallback forcing |
| `schema_macro/file_cache/tracked.rs` | ~490 | `Tracked` / `TrackedMemo` (results + the inputs they read), groups, cut-offs, `PlainDep` (the `Send` form of file / listing inputs) |
| `schema_macro/file_cache/shared.rs` | ~150 | `Shared`: tracked values shared across threads (module scopes, declared modules), revalidated by fingerprint on the reading thread |
| `schema_macro/file_cache/facets.rs` | ~80 | One fallback parse per file content serves `FileLines` (module_scope), `FnIndex` (cron_impl) and `GatedItems` (collector::test_scope) |
| `schema_macro/file_cache/share.rs` | ~190 | Snapshot of the caller's file data installed into parallel `vespera!` workers |
| `schema_macro/file_cache/profile.rs` | ~220 | `VESPERA_PROFILE` counters and per-macro expansion totals (zero cost when off) |
| `schema_macro/file_cache/{lookups,shallow,sweep}.rs` | ~750 / ~120 / ~150 | Struct / FK lookups, body-skipping parse, bounded memory under rust-analyzer |
| `schema_macro/module_scope.rs` | ~780 | Module tree + `ModuleScope` (imports, locals, globs, visibility, `type` aliases), shared across threads |
| `schema_macro/module_scope/{aliases,declared,file_lines}.rs` | ~140 / ~340 / ~240 | Alias targets of a scope; the module a file is declared as (walks the per-file `mod` index); per-file line index |
| `collector/file_facts.rs` | ~280 | Everything the collector reads off one file, one shallow parse per content |
| `parser/result_alias/{names,item_index,parse_memo}.rs` | ~280 / ~160 / ~80 | Alias-name gate (`return_type_may_name_alias`), name index of memo-held items, per-resolution parse memo |
| `parser/schema/item_memo.rs` | ~150 | One parse per stored definition per conversion |
| `route_impl/signatures.rs` | ~280 | Stored `#[route]` signature strings per file content |
| `openapi_generator/component_schemas/refs.rs` | ~330 | Typed reach / `$ref` walks of the document |
| `vespera_impl/cron_discovery/{summary,summary_parse,persist}.rs` | ~300 / ~280 / ~170 | Per-file cron summaries, their partial parse, persisted to `target/vespera/cron-<crate tag>.cache` |
| `vespera_impl/storage_verdicts.rs` | ~220 | Test-only verdicts + module table of the route-cache key, persisted to `routes-<tag>.verdicts` with every input's fingerprint |
| `vespera_impl/tag_gc.rs` | ~240 | Deletes the build files of invocation tags unseen for 30 days |

`VESPERA_PROFILE=1` prints `vespera!`'s stages and the process-wide counters
at the end of each `vespera!`; `VESPERA_PROFILE=epoch` prints the counters at
every epoch bump (the last block then covers the whole crate).

## CONVENTIONS

- **syn/quote**: Standard proc-macro tooling
- **`syn::Error`**: The only error type; this crate has no error-handling
  dependency at all. Fallible code returns `crate::error::MacroResult<T>`
  (= `Result<T, syn::Error>`, `error.rs`) and builds errors with
  `err_call_site(...)` (`error.rs`) for call-site diagnostics or
  `syn::Error::new_spanned(node, msg)` / `syn::Error::new(span, msg)` when a
  specific AST node should be underlined. Entry points in `lib.rs` convert the
  `Err` into `e.to_compile_error()`, so failures are spanned `compile_error!`s
  instead of macro panics (`#[route]` / the `cron` stand-in also re-emit the
  item, so a rejected handler causes no follow-up "not found" errors).
- **BTreeMap**: Ordered output for deterministic OpenAPI
- **SCHEMA_STORAGE**: Static mutex for cross-macro state

## ANTI-PATTERNS

- **NEVER** use HashMap for OpenAPI output (non-deterministic order)
- **NEVER** unwrap/panic in the collector or any macro path - return
  `MacroResult<T>` and surface the failure via `err_call_site` /
  `syn::Error::new_spanned`
- Route functions **MUST** be validated: `pub` + `async`

## TESTING

```bash
cargo test -p vespera_macro

# Snapshot tests use insta
cargo insta review
```

## GOTCHAS

- `CARGO_MANIFEST_DIR` is user's project, not this crate
- Schema storage is process-global via LazyLock<Mutex<>>
- Filesystem I/O happens at compile time (can affect IDE)
