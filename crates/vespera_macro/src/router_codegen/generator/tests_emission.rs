//! What the emitted router is made of: its size per route, the names it uses
//! and the spellings of a path it mounts.

use proc_macro2::{Spacing, TokenStream, TokenTree};
use quote::quote;
use rstest::rstest;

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

/// The paths `code` mounts, in order: no other string of a router starts with
/// a `/`.
fn mounted(code: TokenStream) -> Vec<String> {
    flat(code)
        .into_iter()
        .filter_map(|token| syn::parse2::<syn::LitStr>(token.into()).ok())
        .map(|literal| literal.value())
        .filter(|text| text.starts_with('/'))
        .collect()
}

/// axum matches the path of a request as it was sent, and a URL client sends
/// some characters percent-encoded only (the path percent-encode set of the
/// URL standard): a route whose text holds one is mounted under both
/// spellings, any other route once.
#[rstest]
#[case::plain("/users/{id}", None)]
#[case::literal_braces("/lit/{{x}}", Some("/lit/%7Bx%7D"))]
#[case::literal_brace_before_a_parameter("/{{{id}", Some("/%7B{id}"))]
#[case::beside_a_catch_all("/}}/{*rest}", Some("/%7D/{*rest}"))]
#[case::non_ascii("/größe/{größe}", Some("/gr%C3%B6%C3%9Fe/{größe}"))]
#[case::non_ascii_prefix("/한-{id}", Some("/%ED%95%9C-{id}"))]
#[case::the_other_ascii_ones("/a \"<>^`\u{7f}", Some("/a%20%22%3C%3E%5E%60%7F"))]
#[case::sent_as_written("/a|b[c]\\'~!$&()*+,;=:@%", None)]
#[case::encoded_by_hand("/%7Bx%7D/%ed%95%9c", None)]
fn a_path_is_mounted_as_clients_send_it_too(#[case] path: &str, #[case] sent: Option<&str>) {
    let expected: Vec<&str> = std::iter::once(path).chain(sent).collect();
    assert_eq!(
        mounted(router(vec![route("post", path, "list")], Vec::new())),
        expected
    );
    let code = router(Vec::new(), vec![gated(path, "list")]);
    assert_eq!(mounted(code.clone()), expected);
    // Both calls are behind the gate.
    let gates = code.to_string().matches("cfg (all (unix))").count();
    assert!(gates == 1 || gates == expected.len(), "{code}");
}

/// Two handlers of one path would panic when the router is built: the second
/// spelling of a route is left out where another route serves it, or where it
/// would clash with one (another parameter name, a catch-all), gated or not.
#[rstest]
#[case::same_path("/한", "/%ED%95%9C")]
#[case::other_parameter_name("/한/{id}", "/%ED%95%9C/{name}")]
#[case::catch_all("/한/{id}", "/%ED%95%9C/{*rest}")]
#[case::one_second_spelling_for_two("/a b/%ED%95%9C", "/a%20b/한")]
fn a_spelling_another_route_serves_is_left_to_it(#[case] raw: &str, #[case] other: &str) {
    let both = vec![route("get", raw, "raw"), route("get", other, "other")];
    let documentation = |url: &str| {
        let mut metadata = CollectedMetadata::new();
        metadata.routes = vec![route("get", raw, "raw")];
        let spec = Some(quote!(SPEC).into());
        generate_router_code(&metadata, None, None, Some(url), spec, &[], &[])
    };
    let codes = [
        router(both, Vec::new()),
        router(vec![route("get", raw, "raw")], vec![gated(other, "other")]),
        router(vec![route("get", other, "other")], vec![gated(raw, "raw")]),
        documentation(other),
    ];
    for code in codes {
        let mut router = axum_paths::Paths::default();
        for path in mounted(code.clone()) {
            router
                .insert(&path)
                .unwrap_or_else(|clash| panic!("{clash}: {code}"));
        }
        assert!(router.holds(raw), "{code}");
        assert!(router.holds(other), "{code}");
    }
}

/// What of matchit's rules these tests need: a path that clashes with one
/// already there is refused.
mod axum_paths {
    use crate::openapi_generator::path_shape;

    #[derive(Default)]
    pub struct Paths(Vec<String>);

    impl Paths {
        pub fn holds(&self, path: &str) -> bool {
            self.0.iter().any(|held| held == path)
        }

        pub fn insert(&mut self, path: &str) -> Result<(), String> {
            let text = |path: &str| path_shape(path).0.replace("{*}", "{}");
            if let Some(held) = self.0.iter().find(|held| text(held) == text(path)) {
                return Err(format!("`{path}` clashes with `{held}`"));
            }
            self.0.push(path.to_owned());
            Ok(())
        }
    }
}
