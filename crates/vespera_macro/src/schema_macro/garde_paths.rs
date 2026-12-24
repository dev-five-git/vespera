//! `#[garde(..)]` rules re-rooted at the source module: `schema_type!`
//! emits the DTO at its call site, where a `custom(check_name)` validator,
//! a container `context(Ctx)` type or a constant / static an expression
//! argument names (`length(max = MAX_NAME)`, `pattern(EMAIL_RE)`,
//! `if(cond = ..)`) of the source module does not resolve (E0425 / E0412). Paths the source module neither defines nor
//! imports are kept as written, like the re-rooted serde paths.
//!
//! The walk over an expression lives in `walker.rs`, the meaning of a name in
//! the source module in `resolve.rs`, the names the expression declares in
//! `scope.rs`, the names garde binds around it in `locals.rs`, the names a
//! format string captures in `format.rs`. A field-level `custom(..)` rule of
//! a source that derives `Schema` is not walked at all: it runs in the source
//! module through a hidden function (`rule_fns.rs`).

use std::cell::RefCell;
use std::rc::Rc;

use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;

use super::cfg_eval::{cfg_attr_metas, statically_false};
use super::file_cache::{Tracked, TrackedMemo};
use super::module_scope::{Namespace, path_readable_from};
use crate::tree_walk::{NodeMut, Rewriter as _};

mod format;
mod locals;
mod resolve;
mod rule_fns;
mod scope;
mod walker;

use resolve::{Check, Resolver};
use rule_fns::reroot_marker;
use walker::{Walker, import_around};

pub use locals::{GardeSource, RuleScope};
pub use rule_fns::{
    RuleFn, Take, has_custom_rule, mark_rule_fns, name_rule_fns, no_rule_fns, rule_fns,
};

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

/// The rule list of one `garde(..)` meta re-rooted at its source module:
/// `rules` is the list as text (`None` when the meta holds no rule list and
/// stays as written), `checks` the items the re-rooted paths name.
struct Walked {
    rules: Option<String>,
    checks: Vec<Check>,
    /// Per call site, the first of `checks` it cannot read (its index), while
    /// the modules that decide are unchanged: every DTO of one module asks.
    unreadable: RefCell<TrackedMemo<Option<Vec<String>>, Option<usize>>>,
}

impl Walked {
    /// The first re-rooted path `call_site` cannot read.
    fn unreadable_from(&self, call_site: Option<&[String]>) -> Option<&Check> {
        let key = call_site.map(<[String]>::to_vec);
        let known = self.unreadable.borrow_mut().get(&key);
        let index = known.unwrap_or_else(|| {
            let unreadable = |check: &Check| !path_readable_from(&check.item, check.ns, call_site);
            let entry = Tracked::compute(|| self.checks.iter().position(unreadable));
            let index = *entry.peek();
            self.unreadable.borrow_mut().insert(key, entry);
            index
        });
        index.map(|index| &self.checks[index])
    }
}

/// [`Walked`] for the rule list `tokens` of the module at `module_path`, with
/// the names garde binds around it (`locals`, [`GardeSource`]).
///
/// Memoized per crate layout, module, bound names and rule list while every
/// file the walk read is unchanged (`file_cache::Tracked`): one `schema_type!`
/// walks each rule twice (the readability check, then the emitted attribute),
/// and every DTO of one source walks the same rules again.
fn walked(tokens: &TokenStream, module_path: &[String], locals: &[String]) -> Rc<Walked> {
    type Key = (
        Option<super::crate_layout::CrateLayout>,
        Vec<String>,
        String,
        String,
    );
    thread_local! {
        // Swept like every path-keyed cache (`file_cache::sweep`).
        static WALKS: RefCell<TrackedMemo<Key, Rc<Walked>>> = RefCell::new(TrackedMemo::new());
    }
    let key: Key = (
        super::crate_layout::crate_layout(),
        module_path.to_vec(),
        // One string: every rule of every DTO asks, and no name holds a space.
        locals.join(" "),
        tokens.to_string(),
    );
    if let Some(walked) = WALKS.with(|memo| memo.borrow_mut().get(&key)) {
        return walked;
    }
    let entry = Tracked::compute(|| {
        let mut names = Resolver::new(module_path, locals);
        let rules = reroot_rules(tokens.clone(), &mut names);
        Rc::new(Walked {
            rules: rules.map(|rules| rules.to_string()),
            checks: names.checks,
            unreadable: RefCell::new(TrackedMemo::new()),
        })
    });
    let walked = Rc::clone(entry.peek());
    WALKS.with(|memo| memo.borrow_mut().insert(key, entry));
    walked
}

/// A `garde(..)` meta (the attribute's, or one inside a `cfg_attr`) with the
/// source module's paths re-rooted at `module_path`. The rule list is read
/// back from its text on a first walk as on a memo hit, so both emit the same
/// tokens. The meta is built around them, not parsed: syn reads every token of
/// what it parses, which cost a hit more than the walk it saved the next DTO.
/// `locals` are the names garde binds around the rules ([`GardeSource`]).
pub fn reroot_garde_meta(meta: &syn::Meta, (module_path, locals): RuleScope<'_>) -> syn::Meta {
    let syn::Meta::List(list) = meta else {
        return meta.clone();
    };
    let walked = walked(&list.tokens, module_path, locals);
    let rules = walked
        .rules
        .as_ref()
        .and_then(|rules| rules.parse::<TokenStream>().ok());
    rules.map_or_else(
        || meta.clone(),
        |tokens| {
            syn::Meta::List(syn::MetaList {
                path: list.path.clone(),
                delimiter: list.delimiter.clone(),
                tokens,
            })
        },
    )
}

/// [`reroot_garde_meta`] for a whole `#[garde(..)]` attribute.
pub fn reroot_garde_attr(attr: &syn::Attribute, scope: RuleScope<'_>) -> syn::Attribute {
    syn::Attribute {
        pound_token: attr.pound_token,
        style: attr.style,
        bracket_token: attr.bracket_token,
        meta: reroot_garde_meta(&attr.meta, scope),
    }
}

/// The first garde rule path of `attrs` (the plain `#[garde(..)]`s, and with
/// `conditional` the `cfg_attr` ones unless statically false) naming an item
/// of `module_path` the call site cannot read: the DTO carrying the attribute
/// is emitted there, where a private `check_name` is `E0603`. `None` for an
/// unknown name, which stays as written (documented). `locals` are the names
/// garde binds around the rules ([`GardeSource`]).
pub fn unreadable_garde_path(
    attrs: &[syn::Attribute],
    (module_path, locals): RuleScope<'_>,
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
        let syn::Meta::List(list) = &meta else {
            return None;
        };
        let walked = walked(&list.tokens, module_path, locals);
        let name = &walked.unreadable_from(call_site)?.written;
        Some(syn::Error::new_spanned(
            &meta,
            format!(
                "garde path `{name}` names an item private to its module: make it `pub(crate)`, or declare the DTO in that module"
            ),
        ))
    })
}

/// `ty` with every path it names (its own and its generic arguments') re-rooted
/// at `module_path`: a `value_type = Vec<Wire>` of the source module names
/// `Wire` where the call site cannot see it (SM35-3-M1).
pub fn reroot_type(ty: &mut syn::Type, module_path: &[String]) {
    Walker::of_type(&mut Resolver::new(module_path, &[])).rewrite(NodeMut::Type(ty));
}

/// A rule list re-rooted (`None` when it is not one).
fn reroot_rules(tokens: TokenStream, names: &mut Resolver) -> Option<TokenStream> {
    let rules = syn::parse::Parser::parse2(Rules::parse_terminated, tokens).ok()?;
    let rules = rules.into_iter().map(|rule| reroot_rule(rule, names));
    Some(quote!(#(#rules),*))
}

/// One rule: `custom(..)` / `pattern(..)` / `contains(..)` / `prefix(..)` /
/// `suffix(..)` re-root the paths of their expression, `context(Ctx)` /
/// `context(Ctx as ctx)` re-roots `Ctx`, a `key = expr` argument (`min =
/// MAX`, `cond = ..`) its expression, and any other list (`length(..)`,
/// `range(..)`, `inner(..)`, `if(..)`) is walked; a list that is none of
/// these stays as written.
fn reroot_rule(rule: Rule, names: &mut Resolver) -> Rule {
    match rule {
        Rule::Value(name, mut value) => {
            reroot_expr(&mut value, names);
            Rule::Value(name, value)
        }
        Rule::List(name, args) => {
            let rerooted = match name.to_string().as_str() {
                "custom" => reroot_marker(&args, names).or_else(|| reroot_argument(&args, names)),
                "pattern" | "contains" | "prefix" | "suffix" => reroot_argument(&args, names),
                // `adapt(path)` names a module (or item) of the source module,
                // a path like `custom`'s function (R27-SM2-L2).
                "adapt" => syn::parse2::<syn::Path>(args.clone()).ok().map(|mut path| {
                    names.reroot_or_guess(&mut path, Namespace::Type);
                    path.into_token_stream()
                }),
                "context" => syn::parse::Parser::parse2(parse_context, args.clone())
                    .ok()
                    .map(|(mut ty, binding)| {
                        if let syn::Type::Path(type_path) = &mut ty
                            && type_path.qself.is_none()
                        {
                            names.reroot_or_guess(&mut type_path.path, Namespace::Type);
                        }
                        let binding = binding.map(|name| quote!(as #name));
                        quote!(#ty #binding)
                    }),
                _ => reroot_rules(args.clone(), names),
            };
            Rule::List(name, rerooted.unwrap_or(args))
        }
        Rule::Bare(name) => Rule::Bare(name),
    }
}

/// The expression `args` of a rule re-rooted (`None` when it is none).
fn reroot_argument(args: &TokenStream, names: &mut Resolver) -> Option<TokenStream> {
    let mut expr = syn::parse2::<syn::Expr>(args.clone()).ok()?;
    reroot_expr(&mut expr, names);
    Some(expr.into_token_stream())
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

/// The paths of `expr` resolved in the source module (`f` / `f(args)` of a
/// `custom(..)`, a `MAX` / `EMAIL_RE` constant) wherever they sit: calls,
/// operators, casts (`MAX as usize`), indexing, arrays, tuples, ranges,
/// blocks, closures, macro arguments. `self` (the validated value) stays as
/// written; a `Self::..` was already spelled with the source's name
/// ([`super::transformation::name_self_in_paths`]).
fn reroot_expr(expr: &mut syn::Expr, names: &mut Resolver) {
    Walker::new(names).rewrite(NodeMut::Expr(expr));
    if let Some(imports) = names.take_imports() {
        if !imports.bound.is_empty() {
            Walker::reborrowing(names).rewrite(NodeMut::Expr(expr));
        }
        import_around(expr, &imports);
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_round5;
#[cfg(test)]
mod tests_round6;
#[cfg(test)]
mod tests_round7;
#[cfg(test)]
mod tests_round8;
