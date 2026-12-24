//! What `schema_type!` writes into a `custom(..)` in place of the rule a
//! hidden function stands for, while its other passes read the attributes.

use proc_macro2::{Delimiter, Group, Literal, TokenStream, TokenTree};
use quote::ToTokens;

use super::super::resolve::Resolver;
use super::PREFIX;

/// The marker of one rule: a string literal, alone in its `custom(..)`. No
/// rule a user writes is one (garde calls it: a string there never compiled),
/// and every other string of a rule is the user's, whatever it holds.
///
/// It names no path, so the walker leaves it alone; the one type it may carry
/// is re-rooted there ([`reroot_marker`]).
pub(super) struct Marker {
    /// The function's name.
    pub name: String,
    /// What the source's closure calls the value, when only it says so and
    /// the DTO has to repeat it (`Take::Forwarded`).
    pub value: Option<String>,
}

impl Marker {
    /// The marker `args`, the arguments of a `custom(..)`, are.
    pub fn read(args: &TokenStream) -> Option<Self> {
        let mut args = args.clone().into_iter();
        let (Some(TokenTree::Literal(literal)), None) = (args.next(), args.next()) else {
            return None;
        };
        let text = literal.to_string();
        if !text.strip_prefix('"')?.starts_with(PREFIX) {
            return None;
        }
        let text = syn::parse_str::<syn::LitStr>(&text).ok()?.value();
        // No identifier holds a space.
        let (name, value) = text
            .split_once(' ')
            .map_or((&*text, None), |(name, value)| (name, Some(value)));
        Some(Self {
            name: name.to_string(),
            value: value.map(str::to_string),
        })
    }

    pub fn write(&self) -> TokenStream {
        let Self { name, value } = self;
        let text = value.as_ref().map(|value| format!("{name} {value}"));
        Literal::string(text.as_ref().unwrap_or(name)).into_token_stream()
    }
}

/// The marker `args` with the type it carries re-rooted at the source module
/// (`None` when they are no marker) as a field's type is: a closure with
/// imports around it is one the DTO's own derive could write no function for.
/// Where a name of the type cannot be placed, the rule stays the path of its
/// function, which names nothing else.
pub fn reroot_marker(args: &TokenStream, names: &mut Resolver) -> Option<TokenStream> {
    let mut marker = Marker::read(args)?;
    let Some(value) = marker.value.take() else {
        return Some(args.clone());
    };
    marker.value = syn::parse_str::<syn::Type>(&value).ok().and_then(|mut ty| {
        let placed = names.reroot_annotation(&mut ty);
        placed.then(|| ty.to_token_stream().to_string())
    });
    Some(marker.write())
}

/// The rule list `list` with the arguments of each `custom(..)` rule, also
/// under an `inner(..)` / `if(..)`, replaced by what `change` makes of them
/// (`None`: kept as they are). Only the place a rule stands in counts: a call
/// `custom("..")` in the expression of a `cond = ..` is no rule.
pub(super) fn change_custom_rules(
    list: TokenStream,
    change: &mut dyn FnMut(&TokenStream) -> Option<TokenStream>,
) -> TokenStream {
    // Whether the next token starts a rule, and the name that started the
    // rule when it was the last one read.
    let (mut starts, mut rule) = (true, None);
    let trees = list.into_iter().map(|tree| {
        let first = std::mem::take(&mut starts);
        let name: Option<String> = rule.take();
        match &tree {
            TokenTree::Punct(punct) => starts = punct.as_char() == ',',
            TokenTree::Ident(ident) if first => rule = Some(ident.to_string()),
            TokenTree::Group(group) if group.delimiter() == Delimiter::Parenthesis => {
                let changed = match name.as_deref() {
                    Some("custom") => change(&group.stream()),
                    Some("inner" | "if") => Some(change_custom_rules(group.stream(), change)),
                    _ => None,
                };
                if let Some(changed) = changed {
                    let mut changed = Group::new(Delimiter::Parenthesis, changed);
                    changed.set_span(group.span());
                    return TokenTree::Group(changed);
                }
            }
            _ => {}
        }
        tree
    });
    trees.collect()
}
