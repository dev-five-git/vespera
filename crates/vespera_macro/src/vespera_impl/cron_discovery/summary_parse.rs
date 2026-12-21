//! The parse the cron walk summarises a file from: only the items
//! [`super::summary`] reads are built.
//!
//! The walk looks at `use` and `mod` items and at function heads, never at a
//! type definition or an `impl` block, yet those are the bulk of a route or
//! model file (`#[derive(Schema)]` structs). Here a `struct`, `enum`, `trait`
//! or `impl` item is skipped as tokens after its attributes and visibility, a
//! top-level function keeps its signature with its body skipped (the
//! `file_cache::shallow` trick, the body's leading inner attributes joined to
//! the item's like `syn::ItemFn` keeps them: a `#![cfg(..)]` there gates the
//! job), an inline `mod` is parsed the same way recursively, and every other
//! item is parsed in full by `syn`.
//!
//! A skipped item ends at its first top-level `;` or `{ .. }` group. A brace
//! group can also sit inside a generic argument list (`impl Foo<{ N }> for
//! X {}`); the item then ends early and the rest (`> for X {}`) starts with a
//! token no item starts with, so the parse fails and the file is parsed in
//! full instead: the summary is never built from a misread item list. A file
//! the shallow parse rejects for any reason (a shebang, frontmatter, a BOM or
//! a real syntax error) falls back to `syn::parse_file` the same way.

use syn::parse::{Parse, ParseStream};

struct SummaryFile(syn::File);

impl Parse for SummaryFile {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let attrs = input.call(syn::Attribute::parse_inner)?;
        Ok(Self(syn::File {
            shebang: None,
            frontmatter: None,
            attrs,
            items: summary_items(input)?,
        }))
    }
}

/// The items of a file or of an inline module's braces, skipped ones left out.
fn summary_items(input: ParseStream<'_>) -> syn::Result<Vec<syn::Item>> {
    let mut items = Vec::new();
    while !input.is_empty() {
        if let Some(item) = summary_item(input)? {
            items.push(item);
        }
    }
    Ok(items)
}

/// What an item looks like after its attributes and visibility.
enum Shape {
    /// `fn` head with a `{ .. }` body.
    Fn(Box<syn::ItemFn>),
    /// `mod name;` / `mod name { .. }` (`unsafe` allowed).
    Mod,
    /// `struct` / `enum` / `trait` / `impl` (`unsafe` allowed before the last two).
    Skipped,
    /// Anything else: parsed in full.
    Other,
}

fn shape(input: ParseStream<'_>) -> Shape {
    let fork = input.fork();
    let head = (|| {
        let attrs = fork.call(syn::Attribute::parse_outer)?;
        let vis: syn::Visibility = fork.parse()?;
        Ok::<_, syn::Error>((attrs, vis))
    })();
    let Ok((attrs, vis)) = head else {
        return Shape::Other;
    };
    if fork.peek(syn::Token![mod])
        || (fork.peek(syn::Token![unsafe]) && fork.peek2(syn::Token![mod]))
    {
        return Shape::Mod;
    }
    if fork.peek(syn::Token![struct])
        || fork.peek(syn::Token![enum])
        || fork.peek(syn::Token![trait])
        || fork.peek(syn::Token![impl])
        || (fork.peek(syn::Token![unsafe])
            && (fork.peek2(syn::Token![trait]) || fork.peek2(syn::Token![impl])))
    {
        return Shape::Skipped;
    }
    let function = (|| {
        let sig: syn::Signature = fork.parse()?;
        let body;
        let brace_token = syn::braced!(body in fork);
        let mut attrs = attrs;
        attrs.extend(body.call(syn::Attribute::parse_inner)?);
        body.parse::<proc_macro2::TokenStream>()?;
        Ok::<_, syn::Error>(syn::ItemFn {
            attrs,
            vis,
            modifiers: syn::FnModifiers::default(),
            sig,
            block: Box::new(syn::Block {
                brace_token,
                stmts: Vec::new(),
            }),
        })
    })();
    function.map_or(Shape::Other, |function| {
        syn::parse::discouraged::Speculative::advance_to(input, &fork);
        Shape::Fn(Box::new(function))
    })
}

/// One item: `None` for a skipped one.
fn summary_item(input: ParseStream<'_>) -> syn::Result<Option<syn::Item>> {
    match shape(input) {
        Shape::Fn(function) => Ok(Some(syn::Item::Fn(*function))),
        Shape::Mod => summary_mod(input).map(|module| Some(syn::Item::Mod(module))),
        Shape::Skipped => skip_item(input).map(|()| None),
        Shape::Other => input.parse().map(Some),
    }
}

/// A `mod` item, an inline one's items summarised recursively. Inner
/// attributes join the outer ones, as `syn::ItemMod` keeps them.
fn summary_mod(input: ParseStream<'_>) -> syn::Result<syn::ItemMod> {
    let mut attrs = input.call(syn::Attribute::parse_outer)?;
    let vis: syn::Visibility = input.parse()?;
    let unsafety: Option<syn::Token![unsafe]> = input.parse()?;
    let mod_token: syn::Token![mod] = input.parse()?;
    let ident: syn::Ident = input.parse()?;
    if input.peek(syn::Token![;]) {
        return Ok(syn::ItemMod {
            attrs,
            vis,
            unsafety,
            mod_token,
            ident,
            content: None,
            semi: Some(input.parse()?),
        });
    }
    let body;
    let brace = syn::braced!(body in input);
    attrs.extend(body.call(syn::Attribute::parse_inner)?);
    Ok(syn::ItemMod {
        attrs,
        vis,
        unsafety,
        mod_token,
        ident,
        content: Some((brace, summary_items(&body)?)),
        semi: None,
    })
}

/// Consume a skipped item through its first top-level `;` or `{ .. }` group;
/// an item that runs to the end of the input is an error (see the module docs).
fn skip_item(input: ParseStream<'_>) -> syn::Result<()> {
    input.call(syn::Attribute::parse_outer)?;
    input.parse::<syn::Visibility>()?;
    while !input.is_empty() {
        if input.peek(syn::Token![;]) {
            input.parse::<syn::Token![;]>()?;
            return Ok(());
        }
        if let proc_macro2::TokenTree::Group(group) = input.parse::<proc_macro2::TokenTree>()?
            && group.delimiter() == proc_macro2::Delimiter::Brace
        {
            return Ok(());
        }
    }
    Err(input.error("unterminated item"))
}

/// `content` parsed for the cron walk (see the module docs), in full by
/// `syn::parse_file` when the summary parse fails; `None` when neither parses.
pub(super) fn parse_summary(content: &str) -> Option<syn::File> {
    syn::parse_str::<SummaryFile>(content)
        .map(|file| file.0)
        .or_else(|_| syn::parse_file(content))
        .ok()
}

#[cfg(test)]
mod tests {
    use quote::ToTokens;
    use rstest::rstest;

    use super::*;

    /// The kept items of `source`, rendered (skipped items absent, fn bodies
    /// empty).
    fn kept(source: &str) -> Vec<String> {
        parse_summary(source)
            .expect("parses")
            .items
            .iter()
            .map(|item| item.to_token_stream().to_string())
            .collect()
    }

    #[rstest]
    #[case::struct_enum_trait_impl(
        "#[derive(Schema)] pub struct A { pub x: u8 } enum B { X } pub(crate) trait C { fn f(); } \
         impl A { fn g() {} } unsafe impl Send for A {} unsafe trait D {} struct T(u8); struct U;",
        &[]
    )]
    #[case::use_and_fn(
        "use vespera::cron as job; #[job(\"* * * * * *\")] pub async fn tick() { body(); }",
        &["use vespera :: cron as job ;", "# [job (\"* * * * * *\")] pub async fn tick () { }"]
    )]
    #[case::other_items_in_full(
        "const X: u8 = { 1 }; static Y: u8 = 2; type Z = u8; macro_rules! m { () => {} } m!(); \
         extern crate alloc;",
        &["const X : u8 = { 1 } ;", "static Y : u8 = 2 ;", "type Z = u8 ;",
          "macro_rules ! m { () => { } }", "m ! () ;", "extern crate alloc ;"]
    )]
    #[case::file_mod("#[cfg(unix)] #[path = \"x.rs\"] pub mod a; unsafe mod b;",
        &["# [cfg (unix)] # [path = \"x.rs\"] pub mod a ;", "unsafe mod b ;"])]
    #[case::inline_mod_summarised(
        "mod a { #![cfg(test)] struct S { x: u8 } use super::*; fn f() { g() } }",
        &["mod a { # ! [cfg (test)] use super :: * ; fn f () { } }"]
    )]
    // L6: the body's leading inner attributes are the item's (as in `syn`).
    #[case::fn_inner_attributes(
        "#[job(\"* * * * * *\")] pub async fn tick() { #![cfg(feature = \"x\")] body(); }",
        &["# [job (\"* * * * * *\")] pub async fn tick () { # ! [cfg (feature = \"x\")] }"]
    )]
    fn keeps_what_the_walk_reads(#[case] source: &str, #[case] expected: &[&str]) {
        assert_eq!(kept(source), expected);
    }

    /// A summary parse that would end an item early falls back to the full
    /// parse: the brace of a const generic argument, or a skipped item with no
    /// end. A shebang (which only `parse_file` strips) falls back too.
    #[rstest]
    #[case::const_generic_brace("impl Foo<{ 1 }> for X {} use a::b;")]
    #[case::shebang("#!/usr/bin/env run\nstruct S; use a::b;")]
    fn falls_back_to_the_full_parse(#[case] source: &str) {
        let summary = parse_summary(source).expect("parses");
        let full = syn::parse_file(source).expect("full parse");
        assert_eq!(
            summary.items.len(),
            full.items.len(),
            "the full parse keeps every item"
        );
    }

    #[test]
    fn unterminated_and_invalid_items() {
        // `struct S` without an end is an error in both parses.
        assert!(parse_summary("struct S").is_none());
        assert!(parse_summary("fn").is_none());
        // An attribute that does not parse fails both parses.
        assert!(parse_summary("#[] fn f() {}").is_none());
        // A syntax error inside a skipped body is not seen (the file fails to
        // compile anyway); the items around it are still summarised.
        assert_eq!(kept("struct S { x: } use a::b;"), ["use a :: b ;"]);
    }

    /// On ordinary files the summary keeps exactly the `use` / `mod` / fn-head
    /// items the full parse yields.
    #[test]
    fn matches_the_full_parse_on_kept_items() {
        let source = "#![allow(unused)]\nuse serde::Serialize;\n#[derive(Serialize)] pub struct R { pub id: u64 }\n\
                      #[vespera::route(get, path = \"/r\")] pub async fn h() -> Json<R> { Json(R { id: 0 }) }\n\
                      pub mod inner { use super::*; #[vespera::cron(\"0 * * * * *\")] pub async fn job() {} }\n";
        let summary = parse_summary(source).unwrap();
        let full = syn::parse_file(source).unwrap();
        assert_eq!(summary.attrs.len(), full.attrs.len());
        let heads = |items: &[syn::Item]| -> Vec<String> {
            items
                .iter()
                .filter_map(|item| match item {
                    syn::Item::Use(_) | syn::Item::Mod(_) => {
                        Some(item.to_token_stream().to_string())
                    }
                    syn::Item::Fn(function) => {
                        let (attrs, vis, sig) = (&function.attrs, &function.vis, &function.sig);
                        Some(quote::quote!(#(#attrs)* #vis #sig).to_string())
                    }
                    _ => None,
                })
                .collect()
        };
        let full_heads = heads(&full.items);
        let summary_heads = heads(&summary.items);
        // The inline module's fn bodies are empty in the summary only.
        assert_eq!(summary_heads[..2], full_heads[..2]);
        assert!(summary_heads[2].starts_with("pub mod inner { use super :: * ;"));
    }
}
