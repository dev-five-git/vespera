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

use std::cell::{OnceCell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use proc_macro2::{Delimiter, Group, Literal, TokenStream, TokenTree};
use quote::{ToTokens, quote};
use syn::ext::IdentExt;
use syn::visit::Visit;

use super::super::crate_layout::{CrateLayout, crate_layout};
use super::super::file_cache::{Tracked, TrackedMemo};
use super::{Rule, Rules, meta_rules, parse_context};

mod captures;
mod derived;

use derived::derives_schema;

/// What every hidden function's name starts with.
const PREFIX: &str = "__vespera_garde_";

/// The name garde gives the context when `context(..)` names none.
const DEFAULT_CONTEXT: &str = "__garde_user_ctx";

/// The container key `schema_type!` puts on the types it generates: their
/// rules are the source's (copied, or already naming its functions), so the
/// derive writes no function for them again.
const NO_RULE_FNS: &str = "__no_rule_fns";

/// What the marker of a rule outside `inner(..)` ends with when a forwarding
/// DTO wants a closure for it ([`calling`]): garde hands such a rule the
/// field, so the closure takes the DTO's own field, whose type only the call
/// knows. [`name_rule_fns`] writes the closure once every pass has read the
/// rules. The marker stays a string literal until then (cycle 2 round 13:
/// round 12 wrote the closure with a placeholder type, an unknown name to the
/// walker, which then repeated the source module's glob imports of other
/// crates around the closure; the DTO's derive writes no function for a
/// block, so a DTO of the DTO was refused whenever the source module had
/// such a glob import. The source's own text for the type, round 10's, did
/// the same for every type the crate does not name: `Vec<u8>`).
const FIELD_VALUE: &str = " &";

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
    /// Whether the rule stands under an `inner(..)`.
    pub nested: bool,
}

/// How `schema_type!` names the hidden functions of one field's rules.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Take {
    /// Not at all: the rules are copied.
    No,
    /// `custom(<Source>::function)`.
    Named,
    /// As [`Self::Named`], for a DTO whose own derive writes functions that
    /// a DTO of this DTO names (`field_sets::RuleFnNaming`). Its derive
    /// writes one for a path only outside `inner(..)`, where garde's
    /// argument is the field. A rule that stands under one in the source, or
    /// that `partial` moves under one (`wrapped`), is written as a closure
    /// that says the element's type and calls the function ([`calling`]):
    /// `custom(|value: &Element, context| (<Source>::function)(value, context))`.
    Forwarded { wrapped: bool },
}

/// What garde binds around the rules of a struct, and its context type.
struct Bound {
    context: syn::Type,
    /// The names a rule's expression may read from the function garde pastes
    /// it into: the fields (garde destructures `self` into them), the context
    /// and `self`. A hidden function has none of them.
    names: HashSet<String>,
    /// The names among them that [`Self::words`] does not cut out of a text
    /// as one word: an identifier may hold a character that is no letter,
    /// digit or `_` (`l·l`: U+00B7 continues an identifier).
    split: Vec<String>,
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
        let split = names.iter().filter(|name| !name.chars().all(word_char));
        let split = split.cloned().collect();
        Some(Self {
            context,
            names,
            split,
        })
    }

    fn binds(&self, ident: &syn::Ident) -> bool {
        self.binds_name(&ident.unraw().to_string())
    }

    fn binds_name(&self, name: &str) -> bool {
        name.starts_with("__garde") || self.names.contains(name)
    }

    /// The names garde binds that `text` holds as whole words: what a macro
    /// can turn the contents of a string into (`"{name}"`, `"{:width$}"`).
    /// A name inside a longer word (`id` in `"invalid"`) is none. A name
    /// that is not one word of letters, digits and `_` (cycle 2 round 10:
    /// `"{l·l}"` read the context `l·l`, E0425 in the function) counts
    /// wherever the text holds it.
    fn words<'a>(&'a self, text: &'a str) -> impl Iterator<Item = &'a str> {
        let words = text.split(|c: char| !word_char(c));
        let split = self.split.iter().map(String::as_str);
        words
            .filter(|word| self.binds_name(word))
            .chain(split.filter(move |name| text.contains(name)))
    }
}

/// Whether `c` is part of a word of [`Bound::words`].
fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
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
                    nested: depth > 0,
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
    if captures::reads_garde(rule, bound) {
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
        params: true,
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
    scan.params = false;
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
    /// The scan stands in the parameters: a `return` there (in a type's
    /// constant, in a macro) is outside the closure's body, so it leaves
    /// the function around the rule. For the parse to say.
    params: bool,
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
                let leaves = self.params && name == "return";
                name != "Context" && !leaves && !self.bound.binds_name(&name)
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

/// What [`mark_rule_fns`] writes into one field: the rule list of each of
/// its `#[garde(..)]` attributes as text.
struct FieldMarks {
    /// With the function's name for each rule that has one.
    named: Vec<String>,
    /// The functions a closure can stand for ([`calling`]), each with the
    /// type of its value as text: the annotation of a rule under
    /// `inner(..)`, `None` for a rule outside one (the DTO's own field,
    /// [`FIELD_VALUE`]).
    closures: Vec<(String, Option<String>)>,
    /// With the closure of [`calling`] instead ([`Take::Forwarded`]). Made
    /// when a forwarding DTO first asks: every source with a rule is marked,
    /// few DTOs forward (cycle 2 round 11: round 10 wrote both texts for
    /// every source, a closure built and printed per rule).
    calling: OnceCell<Vec<String>>,
    /// Whether a marked rule stands under an `inner(..)`.
    nested: bool,
}

#[cfg(test)]
thread_local! {
    /// How many fields this thread wrote the closures of.
    static CLOSURE_TEXTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl FieldMarks {
    fn calling(&self) -> &[String] {
        self.calling.get_or_init(|| {
            #[cfg(test)]
            CLOSURE_TEXTS.with(|texts| texts.set(texts.get() + 1));
            let lists = self.named.iter().map(|list| {
                let list: TokenStream = list.parse().unwrap_or_default();
                calling(list, &self.closures).to_string()
            });
            lists.collect()
        })
    }
}

/// [`FieldMarks`] per field of a struct (`None` for a field without a
/// function).
type Marks = Vec<Option<FieldMarks>>;

/// The closure that takes a value of the type `value` and calls `function`
/// with it: a derive can write a function for it wherever it stands, under
/// an `inner(..)` too, where it writes none for a path ([`signature`]).
fn closure(value: &TokenStream, function: &TokenStream) -> TokenStream {
    quote! {
        |__vespera_value: #value, __vespera_context| {
            (#function)(__vespera_value, __vespera_context)
        }
    }
}

/// `list` with each marker of a function of `closures` (its name, the type
/// of its value) asking for a closure that says its first parameter's type
/// and calls the function. A rule under `inner(..)` is written as that
/// closure, `|value: <value>, context| ("name")(value, context)`; one
/// outside takes the DTO's own field, so its marker says so and stays a
/// marker ([`FIELD_VALUE`]).
fn calling(list: TokenStream, closures: &[(String, Option<String>)]) -> TokenStream {
    let mut out = TokenStream::new();
    for tree in list {
        match tree {
            TokenTree::Group(group) => {
                let inside = calling(group.stream(), closures);
                let mut inside = Group::new(group.delimiter(), inside);
                inside.set_span(group.span());
                out.extend([TokenTree::Group(inside)]);
            }
            TokenTree::Literal(literal) => {
                let name = marker_text(&literal);
                let value = closures
                    .iter()
                    .find(|(rule, _)| name.as_ref() == Some(rule));
                let annotated = value.and_then(|(_, value)| value.as_ref()?.parse().ok());
                out.extend(match (value, annotated) {
                    (Some((name, None)), _) => {
                        Literal::string(&format!("{name}{FIELD_VALUE}")).into_token_stream()
                    }
                    (_, Some(value)) => closure(&value, &literal.into_token_stream()),
                    _ => literal.into_token_stream(),
                });
            }
            tree => out.extend([tree]),
        }
    }
    out
}

/// Whether `tokens` hold one of the identifiers `names` at any depth (a
/// lifetime is its identifier after a `'`).
fn names_any(tokens: TokenStream, names: &HashSet<String>) -> bool {
    tokens.into_iter().any(|tree| match tree {
        TokenTree::Ident(ident) => names.contains(&ident.unraw().to_string()),
        TokenTree::Group(group) => names_any(group.stream(), names),
        _ => false,
    })
}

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
    // Outside `inner(..)` garde hands a rule the field, so a closure of
    // [`calling`] takes the DTO's own field, whatever the source's text
    // calls its type ([`FIELD_VALUE`]). Under `inner(..)` it names the
    // value's type as the source's closure annotates it. A DTO of a generic
    // source is declared for the call's arguments (`Page<User>`), so an
    // annotation that names one of the source's parameters (`&T`,
    // `&'a str`, `[u8; N]`) or `Self` means another type there, or none: no
    // DTO could ever copy it (E0425), and that rule stays a path. One that
    // names none of them is the same type in the DTO (cycle 2 round 11:
    // round 10 left every rule of a generic source a path, and a DTO of its
    // `partial` DTO was refused where the closure used to be copied twice).
    let params = item.generics.params.iter().map(|param| match param {
        syn::GenericParam::Type(param) => &param.ident,
        syn::GenericParam::Lifetime(param) => &param.lifetime.ident,
        syn::GenericParam::Const(param) => &param.ident,
    });
    let mut own: HashSet<String> = params.map(|ident| ident.unraw().to_string()).collect();
    own.insert("Self".to_string());
    let field = |field: &syn::Field| {
        let (fns, lists) = walk_field(field, &bound, &take, true)?;
        let closures = fns.iter().filter_map(|rule| {
            if !rule.nested {
                return Some((rule.name.clone(), None));
            }
            let own = names_any(rule.value.clone(), &own);
            (!own).then(|| (rule.name.clone(), Some(rule.value.to_string())))
        });
        Some(FieldMarks {
            named: lists.iter().map(ToString::to_string).collect(),
            closures: closures.collect(),
            calling: OnceCell::new(),
            nested: fns.iter().any(|rule| rule.nested),
        })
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
/// `#[derive(Schema)]`: its derive will write them). `take` says how each
/// field's functions are named: a field it refuses (a relation, whose DTO
/// type is another one) keeps its rules.
///
/// Memoized per crate layout, module, recorded functions and definition while
/// every file the answer read is unchanged (`file_cache::Tracked`), and kept
/// as text like the walker's rule lists: every DTO of one source asks.
pub fn mark_rule_fns(
    item: &mut syn::ItemStruct,
    definition: &str,
    recorded: &[String],
    module_path: &[String],
    take: &dyn Fn(&syn::Field) -> Take,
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
    for (field, marks) in item.fields.iter_mut().zip(marks.iter()) {
        // Asked only of a field with a function (cycle 2 round 13: every
        // field of every DTO was asked, a name written per field under
        // `partial`).
        let Some(marks) = marks else {
            continue;
        };
        let lists = match take(field) {
            Take::No => continue,
            Take::Forwarded { wrapped } if wrapped || marks.nested => marks.calling(),
            _ => &marks.named[..],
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

/// The markers of [`mark_rule_fns`] in the carried `#[garde(..)]` attributes
/// `attrs` (wherever `partial` moved them) named as functions of `source`,
/// the type as the `schema_type!` call writes it: `custom(<Source>::name)`.
/// A marker is replaced wherever it sits in the arguments of a `custom(..)`,
/// so whatever a later pass writes around a rule's expression keeps it.
///
/// `field` is the source's field the attributes were carried from, and `ty`
/// the type the DTO gives it, before `partial` wraps it: what garde hands a
/// rule, and what the closure of a marker that asks for one takes
/// ([`FIELD_VALUE`]). Only a literal that is a function name of that field
/// (`__vespera_garde_<field>_<n>`) is a marker: any other string of a rule
/// that was copied is the user's (cycle 2 round 13: every string starting
/// with the prefix was read as a name, and one that is no identifier, in a
/// rule beside a marked one, was a panic of the macro).
pub fn name_rule_fns(
    attrs: &mut [syn::Attribute],
    source: &syn::Type,
    field: &syn::Ident,
    ty: &dyn ToTokens,
) {
    /// What the markers of one field are named with.
    struct Names<'a> {
        source: &'a syn::Type,
        field: &'a syn::Ident,
        /// What every function name of the field starts with, read off the
        /// field when a string first starts like a function's name.
        prefix: OnceCell<String>,
        ty: &'a dyn ToTokens,
    }
    /// The function a marker literal of the field names, and whether the
    /// marker asks for a closure that takes the field ([`FIELD_VALUE`]);
    /// `None` for any other literal.
    fn marker(literal: &Literal, names: &Names<'_>) -> Option<(syn::Ident, bool)> {
        let text = marker_text(literal)?;
        let asked = text.strip_suffix(FIELD_VALUE);
        let (name, takes_field) = (asked.unwrap_or(&text), asked.is_some());
        let prefix = names
            .prefix
            .get_or_init(|| format!("{PREFIX}{}_", names.field.unraw()));
        // `<prefix><n>`: an identifier, the field's name being one.
        let ordinal = name.strip_prefix(prefix.as_str())?;
        let numbered = !ordinal.is_empty() && ordinal.bytes().all(|digit| digit.is_ascii_digit());
        numbered.then(|| (syn::Ident::new(name, literal.span()), takes_field))
    }
    /// `tokens` with its markers named; `rule`: inside a `custom(..)`.
    fn named(tokens: TokenStream, names: &Names<'_>, rule: bool) -> TokenStream {
        let mut out: Vec<TokenTree> = Vec::new();
        for tree in tokens {
            match tree {
                TokenTree::Group(group) => {
                    let custom = group.delimiter() == Delimiter::Parenthesis
                        && matches!(out.last(), Some(TokenTree::Ident(name)) if name == "custom");
                    let stream = named(group.stream(), names, rule || custom);
                    let mut renamed = Group::new(group.delimiter(), stream);
                    renamed.set_span(group.span());
                    out.push(TokenTree::Group(renamed));
                }
                TokenTree::Literal(literal) if rule => match marker(&literal, names) {
                    Some((name, takes_field)) => {
                        let (source, ty) = (names.source, names.ty);
                        let function = quote!(<#source>::#name);
                        out.extend(if takes_field {
                            closure(&quote!(&#ty), &function)
                        } else {
                            function
                        });
                    }
                    None => out.push(TokenTree::Literal(literal)),
                },
                tree => out.push(tree),
            }
        }
        out.into_iter().collect()
    }
    let names = Names {
        source,
        field,
        prefix: OnceCell::new(),
        ty,
    };
    for attr in attrs {
        if let syn::Meta::List(list) = &mut attr.meta {
            list.tokens = named(std::mem::take(&mut list.tokens), &names, false);
        }
    }
}

/// The string `literal` holds, when it starts like a function's name
/// (`None` for any other literal, which is not read further: every string
/// of every rule of a marked struct was lexed again, cycle 2 round 13).
fn marker_text(literal: &Literal) -> Option<String> {
    let text = literal.to_string();
    if !text.strip_prefix('"')?.starts_with(PREFIX) {
        return None;
    }
    let name = syn::parse_str::<syn::LitStr>(&text).ok()?;
    Some(name.value())
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_round10;
#[cfg(test)]
mod tests_round11;
#[cfg(test)]
mod tests_round12;
#[cfg(test)]
mod tests_round13;
#[cfg(test)]
mod tests_scan;
