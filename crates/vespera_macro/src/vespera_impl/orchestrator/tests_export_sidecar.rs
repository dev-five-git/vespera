//! The export spec texts: `OPENAPI_SPEC` / the `include_str!` copy is the pure
//! OpenAPI document in struct field order; only the sidecar the parent merge
//! reads carries the catch-all marker.

use super::*;
use crate::metadata::RouteMetadata;

const MARKER: &str = super::super::merge_lookup::CATCH_ALL_KEY;

fn catch_all_route() -> RouteMetadata {
    RouteMetadata {
        method: "GET".to_string(),
        path: "/files/{*rest}".to_string(),
        function_name: "serve".to_string(),
        module_path: "app::files".to_string(),
        file_path: "src/routes/files.rs".to_string(),
        error_status: None,
        typed_responses: None,
        tags: None,
        security: None,
        headers: Vec::new(),
        success_status: None,
        operation_id: None,
        summary: None,
        request_example: None,
        response_example: None,
        deprecated: false,
        mcp: None,
        description: None,
    }
}

fn export_texts(routes: Vec<RouteMetadata>) -> (String, String) {
    let mut openapi: vespera_core::OpenApi = serde_json::from_str(
        r#"{"openapi":"3.1.0","info":{"title":"app","version":"1.0.0"},"paths":{}}"#,
    )
    .expect("minimal OpenAPI document");
    let metadata = CollectedMetadata {
        routes,
        structs: Vec::new(),
        crons: Vec::new(),
        cfg_routes: Vec::new(),
        test_only_routes: Vec::new(),
        documented_twins: Vec::new(),
        mcp_tools: String::new(),
    };
    namespace_and_serialize_export_openapi(&mut openapi, &metadata, "/api")
        .expect("export texts serialize")
}

#[test]
fn pure_spec_has_no_catch_all_marker() {
    let (spec, sidecar) = export_texts(vec![catch_all_route()]);
    assert!(!spec.contains(MARKER), "{spec}");
    assert!(sidecar.contains(MARKER), "{sidecar}");
    let value: serde_json::Value = serde_json::from_str(&spec).expect("pure spec is JSON");
    let keys: Vec<&str> = value
        .as_object()
        .expect("pure spec is an object")
        .keys()
        .map(String::as_str)
        .collect();
    // BTreeMap-backed `Value` would sort; the struct order is openapi, info, paths.
    assert!(spec.starts_with(r#"{"openapi":"3.1.0","info":{"#), "{spec}");
    assert!(keys.contains(&"paths"), "{spec}");
}

#[test]
fn sidecar_keeps_struct_key_order_and_appends_the_marker() {
    let (spec, sidecar) = export_texts(vec![catch_all_route()]);
    let suffix = format!(",\"{MARKER}\":{{\"/files/{{rest}}\":\"rest\"}}}}");
    let body = sidecar
        .strip_suffix(suffix.as_str())
        .unwrap_or_else(|| panic!("marker is the last key: {sidecar}"));
    assert_eq!(
        format!("{body}}}"),
        spec,
        "sidecar minus marker equals the pure spec"
    );
    let markers = super::super::merge_lookup::catch_all_markers(&sidecar)
        .expect("sidecar carries the marker");
    assert_eq!(
        markers.get("/files/{rest}").map(String::as_str),
        Some("rest")
    );
}

#[test]
fn sidecar_marker_is_an_empty_object_without_catch_all_routes() {
    let (spec, sidecar) = export_texts(Vec::new());
    assert!(
        sidecar.ends_with(&format!(",\"{MARKER}\":{{}}}}")),
        "{sidecar}"
    );
    assert!(!spec.contains(MARKER), "{spec}");
}

/// The parent reads the tools of an export from its constant: the router of the
/// export mounts none, and a hit writes the constant of the miss.
#[cfg(feature = "mcp")]
#[test]
fn an_export_names_its_tools_and_mounts_none() {
    let temp = tempfile::TempDir::new().unwrap();
    let routes = temp.path().join("src/routes");
    std::fs::create_dir_all(&routes).unwrap();
    let source = "#[vespera::route(get, path = \"/list\", mcp)]\npub async fn list() {}\n";
    std::fs::write(routes.join("mod.rs"), source).unwrap();
    let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    let name: syn::Ident = syn::parse_quote!(ToolApp);
    let folder = routes.to_string_lossy().into_owned();
    let expand = || {
        crate::schema_macro::file_cache::bump_epoch();
        process_export_app(
            &name,
            &folder,
            &HashMap::new(),
            &temp.path().to_string_lossy(),
            &[],
            "/api",
            Span::call_site(),
        )
        .expect("export expands")
        .to_string()
    };
    let first = expand();
    let (_, table) = first
        .split_once("pub const __VESPERA_MCP : & 'static str = ")
        .unwrap();
    assert!(table.contains(r#"\"path\":\"/api/list\""#), "{table}");
    assert!(!first.contains(". mcp ("), "{first}");
    assert_eq!(expand(), first);
}

/// An export hit trusts the include copy's recorded fingerprint; a copy whose
/// fingerprint moved is read and compared (same content: still a hit; edited:
/// a miss that rewrites it).
#[rstest::rstest]
#[case::untouched(None, true)]
#[case::rewritten_same(Some(false), true)]
#[case::edited(Some(true), false)]
fn export_hit_trusts_the_include_copy_fingerprint(
    #[case] rewrite: Option<bool>,
    #[case] hit: bool,
) {
    let temp = tempfile::TempDir::new().unwrap();
    let routes = temp.path().join("src/routes");
    std::fs::create_dir_all(&routes).unwrap();
    std::fs::write(routes.join("mod.rs"), "// empty routes").unwrap();
    let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    let name: syn::Ident = syn::parse_quote!(IncludeApp);
    let folder = routes.to_string_lossy().into_owned();
    let expand = || {
        process_export_app(
            &name,
            &folder,
            &HashMap::new(),
            &temp.path().to_string_lossy(),
            &[],
            "",
            Span::call_site(),
        )
        .expect("export expands")
        .to_string()
    };
    let first = expand();
    let include = first
        .split("include_str ! (\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .map(|path| PathBuf::from(path.replace("\\\\", "\\")))
        .expect("the spec is embedded");
    let content = std::fs::read_to_string(&include).unwrap();
    let cache = get_export_cache_path("IncludeApp", &folder, "");
    // A hit keeps the metadata text, whatever it records in the header.
    let text = std::fs::read_to_string(&cache).unwrap();
    std::fs::write(&cache, format!("{text} ")).unwrap();
    match rewrite {
        Some(true) => std::fs::write(&include, format!("{content} ")).unwrap(),
        Some(false) => std::fs::write(&include, &content).unwrap(),
        None => {}
    }
    crate::schema_macro::file_cache::bump_epoch();
    assert_eq!(expand(), first);
    assert_eq!(std::fs::read_to_string(&cache).unwrap().ends_with(' '), hit);
    assert_eq!(std::fs::read_to_string(&include).unwrap(), content);
}
