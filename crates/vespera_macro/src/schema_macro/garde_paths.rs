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
use super::module_scope::{Namespace, module_scope, path_readable_from};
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
    syn::visit_mut::VisitMut::visit_type_mut(&mut RerootType(ctx, &[]), ty);
}

/// The [`reroot_type`] walker; `locals` are the names a block of the
/// expression declares (a struct or alias declared there is not a path of the
/// source module).
struct RerootType<'a, 'b>(&'a mut Reroot, &'b [String]);

impl syn::visit_mut::VisitMut for RerootType<'_, '_> {
    fn visit_type_path_mut(&mut self, node: &mut syn::TypePath) {
        let local = node
            .path
            .get_ident()
            .is_some_and(|ident| self.1.iter().any(|name| ident.unraw() == name.as_str()));
        if node.qself.is_none() && !local {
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
/// blocks, macro arguments. `self` (the validated value) and closures stay as
/// written; a `Self::..` was already spelled with the source's name
/// ([`super::transformation::name_self_in_paths`]).
fn reroot_expr(expr: &mut syn::Expr, ctx: &mut Reroot) {
    syn::visit_mut::VisitMut::visit_expr_mut(&mut RerootExpr(ctx, Vec::new()), expr);
}

/// The [`reroot_expr`] walker: the re-rooting context, and the names bound in
/// scope at the expression being walked (closure parameters, `let`, match arms,
/// `if let` / `while let`, `for`, the items a block declares; a name in scope
/// is a local, not a path of the source module). Each binding ends with its
/// own block, arm or branch.
struct RerootExpr<'a>(&'a mut Reroot, Vec<String>);

impl RerootExpr<'_> {
    /// Whether the first segment of `path` is a name in scope (`Local(x)`,
    /// `Local::get()`: a local struct or module shadows the source's name).
    fn is_bound(&self, path: &syn::Path) -> bool {
        path.leading_colon.is_none()
            && path.segments.first().is_some_and(|segment| {
                let ident = segment.ident.unraw();
                self.1.iter().any(|name| ident == name.as_str())
            })
    }
}

/// The names `pat` binds, however nested the pattern is (tuple-struct, struct,
/// slice, or-patterns). Only the identifiers [`reroot_const_pats`] left as
/// they are bind: a constant, unit struct or variant pattern is a path by
/// then. Guard expressions are not walked (they name no binding). A walk over
/// a copy, so `pat` is not changed.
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

/// rustc reads a plain identifier pattern (`MAX`, `Unit`, `Low`, `x @ MAX`)
/// as a constant, unit struct or unit variant when the scope it is written in
/// names an item of that name, and as a binding otherwise. The walker reads it
/// the same way, by the convention rustc itself lints on: an uppercase
/// identifier that re-roots ([`rerooted_name`]), or any name the module defines
/// as a `const` ([`may_be_constant`]), becomes a path pattern of the source
/// module; any other identifier is a binding. (A binding named like an uppercase
/// function or type of the source module is read as that item, and a constant
/// the module imports under a lowercase name is read as a binding.)
fn reroot_const_pats(pat: &mut syn::Pat, ctx: &mut Reroot, locals: &[String]) {
    syn::visit_mut::VisitMut::visit_pat_mut(&mut ConstPats(ctx, locals), pat);
}

/// Whether `ident` may be a constant of `module`: an uppercase name (the
/// convention above), or a name the module defines as a `const` in any case (a
/// lowercase constant is a constant pattern too, with rustc's lint only).
fn may_be_constant(ident: &syn::Ident, module: &[String]) -> bool {
    let name = ident.unraw().to_string();
    name.starts_with(char::is_uppercase)
        || module_scope(module).is_some_and(|scope| scope.defines_const(&name))
}

/// The [`reroot_const_pats`] walker. An identifier with a subpattern or a
/// `ref` / `mut` binding is never a constant; its subpattern still is one
/// (`x @ MAX`). A name the expression's scope declares (a block's `const`) is
/// the local item, never the source module's.
struct ConstPats<'a, 'b>(&'a mut Reroot, &'b [String]);

impl syn::visit_mut::VisitMut for ConstPats<'_, '_> {
    fn visit_pat_mut(&mut self, pat: &mut syn::Pat) {
        if let syn::Pat::Ident(ident) = pat
            && ident.by_ref.is_none()
            && ident.mutability.is_none()
            && ident.subpat.is_none()
            && may_be_constant(&ident.ident, &self.0.module)
            && !self
                .1
                .iter()
                .any(|name| ident.ident.unraw() == name.as_str())
            && let Some(path) = rerooted_name(&ident.ident, self.0)
        {
            *pat = syn::Pat::Path(syn::PatPath {
                attrs: ident.attrs.clone(),
                qself: None,
                path,
            });
            return;
        }
        syn::visit_mut::visit_pat_mut(self, pat);
    }
}

/// `ident` re-rooted in the value namespace (a constant, a unit struct, a
/// variant), with the readability check of the path it names.
fn rerooted_name(ident: &syn::Ident, ctx: &mut Reroot) -> Option<syn::Path> {
    let path = syn::Path::from(ident.clone());
    let rerooted = reroot_path(&path, &ctx.module, Namespace::Value)?;
    ctx.check(&path, &rerooted.checked, rerooted.ns);
    Some(rerooted.path)
}

/// The names the items of `stmts` declare, and the names its `use` items
/// import: items are visible in their whole block, before their declaration.
fn item_names(stmts: &[syn::Stmt]) -> Vec<String> {
    let mut names = Vec::new();
    for stmt in stmts {
        let syn::Stmt::Item(item) = stmt else {
            continue;
        };
        let ident = match item {
            syn::Item::Const(item) => Some(&item.ident),
            syn::Item::Enum(item) => Some(&item.ident),
            syn::Item::Fn(item) => Some(&item.sig.ident),
            syn::Item::Mod(item) => Some(&item.ident),
            syn::Item::Static(item) => Some(&item.ident),
            syn::Item::Struct(item) => Some(&item.ident),
            syn::Item::Trait(item) => Some(&item.ident),
            syn::Item::Type(item) => Some(&item.ident),
            syn::Item::Union(item) => Some(&item.ident),
            syn::Item::Use(item) => {
                use_names(&item.tree, &mut names);
                None
            }
            _ => None,
        };
        names.extend(ident.map(|ident| ident.unraw().to_string()));
    }
    names
}

/// The names a `use` tree brings in (a glob brings in names nobody can list).
fn use_names(tree: &syn::UseTree, names: &mut Vec<String>) {
    match tree {
        syn::UseTree::Path(path) => use_names(&path.tree, names),
        syn::UseTree::Name(name) => names.push(name.ident.unraw().to_string()),
        syn::UseTree::Rename(rename) => names.push(rename.rename.unraw().to_string()),
        syn::UseTree::Glob(_) => {}
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                use_names(tree, names);
            }
        }
    }
}

impl syn::visit_mut::VisitMut for RerootExpr<'_> {
    fn visit_expr_mut(&mut self, expr: &mut syn::Expr) {
        match expr {
            syn::Expr::Path(path) => {
                if let Some(qself) = &mut path.qself {
                    reroot_qself(qself, &mut path.path, self.0);
                } else {
                    if !path.path.is_ident("self") && !self.is_bound(&path.path) {
                        reroot_syn_path(&mut path.path, self.0, Namespace::Value);
                    }
                    // The generic arguments name types too (`Vec::<Wire>::new()`).
                    syn::visit_mut::visit_path_mut(self, &mut path.path);
                }
            }
            // The body names the source module's constants like any other
            // expression (`|v| v.len() <= MAX`); the parameters shadow the
            // names they bind for the body only.
            syn::Expr::Closure(closure) => {
                let depth = self.1.len();
                for input in &mut closure.inputs {
                    reroot_const_pats(input, self.0, &self.1);
                    self.1.extend(pat_bindings(input));
                }
                syn::visit_mut::visit_expr_closure_mut(self, closure);
                self.1.truncate(depth);
            }
            _ => syn::visit_mut::visit_expr_mut(self, expr),
        }
    }

    /// A `let` binds its names for the rest of its block: its initialiser (and
    /// `else`) still sees the outer names. The items the block declares are in
    /// scope for all of it.
    fn visit_block_mut(&mut self, block: &mut syn::Block) {
        let depth = self.1.len();
        self.1.extend(item_names(&block.stmts));
        for stmt in &mut block.stmts {
            if let syn::Stmt::Local(local) = stmt {
                reroot_const_pats(&mut local.pat, self.0, &self.1);
                syn::visit_mut::visit_local_mut(self, local);
                self.1.extend(pat_bindings(&local.pat));
            } else {
                syn::visit_mut::visit_stmt_mut(self, stmt);
            }
        }
        self.1.truncate(depth);
    }

    /// A nested `fn`'s parameters bind in its body only, as a closure's do.
    fn visit_item_fn_mut(&mut self, item: &mut syn::ItemFn) {
        let depth = self.1.len();
        for input in &mut item.sig.inputs {
            if let syn::FnArg::Typed(typed) = input {
                reroot_const_pats(&mut typed.pat, self.0, &self.1);
                self.1.extend(pat_bindings(&typed.pat));
            }
        }
        syn::visit_mut::visit_item_fn_mut(self, item);
        self.1.truncate(depth);
    }

    /// A match arm's pattern binds its names for its guard and body only.
    fn visit_arm_mut(&mut self, arm: &mut syn::Arm) {
        let depth = self.1.len();
        reroot_const_pats(&mut arm.pat, self.0, &self.1);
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
        reroot_const_pats(&mut expr.pat, self.0, &self.1);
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
        reroot_const_pats(&mut expr.pat, self.0, &self.1);
        syn::visit_mut::VisitMut::visit_pat_mut(self, &mut expr.pat);
        self.1.extend(pat_bindings(&expr.pat));
        syn::visit_mut::VisitMut::visit_block_mut(self, &mut expr.body);
        self.1.truncate(depth);
    }

    /// A type in the expression (`x as Wire`, `collect::<Vec<Wire>>()`) names a
    /// type of the source module like a type of a field does, unless a block
    /// of the expression declares it.
    fn visit_type_mut(&mut self, ty: &mut syn::Type) {
        syn::visit_mut::VisitMut::visit_type_mut(&mut RerootType(&mut *self.0, &self.1), ty);
    }

    /// A struct-literal path (`Hidden { .. }`) or a pattern's path names a type
    /// or a variant; the value paths are re-rooted in [`Self::visit_expr_mut`].
    /// Its generic arguments name types too.
    fn visit_path_mut(&mut self, path: &mut syn::Path) {
        if !self.is_bound(path) {
            reroot_syn_path(path, &mut *self.0, Namespace::Type);
        }
        syn::visit_mut::visit_path_mut(self, path);
    }

    /// A macro's argument tokens are not visited by syn's default walker, so
    /// `vec![MAX_NAME]` / `format!("{}", PREFIX)` kept a bare const name the
    /// call site cannot resolve (R84-SM2B-L1). The arguments are re-rooted
    /// when they parse as a comma list (`vec![a, b]`, `format!(..)`) or as
    /// an array repeat (`vec![x; n]`); `matches!` is walked as its pattern and
    /// guard; other tokens stay as written.
    fn visit_macro_mut(&mut self, mac: &mut syn::Macro) {
        let name = mac
            .path
            .segments
            .last()
            .map_or_else(String::new, |segment| segment.ident.to_string());
        if NON_EXPRESSION_MACROS.contains(&name.as_str()) {
            return;
        }
        if name == "matches" && self.matches_macro(mac) {
            return;
        }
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
                if let Some(Rerooted {
                    path: target,
                    checked,
                    ns,
                }) = reroot_path(&path, &self.0.module, Namespace::Value)
                {
                    self.0.check(&path, &checked, ns);
                    args.push(syn::parse_quote!(#ident = #target));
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

    /// `matches!(scrutinee, pattern if guard)`: the pattern's names bind in the
    /// guard only, and the guard is walked (a plain argument list does not
    /// parse a guard). `false` when the arguments are not that shape.
    fn matches_macro(&mut self, mac: &mut syn::Macro) -> bool {
        let Ok((mut scrutinee, mut pat, mut guard)) =
            syn::parse::Parser::parse2(matches_args, mac.tokens.clone())
        else {
            return false;
        };
        syn::visit_mut::VisitMut::visit_expr_mut(self, &mut scrutinee);
        reroot_const_pats(&mut pat, self.0, &self.1);
        let depth = self.1.len();
        syn::visit_mut::VisitMut::visit_pat_mut(self, &mut pat);
        self.1.extend(pat_bindings(&pat));
        if let Some(guard) = guard.as_mut() {
            syn::visit_mut::VisitMut::visit_expr_mut(self, guard);
        }
        self.1.truncate(depth);
        let guard = guard.map(|guard| quote!(if #guard));
        mac.tokens = quote!(#scrutinee, #pat #guard);
        true
    }
}

/// The arguments of `matches!`: a scrutinee, a pattern (with its leading and
/// `|` alternatives) and an optional `if` guard.
fn matches_args(
    input: syn::parse::ParseStream<'_>,
) -> syn::Result<(syn::Expr, syn::Pat, Option<syn::Expr>)> {
    let scrutinee: syn::Expr = input.parse()?;
    input.parse::<syn::Token![,]>()?;
    let pat = syn::Pat::parse_multi_with_leading_vert(input)?;
    let guard = input
        .parse::<Option<syn::Token![if]>>()?
        .map(|_| input.parse::<syn::Expr>())
        .transpose()?;
    input.parse::<Option<syn::Token![,]>>()?;
    Ok((scrutinee, pat, guard))
}

/// Macros whose arguments are not expressions of the source module: their
/// tokens are kept, since re-rooting a name would change what they produce
/// (`stringify!(MAX)` is the text `"MAX"`).
const NON_EXPRESSION_MACROS: &[&str] = &[
    "stringify",
    "concat",
    "env",
    "option_env",
    "include",
    "include_str",
    "include_bytes",
    "file",
    "module_path",
    "line",
    "column",
    "cfg",
    "compile_error",
];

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
    if let Some(rerooted) = reroot_path(path, &ctx.module, ns) {
        ctx.check(path, &rerooted.checked, rerooted.ns);
        *path = rerooted.path;
    }
}

/// A path re-rooted at the source module: `path` is what the call site
/// writes; `checked` is the item its readability is checked by, read in `ns`.
struct Rerooted {
    path: syn::Path,
    checked: syn::Path,
    ns: Namespace,
}

/// [`shared_reroot`] of `path` in `ns`. A single name the module does not
/// name in `ns` is tried in the other namespace first (a tuple or unit struct
/// is a value under the struct's name: `Wire(x)`, `Unit`), then as a variant of
/// an enum the module glob-imports (`use self::Kind::*;`, `High(x)`); a variant
/// is readable where its enum is, so the enum is the item checked.
fn reroot_path(path: &syn::Path, module: &[String], ns: Namespace) -> Option<Rerooted> {
    if let Some(rerooted) = shared_reroot(path, module, ns) {
        return Some(Rerooted {
            path: rerooted.clone(),
            checked: rerooted,
            ns,
        });
    }
    let name = path.get_ident()?.unraw().to_string();
    if ns == Namespace::Value
        && let Some(rerooted) = shared_reroot(path, module, Namespace::Type)
    {
        return Some(Rerooted {
            path: rerooted.clone(),
            checked: rerooted,
            ns: Namespace::Type,
        });
    }
    let enum_path = glob_enum(&name, module)?;
    let mut variant = enum_path.join("::");
    variant.push_str("::");
    variant.push_str(&name);
    Some(Rerooted {
        path: syn::parse_str(&variant).ok()?,
        checked: syn::parse_str(&enum_path.join("::")).ok()?,
        ns: Namespace::Type,
    })
}

/// The enum (its re-rooted path) that `module` glob-imports from the crate and
/// that has a variant `name`, for an uppercase `name` only (variants are).
fn glob_enum(name: &str, module: &[String]) -> Option<Vec<String>> {
    if !name.starts_with(char::is_uppercase) {
        return None;
    }
    module_scope(module)?.globs.iter().find_map(|glob| {
        let (enum_name, parent) = glob.split_last()?;
        let crate_glob = glob.first().is_some_and(|root| root.as_str() == "crate");
        let names_variant = crate_glob
            && module_scope(parent).is_some_and(|scope| scope.has_variant(enum_name, name));
        names_variant.then(|| glob.clone())
    })
}

#[cfg(test)]
mod tests;
