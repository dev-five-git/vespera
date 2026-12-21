//! Parsing the item `#[route]` decorates, and the error for one it cannot
//! parse as a function.

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use super::RouteFnHead;

/// The head of a `#[route]` item (attributes, visibility, signature) with
/// nothing after it: the item's tokens before its final `{ .. }` group.
struct HeadOnly(RouteFnHead);

impl syn::parse::Parse for HeadOnly {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        Ok(Self(RouteFnHead {
            attrs: input.call(syn::Attribute::parse_outer)?,
            vis: input.parse()?,
            sig: input.parse()?,
        }))
    }
}

/// `item` parsed as a [`RouteFnHead`].
///
/// The common shape — the item ends in a `{ .. }` body and everything before
/// it parses as attributes, visibility and signature — is read without ever
/// visiting the body: the body group is split off the top-level token trees,
/// so neither syn's token buffer nor the body check walks the handler's
/// statements (the item is re-emitted as it came either way). Anything else
/// (no body, tokens after it, a head that does not parse) takes the full
/// parse, whose verdict and diagnostics stay the reference: when the split
/// parse succeeds, the full one parses the same head tokens and then finds
/// exactly one `{ .. }` group after them.
pub(super) fn parse_route_fn(item: &TokenStream) -> syn::Result<RouteFnHead> {
    let mut trees: Vec<TokenTree> = item.clone().into_iter().collect();
    if matches!(trees.last(), Some(TokenTree::Group(body)) if body.delimiter() == Delimiter::Brace)
    {
        trees.pop();
        if let Ok(HeadOnly(head)) = syn::parse2(trees.into_iter().collect()) {
            return Ok(head);
        }
    }
    syn::parse2(item.clone())
}

/// The error for an item `#[route]` cannot parse as a function.
///
/// An item that starts like a function (see [`starts_like_fn`]) keeps syn's own
/// message, which names the real fault (a missing comma in the parameter list,
/// a trailing token). Any other item is reported as not a function.
pub(super) fn route_item_error(item: &TokenStream, error: &syn::Error) -> syn::Error {
    if starts_like_fn(item.clone()) {
        syn::Error::new(error.span(), format!("#[route] attribute: {error}"))
    } else {
        syn::Error::new(
            error.span(),
            "#[route] attribute: can only be applied to functions, not other items. Move or remove the attribute.",
        )
    }
}

/// Whether `item` begins like a function declaration: after its attributes,
/// visibility and qualifiers (`pub(..)`, `async`, `const`, `unsafe`,
/// `default`, `extern "abi"`) the keyword is `fn`. A `fn` further on, in a
/// type such as `type H = fn(u8);`, does not make it a function.
fn starts_like_fn(item: TokenStream) -> bool {
    let mut tokens = item.into_iter().peekable();
    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Punct(punct) if punct.as_char() == '#' => {
                tokens.next();
            }
            TokenTree::Ident(ident) => match ident.to_string().as_str() {
                "fn" => return true,
                "pub" => {
                    if matches!(tokens.peek(), Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis)
                    {
                        tokens.next();
                    }
                }
                "async" | "const" | "unsafe" | "default" | "extern" => {}
                _ => return false,
            },
            TokenTree::Literal(_) => {}
            TokenTree::Punct(_) | TokenTree::Group(_) => return false,
        }
    }
    false
}
