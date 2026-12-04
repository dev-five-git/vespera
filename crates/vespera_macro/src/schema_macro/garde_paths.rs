//! `#[garde(..)]` rules re-rooted at the source module: `schema_type!`
//! emits the DTO at its call site, where a `custom(check_name)` validator,
//! a container `context(Ctx)` type or a constant / static an expression
//! argument names (`length(max = MAX_NAME)`, `pattern(EMAIL_RE)`,
//! `if(cond = ..)`) of the source module does not resolve (E0425 / E0412). Paths the source module neither defines nor
//! imports are kept as written, like the re-rooted serde paths.

use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;

use super::module_scope::Namespace;
use super::transformation::reroot_syn_path as shared_reroot;

/// One garde rule: `name`, `name(..)` or `name = expr` (`if` is a keyword,
/// so the list is not parsed as `syn::Meta`).
enum Rule {
    Bare(syn::Ident),
    List(syn::Ident, TokenStream),
    Value(syn::Ident, syn::Expr),
}

impl syn::parse::Parse for Rule {
    fn parse(input: syn::parse::ParseStream<'_>) -> syn::Result<Self> {
        let name = syn::Ident::parse_any(input)?;
        if input.peek(syn::token::Paren) {
            let content;
            syn::parenthesized!(content in input);
            return Ok(Self::List(name, content.parse()?));
        }
        if input.parse::<Option<syn::Token![=]>>()?.is_some() {
            return Ok(Self::Value(name, input.parse()?));
        }
        Ok(Self::Bare(name))
    }
}

impl ToTokens for Rule {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        tokens.extend(match self {
            Self::Bare(name) => quote!(#name),
            Self::List(name, args) => quote!(#name(#args)),
            Self::Value(name, value) => quote!(#name = #value),
        });
    }
}

type Rules = Punctuated<Rule, syn::Token![,]>;

impl Rule {
    fn name(&self) -> String {
        match self {
            Self::Bare(name) | Self::List(name, _) | Self::Value(name, _) => name.to_string(),
        }
    }
}

/// The rules of a `garde(..)` meta (`None` when it is not a rule list).
fn meta_rules(meta: &syn::Meta) -> Option<Rules> {
    let list = meta.require_list().ok()?;
    syn::parse::Parser::parse2(Rules::parse_terminated, list.tokens.clone()).ok()
}

/// Whether a `garde(..)` meta sets `skip` (no rule may join it) or `dive`
/// (garde rejects it next to `inner(..)`): a field `partial` wraps in
/// `Option` then keeps its rules as written.
pub fn garde_meta_pins_rules(meta: &syn::Meta) -> bool {
    meta_rules(meta).is_some_and(|rules| {
        rules
            .iter()
            .any(|rule| matches!(rule.name().as_str(), "skip" | "dive"))
    })
}

/// A `garde(..)` meta of a field `partial` wraps in `Option`: its rules
/// move into `inner(..)`, which garde applies to the `Some` value — so
/// `custom(..)` still gets the source's `&T` (it got `&Option<T>`, E0308)
/// and a source `inner(..)` still checks the elements (it checked the
/// `Option`'s value). The field-level settings (`adapt`, `rename`, `code`)
/// stay outside, and so does a `matches(other)` whose `other` is wrapped
/// too (`wrapped`): both `Option`s then compare. A meta that is not a rule
/// list is kept as written.
pub fn option_wrap_garde_meta(meta: &syn::Meta, wrapped: &dyn Fn(&str) -> bool) -> syn::Meta {
    let Some(rules) = meta_rules(meta) else {
        return meta.clone();
    };
    let (outer, inner): (Vec<Rule>, Vec<Rule>) = rules.into_iter().partition(|rule| match rule {
        Rule::List(name, args) if name == "matches" => syn::parse2::<syn::Ident>(args.clone())
            .is_ok_and(|other| wrapped(&other.unraw().to_string())),
        _ => matches!(rule.name().as_str(), "adapt" | "rename" | "code"),
    });
    let inner = (!inner.is_empty()).then(|| quote!(inner(#(#inner),*)));
    let path = meta.path();
    let rules = outer.iter().map(ToTokens::to_token_stream).chain(inner);
    syn::parse_quote!(#path(#(#rules),*))
}

/// A `garde(..)` meta (the attribute's, or one inside a `cfg_attr`) with the
/// source module's paths re-rooted at `module_path`.
pub fn reroot_garde_meta(meta: &syn::Meta, module_path: &[String]) -> syn::Meta {
    match meta {
        syn::Meta::List(list) => reroot_rules(list.tokens.clone(), module_path).map_or_else(
            || meta.clone(),
            |rules| {
                let path = &list.path;
                syn::parse_quote!(#path(#rules))
            },
        ),
        _ => meta.clone(),
    }
}

/// [`reroot_garde_meta`] for a whole `#[garde(..)]` attribute.
pub fn reroot_garde_attr(attr: &syn::Attribute, module_path: &[String]) -> syn::Attribute {
    let meta = reroot_garde_meta(&attr.meta, module_path);
    syn::parse_quote!(#[#meta])
}

/// `ty` with every path it names (its own and its generic arguments') re-rooted
/// at `module_path`: a `value_type = Vec<Wire>` of the source module names
/// `Wire` where the call site cannot see it (SM35-3-M1).
pub fn reroot_type(ty: &mut syn::Type, module_path: &[String]) {
    syn::visit_mut::VisitMut::visit_type_mut(&mut RerootType(module_path), ty);
}

/// The [`reroot_type`] walker.
struct RerootType<'a>(&'a [String]);

impl syn::visit_mut::VisitMut for RerootType<'_> {
    fn visit_type_path_mut(&mut self, node: &mut syn::TypePath) {
        if node.qself.is_none() {
            reroot_syn_path(&mut node.path, self.0, Namespace::Type);
        }
        syn::visit_mut::visit_type_path_mut(self, node);
    }
}

/// A rule list re-rooted (`None` when it is not one).
fn reroot_rules(tokens: TokenStream, module_path: &[String]) -> Option<TokenStream> {
    let rules = syn::parse::Parser::parse2(Rules::parse_terminated, tokens).ok()?;
    let rules = rules.into_iter().map(|rule| reroot_rule(rule, module_path));
    Some(quote!(#(#rules),*))
}

/// One rule: `custom(..)` / `pattern(..)` / `contains(..)` / `prefix(..)` /
/// `suffix(..)` re-root the paths of their expression, `context(Ctx)` /
/// `context(Ctx as ctx)` re-roots `Ctx`, a `key = expr` argument (`min =
/// MAX`, `cond = ..`) its expression, and any other list (`length(..)`,
/// `range(..)`, `inner(..)`, `if(..)`) is walked; a list that is none of
/// these stays as written.
fn reroot_rule(rule: Rule, module_path: &[String]) -> Rule {
    match rule {
        Rule::Value(name, mut value) => {
            reroot_expr(&mut value, module_path);
            Rule::Value(name, value)
        }
        Rule::List(name, args) => {
            let rerooted = match name.to_string().as_str() {
                "custom" | "pattern" | "contains" | "prefix" | "suffix" => {
                    syn::parse2::<syn::Expr>(args.clone()).ok().map(|mut expr| {
                        reroot_expr(&mut expr, module_path);
                        expr.into_token_stream()
                    })
                }
                // `adapt(path)` names a module (or item) of the source module,
                // a path like `custom`'s function (R27-SM2-L2).
                "adapt" => syn::parse2::<syn::Path>(args.clone()).ok().map(|mut path| {
                    reroot_syn_path(&mut path, module_path, Namespace::Type);
                    path.into_token_stream()
                }),
                "context" => syn::parse::Parser::parse2(parse_context, args.clone())
                    .ok()
                    .map(|(mut ty, binding)| {
                        if let syn::Type::Path(type_path) = &mut ty
                            && type_path.qself.is_none()
                        {
                            reroot_syn_path(&mut type_path.path, module_path, Namespace::Type);
                        }
                        let binding = binding.map(|name| quote!(as #name));
                        quote!(#ty #binding)
                    }),
                _ => reroot_rules(args.clone(), module_path),
            };
            Rule::List(name, rerooted.unwrap_or(args))
        }
        Rule::Bare(name) => Rule::Bare(name),
    }
}

/// `Ctx` or `Ctx as name`.
fn parse_context(
    input: syn::parse::ParseStream<'_>,
) -> syn::Result<(syn::Type, Option<syn::Ident>)> {
    let ty: syn::Type = input.parse()?;
    let binding = if input.parse::<Option<syn::Token![as]>>()?.is_some() {
        Some(input.parse()?)
    } else {
        None
    };
    Ok((ty, binding))
}

/// The paths of `expr` resolved in `module_path` (`f` / `f(args)` of a
/// `custom(..)`, a `MAX` / `EMAIL_RE` constant) wherever they sit: calls,
/// operators, casts (`MAX as usize`), indexing, arrays, tuples, ranges,
/// blocks. `self` (the validated value) and closures stay as written; a
/// `Self::..` was already spelled with the source's name
/// ([`super::transformation::name_self_in_paths`]).
fn reroot_expr(expr: &mut syn::Expr, module_path: &[String]) {
    syn::visit_mut::VisitMut::visit_expr_mut(&mut RerootExpr(module_path), expr);
}

/// The [`reroot_expr`] walker.
struct RerootExpr<'a>(&'a [String]);

impl syn::visit_mut::VisitMut for RerootExpr<'_> {
    fn visit_expr_mut(&mut self, expr: &mut syn::Expr) {
        match expr {
            syn::Expr::Path(path) => match &mut path.qself {
                Some(qself) => reroot_qself(qself, &mut path.path, self.0),
                None if !path.path.is_ident("self") => {
                    reroot_syn_path(&mut path.path, self.0, Namespace::Value);
                }
                None => {}
            },
            syn::Expr::Closure(_) => {}
            _ => syn::visit_mut::visit_expr_mut(self, expr),
        }
    }

    /// A macro's argument tokens are not visited by syn's default walker, so
    /// `vec![MAX_NAME]` / `format!("{}", PREFIX)` kept a bare const name the
    /// call site cannot resolve (R84-SM2B-L1). The arguments are re-rooted
    /// when they parse as a comma list (`vec![a, b]`, `format!(..)`) or as
    /// an array repeat (`vec![x; n]`); other tokens stay as written.
    fn visit_macro_mut(&mut self, mac: &mut syn::Macro) {
        let list = syn::parse::Parser::parse2(
            Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated,
            mac.tokens.clone(),
        );
        if let Ok(mut args) = list {
            for arg in &mut args {
                self.visit_expr_mut(arg);
            }
            mac.tokens = args.to_token_stream();
            return;
        }
        let repeat = syn::parse::Parser::parse2(
            |input: syn::parse::ParseStream<'_>| {
                let value: syn::Expr = input.parse()?;
                input.parse::<syn::Token![;]>()?;
                let count: syn::Expr = input.parse()?;
                Ok((value, count))
            },
            mac.tokens.clone(),
        );
        if let Ok((mut value, mut count)) = repeat {
            self.visit_expr_mut(&mut value);
            self.visit_expr_mut(&mut count);
            mac.tokens = quote!(#value ; #count);
        }
    }
}

/// A qualified path `<T as Trait>::f` (or `<T>::f`, `position` 0): `T` (a
/// type) and `Trait` (a type path) re-rooted at `module_path`, the member
/// `f` kept (R81-SM4-L1: the call site cannot see the source's `super::T`).
fn reroot_qself(qself: &mut syn::QSelf, path: &mut syn::Path, module_path: &[String]) {
    reroot_type(&mut qself.ty, module_path);
    if qself.position == 0 {
        return;
    }
    let mut segments: Vec<syn::PathSegment> =
        std::mem::take(&mut path.segments).into_iter().collect();
    let member = segments.split_off(qself.position);
    let mut trait_path = syn::Path {
        leading_colon: path.leading_colon,
        segments: segments.into_iter().collect(),
    };
    reroot_syn_path(&mut trait_path, module_path, Namespace::Type);
    qself.position = trait_path.segments.len();
    trait_path.segments.extend(member);
    *path = trait_path;
}

/// `path` resolved in `module_path` (its last segment in `ns`), when the
/// module knows it.
fn reroot_syn_path(path: &mut syn::Path, module_path: &[String], ns: Namespace) {
    if let Some(rerooted) = shared_reroot(path, module_path, ns) {
        *path = rerooted;
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// `crate::models::user` defines `check_name` / `Ctx` and imports
    /// `crate::util::{make_check, Check}`; `crate::models` defines `Limits`
    /// (`super::Limits`); `std_fn` is unknown there.
    fn garde_crate() -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("models")).unwrap();
        std::fs::write(src.join("lib.rs"), "pub mod models; pub mod util;").unwrap();
        std::fs::write(src.join("models.rs"), "pub mod user; pub struct Limits;").unwrap();
        std::fs::write(
            src.join("util.rs"),
            "pub fn make_check() {} pub trait Check {}",
        )
        .unwrap();
        std::fs::write(
            src.join("models").join("user.rs"),
            "use crate::util::{make_check, Check}; fn check_name() {} pub struct Ctx; \
             pub const MAX_NAME: usize = 50; static EMAIL_RE: u8 = 0; \
             pub mod checks { pub fn apply() {} }",
        )
        .unwrap();
        let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        super::super::file_cache::bump_epoch();
        (dir, guard)
    }

    #[rstest]
    #[case::custom_fn(
        "#[garde(length(min = 1), custom(check_name))]",
        "# [garde (length (min = 1) , custom (crate :: models :: user :: check_name))]"
    )]
    #[case::custom_call(
        "#[garde(custom(make_check(&self.other)))]",
        "# [garde (custom (crate :: util :: make_check (& self . other)))]"
    )]
    #[case::nested_inner(
        "#[garde(inner(custom(check_name)))]",
        "# [garde (inner (custom (crate :: models :: user :: check_name)))]"
    )]
    #[case::context(
        "#[garde(context(Ctx))]",
        "# [garde (context (crate :: models :: user :: Ctx))]"
    )]
    #[case::context_binding(
        "#[garde(context(Ctx as ctx))]",
        "# [garde (context (crate :: models :: user :: Ctx as ctx))]"
    )]
    #[case::adapt_module(
        "#[garde(adapt(checks), length(min = 1))]",
        "# [garde (adapt (crate :: models :: user :: checks) , length (min = 1))]"
    )]
    #[case::unknown_kept("#[garde(custom(std_fn))]", "# [garde (custom (std_fn))]")]
    #[case::closure_kept(
        "#[garde(custom(|v: &str, _| Ok(())))]",
        "# [garde (custom (| v : & str , _ | Ok (())))]"
    )]
    #[case::generic_context(
        "#[garde(context(Ctx<u8>))]",
        "# [garde (context (crate :: models :: user :: Ctx < u8 >))]"
    )]
    #[case::cast(
        "#[garde(length(max = MAX_NAME as usize))]",
        "# [garde (length (max = crate :: models :: user :: MAX_NAME as usize))]"
    )]
    #[case::index_array_tuple(
        "#[garde(custom(make_check([MAX_NAME][0], (MAX_NAME, 1), MAX_NAME..)))]",
        "# [garde (custom (crate :: util :: make_check ([crate :: models :: user :: MAX_NAME] [0] , (crate :: models :: user :: MAX_NAME , 1) , crate :: models :: user :: MAX_NAME ..)))]"
    )]
    #[case::block(
        "#[garde(range(max = { MAX_NAME }))]",
        "# [garde (range (max = { crate :: models :: user :: MAX_NAME }))]"
    )]
    #[case::generic_fn(
        "#[garde(custom(Ctx::<u8>::check))]",
        "# [garde (custom (crate :: models :: user :: Ctx :: < u8 > :: check))]"
    )]
    #[case::qself_trait(
        "#[garde(custom(<super::Limits as Check>::check))]",
        "# [garde (custom (< crate :: models :: Limits as crate :: util :: Check > :: check))]"
    )]
    #[case::qself_bare_type(
        "#[garde(custom(<super::Limits>::check))]",
        "# [garde (custom (< crate :: models :: Limits > :: check))]"
    )]
    #[case::qself_unknown_kept(
        "#[garde(custom(<std_ty as std_tr>::f))]",
        "# [garde (custom (< std_ty as std_tr > :: f))]"
    )]
    #[case::non_meta_list_kept(
        r#"#[garde(pattern(r"^a"), skip)]"#,
        "# [garde (pattern (r\"^a\") , skip)]"
    )]
    #[case::unparseable_kept("#[garde(= 1)]", "# [garde (= 1)]")]
    #[case::bad_custom_kept("#[garde(custom(,))]", "# [garde (custom (,))]")]
    #[case::bad_context_kept("#[garde(context(Ctx as))]", "# [garde (context (Ctx as))]")]
    #[case::path_attr_kept("#[garde]", "# [garde]")]
    #[case::length_const(
        "#[garde(length(min = 1, max = MAX_NAME))]",
        "# [garde (length (min = 1 , max = crate :: models :: user :: MAX_NAME))]"
    )]
    #[case::range_expr(
        "#[garde(range(max = MAX_NAME * 2 + (-MAX_NAME)))]",
        "# [garde (range (max = crate :: models :: user :: MAX_NAME * 2 + (- crate :: models :: user :: MAX_NAME)))]"
    )]
    #[case::pattern_static(
        "#[garde(pattern(EMAIL_RE))]",
        "# [garde (pattern (crate :: models :: user :: EMAIL_RE))]"
    )]
    #[case::pattern_deref(
        "#[garde(pattern(&*EMAIL_RE))]",
        "# [garde (pattern (& * crate :: models :: user :: EMAIL_RE))]"
    )]
    #[case::contains_method(
        "#[garde(contains(EMAIL_RE.to_string()), prefix(\"a\"), suffix(Ctx::x()))]",
        "# [garde (contains (crate :: models :: user :: EMAIL_RE . to_string ()) , prefix (\"a\") , suffix (crate :: models :: user :: Ctx :: x ()))]"
    )]
    #[case::if_cond(
        "#[garde(if(cond = self.n > MAX_NAME, length(max = MAX_NAME)))]",
        "# [garde (if (cond = self . n > crate :: models :: user :: MAX_NAME , length (max = crate :: models :: user :: MAX_NAME)))]"
    )]
    #[case::custom_const_arg(
        "#[garde(custom(make_check(MAX_NAME, Self::X, self)))]",
        "# [garde (custom (crate :: util :: make_check (crate :: models :: user :: MAX_NAME , Self :: X , self)))]"
    )]
    #[case::vec_macro_const(
        "#[garde(custom(make_check(vec![MAX_NAME])))]",
        "# [garde (custom (crate :: util :: make_check (vec ! [crate :: models :: user :: MAX_NAME])))]"
    )]
    #[case::format_macro_const(
        r#"#[garde(custom(make_check(format!("{}", MAX_NAME))))]"#,
        r#"# [garde (custom (crate :: util :: make_check (format ! ("{}" , crate :: models :: user :: MAX_NAME))))]"#
    )]
    #[case::vec_repeat_const(
        "#[garde(custom(make_check(vec![MAX_NAME; 3])))]",
        "# [garde (custom (crate :: util :: make_check (vec ! [crate :: models :: user :: MAX_NAME ; 3])))]"
    )]
    #[case::unparseable_macro_kept(
        "#[garde(custom(make_check(vec![MAX_NAME 1])))]",
        "# [garde (custom (crate :: util :: make_check (vec ! [MAX_NAME 1])))]"
    )]
    #[case::bad_pattern_kept("#[garde(pattern(,))]", "# [garde (pattern (,))]")]
    #[case::bad_list_kept("#[garde(length(min 1))]", "# [garde (length (min 1))]")]
    #[case::literal_kept(
        "#[garde(length(max = 5), dive, matches(other))]",
        "# [garde (length (max = 5) , dive , matches (other))]"
    )]
    fn reroots_custom_and_context(#[case] attr: &str, #[case] expected: &str) {
        let (_dir, _guard) = garde_crate();
        let attr = syn::parse_str::<syn::DeriveInput>(&format!("{attr} struct S;"))
            .unwrap()
            .attrs
            .remove(0);
        let module = ["crate", "models", "user"].map(String::from);
        let rerooted = reroot_garde_attr(&attr, &module);
        assert_eq!(quote!(#rerooted).to_string(), expected);
    }
}
