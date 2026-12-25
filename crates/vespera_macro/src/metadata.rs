//! Metadata collection and storage for routes and schemas

use crate::gather::Gather as _;
use std::collections::{BTreeMap, HashMap};

/// Header parameter declared at the route site via `headers = [...]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderParam {
    pub name: String,
    pub required: bool,
    pub description: Option<String>,
}

vespera_core::record!(HeaderParam {
    name: "name" required,
    required: "required" always,
    description: "description" some,
});

/// Route metadata
#[derive(Debug, Clone)]
pub struct RouteMetadata {
    /// HTTP method
    pub method: String,
    /// Route path
    pub path: String,
    /// Function name
    pub function_name: String,
    /// Module path
    pub module_path: String,
    /// File path
    pub file_path: String,

    /// Declared success status (200-299) from the `status` attribute; `Some(200)` and `None`
    /// both produce the 200 response key.
    pub success_status: Option<u16>,
    /// Additional error status codes from `error_status` attribute
    pub error_status: Option<Vec<u16>>,
    /// Typed error responses from `responses` attribute.
    pub typed_responses: Option<Vec<(u16, String)>>,
    /// Tags for `OpenAPI` grouping
    pub tags: Option<Vec<String>>,
    /// Per-route OpenAPI security requirements.
    pub security: Option<Vec<vespera_core::schema::SecurityRequirement>>,
    /// Header parameters declared by custom extractors at the route site.
    pub headers: Vec<HeaderParam>,
    /// Explicit OpenAPI operationId override.
    pub operation_id: Option<String>,
    /// OpenAPI operation summary.
    pub summary: Option<String>,
    /// Operation-level request example JSON/string.
    pub request_example: Option<serde_json::Value>,
    /// Operation-level response example JSON/string.
    pub response_example: Option<serde_json::Value>,
    /// Whether the OpenAPI operation is deprecated.
    pub deprecated: bool,
    /// The `mcp` flag: the route is an MCP tool too. The name it gives the tool,
    /// empty when the tool is named after the operationId.
    pub mcp: Option<String>,
    /// Description for `OpenAPI` (from route attribute or doc comment)
    pub description: Option<String>,
}

vespera_core::record!(RouteMetadata {
    method: "method" required,
    path: "path" required,
    function_name: "function_name" required,
    module_path: "module_path" required,
    file_path: "file_path" required,
    success_status: "success_status" some,
    error_status: "error_status" some,
    typed_responses: "typed_responses" some,
    tags: "tags" some,
    security: "security" some,
    headers: "headers" filled,
    operation_id: "operation_id" some,
    summary: "summary" some,
    request_example: "request_example" some,
    response_example: "response_example" some,
    deprecated: "deprecated" always,
    mcp: "mcp" some,
    description: "description" some,
});

/// Struct metadata
#[derive(Debug, Clone)]
pub struct StructMetadata {
    /// Struct name
    pub name: String,
    /// Struct definition (as string for serialization)
    pub definition: String,
    /// Whether to include in `OpenAPI` spec (components/schemas)
    /// - true: from #[derive(Schema)] - appears in openapi.json (DEFAULT)
    /// - false: from cross-file lookup - only for `schema_type`! source, NOT in openapi.json
    pub include_in_openapi: bool,
    /// Whether the public component name came from `#[schema(name = "...")]`.
    /// Explicit names are global and opt out of export prefix namespacing.
    pub explicit_schema_name: bool,
    /// Pre-extracted default values for fields with `#[serde(default = "fn_name")]`.
    /// Key: Rust field name, Value: extracted default value.
    /// Populated by `#[derive(Schema)]` to avoid AST re-parsing in `vespera!()`.
    pub field_defaults: BTreeMap<String, serde_json::Value>,
    /// Stable source identity for proc-macro-server re-expansions.
    ///
    /// This is not part of the OpenAPI output. It lets `#[derive(Schema)]`
    /// replace metadata for the same source item after an IDE edit while still
    /// rejecting two distinct items that claim the same OpenAPI schema name
    /// with different definitions. Two distinct items with an IDENTICAL
    /// definition text are one component on purpose (see
    /// `schema_impl::variants`); the text is compared, not the types it names,
    /// so identical text whose field types resolve differently in their own
    /// modules is not detected.
    pub source_identity: Option<String>,
    /// The Rust identifier of the type when it differs from [`Self::name`]
    /// (`#[schema(name = "X")] struct Foo` → `Some("Foo")`). Uses of `Foo` in
    /// handler signatures and fields resolve through it to `$ref: X`.
    pub rust_ident: Option<String>,
    /// Where a `macro_rules!` has the name of the type, when it writes that itself
    /// (`crate_layout::name_in_macro`): two types of one name it writes in two modules
    /// have it in common.
    pub name_in_macro: Option<String>,
    /// The hidden `__vespera_garde_*` functions `#[derive(Schema)]` wrote for
    /// the struct's field-level `custom(..)` garde rules
    /// (`schema_macro::garde_paths::rule_fns`): `schema_type!` names them
    /// instead of copying the rules. Empty for an entry no derive wrote.
    pub rule_fns: Vec<String>,
}

vespera_core::record!(StructMetadata {
    name: "name" required,
    definition: "definition" required,
    include_in_openapi: "include_in_openapi" always,
    explicit_schema_name: "explicit_schema_name" set,
    field_defaults: "field_defaults" filled,
    source_identity: "source_identity" some,
    rust_ident: "rust_ident" some,
    rule_fns: "rule_fns" filled,
} starts { include_in_openapi: true, } plus { name_in_macro: None, });

impl Default for StructMetadata {
    fn default() -> Self {
        Self {
            name: String::new(),
            definition: String::new(),
            include_in_openapi: true,
            explicit_schema_name: false,
            field_defaults: BTreeMap::new(),
            source_identity: None,
            rust_ident: None,
            name_in_macro: None,
            rule_fns: Vec::new(),
        }
    }
}

impl StructMetadata {
    /// Create a new `StructMetadata` with `include_in_openapi` defaulting to true
    pub const fn new(name: String, definition: String) -> Self {
        Self {
            name,
            definition,
            include_in_openapi: true,
            explicit_schema_name: false,
            field_defaults: BTreeMap::new(),
            source_identity: None,
            rust_ident: None,
            name_in_macro: None,
            rule_fns: Vec::new(),
        }
    }

    /// Create a new `StructMetadata` for model types (not included in `OpenAPI`)
    pub const fn new_model(name: String, definition: String) -> Self {
        Self {
            name,
            definition,
            include_in_openapi: false,
            explicit_schema_name: false,
            field_defaults: BTreeMap::new(),
            source_identity: None,
            rust_ident: None,
            name_in_macro: None,
            rule_fns: Vec::new(),
        }
    }

    /// Attach the source identity used for same-item replacement in global storage.
    #[must_use]
    pub fn with_source_identity(mut self, source_identity: String) -> Self {
        self.source_identity = Some(source_identity);
        self
    }
}

/// A route handler the collector found only on disk, behind `#[cfg(..)]`.
///
/// `#[route]` records every handler it expands, so a handler missing from
/// `ROUTE_STORAGE` whose module declaration chain (or the handler itself) is
/// `#[cfg(..)]`-gated is either compiled out or was simply not expanded yet
/// when `vespera!` ran (expansion order). The macro cannot evaluate the
/// predicates, so the router mounts the handler under the same `#[cfg(..)]`
/// and the compiler decides; the OpenAPI document leaves it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CfgRoute {
    /// `#[cfg(..)]` predicates (token text) that must all hold
    pub cfg: Vec<String>,
    /// HTTP method
    pub method: String,
    /// Route path
    pub path: String,
    /// Module path
    pub module_path: String,
    /// Function name
    pub function_name: String,
    /// File path (diagnostics)
    pub file_path: String,
    /// Whether the handler carries Rust's `#[deprecated]` (its reference
    /// in the router allows the lint)
    pub deprecated: bool,
}

vespera_core::record!(CfgRoute {
    cfg: "cfg" required,
    method: "method" required,
    path: "path" required,
    module_path: "module_path" required,
    function_name: "function_name" required,
    file_path: "file_path" required,
    deprecated: "deprecated" always,
});

/// Cron job metadata
#[derive(Debug, Clone)]
pub struct CronMetadata {
    /// Cron expression (e.g., "0 */5 * * * *")
    pub expression: String,
    /// Function name
    pub function_name: String,
    /// Module path (e.g., "cron::cleanup")
    pub module_path: String,
    /// File path
    pub file_path: String,
    /// Optional `tz = "..."` / `overlap = "..."` attribute arguments
    pub options: CronOptions,
    /// `#[cfg(..)]` predicates (token text, all must hold) that gate the
    /// registration: the job of a `cfg_attr(p, cron(..))` the scan cannot
    /// decide. Empty for every other job.
    pub cfg: Vec<String>,
}

vespera_core::record!(CronMetadata {
    expression: "expression" required,
    function_name: "function_name" required,
    module_path: "module_path" required,
    file_path: "file_path" required,
    options: "options" always,
    cfg: "cfg" always,
});

/// Optional `#[cron("...", tz = "...", overlap = "...")]` arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CronOptions {
    /// IANA time zone the expression is evaluated in (`None` = UTC)
    pub timezone: Option<String>,
    /// `overlap = "skip"`: a tick is skipped while the previous run is still going
    pub skip_overlap: bool,
}

vespera_core::record!(CronOptions {
    timezone: "timezone" always,
    skip_overlap: "skip_overlap" required,
});

/// Collected metadata
#[derive(Debug, Clone)]
pub struct CollectedMetadata {
    /// Routes
    pub routes: Vec<RouteMetadata>,
    /// Structs
    pub structs: Vec<StructMetadata>,
    /// Cron jobs
    pub crons: Vec<CronMetadata>,
    /// `#[cfg(..)]`-gated routes mounted conditionally, never documented
    pub cfg_routes: Vec<CfgRoute>,
    /// Entries of `routes` behind a test-only `#[cfg(..)]`: mounted, never
    /// documented (see `collector::test_scope`)
    pub test_only_routes: Vec<TestOnlyRoute>,
    /// Documented routes that `routes` does not hold: production twins of stored
    /// test-only routes (same fn name, any method or signature;
    /// `#[cfg(not(test))]` beside `#[cfg(test)]`), documented in place of the
    /// test-only entry (see `collector::test_scope::documented_view`) and never
    /// mounted, because a test build compiled their fn out; and the
    /// `#[cfg(not(test))]`-only routes read off a file's text (`collector::walked`),
    /// which a build that compiles them in mounts through `cfg_routes`.
    pub documented_twins: Vec<RouteMetadata>,
    /// The MCP tools of the flagged routes as JSON text (`crate::mcp::table`),
    /// which the router embeds; empty without any.
    pub mcp_tools: String,
}

vespera_core::record!(CollectedMetadata {
    routes: "routes" required,
    structs: "structs" required,
    crons: "crons" always,
    cfg_routes: "cfg_routes" always,
    test_only_routes: "test_only_routes" filled,
    documented_twins: "documented_twins" filled,
    mcp_tools: "mcp_tools" filled,
});

/// A compiled route (in `CollectedMetadata::routes`) that only exists in
/// `cfg(test)` builds; identified like `ROUTE_STORAGE` entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestOnlyRoute {
    /// `RouteMetadata::file_path` of the route
    pub file_path: String,
    /// `RouteMetadata::function_name` of the route
    pub function_name: String,
    /// HTTP method of the route, lowercase. Tells a test-only twin apart from
    /// a production route of the same name in the same build. Empty for
    /// entries recorded without it: those match by name alone.
    pub method: String,
}

vespera_core::record!(TestOnlyRoute {
    file_path: "file_path" required,
    function_name: "function_name" required,
    method: "method" filled,
});

impl TestOnlyRoute {
    /// Whether it is `route`. A test-only twin of another method
    /// (`#[cfg(test)] #[route(get)] fn list` beside a production
    /// `#[route(post)] fn list`) is not.
    pub fn is(&self, route: &RouteMetadata) -> bool {
        self.file_path == route.file_path
            && self.function_name == route.function_name
            && (self.method.is_empty() || self.method.eq_ignore_ascii_case(&route.method))
    }
}

impl CollectedMetadata {
    pub const fn new() -> Self {
        Self {
            routes: Vec::new(),
            structs: Vec::new(),
            crons: Vec::new(),
            cfg_routes: Vec::new(),
            test_only_routes: Vec::new(),
            documented_twins: Vec::new(),
            mcp_tools: String::new(),
        }
    }

    /// What a cache hit reads of this: the routes the router mounts and the MCP
    /// tools. The types, and of each route what the document alone shows, are
    /// left out.
    pub fn mounted(&self) -> Self {
        let mounted = |route: &RouteMetadata| RouteMetadata {
            method: route.method.clone(),
            path: route.path.clone(),
            function_name: route.function_name.clone(),
            module_path: route.module_path.clone(),
            file_path: route.file_path.clone(),
            deprecated: route.deprecated,
            success_status: None,
            error_status: None,
            typed_responses: None,
            tags: None,
            security: None,
            headers: Vec::new(),
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            mcp: None,
            description: None,
        };
        Self {
            routes: self.routes.iter().map(mounted).into_list(),
            cfg_routes: self.cfg_routes.clone(),
            mcp_tools: self.mcp_tools.clone(),
            ..Self::new()
        }
    }

    /// Check for duplicate schema names among `include_in_openapi` structs.
    /// Returns `Err` with a descriptive message if duplicates are found.
    pub fn check_duplicate_schema_names(&self) -> Result<(), String> {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, s) in self.structs.iter().enumerate() {
            if !s.include_in_openapi {
                continue;
            }
            if let Some(&prev_idx) = seen.get(s.name.as_str()) {
                // Only report if definitions actually differ (identical re-registration is OK)
                if self.structs[prev_idx].definition != s.definition {
                    let origins = match (
                        self.structs[prev_idx].source_identity.as_deref(),
                        s.source_identity.as_deref(),
                    ) {
                        (Some(first), Some(second)) => {
                            format!(" Conflicting definitions came from {first} and {second}.")
                        }
                        _ => String::new(),
                    };
                    return Err(format!(
                        "Duplicate OpenAPI schema name '{}'. Two different structs produce the same schema name, which would corrupt the OpenAPI spec.{origins} Rename one of them or use #[schema(name = \"...\")].",
                        s.name,
                    ));
                }
            } else {
                seen.insert(&s.name, i);
            }
        }
        Ok(())
    }
}

// The tests build these with `json!` and compare them as JSON trees.
#[cfg(test)]
vespera_core::record_serde!(CfgRoute CollectedMetadata RouteMetadata StructMetadata);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_struct_metadata_new() {
        let meta = StructMetadata::new("User".to_string(), "struct User {}".to_string());
        assert_eq!(meta.name, "User");
        assert_eq!(meta.definition, "struct User {}");
        assert!(meta.include_in_openapi); // Should default to true
    }

    #[test]
    fn test_struct_metadata_new_model() {
        let meta = StructMetadata::new_model("Model".to_string(), "struct Model {}".to_string());
        assert_eq!(meta.name, "Model");
        assert_eq!(meta.definition, "struct Model {}");
        assert!(!meta.include_in_openapi); // Should be false for models
    }

    #[test]
    fn test_struct_metadata_default() {
        let meta = StructMetadata::default();
        assert_eq!(meta.name, "");
        assert_eq!(meta.definition, "");
        assert!(meta.include_in_openapi); // Default to true
    }

    #[test]
    fn test_struct_metadata_serde_with_include_in_openapi() {
        let json = r#"{"name":"User","definition":"struct User {}","include_in_openapi":false}"#;
        let meta: StructMetadata = serde_json::from_str(json).unwrap();
        assert_eq!(meta.name, "User");
        assert!(!meta.include_in_openapi);
    }

    #[test]
    fn test_struct_metadata_serde_without_include_in_openapi() {
        let json = r#"{"name":"User","definition":"struct User {}"}"#;
        let meta: StructMetadata = serde_json::from_str(json).unwrap();
        assert_eq!(meta.name, "User");
        assert!(meta.include_in_openapi); // a field that is left out is `true`
    }

    #[test]
    fn test_struct_metadata_roundtrip() {
        let original =
            StructMetadata::new("Test".to_string(), "struct Test { x: i32 }".to_string());
        let json = serde_json::to_string(&original).unwrap();
        let restored: StructMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(original.name, restored.name);
        assert_eq!(original.definition, restored.definition);
        assert_eq!(original.include_in_openapi, restored.include_in_openapi);
        assert!(restored.field_defaults.is_empty());
    }

    #[test]
    fn test_collected_metadata_new() {
        let meta = CollectedMetadata::new();
        assert!(meta.routes.is_empty());
        assert!(meta.structs.is_empty());
    }

    /// A cache hit keeps what the router is generated from, and nothing the
    /// document alone shows.
    #[test]
    fn mounted_keeps_what_the_router_reads() {
        let route = |deprecated| {
            let mut route: RouteMetadata = serde_json::from_value(serde_json::json!({
                "method": "get", "path": "/users", "function_name": "list",
                "module_path": "routes::users", "file_path": "src/routes/users.rs",
                "tags": ["people"], "description": "Lists.", "operation_id": "all",
            }))
            .unwrap();
            route.deprecated = deprecated;
            route
        };
        let meta = CollectedMetadata {
            routes: vec![route(false), route(true)],
            structs: vec![StructMetadata::new("User".into(), "struct User {}".into())],
            cfg_routes: vec![CfgRoute {
                cfg: vec!["windows".into()],
                method: "get".into(),
                path: "/windows".into(),
                function_name: "windows".into(),
                module_path: "routes".into(),
                file_path: "src/routes/mod.rs".into(),
                deprecated: true,
            }],
            documented_twins: vec![route(false)],
            ..CollectedMetadata::new()
        };
        let mounted = serde_json::to_value(meta.mounted()).unwrap();
        let plain = |deprecated: bool| {
            let mut route = serde_json::to_value(route(deprecated)).unwrap();
            for field in ["tags", "description", "operation_id"] {
                route[field] = serde_json::Value::Null;
            }
            route
        };
        let kept = &mounted["routes"];
        for (index, deprecated) in [false, true].into_iter().enumerate() {
            for (field, value) in plain(deprecated).as_object().unwrap() {
                assert_eq!(&kept[index][field], value, "{field}");
            }
        }
        assert_eq!(
            mounted["cfg_routes"],
            serde_json::to_value(&meta.cfg_routes).unwrap()
        );
        assert_eq!(mounted["structs"], serde_json::json!([]));
        assert!(mounted.get("documented_twins").is_none(), "{mounted}");
    }

    #[test]
    fn test_check_duplicate_schema_names_no_duplicates() {
        let mut meta = CollectedMetadata::new();
        meta.structs
            .push(StructMetadata::new("User".into(), "struct User {}".into()));
        meta.structs
            .push(StructMetadata::new("Post".into(), "struct Post {}".into()));
        assert!(meta.check_duplicate_schema_names().is_ok());
    }

    #[test]
    fn test_check_duplicate_schema_names_different_definitions() {
        let mut meta = CollectedMetadata::new();
        meta.structs.push(StructMetadata::new(
            "User".into(),
            "struct User { id: i32 }".into(),
        ));
        meta.structs.push(StructMetadata::new(
            "User".into(),
            "struct User { name: String }".into(),
        ));
        let err = meta.check_duplicate_schema_names().unwrap_err();
        assert!(
            err.contains("Duplicate OpenAPI schema name 'User'"),
            "got: {err}"
        );
    }

    #[test]
    fn test_check_duplicate_schema_names_identical_definition_ok() {
        let mut meta = CollectedMetadata::new();
        let def = "struct User { id: i32 }".to_string();
        meta.structs
            .push(StructMetadata::new("User".into(), def.clone()));
        meta.structs.push(StructMetadata::new("User".into(), def));
        assert!(meta.check_duplicate_schema_names().is_ok());
    }

    #[test]
    fn test_check_duplicate_schema_names_ignores_models() {
        let mut meta = CollectedMetadata::new();
        meta.structs.push(StructMetadata::new_model(
            "Model".into(),
            "struct Model { id: i32 }".into(),
        ));
        meta.structs.push(StructMetadata::new_model(
            "Model".into(),
            "struct Model { name: String }".into(),
        ));
        // Models (include_in_openapi=false) are not checked
        assert!(meta.check_duplicate_schema_names().is_ok());
    }

    #[test]
    fn test_check_duplicate_schema_names_empty() {
        let meta = CollectedMetadata::new();
        assert!(meta.check_duplicate_schema_names().is_ok());
    }
}
