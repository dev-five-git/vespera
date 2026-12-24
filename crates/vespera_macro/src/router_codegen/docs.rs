use quote::quote;
use vespera_core::route::HttpMethod;

use crate::method::http_method_to_token_stream;

/// Which documentation page a docs route serves.
#[derive(Clone, Copy)]
pub(super) enum DocsPage {
    SwaggerUi,
    Redoc,
}

impl DocsPage {
    /// Runtime renderer (`vespera::docs::*`) that builds the page HTML from the
    /// spec JSON — asset pinning, SRI and `<script>` escaping live there.
    fn renderer(self) -> proc_macro2::TokenStream {
        match self {
            Self::SwaggerUi => quote!(vespera::docs::swagger_ui_html),
            Self::Redoc => quote!(vespera::docs::redoc_html),
        }
    }
}

/// A `GET` route serving the document `build` returns (built once per
/// process) as `content_type` through `vespera::__docs::CachedDocument`, which
/// adds a strong `ETag` per representation, answers a matching
/// `If-None-Match` with `304`, and serves the `gzip` representation (a
/// `vespera::__docs::Gzip`) to a client whose `Accept-Encoding` allows it.
/// A representation built at run time is built on the blocking pool first
/// (`CachedDocument::prepare`), never on the worker polling the handler: every
/// identity representation (a page is rendered from the spec on first use,
/// and a spec is static text), the gzip of a `merge = [...]` spec or of an
/// unoptimised build, and the gzip of an empty compile-time slot. `prepare` is a no-op once built, and for a
/// compile-time gzip (served from static data).
fn cached_document_route(
    url: &str,
    content_type: &str,
    build: &proc_macro2::TokenStream,
    gzip: &proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    let mount = http_method_to_token_stream(HttpMethod::Get);
    quote!(
        .#mount(#url, |__vespera_request: vespera::axum::extract::Request| async move {
            static DOCUMENT: vespera::__docs::CachedDocument = vespera::__docs::CachedDocument::new();
            let __vespera_gzip = #gzip;
            DOCUMENT.prepare(&__vespera_request, || (#build).into(), __vespera_gzip).await;
            DOCUMENT.respond(&__vespera_request, #content_type, || (#build).into(), __vespera_gzip)
        })
    )
}

/// Generate a documentation route handler (Swagger UI or ReDoc).
///
/// The page is rendered once per process from `spec_expr`, which is either
/// the compile-time spec constant or the runtime-merged spec.
pub(super) fn generate_docs_route_tokens(
    url: &str,
    page: DocsPage,
    spec_expr: &proc_macro2::TokenStream,
    gzip: &proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    let renderer = page.renderer();
    cached_document_route(
        url,
        "text/html; charset=utf-8",
        &quote!(#renderer(#spec_expr)),
        gzip,
    )
}

/// Generate the `spec_url` route serving the OpenAPI document as
/// `application/json`.
pub(super) fn generate_spec_route_tokens(
    url: &str,
    spec_expr: &proc_macro2::TokenStream,
    gzip: &proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    cached_document_route(url, "application/json", spec_expr, gzip)
}
