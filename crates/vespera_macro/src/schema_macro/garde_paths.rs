//! `#[garde(..)]` rules re-rooted at the source module: `schema_type!`
//! emits the DTO at its call site, where a `custom(check_name)` validator,
//! a container `context(Ctx)` type or a constant / static an expression
//! argument names (`length(max = MAX_NAME)`, `pattern(EMAIL_RE)`,
//! `if(cond = ..)`) of the source module does not resolve (E0425 / E0412). Paths the source module neither defines nor
//! imports are kept as written, like the re-rooted serde paths.

use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, quote};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;

use super::cfg_eval::{cfg_attr_metas, statically_false};
use super::module_scope::{Namespace, path_readable_from};
use super::transformation::reroot_syn_path as shared_reroot;
use crate::parser::strip_raw_prefix_owned;

/// The re-rooting state of one `#[garde(..)]` attribute: `module` is the
/// source module the paths resolve in. `call_site` (when known) is the module
/// the DTO is emitted in: the first rerooted path that call site cannot read
/// (a private item of `module`, E0603 there) is recorded as written in
/// `unreadable`.
struct Reroot {
    module: Vec<String>,
    call_site: Option<Vec<String>>,
    unreadable: Option<String>,
}

impl Reroot {
    fn new(module: &[String], call_site: Option<&[String]>) -> Self {
        Self {
            module: module.to_vec(),
            call_site: call_site.map(<[String]>::to_vec),
            unreadable: None,
        }
    }

    /// Records `written` (as the source spelled it) when `rerooted`, the item
    /// it resolved to in `ns`, is not readable from the call site.
    fn check(&mut self, written: &syn::Path, rerooted: &syn::Path, ns: Namespace) {
        let names: Vec<String> = rerooted
            .segments
            .iter()
            .map(|segment| strip_raw_prefix_owned(segment.ident.to_string()))
            .collect();
        if self.unreadable.is_none() && !path_readable_from(&names, ns, self.call_site.as_deref()) {
            let written: Vec<String> = written
                .segments
                .iter()
                .map(|segment| strip_raw_prefix_owned(segment.ident.to_string()))
                .collect();
            self.unreadable = Some(written.join("::"));
        }
    }
}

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
    reroot_garde_meta_in(meta, &mut Reroot::new(module_path, None))
}

fn reroot_garde_meta_in(meta: &syn::Meta, ctx: &mut Reroot) -> syn::Meta {
    match meta {
        syn::Meta::List(list) => reroot_rules(list.tokens.clone(), ctx).map_or_else(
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

/// The first garde rule path of `attrs` (the plain `#[garde(..)]`s, and with
/// `conditional` the `cfg_attr` ones unless statically false) naming an item
/// of `module_path` the call site cannot read: the DTO carrying the attribute
/// is emitted there, where a private `check_name` is `E0603`. `None` for a
/// closure or an unknown name, which stay as written (documented).
pub fn unreadable_garde_path(
    attrs: &[syn::Attribute],
    module_path: &[String],
    call_site: Option<&[String]>,
    conditional: bool,
) -> Option<syn::Error> {
    let plain = attrs
        .iter()
        .filter(|attr| attr.path().is_ident("garde"))
        .map(|attr| attr.meta.clone());
    let conditional_metas = cfg_attr_metas(attrs)
        .into_iter()
        .filter(|(predicate, meta)| {
            conditional && !statically_false(predicate) && meta.path().is_ident("garde")
        })
        .map(|(_, meta)| meta);
    plain.chain(conditional_metas).find_map(|meta| {
        let mut ctx = Reroot::new(module_path, call_site);
        reroot_garde_meta_in(&meta, &mut ctx);
        ctx.unreadable.map(|name| {
            syn::Error::new_spanned(
                &meta,
                format!(
                    "garde path `{name}` names an item private to its module: make it `pub(crate)`, or declare the DTO in that module"
                ),
            )
        })
    })
}

/// `ty` with every path it names (its own and its generic arguments') re-rooted
/// at `module_path`: a `value_type = Vec<Wire>` of the source module names
/// `Wire` where the call site cannot see it (SM35-3-M1).
pub fn reroot_type(ty: &mut syn::Type, module_path: &[String]) {
    reroot_type_in(ty, &mut Reroot::new(module_path, None));
}

fn reroot_type_in(ty: &mut syn::Type, ctx: &mut Reroot) {
    syn::visit_mut::VisitMut::visit_type_mut(&mut RerootType(ctx), ty);
}

/// The [`reroot_type`] walker.
struct RerootType<'a>(&'a mut Reroot);

impl syn::visit_mut::VisitMut for RerootType<'_> {
    fn visit_type_path_mut(&mut self, node: &mut syn::TypePath) {
        if node.qself.is_none() {
            reroot_syn_path(&mut node.path, self.0, Namespace::Type);
        }
        syn::visit_mut::visit_type_path_mut(self, node);
    }
}

/// A rule list re-rooted (`None` when it is not one).
fn reroot_rules(tokens: TokenStream, ctx: &mut Reroot) -> Option<TokenStream> {
    let rules = syn::parse::Parser::parse2(Rules::parse_terminated, tokens).ok()?;
    let rules = rules.into_iter().map(|rule| reroot_rule(rule, ctx));
    Some(quote!(#(#rules),*))
}

/// One rule: `custom(..)` / `pattern(..)` / `contains(..)` / `prefix(..)` /
/// `suffix(..)` re-root the paths of their expression, `context(Ctx)` /
/// `context(Ctx as ctx)` re-roots `Ctx`, a `key = expr` argument (`min =
/// MAX`, `cond = ..`) its expression, and any other list (`length(..)`,
/// `range(..)`, `inner(..)`, `if(..)`) is walked; a list that is none of
/// these stays as written.
fn reroot_rule(rule: Rule, ctx: &mut Reroot) -> Rule {
    match rule {
        Rule::Value(name, mut value) => {
            reroot_expr(&mut value, ctx);
            Rule::Value(name, value)
        }
        Rule::List(name, args) => {
            let rerooted = match name.to_string().as_str() {
                "custom" | "pattern" | "contains" | "prefix" | "suffix" => {
                    syn::parse2::<syn::Expr>(args.clone()).ok().map(|mut expr| {
                        reroot_expr(&mut expr, ctx);
                        expr.into_token_stream()
                    })
                }
                // `adapt(path)` names a module (or item) of the source module,
                // a path like `custom`'s function (R27-SM2-L2).
                "adapt" => syn::parse2::<syn::Path>(args.clone()).ok().map(|mut path| {
                    reroot_syn_path(&mut path, ctx, Namespace::Type);
                    path.into_token_stream()
                }),
                "context" => syn::parse::Parser::parse2(parse_context, args.clone())
                    .ok()
                    .map(|(mut ty, binding)| {
                        if let syn::Type::Path(type_path) = &mut ty
                            && type_path.qself.is_none()
                        {
                            reroot_syn_path(&mut type_path.path, ctx, Namespace::Type);
                        }
                        let binding = binding.map(|name| quote!(as #name));
                        quote!(#ty #binding)
                    }),
                _ => reroot_rules(args.clone(), ctx),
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
fn reroot_expr(expr: &mut syn::Expr, ctx: &mut Reroot) {
    syn::visit_mut::VisitMut::visit_expr_mut(&mut RerootExpr(ctx, Vec::new()), expr);
}

/// The [`reroot_expr`] walker: the re-rooting context, and the names bound in
/// scope at the expression being walked (closure parameters, `let`, match arms,
/// `if let` / `while let`, `for`; a name in scope is a local, not a path of the
/// source module). Each binding ends with its own block, arm or branch.
struct RerootExpr<'a>(&'a mut Reroot, Vec<String>);

impl RerootExpr<'_> {
    /// Whether `path` is a single name a closure being walked binds.
    fn is_bound(&self, path: &syn::Path) -> bool {
        path.get_ident().is_some_and(|ident| {
            let ident = ident.unraw();
            self.1.iter().any(|name| ident == name.as_str())
        })
    }
}

/// The names `pat` binds, however nested the pattern is (tuple-struct, struct,
/// slice, or-patterns). Every `Pat::Ident` counts: syn reads a constant
/// pattern such as `MAX` as an identifier too, so it is taken as a binding.
/// Guard expressions are not walked (they name no binding). A walk over a
/// copy, so `pat` is not changed.
fn pat_bindings(pat: &syn::Pat) -> Vec<String> {
    struct Binders(Vec<String>);

    impl syn::visit_mut::VisitMut for Binders {
        fn visit_pat_ident_mut(&mut self, pat: &mut syn::PatIdent) {
            self.0.push(pat.ident.unraw().to_string());
            syn::visit_mut::visit_pat_ident_mut(self, pat);
        }

        fn visit_expr_mut(&mut self, _expr: &mut syn::Expr) {}
    }

    let mut copy = pat.clone();
    let mut binders = Binders(Vec::new());
    syn::visit_mut::VisitMut::visit_pat_mut(&mut binders, &mut copy);
    binders.0
}

impl syn::visit_mut::VisitMut for RerootExpr<'_> {
    fn visit_expr_mut(&mut self, expr: &mut syn::Expr) {
        match expr {
            syn::Expr::Path(path) => match &mut path.qself {
                Some(qself) => reroot_qself(qself, &mut path.path, self.0),
                None if !path.path.is_ident("self") && !self.is_bound(&path.path) => {
                    reroot_syn_path(&mut path.path, self.0, Namespace::Value);
                }
                None => {}
            },
            // The body names the source module's constants like any other
            // expression (`|v| v.len() <= MAX`); the parameters shadow the
            // names they bind for the body only.
            syn::Expr::Closure(closure) => {
                let depth = self.1.len();
                self.1.extend(closure.inputs.iter().flat_map(pat_bindings));
                syn::visit_mut::visit_expr_closure_mut(self, closure);
                self.1.truncate(depth);
            }
            _ => syn::visit_mut::visit_expr_mut(self, expr),
        }
    }

    /// A `let` binds its names for the rest of its block: its initialiser (and
    /// `else`) still sees the outer names.
    fn visit_block_mut(&mut self, block: &mut syn::Block) {
        let depth = self.1.len();
        for stmt in &mut block.stmts {
            if let syn::Stmt::Local(local) = stmt {
                syn::visit_mut::visit_local_mut(self, local);
                self.1.extend(pat_bindings(&local.pat));
            } else {
                syn::visit_mut::visit_stmt_mut(self, stmt);
            }
        }
        self.1.truncate(depth);
    }

    /// A match arm's pattern binds its names for its guard and body only.
    fn visit_arm_mut(&mut self, arm: &mut syn::Arm) {
        let depth = self.1.len();
        self.1.extend(pat_bindings(&arm.pat));
        syn::visit_mut::visit_arm_mut(self, arm);
        self.1.truncate(depth);
    }

    /// An `if let` binds its names in the then-branch only (`else` does not see
    /// them).
    fn visit_expr_if_mut(&mut self, expr: &mut syn::ExprIf) {
        let depth = self.1.len();
        syn::visit_mut::VisitMut::visit_expr_mut(self, &mut expr.cond);
        syn::visit_mut::VisitMut::visit_block_mut(self, &mut expr.then_branch);
        self.1.truncate(depth);
        if let Some((_, else_branch)) = &mut expr.else_branch {
            syn::visit_mut::VisitMut::visit_expr_mut(self, else_branch);
        }
    }

    /// The names of a `let` condition, after its scrutinee (the `if` / `while`
    /// that holds it scopes them).
    fn visit_expr_let_mut(&mut self, expr: &mut syn::ExprLet) {
        syn::visit_mut::visit_expr_let_mut(self, expr);
        self.1.extend(pat_bindings(&expr.pat));
    }

    /// A `while let` binds its names in its body only.
    fn visit_expr_while_mut(&mut self, expr: &mut syn::ExprWhile) {
        let depth = self.1.len();
        syn::visit_mut::VisitMut::visit_expr_mut(self, &mut expr.cond);
        syn::visit_mut::VisitMut::visit_block_mut(self, &mut expr.body);
        self.1.truncate(depth);
    }

    /// A `for` pattern binds its names in the body only (the iterated
    /// expression does not see them).
    fn visit_expr_for_loop_mut(&mut self, expr: &mut syn::ExprForLoop) {
        syn::visit_mut::VisitMut::visit_expr_mut(self, &mut expr.expr);
        let depth = self.1.len();
        syn::visit_mut::VisitMut::visit_pat_mut(self, &mut expr.pat);
        self.1.extend(pat_bindings(&expr.pat));
        syn::visit_mut::VisitMut::visit_block_mut(self, &mut expr.body);
        self.1.truncate(depth);
    }

    /// A type in the expression (`x as Wire`, `collect::<Vec<Wire>>()`) names a
    /// type of the source module like a type of a field does.
    fn visit_type_mut(&mut self, ty: &mut syn::Type) {
        syn::visit_mut::VisitMut::visit_type_mut(&mut RerootType(&mut *self.0), ty);
    }

    /// A struct-literal path (`Hidden { .. }`) names a type; the value paths
    /// are re-rooted in [`Self::visit_expr_mut`].
    fn visit_path_mut(&mut self, path: &mut syn::Path) {
        if !self.is_bound(path) {
            reroot_syn_path(path, &mut *self.0, Namespace::Type);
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
            let captures = format_captures(mac, &args);
            let mut named: Vec<String> = args.iter().filter_map(named_arg).collect();
            for arg in &mut args {
                self.visit_macro_arg(arg);
            }
            // `format!("{MAX_NAME}")` names its constant inside the literal: the
            // capture becomes an explicit `MAX_NAME = <re-rooted path>` argument
            // (the literal stays as written).
            for capture in captures {
                if named.contains(&capture) {
                    continue;
                }
                let ident = syn::Ident::new(&capture, Span::call_site());
                let path = syn::Path::from(ident.clone());
                if let Some(rerooted) = shared_reroot(&path, &self.0.module, Namespace::Value) {
                    self.0.check(&path, &rerooted, Namespace::Value);
                    args.push(syn::parse_quote!(#ident = #rerooted));
                    named.push(capture);
                }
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

impl RerootExpr<'_> {
    /// A macro argument: a `name = value` format argument keeps its name (a
    /// format argument, not a path of the source module) and re-roots its value.
    fn visit_macro_arg(&mut self, arg: &mut syn::Expr) {
        match arg {
            syn::Expr::Assign(assign) if ident_of(&assign.left).is_some() => {
                syn::visit_mut::VisitMut::visit_expr_mut(self, &mut assign.right);
            }
            _ => syn::visit_mut::VisitMut::visit_expr_mut(self, arg),
        }
    }
}

/// Macros whose first string-literal argument is a format string.
const FORMAT_MACROS: &[&str] = &[
    "format",
    "format_args",
    "print",
    "println",
    "eprint",
    "eprintln",
    "write",
    "writeln",
    "panic",
];

/// The implicit captures of a format macro's string literal (`{name}` /
/// `{name:spec}` / `{:width$}`), `None` for any other macro.
fn format_captures(mac: &syn::Macro, args: &Punctuated<syn::Expr, syn::Token![,]>) -> Vec<String> {
    let is_format = mac
        .path
        .segments
        .last()
        .is_some_and(|seg| FORMAT_MACROS.contains(&seg.ident.to_string().as_str()));
    let format = args.iter().find_map(|arg| match arg {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(lit),
            ..
        }) => Some(lit.value()),
        _ => None,
    });
    match format {
        Some(format) if is_format => implicit_captures(&format),
        _ => Vec::new(),
    }
}

/// The identifier a `name = value` format argument names.
fn named_arg(arg: &syn::Expr) -> Option<String> {
    match arg {
        syn::Expr::Assign(assign) => ident_of(&assign.left),
        _ => None,
    }
}

/// The single-identifier path `expr` is (`MAX` in `MAX as usize`'s operand).
fn ident_of(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Path(path) if path.qself.is_none() => {
            path.path.get_ident().map(ToString::to_string)
        }
        _ => None,
    }
}

/// The implicit named captures of a format string: `{name}` and
/// `{name:spec}` plus the `name$` width / precision references of a spec.
/// Escaped braces (`{{`), positional placeholders (`{}`, `{0}`) and
/// `name$` references to positions (`0$`) are not captures.
fn implicit_captures(format: &str) -> Vec<String> {
    let mut captures = Vec::new();
    let mut rest = format;
    while let Some(open) = rest.find('{') {
        rest = &rest[open + 1..];
        if let Some(escaped) = rest.strip_prefix('{') {
            rest = escaped;
            continue;
        }
        let Some(close) = rest.find('}') else {
            break;
        };
        let (placeholder, after) = rest.split_at(close);
        rest = &after[1..];
        let (arg, spec) = placeholder.split_once(':').unwrap_or((placeholder, ""));
        captures.extend(identifier(arg));
        // Every `$`-terminated word of the spec is a reference (`width$`).
        let mut parts: Vec<&str> = spec.split('$').collect();
        parts.pop();
        captures.extend(parts.into_iter().filter_map(|part| {
            identifier(
                part.rsplit(|c: char| !is_ident_char(c))
                    .next()
                    .unwrap_or_default(),
            )
        }));
    }
    captures
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `text` when it is a plain identifier (not a position like `0`).
fn identifier(text: &str) -> Option<String> {
    let starts = text.chars().next().is_some_and(|c| !c.is_ascii_digit());
    (starts && text.chars().all(is_ident_char)).then(|| text.to_string())
}

/// A qualified path `<T as Trait>::f` (or `<T>::f`, `position` 0): `T` (a
/// type) and `Trait` (a type path) re-rooted at `module_path`, the member
/// `f` kept (R81-SM4-L1: the call site cannot see the source's `super::T`).
fn reroot_qself(qself: &mut syn::QSelf, path: &mut syn::Path, ctx: &mut Reroot) {
    reroot_type_in(&mut qself.ty, ctx);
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
    reroot_syn_path(&mut trait_path, ctx, Namespace::Type);
    qself.position = trait_path.segments.len();
    trait_path.segments.extend(member);
    *path = trait_path;
}

/// `path` resolved in `module_path` (its last segment in `ns`), when the
/// module knows it.
fn reroot_syn_path(path: &mut syn::Path, ctx: &mut Reroot, ns: Namespace) {
    if let Some(rerooted) = shared_reroot(path, &ctx.module, ns) {
        ctx.check(path, &rerooted, ns);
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
             struct Hidden; pub(crate) fn crate_check() {} \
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
    // R89-SM2-L1: an implicit `{NAME}` capture is an argument of the source
    // module too; it becomes an explicit `NAME = path` argument.
    #[case::format_inline_capture(
        r#"#[garde(custom(make_check(format!("{MAX_NAME}"))))]"#,
        r#"# [garde (custom (crate :: util :: make_check (format ! ("{MAX_NAME}" , MAX_NAME = crate :: models :: user :: MAX_NAME))))]"#
    )]
    #[case::format_escaped_braces_kept(
        r#"#[garde(custom(make_check(format!("{{MAX_NAME}}"))))]"#,
        r#"# [garde (custom (crate :: util :: make_check (format ! ("{{MAX_NAME}}"))))]"#
    )]
    #[case::format_explicit_named_kept(
        r#"#[garde(custom(make_check(format!("{check_name}", check_name = MAX_NAME))))]"#,
        r#"# [garde (custom (crate :: util :: make_check (format ! ("{check_name}" , check_name = crate :: models :: user :: MAX_NAME))))]"#
    )]
    #[case::format_spec_width_capture(
        r#"#[garde(custom(make_check(format!("{}{:>MAX_NAME$}", MAX_NAME, 1))))]"#,
        r#"# [garde (custom (crate :: util :: make_check (format ! ("{}{:>MAX_NAME$}" , crate :: models :: user :: MAX_NAME , 1 , MAX_NAME = crate :: models :: user :: MAX_NAME))))]"#
    )]
    #[case::format_unknown_capture_kept(
        r#"#[garde(custom(make_check(format!("{nope}"))))]"#,
        r#"# [garde (custom (crate :: util :: make_check (format ! ("{nope}"))))]"#
    )]
    #[case::format_unclosed_brace_kept(
        r#"#[garde(custom(make_check(format!("{MAX_NAME"))))]"#,
        r#"# [garde (custom (crate :: util :: make_check (format ! ("{MAX_NAME"))))]"#
    )]
    #[case::format_non_path_named_arg_kept(
        r#"#[garde(custom(make_check(format!("{}", self.n = MAX_NAME))))]"#,
        r#"# [garde (custom (crate :: util :: make_check (format ! ("{}" , self . n = crate :: models :: user :: MAX_NAME))))]"#
    )]
    #[case::non_format_literal_kept(
        r#"#[garde(custom(make_check(vec!["{MAX_NAME}"])))]"#,
        r#"# [garde (custom (crate :: util :: make_check (vec ! ["{MAX_NAME}"])))]"#
    )]
    #[case::vec_repeat_const(
        "#[garde(custom(make_check(vec![MAX_NAME; 3])))]",
        "# [garde (custom (crate :: util :: make_check (vec ! [crate :: models :: user :: MAX_NAME ; 3])))]"
    )]
    #[case::closure_body_rerooted(
        "#[garde(custom(|v: &String, _: &()| v.len() <= MAX_NAME))]",
        "# [garde (custom (| v : & String , _ : & () | v . len () <= crate :: models :: user :: MAX_NAME))]"
    )]
    #[case::struct_literal_path_rerooted(
        "#[garde(custom(check(&Hidden {})))]",
        "# [garde (custom (check (& crate :: models :: user :: Hidden { })))]"
    )]
    #[case::cast_type_rerooted(
        "#[garde(custom(check(x as Hidden)))]",
        "# [garde (custom (check (x as crate :: models :: user :: Hidden)))]"
    )]
    #[case::closure_tuple_and_reference_parameters_shadow(
        "#[garde(custom(|(MAX_NAME, _): (usize, u8), &_: &u8| MAX_NAME > 0))]",
        "# [garde (custom (| (MAX_NAME , _) : (usize , u8) , & _ : & u8 | MAX_NAME > 0))]"
    )]
    #[case::closure_parameter_shadows_the_constant(
        "#[garde(custom(|MAX_NAME: &String, _: &()| MAX_NAME.len() > 0))]",
        "# [garde (custom (| MAX_NAME : & String , _ : & () | MAX_NAME . len () > 0))]"
    )]
    // A name a closure body binds with `let` / a tuple-struct parameter pattern
    // is a local, not the source module's `check_name` (round 2, R2-GARDE-1).
    #[case::closure_let_binding_shadows(
        "#[garde(custom(|v: &String, _: &()| { let check_name = 3usize; check_name > v.len() }))]",
        "# [garde (custom (| v : & String , _ : & () | { let check_name = 3usize ; check_name > v . len () }))]"
    )]
    #[case::closure_tuple_struct_parameter_shadows(
        "#[garde(custom(|Wrapper(check_name): &Wrapper| check_name > 0))]",
        "# [garde (custom (| Wrapper (check_name) : & Wrapper | check_name > 0))]"
    )]
    // Scope, not the whole closure: a name is a local only where Rust sees its
    // binding (round 2 bound closure-wide, so a use outside the scope was
    // left bare and broke the generated validator: round 3, R3-GARDE-1).
    #[case::let_scope_ends_with_its_block(
        "#[garde(custom(|v: &String| { let x = { let MAX_NAME = 3usize; MAX_NAME }; MAX_NAME > v.len() }))]",
        "# [garde (custom (| v : & String | { let x = { let MAX_NAME = 3usize ; MAX_NAME } ; crate :: models :: user :: MAX_NAME > v . len () }))]"
    )]
    #[case::let_initialiser_sees_the_outer_name(
        "#[garde(custom(|v: &usize| { let MAX_NAME = MAX_NAME + *v; MAX_NAME }))]",
        "# [garde (custom (| v : & usize | { let MAX_NAME = crate :: models :: user :: MAX_NAME + * v ; MAX_NAME }))]"
    )]
    #[case::if_let_binding_scopes_the_then_branch(
        "#[garde(custom(|v: &usize| { if let Some(MAX_NAME) = Some(*v) { 1 } else { MAX_NAME } }))]",
        "# [garde (custom (| v : & usize | { if let Some (MAX_NAME) = Some (* v) { 1 } else { crate :: models :: user :: MAX_NAME } }))]"
    )]
    #[case::match_arm_binding_scopes_the_arm(
        "#[garde(custom(|v: &usize| { match *v { MAX_NAME => 1, _ => MAX_NAME } }))]",
        "# [garde (custom (| v : & usize | { match * v { MAX_NAME => 1 , _ => crate :: models :: user :: MAX_NAME } }))]"
    )]
    #[case::match_guard_sees_the_arm_binding(
        "#[garde(custom(|v: &usize| { match *v { n if n > MAX_NAME => n, _ => MAX_NAME } }))]",
        "# [garde (custom (| v : & usize | { match * v { n if n > crate :: models :: user :: MAX_NAME => n , _ => crate :: models :: user :: MAX_NAME } }))]"
    )]
    #[case::for_binding_scopes_the_body(
        "#[garde(custom(|v: &Vec<usize>| { let mut t = 0; for MAX_NAME in v.iter() { t += MAX_NAME; } t + MAX_NAME }))]",
        "# [garde (custom (| v : & Vec < usize > | { let mut t = 0 ; for MAX_NAME in v . iter () { t += MAX_NAME ; } t + crate :: models :: user :: MAX_NAME }))]"
    )]
    #[case::while_let_binding_scopes_the_body(
        "#[garde(custom(|v: &Vec<usize>| { let mut it = v.iter(); while let Some(MAX_NAME) = it.next() { } MAX_NAME }))]",
        "# [garde (custom (| v : & Vec < usize > | { let mut it = v . iter () ; while let Some (MAX_NAME) = it . next () { } crate :: models :: user :: MAX_NAME }))]"
    )]
    #[case::if_condition_path_rerooted(
        "#[garde(custom(|v: &usize| if MAX_NAME > 0 { MAX_NAME } else { 0 }))]",
        "# [garde (custom (| v : & usize | if crate :: models :: user :: MAX_NAME > 0 { crate :: models :: user :: MAX_NAME } else { 0 }))]"
    )]
    #[case::inner_closure_parameter_shadows_only_its_body(
        "#[garde(custom(|v: &usize| { let w = |MAX_NAME: usize| MAX_NAME; w(1) + MAX_NAME }))]",
        "# [garde (custom (| v : & usize | { let w = | MAX_NAME : usize | MAX_NAME ; w (1) + crate :: models :: user :: MAX_NAME }))]"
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

    /// SM2-2-M1: `custom(check_name)` names the private `check_name` of
    /// `crate::models::user`: a DTO emitted in another module is refused (its
    /// `impl Validate` would be E0603), one in the source module is not. A
    /// `pub(crate)` item, an unknown name and a closure are never refused.
    #[rstest]
    #[case::private_fn_elsewhere(
        "#[garde(custom(check_name))]",
        Some("crate::routes"),
        Some("check_name")
    )]
    #[case::private_fn_same_module(
        "#[garde(custom(check_name))]",
        Some("crate::models::user"),
        None
    )]
    #[case::pub_crate_fn_elsewhere("#[garde(custom(crate_check))]", Some("crate::routes"), None)]
    #[case::private_static_pattern(
        "#[garde(pattern(EMAIL_RE))]",
        Some("crate::routes"),
        Some("EMAIL_RE")
    )]
    #[case::private_struct_context(
        "#[garde(context(Hidden))]",
        Some("crate::routes"),
        Some("Hidden")
    )]
    #[case::private_path_in_macro(
        r#"#[garde(custom(make_check(format!("{}", EMAIL_RE))))]"#,
        Some("crate::routes"),
        Some("EMAIL_RE")
    )]
    #[case::public_const_elsewhere("#[garde(length(max = MAX_NAME))]", Some("crate::routes"), None)]
    #[case::unknown_kept("#[garde(custom(std_fn))]", Some("crate::routes"), None)]
    #[case::closure_kept("#[garde(custom(|v: &str, _| Ok(())))]", Some("crate::routes"), None)]
    #[case::unknown_call_site("#[garde(custom(check_name))]", None, None)]
    fn refuses_private_garde_paths(
        #[case] attr: &str,
        #[case] call_site: Option<&str>,
        #[case] refused: Option<&str>,
    ) {
        let (_dir, _guard) = garde_crate();
        let attrs = syn::parse_str::<syn::DeriveInput>(&format!("{attr} struct S;"))
            .unwrap()
            .attrs;
        let module = ["crate", "models", "user"].map(String::from);
        let call_site: Option<Vec<String>> =
            call_site.map(|site| site.split("::").map(String::from).collect());
        let error = unreadable_garde_path(&attrs, &module, call_site.as_deref(), true);
        assert_eq!(
            error.map(|error| error.to_string()),
            refused.map(|name| format!(
                "garde path `{name}` names an item private to its module: make it `pub(crate)`, or declare the DTO in that module"
            ))
        );
    }

    /// A `cfg_attr` garde rule counts only when `conditional` (the container
    /// emits no `cfg_attr` garde item) and its predicate is not statically false.
    #[rstest]
    #[case::plain_only(false, false)]
    #[case::conditional_refused(true, true)]
    fn cfg_attr_garde_path_follows_the_conditional_flag(
        #[case] conditional: bool,
        #[case] refused: bool,
    ) {
        let (_dir, _guard) = garde_crate();
        let attrs = syn::parse_str::<syn::DeriveInput>(
            "#[cfg_attr(unix, garde(custom(check_name)))] struct S;",
        )
        .unwrap()
        .attrs;
        let module = ["crate", "models", "user"].map(String::from);
        let call_site = ["crate", "routes"].map(String::from);
        let error = unreadable_garde_path(&attrs, &module, Some(&call_site), conditional);
        assert_eq!(error.is_some(), refused);
    }
}
