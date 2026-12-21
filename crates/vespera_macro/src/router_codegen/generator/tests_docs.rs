//! Generated tokens for the documentation routes (`docs_url`, `redoc_url`,
//! `spec_url`).

use rstest::rstest;

use super::*;

const SPEC: &str = r#"{"openapi":"3.1.0","info":{"title":"x","description":"</script>"}}"#;

/// A compile-time gzip bundle expression, as `vespera!` emits it.
fn bundle() -> proc_macro2::TokenStream {
    quote!(include_bytes!(
        "target/vespera/vespera_gzip-app-0123456789abcdef.bin"
    ))
}

fn render_with(
    docs_url: Option<&str>,
    redoc_url: Option<&str>,
    spec_url: Option<&str>,
    merge_apps: &[syn::Path],
    gzip: Option<proc_macro2::TokenStream>,
) -> String {
    let code = generate_router_code(
        &CollectedMetadata::new(),
        docs_url,
        redoc_url,
        spec_url,
        Some(EmbeddedDocs {
            spec: quote!(#SPEC),
            gzip,
        }),
        merge_apps,
        &[],
    );
    let file: syn::File = syn::parse2(quote!(fn create_app() { #code })).expect("valid fn");
    prettyplease::unparse(&file)
}

fn render(
    docs_url: Option<&str>,
    redoc_url: Option<&str>,
    spec_url: Option<&str>,
    merge_apps: &[syn::Path],
) -> String {
    render_with(docs_url, redoc_url, spec_url, merge_apps, None)
}

/// Each case: the docs routes, whether the app merges a child, and whether
/// the macro embedded a compile-time gzip bundle (ignored when merging: the
/// merged spec is compressed at runtime).
#[rstest]
#[case::all_routes(
    "docs_routes_all_three",
    Some("/docs"),
    Some("/redoc"),
    Some("/openapi.json"),
    false,
    false
)]
#[case::all_routes_precompressed(
    "docs_routes_all_three_precompressed",
    Some("/docs"),
    Some("/redoc"),
    Some("/openapi.json"),
    false,
    true
)]
#[case::spec_only(
    "docs_routes_spec_url_only",
    None,
    None,
    Some("/openapi.json"),
    false,
    false
)]
#[case::spec_with_merge(
    "docs_routes_spec_url_with_merge",
    None,
    None,
    Some("/openapi.json"),
    true,
    false
)]
#[case::spec_with_merge_and_bundle(
    "docs_routes_spec_url_with_merge",
    None,
    None,
    Some("/openapi.json"),
    true,
    true
)]
fn docs_route_tokens_snapshot(
    #[case] name: &str,
    #[case] docs_url: Option<&str>,
    #[case] redoc_url: Option<&str>,
    #[case] spec_url: Option<&str>,
    #[case] merge: bool,
    #[case] precompressed: bool,
) {
    let merge_apps: Vec<syn::Path> = if merge {
        vec![syn::parse_quote!(third::ThirdApp)]
    } else {
        Vec::new()
    };
    let gzip = precompressed.then(bundle);
    insta::assert_snapshot!(
        name,
        render_with(docs_url, redoc_url, spec_url, &merge_apps, gzip)
    );
}

/// The bundle is parsed into one `const` and each route serves its own slot.
#[test]
fn precompressed_routes_serve_their_bundle_slot() {
    let code = render_with(
        Some("/docs"),
        Some("/redoc"),
        Some("/x"),
        &[],
        Some(bundle()),
    );
    // The slot is bound once per handler (for `prepare` and `respond`); the
    // pretty-printer wraps the binding, so compare without whitespace.
    let compact: String = code.split_whitespace().collect();
    for slot in ["spec", "swagger_ui", "redoc"] {
        assert!(
            compact.contains(&format!("Gzip::Static(__VESPERA_GZIP.{slot},)")),
            "{code}"
        );
    }
    assert_eq!(code.matches("Precompressed::parse").count(), 1, "{code}");
    assert!(!code.contains("Gzip::Lazy"), "{code}");
    // Without a bundle every route compresses at runtime.
    let lazy = render(Some("/docs"), None, None, &[]);
    let lazy_compact: String = lazy.split_whitespace().collect();
    assert!(
        lazy_compact.contains("Gzip::Lazy(vespera::__docs::gzip"),
        "{lazy}"
    );
    assert!(!lazy.contains("__VESPERA_GZIP"), "{lazy}");
}

/// The pages are rendered by the runtime `vespera::docs` helpers (which pin
/// and SRI-check the assets and escape the spec for `<script>`), never by
/// splicing the raw spec into an HTML template at the macro call site.
#[test]
fn docs_pages_render_through_the_escaping_runtime_helpers() {
    let code = render(Some("/docs"), Some("/redoc"), None, &[]);
    assert!(
        code.contains("vespera::docs::swagger_ui_html(__VESPERA_SPEC)"),
        "{code}"
    );
    assert!(
        code.contains("vespera::docs::redoc_html(__VESPERA_SPEC)"),
        "{code}"
    );
    assert!(!code.contains("<script"), "{code}");
}

/// Without any docs route the spec constant is not emitted at all.
#[test]
fn no_docs_routes_means_no_spec_constant() {
    let code = render(None, None, None, &[]);
    assert!(!code.contains("__VESPERA_SPEC"), "{code}");
}
