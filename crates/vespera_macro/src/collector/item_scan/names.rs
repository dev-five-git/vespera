//! The names a file binds: what its `use` items and `type` aliases bring in, and
//! the types it declares itself.
//!
//! They are read off the text of the items. A `use` is a dozen tokens, but most
//! files of a crate are read after every edit, and a parse of those tokens costs
//! more than the walk over the rest of the file.

use std::ops::Range;

use quote::quote;

use super::lexer::{Kind, Lexer};
use crate::parser::ident_text;

/// One name a `use` item or a `type` alias of a file, or of an inline module of
/// it, binds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Import {
    /// The inline `mod`s around the item.
    pub chain: Vec<String>,
    /// The path it names, as written (`shared::Row`); a leading `::` is an empty
    /// first segment. Empty for an alias, whose target may take arguments.
    pub path: Vec<String>,
    /// The name it binds: `Row`, or `Page` for `shared::Row as Page`.
    pub name: String,
}

/// The names a file binds.
#[derive(Debug, Default, PartialEq, Eq)]
pub(in crate::collector) struct Names {
    pub(in crate::collector) imports: Vec<Import>,
    /// The structs and enums at the top of the file.
    pub(in crate::collector) types: Vec<String>,
    /// Whether one of its own `use` items (none of an inline module) is a glob.
    pub(in crate::collector) globs: bool,
}

/// `word` without the `r#` of a raw ident.
pub(super) fn unraw(word: &str) -> String {
    word.trim_start_matches("r#").to_owned()
}

impl Names {
    /// The names `items` bind, for a file only the parser can read.
    pub(super) fn of(items: &[syn::Item]) -> Self {
        let mut names = Self::default();
        names.add_items(items, &mut Vec::new());
        names
    }

    fn add_items(&mut self, items: &[syn::Item], chain: &mut Vec<String>) {
        for item in items {
            match item {
                syn::Item::Use(syn::ItemUse {
                    leading_colon,
                    tree,
                    ..
                }) => {
                    let text = quote!(#leading_colon #tree).to_string();
                    self.add_use(&text, 0..text.len(), chain);
                }
                syn::Item::Type(alias) => self.add_alias(ident_text(&alias.ident), chain),
                syn::Item::Struct(syn::ItemStruct { ident, .. })
                | syn::Item::Enum(syn::ItemEnum { ident, .. })
                    if chain.is_empty() =>
                {
                    self.types.push(ident_text(ident));
                }
                syn::Item::Mod(syn::ItemMod {
                    ident,
                    content: Some((_, items)),
                    ..
                }) => {
                    chain.push(ident_text(ident));
                    self.add_items(items, chain);
                    chain.pop();
                }
                _ => {}
            }
        }
    }

    /// Adds the alias `name`, declared in the inline module `chain`.
    pub(super) fn add_alias(&mut self, name: String, chain: &[String]) {
        self.imports.push(Import {
            chain: chain.to_vec(),
            path: Vec::new(),
            name,
        });
    }

    /// Adds what a `use` item in the inline module `chain` binds: `text` holds
    /// what it imports in `range`, between the `use` and the `;`.
    pub(super) fn add_use(&mut self, text: &str, range: Range<usize>, chain: &[String]) {
        // Tokens that do not lex import nothing: rustc refuses the file.
        let _ = self.add_trees(text, range, &[], chain);
    }

    /// Adds what the trees in `range` bind (`a::b`, `c as d`, `e::{..}`, `f::*`,
    /// a `,` between two), each below the path `prefix`.
    fn add_trees(
        &mut self,
        text: &str,
        range: Range<usize>,
        prefix: &[String],
        chain: &[String],
    ) -> Option<()> {
        let tokens = Lexer::new(text, range).trees()?;
        for tree in tokens.split(|token| token.kind == Kind::Punct(b',')) {
            let mut path = prefix.to_vec();
            if tree
                .first()
                .is_some_and(|token| token.kind == Kind::Punct(b':'))
            {
                path.push(String::new());
            }
            let mut words = Vec::new();
            for token in tree {
                match token.kind {
                    Kind::Word => words.push(text.get(token.start..token.end)?),
                    Kind::Punct(b'*') if chain.is_empty() => self.globs = true,
                    _ => {}
                }
            }
            // `as` is a keyword: between two words it renames.
            let name = match *words.as_slice() {
                [.., "as", name] => {
                    words.truncate(words.len() - 2);
                    Some(unraw(name))
                }
                _ => None,
            };
            path.extend(words.into_iter().map(unraw));
            match tree.last().map(|token| (token.kind, token.inside())) {
                Some((Kind::Group(b'{'), inside)) => self.add_trees(text, inside, &path, chain)?,
                Some((Kind::Word, _)) => {
                    // `use a::b::{self};` names `b`.
                    if path.len() > 1 && path.last().is_some_and(|last| last == "self") {
                        path.pop();
                    }
                    if let Some(name) = name.or_else(|| path.last().cloned()) {
                        let chain = chain.to_vec();
                        self.imports.push(Import { chain, path, name });
                    }
                }
                // A glob binds no name of its own; nothing follows a last `,`.
                _ => {}
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// `chain|path|name` of each import.
    fn shown(names: &Names) -> Vec<String> {
        let imports = names.imports.iter();
        imports
            .map(|import| {
                let (chain, path) = (import.chain.join("::"), import.path.join("::"));
                format!("{chain}|{path}|{}", import.name)
            })
            .collect()
    }

    /// Every form of a `use` tree, read off the text and off a parse of it.
    #[rstest]
    #[case::one("use a::b;", &["|a::b|b"], false)]
    #[case::crate_itself("use krate;", &["|krate|krate"], false)]
    #[case::renamed("pub(crate) use a::b as c;", &["|a::b|c"], false)]
    #[case::renamed_crate("use a as b;", &["|a|b"], false)]
    #[case::unnamed("use a::B as _;", &["|a::B|_"], false)]
    #[case::raw("use r#a::r#type as r#match;", &["|a::type|match"], false)]
    #[case::leading("use ::a::b;", &["|::a::b|b"], false)]
    #[case::leading_group("use ::{a, b::c};", &["|::a|a", "|::b::c|c"], false)]
    #[case::group("use a::{b, c as d, e::{f, g::h}, i::*,};",
        &["|a::b|b", "|a::c|d", "|a::e::f|f", "|a::e::g::h|h"], true)]
    #[case::group_alone("use {a::b, c};", &["|a::b|b", "|c|c"], false)]
    #[case::itself("use a::b::{self, c}; use a::b::{self as d};",
        &["|a::b|b", "|a::b::c|c", "|a::b|d"], false)]
    #[case::relative("use self::a; use super::super::b; use crate::c;",
        &["|self::a|a", "|super::super::b|b", "|crate::c|c"], false)]
    #[case::crate_renamed("use crate as root; use super as parent;",
        &["|crate|root", "|super|parent"], false)]
    #[case::glob("use a::*;", &[], true)]
    #[case::glob_alone("use *;", &[], true)]
    #[case::empty("use a::{};", &[], false)]
    #[case::spaced("use a /* x */ :: // y\n { b , c  as\nd };", &["|a::b|b", "|a::c|d"], false)]
    #[case::alias("type A<T> = Vec<T>; pub type r#B = u8;", &["||A", "||B"], false)]
    #[case::in_a_module("mod m { use a::*; use b::c; mod r#n { type D = u8; use e; } } use f;",
        &["m|b::c|c", "m::n||D", "m::n|e|e", "|f|f"], false)]
    fn what_the_items_bind(#[case] text: &str, #[case] expected: &[&str], #[case] globs: bool) {
        let scan = super::super::scan(text).unwrap();
        assert!(scan.places.is_some(), "{text}");
        assert_eq!(shown(&scan.names), expected);
        assert_eq!(scan.names.globs, globs);
        assert_eq!(scan.names, Names::of(&syn::parse_file(text).unwrap().items));
    }

    /// The types of the file itself, none of a module, a fn body or a union.
    #[test]
    fn the_types_at_the_top() {
        let text = "struct A; pub enum r#type { B } mod m { struct C; } fn f() { struct D; } \
                    union E { a: u8 } #[cfg(test)] struct F;";
        let names = super::super::scan(text).unwrap().names;
        assert_eq!(names.types, ["A", "type", "F"]);
        assert_eq!(names, Names::of(&syn::parse_file(text).unwrap().items));
    }

    /// Tokens that end inside a group or a comment bind nothing.
    #[test]
    fn a_broken_import_binds_nothing() {
        let mut names = Names::default();
        for text in ["a::{b", "a::{b, /* c}"] {
            names.add_use(text, 0..text.len(), &[]);
        }
        assert_eq!(names, Names::default());
    }
}
