//! What a `use` item imports, read off its text.

use std::ops::Range;

use super::lexer::{Kind, Lexer};

/// What the end of one path of a `use` item binds, as written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leaf<'a> {
    /// `b` of `a::b`, and `self` of `a::{self}`.
    Name(&'a str),
    /// `b as c`.
    Rename { name: &'a str, alias: &'a str },
    /// `*`
    Glob,
}

/// Hands `found` each leaf of the trees `text` holds in `range` (`a::b`, `c as d`,
/// `e::{..}`, `f::*`, a `,` between two), with the segments of the path above it, those of
/// `path` first; a leading `::` is an empty first segment. `None` where the text ends
/// inside a token or a group.
pub fn leaves<'a>(
    text: &'a str,
    range: Range<usize>,
    path: &mut Vec<&'a str>,
    found: &mut dyn FnMut(&[&'a str], Leaf<'a>),
) -> Option<()> {
    let tokens = Lexer::new(text, range).trees()?;
    let above = path.len();
    for tree in tokens.split(|token| token.kind == Kind::Punct(b',')) {
        let Some(last) = tree.last() else {
            // Nothing follows a last `,`.
            continue;
        };
        if tree[0].kind == Kind::Punct(b':') {
            path.push("");
        }
        for word in tree.iter().filter(|token| token.kind == Kind::Word) {
            path.push(text.get(word.start..word.end)?);
        }
        match last.kind {
            Kind::Group(_) => leaves(text, last.inside(), path, found)?,
            Kind::Word => match path.as_slice() {
                // `as` is a keyword: between two words it renames.
                [above @ .., name, "as", alias] => found(above, Leaf::Rename { name, alias }),
                [above @ .., name] => found(above, Leaf::Name(name)),
                [] => {}
            },
            _ => found(path, Leaf::Glob),
        }
        path.truncate(above);
    }
    Some(())
}
