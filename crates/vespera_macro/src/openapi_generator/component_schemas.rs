//! Component schema lookup, file-cache indexing, and schema parsing.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
    rc::Rc,
};

use vespera_core::schema::schema_name_of_ref;

use crate::{
    metadata::CollectedMetadata,
    openapi_generator::{
        defaults::{OwnTypes, process_default_functions_in},
        paths::with_own_instances,
        workers::{cores, parallel_filter_map, workers_for},
    },
    parser::{
        ident_text, parse_enum_to_schema, parse_struct_to_schema,
        schema::{
            SerdeSide, attribute_types, generic_instances,
            item_memo::{parse_item, with_item_memo},
            registry_keys, request_view,
        },
    },
};

/// The `{Name}Input` request-view names for the documented types a request can
/// reach (`requested`, see [`request_types`]; no other type is read, so none has
/// a request view to name, see [`request_view`]). A view can only differ through
/// a `serde` attribute, a `#[form_data(default)]`, a one-sided
/// `Serialize_repr` / `Deserialize_repr` derive, a `HashSet` / `BTreeSet` /
/// `Duration` / `Decimal` type (`request_view::type_view_differs`), an
/// `Option` field (written as `null`, but optional on input) or an externally
/// tagged enum mixing unit and data variants (`{"Unit": null}` is also read).
/// When no definition mentions one of them (and none is an `enum`), none is
/// parsed; otherwise every one is, and only those that differ get a view name.
pub(super) fn input_names(
    metadata: &CollectedMetadata,
    known_schema_names: &HashSet<&str>,
    scoped: &[ScopedRustIdent<'_>],
    requested: &[bool],
) -> request_view::InputNames {
    let requested = || {
        let types = metadata.structs.iter().zip(requested);
        types.filter_map(|(meta, requested)| requested.then_some(meta))
    };
    let documented: Vec<&crate::metadata::StructMetadata> =
        requested().filter(|s| s.include_in_openapi).collect();
    if !documented.iter().any(|s| {
        [
            "serde",
            "form_data",
            "_repr",
            "Set",
            "Duration",
            "Decimal",
            "enum",
            "Option",
        ]
        .iter()
        .any(|needle| s.definition.contains(needle))
    }) {
        return std::sync::Arc::default();
    }
    // Only names leave this function, so the definitions are parsed with
    // proc-macro2's fallback forced: no token crosses the compiler bridge
    // (declared first, so the hold outlives every parsed item).
    let _forced = crate::schema_macro::file_cache::force_fallback();
    let items: Vec<Option<syn::Item>> = documented
        .iter()
        .map(|s| syn::parse_str::<syn::Item>(&s.definition).ok())
        .collect();
    // Each type's scoped keys, in `scoped` order (one pass, not one scan of
    // `scoped` per type).
    let mut scoped_keys: HashMap<&str, Vec<&str>> = documented
        .iter()
        .map(|meta| (meta.name.as_str(), Vec::new()))
        .collect();
    for entry in scoped {
        if let Some(keys) = scoped_keys.get_mut(entry.name) {
            keys.extend(entry.keys.iter().map(String::as_str));
        }
    }
    let sources: Vec<request_view::ViewSource<'_>> = documented
        .iter()
        .zip(&items)
        .filter_map(|(meta, item)| {
            Some(request_view::ViewSource {
                name: &meta.name,
                rust_ident: meta.rust_ident.as_deref(),
                scoped_keys: scoped_keys.remove(meta.name.as_str()).unwrap_or_default(),
                item: item.as_ref()?,
            })
        })
        .collect();
    // The known names the views ask about: those an input could be called, and
    // those a relation of a requested type stands for (requested itself then).
    let named = requested().flat_map(|meta| [Some(&meta.name), meta.rust_ident.as_ref()]);
    let taken: BTreeSet<String> = named
        .flatten()
        .map(String::as_str)
        .filter(|name| known_schema_names.contains(name))
        .chain(
            known_schema_names
                .iter()
                .copied()
                .filter(|name| name.contains("Input")),
        )
        .map(ToString::to_string)
        .collect();
    request_view::compute_input_names(&sources, &taken)
}

/// `input_names` without the inputs whose built schema equals the response
/// view's, or `None` when every input differs.
pub(super) fn without_identical_inputs(
    input_names: &request_view::InputNames,
    schemas: &BTreeMap<String, vespera_core::schema::Schema>,
) -> Option<request_view::InputNames> {
    // Both views serialize through one `Serialize` impl, so equal JSON is
    // equal text: they are compared as bytes written into two reused buffers
    // (no JSON value tree per view). A view that does not serialize matches
    // only another that does not either.
    let (mut component_json, mut input_json) = (Vec::new(), Vec::new());
    let serialize = |schema: &vespera_core::schema::Schema, out: &mut Vec<u8>| {
        out.clear();
        serde_json::to_writer(&mut *out, schema).is_ok()
    };
    let identical: BTreeSet<&String> = input_names
        .iter()
        .filter(|(component, input)| {
            let (Some(component), Some(input)) =
                (schemas.get(component.as_str()), schemas.get(input.as_str()))
            else {
                return false;
            };
            let component_ok = serialize(component, &mut component_json);
            let input_ok = serialize(input, &mut input_json);
            component_ok == input_ok && (!component_ok || component_json == input_json)
        })
        .map(|(_, input)| input)
        .collect();
    if identical.is_empty() {
        return None;
    }
    Some(std::sync::Arc::new(
        input_names.without_inputs(|input| identical.contains(input)),
    ))
}

/// The request-view components the generator built (`generated`, see
/// [`generated_request_views`]) that no request body reaches are dropped: a
/// type that only ever appears in responses keeps a single component. A user
/// `.Input` component name is rejected before generation
/// (`openapi_generator.rs`), so every `generated` name is the generator's own
/// and a user component never reaches this pruning.
pub(super) fn prune_unreferenced_inputs(
    schemas: &mut BTreeMap<String, vespera_core::schema::Schema>,
    paths: &BTreeMap<String, vespera_core::route::PathItem>,
    generated: &BTreeSet<String>,
) {
    let built = || generated.iter().filter(|name| schemas.contains_key(*name));
    if built().next().is_none() {
        return;
    }
    let reached = reach(schemas, path_refs(paths).request);
    let unreached: Vec<&String> = built()
        .filter(|name| !reached.contains(name.as_str()))
        .collect();
    for name in unreached {
        schemas.remove(name);
    }
}

/// The request-view components built for this document: the `{Name}Input`
/// views of `input_names` and the `.Input` instances `generic_instances`
/// materialised (`Tree_i32.Input`). The user components never end in `.Input`
/// (`vespera!` rejects such a name before the materialised ones are added), so
/// the suffix of a `schemas` key identifies a materialised view.
pub(super) fn generated_request_views(
    input_names: &request_view::InputNames,
    schemas: &BTreeMap<String, vespera_core::schema::Schema>,
) -> BTreeSet<String> {
    let materialized = schemas
        .keys()
        .filter(|name| name.ends_with(".Input"))
        .cloned();
    input_names.values().cloned().chain(materialized).collect()
}

/// Give a request-only type its own name back: when a request body reaches
/// a type's `{Name}Input` but nothing outside the request side reaches its
/// `{Name}` (the response view), the request view takes over `{Name}` and
/// every `{Name}Input` `$ref` (of `paths` and `schemas`) points at it, so no
/// orphan response view is left behind. `Tree_i32.Input` → `Tree_i32`
/// alike. A type also returned keeps both components.
///
/// The response side is everything a path reaches outside its request
/// parameters / bodies, plus every component the request side does not
/// reach (an unused type stays documented, with what it references) — not
/// the `{Name}` views being replaced, which only their own (also replaced)
/// views reference: `CreateOrder { items: Vec<LineItem> }` used only as a
/// request body gives `CreateOrder` and `LineItem`.
///
/// Runs after [`prune_unreferenced_inputs`] (every remaining input is
/// reached by a request). Only `generated` request views are renamed: a user
/// component named `X.Input` keeps its name.
pub(super) fn collapse_request_only_inputs(
    schemas: &mut BTreeMap<String, vespera_core::schema::Schema>,
    paths: &mut BTreeMap<String, vespera_core::route::PathItem>,
    input_names: &request_view::InputNames,
    generated: &BTreeSet<String>,
) {
    // Input component → the component whose request view it is.
    let mut inputs: BTreeMap<&str, &str> = input_names
        .iter()
        .filter(|(component, input)| {
            schemas.contains_key(component.as_str()) && schemas.contains_key(input.as_str())
        })
        .map(|(component, input)| (input.as_str(), component.as_str()))
        .collect();
    inputs.extend(
        generated
            .iter()
            .filter_map(|name| Some((name.as_str(), name.strip_suffix(".Input")?))),
    );
    if inputs.is_empty() {
        return;
    }
    let refs = path_refs(paths);
    let request = reach(schemas, refs.request);
    let views: BTreeSet<&str> = inputs.values().copied().collect();
    let mut roots = refs.other;
    roots.extend(
        schemas
            .keys()
            .map(String::as_str)
            .filter(|name| {
                !request.contains(name) && !views.contains(name) && !inputs.contains_key(name)
            })
            .map(Cow::Borrowed),
    );
    let response = reach(schemas, roots);
    let renames: BTreeMap<String, String> = inputs
        .into_iter()
        .filter(|(_, component)| !response.contains(*component))
        .map(|(input, component)| (input.to_string(), component.to_string()))
        .collect();
    if renames.is_empty() {
        return;
    }
    for (input, component) in &renames {
        if let Some(schema) = schemas.remove(input) {
            schemas.insert(component.clone(), schema);
        }
    }
    refs::rename_refs(schemas, paths, &renames);
}

/// Build schema name and definition lookup maps from metadata.
///
/// Registers ALL structs (including `include_in_openapi: false`) so that
/// `schema_type!` generated types can reference them.
pub(super) fn build_schema_lookups<'a>(
    metadata: &'a CollectedMetadata,
    scoped: &'a [ScopedRustIdent<'a>],
) -> (HashSet<&'a str>, HashMap<&'a str, &'a str>) {
    let mut known_schema_names = HashSet::with_capacity(metadata.structs.len());
    let mut struct_definitions = HashMap::with_capacity(metadata.structs.len());

    for struct_meta in &metadata.structs {
        struct_definitions.insert(struct_meta.name.as_str(), struct_meta.definition.as_str());
        known_schema_names.insert(struct_meta.name.as_str());
    }
    // A type is also reachable by its module path (`crate::a::b::Foo`, or a
    // module-qualified `b::Foo`, see `parser::schema::definition_key`), so a
    // module-qualified use picks the declaration it names. A key that two
    // different declarations claim is registered for neither: the reference
    // falls back to the bare ident instead of resolving to the wrong one.
    // Declarations sharing one exact path (`cfg` twins) keep the first one by
    // schema name, as the ident alias does.
    let mut claims: HashMap<&str, (&ScopedRustIdent<'_>, bool)> =
        HashMap::with_capacity(scoped.iter().map(|entry| entry.keys.len()).sum());
    for entry in scoped {
        for key in &entry.keys {
            let (first, one_path) = claims.entry(key).or_insert((entry, true));
            *one_path &= first.keys[0] == entry.keys[0];
            if (entry.name, entry.definition) < (first.name, first.definition) {
                *first = entry;
            }
        }
    }
    for (key, (first, one_path)) in claims {
        if one_path && !struct_definitions.contains_key(key) {
            struct_definitions.insert(key, first.definition);
            known_schema_names.insert(key);
        }
    }
    // `#[schema(name = "X")] struct Foo` is registered as `X`, but Rust code
    // names it `Foo`: alias the Rust ident onto the same definition so every
    // use resolves (the type conversion then emits `$ref: X`, see
    // `component_name` in `parser::schema::type_schema`). A real schema of
    // the same name always wins over an alias. An ident two renamed types
    // share is an alias of neither: a use of it is resolved to its declaration
    // before (`shared_idents`), and one that could not be names no type here,
    // never the wrong one.
    let mut aliases: BTreeMap<&str, Option<&str>> = BTreeMap::new();
    for struct_meta in &metadata.structs {
        if let Some(ident) = struct_meta.rust_ident.as_deref()
            && !struct_definitions.contains_key(ident)
        {
            aliases
                .entry(ident)
                .and_modify(|definition| *definition = None)
                .or_insert(Some(struct_meta.definition.as_str()));
        }
    }
    for (ident, definition) in aliases {
        if let Some(definition) = definition {
            struct_definitions.insert(ident, definition);
            known_schema_names.insert(ident);
        }
    }

    (known_schema_names, struct_definitions)
}

/// A type's registry keys (see [`scoped_rust_idents`]): its exact
/// `crate::`-anchored module path first, then its module-suffix keys.
pub(super) struct ScopedRustIdent<'a> {
    keys: Vec<String>,
    name: &'a str,
    definition: &'a str,
}

/// The module-path keys of every struct whose declaring module is known from
/// its derive source identity (see [`rust_scope::crate_path`]). Renamed and
/// plain types alike: a plain `api::user::User` is what a relative `user::User`
/// is ambiguous with when a renamed `models::user::User` exists.
pub(super) fn scoped_rust_idents(metadata: &CollectedMetadata) -> Vec<ScopedRustIdent<'_>> {
    let mut crate_paths = rust_scope::CratePaths::default();
    metadata
        .structs
        .iter()
        .filter_map(|meta| {
            let (modules, ident) = crate_paths.of(meta.source_identity.as_deref()?)?;
            Some(ScopedRustIdent {
                keys: registry_keys(&modules, ident),
                name: &meta.name,
                definition: &meta.definition,
            })
        })
        .collect()
}

/// Build file AST cache — parse each unique route file exactly once.
///
/// Deduplicates file paths first, then parses each file a single time.
/// This eliminates redundant file I/O when multiple routes share a source file.
pub(super) fn build_file_cache(metadata: &CollectedMetadata) -> HashMap<String, syn::File> {
    let unique_paths: BTreeSet<&str> = metadata
        .routes
        .iter()
        .map(|r| r.file_path.as_str())
        .collect();
    let mut cache = HashMap::with_capacity(unique_paths.len());
    for path in unique_paths {
        if let Some(ast) = crate::schema_macro::file_cache::get_parsed_file(Path::new(path)) {
            cache.insert(path.to_string(), ast);
        }
    }
    cache
}

/// Build struct name → file path index from cached file ASTs.
///
/// Enables O(1) lookup of which file contains a given struct definition,
/// replacing the previous O(routes × file_read) linear scan.
pub(super) fn build_struct_file_index(
    file_cache: &HashMap<String, syn::File>,
) -> HashMap<String, &str> {
    let mut index = HashMap::with_capacity(file_cache.len() * 4);
    // Path order (not `HashMap` order) decides which file a struct declared
    // in several route files resolves to, so the result is deterministic.
    let mut files: Vec<(&String, &syn::File)> = file_cache.iter().collect();
    files.sort_unstable_by_key(|(path, _)| *path);
    for (path, ast) in files {
        for item in &ast.items {
            if let syn::Item::Struct(s) = item {
                index.entry(s.ident.to_string()).or_insert(path.as_str());
            }
        }
    }
    index
}

/// The file AST a struct's Priority-2 (`#[serde(default = "fn")]`) functions
/// resolve in.
///
/// The file its own `source_identity` names is the one that declares it. An
/// ident-only lookup would read a same-named function from another file: a
/// `struct User` in two route files, or a renamed `#[schema(name)]` struct whose
/// ident is shared, resolves to whichever file sorts first. The ident index is
/// used only for a struct without a source identity.
fn struct_default_file<'a>(
    struct_meta: &crate::metadata::StructMetadata,
    file_cache: &FileLookup<'a>,
    struct_file_index: &HashMap<String, &str>,
) -> Option<&'a syn::File> {
    if let Some(identity) = struct_meta.source_identity.as_deref() {
        return identity_file(identity).and_then(|path| file_cache.file_for_path(path));
    }
    let file_cache = file_cache.file_cache;
    struct_file_index
        .get(&struct_meta.name)
        .or_else(|| {
            struct_meta
                .rust_ident
                .as_ref()
                .and_then(|ident| struct_file_index.get(ident))
        })
        .and_then(|path| file_cache.get(*path))
}

/// Whether a struct `definition` may name a `#[serde(default = "fn")]` function,
/// the only default that reads the file AST (`process_default_functions_for`,
/// Priority 2). Such a function is written `default = ..` (token text: the
/// name, spaces, `=`); a bare `#[serde(default)]` is not. A definition that
/// assigns `default` anywhere, a `#[schema(default = ..)]` included, is kept on
/// the AST path: the check only has to be conservative.
fn may_name_default_fn(definition: &str) -> bool {
    definition
        .match_indices("default")
        .any(|(at, word)| definition[at + word.len()..].trim_start().starts_with('='))
}

/// The file part of a `source_identity` (`file::Ident@line:col`).
fn identity_file(identity: &str) -> Option<&str> {
    let (base, _position) = identity.rsplit_once('@')?;
    base.rsplit_once("::").map(|(file, _ident)| file)
}

/// The route-file ASTs of one generation, looked up by a struct identity's
/// file (see [`FileLookup::file_for_path`]).
struct FileLookup<'a> {
    file_cache: &'a HashMap<String, syn::File>,
    /// The working directory and every entry by its comparison key, built on
    /// the first exact miss (the first entry of a key wins, as a scan in map
    /// order finds it).
    normalized: std::cell::OnceCell<(std::path::PathBuf, HashMap<String, &'a syn::File>)>,
}

impl<'a> FileLookup<'a> {
    fn new(file_cache: &'a HashMap<String, syn::File>) -> Self {
        Self {
            file_cache,
            normalized: std::cell::OnceCell::new(),
        }
    }

    /// The cached file AST at `path`. The identity spells its file as the
    /// compiler reported it (cwd-relative, `\` on Windows, `.` components),
    /// while `file_cache` is keyed by the collector's normalized route paths,
    /// so an exact miss falls back to the entry with the same comparison key
    /// ([`normalize_path_key`]). The exact lookup stays the fast path; the
    /// keys are normalized once per generation, not once per struct.
    fn file_for_path(&self, path: &str) -> Option<&'a syn::File> {
        if let Some(ast) = self.file_cache.get(path) {
            return Some(ast);
        }
        let (cwd, by_key) = self.normalized.get_or_init(|| {
            let cwd = std::env::current_dir().unwrap_or_default();
            let mut by_key = HashMap::with_capacity(self.file_cache.len());
            for (key, ast) in self.file_cache {
                by_key
                    .entry(crate::file_utils::normalize_path_key(key, &cwd))
                    .or_insert(ast);
            }
            (cwd, by_key)
        });
        by_key
            .get(&crate::file_utils::normalize_path_key(path, cwd))
            .copied()
    }
}

/// The struct or enum a type was stored as, shared with the conversions that
/// open it from another type (a flattened member, the payload of a tagged
/// variant).
fn parse_definition(meta: &crate::metadata::StructMetadata) -> syn::Result<Rc<syn::Item>> {
    if let Some(item) = parse_item(&meta.definition) {
        return Ok(item);
    }
    syn::parse_str(&meta.definition)
        .map(Rc::new)
        .map_err(|err| {
            syn::Error::new(
                proc_macro2::Span::call_site(),
                format!(
                    "failed to parse component schema `{}` metadata: {err}",
                    meta.name
                ),
            )
        })
}

/// Whether a type `item` names (a field's, or one its attributes give) is the
/// item itself, by its bare `ident` or `Self`.
fn names_itself(item: &syn::Item, ident: &str) -> bool {
    struct Finder<'a> {
        ident: &'a str,
        found: bool,
    }
    impl syn::visit::Visit<'_> for Finder<'_> {
        fn visit_attribute(&mut self, attribute: &syn::Attribute) {
            for ty in attribute_types(std::slice::from_ref(attribute)) {
                syn::visit::Visit::visit_type(self, &ty);
            }
        }
        fn visit_path(&mut self, path: &syn::Path) {
            self.found |= path.segments.len() == 1 && {
                let name = ident_text(&path.segments[0].ident);
                name == "Self" || name == self.ident
            };
            syn::visit::visit_path(self, path);
        }
    }
    let mut finder = Finder {
        ident,
        found: false,
    };
    syn::visit::Visit::visit_item(&mut finder, item);
    finder.found
}

/// Which views of the documented types [`parse_component_schemas`] builds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Views {
    /// The response view of every type, the request view of each type the
    /// installed input names name.
    Both,
    /// The response views alone.
    Response,
    /// The request views alone.
    Request,
}

/// Every component of the document: the response view of each documented type,
/// and the `{Name}Input` request view of each `requested` one whose view
/// differs. The input names are left installed (`request_view::snapshot`): the
/// request bodies of the paths name them.
///
/// A candidate whose built request view turns out identical to its response
/// view is dropped and the request views are built again, until every remaining
/// input really differs (dropping one can make a referencing type identical).
/// The response views name no input, so they are built once, and where worker
/// threads build them, the inputs are named beside them.
pub(super) fn build_component_schemas(
    metadata: &CollectedMetadata,
    known_schema_names: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
    scoped: &[ScopedRustIdent<'_>],
    requested: &[bool],
    file_cache: &HashMap<String, syn::File>,
) -> syn::Result<BTreeMap<String, vespera_core::schema::Schema>> {
    let struct_file_index = build_struct_file_index(file_cache);
    let parse = |views, beside: &dyn Fn()| {
        parse_component_schemas(
            metadata,
            known_schema_names,
            struct_definitions,
            file_cache,
            &struct_file_index,
            views,
            beside,
        )
    };
    let named = std::cell::OnceCell::new();
    let name_inputs = || {
        named.get_or_init(|| input_names(metadata, known_schema_names, scoped, requested));
    };
    let documented = metadata.structs.iter().filter(|s| s.include_in_openapi);
    let mut views = Views::Both;
    let mut schemas = BTreeMap::new();
    if workers_for(documented.count(), cores()) > 1 {
        schemas = parse(Views::Response, &name_inputs)?;
        views = Views::Request;
    }
    name_inputs();
    let mut names = named.into_inner().unwrap_or_default();
    request_view::install(std::sync::Arc::clone(&names));
    schemas.extend(parse(views, &|| ())?);
    while let Some(reduced) = without_identical_inputs(&names, &schemas) {
        let inputs: HashSet<&String> = names.values().collect();
        schemas.retain(|name, _| !inputs.contains(name));
        // The request-view instances (`Tree_i32.Input`) go with their views.
        let mut instances = generic_instances::take_materialized();
        instances.retain(|name, _| !name.ends_with(".Input"));
        generic_instances::merge_materialized(instances);
        request_view::install(std::sync::Arc::clone(&reduced));
        names = reduced;
        schemas.extend(parse(Views::Request, &|| ())?);
    }
    Ok(schemas)
}

/// Parse struct and enum definitions into `OpenAPI` component schemas (the
/// `views` asked for), with `beside` run while worker threads do that.
///
/// Only includes structs where `include_in_openapi` is true
/// (i.e., from `#[derive(Schema)]`, not from cross-file lookup).
/// Also processes `#[serde(default)]` attributes to extract default values.
///
/// Uses pre-built `file_cache` and `struct_file_index` for O(1) file lookups
/// instead of scanning all route files per struct.
pub(super) fn parse_component_schemas(
    metadata: &CollectedMetadata,
    known_schema_names: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
    file_cache: &HashMap<String, syn::File>,
    struct_file_index: &HashMap<String, &str>,
    views: Views,
    beside: &dyn Fn(),
) -> syn::Result<BTreeMap<String, vespera_core::schema::Schema>> {
    // Parse a definition string and build its schema, applying the
    // default-value pipeline.  `file_ast` is only needed for the
    // `#[serde(default = "fn_name")]` fallback (Priority 2) — the
    // pre-extracted SCHEMA_STORAGE defaults, `#[schema(default)]`
    // attributes, and type defaults apply even without an AST (the
    // collector fast path skips parsing, leaving `file_cache` empty).
    let build_views = |struct_meta: &crate::metadata::StructMetadata,
                       file_ast: Option<&syn::File>|
     -> syn::Result<Option<Vec<(String, vespera_core::schema::Schema)>>> {
        let parsed = parse_definition(struct_meta)?;
        // A renamed type naming its own Rust ident (`children: Vec<Node>`)
        // means itself, not another type of that ident or name (`mod a` /
        // `mod b` both `Node`). Only a definition that does so gets lookups of
        // its own: they are copies.
        let (own_names, own_definitions): (HashSet<&str>, HashMap<&str, &str>);
        let (known_schema_names, struct_definitions) = match struct_meta.rust_ident.as_deref() {
            Some(ident)
                if struct_definitions.get(ident).copied() != Some(&struct_meta.definition)
                    && names_itself(&parsed, ident) =>
            {
                own_names = known_schema_names.iter().copied().chain([ident]).collect();
                own_definitions = struct_definitions
                    .iter()
                    .map(|(key, definition)| (*key, *definition))
                    .chain([(ident, struct_meta.definition.as_str())])
                    .collect();
                (&own_names, &own_definitions)
            }
            _ => (known_schema_names, struct_definitions),
        };
        // The functions a `#[serde(default = "fn")]` names resolve in the
        // struct's own inline module (see `rust_scope::default_scope`).
        let scoped = file_ast
            .and_then(|ast| rust_scope::default_scope(ast, struct_meta.source_identity.as_deref()));
        let own_types = OwnTypes::of(struct_meta);
        // One view of the item: the response view, or (inside
        // `with_request_view`) the request view with deserialize names.
        let build_view = |side: SerdeSide| {
            #[cfg(test)]
            VIEWS_BUILT.with(|built| built.borrow_mut().push((struct_meta.name.clone(), side)));
            let mut schema = match &*parsed {
                syn::Item::Struct(struct_item) => {
                    parse_struct_to_schema(struct_item, known_schema_names, struct_definitions)
                }
                syn::Item::Enum(enum_item) => {
                    parse_enum_to_schema(enum_item, known_schema_names, struct_definitions)
                }
                _ => return None,
            };
            if let syn::Item::Struct(struct_item) = &*parsed {
                process_default_functions_in(
                    struct_item,
                    scoped.as_deref(),
                    &mut schema,
                    &struct_meta.field_defaults,
                    side,
                    &|ty| own_types.default_of(ty),
                );
            }
            Some(schema)
        };
        let mut built = Vec::with_capacity(2);
        if views != Views::Request {
            let Some(schema) = with_own_instances(|| build_view(SerdeSide::Serialize)) else {
                return Ok(None);
            };
            built.push((struct_meta.name.clone(), schema));
        }
        // The `{Name}Input` request view, when it differs.
        if views != Views::Response
            && let Some(input_name) = request_view::input_name(&struct_meta.name)
            && let Some(input) = with_own_instances(|| {
                request_view::with_request_view(|| build_view(SerdeSide::Deserialize))
            })
        {
            built.push((input_name, input));
        }
        Ok(Some(built))
    };
    // One parse of each definition for both views and whatever they open.
    let build_one = |struct_meta: &crate::metadata::StructMetadata,
                     file_ast: Option<&syn::File>| {
        with_item_memo(|| build_views(struct_meta, file_ast))
    };

    // Partition: structs whose file AST is reachable need the
    // (non-`Send`) AST for Priority-2 default extraction and run on
    // this thread; everything else parses + builds on workers
    // returning plain `Schema` data.
    let file_lookup = FileLookup::new(file_cache);
    let mut ast_backed: Vec<(&crate::metadata::StructMetadata, &syn::File)> = Vec::new();
    let mut parallel_jobs: Vec<&crate::metadata::StructMetadata> = Vec::new();
    for struct_meta in metadata.structs.iter().filter(|s| {
        s.include_in_openapi
            && (views != Views::Request || request_view::input_name(&s.name).is_some())
    }) {
        // Use ONLY the struct's own indexed file AST for Priority-2
        // (`#[serde(default = "fn")]`) default extraction.  The former
        // fallback to `metadata.routes.first()`'s AST could resolve a
        // same-named default fn from an UNRELATED route file and emit a
        // wrong OpenAPI default; a struct whose file is not indexed now
        // simply forgoes Priority-2 extraction (other default sources still
        // apply) rather than risking an incorrect value.
        //
        // Only a definition that assigns `default` can name such a function.
        // Any other one reads nothing off the AST, so it builds on a worker
        // even when the collector kept its file's AST (a route file with a
        // handler behind a `#[cfg(..)]` the build cannot count on is read
        // whole, and every struct of it was built on this thread).
        let file_ast = may_name_default_fn(&struct_meta.definition)
            .then(|| struct_default_file(struct_meta, &file_lookup, struct_file_index))
            .flatten();
        match file_ast {
            Some(ast) => ast_backed.push((struct_meta, ast)),
            None => parallel_jobs.push(struct_meta),
        }
    }

    let mut schemas = BTreeMap::new();
    for views in parallel_filter_map(
        &parallel_jobs,
        &|meta: &&crate::metadata::StructMetadata| build_one(meta, None),
        cores(),
        beside,
    )? {
        schemas.extend(views);
    }
    for (struct_meta, ast) in ast_backed {
        if let Some(views) = build_one(struct_meta, Some(ast))? {
            schemas.extend(views);
        }
    }

    Ok(schemas)
}

/// [`reject_internally_tagged_non_object_refs`] over the finished document:
/// every component — generic instances (`Event_String`) are only
/// materialized while the paths are built — and every inline request /
/// response schema of `paths`.
pub(super) fn reject_internally_tagged_in_document(
    schemas: &BTreeMap<String, vespera_core::schema::Schema>,
    paths: &BTreeMap<String, vespera_core::route::PathItem>,
) -> syn::Result<()> {
    reject_internally_tagged_non_object_refs(schemas)?;
    for (path, item) in paths {
        for (method, operation) in item.operations() {
            let request = operation
                .request_body
                .iter()
                .flat_map(|body| body.content.values());
            let responses = operation
                .responses
                .values()
                .filter_map(|response| response.content.as_ref())
                .flat_map(BTreeMap::values);
            for media in request.chain(responses) {
                if let Some(vespera_core::schema::SchemaRef::Inline(schema)) = &media.schema {
                    check_internally_tagged(&format_args!("{method} {path}"), schema, schemas)?;
                }
            }
        }
    }
    Ok(())
}

/// Reject an internally tagged enum newtype variant that wraps a `$ref` to a
/// component known to serialize as a non-object (e.g. `struct UserId(String)`
/// emitting a `string` component).  `#[derive(Schema)]` only sees the variant's
/// type NAME, so this can only be decided once every component is built; a
/// `$ref` to a component not in this spec (external / merged) is left alone.
///
/// Internally tagged newtype variants are the only `oneOf` branches emitted as
/// `allOf: [{tag object}, {$ref}]` under a `discriminator`.
fn reject_internally_tagged_non_object_refs(
    schemas: &BTreeMap<String, vespera_core::schema::Schema>,
) -> syn::Result<()> {
    for (enum_name, schema) in schemas {
        check_internally_tagged(&enum_name, schema, schemas)?;
    }
    Ok(())
}

/// The internally tagged non-object check of one schema named `enum_name`.
fn check_internally_tagged(
    enum_name: &dyn std::fmt::Display,
    schema: &vespera_core::schema::Schema,
    schemas: &BTreeMap<String, vespera_core::schema::Schema>,
) -> syn::Result<()> {
    use vespera_core::schema::{SchemaRef, SchemaType};
    let Some(discriminator) = &schema.discriminator else {
        return Ok(());
    };
    let tag = &discriminator.property_name;
    for branch in schema.one_of.iter().flatten() {
        let SchemaRef::Inline(branch) = branch else {
            continue;
        };
        let Some([SchemaRef::Inline(tag_object), payload]) = branch.all_of.as_deref() else {
            continue;
        };
        let non_object = |schema: &vespera_core::schema::Schema| {
            schema
                .schema_type
                .is_some_and(|ty| !matches!(ty, SchemaType::Object | SchemaType::Null))
        };
        // An inline payload (`Uuid`, `NaiveDate`, ...) is named by its
        // wire type.
        let target = match payload {
            SchemaRef::Ref(reference) => {
                let Some(target) = schema_name_of_ref(&reference.ref_path) else {
                    continue;
                };
                if !schemas.get(target.as_str()).is_some_and(non_object) {
                    continue;
                }
                target
            }
            SchemaRef::Inline(inline) if non_object(inline) => {
                let ty = format!("{:?}", inline.schema_type.unwrap_or(SchemaType::Null));
                inline.format.as_ref().map_or_else(
                    || ty.to_lowercase(),
                    |format| format!("{} ({format})", ty.to_lowercase()),
                )
            }
            SchemaRef::Inline(_) => continue,
        };
        let variant = tag_object
            .properties
            .as_ref()
            .and_then(|properties| properties.get(tag))
            .and_then(|tag_schema| match tag_schema {
                SchemaRef::Inline(tag_schema) => tag_schema.r#enum.as_ref()?.first()?.as_str(),
                SchemaRef::Ref(_) => None,
            })
            .unwrap_or("?");
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            format!(
                "`{enum_name}`: {}",
                crate::parser::schema::internally_tagged_non_object_message(tag, variant, &target)
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Test probe: the views built on this thread, in order.
    pub(super) static VIEWS_BUILT: std::cell::RefCell<Vec<(String, SerdeSide)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

mod refs;
mod request_types;
mod rust_scope;
pub(super) mod shared_idents;

use refs::{path_refs, reach};
pub use request_types::{Words, before_return};
pub(super) use request_types::{handler_parameters, request_types};
pub use shared_idents::{declared_ident, next_path};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_literal_refs;

#[cfg(test)]
mod tests_identical_inputs;

#[cfg(test)]
mod tests_instances;

#[cfg(test)]
mod tests_default_fn;
