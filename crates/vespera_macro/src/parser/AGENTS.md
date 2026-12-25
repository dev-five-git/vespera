# PARSER MODULE

Extracts types from Rust AST to build OpenAPI schemas/parameters.

## STRUCTURE

A `.rs` file followed by `+ dir/` is a module file with a sibling directory of
child modules; a bare `dir/` is a directory module with its own `mod.rs`.

```
parser/
├── mod.rs                          # Re-exports public API
├── schema/                         # Rust types → JSON Schema (see below)
├── parameters.rs + parameters/     # Handler params → OpenAPI Parameters
│                                   #   parameters/{header,path,query,shared}.rs (+ query/tests.rs)
│                                   #   + parameters/{tests_groups,tests_shapes}.rs
├── operation.rs + operation/       # Function → OpenAPI Operation
│                                   #   operation/{tests,tests_extractor_wrappers,tests_form_query,
│                                   #   tests_bare_path,tests_path_extractors,tests_request_shapes,tests_status,tests_validated}.rs
├── request_body.rs + request_body/ # Json<T> / Form<T> / TypedMultipart<T> / raw bodies → requestBody (request_body/tests_raw_idents.rs)
├── response.rs + response/         # Return type → responses (response/{tests,tests_names,tests_parts,tests_raw_idents}.rs)
├── result_alias.rs + result_alias/ # Return-type alias expansion (type ApiResult<T> = ..; result_alias/{binary_roots,expansion,imports,inline_modules,item_index,names,parse_memo}.rs + tests_*.rs; expansion/tests_arg_count.rs; names/tests.rs; binary_roots = Cargo binary-root filter for the crate-wide alias scan + memoised per-file module / test facts (`lookup_files`); inline_modules = inline `mod` lookup skipping `#[cfg(test)]` twins; names = the `type` / `use .. as` / `mod` name gate (a name no file declares is never looked up; `return_type_may_name_alias` for the `#[route]` caller); item_index = per-parse-memo name index of memo-held item lists; parse_memo = `with_parse_memo`, one shallow parse per file per resolution, handed out as `Rc`)
├── path.rs                         # Path parameter extraction
├── extractors.rs                   # Validated<T> / Result / WithRejection / Cached unwrapping
├── extractor_validation.rs + extractor_validation/ # Compile-time Schema-backed extractor check
│                                   #   (extractor_validation/{declaration,qualified,settled,tests,tests_scope}.rs; settled = the
│                                   #   route files that need no check, told without a parse)
├── tests_raw_sweep.rs              # Raw-identifier spellings of extractor and keyword names (tests only)
├── known_names.rs                  # Every name the parser gives a meaning (extractors, wrappers, response and builtin types): what a renamed import of one is resolved to
├── is_keyword_type.rs              # Response keyword types (HeaderMap / StatusCode / CookieJar / Result; used by response.rs)
├── type_groups.rs                  # Looks through Type::Group / Type::Paren (strip_type_groups, unwrap_option, ungroup_return); reads values without the groups of a macro's fragments (parse_value, parse_values, parse_type)
└── snapshots/                      # insta test snapshots
```

```
parser/schema/
├── mod.rs                          # Re-exports the schema public API
├── item_memo.rs                    # One parse per stored definition per conversion (and around both views of a documented type)
├── ident_text.rs                   # One `to_string` per ident (raw prefix stripped), shared with `parser`
├── type_schema.rs + type_schema/   # Type → SchemaRef
│                                   #   type_schema/{conversion.rs + conversion/{json_paths,map_keys,schema_def,tests,tests_arms,
│                                   #   tests_const,tests_groups,tests_instances,tests_map_keys,tests_path_keyword,tests_projection,
│                                   #   tests_raw_idents,time_schemas,tuple_schema,unsigned_int,builtin_names}.rs, generic_instances.rs,
│                                   #   nullable.rs}; map_keys = what a map's key is written as (`propertyNames`), each form held
│                                   #   against serde_json by crates/vespera/tests/schema_map_keys.rs
├── struct_schema.rs + struct_schema/ # Struct → JSON Schema
│                                   #   struct_schema/{flatten.rs + flatten/{combinators,keyed,leaving,opaque,resolve,shadow,tests,
│                                   #   tests_leaving}.rs, missing_key (which types serde reads as `None` when the key is missing),
│                                   #   tests, tests_empty_tuple, tests_option_output, tests_ref_escape, tests_self,
│                                   #   tests_serde_fidelity, tests_transparent,tests_wire_names,tests_wire_override}.rs
├── enum_schema.rs + enum_schema/   # Enum → JSON Schema
│                                   #   enum_schema/{representations.rs + representations/
│                                   #   {tests,tests_closed,tests_fidelity}.rs, unit.rs, variant.rs,
│                                   #   tests_validate.rs, validate.rs (internally tagged checks), file_shadows.rs (bare std names the file rebinds)}
├── serde_attrs.rs + serde_attrs/   # Serde attribute extraction
│                                   #   serde_attrs/{codec,common,enum_repr,extract,fallback,keys,rename_case,tests_walks}.rs
│                                   #   (fallback/tests.rs); keys.rs: `SerdeKeys::of` reads every key of a list in ONE parse. Ask it, not
│                                   #   the single-key extractors, wherever more than one key of an item is needed (tests_walks counts)
├── garde_rules.rs + garde_rules/   # #[garde(..)] rules → JSON Schema keywords (garde_rules/tests.rs)
├── generics.rs + generics/         # Generic type parameter substitution (generics/tests.rs)
├── schema_attrs.rs + schema_attrs/   # #[schema(...)] constraint extraction (incl. value_type; schema_attrs/tests_bounds.rs)
├── scoped_ident.rs                 # Module-scoped keys for renames sharing an ident
├── self_type.rs                    # `Self` in a derive's definition replaced by the item's own path
├── wire_override.rs                # value_type / serde with / into / from schema overrides
├── embedded.rs + embedded/         # Reopen embedded objects for flatten / tagged payloads
│                                   #   (embedded/tests.rs)
├── request_view.rs + request_view/ # {Name}Input request views (request_view/{facts,flat_keys,idents,input_map,test_support,tests,
│                                   #   tests_external,tests_field_type,tests_flat_params,tests_groups,tests_raw}.rs)
└── snapshots/                      # insta test snapshots
```

## WHERE TO LOOK

| Task | File | Notes |
|------|------|-------|
| Add schema type support | `schema/type_schema/conversion.rs` | `parse_type_to_schema_ref()` |
| Add struct/enum schema shape | `schema/struct_schema.rs`, `schema/enum_schema.rs` | Re-exported via `schema/mod.rs` |
| Change serde attribute handling | `schema/serde_attrs/` | `extract.rs`, `enum_repr.rs`, `rename_case.rs` |
| Decide whether a key may be left out | `schema/struct_schema/missing_key.rs` | `may_be_missing()` (serde fills the key in, and garde takes what it fills in): the fields of a struct and the query parameters (`parameters/query.rs`) both ask it. A `None` garde refuses (`#[garde(required)]`, `garde_rules::refuses_none`) is no value of a request in any place: field, position, flattened member, payload, default; `flattened_member()` / `peel()` (`flatten.rs`) say what a flattened field or a boxed extractor type is read as |
| Handle new extractor | `parameters.rs` | `parse_function_parameter()`, dispatching into `parameters/`; add its name to `known_names.rs` when no list there holds it, or `use .. as ..` of it is not documented |
| Unwrap `Validated<T>` / `ValidatedWith<C, T>` (last generic argument) / `Result<T, Rejection>` / `WithRejection<T, R>` / `Cached<T>` | `extractors.rs` | `request_extractor()` |
| Reject non-`Schema` extractor types | `extractor_validation.rs` | Compile-time diagnostic |
| Modify operation generation | `operation.rs` | `build_operation_from_function()` |
| Add response type | `response.rs` | `parse_return_type()` |
| Detect response keyword types (`HeaderMap` / `StatusCode` / `CookieJar` / `Result`) | `is_keyword_type.rs` | Last-segment match, used by `response.rs` (extractors: `extractors.rs` / `parameters.rs`) |

## KEY FUNCTIONS

`parse_struct_to_schema`, `parse_enum_to_schema` and the `extract_*` serde
helpers are re-exported from `parser/mod.rs`, so import them from `parser` —
not from their defining submodule.

| Function | File | Purpose |
|----------|------|---------|
| `parse_struct_to_schema()` | `schema/struct_schema.rs` | Struct → JSON Schema object |
| `parse_enum_to_schema()` | `schema/enum_schema.rs` | Enum → oneOf/enum schema |
| `parse_type_to_schema_ref()` | `schema/type_schema/conversion.rs` | Type → `SchemaRef` (main entry) |
| `extract_rename_all()` | `schema/serde_attrs/extract.rs` | Serde attribute parsing |
| `parse_function_parameter()` | `parameters.rs` | FnArg → Parameter[] |
| `parse_request_body()` | `request_body.rs` | FnArg → requestBody |
| `parse_return_type()` | `response.rs` | ReturnType → responses |
| `build_operation_from_function()` | `operation.rs` | ItemFn → Operation |
| `validate_schema_backed_extractors_with_cache()` | `extractor_validation.rs` | Extractor generic must derive `Schema` |

## CONVENTIONS

- **BTreeMap**: Always use for deterministic output
- **SchemaRef**: Inline or $ref - prefer $ref for complex types
- **known_schemas**: Pass around to resolve cross-references
- **Component of a generic type**: the type as a use without arguments means it, its parameters' defaults put in (`with_default_arguments`, through `item_memo::{parse_own_item, named_alone}`). A use WITH arguments starts from the definition as written (`parse_schema_def`, `FlatKinds::param_of`)

## TYPE MAPPING

| Rust Type | OpenAPI Schema |
|-----------|----------------|
| `String`, `&str` | `{ type: "string" }` |
| `i32`, `u32`, etc | `{ type: "integer" }` |
| `f32`, `f64` | `{ type: "number" }` |
| `bool` | `{ type: "boolean" }` |
| `Vec<T>` | `{ type: "array", items: T }` |
| `Option<T>` | T schema made nullable: `type: [T, "null"]`; a `$ref` (or a composition) becomes `anyOf: [<schema>, { type: "null" }]` |
| `HashMap<K,V>` | `{ type: "object", additionalProperties: V }`, with `propertyNames` for a `K` that is not just any string |
| Custom struct | `{ $ref: "#/components/schemas/Name" }` |

## EXTRACTOR HANDLING

| Axum Extractor | OpenAPI Location |
|----------------|------------------|
| `Path<T>` / `Option<Path<T>>` | path parameters (one per `{name}` of the route path) |
| `Query<T>` / `OptionalQuery<T>` | query parameters (`OptionalQuery`: every parameter optional). Named after the binding: a non-struct `T` or a non-primitive `Header<T>` on an unnamed `_` binding documents nothing (no name to give it; not a compile error). A flattened enum is one parameter too, named after its field. Below a `flatten` serde has only strings to read from (`shared.rs`, `is_read_from_a_string`): a number there is documented as a string, an enum of strings keeps its values |
| `Form<T>` | requestBody `application/x-www-form-urlencoded` (query parameters with `form_in_query`, e.g. GET) |
| `Json<T>` | requestBody `application/json` |
| `TypedMultipart<T>` / `TypedMultipartWithLimits<T, ..>` / `Multipart` | requestBody `multipart/form-data` |
| `Validated<E>` / `ValidatedWith<C, E>` (last generic argument) / `Result<E, R>` / `WithRejection<E, R>` / `Cached<E>` | documented as the wrapped extractor `E` |
| `State<T>` | ignored |
| `WebSocketUpgrade` | a `101` response in the place of the `200`; behind a `Result`, beside it (`websocket.rs`, which also refuses a route that is no `get`) |
| `TypedHeader<T>` | header parameter (reserved names `Accept` / `Content-Type` / `Authorization` are dropped; route-level `headers = [...]` keeps them as written) |

## ANTI-PATTERNS

- **NEVER** hardcode schema names - use `known_schemas` lookup
- **NEVER** look a path with a leading `::` up by its last segment: it is a type nothing documents (`definition_key` / `lookup_key` answer `None` for it)
- **NEVER** panic on unknown types - return sensible default
- **NEVER** read the value of an attribute or macro argument with a bare `parse::<Expr>()` / `parse::<Type>()` - use `parse_value` / `parse_values` / `parse_type` (`type_groups.rs`): a `$n:literal` of a user's macro is a group around the literal. (`LitStr`, `LitInt`, `Ident` and `Path` read through such a group themselves.) `crates/vespera/tests/macro_fragments.rs` writes every argument both ways
- Serde attributes **MUST** be respected (rename, rename_all, default)
