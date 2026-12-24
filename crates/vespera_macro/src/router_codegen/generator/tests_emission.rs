//! What the emitted router is made of: its size per route and the names it uses.

use proc_macro2::{Spacing, TokenStream, TokenTree};
use quote::quote;

use super::*;
use crate::metadata::{CronOptions, RouteMetadata};

fn route(method: &str, path: &str, function_name: &str) -> RouteMetadata {
    serde_json::from_value(serde_json::json!({
        "method": method,
        "path": path,
        "function_name": function_name,
        "module_path": "routes::users",
        "file_path": "src/routes/users.rs",
    }))
    .unwrap()
}

fn gated(path: &str, function_name: &str) -> CfgRoute {
    CfgRoute {
        cfg: vec!["unix".to_owned()],
        method: "get".to_owned(),
        path: path.to_owned(),
        module_path: "routes::users".to_owned(),
        function_name: function_name.to_owned(),
        file_path: "src/routes/users.rs".to_owned(),
        deprecated: false,
    }
}

fn router(routes: Vec<RouteMetadata>, cfg_routes: Vec<CfgRoute>) -> TokenStream {
    let mut metadata = CollectedMetadata::new();
    metadata.routes = routes;
    metadata.cfg_routes = cfg_routes;
    generate_router_code(&metadata, None, None, None, None, &[], &[])
}

/// The token trees of `stream`, a group followed by its content.
fn flat(stream: TokenStream) -> Vec<TokenTree> {
    stream
        .into_iter()
        .flat_map(|tree| {
            let content = match &tree {
                TokenTree::Group(group) => flat(group.stream()),
                _ => Vec::new(),
            };
            std::iter::once(tree).chain(content)
        })
        .collect()
}

/// `.get("/x", crate::routes::users::list)`: every token of it is a handle the
/// macro asks the compiler for, and rustc parses it again.
#[test]
fn a_route_adds_one_short_call() {
    let tokens = |routes: usize| {
        let routes = (0..routes).map(|i| route("get", "/x", &format!("list{i}")));
        flat(router(routes.collect(), Vec::new())).len()
    };
    assert_eq!(tokens(11) - tokens(10), 15);
}

/// The user's module may shadow what the prelude names (`use anyhow::Ok;`, a
/// `vec!` of its own, a `mod std;`): the expansion of every feature at once
/// writes such a name only behind an absolute path.
#[test]
fn the_expansion_names_no_prelude_item_bare() {
    let mut metadata = CollectedMetadata::new();
    metadata.routes = vec![route("get", "/x", "list"), route("get", "/y", "a-b")];
    metadata.cfg_routes = vec![gated("/z", "gated"), gated("/x", "clash")];
    let cron = |cfg: &[&str]| CronMetadata {
        expression: "0 * * * * *".to_owned(),
        function_name: "tick".to_owned(),
        module_path: "cron".to_owned(),
        file_path: "src/cron.rs".to_owned(),
        cfg: cfg.iter().map(ToString::to_string).collect(),
        options: CronOptions::default(),
    };
    let merges: [&[syn::Path]; 2] = [&[], &[syn::parse_quote!(child::App)]];
    let names = [
        "Ok",
        "Err",
        "Some",
        "None",
        "Option",
        "Result",
        "String",
        "Vec",
        "Box",
        "vec",
        "eprintln",
        "stringify",
        "module_path",
        "compile_error",
        "std",
        "core",
        "alloc",
    ];
    for merge in merges {
        for docs in [None, Some("/docs")] {
            for jobs in [vec![], vec![cron(&[])], vec![cron(&[]), cron(&["unix"])]] {
                let spec = docs.map(|_| quote!("{}").into());
                let code = generate_router_code(&metadata, docs, docs, docs, spec, merge, &jobs);
                let tokens = flat(code);
                for (at, token) in tokens.iter().enumerate() {
                    if !names.contains(&token.to_string().as_str()) {
                        continue;
                    }
                    let behind_a_path = at >= 2
                        && matches!(&tokens[at - 2], TokenTree::Punct(p) if p.as_char() == ':' && p.spacing() == Spacing::Joint);
                    let around: TokenStream = tokens[at.saturating_sub(4)..]
                        .iter()
                        .take(9)
                        .cloned()
                        .collect();
                    assert!(behind_a_path, "`{token}` is written bare in `{around}`");
                }
            }
        }
    }
}
