//! Path segments as tokens: the `crate::a::B` a generated path is written with,
//! and the identifiers a segment becomes (raw for keywords).

use proc_macro2::TokenStream;
use quote::quote;

/// `[crate, a, B]` -> `crate::a::B` (`""` first = leading `::`).
pub fn path_tokens(segments: &[String]) -> TokenStream {
    let (leading, rest) = match segments.split_first() {
        Some((first, rest)) if first.is_empty() => (quote!(::), rest),
        _ => (TokenStream::new(), segments),
    };
    let idents = rest.iter().map(|segment| segment_ident(segment));
    quote! { #leading #(#idents)::* }
}

/// An identifier for a path segment; keywords other than the path roots
/// become raw identifiers.
pub fn segment_ident(segment: &str) -> syn::Ident {
    let span = proc_macro2::Span::call_site();
    let raw = segment.strip_prefix("r#").unwrap_or(segment);
    if matches!(raw, "crate" | "self" | "super" | "Self") {
        return syn::Ident::new(raw, span);
    }
    // A plain ASCII identifier (the common case, once per emitted segment) is
    // built directly; anything else goes through syn's parser as before.
    let plain = raw != "_"
        && raw.bytes().next().is_some_and(|b| !b.is_ascii_digit())
        && raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if plain {
        return if is_keyword(raw) {
            syn::Ident::new_raw(raw, span)
        } else {
            syn::Ident::new(raw, span)
        };
    }
    syn::parse_str::<syn::Ident>(raw).unwrap_or_else(|_| syn::Ident::new_raw(raw, span))
}

/// The words `syn` refuses to parse as an identifier (its
/// `accept_as_ident`), `_` excepted, plus `gen` (reserved in edition 2024 —
/// `r#gen` is valid in every edition, so it is always written raw).
fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "abstract"
            | "as"
            | "async"
            | "await"
            | "become"
            | "box"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "do"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "final"
            | "fn"
            | "for"
            | "gen"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "macro"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "override"
            | "priv"
            | "pub"
            | "ref"
            | "return"
            | "Self"
            | "self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "try"
            | "type"
            | "typeof"
            | "unsafe"
            | "unsized"
            | "use"
            | "virtual"
            | "where"
            | "while"
            | "yield"
    )
}
