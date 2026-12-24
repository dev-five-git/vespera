//! `OpenAPI` document generator
use crate::gather::Gather as _;
use std::collections::{BTreeMap, HashMap, HashSet};

use vespera_core::{
    openapi::{Info, OpenApi, OpenApiVersion, Server, Tag},
    schema::{Components, SecurityRequirement, SecurityScheme},
};

use crate::{
    metadata::CollectedMetadata,
    route_impl::StoredRouteInfo,
    security::{RequirementError, check_requirements, describe_requirement_error},
};

mod component_schemas;
mod defaults;
mod limits;
mod path_keys;
mod paths;
mod route_claims;
#[cfg(test)]
mod tests_accuracy;
#[cfg(test)]
mod tests_parser_views;
#[cfg(test)]
mod tests_request_only;
#[cfg(test)]
mod tests_state;
#[cfg(test)]
mod tests_test_build_twins;
mod workers;

pub use component_schemas::{Words, before_return, declared_ident, next_path};
use component_schemas::{build_file_cache, build_schema_lookups};
pub use defaults::extract_default_value_from_function;
pub use defaults::{
    install_stored_defaults, instance_defaults, process_default_functions_for,
    snapshot_stored_defaults,
};
pub use path_keys::PathKeys;
use paths::build_path_items;
pub use paths::{check_duplicate_routes, find_duplicate_operation_id};
pub use route_claims::{RouteClaims, RouteConflict, path_shape};

/// Which type a name means: `schema!` reads the names of its types as the document does.
pub use component_schemas::shared_idents::SharedIdents;

/// Run `f` with the `$ref` resolution context the component schemas are
/// built with for `metadata` (every schema name, the `#[schema(name = ..)]`
/// Rust-ident aliases and their `module::Ident` keys), so `schema!` resolves
/// a field type exactly like the component it reproduces.
pub fn with_schema_lookups<R>(
    metadata: &CollectedMetadata,
    f: impl FnOnce(&HashSet<&str>, &HashMap<&str, &str>) -> R,
) -> R {
    let scoped = component_schemas::scoped_rust_idents(metadata);
    let (known_schemas, struct_definitions) = build_schema_lookups(metadata, &scoped);
    // Generic instances read their `default = "fn"` values from it.
    let previous = install_stored_defaults(defaults::stored_defaults_of(metadata));
    let result = f(&known_schemas, &struct_definitions);
    install_stored_defaults(previous);
    result
}

/// Clears the thread-local generation state (the `{Name}Input` request views
/// and the stored `default = "fn"` values an `openapi` generation installs)
/// when it is dropped, on success or on an error exit, and reports the types a
/// conversion of the generation stopped at (`limits`).
struct GenerationState;

impl GenerationState {
    /// Starts a generation from a clean slate: a previous expansion on this
    /// thread may have left materialised generic instances and stopped types.
    fn begin() -> Self {
        crate::parser::schema::generic_instances::take_materialized();
        crate::parser::schema::take_stopped();
        Self
    }
}

impl Drop for GenerationState {
    fn drop(&mut self) {
        crate::parser::schema::request_view::install(std::sync::Arc::default());
        install_stored_defaults(std::sync::Arc::default());
        limits::warn_stopped();
    }
}

/// OpenAPI security data parsed from the `vespera!` macro.
#[derive(Default)]
pub struct OpenApiSecurity {
    pub security_schemes: Option<BTreeMap<String, SecurityScheme>>,
    pub security: Option<Vec<SecurityRequirement>>,
    /// Declared top-level tags in declaration order (`(name, description)`).
    pub tag_descriptions: Option<Vec<(String, Option<String>)>>,
}

/// Generate `OpenAPI` document from collected metadata.
///
/// When `file_cache` is provided (from collector), the route files are not
/// parsed again (`build_file_cache`); struct source files are still read for
/// module scoping.
/// When `None`, falls back to reading files from disk (used in tests).
#[cfg(test)]
pub fn generate_openapi_doc_with_metadata(
    title: Option<String>,
    version: Option<String>,
    servers: Option<Vec<Server>>,
    security_config: Option<OpenApiSecurity>,
    metadata: &CollectedMetadata,
    file_cache: Option<HashMap<String, syn::File>>,
    route_storage: &[StoredRouteInfo],
) -> OpenApi {
    try_generate_openapi_doc_with_metadata(
        title,
        version,
        servers,
        security_config,
        metadata,
        file_cache,
        route_storage,
    )
    .expect("vespera: OpenAPI generation failed")
}

/// What the route-cache key covers of the shared type names of `structs`
/// (`component_schemas::shared_idents`). Without `route_files` (`None`), the
/// stored text of the definitions naming one. With them, how the names
/// resolve: each definition as its own file's imports resolve it, and each
/// name as the module of each route file resolves it (a handler signature is
/// resolved there) and as each signature names it, a stored one of `routes` or one
/// the document reads off its file, read through the file cache, so a tracked
/// computation records the files that decide; the imports that rename a documented
/// type, the names an undocumented type goes by too and the `type` aliases
/// (`SharedIdents::of_crate`) are resolved the same way. Empty for a crate in
/// which every use of a type name means the one type documented under it.
pub fn shared_ident_key(
    structs: &[&crate::metadata::StructMetadata],
    route_files: Option<(&[&std::path::Path], &[crate::route_impl::StoredRouteInfo])>,
) -> Vec<String> {
    use component_schemas::shared_idents::{SharedIdents, resolutions_in, stored_resolutions};
    let all = structs.iter().copied();
    let shared = match route_files {
        Some((files, routes)) => SharedIdents::of_crate(all, files.iter().copied(), routes),
        None => SharedIdents::of(all),
    };
    // The usual crate: nothing is shared or renamed, and nothing else is
    // asked (without the files this runs on every expansion, a cache hit
    // included).
    if shared.is_empty() {
        return Vec::new();
    }
    let mut key = shared.key_material(structs.iter().copied(), route_files.is_some());
    let layout = route_files.and_then(|_| crate::schema_macro::crate_layout::crate_layout());
    if let (Some((files, routes)), Some(layout)) = (route_files, layout) {
        let modules: Vec<(&std::path::Path, Vec<String>)> = files
            .iter()
            .map(|file| (*file, layout.module_path_of(file)))
            .into_list();
        key.extend(resolutions_in(&shared, &modules));
        let module_of = |file: &std::path::Path| layout.module_path_of(file);
        key.extend(stored_resolutions(&shared, routes, module_of));
        let unstored = crate::collector::unstored_handlers(files, routes);
        key.extend(stored_resolutions(&shared, &unstored, module_of));
    }
    key
}

/// Fallible OpenAPI document generation used by proc-macro entry points so
/// worker diagnostics become compile errors instead of panics.
pub fn try_generate_openapi_doc_with_metadata(
    title: Option<String>,
    version: Option<String>,
    servers: Option<Vec<Server>>,
    security_config: Option<OpenApiSecurity>,
    metadata: &CollectedMetadata,
    file_cache: Option<HashMap<String, syn::File>>,
    route_storage: &[StoredRouteInfo],
) -> syn::Result<OpenApi> {
    let profiling = crate::env_access::var("VESPERA_PROFILE").is_ok();
    let mut stage_start = std::time::Instant::now();
    let mut stage = |name: &str| {
        if profiling {
            eprintln!(
                "[vespera-profile]     openapi {name}: {:?}",
                stage_start.elapsed()
            );
            stage_start = std::time::Instant::now();
        }
    };

    // Every exit below (an `?` error included) clears the thread-local
    // generation state, so a failed generation never leaves its input names
    // or stored defaults for the next `schema!` / `schema_type!` expansion.
    // Recursive generic instantiations materialise as components while the
    // schemas and paths are built: the generation starts from a clean slate.
    let _state = GenerationState::begin();
    // Generic instances (`Tree_i32`) document the generic component's
    // `#[serde(default = "fn")]` values (installed for this generation only).
    install_stored_defaults(defaults::stored_defaults_of(metadata));
    let file_cache = file_cache.unwrap_or_else(|| build_file_cache(metadata));
    // A type name that is not one documented type's alone is named through the
    // imports of the struct that writes it (`shared_idents`); every later
    // step reads the definitions as resolved. Borrowed in the usual crate.
    let shared =
        component_schemas::shared_idents::SharedIdents::of_metadata(metadata, route_storage);
    let resolved = shared.qualified(metadata)?;
    let metadata = &*resolved;
    let scoped_rust_idents = component_schemas::scoped_rust_idents(metadata);
    let (known_schema_names, struct_definitions) =
        build_schema_lookups(metadata, &scoped_rust_idents);
    // Only a type a request can reach has a `{Name}Input` request view.
    let parameters = component_schemas::handler_parameters(metadata, &file_cache, route_storage);
    let requested = component_schemas::request_types(metadata, &parameters, &shared);
    stage("lookups");
    // The request views are installed for this generation only.
    let mut schemas = component_schemas::build_component_schemas(
        metadata,
        &known_schema_names,
        &struct_definitions,
        &scoped_rust_idents,
        &requested,
        &file_cache,
    )?;
    stage("component schemas");
    let (mut paths, all_tags) = build_path_items(
        metadata,
        &known_schema_names,
        &struct_definitions,
        &file_cache,
        route_storage,
        &shared,
    )?;
    stage("path items");
    // `.Input` is the suffix of the generated request-view instances. A user
    // component of that name is rejected: a `$ref` to it resolves to the bare
    // name (the request view's), so the document would dangle or rename it.
    if let Some(name) = schemas.keys().find(|name| name.ends_with(".Input")) {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            format!(
                "vespera! macro: the schema name `{name}` ends in `.Input`, the suffix of generated request-view instances. Rename it (`#[schema(name = \"..\")]`)."
            ),
        ));
    }
    crate::parser::schema::generic_instances::drain_materialized_into(&mut schemas)?;
    let input_names = crate::parser::schema::request_view::snapshot();
    let generated = component_schemas::generated_request_views(&input_names, &schemas);
    crate::parser::schema::request_view::install(std::sync::Arc::default());
    install_stored_defaults(std::sync::Arc::default());
    component_schemas::prune_unreferenced_inputs(&mut schemas, &paths, &generated);
    component_schemas::collapse_request_only_inputs(
        &mut schemas,
        &mut paths,
        &input_names,
        &generated,
    );
    component_schemas::reject_internally_tagged_in_document(&schemas, &paths)?;
    let security_config = security_config.unwrap_or_default();
    let tags = build_tags(all_tags, security_config.tag_descriptions.as_ref());

    Ok(OpenApi {
        openapi: OpenApiVersion::V3_1_0,
        info: Info {
            title: title.unwrap_or_else(|| "API".to_string()),
            version: version.unwrap_or_else(|| "1.0.0".to_string()),
            ..Default::default()
        },
        // No configured server → omit `servers`: the OpenAPI default is the
        // same origin that serves the document, which is what an embedded
        // `/docs` UI needs. A hard-coded `http://localhost:3000` broke every
        // deployment that did not run on that exact address.
        servers,
        paths,
        webhooks: None,
        components: Some(Components {
            schemas: if schemas.is_empty() {
                None
            } else {
                Some(schemas)
            },
            responses: None,
            parameters: None,
            examples: None,
            request_bodies: None,
            headers: None,
            security_schemes: security_config.security_schemes,
            ..Default::default()
        }),
        security: security_config.security,
        tags,
        external_docs: None,
        ..Default::default()
    })
}

/// Reject `#[route(security = [...])]` / top-level `security = [...]` names
/// that are not declared in `vespera!(security_schemes = [...])`, and scopes an
/// `oauth2` scheme's flows do not declare.
///
/// This is the caller's contract: the caller runs it only when the app declares
/// `security_schemes` at all, so an app that relies on schemes supplied
/// elsewhere (none declared here) is left alone. This function itself checks
/// `schemes` unconditionally, even when it is empty.
/// An undeclared name produces a security requirement that points at nothing,
/// which OpenAPI tooling rejects and which silently disables auth in clients.
///
/// `schemes` must be the FINAL `components.securitySchemes` — i.e. after child
/// apps from `vespera!(merge = [...])` were merged in — so a route referencing
/// a scheme that only a merged child declares is accepted. The caller decides
/// whether validation applies at all (only when the app itself declared
/// `security_schemes`).
pub fn validate_security_references(
    metadata: &CollectedMetadata,
    schemes: &BTreeMap<String, SecurityScheme>,
    security: Option<&[SecurityRequirement]>,
) -> syn::Result<()> {
    let fail = |user: &str, error: &RequirementError| {
        syn::Error::new(
            proc_macro2::Span::call_site(),
            describe_requirement_error(error, user, schemes),
        )
    };
    for route in &metadata.routes {
        let requirements = route.security.as_deref().unwrap_or_default();
        if let Err(error) = check_requirements(requirements, schemes, true) {
            let handler = if route.module_path.is_empty() {
                route.function_name.clone()
            } else {
                format!("{}::{}", route.module_path, route.function_name)
            };
            let user = format!(
                "route `{handler}` (`{} {}`)",
                route.method.to_ascii_uppercase(),
                route.path
            );
            return Err(fail(&user, &error));
        }
    }
    check_requirements(security.unwrap_or_default(), schemes, true)
        .map_err(|error| fail("top-level `security`", &error))
}

/// The operation-level `security` of every operation in `paths`, checked like
/// [`validate_security_references`]: a name absent from `schemes` or a scope
/// its `oauth2` scheme does not declare is an error, named `METHOD path`.
///
/// Run over the final document's paths, so a merged child's own operations
/// (round-40 M5-01) are checked against the merged `securitySchemes`; the
/// app's own routes pass here, having passed the route check first.
pub fn validate_operation_security(
    paths: &BTreeMap<String, vespera_core::route::PathItem>,
    schemes: &BTreeMap<String, SecurityScheme>,
) -> syn::Result<()> {
    for (path, item) in paths {
        for (method, operation) in item.operations() {
            check_requirements(
                operation.security.as_deref().unwrap_or_default(),
                schemes,
                true,
            )
            .map_err(|error| {
                // Spelled only for the error.
                let user = format!("operation `{method} {path}`");
                syn::Error::new(
                    proc_macro2::Span::call_site(),
                    describe_requirement_error(&error, &user, schemes),
                )
            })?;
        }
    }
    Ok(())
}

/// The document's `tags[]`: the declared `tags = [...]` first, in declaration
/// order (OpenAPI tools render tags in array order) and with or without a
/// description, then every other tag a route uses, sorted by name.
fn build_tags(
    mut all_tags: std::collections::BTreeSet<String>,
    declared: Option<&Vec<(String, Option<String>)>>,
) -> Option<Vec<Tag>> {
    let declared = declared.map_or(&[][..], Vec::as_slice);
    for (name, _) in declared {
        all_tags.remove(name);
    }
    let tags: Vec<Tag> = declared
        .iter()
        .map(|(name, description)| (name.clone(), description.clone()))
        .chain(all_tags.into_iter().map(|name| (name, None)))
        .map(|(name, description)| Tag {
            name,
            description,
            external_docs: None,
        })
        .into_list();
    (!tags.is_empty()).then_some(tags)
}

#[cfg(test)]
mod tests {

    use rstest::rstest;
    use vespera_core::schema::{SecurityScheme, SecuritySchemeType};

    use super::*;
    use crate::metadata::{CollectedMetadata, RouteMetadata, StructMetadata};

    #[test]
    fn empty_metadata_uses_openapi_defaults() {
        let metadata = CollectedMetadata::new();

        let doc = generate_openapi_doc_with_metadata(None, None, None, None, &metadata, None, &[]);

        assert_eq!(doc.openapi, OpenApiVersion::V3_1_0);
        assert_eq!(doc.info.title, "API");
        assert_eq!(doc.info.version, "1.0.0");
        assert!(doc.paths.is_empty());
        assert!(doc.components.as_ref().unwrap().schemas.is_none());
        // No configured server → `servers` is omitted (spec default: same origin).
        assert!(doc.servers.is_none());
    }

    #[rstest]
    #[case::defaults(None, None, "API", "1.0.0")]
    #[case::custom_title(Some("My API".to_string()), None, "My API", "1.0.0")]
    #[case::custom_version(None, Some("2.0.0".to_string()), "API", "2.0.0")]
    #[case::custom_both(
        Some("Test API".to_string()),
        Some("3.0.0".to_string()),
        "Test API",
        "3.0.0",
    )]
    fn title_version_cases(
        #[case] title: Option<String>,
        #[case] version: Option<String>,
        #[case] expected_title: &str,
        #[case] expected_version: &str,
    ) {
        let metadata = CollectedMetadata::new();

        let doc =
            generate_openapi_doc_with_metadata(title, version, None, None, &metadata, None, &[]);

        assert_eq!(doc.info.title, expected_title);
        assert_eq!(doc.info.version, expected_version);
    }

    #[test]
    fn explicit_servers_replace_default_server() {
        let metadata = CollectedMetadata::new();
        let servers = vec![
            Server {
                url: "https://api.example.com".to_string(),
                description: Some("Production".to_string()),
                variables: None,
            },
            Server {
                url: "http://localhost:3000".to_string(),
                description: Some("Development".to_string()),
                variables: None,
            },
        ];

        let doc = generate_openapi_doc_with_metadata(
            None,
            None,
            Some(servers),
            None,
            &metadata,
            None,
            &[],
        );

        let doc_servers = doc.servers.expect("servers present");
        assert_eq!(doc_servers.len(), 2);
        assert_eq!(doc_servers[0].url, "https://api.example.com");
        assert_eq!(doc_servers[1].url, "http://localhost:3000");
    }

    /// `"name"` or `"name=scope,scope"` → one single-scheme requirement.
    fn requirement(spec: &str) -> SecurityRequirement {
        let (name, scopes) = spec.split_once('=').unwrap_or((spec, ""));
        let scopes = scopes
            .split(',')
            .filter(|s| !s.is_empty())
            .map(String::from);
        BTreeMap::from([(name.to_string(), scopes.collect())])
    }

    /// Route / top-level security names must exist in `security_schemes`.
    /// Undeclared schemes make every name unknown (the caller skips the check
    /// for apps that declare none; see `security_without_doc_skips_unusable_children`).
    #[rstest::rstest]
    #[case::route_unknown("route_unknown", Some(vec!["bearerAuth", "apiKey"]), None, true, true)]
    #[case::global_unknown("global_unknown", None, Some("oauth"), true, true)]
    #[case::all_known("all_known", Some(vec!["bearerAuth"]), Some("bearerAuth"), true, false)]
    #[case::no_schemes_declared("no_schemes", Some(vec!["anything"]), None, false, true)]
    #[case::route_known_scope("route_known_scope", Some(vec!["oauth2=read:users"]), None, true, false)]
    #[case::route_unknown_scope("route_unknown_scope", Some(vec!["oauth2=read:users,admin"]), None, true, true)]
    #[case::global_unknown_scope("global_unknown_scope", None, Some("oauth2=admin"), true, true)]
    fn security_references_are_validated(
        #[case] name: &str,
        #[case] route_security: Option<Vec<&str>>,
        #[case] global: Option<&str>,
        #[case] declare_schemes: bool,
        #[case] is_error: bool,
    ) {
        let mut metadata = CollectedMetadata::new();
        metadata.routes.push(RouteMetadata {
            method: "get".to_string(),
            path: "/secure".to_string(),
            function_name: "secure_route".to_string(),
            module_path: "routes::secure".to_string(),
            file_path: "virtual/secure.rs".to_string(),
            error_status: None,
            typed_responses: None,
            tags: None,
            security: route_security.map(|names| names.into_iter().map(requirement).collect()),
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            description: None,
        });
        let config = OpenApiSecurity {
            security_schemes: declare_schemes.then(|| {
                BTreeMap::from([
                    (
                        "bearerAuth".to_string(),
                        SecurityScheme {
                            r#type: SecuritySchemeType::Http,
                            description: None,
                            name: None,
                            r#in: None,
                            scheme: Some("bearer".to_string()),
                            bearer_format: None,
                            flows: None,
                            open_id_connect_url: None,
                        },
                    ),
                    (
                        "oauth2".to_string(),
                        serde_json::from_value(serde_json::json!({
                            "type": "oauth2",
                            "flows": { "clientCredentials": {
                                "tokenUrl": "https://auth.example.com/token",
                                "scopes": { "read:users": "Read users" }
                            } }
                        }))
                        .unwrap(),
                    ),
                ])
            }),
            security: global.map(|g| vec![requirement(g)]),
            tag_descriptions: None,
        };
        // Always checked, against the declared schemes or none at all: the
        // "no schemes declared => no check" rule lives in the caller.
        let schemes = config.security_schemes.clone().unwrap_or_default();
        let result = validate_security_references(&metadata, &schemes, config.security.as_deref());
        assert_eq!(result.is_err(), is_error, "{name}");
        if let Err(error) = result {
            insta::assert_snapshot!(format!("unknown_security_scheme_{name}"), error.to_string());
        }
    }

    #[test]
    fn security_schemes_and_route_security_snapshot() {
        let mut metadata = CollectedMetadata::new();
        metadata.routes.push(RouteMetadata {
            method: "get".to_string(),
            path: "/secure".to_string(),
            function_name: "secure_route".to_string(),
            module_path: "routes::secure".to_string(),
            file_path: "virtual/secure.rs".to_string(),
            error_status: None,
            typed_responses: None,
            tags: Some(vec!["secure".to_string()]),
            security: Some(vec![BTreeMap::from([(
                "bearerAuth".to_string(),
                Vec::new(),
            )])]),
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            description: Some("A secured route".to_string()),
        });

        let security_schemes = BTreeMap::from([(
            "bearerAuth".to_string(),
            SecurityScheme {
                r#type: SecuritySchemeType::Http,
                description: Some("JWT bearer token".to_string()),
                name: None,
                r#in: None,
                scheme: Some("bearer".to_string()),
                bearer_format: Some("JWT".to_string()),
                flows: None,
                open_id_connect_url: None,
            },
        )]);
        let global_security = Some(vec![BTreeMap::from([(
            "bearerAuth".to_string(),
            Vec::new(),
        )])]);
        let route_storage = vec![StoredRouteInfo {
            own_test_only: false,
            macro_call: None,
            fn_name: "secure_route".to_string(),
            method: Some("get".to_string()),
            custom_path: Some("/secure".to_string()),
            error_status: None,
            typed_responses: None,
            tags: Some(vec!["secure".to_string()]),
            security: Some(vec![BTreeMap::from([(
                "bearerAuth".to_string(),
                Vec::new(),
            )])]),
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            description: Some("A secured route".to_string()),
            file_path: None,
            fn_sig_str: "async fn secure_route() -> &'static str".to_string(),
            inline_module: None,
        }];

        let doc = generate_openapi_doc_with_metadata(
            Some("Security API".to_string()),
            Some("1.0.0".to_string()),
            None,
            Some(OpenApiSecurity {
                security_schemes: Some(security_schemes),
                security: global_security,
                tag_descriptions: None,
            }),
            &metadata,
            None,
            &route_storage,
        );

        insta::assert_snapshot!(
            "openapi_security_schemes_and_route_security",
            serde_json::to_string_pretty(&doc).unwrap()
        );
    }

    #[test]
    fn multiple_security_schemes_are_serialized_in_sorted_order_snapshot() {
        let metadata = CollectedMetadata::new();
        let security_schemes = BTreeMap::from([
            (
                "zBearer".to_string(),
                SecurityScheme {
                    r#type: SecuritySchemeType::Http,
                    description: None,
                    name: None,
                    r#in: None,
                    scheme: Some("bearer".to_string()),
                    bearer_format: Some("JWT".to_string()),
                    flows: None,
                    open_id_connect_url: None,
                },
            ),
            (
                "apiKey".to_string(),
                SecurityScheme {
                    r#type: SecuritySchemeType::ApiKey,
                    description: Some("API key".to_string()),
                    name: Some("X-API-Key".to_string()),
                    r#in: Some("header".to_string()),
                    scheme: None,
                    bearer_format: None,
                    flows: None,
                    open_id_connect_url: None,
                },
            ),
            (
                "basicAuth".to_string(),
                SecurityScheme {
                    r#type: SecuritySchemeType::Http,
                    description: None,
                    name: None,
                    r#in: None,
                    scheme: Some("basic".to_string()),
                    bearer_format: None,
                    flows: None,
                    open_id_connect_url: None,
                },
            ),
        ]);

        let doc = generate_openapi_doc_with_metadata(
            Some("Security API".to_string()),
            Some("1.0.0".to_string()),
            None,
            Some(OpenApiSecurity {
                security_schemes: Some(security_schemes),
                security: None,
                tag_descriptions: None,
            }),
            &metadata,
            None,
            &[],
        );

        insta::assert_snapshot!(
            "openapi_security_schemes_sorted_order",
            serde_json::to_string_pretty(&doc).unwrap()
        );
    }

    #[test]
    fn route_operation_metadata_snapshot() {
        let mut metadata = CollectedMetadata::new();
        metadata.routes.push(RouteMetadata {
            method: "get".to_string(),
            path: "/users/{id}".to_string(),
            function_name: "get_user".to_string(),
            module_path: "routes::users".to_string(),
            file_path: "virtual/users.rs".to_string(),
            error_status: None,
            typed_responses: None,
            tags: Some(vec!["users".to_string()]),
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: Some("getUser".to_string()),
            summary: Some("Get a user".to_string()),
            request_example: None,
            response_example: None,
            deprecated: true,
            description: None,
        });

        let route_storage = vec![StoredRouteInfo {
            own_test_only: false,
            macro_call: None,
            fn_name: "get_user".to_string(),
            method: Some("get".to_string()),
            custom_path: Some("/users/{id}".to_string()),
            error_status: None,
            typed_responses: None,
            tags: Some(vec!["users".to_string()]),
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: Some("getUser".to_string()),
            summary: Some("Get a user".to_string()),
            request_example: None,
            response_example: None,
            deprecated: true,
            description: None,
            file_path: None,
            fn_sig_str: "async fn get_user() -> &'static str".to_string(),
            inline_module: None,
        }];

        let doc = generate_openapi_doc_with_metadata(
            Some("Operation Metadata API".to_string()),
            Some("1.0.0".to_string()),
            None,
            None,
            &metadata,
            None,
            &route_storage,
        );

        insta::assert_snapshot!(
            "openapi_route_operation_metadata",
            serde_json::to_string_pretty(&doc).unwrap()
        );
    }

    #[test]
    fn typed_route_responses_snapshot() {
        let mut metadata = CollectedMetadata::new();
        metadata.structs.push(StructMetadata::new(
            "NotFoundError".to_string(),
            "pub struct NotFoundError { pub message: String }".to_string(),
        ));
        metadata.routes.push(RouteMetadata {
            method: "get".to_string(),
            path: "/users/{id}".to_string(),
            function_name: "get_user".to_string(),
            module_path: "routes::users".to_string(),
            file_path: "virtual/users.rs".to_string(),
            error_status: Some(vec![404, 500]),
            typed_responses: Some(vec![(404, "NotFoundError".to_string())]),
            tags: Some(vec!["users".to_string()]),
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            description: None,
        });

        let route_storage = vec![StoredRouteInfo {
            own_test_only: false,
            macro_call: None,
            fn_name: "get_user".to_string(),
            method: Some("get".to_string()),
            custom_path: Some("/users/{id}".to_string()),
            error_status: Some(vec![404, 500]),
            typed_responses: Some(vec![(404, "NotFoundError".to_string())]),
            tags: Some(vec!["users".to_string()]),
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            description: None,
            file_path: None,
            fn_sig_str: "async fn get_user() -> &'static str".to_string(),
            inline_module: None,
        }];

        let doc = generate_openapi_doc_with_metadata(
            Some("Typed Responses API".to_string()),
            Some("1.0.0".to_string()),
            None,
            None,
            &metadata,
            None,
            &route_storage,
        );

        insta::assert_snapshot!(
            "openapi_typed_route_responses",
            serde_json::to_string_pretty(&doc).unwrap()
        );
    }

    #[test]
    fn route_headers_and_examples_snapshot() {
        let mut metadata = CollectedMetadata::new();
        metadata.structs.push(StructMetadata::new(
            "User".to_string(),
            "pub struct User { pub name: String }".to_string(),
        ));
        metadata.routes.push(RouteMetadata {
            method: "post".to_string(),
            path: "/users".to_string(),
            function_name: "create_user".to_string(),
            module_path: "routes::users".to_string(),
            file_path: "virtual/users.rs".to_string(),
            error_status: None,
            typed_responses: None,
            tags: Some(vec!["users".to_string()]),
            security: None,
            success_status: None,
            headers: vec![
                crate::metadata::HeaderParam {
                    name: "Authorization".to_string(),
                    required: true,
                    description: Some("Bearer token".to_string()),
                },
                crate::metadata::HeaderParam {
                    name: "X-Trace-Id".to_string(),
                    required: false,
                    description: None,
                },
            ],
            operation_id: None,
            summary: None,
            request_example: Some(serde_json::json!({ "name": "Alice" })),
            response_example: Some(serde_json::json!({ "name": "Alice" })),
            deprecated: false,
            description: None,
        });

        let route_storage = vec![StoredRouteInfo {
            own_test_only: false,
            macro_call: None,
            fn_name: "create_user".to_string(),
            method: Some("post".to_string()),
            custom_path: Some("/users".to_string()),
            error_status: None,
            typed_responses: None,
            tags: Some(vec!["users".to_string()]),
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            description: None,
            file_path: None,
            fn_sig_str: "async fn create_user(vespera::axum::Json(user): vespera::axum::Json<User>) -> vespera::axum::Json<User>".to_string(),
            inline_module: None,
        }];

        let doc = generate_openapi_doc_with_metadata(
            Some("Headers API".to_string()),
            Some("1.0.0".to_string()),
            None,
            None,
            &metadata,
            None,
            &route_storage,
        );

        insta::assert_snapshot!(
            "openapi_route_headers_and_examples",
            serde_json::to_string_pretty(&doc).unwrap()
        );
    }

    #[test]
    fn tag_descriptions_snapshot() {
        let mut metadata = CollectedMetadata::new();
        metadata.routes.push(RouteMetadata {
            method: "get".to_string(),
            path: "/users".to_string(),
            function_name: "list_users".to_string(),
            module_path: "routes::users".to_string(),
            file_path: "virtual/users.rs".to_string(),
            error_status: None,
            typed_responses: None,
            tags: Some(vec!["users".to_string()]),
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            description: None,
        });
        let route_storage = vec![StoredRouteInfo {
            own_test_only: false,
            macro_call: None,
            fn_name: "list_users".to_string(),
            method: Some("get".to_string()),
            custom_path: Some("/users".to_string()),
            error_status: None,
            typed_responses: None,
            tags: Some(vec!["users".to_string()]),
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            description: None,
            file_path: None,
            fn_sig_str: "async fn list_users() -> &'static str".to_string(),
            inline_module: None,
        }];

        let doc = generate_openapi_doc_with_metadata(
            Some("Tags API".to_string()),
            Some("1.0.0".to_string()),
            None,
            Some(OpenApiSecurity {
                security_schemes: None,
                security: None,
                // Declared order is kept (`users` before `admin`), and a
                // description-less declared tag (`audit`) is still listed.
                tag_descriptions: Some(vec![
                    ("users".to_string(), Some("User operations".to_string())),
                    ("admin".to_string(), Some("Admin operations".to_string())),
                    ("audit".to_string(), None),
                ]),
            }),
            &metadata,
            None,
            &route_storage,
        );

        insta::assert_snapshot!(
            "openapi_tag_descriptions",
            serde_json::to_string_pretty(&doc).unwrap()
        );
    }
}
