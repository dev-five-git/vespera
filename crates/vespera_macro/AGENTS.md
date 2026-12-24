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
| Change how `schema_type!` carries `#[garde(..)]` rules | `schema_macro/garde_paths/rule_fns.rs`, `schema_impl/rule_fns.rs` | `walk_field` (which rule has a hidden function, its name and signature), `rule_fns` (derive), `mark_rule_fns` / `name_rule_fns` (`schema_type!`); the copy-and-re-root fallback is `schema_macro/garde_paths.rs` + `garde_paths/{walker,resolve,scope,locals,format}.rs` |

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
| `trust.rs` | ~200 | When metadata may stand in for content: `racy` (git's racy-timestamp rule, 2 s), `change_stamp` (Unix ctime + inode; Windows creation time, which NTFS may keep for a name recreated within ~15 s; FNV-1a 64, `| 1`), `verify_content` (`VESPERA_CACHE_VERIFY=content`), `content_hash` (FNV-1a 64: persisted, so not `DefaultHasher`) |
| `schema_macro/file_cache.rs` | ~890 | Content + fingerprint cache, epochs (`bump_epoch`), `sources_stable` (inside rustc nothing changes), `read_floor`; module docs say which host keeps what (rust-analyzer expands each macro on a fresh thread: thread-locals start empty there) |
| `schema_macro/file_cache/contents.rs` | ~260 | The content cache: a text read under a racy fingerprint (`fingerprint.racy(floor)`) is re-read once per epoch and compared, racy tracked inputs carry their text (`tracked::attach_content`), `get_file_content_source` gives the text with its read floor; negative cache keyed by the fingerprint refused |
| `schema_macro/file_cache/fingerprint.rs` | ~190 | `FileFingerprint` (mtime, length, change stamp, is-file; a directory has one fingerprint; `racy(floor)`), its `Parts` for records, `is_file` / `content_hash` (tracked probes) |
| `schema_macro/file_cache/derived.rs` | ~590 | `derived` (plain data per content version), `derived_cutoff` (early cut-off), `canonicalize_cached` (the answer is a tracked input), fallback forcing (`Forced` also pins the thread's call-site file) |
| `schema_macro/crate_layout/call_site.rs` | ~100 | `call_site_file` and its pin: captured before proc-macro2's fallback is forced and installed on parallel workers, so `crate::` paths resolve in the invoking target's layout everywhere |
| `schema_macro/crate_layout/handle.rs` | ~160 | `CrateLayout` itself: an `Arc` handle around its paths with their hash computed once (`CrateLayout::new`, fields through `Deref`). It is in the key of every path-keyed memo, so a clone is a count bump, a hash one word, and the handles `crate_layout` hands out compare by address; handles made apart compare by their paths |
| `schema_macro/file_cache/tracked.rs` | ~540 | `Tracked` / `TrackedMemo` (results + the inputs they read), groups, cut-offs, canonical answers, `PlainDep` (the `Send` form of file / listing / canonical inputs) |
| `schema_macro/file_cache/shared.rs` | ~150 | `Shared`: tracked values shared across threads (module scopes, declared modules), revalidated by fingerprint on the reading thread |
| `schema_macro/file_cache/facets.rs` | ~120 | ONE fallback parse per file content builds every facet together: `FileLines` (module_scope), `FnIndex` (cron_impl), `GatedItems` (collector::test_scope) and `AmbiguousHandlers` (route_impl). A parse per facet cost a 500-route crate twenty more parses: never split them again |
| `schema_macro/file_cache/share.rs` | ~190 | Snapshot of the caller's file data installed into parallel `vespera!` workers |
| `schema_macro/file_cache/profile.rs` | ~220 | `VESPERA_PROFILE` counters and per-macro expansion totals (zero cost when off) |
| `schema_macro/file_cache/{lookups,shallow,sweep}.rs` | ~750 / ~120 / ~150 | Struct / FK lookups, body-skipping parse, bounded memory under rust-analyzer |
| `schema_macro/module_scope.rs` | ~780 | Module tree + `ModuleScope` (imports, locals, globs, visibility, `type` aliases), shared across threads |
| `schema_macro/module_scope/{aliases,declared,file_lines}.rs` | ~140 / ~340 / ~240 | Alias targets of a scope; the module a file is declared as (walks the per-file `mod` index); per-file line index |
| `schema_macro/module_scope/attribute_macros.rs` | ~250 | `inert`: the attributes of a struct that cannot be an attribute macro (rustc's own, tool attributes, the helpers `serde` / `garde` / `schema` of the derives a struct with a function carries, a `cfg_attr` of those); `inert_on_module`: the same for a `mod` item, where no name is a helper (a `mod` has no derive); `under_attribute_macro`: whether a `mod` between the crate root and a module carries any other attribute, read off the `mod` index of the files on the way (`declared::ModEntry::macro_attr`, `declared::module_mods`: no file is parsed for it and no scope built) |
| `schema_macro/module_scope/struct_index.rs` | ~390 | `module_struct`: the struct definitions of ONE module as text (of `#[cfg]` twins the first the build keeps), one walk of the module tree per (crate layout, module) while the files it read or looked for are unchanged (`TrackedMemo`, thread-local, swept like the scopes; each worker thread builds its own, nothing is shared). Every struct lookup that goes through the module tree reads it: a source in an inline `mod` or behind `#[path]`, a bare name the call site imports, a re-export, a relation's related model (`file_lookup/lookup.rs`, `same_file_override.rs`). The walk also builds the module's scope from the same items when the thread keeps none (`scope_from` / `keep_scope`: the lookup asks for it next), both entries with the walk's inputs: `ModuleScope::build` reads nothing but the items (a glob's target is opened when a name is resolved), so that scope equals the one `module_scope` builds, names and inputs (`module_scope/tests_round12.rs` holds them against each other for every place a module can live in; "keeps none" asks the memo, so a stale scope is built again). `module_items` itself is never memoized: its `syn` items die with the expansion |
| `collector/item_scan.rs` + `item_scan/{lexer,places}.rs` | ~530 / ~400 / ~230 | A file cut into items by one walk over its TEXT: no `syn` token buffer, no bridge call (0.7 ms for 100 KB where a parse takes 40..90). `scan`: the few items `file_facts` needs, and where the types sit (`Places`). `document_hash`: what the document and the router may read off a route file, its tokens without the fn bodies no reader opens. `route_file` / `job_file`: the parse of a file without what its readers never open. The walk may only give up (`None`: the caller parses the file), never guess |
| `collector/file_facts.rs` | ~280 | Everything the collector reads off one file, from one parse of the items `item_scan` leaves of it, per content |
| `collector/test_scope/stored.rs` | ~150 | What the route-cache key holds of a stored type's position: its inline modules and its test-only verdict (the raw position and the file's content where the walk cannot place it, a type in a fn body) |
| `collector/module_tree.rs` | ~570 | The `mod` chain of every route file: the folder's own declarers, and, only when a scanned route file is left unloaded by them, a second walk from the crate root (`crate_layout`) for `#[path]` declarations outside the folder (`crate_rooted`: the call path then starts at the crate root). Keyed by the scanned file list. A `cfg_attr(p, path = "..")` declares both files whatever the build decides about `p` (`module_scope::gated_path_arms`): the one this build does not load is the module under the `#[cfg(..)]` that would load it, never a module no `mod` declares |
| `collector/module_scope.rs` (`undecided_cfgs`) | ~700 | A `#[cfg]` predicate the build is known to satisfy (`cfg_eval`: an enabled feature) gates nothing: applied to module chains and handlers on BOTH collection paths, so the stored fast path and the walked slow path agree |
| `openapi_generator/component_schemas/shared_idents.rs` | ~390 | A type name two documented types declare is resolved as its path is written (`Page`, `self::Page`, `m::Page`) through the scope of the module that writes it (signatures, `responses`, struct fields), followed through the `use`s that pass it on (a re-export, a parent module's import; to the end of the chain, a path seen twice ends it) and rewritten to the declaration's crate path; its resolution (per route module whose file may name it, `collector::may_name`, and per stored signature) is part of the storage-verdict key. An import that renames a documented type (`use crate::models::User as UserModel;`, `SharedIdents::with_renames`) makes the new name such an ident: only a rename written in a file of a documented type or in a route file counts (`collector::renamed_imports`, off the facts the collector reads of those files anyway), so a crate without one resolves nothing more |
| `parser/schema/type_schema/conversion/recursion.rs` | ~190 | The recursion limit and the per-conversion flatten resolution budget (starts over at depth 0, never per thread), the stops a generation reports (`openapi_generator/limits.rs` prints one warning) |
| `parser/result_alias/{names,item_index,parse_memo}.rs` | ~280 / ~160 / ~80 | Alias-name gate (`return_type_may_name_alias`), name index of memo-held items, per-resolution parse memo |
| `parser/schema/item_memo.rs` | ~150 | One parse per stored definition per conversion |
| `route_impl/signatures.rs` | ~340 | Stored `#[route]` signature strings per file content; `unstored_signatures`: the same expansion for the route files a handler is documented off that no `#[route]` stored (`collector::documented_off_file`: a `vespera!` written above its `mod routes;`, a `#[cfg(not(test))]` handler in a test build), part of the storage-verdict hash so an alias defined outside the route folder is an input |
| `openapi_generator/component_schemas/refs.rs` | ~330 | Typed reach / `$ref` walks of the document |
| `vespera_impl/cron_discovery/{summary,persist}.rs` | ~300 / ~240 | Per-file cron summaries (their parse: `collector::job_file`), persisted to `target/vespera/cron-<crate tag>.cache` (fingerprint + content hash per file; keyed by the `--cfg` set, `--test`, the crate name and the `--extern` names, not the whole argv) |
| `vespera_impl/storage_verdicts.rs` | ~320 | Test-only verdicts, module table, shared-name resolutions and unstored handler signatures of the route-cache key, persisted to `routes-<tag>.verdicts` with every input's fingerprint and content hash; an input compared by value (`derived_cutoff`) is recorded as the file it was derived from (`Deps::plain_by_file`), so the hash of a crate whose `vespera!` is expanded before its route modules is recorded too |
| `vespera_impl/route_hash.rs` | ~70 | Every field of the stored `#[route]` entries, for the route-cache key (named one by one: a new field does not compile until it is hashed) |
| `vespera_impl/stamps.rs` | ~270 | Recording / checking the fingerprints of files read with plain `std::fs` (route files, sidecars, `openapi.json`): `recordable_fingerprint` (unknown inside the racy window), `fingerprint_holds`, the fallback counter behind a hit's restamp; `FileStamp` of a route file (fingerprint, content hash, `collector::document_hash`): an edit that changes the content hash and not the last one is a hit (`edited_files`) |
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

Never name an rstest case `test`: rstest reads `#[case::test(..)]` as the test
attribute and adds none, so no case of that function runs, without a warning.

## GOTCHAS

- `CARGO_MANIFEST_DIR` is user's project, not this crate
- Records kept across rustc processes never trust mtime + length alone
  (`trust.rs`): a file modified within 2 s of its reader is stored with an
  unknown fingerprint and compared by content hash, a fingerprint that changed
  without the content restamps the record instead of recomputing it, and a hit
  that fell back to content rewrites its record so the next one is `stat`-only.
  Tests that want the metadata fast path date their files back
  (`trust::test_support::backdate`).
- THE ROUTE-CACHE KEY HOLDS NO POSITION AND NO HANDLER BODY: an edit that
  shows in neither the document nor the router must stay a cache hit that
  parses nothing (one more line above the types of a file used to re-parse the
  whole crate and miss). So a cache miss may read nothing off a source file that
  the key does not cover: a new reader of a fn body needs `document_hash` and
  `route_file` (which must leave out at least what `document_hash` leaves out)
  to keep it, a new use of the line or column of a `source_identity` needs
  `test_scope/stored.rs`, a new input of a stored `#[route]` entry
  `route_hash.rs`. `vespera_impl/orchestrator/tests_edits.rs` is the oracle:
  random edits of a small crate, each incremental build against one from
  scratch; give its `SOURCES` a place for whatever the change can depend on and
  run its `#[ignore]`d long test once.
- Schema storage is process-global via LazyLock<Mutex<>>
- A field-level `#[garde(custom(..))]` rule of a source that derives `Schema`
  is run where it was written: the derive emits a hidden
  `__vespera_garde_<field>_<n>` associated function (`n` counts every `custom`
  of the field's `#[garde(..)]` attributes) that calls the rule with garde's
  own argument types (`&Field`, `&&&Context`; under `inner(..)` the type the
  closure gives its first parameter), and `schema_type!` emits
  `custom(<Source>::__vespera_garde_<field>_<n>)`. The derive and
  `schema_type!` decide through ONE walk (`garde_paths/rule_fns.rs`,
  `walk_field`): never give either its own copy of the rules for "has a
  function" or of the name. The function carries no `#[allow]` of its own
  (E0453 under a `forbid`): its name starts with `_` (no `dead_code`) and its
  visibility is its field's (`pub(crate)` for `pub`), so it names no type more
  private than itself that the field does not. The one `allow` it has is the
  one garde puts on the function it pastes the rule into
  (`clippy::needless_borrow`; cycle 2 round 9: without it
  `|v: &String, c| check(&v, c)` was a new clippy warning on every such
  struct, and a crate that forbids the lint is refused by garde's `allow`
  already). A stored entry records the functions its derive wrote
  (`StructMetadata::rule_fns`); a struct read from its file is asked for an
  unconditional derive of `vespera::Schema` with no attribute above it that
  may be an attribute macro (`rule_fns/derived.rs`; the list is
  `module_scope/attribute_macros.rs`, `inert`: rustc's own
  attributes, tool attributes, the helper attributes `serde` / `garde` /
  `schema`, a `cfg_attr` of those). A helper name is inert only where a
  derive of the item declares it: rustc refuses an attribute macro used
  under such a name (E0659), and runs one used under a name no derive of the
  item declares. `Schema` declares `schema` and `serde`, the derive the
  `#[garde(..)]` rules are for declares `garde`; `sea_orm` is declared only
  by SeaORM's own derives, so it is NOT inert (round 12, built:
  `use tools::rewrite as sea_orm;` above `#[derive(Schema, Validate)]` ran
  the macro, E0599 in the DTO expanded first), and on a `mod`, which has no
  derive, none of the four is (`inert_on_module`; round 12:
  `use tools::rewrite as schema; #[schema] mod models { .. }` was the same
  E0599). Such a macro is expanded
  before the derive and may rewrite the rules, so the text does not show what
  the derive will write (cycle 2 round 10: `#[rewrite] #[derive(Schema)]`
  with the DTO expanded first named a function the derive never wrote, E0599,
  where the rule used to be copied; `#[sea_orm::model]` is such a macro). An
  attribute below the derive is expanded after it (round 11, built with a
  real macro that rewrites the rule, both positions and both expansion
  orders: the derive sees the struct as written; between two derives the
  macro is above the second one only). The same holds for a macro on a `mod`
  AROUND the struct, at any depth, which receives the whole module (round
  11: `#[rewrite] mod models { .. }` was the same E0599): no `mod` on the way
  from the crate root may carry an attribute that is not `inert_on_module`
  (`under_attribute_macro`, by name: a `mod x;` declaration under a macro
  counts like an inline one, which stable rustc accepts too). It is read off
  the `mod` index of the files on the way (`declared::module_mods`), NEVER
  off their scopes: nothing else asks for the scope of the crate root, so
  round 11's version cost one full parse of the root file per process
  (round 12: 23 -> 22 parses for 300 DTOs of sources declared first). A
  struct in a function body or in a `const _: () = { .. }` block is never
  read from its file (only its stored entry is found; built: "struct not
  found" for the DTO expanded first, as before the functions), so a macro on
  the function or the constant needs no check, and an inner attribute macro
  (`#![rewrite]` in a module or at the crate root) is unstable (E0658). A
  NEW ATTRIBUTE THAT IS NO MACRO GOES INTO `BUILT_IN`, NEVER THE OTHER WAY
  ROUND.
- EACH HIDDEN FUNCTION IS PASTED THROUGH A `macro_rules!` MACRO (cycle 2
  round 10, `schema_impl/rule_fns.rs`, `emit`): `const _: () = {
  macro_rules! __vespera_rule_fn { ($($tokens:tt)*) => { $($tokens)* }; }
  impl .. { __vespera_rule_fn! { fn .. } .. } };`. The derive does not parse
  the rules it pastes (next entry), and a derive whose output does not parse
  loses all of it: `custom(|v, _| let)` cost the struct its `Schema` impl too
  ("proc-macro derive produced unparsable tokens"). A macro argument is token
  trees, which a rule always is, so the derive's output always parses; a rule
  that is no expression fails where its one function is pasted (rustc's
  "expected expression" beside garde's error: two errors, where a full parse
  would leave garde's alone). Do not paste a rule outside that macro.
  What the macro costs (round 11, against the same derive without it): no
  lint and no diagnostic differs on stable 1.100, 1.88 and nightly (the
  macro's matcher is `tt`, its body introduces no token, so spans, hygiene
  and edition are the rule's own; a type error names the derive, never the
  macro; `non_local_definitions` is silent for the `impl` in the unnamed
  constant, in a function body too; rustdoc shows nothing); 500 structs x 5
  rules: derive total 415 -> 432 ms, `cargo check` wall 2.97 -> 2.99 s.
- THE DERIVE PAYS FOR EVERY `custom(..)` RULE, DTO OR NOT (cycle 2 round 9):
  keep the walk on token trees. Each group a macro reads and each identifier
  or group it makes is a round trip to the compiler, and a closure is made of
  groups. `has_custom_rule` / `custom_garde` look only where a rule stands
  (the list, `inner(..)`, `if(..)`); `list_rules` reads a list of `name` /
  `name(..)` rules off its trees (any other list is parsed, the result is the
  parser's); `plain_closure` answers a two-parameter closure that names nothing
  garde binds without parsing it (the parse of the body was 64 µs of the
  108 µs a rule cost); the derive builds no marked list; the tokens every
  function shares are made once per expansion (`schema_impl/rule_fns.rs`,
  `Frame`). The scan may only skip work: `the_scan_answers_what_the_parse_answers`
  holds every shape against the parse, and
  `the_scan_never_answers_what_the_parse_refuses` (round 10) every rule of the
  oracle files and a list of shapes written to break it, each with every
  identifier of the rule bound in turn (325 rules, 7153 pairs, 432 answered
  by the scan: add the shape there when the scan learns a new one), and
  `the_scan_never_answers_what_the_parse_refuses_for_generated_rules`
  (round 11) 599 closures generated from a fixed sequence (`tests_round11.rs`,
  `LEAVES`: add a leaf for a new place a name can stand in). Two
  shapes the scan answered and the parse refused were found that way: a
  `return` in a closure parameter (a type's constant, a macro) and a string
  in tokens syn keeps unparsed (`become f("other")`; the parse now reads a
  string there only when the tokens hold a `!`, as the scan does). The scan
  trusts the body to be an expression (`the_scan_trusts_the_body`), which is
  why every function is pasted through a macro (previous entry).
  500 structs x 5 closure rules, no DTO, `#[derive(Schema)]` total: 392 ms
  before the functions existed, 658 ms with them, 480 ms now; a struct
  without a `custom` rule costs nothing measurable (2000 derives: 1098 vs
  1100 ms).
- A rule without a function is copied and re-rooted by the walker
  (`garde_paths.rs`), an approximation of name resolution with known limits
  (items a macro generates, traits the source module imports, names the DTO's
  module defines again, private items): a source without the derive (or with
  one under `cfg_attr`, or below an attribute macro), a rule that reads what
  garde binds around it (a sibling field, the `context(.. as name)` binding,
  `self`; in a macro's string a name counts as a whole word of the string's
  value, and a name that is not one word of letters, digits and `_`, such as
  `l·l`, wherever the value holds it: `Bound::split`) or what only garde's
  function gives it (`Self::Context` and `<Self>::Context`, E0223 in an
  inherent impl; a `return` outside a closure, which leaves `validate_into`),
  a rule under
  `inner(..)` that is no closure typing its first parameter, a field with a
  `garde` under `cfg_attr`, a field the DTO's module cannot read, a relation
  field, container rules, and the expression arguments of the other rules.
  A DTO of a DTO copies the first DTO's `custom(<Source>::__vespera_garde_..)`
  through the walker, which must name `Source` from the second module. A
  `Source` the crate root cannot name (a private module on its path, a struct
  that is not `pub(crate)`: `field_sets::named_anywhere`) cannot be named from
  every module, so the first DTO is then NOT given `#[schema(__no_rule_fns)]`:
  its derive writes functions that call the source's, and the second DTO
  names those (cycle 2 round 9; the walker refused the second DTO, which
  compiled when the closure was copied twice). The derive writes a function
  for a path only outside `inner(..)`, so such a first DTO
  (`field_sets::RuleFnNaming`, `Take::Forwarded`) writes a rule that stands
  under one (in the source, or because `partial` wraps the field) as a
  closure that says the element's type and calls the source's function
  (`rule_fns.rs`, `calling`): `inner(custom(|value: &T, context|
  (<Source>::function)(value, context)))` (cycle 2 round 10: round 9 left
  the path there, the first DTO's derive wrote nothing for it, and the second
  DTO was refused again). A rule that stands under `inner(..)` in the source
  says the type its closure annotates, when that type names no parameter of
  a generic source (`&T`, `&'a str`, `[u8; N]`, read off the tokens at any
  depth) nor `Self`: the DTO is declared for the call's arguments, where
  such a type means something else (round 11: round 10 wrote no closure for
  a generic source, and a DTO of `schema_type!(First from hidden::Page<u8>,
  partial)` was refused where the closure used to be copied twice); an
  annotation that names one stays a path (`|v: &T, _|` never compiled in a
  DTO, E0425). A rule OUTSIDE `inner(..)` takes the DTO's own field: its
  marker asks for the closure (`"__vespera_garde_<field>_<n> &"`) and stays
  a string literal through every pass, and `name_rule_fns` writes the
  closure with the type the call gave the field, before `partial` wraps it
  (round 12 for a field type that names a parameter, `#[garde(custom(check))]
  items: Vec<T>`; round 13 for every rule). NEVER WRITE A TYPE INTO THAT
  CLOSURE BEFORE THE WALKER HAS RUN (round 13): the source's text for the
  type (round 10) and a placeholder identifier (round 12) are both names
  the crate does not name (`Vec`, `u8`), so the walker repeated the source
  module's glob imports of other crates around the closure; the DTO's
  derive writes no function for a block, and a DTO of the DTO was refused
  whenever the source module had such an import (`use
  sea_orm::entity::prelude::*;`), where the rule used to be copied twice.
  The placeholder was also replaced inside every copied rule (E0425 for a
  rule naming a type of that name). Known limit: the closure of a rule
  under `inner(..)` still carries its annotation through the walker, so
  that one is still wrapped (and the second DTO refused) in a module with
  such a glob import. ONLY A STRING THAT IS A FUNCTION NAME OF THE FIELD IT
  STANDS ON IS A MARKER (`name_rule_fns`, `marker`; round 13: any string of
  a copied rule that started with the prefix was read as one, a panic of
  the macro for one that is no identifier). The lists of a forwarding DTO
  are made when one asks (`FieldMarks::calling`), not for every marked
  source, and a field without a function is not asked how to name any.
  A FIELD `partial` WRAPS WHOSE RULES STAY OUTSIDE `inner(..)` (`dive` /
  `skip`, `garde_meta_pins_rules`) NAMES NO FUNCTION (`RuleFnNaming::of`,
  `Take::No`; round 12): garde hands such a rule the `Option`, the function
  takes the source's field, so `#[garde(dive, custom(|_, _| Ok(())))]` under
  `partial` was E0308 since the functions exist. The rule is copied.
  Not covered: a first DTO
  with `ignore` (no derive, no function; no DTO can be made of one anyway:
  "struct not found").
  `crates/vespera/tests/garde_rule_fn_oracle*.rs` is the differential oracle of
  the functions, `garde_reroot_oracle*.rs` the walker's.
- NEVER LOOK A STRUCT UP THROUGH `module_items` PER CALL (cycle 2 round 10):
  `module_items` parses every file on the module's path in full and its
  items cannot be kept (bridge handles), so a lookup that called it paid a
  parse of the source file per `schema_type!` call. That was every lookup
  outside the plain `src/a/b.rs` fast path, the common
  `use crate::models::User; schema_type!(Dto from User)` among them: 300
  DTOs of one 519 KB file were 320 full parses, 51.3 s of `schema_type!` in
  a 54.8 s `cargo check`. `module_scope::module_struct` keeps one index per
  module instead (`struct_index.rs`): 22 parses (10 call-site files twice,
  the source twice), 1.1 s of `schema_type!`, 4.3 s wall. The walk of an
  index builds the module's scope from the same parse when the thread keeps
  none (round 11: 23 -> 22 parses, 1041 -> 875 ms of `schema_type!` for a
  722 KB module whose DTOs are expanded first); a module whose scope was
  asked for first (its derives ran before the DTOs) is still parsed once
  more for its index, and a file once more for its line facets: per
  content, never per call. What a `schema_type!` call still pays
  on a warm cache is key construction, not a parse (900 plain DTOs: 0.69 ms
  per call, of which `call_site_module` 14 calls / 0.16 ms, `crate_layout` 30
  calls / 0.06 ms, `module_path_of` 0.03 ms). The struct lookup's own
  `layout_for` (0.05 ms per call) is gone (round 11: it reads
  `crate_layout`, the same computation for the same call site and the one
  every later step of the lookup reads anyway), and the paths of the
  `CrateLayout` are no longer cloned and hashed into every memo key (round
  12, `crate_layout/handle.rs`: 900 plain DTOs imported by name,
  `schema_type!` 795 -> 674 ms, 0.88 -> 0.75 ms per call on the same
  machine). KEEP `CrateLayout` A HANDLE: a key that holds its paths again
  pays for them on every lookup. A slot in
  front of `call_site_module` must replay the inputs its memo replays into
  the enclosing tracked computation: do not cache its answer by epoch alone.
- Filesystem I/O happens at compile time (can affect IDE)
- FILE LINE INDEX IS SHARED ACROSS A PARALLEL FAN-OUT (cycle 2 round 2): the `FileLines` facet (the line index that `storage_module_path` and the module walks read) is `Send + Sync` (`Arc`, not `Rc`) and `file_cache::SharedLines` holds one slot per (path, content allocation) for the life of one `run_parallel` call (`openapi_generator/paths.rs`; the table is dropped with the fan-out). Each worker installs it (`file_cache::install_shared`) and `file_cache::line_index` derives a file's index once for all of them (the others wait on that slot). Before, the thread-local facet cache made every worker derive the index of each route file it touched (about 126 derivations of 20 files on the rich 500-route stress app). A file edit is a new content allocation, hence a new slot; nothing outlives the fan-out. Measured on `gen-stress-app.ps1 -Routes 500 -Rich` (cold miss, 3 interleaved rounds): `openapi component schemas` median 1.22 s -> 0.96 s, `vespera!` total 2.75 s -> 2.48 s. Not shared yet: the other facets (`FnIndex`, `GatedItems`, `AmbiguousHandlers`) are still per thread, and `storage_hash` (about 0.65 s cold) is a separate serial stage. A `file_cache::Shared` table keyed by `storage_module_path` results measured no gain earlier because workers still derived the index before the table was consulted: share the input (the index), not the output.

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

## KEY FILES (from the root AGENTS.md)

> Line counts are approximate and drift between refreshes.

| File | Lines | Role |
|------|-------|------|
| `crates/vespera_macro/src/lib.rs` | ~510 | Proc-macro entry points: `vespera!`, `export_app!`, `#[route]`, `#[derive(Schema)]` (each timed for `VESPERA_PROFILE`, see `schema_macro/file_cache/profile.rs`) |
| `crates/vespera_macro/src/schema_macro/` | split modules | `schema_type!` macro, SeaORM relation handling |
| `crates/vespera_macro/src/parser/schema/` | split modules | Rust struct/enum/type → JSON Schema conversion |
| `crates/vespera_macro/src/parser/parameters.rs` | ~270 | Extract path/query/header params from handlers |
| `crates/vespera_macro/src/openapi_generator.rs` | ~940 | OpenAPI doc assembly |
| `crates/vespera_macro/src/vespera_impl/docs_gzip.rs` | ~190 | Compile-time gzip bundle of the served documents (`spec_url` spec, Swagger UI / ReDoc pages rendered with `vespera_core::docs`): `vespera_gzip-<tag>-<key>.bin` sidecar (3 length-prefixed slots), content-addressed by a key over the spec hash, served slots, gzip level and page templates; cache fields `docs_gzip_key` / `docs_gzip_fingerprint`; none for a merging `vespera!` |
| `crates/vespera_macro/src/collector.rs` | ~900 | Filesystem route scanning (per-file facts: `collector/file_facts.rs`) |
| `crates/vespera_macro/src/schema_macro/file_cache/` | split modules | Compile-time caches: content / fingerprint cache (`file_cache.rs`), `derived` per-content values, `tracked` dependency records, `shared` cross-thread values, `facets` (one fallback parse per file), worker snapshots (`share`), `sweep`, `profile` (`VESPERA_PROFILE` counters + per-macro totals); see `crates/vespera_macro/AGENTS.md` |
