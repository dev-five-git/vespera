//! A file as the derive of one of its types reads it: the items that import or declare a
//! name, and where each name stands.

use std::cell::OnceCell;
use std::ops::{Range, RangeInclusive};

use proc_macro2::LineColumn;

use super::lexer::{self, Kind, Lexer, Token};
use super::places::Lines;
use super::{Found, Item, Items, whole};

/// An item that imports or declares a name, or that has such an item inside.
pub struct Outlined<'a> {
    pub item: OutlinedItem<'a>,
    /// Its outer attributes as written, and the inner ones of an inline module.
    pub attributes: [&'a str; 2],
    /// Whether one of them may gate it: whether `cfg` or `cfg_attr` is a word of theirs.
    pub gated: bool,
    /// Where its name stands; of an [`OutlinedItem::Whole`], where it starts.
    pub at: LineColumn,
}

/// What an [`Outlined`] item is, with its name as written.
pub enum OutlinedItem<'a> {
    /// What a `use` imports, for [`super::leaves`].
    Use(&'a str),
    /// `extern crate name as alias;`
    ExternCrate {
        name: &'a str,
        alias: &'a str,
    },
    Struct(&'a str),
    Enum(&'a str),
    /// A union or a trait.
    Named(&'a str),
    /// A `type` alias, with its text past the attributes.
    Alias(&'a str, &'a str),
    /// A module, with what its braces hold when it is an inline one.
    Module(&'a str, Option<Within<'a>>),
    /// An item with another one inside, in a body or in a block of its head.
    Whole(Whole<'a>),
}

/// What the braces of an inline module hold.
pub struct Within<'a> {
    /// From the line of the opening brace to that of the closing one.
    pub lines: RangeInclusive<usize>,
    pub items: Vec<Outlined<'a>>,
}

/// An item only a parse can tell the parts of.
pub struct Whole<'a> {
    text: &'a str,
    parsed: OnceCell<Option<Box<syn::Item>>>,
}

impl Whole<'_> {
    /// What `read` makes of the item, parsed once with the fallback forced: its spans are
    /// positions in its own text ([`placed`]). `None` when it does not parse.
    ///
    /// The fallback stays forced for `read`, and nothing of the item may leave it (as with
    /// `file_cache::with_fallback_parse`): the text of a type or of a `#[cfg]` is written
    /// through tokens, which outside of it are the compiler's and panic when they are given
    /// one of the fallback's.
    pub fn read<T>(&self, read: impl FnOnce(&syn::Item) -> T) -> Option<T> {
        let _forced = crate::schema_macro::file_cache::force_fallback();
        let parsed = self.parsed.get_or_init(|| syn::parse_str(self.text).ok());
        parsed.as_deref().map(read)
    }
}

/// Where the position `at` in the text of a [`Whole`] item is in the file, for one that
/// starts at `origin`.
pub const fn placed(origin: LineColumn, at: LineColumn) -> LineColumn {
    LineColumn {
        line: origin.line + at.line - 1,
        column: at.column + if at.line == 1 { origin.column } else { 0 },
    }
}

/// The items of the file `content` that import or declare a name, in order; `None` for a
/// file only the parser can cut.
pub fn outline(content: &str) -> Option<Vec<Outlined<'_>>> {
    let range = whole(content);
    let mut lines = Lines::new(content, range.start);
    outlined(content, &Items::of(content, range)?, &mut lines)
}

/// [`outline`] of the items `found` in `text`.
fn outlined<'a>(text: &'a str, found: &Items, lines: &mut Lines<'a>) -> Option<Vec<Outlined<'a>>> {
    let mut items = Vec::new();
    for item in &found.items {
        let whole = holds_another(text, item);
        let start = if whole { item.start } else { item.name.start };
        let (line, column) = lines.position(start);
        let name = text.get(item.name.start..item.name.end)?;
        let mut inner = 0..0;
        let kind = match (item.item, item.body.clone()) {
            _ if whole => OutlinedItem::Whole(Whole {
                text: text.get(item.start..item.end)?,
                parsed: OnceCell::new(),
            }),
            (Item::Mod, Some(body)) => inline_module(text, name, body, &mut inner, lines)?,
            (Item::Mod, None) => OutlinedItem::Module(name, None),
            (Item::Use, _) => OutlinedItem::Use(text.get(item.name.end..item.end - 1)?),
            (Item::ExternCrate, _) => {
                let words = Lexer::new(text, item.name.end..item.end - 1).trees()?;
                let word = |token: &Token| text.get(token.start..token.end);
                let [name, _, alias] = words.as_slice() else {
                    continue;
                };
                let (name, alias) = (word(name)?, word(alias)?);
                OutlinedItem::ExternCrate { name, alias }
            }
            (Item::Struct, _) => OutlinedItem::Struct(name),
            (Item::Enum, _) => OutlinedItem::Enum(name),
            // Not the alias of a trait, which has no body.
            (Item::Union, _) | (Item::Trait, Some(_)) => OutlinedItem::Named(name),
            (Item::Alias, _) => OutlinedItem::Alias(name, text.get(item.head..item.end)?),
            _ => continue,
        };
        let outer = item.start..item.head;
        items.push(Outlined {
            item: kind,
            gated: lexer::holds_gate(text, outer.clone()) || lexer::holds_gate(text, inner.clone()),
            attributes: [text.get(outer)?, text.get(inner)?],
            at: LineColumn { line, column },
        });
    }
    Some(items)
}

/// The module `name` with the items its `body` holds; its own inner attributes stand at
/// `inner`.
fn inline_module<'a>(
    text: &'a str,
    name: &'a str,
    body: Range<usize>,
    inner: &mut Range<usize>,
    lines: &mut Lines<'a>,
) -> Option<OutlinedItem<'a>> {
    let (opened, closed) = (body.start - 1, body.end);
    let found = Items::of(text, body)?;
    inner.clone_from(&found.inner);
    let from = lines.position(opened).0;
    let items = outlined(text, &found, lines)?;
    let lines = from..=lines.position(closed).0;
    Some(OutlinedItem::Module(name, Some(Within { lines, items })))
}

/// Whether another item is written in `item`: in its body, or in a block of its head. Not
/// asked of a module, whose items are read themselves.
fn holds_another(text: &str, item: &Found) -> bool {
    let rest = |item: &Found| item.name.end..item.end;
    match (item.item, item.body.clone()) {
        (Item::Mod | Item::Use | Item::ExternCrate | Item::Macro, _) => false,
        // An associated item starts with one of the words that takes an item too.
        (Item::Impl | Item::Trait, Some(body)) => {
            let within =
                |item: &Found| item.item != Item::Macro && lexer::holds_item(text, rest(item));
            lexer::holds_item(text, item.name.end..body.start)
                || Items::of(text, body).is_none_or(|body| body.items.iter().any(within))
        }
        _ => lexer::holds_item(text, rest(item)),
    }
}

/// The names the `#[derive(..)]`s among `attributes` list, each the last segment of its
/// path as written.
pub fn derive_names(attributes: &str) -> Vec<&str> {
    let word = |token: &Token| attributes.get(token.start..token.end);
    let trees = |range| Lexer::new(attributes, range).trees().unwrap_or_default();
    let mut names = Vec::new();
    for attribute in trees(0..attributes.len()) {
        if attribute.kind != Kind::Group(b'[') {
            continue;
        }
        if let [name, list] = trees(attribute.inside()).as_slice()
            && word(name) == Some("derive")
        {
            let listed = trees(list.inside());
            for path in listed.split(|token| token.kind == Kind::Punct(b',')) {
                let last = path.iter().rfind(|token| token.kind == Kind::Word);
                names.extend(last.and_then(word));
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// One line per item, those of a module indented below it, with the lines of its braces.
    fn shown(items: &[Outlined<'_>], depth: usize) -> Vec<String> {
        let mut lines = Vec::new();
        for Outlined {
            item,
            attributes: [outer, inner],
            gated,
            at,
        } in items
        {
            let (kind, text, within) = match item {
                OutlinedItem::Use(tree) => ("use", (*tree).to_owned(), None),
                OutlinedItem::ExternCrate { name, alias } => {
                    ("crate", format!("{name}>{alias}"), None)
                }
                OutlinedItem::Struct(name) => ("struct", (*name).to_owned(), None),
                OutlinedItem::Enum(name) => ("enum", (*name).to_owned(), None),
                OutlinedItem::Named(name) => ("named", (*name).to_owned(), None),
                OutlinedItem::Alias(name, text) => ("alias", format!("{name} {text}"), None),
                OutlinedItem::Module(name, within) => ("mod", (*name).to_owned(), within.as_ref()),
                OutlinedItem::Whole(whole) => ("whole", whole.text.to_owned(), None),
            };
            let gate = if *gated { " gated" } else { "" };
            let braces = within.map_or_else(String::new, |within: &Within<'_>| {
                format!(" {}-{}", within.lines.start(), within.lines.end())
            });
            let indent = "  ".repeat(depth);
            lines.push(format!(
                "{indent}{kind} {} @{}:{}{gate}{braces} [{}|{}]",
                text.trim(),
                at.line,
                at.column,
                outer.trim(),
                inner.trim(),
            ));
            lines.extend(
                within
                    .into_iter()
                    .flat_map(|within| shown(&within.items, depth + 1)),
            );
        }
        lines
    }

    #[rstest]
    #[case::kinds(
        "use a::{b, c as d};\nextern crate e as f; extern crate g;\npub struct H<T>(T);\nenum I { J }\nunion K { l: u8 }\ntype M = u8;\npub trait N { fn o(&self) {} const P: u8; }\nmod q;",
        &[
            "use a::{b, c as d} @1:0 [|]",
            "crate e>f @2:7 [|]",
            "struct H @3:11 [|]",
            "enum I @4:5 [|]",
            "named K @5:6 [|]",
            "alias M type M = u8; @6:5 [|]",
            "named N @7:10 [|]",
            "mod q @8:4 [|]",
        ]
    )]
    #[case::items_that_name_nothing(
        "fn a(x: u8) -> u8 { x }\nimpl B { const C: u8 = 1; fn d() {} type E = u8; m! { fn f() {} } }\nmacro_rules! g { () => { struct H; } }\ng!();\nconst I: u8 = { 1 };\nstatic J: u8 = 2;\ntrait K = L;",
        &[]
    )]
    #[case::attributes_and_modules(
        "/// Docs with a cfg.\n#[derive(Schema)]\nstruct A;\n#[cfg(unix)]\nmod b {\n    #![allow(x)]\n    #[serde(rename = \"cfg\")] enum C {}\n    mod d { #![cfg(test)] type E = u8; }\n}\nstruct F;",
        &[
            "struct A @3:7 [/// Docs with a cfg.\n#[derive(Schema)]|]",
            "mod b @5:4 gated 5-9 [#[cfg(unix)]|#![allow(x)]]",
            "  enum C @7:34 [#[serde(rename = \"cfg\")]|]",
            "  mod d @8:8 gated 8-8 [|#![cfg(test)]]",
            "    alias E type E = u8; @8:31 [|]",
            "struct F @10:7 [|]",
        ]
    )]
    #[case::items_with_items_inside(
        "#[a] fn b() { struct C; }\nstruct D { e: fn(u8) }\nstruct F([u8; { use g::H; 1 }]);\nimpl I { fn j() { use k; } }\ntrait L { fn m() { enum N {} } }\nimpl O for fn() {}\nconst P: u8 = { fn q() {} 1 };\nextern \"C\" { fn r(); }\nimpl S { default fn t() {} }",
        &[
            "whole #[a] fn b() { struct C; } @1:0 [#[a]|]",
            "whole struct D { e: fn(u8) } @2:0 [|]",
            "whole struct F([u8; { use g::H; 1 }]); @3:0 [|]",
            "whole impl I { fn j() { use k; } } @4:0 [|]",
            "whole trait L { fn m() { enum N {} } } @5:0 [|]",
            "whole impl O for fn() {} @6:0 [|]",
            "whole const P: u8 = { fn q() {} 1 }; @7:0 [|]",
            "whole extern \"C\" { fn r(); } @8:0 [|]",
            "whole impl S { default fn t() {} } @9:0 [|]",
        ]
    )]
    #[case::columns_are_characters("\u{feff}mod 가 { struct 나; } struct 다;", &[
        "mod 가 @1:4 1-1 [|]",
        "  struct 나 @1:15 [|]",
        "struct 다 @1:27 [|]",
    ])]
    fn the_items_of_a_file(#[case] text: &str, #[case] expected: &[&str]) {
        assert_eq!(shown(&outline(text).unwrap(), 0), expected);
    }

    /// What the walk cannot cut has no outline, an inline module of it included.
    #[rstest]
    #[case::item("macro m() {}")]
    #[case::item_of_a_module("mod a { macro m() {} }")]
    #[case::group("struct A {")]
    fn a_file_only_the_parser_can_cut(#[case] text: &str) {
        assert!(outline(text).is_none());
    }

    #[rstest]
    #[case::several("#[derive(Clone, serde::Serialize,)] /// d\n#[derive(::vespera::Schema)]",
        &["Clone", "Serialize", "Schema"])]
    #[case::none("#[serde(derive(A))] #[derive] #[derive()] #![derive = \"B\"]", &[])]
    #[case::not_the_attribute("#[a::derive(B)] #[cfg_attr(c, derive(D))]", &[])]
    #[case::raw("#[derive(r#A, /* b */ C)]", &["r#A", "C"])]
    #[case::broken("#[derive(A]", &[])]
    fn the_names_of_the_derives(#[case] attributes: &str, #[case] expected: &[&str]) {
        assert_eq!(derive_names(attributes), expected);
    }
}
