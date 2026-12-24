//! Which `#[cfg(..)]`-gated items a source lookup can rule out.
//!
//! A file can hold cfg twins of one struct (`#[cfg(feature = "pg")] struct
//! Model { id: i64 }` / `#[cfg(not(feature = "pg"))] struct Model { id: i32
//! }`) or a dead fixture (`#[cfg(any())]`); the lookup must not derive from
//! the twin the compiler drops.  A predicate is evaluated three-valued: the
//! constants `all()` / `any()` always, `feature = ".."` against the
//! compiler's `--cfg feature=".."` arguments when the macro runs inside
//! rustc, everything else (`unix`, `test`, custom cfgs) is unknown and keeps
//! the item. Only [`without_and_with_test`] gives `test` a value: both.

use crate::gather::Gather as _;
use proc_macro2::TokenStream;
use quote::ToTokens;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;

use super::field_attrs::field_cfgs;

/// One cfg predicate: a `true` / `false` literal (stable since Rust 1.88,
/// which syn cannot parse as a `Meta`) or a `Meta` (`feature = ".."`,
/// `all(..)`, `unix`, ...).
#[derive(Clone)]
pub enum Predicate {
    Bool(syn::LitBool),
    Meta(Box<syn::Meta>),
}

impl Parse for Predicate {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        if input.peek(syn::LitBool) {
            return input.parse().map(Self::Bool);
        }
        input.parse().map(|meta| Self::Meta(Box::new(meta)))
    }
}

impl ToTokens for Predicate {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        match self {
            Self::Bool(value) => value.to_tokens(tokens),
            Self::Meta(meta) => meta.to_tokens(tokens),
        }
    }
}

/// Whether one of `attrs`' `#[cfg(..)]` predicates is known to be false.
///
/// Called per item of every scanned module, so the (process-constant)
/// feature set is read only when an attribute is a `cfg` at all, and then
/// from a memo instead of re-scanning the compiler's argv.
pub fn statically_inactive(attrs: &[syn::Attribute]) -> bool {
    let mut features = None;
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr.parse_args::<Predicate>().is_ok_and(|predicate| {
                let features = features.get_or_insert_with(memoized_features);
                eval(&predicate, features.as_ref().as_deref(), None) == Some(false)
            })
    })
}

/// Whether the compiler drops the item or field carrying `attrs`: a statically
/// false `#[cfg]`, or a `cfg_attr(p, cfg(q))` whose `cfg(q)` is statically
/// false (rustc keeps it under `cfg(any(not(p), q))`, see
/// [`field_cfgs`]). Every per-item / per-field "which twin is live" check uses
/// this, so a twin disabled through `cfg_attr` is never the one read.
pub fn compiled_out(attrs: &[syn::Attribute]) -> bool {
    statically_inactive(&field_cfgs(attrs))
}

/// [`compiled_out`] for an expression: a statically false `#[cfg]` on an
/// expression statement (`#[cfg(any())] { .. }`, `if` / `match` / loop / block)
/// hides everything inside it (R80-SMB0-L1). Every variant that carries
/// attributes binds them in one or-pattern; the rest carry none.
pub fn expr_compiled_out(expr: &syn::Expr) -> bool {
    use syn::Expr;
    let attrs: &[syn::Attribute] = match expr {
        Expr::Array(syn::ExprArray { attrs, .. })
        | Expr::Assign(syn::ExprAssign { attrs, .. })
        | Expr::Async(syn::ExprAsync { attrs, .. })
        | Expr::Await(syn::ExprAwait { attrs, .. })
        | Expr::Binary(syn::ExprBinary { attrs, .. })
        | Expr::Block(syn::ExprBlock { attrs, .. })
        | Expr::Break(syn::ExprBreak { attrs, .. })
        | Expr::Call(syn::ExprCall { attrs, .. })
        | Expr::Cast(syn::ExprCast { attrs, .. })
        | Expr::Closure(syn::ExprClosure { attrs, .. })
        | Expr::Const(syn::ExprConst { attrs, .. })
        | Expr::Continue(syn::ExprContinue { attrs, .. })
        | Expr::Field(syn::ExprField { attrs, .. })
        | Expr::ForLoop(syn::ExprForLoop { attrs, .. })
        | Expr::Group(syn::ExprGroup { attrs, .. })
        | Expr::If(syn::ExprIf { attrs, .. })
        | Expr::Index(syn::ExprIndex { attrs, .. })
        | Expr::Infer(syn::ExprInfer { attrs, .. })
        | Expr::Let(syn::ExprLet { attrs, .. })
        | Expr::Lit(syn::ExprLit { attrs, .. })
        | Expr::Loop(syn::ExprLoop { attrs, .. })
        | Expr::Macro(syn::ExprMacro { attrs, .. })
        | Expr::Match(syn::ExprMatch { attrs, .. })
        | Expr::MethodCall(syn::ExprMethodCall { attrs, .. })
        | Expr::Paren(syn::ExprParen { attrs, .. })
        | Expr::Path(syn::ExprPath { attrs, .. })
        | Expr::Range(syn::ExprRange { attrs, .. })
        | Expr::RawAddr(syn::ExprRawAddr { attrs, .. })
        | Expr::Reference(syn::ExprReference { attrs, .. })
        | Expr::Repeat(syn::ExprRepeat { attrs, .. })
        | Expr::Return(syn::ExprReturn { attrs, .. })
        | Expr::Struct(syn::ExprStruct { attrs, .. })
        | Expr::Try(syn::ExprTry { attrs, .. })
        | Expr::TryBlock(syn::ExprTryBlock { attrs, .. })
        | Expr::Tuple(syn::ExprTuple { attrs, .. })
        | Expr::Unary(syn::ExprUnary { attrs, .. })
        | Expr::Unsafe(syn::ExprUnsafe { attrs, .. })
        | Expr::While(syn::ExprWhile { attrs, .. })
        | Expr::Yield(syn::ExprYield { attrs, .. }) => attrs,
        _ => &[],
    };
    compiled_out(attrs)
}

/// The `(predicate, meta)` pairs of the `cfg_attr(p, m, ..)` attributes of
/// `attrs`. A nested `cfg_attr(q, m, ..)` among them is flattened under
/// `all(p, q)`, the predicate rustc gives its items (R48-SM3-L1); an attribute
/// that does not parse contributes nothing.
pub fn cfg_attr_metas(attrs: &[syn::Attribute]) -> Vec<(Predicate, syn::Meta)> {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("cfg_attr"))
        .flat_map(|attr| {
            attr.parse_args_with(cfg_attr_args).map_or_else(
                |_| Vec::new(),
                |(predicate, metas)| flatten_cfg_attr(&predicate, metas),
            )
        })
        .into_list()
}

/// [`cfg_attr_metas`] of one `cfg_attr` body: `metas` under `predicate`.
fn flatten_cfg_attr(
    predicate: &Predicate,
    metas: Punctuated<syn::Meta, syn::Token![,]>,
) -> Vec<(Predicate, syn::Meta)> {
    metas
        .into_iter()
        .flat_map(|meta| {
            if !meta.path().is_ident("cfg_attr") {
                return vec![(predicate.clone(), meta)];
            }
            let nested = meta
                .require_list()
                .ok()
                .and_then(|list| list.parse_args_with(cfg_attr_args).ok());
            nested.map_or_else(Vec::new, |(inner, nested)| {
                let combined: Predicate = syn::parse_quote!(all(#predicate, #inner));
                flatten_cfg_attr(&combined, nested)
            })
        })
        .into_list()
}

/// The predicate and the items of `cfg_attr(predicate, items..)`.
fn cfg_attr_args(
    input: ParseStream<'_>,
) -> syn::Result<(Predicate, Punctuated<syn::Meta, syn::Token![,]>)> {
    let predicate: Predicate = input.parse()?;
    input.parse::<syn::Token![,]>()?;
    Ok((predicate, Punctuated::parse_terminated(input)?))
}

/// Whether `predicate` is known to hold (`all()`, `true`, an enabled
/// `feature = ".."` inside rustc); unknown counts as not active.
pub fn statically_active(predicate: &Predicate) -> bool {
    eval(predicate, memoized_features().as_ref().as_deref(), None) == Some(true)
}

/// Whether `predicate` is known to be false (`any()`, `false`, a disabled
/// `feature = ".."` inside rustc); unknown counts as not false. It is a
/// separate function from [`statically_active`] that wraps the same `eval`
/// and differs only in the value it expects (`false`, not `true`).
pub fn statically_false(predicate: &Predicate) -> bool {
    eval(predicate, memoized_features().as_ref().as_deref(), None) == Some(false)
}

/// The values the predicate `predicate` (token text) has under this build's
/// features in a production build and in a test build (`None`: unknown, or
/// not a predicate). `cargo build` and `cargo test` write the same document,
/// so what a gate means for it takes both values of `test`, whichever build
/// expands the macro.
pub fn without_and_with_test(predicate: &str) -> [Option<bool>; 2] {
    let Ok(predicate) = syn::parse_str::<Predicate>(predicate) else {
        return [None; 2];
    };
    let features = memoized_features();
    [false, true].map(|test| eval(&predicate, features.as_ref().as_deref(), Some(test)))
}

/// Whether `attrs` carry a `#[cfg]` predicate that is neither known true nor
/// known false: the item is kept here, but the compiler may drop it (R34-SM5-2).
pub fn undecided_cfg(attrs: &[syn::Attribute]) -> bool {
    field_cfgs(attrs).iter().any(|attr| {
        attr.parse_args::<Predicate>()
            .is_ok_and(|predicate| !statically_active(&predicate) && !statically_false(&predicate))
    })
}

/// The feature set `#[cfg]`s are evaluated with (`None`: unknown, outside
/// rustc), for caches whose values depend on it.
pub fn feature_set() -> Option<Vec<String>> {
    memoized_features().into_owned()
}

/// [`enabled_features`], computed once per process (the compiler's command
/// line cannot change); a per-thread test override of the arguments is read
/// afresh.
fn memoized_features() -> std::borrow::Cow<'static, Option<Vec<String>>> {
    static FEATURES: std::sync::OnceLock<Option<Vec<String>>> = std::sync::OnceLock::new();
    if crate::env_access::compiler_args_overridden() {
        return std::borrow::Cow::Owned(enabled_features());
    }
    std::borrow::Cow::Borrowed(FEATURES.get_or_init(enabled_features))
}

/// The `--cfg feature=".."` values of a rustc command line; `None` outside
/// rustc (rust-analyzer, unit tests), where no feature set is known.
fn enabled_features() -> Option<Vec<String>> {
    let args = crate::env_access::compiler_args();
    args.iter().any(|arg| arg == "--crate-name").then(|| {
        args.windows(2)
            .filter(|pair| pair[0] == "--cfg")
            .filter_map(|pair| pair[1].strip_prefix("feature="))
            .map(|value| value.trim_matches('"').to_string())
            .into_list()
    })
}

fn eval(predicate: &Predicate, features: Option<&[String]>, test: Option<bool>) -> Option<bool> {
    let predicate = match predicate {
        Predicate::Bool(value) => return Some(value.value),
        Predicate::Meta(meta) => &**meta,
    };
    match predicate {
        syn::Meta::List(list) => {
            let operands = list
                .parse_args_with(Punctuated::<Predicate, syn::Token![,]>::parse_terminated)
                .ok()?;
            let mut values = operands.iter().map(|operand| eval(operand, features, test));
            if list.path.is_ident("all") {
                values
                    .try_fold(Some(true), |all, value| match value {
                        Some(false) => Err(()),
                        value => Ok(all.and(value)),
                    })
                    .unwrap_or(Some(false))
            } else if list.path.is_ident("any") {
                values
                    .try_fold(Some(false), |any, value| match value {
                        Some(true) => Err(()),
                        value => Ok(any.and(value)),
                    })
                    .unwrap_or(Some(true))
            } else if list.path.is_ident("not") && operands.len() == 1 {
                values.next().flatten().map(|value| !value)
            } else {
                None
            }
        }
        syn::Meta::NameValue(pair) if pair.path.is_ident("feature") => {
            let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(value),
                ..
            }) = &pair.value
            else {
                return None;
            };
            features.map(|features| features.contains(&value.value()))
        }
        syn::Meta::Path(path) if path.is_ident("test") => test,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::empty_any("any()", Some(false))]
    #[case::empty_all("all()", Some(true))]
    #[case::not_all("not(all())", Some(false))]
    #[case::unknown("unix", None)]
    #[case::unknown_any("any(unix, any())", None)]
    #[case::true_any("any(unix, all())", Some(true))]
    #[case::false_all("all(unix, any())", Some(false))]
    #[case::unknown_all("all(unix, all())", None)]
    #[case::not_unknown("not(unix)", None)]
    #[case::not_two_operands("not(unix, test)", None)]
    #[case::other_list("target(unix)", None)]
    #[case::enabled_feature("feature = \"pg\"", Some(true))]
    #[case::disabled_feature("not(feature = \"pg\")", Some(false))]
    #[case::missing_feature("feature = \"mysql\"", Some(false))]
    #[case::non_string_feature("feature = 1", None)]
    #[case::other_pair("target_os = \"linux\"", None)]
    #[case::literal_true("true", Some(true))]
    #[case::literal_false("false", Some(false))]
    #[case::not_literal_false("not(false)", Some(true))]
    #[case::any_literal_true("any(unix, true)", Some(true))]
    fn evaluates_known_predicates(#[case] predicate: &str, #[case] expected: Option<bool>) {
        let parsed: Predicate = syn::parse_str(predicate).unwrap();
        // The predicate prints back as written (it is re-emitted in `cfg_attr`).
        assert_eq!(
            quote::quote!(#parsed).to_string().replace(' ', ""),
            predicate.replace(' ', "")
        );
        assert_eq!(eval(&parsed, Some(&["pg".to_string()]), None), expected);
    }

    /// A gate is read with both values of `test`; a platform stays unknown
    /// unless the rest decides, and so does a text that is no predicate.
    #[rstest]
    #[case::the_test_cfg("test", [Some(false), Some(true)])]
    #[case::not_test("not(test)", [Some(true), Some(false)])]
    #[case::outside_test_and_a_feature("all(not(test), feature = \"pg\")", [Some(true), Some(false)])]
    #[case::test_or_a_disabled_feature("any(test, feature = \"off\")", [Some(false), Some(true)])]
    #[case::test_or_an_enabled_feature("any(test, feature = \"pg\")", [Some(true); 2])]
    #[case::test_and_a_disabled_feature("all(test, feature = \"off\")", [Some(false); 2])]
    #[case::platform("unix", [None; 2])]
    #[case::test_on_a_platform("all(test, unix)", [Some(false), None])]
    #[case::outside_test_or_on_a_platform("any(not(test), unix)", [Some(true), None])]
    #[case::literal("true", [Some(true); 2])]
    #[case::no_predicate("all((", [None; 2])]
    fn a_gate_is_read_without_and_with_test(
        #[case] predicate: &str,
        #[case] expected: [Option<bool>; 2],
    ) {
        let _rustc = crate::env_access::test_env::set_var(
            crate::env_access::COMPILER_ARGS_KEY,
            "rustc\n--crate-name\napp\n--cfg\nfeature=\"pg\"",
        );
        assert_eq!(without_and_with_test(predicate), expected);
    }

    /// R34-SM5-2: only a `#[cfg]` the macro cannot decide counts as undecided.
    #[rstest]
    #[case::unknown("#[cfg(unix)]", true)]
    #[case::active("#[cfg(all())]", false)]
    #[case::inactive("#[cfg(any())]", false)]
    #[case::unknown_cfg_attr("#[cfg_attr(all(), cfg(unix))]", true)]
    #[case::no_cfg("#[derive(Debug)]", false)]
    fn undecided_cfg_is_only_an_unknown_predicate(#[case] attrs: &str, #[case] expected: bool) {
        let attrs = syn::parse::Parser::parse_str(syn::Attribute::parse_outer, attrs).unwrap();
        assert_eq!(undecided_cfg(&attrs), expected);
    }

    #[rstest]
    #[case::cfg_false("#[cfg(any())]", true)]
    #[case::cfg_true("#[cfg(all())]", false)]
    #[case::cfg_attr_false("#[cfg_attr(all(), cfg(any()))]", true)]
    #[case::cfg_attr_true("#[cfg_attr(all(), cfg(all()))]", false)]
    #[case::cfg_attr_unknown_predicate("#[cfg_attr(unix, cfg(any()))]", false)]
    #[case::cfg_attr_without_cfg("#[cfg_attr(all(), derive(Debug))]", false)]
    #[case::cfg_attr_false_among_active("#[cfg(all())] #[cfg_attr(all(), cfg(any()))]", true)]
    fn compiled_out_includes_cfg_attr_cfgs(#[case] attrs: &str, #[case] expected: bool) {
        let attrs = syn::parse::Parser::parse_str(syn::Attribute::parse_outer, attrs).unwrap();
        assert_eq!(compiled_out(&attrs), expected);
    }

    #[test]
    fn literal_cfg_is_evaluated() {
        assert!(statically_inactive(&[syn::parse_quote!(#[cfg(false)])]));
        assert!(!statically_inactive(&[syn::parse_quote!(#[cfg(true)])]));
    }

    #[test]
    fn unparseable_list_is_unknown() {
        let predicate: Predicate = syn::parse_str("any(= 1)").unwrap();
        assert_eq!(eval(&predicate, None, None), None);
    }

    #[test]
    fn features_are_known_only_inside_rustc() {
        let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[cfg(feature = "pg")])];
        let _outside = crate::env_access::test_env::set_var(
            crate::env_access::COMPILER_ARGS_KEY,
            "target/debug/deps/tests",
        );
        assert_eq!(enabled_features(), None);
        assert!(!statically_inactive(&attrs));
        let _rustc = crate::env_access::test_env::set_var(
            crate::env_access::COMPILER_ARGS_KEY,
            "rustc\n--crate-name\napp\n--cfg\nfeature=\"orm\"",
        );
        assert_eq!(enabled_features(), Some(vec!["orm".to_string()]));
        assert!(statically_inactive(&attrs));
        // Not a `cfg`, or a predicate that does not parse: kept.
        let kept: Vec<syn::Attribute> = vec![
            syn::parse_quote!(#[doc = "x"]),
            syn::parse_quote!(#[cfg(= 1)]),
        ];
        assert!(!statically_inactive(&kept));
    }

    /// R80-SMB0-L1: an attributed expression honours its `cfg`; a variant that
    /// carries no attributes (`Verbatim`) is never compiled out.
    #[rstest]
    #[case::disabled_block(syn::parse_quote!(#[cfg(any())] {}), true)]
    #[case::enabled_block(syn::parse_quote!(#[cfg(all())] {}), false)]
    #[case::verbatim(syn::Expr::Verbatim(quote::quote!(x)), false)]
    fn expression_cfg_is_read_from_its_own_attributes(
        #[case] expr: syn::Expr,
        #[case] expected: bool,
    ) {
        assert_eq!(expr_compiled_out(&expr), expected);
    }
}
