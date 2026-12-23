//! Field-level `custom(..)` rules run where they were written.
//!
//! `#[derive(Schema)]` expands in the module of the struct. For every
//! `custom(..)` rule of a field it can write a signature for, it emits a
//! hidden associated function that calls the rule ([`rule_fns`]), and
//! `schema_type!` names that function in the DTO instead of copying the
//! rule's expression ([`mark_rule_fns`], then [`name_rule_fns`]): rustc then
//! resolves every name of the rule in the module that wrote it, with its
//! imports, its private items, its macros and its traits. A rule no function
//! stands for (a source without the derive, a rule that reads what garde
//! binds around it, an unannotated rule under `inner(..)`, a container rule)
//! is still copied and re-rooted by the walker.
//!
//! Both macros read the same struct and must agree on which rule has a
//! function and on its name, so both go through [`walk_field`].

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use proc_macro2::{Delimiter, Group, Literal, TokenStream, TokenTree};
use quote::{ToTokens, quote};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::visit::Visit;

use super::super::crate_layout::{CrateLayout, crate_layout};
use super::super::file_cache::{Tracked, TrackedMemo};
use super::super::module_scope::{Resolved, resolve_name};
use super::{Rule, Rules, meta_rules, parse_context};

/// What every hidden function's name starts with.
const PREFIX: &str = "__vespera_garde_";

/// The name garde gives the context when `context(..)` names none.
const DEFAULT_CONTEXT: &str = "__garde_user_ctx";

/// The container key `schema_type!` puts on the types it generates: their
/// rules are the source's (copied, or already naming its functions), so the
/// derive writes no function for them again.
const NO_RULE_FNS: &str = "__no_rule_fns";

/// `#[schema(__no_rule_fns)]` ([`NO_RULE_FNS`]).
pub fn no_rule_fns() -> TokenStream {
    let key = syn::Ident::new(NO_RULE_FNS, proc_macro2::Span::call_site());
    quote!(#[schema(#key)])
}

/// The hidden function of the `ordinal`-th `custom(..)` rule among the
/// `#[garde(..)]` attributes of `field` (every `custom` counts, wherever it
/// sits and whether or not a function stands for it, so the number of one
/// rule does not depend on what the others look like).
pub fn rule_fn_name(field: &syn::Ident, ordinal: usize) -> String {
    format!("{PREFIX}{}_{ordinal}", field.unraw())
}

/// One hidden function: `<vis> fn name(value: <value>, context: <context>)`
/// calls `rule` with both.
pub struct RuleFn {
    pub name: String,
    /// The field's visibility (`pub(crate)` for a `pub` one: a DTO is
    /// declared in the source's crate). The function then names no type its
    /// field does not name at that visibility, so it needs no `allow`, which
    /// a crate that forbids the lint would refuse (E0453); a DTO that cannot
    /// read the field copies the rule.
    pub vis: TokenStream,
    /// The type of the first parameter: `&Field`, as garde passes it, or
    /// under `inner(..)` what the rule's closure says the element is.
    pub value: TokenStream,
    /// The type of the second: `&&&Context`, as garde passes it.
    pub context: TokenStream,
    /// The rule's expression as written.
    pub rule: TokenStream,
}

/// What garde binds around the rules of a struct, and its context type.
struct Bound {
    context: syn::Type,
    /// The names a rule's expression may read from the function garde pastes
    /// it into: the fields (garde destructures `self` into them), the context
    /// and `self`. A hidden function has none of them.
    names: HashSet<String>,
}

impl Bound {
    /// `None` when the context cannot be told from the text: a `garde(..)`
    /// under a `cfg_attr`, or one that is not a rule list.
    fn of(attrs: &[syn::Attribute], fields: &syn::Fields) -> Option<Self> {
        if attrs.iter().any(conditional_garde) {
            return None;
        }
        let mut context: syn::Type = syn::parse_quote!(());
        let mut names: HashSet<String> = [DEFAULT_CONTEXT, "self"].map(String::from).into();
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("garde")) {
            for rule in meta_rules(&attr.meta)? {
                if let Rule::List(name, args) = rule
                    && name == "context"
                {
                    let (ty, binding) = syn::parse::Parser::parse2(parse_context, args).ok()?;
                    context = ty;
                    names.extend(binding.map(|binding| binding.unraw().to_string()));
                }
            }
        }
        let fields = fields.iter().filter_map(|field| field.ident.as_ref());
        names.extend(fields.map(|ident| ident.unraw().to_string()));
        Some(Self { context, names })
    }

    fn binds(&self, ident: &syn::Ident) -> bool {
        self.binds_name(&ident.unraw().to_string())
    }

    fn binds_name(&self, name: &str) -> bool {
        name.starts_with("__garde") || self.names.contains(name)
    }

    /// The names garde binds that `text` holds as whole words: what a macro
    /// can turn the contents of a string into (`"{name}"`, `"{:width$}"`).
    /// A name inside a longer word (`id` in `"invalid"`) is none.
    fn words<'t>(&self, text: &'t str) -> impl Iterator<Item = &'t str> {
        let words = text.split(|c: char| !(c.is_alphanumeric() || c == '_'));
        words.filter(|word| self.binds_name(word))
    }
}

/// What a macro reads of `literal`: the value of a string (`"\u{6e}"` is
/// `n`), the text of any other literal.
fn literal_text(literal: Literal) -> String {
    match syn::Lit::new(literal) {
        syn::Lit::Str(text) => text.value(),
        other => other.to_token_stream().to_string(),
    }
}

/// Whether the arguments of `attr` hold the identifier `name` at any depth.
fn mentions(attr: &syn::Attribute, name: &str) -> bool {
    fn any(tokens: TokenStream, name: &str) -> bool {
        tokens.into_iter().any(|tree| match tree {
            TokenTree::Ident(ident) => ident == name,
            TokenTree::Group(group) => any(group.stream(), name),
            _ => false,
        })
    }
    matches!(&attr.meta, syn::Meta::List(list) if any(list.tokens.clone(), name))
}

/// Whether `attr` is a `cfg_attr` that may hold a `garde(..)`: read off its
/// tokens, so one that does not parse counts too. The derive sees such an
/// attribute expanded (or not at all), the text does not say which.
fn conditional_garde(attr: &syn::Attribute) -> bool {
    attr.path().is_ident("cfg_attr") && mentions(attr, "garde")
}

/// Whether `attr` is a `#[garde(..)]` whose list names a `custom` rule: at
/// its top level or in the list of an `inner(..)` / `if(..)`, the places a
/// rule stands in. A rule's own arguments are not looked into (each group
/// read is a round trip to the compiler, and a closure is made of them).
fn custom_garde(attr: &syn::Attribute) -> bool {
    fn any(tokens: TokenStream) -> bool {
        let mut list = false;
        tokens.into_iter().any(|tree| match tree {
            TokenTree::Ident(ident) => {
                list = ident == "inner" || ident == "if";
                ident == "custom"
            }
            // The parser reads through a group without delimiters.
            TokenTree::Group(group) => {
                let transparent = group.delimiter() == Delimiter::None;
                (std::mem::take(&mut list) || transparent) && any(group.stream())
            }
            _ => false,
        })
    }
    attr.path().is_ident("garde")
        && matches!(&attr.meta, syn::Meta::List(list) if any(list.tokens.clone()))
}

/// Whether a field of `fields` may carry a `custom(..)` garde rule (in a
/// `#[garde(..)]`, or in one a `cfg_attr` adds): the cheap question every
/// derive and every `schema_type!` asks before anything is parsed.
pub fn has_custom_rule(fields: &syn::Fields) -> bool {
    let conditional = |attr: &syn::Attribute| conditional_garde(attr) && mentions(attr, "custom");
    let mut attrs = fields.iter().flat_map(|field| &field.attrs);
    attrs.any(|attr| custom_garde(attr) || conditional(attr))
}

/// The rules of the list `tokens`, `None` when it is not a rule list. A list
/// of `name` and `name(..)` rules (nearly every one) is read off its token
/// trees, which touches nothing below it; any other is parsed, a
/// `name = expr` rule among them.
fn list_rules(tokens: TokenStream) -> Option<Vec<Rule>> {
    fn plain(tokens: TokenStream) -> Option<Vec<Rule>> {
        let mut rules = Vec::new();
        let mut trees = tokens.into_iter().peekable();
        while let Some(tree) = trees.next() {
            let TokenTree::Ident(name) = tree else {
                return None;
            };
            let args = trees.next_if(
                |next| matches!(next, TokenTree::Group(group) if group.delimiter() == Delimiter::Parenthesis),
            );
            rules.push(match args {
                Some(TokenTree::Group(args)) => Rule::List(name, args.stream()),
                _ => Rule::Bare(name),
            });
            match trees.next() {
                None => break,
                Some(TokenTree::Punct(comma)) if comma.as_char() == ',' => {}
                Some(_) => return None,
            }
        }
        Some(rules)
    }
    plain(tokens.clone()).or_else(|| {
        let rules = syn::parse::Parser::parse2(Rules::parse_terminated, tokens).ok()?;
        Some(rules.into_iter().collect())
    })
}

/// The walk over the rules of one field.
struct FieldWalk<'a> {
    field: &'a syn::Field,
    ident: &'a syn::Ident,
    bound: &'a Bound,
    /// Whether the function `name` stands for its rule.
    take: &'a dyn Fn(&str) -> bool,
    /// Whether the marked rule lists are wanted (`schema_type!`); the derive
    /// reads only the functions.
    marks: bool,
    /// The `custom(..)` rules seen so far.
    ordinal: usize,
    taken: Vec<RuleFn>,
    /// A nested rule list did not parse: nothing of the field is taken.
    failed: bool,
}

impl FieldWalk<'_> {
    /// `rules` with the expression of every taken `custom(..)` replaced by
    /// its function's name as a string literal (nothing unless `marks`);
    /// `depth` counts the `inner(..)` lists around them.
    fn rules(&mut self, rules: Vec<Rule>, depth: usize) -> TokenStream {
        let mut marked: Vec<Rule> = Vec::new();
        for rule in rules {
            let rule = self.rule(rule, depth);
            if self.marks {
                marked.push(rule);
            }
        }
        quote!(#(#marked),*)
    }

    /// [`Self::rules`] for one rule.
    fn rule(&mut self, rule: Rule, depth: usize) -> Rule {
        match rule {
            Rule::List(name, args) if name == "custom" => {
                let fn_name = rule_fn_name(self.ident, self.ordinal);
                self.ordinal += 1;
                let signature = signature(&args, depth, self.field, self.bound)
                    .filter(|_| (self.take)(&fn_name));
                let Some((value, context)) = signature else {
                    return Rule::List(name, args);
                };
                let marker = Literal::string(&fn_name).into_token_stream();
                let vis = match &self.field.vis {
                    syn::Visibility::Public(_) => quote!(pub(crate)),
                    vis => vis.to_token_stream(),
                };
                self.taken.push(RuleFn {
                    name: fn_name,
                    vis,
                    value,
                    context,
                    rule: args,
                });
                Rule::List(name, marker)
            }
            // `inner(..)` hands its rules the elements, `if(cond = .., ..)`
            // the same value.
            Rule::List(name, args) if name == "inner" || name == "if" => {
                let Some(nested) = list_rules(args.clone()) else {
                    self.failed = true;
                    return Rule::List(name, args);
                };
                let nested = self.rules(nested, depth + usize::from(name == "inner"));
                Rule::List(name, nested)
            }
            rule => rule,
        }
    }
}

/// The hidden functions of one field, and (when `marks`, else empty) the
/// rule list of each of its `#[garde(..)]` attributes with the rules they
/// stand for marked. `None` when the field has no function: no `custom` in
/// a `#[garde(..)]` (asked of the tokens, before any list is parsed), a
/// `garde` under a `cfg_attr` (the numbering then depends on the build), or
/// a list that does not parse.
fn walk_field(
    field: &syn::Field,
    bound: &Bound,
    take: &dyn Fn(&str) -> bool,
    marks: bool,
) -> Option<(Vec<RuleFn>, Vec<TokenStream>)> {
    let ident = field.ident.as_ref()?;
    if !field.attrs.iter().any(custom_garde) || field.attrs.iter().any(conditional_garde) {
        return None;
    }
    let garde = field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("garde"));
    let lists: Vec<Vec<Rule>> = garde
        .map(|attr| list_rules(attr.meta.require_list().ok()?.tokens.clone()))
        .collect::<Option<_>>()?;
    let mut walk = FieldWalk {
        field,
        ident,
        bound,
        take,
        marks,
        ordinal: 0,
        taken: Vec::new(),
        failed: false,
    };
    let lists: Vec<TokenStream> = lists
        .into_iter()
        .map(|rules| walk.rules(rules, 0))
        .collect();
    (!walk.failed && !walk.taken.is_empty()).then_some((walk.taken, lists))
}

/// The parameter types of the function standing for `custom(args)`, `None`
/// when no function can. garde calls the rule as `(rule)(&*value,
/// &context)` inside a function that binds the fields and the context, with
/// `value: &Field` and `context: &&Context`: the function takes exactly
/// those and passes them on, so the rule is checked against the types garde
/// checks it against. Under `inner(..)` the value is an element, whose type
/// only garde's `Inner` impls know: there the rule must be a closure that
/// says it.
fn signature(
    args: &TokenStream,
    depth: usize,
    field: &syn::Field,
    bound: &Bound,
) -> Option<(TokenStream, TokenStream)> {
    let (ty, context) = (&field.ty, &bound.context);
    let value = if depth == 0 && plain_closure(args, bound) {
        quote!(&#ty)
    } else {
        parsed(args, depth, ty, bound)?
    };
    Some((value, quote!(& & & #context)))
}

/// [`signature`]'s answer for the value, by parsing the rule: `&ty` at the
/// top level, the closure's annotation under `inner(..)`, `None` when no
/// function can stand for the rule.
fn parsed(args: &TokenStream, depth: usize, ty: &syn::Type, bound: &Bound) -> Option<TokenStream> {
    let expr: syn::Expr = syn::parse2(args.clone()).ok()?;
    let mut rule = &expr;
    while let syn::Expr::Paren(syn::ExprParen { expr, .. })
    | syn::Expr::Group(syn::ExprGroup { expr, .. }) = rule
    {
        rule = expr;
    }
    let mut element = None;
    if let syn::Expr::Closure(closure) = rule {
        let [value, _] = Vec::from_iter(&closure.inputs).try_into().ok()?;
        // A `for<'a>` closure's annotations name lifetimes a function
        // signature does not declare.
        element = annotation(value).filter(|_| closure.lifetimes.is_none());
    }
    let mut captures = Captures {
        bound,
        shadows: Vec::new(),
        binding: false,
        closures: 0,
        found: false,
    };
    captures.visit_expr(rule);
    if captures.found {
        return None;
    }
    if depth == 0 {
        Some(quote!(&#ty))
    } else {
        element
    }
}

/// Whether `args` is, token for token, a closure of two parameters in which
/// no identifier is a name garde binds (nor `Context`, see
/// [`Captures::visit_path`]) and no macro could read one out of a literal:
/// what [`signature`] answers at the top level without parsing the rule (the
/// parse of a closure's body is most of what the derive spends on a rule,
/// and nearly every rule is such a closure). `false` sends the rule to the
/// parse, which decides as before. A `return` in the closure returns from
/// the closure.
///
/// The body is trusted to be an expression: garde's derive parses every
/// rule and refuses one that is not.
fn plain_closure(args: &TokenStream, bound: &Bound) -> bool {
    let mut scan = Quiet {
        bound,
        bang: false,
        literal: false,
    };
    let mut tokens = args.clone().into_iter();
    let mut first = tokens.next();
    if matches!(&first, Some(TokenTree::Ident(word)) if word == "move") {
        first = tokens.next();
    }
    if !matches!(&first, Some(TokenTree::Punct(open)) if open.as_char() == '|') {
        return false;
    }
    // The parameters, up to the closing `|`: commas outside `<..>` (a `->`
    // closes nothing) separate them.
    let (mut params, mut pending, mut angles, mut dash) = (0usize, false, 0usize, false);
    let mut closed = false;
    for tree in tokens.by_ref() {
        if let TokenTree::Punct(punct) = &tree {
            match punct.as_char() {
                '|' if angles == 0 => {
                    closed = true;
                    break;
                }
                ',' if angles == 0 => {
                    params += usize::from(pending);
                    (pending, dash) = (false, false);
                    continue;
                }
                '<' => angles += 1,
                '>' if !dash && angles == 0 => return false,
                '>' if !dash => angles -= 1,
                _ => {}
            }
        }
        dash = matches!(&tree, TokenTree::Punct(punct) if punct.as_char() == '-');
        pending = true;
        if !scan.quiet(&tree) {
            return false;
        }
    }
    if !closed || params + usize::from(pending) != 2 {
        return false;
    }
    // The body: a `,` or `;` outside every group ends an expression (or
    // sits in a turbofish): for the parse to say.
    let mut body = false;
    for tree in tokens {
        body = true;
        let ends = matches!(&tree, TokenTree::Punct(punct) if matches!(punct.as_char(), ',' | ';'));
        if ends || !scan.quiet(&tree) {
            return false;
        }
    }
    body && !(scan.bang && scan.literal)
}

/// The scan of [`plain_closure`] over the tokens of a rule.
struct Quiet<'a> {
    bound: &'a Bound,
    /// A `!` was seen: the rule may invoke a macro.
    bang: bool,
    /// A literal holds a name garde binds, or an escape that may spell one.
    literal: bool,
}

impl Quiet<'_> {
    /// Whether `tree` holds no identifier that sends the rule to the parse.
    fn quiet(&mut self, tree: &TokenTree) -> bool {
        match tree {
            TokenTree::Ident(ident) => {
                let name = ident.unraw().to_string();
                name != "Context" && !self.bound.binds_name(&name)
            }
            TokenTree::Group(group) => group.stream().into_iter().all(|tree| self.quiet(&tree)),
            TokenTree::Literal(literal) => {
                let text = literal.to_string();
                self.literal |= text.contains('\\') || self.bound.words(&text).next().is_some();
                true
            }
            TokenTree::Punct(punct) => {
                self.bang |= punct.as_char() == '!';
                true
            }
        }
    }
}

/// The type a closure parameter is annotated with, when a function parameter
/// can take it as written (`_` and `impl Trait` are a closure's alone).
fn annotation(param: &syn::Pat) -> Option<TokenStream> {
    struct Inferred(bool);
    impl Visit<'_> for Inferred {
        fn visit_type_infer(&mut self, _: &syn::TypeInfer) {
            self.0 = true;
        }
        fn visit_type_impl_trait(&mut self, _: &syn::TypeImplTrait) {
            self.0 = true;
        }
    }
    let syn::Pat::Type(typed) = param else {
        return None;
    };
    let mut inferred = Inferred(false);
    inferred.visit_type(&typed.ty);
    (!inferred.0).then(|| typed.ty.to_token_stream())
}

/// Whether an expression reads a name garde binds around it (a field, the
/// context, `self`), which a hidden function does not have. A name the rule
/// binds itself shadows garde's: a closure parameter in its body, a `let` to
/// the end of its block, a `for` pattern in its body. A pattern that may be
/// refuted (a `match` arm, `if let`, `let .. else`) is not read as a
/// binding, since there the name may be a constant of the module instead:
/// erring towards "it reads one" only costs the function. A macro's tokens
/// are read whole, the names in its string literals (`{name}`, as whole
/// words) included. It also finds what only the function garde pastes the
/// rule into gives it: a `return` outside a closure, `Self::Context`.
struct Captures<'a> {
    bound: &'a Bound,
    /// The names the rule has bound where the walk stands.
    shadows: Vec<String>,
    /// Whether the pattern being walked always binds its names.
    binding: bool,
    /// The closures around the walk: a `return` inside one returns from it.
    closures: usize,
    found: bool,
}

impl Captures<'_> {
    fn shadowed(&self, name: &str) -> bool {
        self.shadows.iter().any(|shadow| shadow == name)
    }

    fn name(&mut self, ident: &syn::Ident) {
        self.found |= self.bound.binds(ident) && !self.shadowed(&ident.unraw().to_string());
    }

    fn tokens(&mut self, tokens: TokenStream) {
        for tree in tokens {
            match tree {
                // Unparsed: any `Context` may be `Self::Context`, any
                // `return` outside a closure may leave the function.
                TokenTree::Ident(ident) => {
                    self.found |= ident == "Context" || (self.closures == 0 && ident == "return");
                    self.name(&ident);
                }
                TokenTree::Group(group) => self.tokens(group.stream()),
                TokenTree::Literal(literal) => {
                    let text = literal_text(literal);
                    let read = self.bound.words(&text).any(|name| !self.shadowed(name));
                    self.found |= read;
                }
                TokenTree::Punct(_) => {}
            }
        }
    }

    /// Walks `pat`, whose names are bindings for sure when `binding`.
    fn pattern(&mut self, pat: &syn::Pat, binding: bool) {
        let outer = std::mem::replace(&mut self.binding, binding);
        self.visit_pat(pat);
        self.binding = outer;
    }
}

impl Visit<'_> for Captures<'_> {
    fn visit_expr_path(&mut self, path: &syn::ExprPath) {
        if path.qself.is_none()
            && let Some(ident) = path.path.get_ident()
        {
            self.name(ident);
        }
        syn::visit::visit_expr_path(self, path);
    }

    fn visit_pat_ident(&mut self, pat: &syn::PatIdent) {
        if self.bound.binds(&pat.ident) {
            if self.binding {
                self.shadows.push(pat.ident.unraw().to_string());
            } else {
                self.found = true;
            }
        }
        syn::visit::visit_pat_ident(self, pat);
    }

    fn visit_block(&mut self, block: &syn::Block) {
        let outer = self.shadows.len();
        syn::visit::visit_block(self, block);
        self.shadows.truncate(outer);
    }

    // The initializer is read before the pattern binds.
    fn visit_local(&mut self, local: &syn::Local) {
        let mut refutable = false;
        if let Some(init) = &local.init {
            self.visit_expr(&init.expr);
            if let Some((_, diverge)) = &init.diverge {
                refutable = true;
                self.visit_expr(diverge);
            }
        }
        self.pattern(&local.pat, !refutable);
    }

    fn visit_expr_closure(&mut self, closure: &syn::ExprClosure) {
        let outer = self.shadows.len();
        for input in &closure.inputs {
            self.pattern(input, true);
        }
        self.closures += 1;
        self.visit_expr(&closure.body);
        self.closures -= 1;
        self.shadows.truncate(outer);
    }

    // Outside a closure a `return` leaves the function around the rule:
    // garde's `validate_into`, which returns `()`, not a `garde::Result`.
    fn visit_expr_return(&mut self, returned: &syn::ExprReturn) {
        self.found |= self.closures == 0;
        syn::visit::visit_expr_return(self, returned);
    }

    // `Self::Context` is the associated type of garde's impl: the inherent
    // impl a hidden function sits in has none (E0223).
    fn visit_path(&mut self, path: &syn::Path) {
        let mut segments = path.segments.iter().map(|segment| &segment.ident);
        let own = segments.next().is_some_and(|first| first == "Self");
        self.found |= own && segments.next().is_some_and(|second| second == "Context");
        syn::visit::visit_path(self, path);
    }

    fn visit_expr_for_loop(&mut self, looped: &syn::ExprForLoop) {
        self.visit_expr(&looped.expr);
        let outer = self.shadows.len();
        self.pattern(&looped.pat, true);
        self.visit_block(&looped.body);
        self.shadows.truncate(outer);
    }

    fn visit_expr_let(&mut self, condition: &syn::ExprLet) {
        self.visit_expr(&condition.expr);
        self.pattern(&condition.pat, false);
    }

    fn visit_macro(&mut self, mac: &syn::Macro) {
        self.tokens(mac.tokens.clone());
    }

    // An expression inside a pattern (a guard, a `const { .. }`) has its own
    // patterns: a `match` arm (walked by default: its pattern, guard included,
    // then its body) may be refuted.
    fn visit_expr(&mut self, expr: &syn::Expr) {
        if let syn::Expr::Verbatim(tokens) = expr {
            self.tokens(tokens.clone());
        }
        let outer = std::mem::replace(&mut self.binding, false);
        syn::visit::visit_expr(self, expr);
        self.binding = outer;
    }

    // An item declared inside the rule sees no local of the function around
    // it; a `macro_rules!` body is expanded where it is invoked.
    fn visit_item(&mut self, item: &syn::Item) {
        if let syn::Item::Macro(item) = item {
            self.tokens(item.mac.tokens.clone());
        }
    }
}

/// Whether the container says the derive writes no function
/// (`#[schema(__no_rule_fns)]`, [`NO_RULE_FNS`]).
fn opted_out(attrs: &[syn::Attribute]) -> bool {
    let schema = attrs.iter().filter(|attr| attr.path().is_ident("schema"));
    schema.into_iter().any(|attr| {
        matches!(&attr.meta, syn::Meta::List(list) if list.tokens.clone().into_iter().any(
            |tree| matches!(tree, TokenTree::Ident(ident) if ident == NO_RULE_FNS),
        ))
    })
}

/// The hidden functions `#[derive(Schema)]` writes for a struct with the
/// container attributes `attrs` and the named `fields`.
pub fn rule_fns(attrs: &[syn::Attribute], fields: &syn::Fields) -> Vec<RuleFn> {
    if !has_custom_rule(fields) || opted_out(attrs) {
        return Vec::new();
    }
    let Some(bound) = Bound::of(attrs, fields) else {
        return Vec::new();
    };
    let fields = fields
        .iter()
        .filter_map(|field| walk_field(field, &bound, &|_| true, false));
    fields.flat_map(|(taken, _)| taken).collect()
}

/// What [`mark_rule_fns`] writes into the fields of a struct: per field,
/// the rule list of each of its `#[garde(..)]` attributes as text (`None`
/// for a field without a function).
type Marks = Vec<Option<Vec<String>>>;

/// [`Marks`] for the struct `item` of the module at `module_path`: the
/// rules its derive recorded a function for (`recorded`, the stored entry of
/// a derive that already ran), else the ones the derive will write, when the
/// text shows an unconditional `#[derive(Schema)]`. Empty when no rule has a
/// function.
fn marks(item: &syn::ItemStruct, recorded: &[String], module_path: &[String]) -> Marks {
    let derived = recorded.is_empty();
    if derived && (!derives_schema(&item.attrs, module_path) || opted_out(&item.attrs)) {
        return Vec::new();
    }
    let Some(bound) = Bound::of(&item.attrs, &item.fields) else {
        return Vec::new();
    };
    let take = |name: &str| derived || recorded.iter().any(|recorded| recorded == name);
    let field = |field: &syn::Field| {
        let (_, lists) = walk_field(field, &bound, &take, true)?;
        Some(lists.iter().map(ToString::to_string).collect())
    };
    item.fields.iter().map(field).collect()
}

/// Replaces, in the field attributes of `item`, the expression of every
/// `custom(..)` rule its source has a hidden function for by a marker (the
/// function's name as a string literal, which no later pass reads as a
/// path); [`name_rule_fns`] turns the markers into paths once the attributes
/// are carried. Returns whether any rule was marked.
///
/// `definition` is the text `item` was parsed from, `recorded` the
/// functions the derive of the stored entry wrote (empty for a struct read
/// from its file, which is then asked for an unconditional
/// `#[derive(Schema)]`: its derive will write them). A field `keep` refuses
/// (a relation, whose DTO type is another one) keeps its rules.
///
/// Memoized per crate layout, module, recorded functions and definition while
/// every file the answer read is unchanged (`file_cache::Tracked`), and kept
/// as text like the walker's rule lists: every DTO of one source asks.
pub fn mark_rule_fns(
    item: &mut syn::ItemStruct,
    definition: &str,
    recorded: &[String],
    module_path: &[String],
    keep: &dyn Fn(&syn::Field) -> bool,
) -> bool {
    type Key = (Option<CrateLayout>, Vec<String>, String, String);
    thread_local! {
        // Swept like every path-keyed cache (`file_cache::sweep`).
        static MARKS: RefCell<TrackedMemo<Key, Rc<Marks>>> = RefCell::new(TrackedMemo::new());
    }
    if !has_custom_rule(&item.fields) {
        return false;
    }
    let key: Key = (
        crate_layout(),
        module_path.to_vec(),
        recorded.join(" "),
        definition.to_string(),
    );
    let known = MARKS.with(|memo| memo.borrow_mut().get(&key));
    let marks = known.unwrap_or_else(|| {
        let entry = Tracked::compute(|| Rc::new(marks(item, recorded, module_path)));
        let marks = Rc::clone(entry.peek());
        MARKS.with(|memo| memo.borrow_mut().insert(key, entry));
        marks
    });
    let mut marked = false;
    for (field, lists) in item.fields.iter_mut().zip(marks.iter()) {
        let Some(lists) = lists.as_ref().filter(|_| keep(field)) else {
            continue;
        };
        marked = true;
        let garde = field
            .attrs
            .iter_mut()
            .filter(|attr| attr.path().is_ident("garde"));
        // A walked `#[garde(..)]` is a list, and its text was tokens.
        for (attr, tokens) in garde.zip(lists) {
            attr.meta = syn::Meta::List(syn::MetaList {
                path: attr.path().clone(),
                delimiter: syn::MacroDelimiter::Paren(syn::token::Paren::default()),
                tokens: tokens.parse().unwrap_or_default(),
            });
        }
    }
    marked
}

/// Whether `attrs` hold an unconditional `#[derive(..)]` of vespera's
/// `Schema`: `vespera::Schema`, `::vespera::Schema`, or a name the module at
/// `module_path` imports from there (`use vespera::Schema as S;`). A name
/// that reaches it another way (a glob, a re-export) is not followed, and a
/// `cfg_attr(.., derive(Schema))` is not read: the rule is then copied.
fn derives_schema(attrs: &[syn::Attribute], module_path: &[String]) -> bool {
    let is_schema = |path: &syn::Path| {
        let mut segments: Vec<String> = path
            .segments
            .iter()
            .map(|segment| segment.ident.unraw().to_string())
            .collect();
        if path.leading_colon.is_none() {
            match resolve_name(&segments, module_path) {
                Resolved::Path(resolved) => segments = resolved,
                // `vespera::Schema` where the module names no `vespera`.
                Resolved::Unknown if segments.len() > 1 => {}
                Resolved::Unknown => return false,
            }
        }
        let rooted = segments.first().is_some_and(String::is_empty);
        segments[usize::from(rooted)..] == ["vespera", "Schema"]
    };
    let derives = attrs.iter().filter(|attr| attr.path().is_ident("derive"));
    derives.into_iter().any(|attr| {
        let paths = Punctuated::<syn::Path, syn::Token![,]>::parse_terminated;
        attr.parse_args_with(paths)
            .is_ok_and(|paths| paths.iter().any(is_schema))
    })
}

/// The markers of [`mark_rule_fns`] in the carried `#[garde(..)]` attributes
/// `attrs` (wherever `partial` moved them) named as functions of `source`,
/// the type as the `schema_type!` call writes it: `custom(<Source>::name)`.
/// A marker is replaced wherever it sits in the arguments of a `custom(..)`,
/// so whatever a later pass writes around a rule's expression keeps it.
pub fn name_rule_fns(attrs: &mut [syn::Attribute], source: &syn::Type) {
    /// `tokens` with its markers named; `rule`: inside a `custom(..)`.
    fn named(tokens: TokenStream, source: &syn::Type, rule: bool) -> TokenStream {
        let mut out: Vec<TokenTree> = Vec::new();
        for tree in tokens {
            match tree {
                TokenTree::Group(group) => {
                    let custom = group.delimiter() == Delimiter::Parenthesis
                        && matches!(out.last(), Some(TokenTree::Ident(name)) if name == "custom");
                    let stream = named(group.stream(), source, rule || custom);
                    let mut renamed = Group::new(group.delimiter(), stream);
                    renamed.set_span(group.span());
                    out.push(TokenTree::Group(renamed));
                }
                TokenTree::Literal(literal) if rule => match marker(&literal) {
                    Some(name) => out.extend(quote!(<#source>::#name)),
                    None => out.push(TokenTree::Literal(literal)),
                },
                tree => out.push(tree),
            }
        }
        out.into_iter().collect()
    }
    for attr in attrs {
        if let syn::Meta::List(list) = &mut attr.meta {
            list.tokens = named(std::mem::take(&mut list.tokens), source, false);
        }
    }
}

/// The function a marker literal names (`None` for any other literal).
fn marker(literal: &Literal) -> Option<syn::Ident> {
    let text = literal.to_string();
    let quoted = text.strip_prefix('"')?.starts_with(PREFIX);
    let name = syn::parse_str::<syn::LitStr>(&text)
        .ok()
        .filter(|_| quoted)?;
    Some(syn::Ident::new(&name.value(), literal.span()))
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_scan;
