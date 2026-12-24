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
//! binds around it, one under an `inner(..)` whose element type nothing says
//! ([`element`]), a container rule) is still copied and re-rooted by the
//! walker.
//!
//! Both macros read the same struct and must agree on which rule has a
//! function and on its name, so both go through [`walk_field`].

use crate::gather::Gather as _;
use std::cell::{OnceCell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use proc_macro2::{Delimiter, Literal, Span, TokenStream, TokenTree};
use quote::{ToTokens, quote};
use syn::ext::IdentExt;

use super::super::crate_layout::{CrateLayout, crate_layout};
use super::super::file_cache::{Tracked, TrackedMemo};
use super::{Rule, Rules, meta_rules, parse_context};
use crate::tree_walk::{Node, Reader, walk};

mod captures;
mod derived;
mod markers;

use derived::derives_schema;
use markers::{Marker, change_custom_rules};

pub(super) use markers::reroot_marker;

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
    /// The type of the first parameter as garde passes it: `&Field`, or under
    /// `inner(..)` a reference to the element ([`element`]), else what the
    /// rule's closure calls it ([`Self::annotated`]).
    pub value: TokenStream,
    /// The type of the second: `&&&Context`, as garde passes it.
    pub context: TokenStream,
    /// The rule's expression as written.
    pub rule: TokenStream,
    /// Whether only the rule's closure says the type of the value: the rule
    /// stands under an `inner(..)` of a field whose type does not show its
    /// elements.
    annotated: bool,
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
    /// writes one for that path wherever the DTO's field shows the type of
    /// the value ([`element`]: also the `Option` `partial` wraps it in). A
    /// rule whose closure alone says that type is written as a closure that
    /// says it too and calls the function ([`calling`]):
    /// `custom(|value: &Element, context| (<Source>::function)(value, context))`.
    Forwarded,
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
        let split = split.cloned().into_list();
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
        Some(rules.into_iter().into_list())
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
                let (value, annotated) = value;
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
                    annotated,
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
        .into_list();
    (!walk.failed && !walk.taken.is_empty()).then_some((walk.taken, lists))
}

/// What `depth` nested `inner(..)` hand a rule of a field of type `ty`: the
/// field, or its elements for the types garde implements `Inner` for, told by
/// their written form (`Vec<T>`, `Option<T>`, `[T; N]`, `&[T]`, `Box<[T]>`).
/// `None` for any other type: an alias, one with an `Inner` of its own.
fn element(ty: &syn::Type, depth: usize) -> Option<&syn::Type> {
    if depth == 0 {
        return Some(ty);
    }
    let slice = |ty| match bare_type(ty) {
        syn::Type::Slice(slice) => Some(&*slice.elem),
        _ => None,
    };
    let inner = match bare_type(ty) {
        syn::Type::Array(array) => Some(&*array.elem),
        syn::Type::Reference(reference) => slice(&reference.elem),
        syn::Type::Path(path) if path.qself.is_none() => {
            let segments = &path.path.segments;
            let of_std = || {
                let root = segments[0].ident.to_string();
                matches!(root.as_str(), "std" | "core" | "alloc")
            };
            let last = segments.last()?;
            let argument = match &last.arguments {
                syn::PathArguments::AngleBracketed(arguments) if arguments.args.len() == 1 => {
                    match &arguments.args[0] {
                        syn::GenericArgument::Type(argument) => argument,
                        _ => return None,
                    }
                }
                _ => return None,
            };
            match last.ident.to_string().as_str() {
                "Vec" | "Option" => Some(argument),
                "Box" => slice(argument),
                _ => None,
            }
            .filter(|_| segments.len() == 1 || of_std())
        }
        _ => None,
    };
    element(inner?, depth - 1)
}

/// `ty` without the parentheses and the `macro_rules!` fragment around it.
fn bare_type(mut ty: &syn::Type) -> &syn::Type {
    while let syn::Type::Paren(syn::TypeParen { elem, .. })
    | syn::Type::Group(syn::TypeGroup { elem, .. }) = ty
    {
        ty = elem;
    }
    ty
}

/// The parameter types of the function standing for `custom(args)` (of the
/// value, and whether only the rule says it), `None` when no function can.
/// garde calls the rule as `(rule)(&*value, &context)` inside a function that
/// binds the fields and the context, with `value: &Field` and `context:
/// &&Context`: the function takes exactly those and passes them on, so the
/// rule is checked against the types garde checks it against. Under
/// `inner(..)` the value is an element: where the field's type does not show
/// its type ([`element`]), the rule must be a closure that says it.
fn signature(
    args: &TokenStream,
    depth: usize,
    field: &syn::Field,
    bound: &Bound,
) -> Option<((TokenStream, bool), TokenStream)> {
    let context = &bound.context;
    let value = match element(&field.ty, depth) {
        Some(ty) if plain_closure(args, bound) => (quote!(&#ty), false),
        ty => parsed(args, ty, bound)?,
    };
    Some((value, quote!(& & & #context)))
}

/// [`signature`]'s answer for the value of type `ty`, by parsing the rule:
/// `&ty`, or what the closure calls it where nothing else says (`None`).
/// `None` when no function can stand for the rule.
fn parsed(
    args: &TokenStream,
    ty: Option<&syn::Type>,
    bound: &Bound,
) -> Option<(TokenStream, bool)> {
    let expr: syn::Expr = syn::parse2(args.clone()).ok()?;
    let mut rule = &expr;
    while let syn::Expr::Paren(syn::ExprParen { expr, .. })
    | syn::Expr::Group(syn::ExprGroup { expr, .. }) = rule
    {
        rule = expr;
    }
    let mut annotated = None;
    if let syn::Expr::Closure(closure) = rule {
        let [value, _] = Vec::from_iter(&closure.inputs).try_into().ok()?;
        // A `for<'a>` closure's annotations name lifetimes a function
        // signature does not declare.
        annotated = annotation(value).filter(|_| closure.lifetimes.is_none());
    }
    if captures::reads_garde(rule, bound) {
        return None;
    }
    ty.map_or_else(
        || Some((annotated?, true)),
        |ty| Some((quote!(&#ty), false)),
    )
}

/// Whether `args` is, token for token, a closure of two parameters in which
/// no identifier is a name garde binds (nor `Context`, see
/// `captures::Captures`) and no macro could read one out of a literal:
/// what [`signature`] answers from the field's type without parsing the rule
/// (the parse of a closure's body is most of what the derive spends on a
/// rule, and nearly every rule is such a closure). `false` sends the rule to
/// the parse, which decides as before. A `return` in the closure returns from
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
    impl Reader<'_> for Inferred {
        fn read(&mut self, node: Node<'_>) {
            self.0 |= matches!(
                node,
                Node::Type(syn::Type::Infer(_) | syn::Type::ImplTrait(_))
            );
            walk(self, node);
        }
    }
    let syn::Pat::Type(typed) = param else {
        return None;
    };
    let mut inferred = Inferred(false);
    inferred.read(Node::Type(&typed.ty));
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
    fields.flat_map(|(taken, _)| taken).into_list()
}

/// What [`mark_rule_fns`] writes into one field: the rule list of each of
/// its `#[garde(..)]` attributes as text.
struct FieldMarks {
    /// With the function's name for each rule that has one.
    named: Vec<String>,
    /// The functions whose value only their rule's closure names, each with
    /// that annotation as text ([`calling`]).
    annotated: Vec<(String, String)>,
    /// With the annotations of those in their markers ([`Take::Forwarded`]).
    /// Made when a forwarding DTO first asks: every source with a rule is
    /// marked, few DTOs forward (cycle 2 round 11: round 10 wrote both texts
    /// for every source, a closure built and printed per rule).
    calling: OnceCell<Vec<String>>,
}

#[cfg(test)]
thread_local! {
    /// How many fields this thread wrote the annotations of.
    static CLOSURE_TEXTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl FieldMarks {
    fn calling(&self) -> &[String] {
        if self.annotated.is_empty() {
            return &self.named;
        }
        self.calling.get_or_init(|| {
            #[cfg(test)]
            CLOSURE_TEXTS.with(|texts| texts.set(texts.get() + 1));
            let lists = self.named.iter().map(|list| {
                let list: TokenStream = list.parse().unwrap_or_default();
                calling(list, &self.annotated).to_string()
            });
            lists.into_list()
        })
    }
}

/// [`FieldMarks`] per field of a struct (`None` for a field without a
/// function).
type Marks = Vec<Option<FieldMarks>>;

/// `list` with the marker of each function of `annotated` (its name, what its
/// rule's closure calls the value) carrying that annotation: the DTO writes
/// such a rule as a closure ([`name_rule_fns`]).
fn calling(list: TokenStream, annotated: &[(String, String)]) -> TokenStream {
    change_custom_rules(list, &mut |args| {
        let mut marker = Marker::read(args)?;
        let (_, value) = annotated.iter().find(|(name, _)| *name == marker.name)?;
        marker.value = Some(value.clone());
        Some(marker.write())
    })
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
    // Where only the source's closure says what its value is, a forwarding DTO
    // repeats that annotation. A DTO of a generic source is declared for the
    // call's arguments (`Page<User>`), so one that names a parameter of the
    // source (`&T`, `&'a str`, `[u8; N]`) or `Self` means another type
    // there, or none: that rule stays a path.
    let params = item.generics.params.iter().map(|param| match param {
        syn::GenericParam::Type(param) => &param.ident,
        syn::GenericParam::Lifetime(param) => &param.lifetime.ident,
        syn::GenericParam::Const(param) => &param.ident,
    });
    let mut own: HashSet<String> = params.map(|ident| ident.unraw().to_string()).collect();
    own.insert("Self".to_string());
    let field = |field: &syn::Field| {
        let (fns, lists) = walk_field(field, &bound, &take, true)?;
        let annotated = fns
            .iter()
            .filter(|rule| rule.annotated && !names_any(rule.value.clone(), &own))
            .map(|rule| (rule.name.clone(), rule.value.to_string()));
        Some(FieldMarks {
            named: lists.iter().map(ToString::to_string).into_list(),
            annotated: annotated.into_list(),
            calling: OnceCell::new(),
        })
    };
    item.fields.iter().map(field).into_list()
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
            Take::Named => &marks.named[..],
            Take::Forwarded => marks.calling(),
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
/// among `attrs` (wherever `partial` moved them) named as functions of
/// `source`, the type as the `schema_type!` call writes it:
/// `custom(<Source>::name)`, or a closure over the annotation the marker
/// carries that calls it ([`calling`]).
///
/// `field` is the source's field the attributes were carried from: a marker
/// is a function name of that field (`__vespera_garde_<field>_<n>`), so it is
/// an identifier whatever a user wrote in a `custom("..")` of its own.
pub fn name_rule_fns(attrs: &mut [syn::Attribute], source: &syn::Type, field: &syn::Ident) {
    let prefix = OnceCell::new();
    let mut named = |args: &TokenStream| {
        let marker = Marker::read(args)?;
        let prefix = prefix.get_or_init(|| format!("{PREFIX}{}_", field.unraw()));
        let ordinal = marker.name.strip_prefix(prefix)?;
        if ordinal.is_empty() || !ordinal.bytes().all(|digit| digit.is_ascii_digit()) {
            return None;
        }
        let name = syn::Ident::new(&marker.name, Span::call_site());
        let function = quote!(<#source>::#name);
        let value: Option<TokenStream> = marker.value.and_then(|value| value.parse().ok());
        Some(match value {
            None => function,
            Some(value) => quote! {
                |__vespera_value: #value, __vespera_context| {
                    (#function)(__vespera_value, __vespera_context)
                }
            },
        })
    };
    for attr in attrs {
        if let syn::Meta::List(list) = &mut attr.meta
            && list.path.is_ident("garde")
        {
            list.tokens = change_custom_rules(std::mem::take(&mut list.tokens), &mut named);
        }
    }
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
