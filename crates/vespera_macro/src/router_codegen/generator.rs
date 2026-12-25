use crate::gather::Gather as _;
use proc_macro2::Span;
use quote::quote;
use vespera_core::route::HttpMethod;

use crate::{
    metadata::{CfgRoute, CollectedMetadata, CronMetadata},
    method::http_method_to_token_stream,
    openapi_generator::RouteClaims,
};

use super::docs::{DocsPage, generate_docs_route_tokens, generate_spec_route_tokens};

mod spellings;

use spellings::{Spellings, second_spellings};

/// `name` as a path segment: a plain identifier, or the raw `r#name` form
/// for a keyword (`type.rs` is `mod r#type;`, `fn r#match` is recorded as
/// `r#match`). `None` when it is neither (`my-file`, `2fa`, `self`).
///
/// A word that `syn` accepts but a newer edition reserves (`gen`, reserved
/// in 2024) is always raw: the path carries the user's call-site edition,
/// and `r#gen` names the same item in every edition.
///
/// Called for every segment of every route: an ASCII name (all of them in
/// practice) is decided by its bytes, not by a parse.
fn segment_ident(name: &str) -> Option<syn::Ident> {
    let name = name.strip_prefix("r#").unwrap_or(name);
    if name.is_ascii() {
        let ident = !name.starts_with(|c: char| c.is_ascii_digit())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !matches!(name, "" | "_" | "crate" | "self" | "super" | "Self");
        return ident.then(|| crate::schema_macro::module_scope::segment_ident(name));
    }
    // `parse_str` skips surrounding whitespace, so `é ` would parse as `é`:
    // keep the ident only when it spells the whole name.
    let mut ident = syn::parse_str::<syn::Ident>(name)
        .ok()
        .filter(|ident| ident == name)?;
    ident.set_span(Span::call_site());
    Some(ident)
}

/// A snake_case identifier to rename the invalid segment `name` to: other
/// characters become `_`, a leading digit gets a `_` prefix (`2fa` →
/// `_2fa`), and a name still no identifier (`self`, `_`) gets a `_` suffix.
fn suggested_ident(name: &str) -> String {
    let mut suggestion = name.replace(|c: char| !c.is_ascii_alphanumeric(), "_");
    if suggestion.starts_with(|c: char| c.is_ascii_digit()) {
        suggestion.insert(0, '_');
    }
    if segment_ident(&suggestion).is_none() {
        suggestion.push('_');
    }
    suggestion
}

/// Build `crate::<module_path>::<function_name>` as a `syn::Path`.
/// Empty segments inside `module_path` (from accidental `::` doubling)
/// are dropped, matching the existing behaviour of both call sites.
///
/// A segment that is no Rust identifier (a route file named `my-file.rs`)
/// is a `compile_error!` naming `file_path` instead of a macro panic.
fn crate_path_to(
    module_path: &str,
    function_name: &str,
    file_path: &str,
) -> Result<syn::Path, proc_macro2::TokenStream> {
    let mut segments: syn::punctuated::Punctuated<syn::PathSegment, syn::Token![::]> =
        syn::punctuated::Punctuated::new();
    segments.push(syn::PathSegment::from(syn::Ident::new(
        "crate",
        Span::call_site(),
    )));
    for name in module_path
        .split("::")
        .filter(|s| !s.is_empty())
        .chain(std::iter::once(function_name))
    {
        let Some(ident) = segment_ident(name) else {
            let message = format!(
                "vespera: '{file_path}' maps to the module path segment `{name}`, which is not a valid Rust identifier. Rename the file (or folder) to snake_case, e.g. `{}`.",
                suggested_ident(name)
            );
            return Err(syn::Error::new(Span::call_site(), message).to_compile_error());
        };
        segments.push(syn::PathSegment::from(ident));
    }
    Ok(syn::Path {
        leading_colon: None,
        segments,
    })
}

/// The call `.get("/path", crate::module::handler)` that mounts a route on a
/// `vespera::__router::Routes`, or the `compile_error!` for an unsupported
/// method / unaddressable handler. A path clients send in another spelling is
/// mounted under both (see [`second_spellings`]).
///
/// A `deprecated` handler (Rust's `#[deprecated]`, or the route's
/// `deprecated` flag) is referenced through an `#[allow(deprecated)]`
/// binding: documenting an operation as deprecated must not make the app's
/// own `vespera!` warn (and fail `-D warnings`).
fn route_call(
    method: &str,
    path: &str,
    module_path: &str,
    function_name: &str,
    file_path: &str,
    deprecated: bool,
    spellings: &Spellings<'_>,
) -> Result<proc_macro2::TokenStream, proc_macro2::TokenStream> {
    let Ok(http_method) = HttpMethod::try_from(method) else {
        let message = crate::method::unsupported_method_message(path, method);
        return Err(syn::Error::new(Span::call_site(), message).to_compile_error());
    };
    let mount = http_method_to_token_stream(http_method);
    let call_path = crate_path_to(module_path, function_name, file_path)?;
    let call = |path: &str| {
        if deprecated {
            quote!(.#mount(#path, { #[allow(deprecated)] let __vespera_handler = #call_path; __vespera_handler }))
        } else {
            quote!(.#mount(#path, #call_path))
        }
    };
    let mut calls = call(path);
    if let Some(sent) = spellings.get(&(method, path)) {
        calls.extend(call(sent));
    }
    Ok(calls)
}

/// `#[cfg(all(..))] let __vespera_router = __vespera_router.get(..);` per
/// [`CfgRoute`]: the compiler keeps the routes whose module was compiled in.
///
/// A gated route overlapping an ungated or documentation route (`ungated`)
/// is instead a `compile_error!` under the same `#[cfg]`: axum would panic
/// on the overlap whenever the route is compiled in.  Gated routes are not
/// checked against each other — their predicates may be exclusive.
fn gated_route_statements(
    cfg_routes: &[CfgRoute],
    ungated: &RouteClaims,
    spellings: &Spellings<'_>,
) -> Vec<proc_macro2::TokenStream> {
    cfg_routes
        .iter()
        .map(|route| {
            let predicates = match parse_cfg_predicates(&route.cfg) {
                Ok(predicates) => predicates,
                Err(error) => return error,
            };
            let handler = handler_display(&route.module_path, &route.function_name);
            if let Err(conflict) = ungated.check(&route.method, &route.path) {
                let message = format!(
                    "vespera! macro: {} (`#[cfg]`-gated route)",
                    conflict.message(&route.path, &handler)
                );
                return quote!(#[cfg(all(#(#predicates),*))] ::core::compile_error!(#message););
            }
            match route_call(
                &route.method,
                &route.path,
                &route.module_path,
                &route.function_name,
                &route.file_path,
                route.deprecated,
                spellings,
            ) {
                Ok(call) => quote! {
                    #[cfg(all(#(#predicates),*))]
                    let __vespera_router = __vespera_router #call;
                },
                // The error is compiled in only with the route's module.
                Err(error) => quote!(#[cfg(all(#(#predicates),*))] #error),
            }
        })
        .into_list()
}

/// The predicates of a `#[cfg(all(..))]` gate, re-parsed from their text. A
/// predicate that does not re-parse is a `compile_error!` (`Err`), never
/// dropped: an empty `all()` is true, so the item would compile in under every
/// cfg.
pub fn parse_cfg_predicates(
    cfg: &[String],
) -> Result<Vec<proc_macro2::TokenStream>, proc_macro2::TokenStream> {
    cfg.iter()
        .map(|predicate| {
            predicate
                .parse::<proc_macro2::TokenStream>()
                .map_err(|error| {
                    let message = format!(
                        "vespera! macro: cannot re-parse the cfg predicate `{predicate}`: {error}"
                    );
                    quote!(::core::compile_error!(#message);)
                })
        })
        .collect()
}

/// `module::function` (just `function` at the crate root), as diagnostics
/// name a handler.
fn handler_display(module_path: &str, function_name: &str) -> String {
    if module_path.is_empty() {
        function_name.to_owned()
    } else {
        format!("{module_path}::{function_name}")
    }
}

/// Routes the ungated router serves: its handlers and documentation routes.
fn ungated_claims(
    metadata: &CollectedMetadata,
    doc_routes: &[(&str, Option<&str>)],
) -> RouteClaims {
    let mut claims = RouteClaims::default();
    for route in &metadata.routes {
        // Already checked against each other (`check_duplicate_routes`).
        let _ = claims.claim(
            &route.method,
            &route.path,
            &handler_display(&route.module_path, &route.function_name),
        );
    }
    for (key, url) in doc_routes {
        if let Some(url) = url {
            let _ = claims.claim("get", url, key);
        }
    }
    claims
}

/// Generate the once-per-process cron scheduler start from collected cron metadata.
///
/// A job with `cfg` predicates (an undecided `cfg_attr(p, cron(..))`) is pushed
/// under `#[cfg(all(..))]`, so rustc keeps its registration exactly when it
/// keeps the attribute. Without such jobs the expansion is the plain array.
fn generate_cron_scheduler_code(cron_jobs: &[CronMetadata]) -> proc_macro2::TokenStream {
    if cron_jobs.is_empty() {
        return quote!();
    }
    let (gated, ungated): (Vec<&CronMetadata>, Vec<&CronMetadata>) =
        cron_jobs.iter().partition(|cron| !cron.cfg.is_empty());
    let start = if gated.is_empty() {
        let jobs = ungated.iter().map(|cron| cron_job_expr(cron));
        quote! {
            vespera::cron::start_once_for_crate(&__VESPERA_CRON_ONCE, ::core::module_path!(), [#(#jobs),*]);
        }
    } else {
        let jobs = ungated.iter().map(|cron| cron_job_expr(cron));
        let pushes = gated.iter().map(|cron| {
            let predicates = match parse_cfg_predicates(&cron.cfg) {
                Ok(predicates) => predicates,
                Err(error) => return error,
            };
            let job = cron_job_expr(cron);
            quote!(#[cfg(all(#(#predicates),*))] __vespera_cron_jobs.push(#job);)
        });
        // `mut` is needed only by the gated pushes: when every predicate is
        // false the list is never mutated, which `unused_mut` would report.
        quote! {
            #[allow(unused_mut)]
            let mut __vespera_cron_jobs: ::std::vec::Vec<vespera::cron::CronJob> =
                ::std::vec![#(#jobs),*];
            #(#pushes)*
            vespera::cron::start_once_for_crate(&__VESPERA_CRON_ONCE, ::core::module_path!(), __vespera_cron_jobs);
        }
    };

    // One guard per `vespera!` invocation: re-building the router (tests,
    // `jni_app!`, repeated `create_app()` calls) never stacks a second set of
    // schedulers, and `start_once_for_crate` copes with "no Tokio runtime
    // yet".  The job list is crate-wide, so a second invocation (another app
    // of the same crate) would schedule every job again: the crate name
    // (`module_path!()`'s first segment) lets the runtime start each job of
    // the crate once per process.
    quote! {
        {
            static __VESPERA_CRON_ONCE: ::std::sync::Once = ::std::sync::Once::new();
            #start
        }
    }
}

/// The `CronJob` expression of one scheduled job (or the `compile_error!` a
/// path that cannot be resolved produces in its place).
fn cron_job_expr(cron: &CronMetadata) -> proc_macro2::TokenStream {
    let expression = &cron.expression;
    let call_path = match crate_path_to(&cron.module_path, &cron.function_name, &cron.file_path) {
        Ok(path) => path,
        Err(error) => return error,
    };
    // `module::function` names the job in scheduler logs (panics, skips).
    let name = if cron.module_path.is_empty() {
        cron.function_name.clone()
    } else {
        format!("{}::{}", cron.module_path, cron.function_name)
    };
    // Non-default options only: a plain UTC / overlap-allowed job keeps
    // the pre-option expansion.
    let timezone = cron
        .options
        .timezone
        .as_ref()
        .map(|tz| quote!(.with_timezone(#tz)));
    let overlap = cron
        .options
        .skip_overlap
        .then(|| quote!(.with_overlap(vespera::cron::Overlap::Skip)));
    quote! {
        vespera::cron::CronJob::new(#expression, || ::std::boxed::Box::pin(#call_path()))
            .with_name(#name)
            #timezone
            #overlap
    }
}

/// The documents `vespera!` embeds for its docs routes.
pub struct EmbeddedDocs {
    /// The compact spec (`include_str!` of the embed sidecar).
    pub spec: proc_macro2::TokenStream,
    /// The compile-time gzip bundle (`include_bytes!`, see
    /// `vespera_impl::docs_gzip`); `None` (a build without optimisation)
    /// compresses on the first gzip request instead. Ignored with `merge`: the
    /// merged spec is only known at runtime.
    pub gzip: Option<proc_macro2::TokenStream>,
}

/// A spec without a compile-time gzip bundle.
impl From<proc_macro2::TokenStream> for EmbeddedDocs {
    fn from(spec: proc_macro2::TokenStream) -> Self {
        Self { spec, gzip: None }
    }
}

/// The `vespera::__docs::Gzip` of one document: its slot of the compile-time
/// bundle (`__VESPERA_GZIP`) when there is one, else compressed at runtime.
fn gzip_source(precompressed: bool, slot: &str) -> proc_macro2::TokenStream {
    if precompressed {
        let slot = syn::Ident::new(slot, Span::call_site());
        quote!(vespera::__docs::Gzip::Static(__VESPERA_GZIP.#slot))
    } else {
        quote!(vespera::__docs::Gzip::Lazy(vespera::__docs::gzip))
    }
}

/// Generate Axum router code from collected metadata
///
/// `docs_url` / `redoc_url` / `spec_url` each add a GET route serving the
/// spec in `embedded` (Swagger UI page, ReDoc page, raw JSON), gzip-compressed
/// for a client that accepts it.
#[allow(clippy::too_many_lines)]
pub fn generate_router_code(
    metadata: &CollectedMetadata,
    docs_url: Option<&str>,
    redoc_url: Option<&str>,
    spec_url: Option<&str>,
    embedded: Option<EmbeddedDocs>,
    merge_apps: &[syn::Path],
    cron_jobs: &[CronMetadata],
) -> proc_macro2::TokenStream {
    let doc_routes = [
        ("docs_url", docs_url),
        ("redoc_url", redoc_url),
        ("spec_url", spec_url),
    ];
    let spellings = second_spellings(metadata, doc_routes.map(|(_, url)| url));
    let mut router_nests = Vec::new();
    // A route's `compile_error!` is a statement ahead of the chain: spliced
    // into `.get(..).post(..)` it would be a syntax error hiding it.
    let mut route_errors = Vec::new();

    for route in &metadata.routes {
        match route_call(
            &route.method,
            &route.path,
            &route.module_path,
            &route.function_name,
            &route.file_path,
            route.deprecated,
            &spellings,
        ) {
            Ok(call) => router_nests.push(call),
            Err(error) => route_errors.push(error),
        }
    }

    // Check if we need to merge specs at runtime
    let has_merge = !merge_apps.is_empty();

    // Generate merge code once, reuse in the docs_url / redoc_url / spec_url routes
    let merge_spec_code: Vec<_> = merge_apps
        .iter()
        .map(|app_path| {
            quote! {
                match vespera::serde_json::from_str::<vespera::OpenApi>(#app_path::OPENAPI_SPEC) {
                    ::core::result::Result::Ok(other) => merged.merge(other),
                    ::core::result::Result::Err(error) => ::std::eprintln!(
                        "vespera: the OpenAPI document of merged app `{}` does not parse ({error}); its routes are left out of the merged spec",
                        ::core::stringify!(#app_path),
                    ),
                }
            }
        })
        .into_list();

    let docs_spec_expr = if has_merge {
        quote! { __vespera_merged_spec() }
    } else {
        quote! { __VESPERA_SPEC }
    };
    // The compile-time bundle, unless the served spec is the merged one.
    let (spec_expr, gzip_bundle) = match embedded {
        Some(EmbeddedDocs { spec, gzip }) => (Some(spec), gzip.filter(|_| !has_merge)),
        None => (None, None),
    };
    let precompressed = gzip_bundle.is_some();

    if let Some(docs_url) = docs_url {
        router_nests.push(generate_docs_route_tokens(
            docs_url,
            DocsPage::SwaggerUi,
            &docs_spec_expr,
            &gzip_source(precompressed, "swagger_ui"),
        ));
    }

    if let Some(redoc_url) = redoc_url {
        router_nests.push(generate_docs_route_tokens(
            redoc_url,
            DocsPage::Redoc,
            &docs_spec_expr,
            &gzip_source(precompressed, "redoc"),
        ));
    }

    if let Some(spec_url) = spec_url {
        router_nests.push(generate_spec_route_tokens(
            spec_url,
            &docs_spec_expr,
            &gzip_source(precompressed, "spec"),
        ));
    }

    router_nests.extend(crate::mcp::mount(&metadata.mcp_tools, merge_apps));

    // `#[cfg]`-gated routes need statements: an attribute cannot gate one
    // call of a method chain.
    let gated = if metadata.cfg_routes.is_empty() {
        Vec::new()
    } else {
        gated_route_statements(
            &metadata.cfg_routes,
            &ungated_claims(metadata, &doc_routes),
            &spellings,
        )
    };
    let router_expr = if gated.is_empty() && route_errors.is_empty() {
        quote!(vespera::__router::routes() #( #router_nests )* .into_router())
    } else {
        quote!({
            #( #route_errors )*
            let __vespera_router = vespera::__router::routes() #( #router_nests )*;
            #( #gated )*
            __vespera_router.into_router()
        })
    };

    let needs_spec_const =
        spec_expr.is_some() && (docs_url.is_some() || redoc_url.is_some() || spec_url.is_some());
    let cron_code = generate_cron_scheduler_code(cron_jobs);

    if needs_spec_const {
        let spec_expr = spec_expr.unwrap();
        if merge_apps.is_empty() {
            let gzip_const = gzip_bundle.map(|bundle| {
                quote! {
                    const __VESPERA_GZIP: vespera::__docs::Precompressed =
                        vespera::__docs::Precompressed::parse(#bundle);
                }
            });
            quote! {
                {
                    const __VESPERA_SPEC: &str = #spec_expr;
                    #gzip_const
                    #cron_code
                    #router_expr
                }
            }
        } else {
            quote! {
                {
                    const __VESPERA_SPEC: &str = #spec_expr;
                    fn __vespera_merged_spec() -> &'static str {
                        static MERGED_SPEC: ::std::sync::OnceLock<::std::string::String> =
                            ::std::sync::OnceLock::new();
                        MERGED_SPEC.get_or_init(|| {
                            // The base spec is Vespera-generated and expected to parse; on the
                            // unreachable drift where parse or re-serialization fails, fall back
                            // to serving the un-merged base spec instead of panicking inside this
                            // request handler — the docs page still renders.
                            let ::core::result::Result::Ok(mut merged) =
                                vespera::serde_json::from_str::<vespera::OpenApi>(__VESPERA_SPEC)
                            else {
                                return __VESPERA_SPEC.to_string();
                            };
                            #(#merge_spec_code)*
                            vespera::serde_json::to_string(&merged)
                                .unwrap_or_else(|_| __VESPERA_SPEC.to_string())
                        })
                    }
                    #cron_code
                    vespera::VesperaRouter::new(
                        #router_expr,
                        ::std::vec![#( #merge_apps::router ),*]
                    )
                }
            }
        }
    } else if merge_apps.is_empty() {
        if cron_jobs.is_empty() {
            quote! {
                #router_expr
            }
        } else {
            quote! {
                {
                    #cron_code
                    #router_expr
                }
            }
        }
    } else {
        // When merging apps, return VesperaRouter which defers the merge
        // until with_state() is called. This is necessary because Axum requires
        // merged routers to have the same state type.
        if cron_jobs.is_empty() {
            quote! {
                vespera::VesperaRouter::new(
                    #router_expr,
                    ::std::vec![#( #merge_apps::router ),*]
                )
            }
        } else {
            quote! {
                {
                    #cron_code
                    vespera::VesperaRouter::new(
                        #router_expr,
                        ::std::vec![#( #merge_apps::router ),*]
                    )
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_docs;

#[cfg(test)]
mod tests_emission;

#[cfg(test)]
mod tests_paths;
