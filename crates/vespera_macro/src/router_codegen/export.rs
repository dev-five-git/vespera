use crate::gather::Gather as _;
use std::collections::{BTreeMap, HashSet};

use syn::{
    LitStr,
    parse::{Parse, ParseStream},
};

use vespera_core::record::from_text;
use vespera_core::schema::{escape_schema_name, split_schema_ref};

use crate::metadata::CollectedMetadata;

/// Input for `export_app`! macro
pub struct ExportAppInput {
    /// App name (struct name to generate)
    pub name: syn::Ident,
    /// Route directory
    pub dir: Option<LitStr>,
    /// Explicit public base path for every exported route
    pub prefix: Option<LitStr>,
}

impl Parse for ExportAppInput {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let name: syn::Ident = input.parse()?;

        let mut dir = None;
        let mut prefix = None;

        // Parse optional comma and arguments
        while input.peek(syn::Token![,]) {
            input.parse::<syn::Token![,]>()?;

            if input.is_empty() {
                break;
            }

            let ident: syn::Ident = input.parse()?;
            let ident_str = ident.to_string();

            match ident_str.as_str() {
                "dir" => {
                    // Reject a repeated `dir` with a spanned error instead of
                    // silently letting the later value overwrite the earlier
                    // one — matches the `vespera!` arg parser's duplicate guard.
                    if dir.is_some() {
                        return Err(syn::Error::new(
                            ident.span(),
                            "duplicate field `dir` in export_app! macro",
                        ));
                    }
                    input.parse::<syn::Token![=]>()?;
                    dir = Some(input.parse()?);
                }
                "prefix" => {
                    if prefix.is_some() {
                        return Err(syn::Error::new(
                            ident.span(),
                            "duplicate field `prefix` in export_app! macro",
                        ));
                    }
                    input.parse::<syn::Token![=]>()?;
                    let literal: LitStr = input.parse()?;
                    prefix = Some(normalize_prefix(&literal)?);
                }
                _ => {
                    return Err(syn::Error::new(
                        ident.span(),
                        format!("unknown field: `{ident_str}`. Expected `dir` or `prefix`"),
                    ));
                }
            }
        }

        Ok(Self { name, dir, prefix })
    }
}

/// Normalize an explicit export prefix while retaining the literal's span for
/// compile-time diagnostics. Empty and root-only prefixes mean "no prefix".
fn normalize_prefix(prefix: &LitStr) -> syn::Result<LitStr> {
    let raw = prefix.value();
    if raw.chars().any(char::is_whitespace) || raw.contains(['?', '#']) {
        return Err(syn::Error::new(
            prefix.span(),
            "export_app! macro: `prefix` must be a URL path without whitespace, a query, or a fragment",
        ));
    }

    let with_leading_slash = if raw.is_empty() || raw.starts_with('/') {
        raw
    } else {
        format!("/{raw}")
    };
    // Checked before the trailing slashes go: `//` and `/api//` are empty
    // segments, not a prefix that merely ends in a slash.
    if with_leading_slash.contains("//") {
        return Err(syn::Error::new(
            prefix.span(),
            "export_app! macro: `prefix` must not contain empty path segments (`//`)",
        ));
    }
    let normalized = with_leading_slash.trim_end_matches('/');
    // `.` / `..` (also percent-encoded) and `\` are resolved by clients, so the
    // routes would be requested under another path than the one registered.
    if super::path_segments::resolved_by_clients(normalized) {
        return Err(syn::Error::new(
            prefix.span(),
            "export_app! macro: `prefix` must not contain `.` or `..` path segments (also percent-encoded) or a backslash (clients resolve them)",
        ));
    }
    // axum 0.8 (matchit) reads a parameter only from `{name}` / `{*name}`; a
    // segment that starts with `:` or `*` is refused by axum's v0.7 checks
    // (the same rule `validate_doc_urls` applies to the doc URLs), so the
    // characters are literal anywhere else in the prefix.
    if normalized.contains(['{', '}'])
        || normalized
            .split('/')
            .any(|segment| segment.starts_with([':', '*']))
    {
        return Err(syn::Error::new(
            prefix.span(),
            "export_app! macro: `prefix` must be a static path: a segment starting with `:` or `*`, and `{` and `}`, are axum route-parameter syntax",
        ));
    }
    if !super::path_segments::is_ascii_path(normalized) {
        return Err(syn::Error::new(
            prefix.span(),
            "export_app! macro: `prefix` must be ASCII URL path characters (percent-encode any other byte)",
        ));
    }
    if !normalized.is_empty() && schema_namespace_from_prefix(normalized).is_empty() {
        return Err(syn::Error::new(
            prefix.span(),
            "export_app! macro: `prefix` must contain at least one ASCII alphanumeric character (it names the app's components)",
        ));
    }

    Ok(LitStr::new(normalized, prefix.span()))
}

/// Derive a deterministic PascalCase component namespace from a normalized
/// route prefix. A conventional leading `/api` segment is omitted when more
/// specific segments follow (`/api/media-library` -> `MediaLibrary`) and
/// name something (`/api/_` keeps `Api`).  Only ASCII alphanumerics are
/// kept: an OpenAPI component key must match `^[a-zA-Z0-9.\-_]+$`.
pub fn schema_namespace_from_prefix(prefix: &str) -> String {
    let segments: Vec<&str> = prefix
        .trim_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .into_list();
    let start = usize::from(segments.len() > 1 && segments[0].eq_ignore_ascii_case("api"));
    let namespace = pascal_namespace(&segments[start..]);
    if namespace.is_empty() {
        pascal_namespace(&segments)
    } else {
        namespace
    }
}

/// The PascalCase words of `segments` (ASCII alphanumeric runs).
fn pascal_namespace(segments: &[&str]) -> String {
    let mut namespace = String::new();
    for word in segments
        .iter()
        .flat_map(|segment| segment.split(|ch: char| !ch.is_ascii_alphanumeric()))
    {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            namespace.push(first.to_ascii_uppercase());
            namespace.extend(chars);
        }
    }
    namespace
}

// Apply the normalized prefix to collected route metadata exactly once.
// Both router generation and OpenAPI generation consume this same metadata.
pub fn apply_export_prefix(metadata: &mut CollectedMetadata, prefix: &str) {
    if prefix.is_empty() {
        return;
    }

    let prefixed = |path: &str| {
        if path == "/" {
            prefix.to_owned()
        } else {
            format!("{prefix}{path}")
        }
    };
    for route in &mut metadata.routes {
        route.path = prefixed(&route.path);
    }
    // `#[cfg]`-gated routes are mounted by the same router.
    for route in &mut metadata.cfg_routes {
        route.path = prefixed(&route.path);
    }
    // Production twins of test-only routes are documented under the same prefix
    // (R46-MR4-M1): `documented_view` appends them to the documented routes.
    for route in &mut metadata.documented_twins {
        route.path = prefixed(&route.path);
    }
}

/// Namespace generated component names and their references for one exported
/// app. Author-declared `#[schema(name = "...")]` names remain global.
pub fn namespace_export_schemas(
    openapi: &mut vespera_core::OpenApi,
    metadata: &CollectedMetadata,
    namespace: &str,
) -> syn::Result<()> {
    if namespace.is_empty() {
        return Ok(());
    }

    let explicit_names: HashSet<&str> = metadata
        .structs
        .iter()
        .filter(|schema| schema.explicit_schema_name)
        .map(|schema| schema.name.as_str())
        .collect();
    // Round-trip through JSON text rather than `to_value`/`from_value`: the text
    // writer and reader are those of the spec.
    let mut value = crate::vespera_impl::json::to_string(openapi)
        .and_then(|text| from_text::<serde_json::Value>(&text).map_err(|error| error.to_string()))
        .map_err(|error| {
            syn::Error::new(
                proc_macro2::Span::call_site(),
                format!("export_app! macro: failed to namespace OpenAPI schemas: {error}"),
            )
        })?;
    let Some(schemas) = value
        .pointer_mut("/components/schemas")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Ok(());
    };

    let mut renames = BTreeMap::new();
    for name in schemas
        .keys()
        .filter(|name| !explicit_names.contains(name.as_str()))
    {
        renames.insert(name.clone(), format!("{namespace}{name}"));
    }
    for (old_name, new_name) in &renames {
        if schemas.contains_key(new_name) && !renames.contains_key(new_name) && old_name != new_name
        {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                format!(
                    "export_app! macro: schema namespace `{namespace}` maps `{old_name}` to existing component `{new_name}`"
                ),
            ));
        }
    }
    // Remove every renamed entry before inserting any: a chained rename
    // (`User` -> `V1User` while a real `V1User` -> `V1V1User`) must not let
    // one insert clobber a component that is renamed later.
    let moved: Vec<(&String, serde_json::Value)> = renames
        .iter()
        .filter_map(|(old_name, new_name)| {
            schemas.remove(old_name).map(|schema| (new_name, schema))
        })
        .into_list();
    for (new_name, schema) in moved {
        schemas.insert(new_name.clone(), schema);
    }
    rewrite_document_refs(&mut value, &renames);
    *openapi = crate::vespera_impl::json::to_string(&value)
        .and_then(|text| from_text(&text).map_err(|error| error.to_string()))
        .map_err(|error| {
            syn::Error::new(
                proc_macro2::Span::call_site(),
                format!("export_app! macro: failed to rebuild namespaced OpenAPI spec: {error}"),
            )
        })?;
    Ok(())
}

/// Keys whose values are data (example payloads, defaults, enum members), not
/// schemas: a `$ref`-shaped value under them is documented content.
const DATA_KEYS: [&str; 5] = ["example", "examples", "default", "enum", "const"];

/// Keys whose object maps names (property names, component names, status
/// codes, paths) to schemas or objects: its own keys are never data keywords,
/// so a property named `example` or a `default` response is still walked.
const NAME_MAP_KEYS: [&str; 16] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
    "schemas",
    "responses",
    "paths",
    // The other component maps: a component named `default` / `example` /
    // `enum` is a name, not data.
    "parameters",
    "requestBodies",
    "headers",
    "callbacks",
    "links",
    "pathItems",
    // The root `webhooks` map (OpenAPI 3.1) is keyed by webhook name, so a
    // webhook named `default` / `example` is a name, not data.
    "webhooks",
    "encoding",
];

/// Point every `#/components/schemas/{old}` `$ref` in a schema position inside
/// `value` at `renames[old]`. `value` is a component map or a `paths` object
/// (its keys are names, not keywords); a whole OpenAPI document goes through
/// [`rewrite_document_refs`], since its root is a keyword object (`webhooks`
/// would otherwise lose its names). Example / default / enum data is left as
/// written.
pub fn rewrite_schema_refs(value: &mut serde_json::Value, renames: &BTreeMap<String, String>) {
    rewrite_refs(value, renames, true);
}

/// [`rewrite_schema_refs`] for a whole OpenAPI document. Its root is an
/// object of keywords, so `webhooks` (a name map, see [`NAME_MAP_KEYS`]) is
/// reached as a name map here; a bare component map passed to
/// [`rewrite_schema_refs`] has names as its own keys instead.
fn rewrite_document_refs(document: &mut serde_json::Value, renames: &BTreeMap<String, String>) {
    rewrite_refs(document, renames, false);
}

/// [`rewrite_schema_refs`]; `names` as for [`walk_schemas`].
fn rewrite_refs(value: &mut serde_json::Value, renames: &BTreeMap<String, String>, names: bool) {
    walk_schemas(value, names, &mut |object| {
        // RFC 6901: the fragment is percent-decoded before it is split into
        // tokens, so `Pet%2Fx` names `Pet` with the suffix `%2Fx`; the
        // suffix is kept as written.
        if let Some(serde_json::Value::String(reference)) = object.get_mut("$ref")
            && let Some((name, suffix)) = split_schema_ref(reference)
            && let Some(new_name) = renames.get(&name)
        {
            *reference = format!(
                "#/components/schemas/{}{suffix}",
                escape_schema_name(new_name)
            );
        }
    });
}

/// A JSON object of a schema or a document.
type Object = serde_json::Map<String, serde_json::Value>;

/// Calls `visit` with every object of keywords inside `value` (a schema, or
/// another object of a document), a parent before its children. `names` says
/// `value` is a name map (its keys are names, not keywords): a bare component
/// map is one at its root. Otherwise `value` is walked as a schema or document
/// object, and only the NAME_MAP_KEYS values of such an object are name maps (a
/// document's root-level `paths` and `webhooks` included).
pub fn walk_schemas(
    value: &mut serde_json::Value,
    names: bool,
    visit: &mut dyn FnMut(&mut Object),
) {
    match value {
        serde_json::Value::Object(object) => {
            if !names {
                visit(object);
            }
            for (key, child) in object.iter_mut() {
                if !names && DATA_KEYS.contains(&key.as_str()) {
                    continue;
                }
                let child_names = !names && NAME_MAP_KEYS.contains(&key.as_str());
                walk_schemas(child, child_names, visit);
            }
        }
        serde_json::Value::Array(values) => {
            for child in values {
                walk_schemas(child, false, visit);
            }
        }
        _ => {}
    }
}
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_encoding;
