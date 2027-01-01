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
│   ├── gather.rs                 # `collect` that is cheap to compile: `into_list` for every `Vec`, `into_map` / `into_set` / `entry` for every `BTreeMap` / `BTreeSet`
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
│   ├── source_tokens.rs          # Source text read as tokens in one pass, without a parse
│   ├── tree_walk.rs              # The ONE `syn` walk: `Reader` / `Rewriter` behind a `dyn` (never `impl Visit` elsewhere); `nested_meta` for `attr.parse_nested_meta`
│   ├── trust.rs                  # When file metadata may stand in for content; the hash of everything persisted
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
| Add HTTP method | `method.rs` | `http_method_to_token_stream` (names the mounting method of `crates/vespera/src/__router.rs`: add it there too) |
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
| `trust.rs` | ~290 | When metadata may stand in for content: `racy` (git's racy-timestamp rule, 2 s), `change_stamp` (Unix ctime + inode; Windows creation time, which NTFS may keep for a name recreated within ~15 s; `| 1`), `verify_content` (`VESPERA_CACHE_VERIFY=content`), and the one hash of everything the macro persists, `content_hash` / `hash_word` (eight bytes a step, a SplitMix64 round each; not `DefaultHasher`, whose algorithm may change with the toolchain, and not FNV-1a, whose loop per byte is a call per byte in an unoptimised proc-macro; pinned by tests: a change of its values is a `CACHE_FORMAT` bump) |
| `schema_macro/file_cache.rs` | ~830 | Content + fingerprint cache, epochs (`bump_epoch`), `sources_stable` (inside rustc nothing changes), `read_floor`, `absolute` (the name the process-wide tables know a path by); module docs say which host keeps what (rust-analyzer expands each macro on a fresh thread: thread-locals start empty there) |
| `schema_macro/file_cache/contents.rs` | ~250 | The content cache: a file has ONE text and one fingerprint however its path is spelled (the entry of the absolute name is stored under a relative one too); a text read under a racy fingerprint (`fingerprint.racy(floor)`) is re-read once per epoch and compared, racy tracked inputs carry their text (`tracked::attach_content`), `get_file_content_source` gives the text with its read floor; negative cache keyed by the fingerprint refused |
| `schema_macro/file_cache/fingerprint.rs` | ~210 | `FileFingerprint` (mtime, length, change stamp, is-file; a directory has one fingerprint; `racy(floor)`), its `Parts` for records, `is_file` / `content_hash` (tracked probes) |
| `schema_macro/file_cache/derived.rs` | ~640 | `derived` (plain data per content version, one value for every spelling of the path), `derived_cutoff` (early cut-off), `canonicalize_cached` (the answer is a tracked input), fallback forcing (`Forced` also pins the thread's call-site file) |
| `schema_macro/crate_layout/call_site.rs` | ~630 | The call site of the invocation, asked of the compiler ONCE per epoch (`expansion_site`: file and line; each ask is a bridge round trip): `call_site_file` and its pin, captured before proc-macro2's fallback is forced and installed on parallel workers, so `crate::` paths resolve in the invoking target's layout everywhere. A thread keeps one shared path per file, so "the same call site" is an address comparison. WHERE AN ITEM STANDS THAT A `macro_rules!` OF ANOTHER FILE WRITES is what `place_at` answers, and every entry point asks it first (the call site is the macro's file then, and so is the span of whatever the macro writes itself, its name included): the item's name when it is given one, else the first of its tokens that stands in no `macro_rules!` (`FileScope::in_macro_rules`), else what another item of the same call was told (`CALLS`, by the number the `Debug` text of a span has for a macro call: no stable API gives it, any other text is "no number"). The number is read off the item's keyword (`fn`, `struct`), which no call hands over: a name given as a `tt` that the macro writes twice or hands on has none and is said to stand in the macro. An item placed by its name tells the others too (`tell_the_call`), and two calls that write one item between them are one (`Calls::of_item`). What nothing tells stays in the macro's file with that number, and the reader of the storage places it when a later item knew (`module_fns::place_the_rest`, `current_crate_crons`); a handler left over is named in a warning (`warn_unplaced`). `name_in_macro` is where the macro has the name: two types one macro writes are told from two types of two authors by it (`schema_impl::register_schema`). `examples/axum-example/src/routes/written*.rs` (404 before), `crates/vespera/tests/schema_written_types.rs` |
| `schema_macro/crate_layout/{current,placed}.rs` | ~230 / ~150 | `crate_layout()`: the layout kept for the call site it was given for (per epoch; under rustc per process), handed to parallel workers (`install_layout`); the module of each source file (`module_path_of`, `own_module_of`), kept per layout |
| `schema_macro/crate_layout/handle.rs` | ~180 | `CrateLayout` itself: an `Arc` handle around its paths and the binary being built, with their hash computed once (`CrateLayout::new`, fields through `Deref`). It is in the key of every path-keyed memo, so a clone is a count bump, a hash one word, and the handles `crate_layout` hands out compare by address; handles made apart compare by what they hold |
| `schema_macro/file_cache/{tracked,per_layout}.rs` | ~860 / ~130 | `Tracked` / `TrackedMemo` (results + the inputs they read), groups, cut-offs, canonical answers, `PlainDep` (the `Send` form of file / listing / canonical inputs); `PerLayout`: tracked values per crate layout and key, where a hit clones no key |
| `schema_macro/file_cache/shared.rs` | ~300 | `Shared`: tracked values shared across threads (module scopes, declared modules), revalidated by fingerprint on the reading thread |
| `schema_macro/file_cache/latest.rs` | ~190 | `Latest<T>`: one value per file for all threads of the process, made from the file's text alone (compared, never vouched for by a fingerprint); a thread that asks while another one computes waits. For values that are plain data and a pure function of the text (`FileFacts`); it holds the latest version of each file and starts over at 16 MB of text |
| `schema_macro/file_cache/facets.rs` | ~460 | ONE fallback parse per file content AND PROCESS builds every facet together: `ModuleIndex` (module_scope: what every scope, struct lookup and walk of the module tree reads), `GatedItems` (collector::test_scope) and `AmbiguousHandlers` (route_impl). Two values every derive of a file and every stored type ask for are kept there too but are NO facets: `file_cache::bindings` (`UseCollector`, schema_assertions: what the file imports and declares around each derive; made by `schema_assertions/map_leaf/read.rs`) and `file_cache::file_lines` (`FileLines`: the lines its types and inline modules stand on) are read off one walk over the file's text (`collector::outline`). A build nobody asks for a facet in parses no file for them: keep it so (a plain model file of 100 KB cost each build a parse of 40 ms). What no facet reads is no token of the parse (`collector::facet_text`: most fn bodies, fn heads and the fields of structs are comments, every byte stays where it was), which halves it: a facet that reads more must keep it there, and `tests_facet_text.rs` holds the two parses against each other (its `#[ignore]`d test for every file of the repository, 10 s). The `#[cron]` index (`cron_impl::fn_index`) reads the bodies, so it has a parse of its own, for files with a `#[cron]` function only. A process-wide table keeps the latest version of each file, compared by its text; a facet must stay a pure function of the parsed file and the feature set, and `Send + Sync`. A parse per facet cost a 500-route crate twenty more parses: never split them again |
| `schema_macro/file_cache/share.rs` | ~190 | Snapshot of the caller's file data installed into parallel `vespera!` workers (tables copied whole, no path hashed again) |
| `schema_macro/file_cache/profile.rs` | ~220 | `VESPERA_PROFILE` counters and per-macro expansion totals (zero cost when off) |
| `schema_macro/file_cache/{lookups,shallow,sweep}.rs` | ~890 / ~130 / ~150 | Struct / FK lookups, body-skipping parse, bounded memory under rust-analyzer |
| `schema_macro/module_scope.rs` | ~660 | Module tree + `ModuleScope` (imports, globs, visibility, `type` aliases; the names a module defines are its `ModuleIndex`'s), shared across threads. Imports follow rustc's namespaces: the head of a path is a module or type, never a function (`tests_path_heads.rs`); a glob search visits each module once (`tests_globs.rs`) |
| `schema_macro/file_lookup/call_site_module.rs` | ~200 | `call_site_module`: the module the macro call stands in (file, then the inline `mod` around its line), kept for the call site it was found for with the inputs it read |
| `schema_macro/module_scope/{aliases,declared,file_lines,module_items}.rs` | ~330 / ~660 / ~280 / ~350 | Alias targets of a scope; `ModuleIndex` (what one module of a parsed file declares), `located` (the place of a module: one walk of the module tree per crate layout and module path, kept with the files it read or looked for) and `declared_module_of`, the module a file is declared as (it opens only the files around the one it places, and none whose text has no word `mod`: `collector::names_modules`); per-file line index; the names a module defines and imports |
| `schema_macro/module_scope/attribute_macros.rs` | ~250 | `inert`: the attributes of a struct that cannot be an attribute macro (rustc's own, tool attributes, the helpers `serde` / `garde` / `schema` of the derives a struct with a function carries, a `cfg_attr` of those); `inert_on_module`: the same for a `mod` item, where no name is a helper (a `mod` has no derive); `under_attribute_macro`: whether a `mod` between the crate root and a module carries any other attribute, read off the `mod` index of the files on the way (`declared::ModEntry::macro_attr`, `declared::located`: no file is parsed for it and no scope built) |
| `schema_macro/module_scope/struct_index.rs` | ~540 | `module_struct` (a struct of ONE module, of `#[cfg]` twins the first the build keeps), `file_struct` (`file_cache::get_struct_definition`: at the top of a file), `unique_nested_struct`: every struct lookup that reads a file. WHERE a struct is written is part of its module's index, so finding one, or knowing it is not there, parses nothing; its TEXT is cut out of the file's bytes and printed by the asking thread, the first time somebody asks for it. The text must stay the asking thread's own (`Definitions`, thread-local): it is compared with, and replaced by, what the struct's derive stores, and the compiler's lexer prints tokens with other spacing than proc-macro2's fallback, so it never goes into the shared facets |
| `schema_macro/module_scope/reexport.rs` | ~70 | `readable_through`: the path another module can write for an item a private module holds (`mod status; pub use status::Status;`). Every place that writes a path of the source module for the module of the call (`type_utils/refusal.rs`) asks it before it refuses the path as private |
| `schema_macro/module_scope/functions.rs` | ~280 | What the functions of a module return, as plain data in its `ModuleIndex`: every `#[serde(default = "path")]` a derive documents reads it (`schema_impl/default_fns.rs`). NEVER look one up through `module_items` / `get_parsed_file` per field: a field whose function is not a literal one at the top level of the struct's own file parsed one to three files each time |
| `collector/item_scan.rs` + `item_scan/{lexer,places,names,outline,use_trees}.rs` | ~650 / ~510 / ~360 / ~190 / ~310 / ~50 | A file cut into items by one walk over its TEXT: no `syn` token buffer, no bridge call (0.7 ms for 100 KB where a parse takes 40..90). `scan`: the few items `file_facts` needs, where the types and the fns sit (`Places`), and the names the file binds (`Names`: `use` items, `type` aliases, its own types). `document_hash`: what the document and the router may read off a route file, its tokens without the fn bodies no reader opens. `route_file` / `job_file`: the parse of a file without what its readers never open. `facet_text`: the text the facets are parsed from. `outline`: the items that import or declare a name and the lines they stand on, an item with other items inside parsed alone and only when asked (`every_file_of_the_repository_reads_like_its_parse`, `#[ignore]`d, holds it against the parse). The walk may only give up (`None`: the caller parses the file), never guess |
| `collector/file_facts.rs` | ~450 | Everything the collector reads off one file, from one parse of the items `item_scan` leaves of it, per content and for ALL threads (a `file_cache::Latest`): plain data, so keep every `syn` value and span out of it |
| `collector/{walked,twins,parsed}.rs` | ~170 / ~210 / ~70 | The routes of ONE file (`collector::collect_file`). Its handlers come from the stored entries (`push_stored_routes`), or from the text for a file no entry names or a production gate gates (`walked`), and each side adds what only the other one knows: a handler a macro writes or whose `#[route]` an import renames is in no text (`push_unwritten_routes`), one a test build leaves out or that stands below the `vespera!` call is in no entry (`push_unstored_routes`). Drop neither, a missing one is a route silently not served. `twins`: `#[cfg(test)]` stand-ins and the handler documented for them. WHETHER AN ENTRY IS TEST-ONLY IS READ OFF THE TEXT AT ITS HANDLER (`module_fns::Handler::test_only`): rustc hides a `cfg` that holds from the macros after it, so `#[route]` never sees its `#[cfg(test)]`, and a test that sets `own_test_only` by hand says nothing about a real `cargo test`. Twins written alike up to their bodies (`Places::one_signature`) need no parse of the file. `parsed`: AN ORDINARY ROUTE FILE IS NOT PARSED; its AST is needed only for a documented handler no single entry of the file as spelled stands for (`tests_parsed.rs` holds the list) |
| `collector/gates.rs` | ~130 | What a build does with a handler behind gates (`Served`): the one rule all four readers ask (`walked`, `twins`, `unstored`, the choice of the path) |
| `collector/test_scope/stored.rs` | ~140 | What the route-cache key holds of a stored type's position: its inline modules and its test-only verdict (the raw position and the file's content where the walk cannot place it, a type in a fn body) |
| `collector/module_tree.rs` | ~660 | The module of the route folder (`folder_module`: its place below `src/`, but in a `src/bin/` binary with route files of its own, which is rooted there, and where a `#[path]` loads the folder; the tree is asked only for those). The `mod` chain of every route file: the folder's own declarers, and, only when a scanned route file is left unloaded by them, a second walk from the crate root (`crate_layout`) for `#[path]` declarations outside the folder (`crate_rooted`: the call path then starts at the crate root). Keyed by the scanned file list. A `cfg_attr(p, path = "..")` declares both files whatever the build decides about `p` (`module_scope::gated_path_arms`): the one this build does not load is the module under the `#[cfg(..)]` that would load it, never a module no `mod` declares |
| `collector/module_scope.rs` (`undecided_cfgs`) | ~650 | A `#[cfg]` predicate the build is known to satisfy (`cfg_eval`: an enabled feature) gates nothing: applied to module chains and handlers on BOTH collection paths, so the stored fast path and the walked slow path agree. `test` is read both ways (`cfg_eval::without_and_with_test`): true / true gates nothing, true / not true is production-only, false / not false is test-only (`collector/tests_mixed_gates.rs` holds every small gate against what a build serves) |
| `openapi_generator/component_schemas/shared_idents.rs` | ~975 | The type conversion looks a name up by its last segment; here every use of a name for which that may find another type is resolved first, as its path is written (`Page`, `self::Page`, `m::Page`), through the scope of the module that writes it (signatures, `responses`, struct fields, the types attributes name) and through the `use`s and `type` aliases that pass it on, and rewritten to the declaration's crate path. Such names: two documented types' (one or both renamed), the new name of a renamed import (of a documented type, or of a type the parser knows by name, `parser/known_names.rs`: `use axum::extract::Path as AxumPath;`), a documented type several modules declare alike (`shared_idents/alike.rs`: the storage keeps the last, `schema_impl::variants` all; the others are it while the names of their text mean the same types), and a documented name an undocumented type goes by too (`shared_idents/homonyms.rs`; what a handler names is read off its stored signature, or off the text of its file when nothing is stored of it: `Written`). A use of an undocumented one is written with a LEADING `::` (`::shared::Page`, `::crate::db::User`), which no lookup by last segment may answer: `is_external_crate_path`, `lookup_key` and `definition_key` hold that rule, a new lookup by last segment must ask one of them. A name no text of its module has is the type a macro writes there (`meaning`), unless two are registered under that path. A type is REGISTERED by the place of its file on disk (`rust_scope`, a few probes) and its names are READ in the module the module tree gives the file (`tree_module`): the two differ below a `#[path]`, so compare a module with a registered path through `declared_at` only. A name only renamed types declare is refused where nothing resolves it (after the resolution, never on the texts as written) and is registered for none of them: a check whether a type is documented must look its module path up too (`definition_key`, `documented_ident`), or two types called `Date` become the builtin (`tests_known_names.rs`). The resolution (per route module whose file may name it, `collector::may_name`, per stored signature and per definition) is part of the storage-verdict key, which is computed after nearly every edit: which names need one is read off the collector's walk over the text of the route files and of the files of documented types (`collector::FileScope`: their imports, aliases and top-level types), so the usual crate parses and resolves nothing |
| `openapi_generator/component_schemas/rust_scope.rs` | ~640 | The module of a stored type (`crate_path`), by its place on disk below `src/`: a few probes, no file read. A crate rooted elsewhere (a `src/bin/` binary, a test, an example, a target with a `path`) and a file of another package are asked of the module tree instead (`modules_of`): no scope found a type of theirs before, so a renaming import was any value there and two models called `Model` were refused |
| `openapi_generator/component_schemas/shared_idents/aliases.rs`, `collector/alias_names.rs` | ~360 / ~130 | `type` aliases of the crate, documented as what they stand for (`Path<OrderId>`, `id: OrderId`): resolved like a shared ident and replaced by the target, whose own names are resolved in the module of the alias. Only a name the document's texts hold AND some alias of the crate has is looked at (`alias_names`, read off the collector's walk over the text of every module file): a crate whose documented types name no alias pays one look at those names. A name the parser knows (`Uuid`, `Result`) stays that type |
| `schema_assertions/map_leaf/aliases.rs` | ~260 | The same question asked by `#[derive(Schema)]`: a field whose type is an alias is asserted as what it stands for (`type OrderId = i64;` has no `Schema` impl to assert). Every derive asks it for every type of the crate it names, so it reads `file_cache::bindings` only and parses no file; what it does not find (a module a `#[path]` moves, another crate, an alias a macro writes) is asserted as it stands |
| `openapi_generator/workers.rs` | ~270 | `parallel_filter_map`: component schemas and operations on worker threads (stacks of rustc's size, a few jobs at a time: neighbours cost alike, and three of 24 equal blocks held everybody up); the results go back in job order. A stored signature is built there; what is read off a file's AST (`syn` values are not `Send`) stays on the calling thread, so a handler goes to the AST only when it has to (`paths.rs`, `build_storage_fn_sigs`) |
| `openapi_generator/component_schemas/request_types.rs` | ~210 | The types a request can reach, by the words of the handlers' parameters and of the definitions they name: only those get a `{Name}Input` view built (3632 types, 334 views kept: building all of them was most of a generation). It may name a type too many, never one too few: `EVERY_TYPE` is the oracle of its differential tests |
| `parser/schema/type_schema/conversion/recursion.rs` | ~290 | The recursion limit and the per-conversion flatten resolution budget (starts over at depth 0, never per thread; the bounds of generic instances, 4096 for one field and six levels of ever longer arguments, are `type_schema/generic_instances.rs`'s), the stops a generation reports (`openapi_generator/limits.rs` prints one warning; a stop names the bound it ran into, `Bound`), and `limited_answers`: how often a limit or the cycle guard answered in place of a definition |
| `parser/schema/struct_schema/flatten/resolve.rs` | ~470 + tests | One build per definition and view per conversion for whoever looks into a flattened member's keys. Without it every level of a flatten chain resolves the one below it twice (2^n) and an enum of some 80 events that share two flattened groups runs out of the budget. A schema is kept only when nothing around it shaped it: `limited_answers` did not move while it was built and no generic instance was open. The memo is keyed by name and view alone, which is right because every nested conversion gets the caller's two maps and the outermost one forgets everything when it ends (`item_memo::Scope`): never call a conversion with other maps from inside one |
| `parser/schema/serde_attrs/keys.rs` | ~470 | `SerdeKeys`: every serde key of one attribute list in one parse (each single-key extractor parses the whole list again). A list it cannot read plainly is handed to the extractors, which stay the definition of what a list means |
| `parser/result_alias/{names,item_index,parse_memo}.rs` | ~280 / ~170 / ~80 | Alias-name gate (`return_type_may_name_alias`), name index of memo-held items, per-resolution parse memo |
| `parser/schema/item_memo.rs` | ~250 | One parse per stored definition per conversion; the generator keeps one memo around both views of a documented type (`component_schemas.rs`, `build_one`). A worker's memo lives as long as the worker, so it holds what types OPEN (a flattened member, a tagged payload), never the definition of every type the worker builds (`parse_own_item`: keeping those took a 500-route app from 65 to 98 MB) |
| `openapi_generator/defaults/own_types.rs` | ~110 | What a bare `#[serde(default)]` takes from its field's type. The module of the struct is asked for (a parse of its file: 40 ms for 100 KB of models) only by a spelling the file may bind; `Vec<..>`, `bool`, `chrono::NaiveDate` mean the same in every module |
| `openapi_generator/path_keys.rs` | ~30 | `PathKeys`: the canonical key of a source file once per spelling. The route files of a document are named by the collector, by the `#[route]` storage and by the parsed files: compare them by it, never by `normalize_path_key` in a loop |
| `parser/extractor_validation/settled.rs` | ~400 + tests | The route files whose handlers read no type without `Schema`, told by the stored signatures, the stored types and the names the collector's walk read: the check of a cold build parses only the others. A file may be parsed for nothing, never settled for nothing |
| `source_tokens.rs`, `route_impl/module_fns.rs` | ~460 / ~290 | `#[route]` PARSES NO FILE FOR A PLAIN HANDLER: which inline module it stands in and whether its name is declared twice are read off the collector's facts of the file (`collector::FileScope`, which `vespera!` needs as well), whether its return type may name an alias off the file's tokens (one pass per content; a parse only for a text `source_tokens::read` gives up on). `Handler::of` says where a handler stands whoever writes it (see `call_site.rs`); one a macro writes in an inline module is no route and is kept apart (`OUT_OF_REACH`) for the warning of `vespera!`. Ask `module_fns`, not `cron_impl::inline_module_of`, whose index is the `facets` parse (`route_impl/tests_scope.rs`, `handlers_that_name_no_alias_parse_no_file`) |
| `route_impl/signatures.rs` | ~310 | Stored `#[route]` signature strings per file content; `unstored_signatures`: the same expansion for the route files a handler is documented off that no `#[route]` stored (`collector::documented_off_file`: a `vespera!` written above its `mod routes;`, a `#[cfg(not(test))]` handler in a test build), part of the storage-verdict hash so an alias defined outside the route folder is an input |
| `openapi_generator/component_schemas/refs.rs` | ~570 | Typed reach / `$ref` walks of the document, borrowed names; `rename_refs` renames in place |
| `vespera_impl/cron_discovery/{summary,persist}.rs` | ~300 / ~240 | Per-file cron summaries (their parse: `collector::job_file`), persisted to `target/vespera/cron-<crate tag>.cache` (fingerprint + content hash per file; keyed by the `--cfg` set, `--test`, the crate name and the `--extern` names, not the whole argv) |
| `vespera_impl/storage_verdicts.rs` | ~320 | Test-only verdicts, module table, shared-name resolutions and unstored handler signatures of the route-cache key, persisted to `routes-<tag>.verdicts` with every input's fingerprint and content hash; an input compared by value (`derived_cutoff`) is recorded as the file it was derived from (`Deps::plain_by_file`), so the hash of a crate whose `vespera!` is expanded before its route modules is recorded too |
| `vespera_impl/route_hash.rs` | ~70 | Every field of the stored `#[route]` entries, for the route-cache key (named one by one: a new field does not compile until it is hashed) |
| `vespera_impl/stamps.rs` | ~270 | Recording / checking the fingerprints of files read with plain `std::fs` (route files, sidecars, `openapi.json`): `recordable_fingerprint` (unknown inside the racy window), `fingerprint_holds`, the fallback counter behind a hit's restamp; `FileStamp` of a route file (fingerprint, content hash, `collector::document_hash`): an edit that changes the content hash and not the last one is a hit (`edited_files`) |
| `vespera_impl/openapi_io/pretty.rs` | ~140 + tests | `openapi.json` is made from the compact text the router embeds, line breaks and indentation only: the document is serialized ONCE per generation (`spec_serialize` in the profile counts it) |
| `vespera_impl/tag_gc.rs` | ~240 | Deletes the build files of invocation tags unseen for 30 days |
| `vespera_impl/json.rs` | ~170 | `to_string` of a `vespera_core::record::Field`: byte for byte what `serde_json::to_string` writes, in half the time of a macro built without optimisation (one loop per string, one buffer) and without code per type. Whatever an expansion writes as JSON goes through it; a record it reads back is a `vespera_core::record!` table, read with `record::from_text` |
| `vespera_impl/macro_dev.rs` | ~510 + tests | Which build of the macro wrote a record, beside its version: its sources and those of `vespera_core` without the test files (a `path` dependency), the directory (a git checkout of cargo), nothing (a packaged one) |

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
- A FILE THE GENERATED CODE INCLUDES MUST BE OLDER THAN THE BUILD THAT WRITES IT:
  cargo takes an `include_str!` input that is newer than the start of the build
  that read it for a changed one, and compiles the crate, and all that depend on
  it, once more. `sidecar_write::write_in_stem` gives every content-addressed
  file a fixed old mtime; a new include target goes through it.
- EVERY BUILD OF A CRATE WITH `export_app!` PUBLISHES TO THE SAME FILE, while
  cargo keeps the artifacts of all its builds (features, versions, targets). A
  parent merges the document of the artifact it links
  (`merge_lookup::linked_copy`: the dep-info beside the `--extern` file names
  the copy that artifact was compiled with), not the one published last.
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
  own argument types (`&Field`, `&&&Context`; under `inner(..)` a reference to
  the element the field's type shows, `rule_fns::element`: the five types garde
  implements `Inner` for, by their written form; for any other type, such as an
  alias, what the rule's closure annotates), and `schema_type!` emits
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
  the macro, E0599 in the DTO expanded first) unless the struct lists one of
  them (`derived.rs`, `HELPERS`: SeaORM's, diesel's and sqlx's; `KEEPING`
  holds the attribute macros that hand the rules on as written, `serde_as`
  among them, by the path their name resolves to), and on a `mod`, which has no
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
  the `mod` index of the files on the way (`declared::located`), NEVER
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
  `inner(..)` whose value neither the field's type nor its closure says, a field
  with a `garde` under `cfg_attr`, a field the DTO's module cannot read, a relation
  field, container rules, and the expression arguments of the other rules.
  A DTO of a DTO copies the first DTO's `custom(<Source>::__vespera_garde_..)`
  through the walker, which must name `Source` from the second module. A
  `Source` the crate root cannot name (a private module on its path, a struct
  that is not `pub(crate)`: `field_sets::named_anywhere`) cannot be named from
  every module, so the first DTO is then NOT given `#[schema(__no_rule_fns)]`:
  its derive writes functions that call the source's, and the second DTO
  names those (cycle 2 round 9; the walker refused the second DTO, which
  compiled when the closure was copied twice). Such a first DTO
  (`field_sets::RuleFnNaming`, `Take::Forwarded`) names the source's functions
  by their paths too, wherever `partial` moves them. Only where the source's
  closure alone says what the value is does it repeat that annotation:
  `inner(custom(|value: &Tag, context| (<Source>::function)(value, context)))`,
  unless the annotation names a parameter of a generic source or `Self`, which
  mean something else in the DTO. NO IMPORT MAY END UP AROUND A FORWARDED RULE:
  the DTO's derive writes no function for a block, and the second DTO is refused.
  The walker repeats the source module's glob imports of other crates (`use
  sea_orm::entity::prelude::*;`) around every expression that holds a name the
  crate does not name, `Vec` and `u8` among them, so nothing it reads as an
  expression may carry a type (rounds 10 to 13 fell into this four times): the
  annotation travels in the marker, a string literal, and is re-rooted there as
  a type (`rule_fns/markers.rs`, `reroot_marker`). A MARKER IS A STRING LITERAL
  ALONE IN A `custom(..)` RULE that starts with a function name of the field it
  stands on; every other string of a rule is the user's, whatever it holds. The
  lists of a forwarding DTO are made when one asks (`FieldMarks::calling`), and a
  field without a function is not asked how to name any.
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
- NEVER PARSE A MODULE'S FILE PER CALL (cycle 2 round 10; `module_items`, which
  does, is for tests only): its `syn` items cannot be kept (bridge handles), so
  a lookup that asked for them paid a parse of the source file per
  `schema_type!` call. That was every lookup outside the plain
  `src/a/b.rs` fast path, the common `use crate::models::User;
  schema_type!(Dto from User)` among them: 300 DTOs of one 519 KB file were
  320 full parses, 51.3 s of `schema_type!` in a 54.8 s `cargo check`. Every
  question about a module (its scope, its structs, the modules around it, where
  it lives) is now answered from the ONE fallback parse its file gets for its
  facets, in whatever order they are asked: `module_scope/tests_round12.rs` and
  `struct_index.rs` lock that none of them parses a file. KEEP `CrateLayout` A
  HANDLE: a key that holds its paths again pays for them on every lookup. A slot
  in front of `call_site_module` (`file_lookup/call_site_module.rs`) must replay
  the inputs its memo replays into the enclosing tracked computation: do not
  cache its answer by epoch alone.
- WHAT A `schema_type!` WRITES IS IN NO FILE, so every lookup by file has to
  be told: a module's scope knows the DTO, its inline relation types and its
  adapter wrappers from the invocation (`module_scope/module_items.rs`,
  `generated_dto`; `dto_input` cuts the invocation of one DTO out of its file),
  and `schema_macro/mod.rs` (`stored_item`) tells the
  same-named DTOs of several modules apart (every model has its own
  `schema_type!(Schema from Model, name = "..")`). A function written beside a
  DTO and named by one of its serde attributes (column default, container
  default, `partial` codec) is `pub(crate)` and re-rooted by
  `generate_type/helper_key.rs` (`generated_beside`): a DTO of that DTO
  carries the attribute. A new kind of helper needs both, or the second DTO is
  E0425 (`crates/vespera/tests/schema_type_dto_of_dto.rs`).
- A `schema_type!` call parses its source once and hands the parsed struct on
  by value; what a relation needs of its target model is kept per (source,
  target) in a `TrackedMemo` (`inline_types.rs`, `Related`;
  `from_model/target_shape.rs`; `same_file_override.rs`,
  `related_model_fields`), never the model's text or `syn` values.
- proc-macro2 LEXES EVERY TEXT TWICE INSIDE RUSTC: its own lexer first, to know
  the text is valid (nine tenths of the cost), then the compiler's. A text the
  macro printed itself (a stored definition) goes straight to the compiler's
  (`file_cache.rs`, `parse_printed`; a fifth of `schema_type!` in a crate of
  SeaORM models). Never a text cut out of a file or written by a user: a token
  the compiler's lexer refuses is a compile error of the crate, not an `Err`.
- THE DERIVE PRINTS ITS ITEM BEFORE IT ASKS WHETHER TO REWRITE IT
  (`schema_assertions/map_leaf/rewrite.rs`, `text`). The compiler prints an
  attribute list with the spaces of the file, and the stored text is part of the
  route-cache key and what two types of one name are compared by, so a list is
  stored re-spelled, token by token. One that is spelled so already
  (`is_plainly_spelled`, read off the printed text) is not taken apart for it;
  the answer is no for whatever that reader does not know. `garde_emit` asks a
  serde key only where the derive's one read of the lists
  (`schema_impl/checked.rs`, `SerdeKeys`) saw it: a key it starts to read must
  be added there.
- ASK A FIELD'S ATTRIBUTES ONCE PER CALL: each `path().is_ident(..)` and each
  `ident == ".."` makes a `String` in the compiler. Several names are matched
  on one text (`field_attrs::name_of`), a word the source's text does not have
  is not asked for at all (`has_garde`, `has_cfg` in `generate_type.rs`,
  `has_cfg_attr` in `inline_types.rs`), and `#[sea_orm(..)]` is parsed at the
  first question about its field (`SeaOrmAttrs`): never for one the DTO
  leaves out.
- `schema!` IS GIVEN ONLY THE STORED TYPES ITS SCHEMA CAN DEPEND ON
  (`schema_macro/codegen/reachable.rs`: the names read off the definitions the
  conversion opens). A type taken too many is only slower, one too few is a
  wrong schema: a conversion that starts to look into another definition, or to
  derive a name from another one, needs its rule there.
  `reachable_types_answer_as_the_whole_storage` holds generated type sets
  against the whole storage. The names of what it is given, and of the type
  arguments of the call, are resolved as the document resolves them
  (`resolved_types`, through `SharedIdents`): a `type` alias, a renaming import
  and one of two types of one name used to give another schema than the
  component of the same type. A call in a crate of 960 stored types copied,
  sorted and indexed all of them before: 32 720 allocations and 63 Mcycles, now
  about 1600 and 4. A walk that opens a good part of the types ends and takes
  all of them (a type that names every other one: 4 % more cycles than before,
  25 % without that end).
- Filesystem I/O happens at compile time (can affect IDE)
- ONE PARSE PER FILE FOR ALL THREADS: the facets of a file (`file_cache/facets.rs`) live in a process-wide table, so the workers of a parallel `vespera!` and rust-analyzer's fresh thread per expansion find what was parsed before them, and a thread that asks while another one parses waits for that parse. A version answers only for the text it was parsed from (compared, never vouched for by a fingerprint). Share the input like this, not the outputs: a `file_cache::Shared` table of `storage_module_path` results measured no gain, because each worker still derived the index before it consulted the table. What is still parsed once per thread or caller lies outside the facets: the shallow parses of the collector and of `route_impl/signatures.rs`.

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
| `crates/vespera_macro/src/openapi_generator.rs` | ~990 | OpenAPI doc assembly |
| `crates/vespera_macro/src/mcp.rs` + `mcp/tools.rs` | ~400 | Feature `mcp`: `parse_flag` (the flag of `#[route]`, a compile error without the feature), `table` (the flagged routes as tools, JSON text made from the finished document before child specs are merged; kept in the route cache as `CollectedMetadata::mcp_tools`), `mount` (`.mcp(&[..])` of the generated router) and `export` (`__VESPERA_MCP` of an exported app) |
| `crates/vespera_macro/src/mcp/events.rs` | ~210 | Feature `mcp-events`: `mcp_events![Payload(Arguments), ..]`. Each event is documented as a route that takes its arguments and returns it, so its schemas are those of a request and a response of the OpenAPI document (`$defs` by `tools::own_definitions`) |
| `crates/vespera_macro/src/vespera_impl/docs_gzip.rs` | ~260 | Compile-time gzip bundle of the documents an **optimised** build serves (a dev build or `cargo check` spent a quarter of `vespera!` on it, so there they are `Gzip::Lazy`; `env_access::optimised_build`; both kinds share the route cache, a hit makes a missing bundle from the embedded spec) (`spec_url` spec, Swagger UI / ReDoc pages rendered with `vespera_core::docs`): `vespera_gzip-<tag>-<key>.bin` sidecar (3 length-prefixed slots), content-addressed by a key over the spec hash, served slots, gzip level and page templates; cache fields `docs_gzip_key` / `docs_gzip_fingerprint`; none for a merging `vespera!` |
| `crates/vespera_macro/src/collector.rs` | ~480 | Filesystem route scanning (per-file facts: `collector/file_facts.rs`) |
| `crates/vespera_macro/src/schema_macro/file_cache/` | split modules | Compile-time caches: content / fingerprint cache (`file_cache.rs`), `derived` per-content values, `tracked` dependency records, `shared` cross-thread values, `facets` (one fallback parse per file), worker snapshots (`share`), `sweep`, `profile` (`VESPERA_PROFILE` counters + per-macro totals); see `crates/vespera_macro/AGENTS.md` |
