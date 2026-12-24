//! A source file cut into items by one walk over its text, without a parse.
//!
//! What the pipeline reads off most files is small: the `mod`s and fns they
//! declare, the imports they rename, the module each type sits in, whether an
//! edit changed more than the body of a handler. A parse cannot answer that
//! cheaply: `syn` copies the whole token tree of the file before it reads the
//! first item, each group of it a round trip to the compiler, and it runs
//! unoptimised in the build a proc macro gets by default. A route file of 100 KB
//! takes 40 to 90 ms that way, and one edit of any file used to parse the whole
//! crate again. The walk below takes less than a millisecond for it, so its
//! readers keep nothing on disk between two builds.
//!
//! It knows Rust's tokens ([`lexer`]) and, of the grammar, only where an item
//! ends. It gives up (`None`) at a token it does not expect, and its callers
//! then do what they did without it, so it may only be cheaper: it never decides
//! that a file has no facts, or that an edit does not matter. The one thing it
//! does not see is a syntax error inside an item nobody opens, which rustc
//! rejects.

use std::ops::Range;

use crate::schema_macro::file_cache;

mod lexer;
mod names;
mod outline;
mod places;
mod use_trees;

use lexer::{Kind, Lexer, Token};
pub use names::Import;
pub(super) use names::Names;
pub use outline::{Outlined, OutlinedItem, derive_names, outline, placed};
use places::SpotKind;
pub(super) use places::{Place, Places};
pub use use_trees::{Leaf, leaves};

/// What an item is, as far as its readers tell items apart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    /// `mod name;` or `mod name { .. }`.
    Mod,
    /// A `fn`; whether it is an `async` one.
    Fn {
        is_async: bool,
    },
    Struct,
    Enum,
    Union,
    /// `type Name = ..;`
    Alias,
    /// A `use`.
    Use,
    /// `extern crate name;`
    ExternCrate,
    Impl,
    /// A `trait` with its body, or a trait alias.
    Trait,
    /// A macro call.
    Macro,
    /// Anything else: a `const`, a `static`, an `extern` block.
    Other,
}

impl Item {
    /// Whether it is a type with a schema of its own.
    const fn is_type(self) -> bool {
        matches!(self, Self::Struct | Self::Enum)
    }

    /// Whether its body holds associated items.
    const fn is_block(self) -> bool {
        matches!(self, Self::Impl | Self::Trait)
    }
}

/// One item, by where its parts stand in the text.
struct Found {
    item: Item,
    /// Its first token, an attribute or a doc comment included.
    start: usize,
    /// Its first token past the attributes.
    head: usize,
    /// Its name; of an item without one, its first keyword.
    name: Token,
    /// What the `(..)` after the name holds, when it holds something (not known,
    /// so `None`, of a generic fn).
    arguments: Option<Range<usize>>,
    /// What its `{ .. }` holds, when it has a body.
    body: Option<Range<usize>>,
    end: usize,
}

/// The items of a file, or of an inline module, `impl` or `trait` body.
struct Items {
    /// The own inner attributes (inner doc comments among them) of the file or
    /// the block.
    inner: Range<usize>,
    items: Vec<Found>,
}

impl Items {
    /// The items `text` holds in `range`; `None` at a token no item starts or
    /// goes on with, and where the text ends inside a token or a group.
    fn of(text: &str, range: Range<usize>) -> Option<Self> {
        let mut walk = Walk {
            text,
            tokens: Lexer::new(text, range.clone()).trees()?,
            at: 0,
        };
        let mut inner = range.start..range.start;
        while walk.inner_attribute() {
            inner.end = walk.tokens[walk.at - 1].end;
        }
        let mut items = Vec::new();
        while walk.at < walk.tokens.len() {
            items.push(walk.item()?);
        }
        Some(Self { inner, items })
    }
}

/// The position of [`Items::of`] among the token trees.
struct Walk<'a> {
    text: &'a str,
    tokens: Vec<Token>,
    at: usize,
}

impl Walk<'_> {
    fn is(&self, at: usize, kind: Kind) -> bool {
        self.tokens.get(at).is_some_and(|token| token.kind == kind)
    }

    /// The text of the word at `at`; empty for any other token.
    fn word(&self, at: usize) -> &str {
        match self.tokens.get(at) {
            Some(token) if token.kind == Kind::Word => {
                self.text.get(token.start..token.end).unwrap_or_default()
            }
            _ => "",
        }
    }

    /// Whether the token at `at` is a word that can be a name (no number).
    fn is_name(&self, at: usize) -> bool {
        self.word(at)
            .as_bytes()
            .first()
            .is_some_and(|byte| !byte.is_ascii_digit())
    }

    /// Past the inner attribute or inner doc comment here; `false` at none.
    fn inner_attribute(&mut self) -> bool {
        if self.is(self.at, Kind::Doc { inner: true }) {
            self.at += 1;
            return true;
        }
        let attribute = self.is(self.at, Kind::Punct(b'#'))
            && self.is(self.at + 1, Kind::Punct(b'!'))
            && self.is(self.at + 2, Kind::Group(b'['));
        if attribute {
            self.at += 3;
        }
        attribute
    }

    /// Past the next item, attributes included.
    fn item(&mut self) -> Option<Found> {
        let start = self.tokens.get(self.at)?.start;
        loop {
            if self.is(self.at, Kind::Doc { inner: false }) {
                self.at += 1;
            } else if self.is(self.at, Kind::Punct(b'#')) && self.is(self.at + 1, Kind::Group(b'['))
            {
                self.at += 2;
            } else {
                break;
            }
        }
        let head = self.tokens.get(self.at)?.start;
        let (item, name, body) = self.past_attributes()?;
        let arguments = match self.tokens.get(name + 1) {
            Some(token) if token.kind == Kind::Group(b'(') => {
                let first = Lexer::new(self.text, token.inside()).tree()?;
                first.map(|_| token.inside())
            }
            _ => None,
        };
        Some(Found {
            item,
            start,
            head,
            name: self.tokens[name],
            arguments,
            body: body.map(|at| self.tokens[at].inside()),
            end: self.tokens[self.at - 1].end,
        })
    }

    /// Past the rest of the item here: what it is, and which tokens are its
    /// name (its keyword when it has none) and its body.
    fn past_attributes(&mut self) -> Option<(Item, usize, Option<usize>)> {
        let mut is_async = false;
        loop {
            let at = self.at;
            match self.word(at) {
                "pub" => self.at += 1 + usize::from(self.is(at + 1, Kind::Group(b'('))),
                // Both `const NAME: T = ..;` and `const fn`.
                "const" => {
                    self.at += 1;
                    if !matches!(self.word(at + 1), "fn" | "async" | "unsafe" | "extern") {
                        // Not a `const trait`, which ends otherwise.
                        if !self.is_name(at + 1) || !self.is(at + 2, Kind::Punct(b':')) {
                            return None;
                        }
                        return self.past_semicolon(Item::Other);
                    }
                }
                "async" => {
                    is_async = true;
                    self.at += 1;
                }
                "unsafe" => self.at += 1,
                // `extern "C" fn`, `extern "C" { .. }`, `extern crate name;`.
                "extern" => {
                    self.at += 1 + usize::from(self.is(at + 1, Kind::Literal));
                    if self.is(self.at, Kind::Group(b'{')) {
                        self.at += 1;
                        return Some((Item::Other, at, None));
                    }
                    match self.word(self.at) {
                        "crate" => return self.past_semicolon(Item::ExternCrate),
                        "fn" => {}
                        _ => return None,
                    }
                }
                "mod" if self.is_name(at + 1) => {
                    self.at += 3;
                    if self.is(at + 2, Kind::Group(b'{')) {
                        return Some((Item::Mod, at + 1, Some(at + 2)));
                    }
                    let ended = self.is(at + 2, Kind::Punct(b';'));
                    return ended.then_some((Item::Mod, at + 1, None));
                }
                "fn" if self.is_name(at + 1) => {
                    let body = self.past_body()?;
                    return Some((Item::Fn { is_async }, at + 1, body));
                }
                word @ ("struct" | "enum" | "trait") if self.is_name(at + 1) => {
                    let item = match word {
                        "struct" => Item::Struct,
                        "enum" => Item::Enum,
                        _ => Item::Trait,
                    };
                    let body = self.past_body()?;
                    return Some((item, at + 1, body));
                }
                // A keyword only before a name: `union! { .. }` is a macro.
                "union" if self.is_name(at + 1) => {
                    self.past_body()?;
                    return Some((Item::Union, at + 1, None));
                }
                "impl" => {
                    let body = self.past_body()?;
                    return Some((Item::Impl, at, body));
                }
                "use" => return self.past_semicolon(Item::Use),
                "type" if self.is_name(at + 1) => {
                    self.at += 1;
                    return self.past_semicolon(Item::Alias);
                }
                "static" => return self.past_semicolon(Item::Other),
                _ => return self.macro_call(),
            }
        }
    }

    /// Past the `;` that ends the `item` here.
    fn past_semicolon(&mut self, item: Item) -> Option<(Item, usize, Option<usize>)> {
        let at = self.at;
        while !self.is(self.at, Kind::Punct(b';')) {
            self.tokens.get(self.at)?;
            self.at += 1;
        }
        self.at += 1;
        Some((item, at, None))
    }

    /// Past the body or the `;` that ends the item here: the body's place. A
    /// `{ .. }` a `>` or a `,` follows is a const argument of the item's head
    /// (`impl Buffer<{ N }> for ..`), not its body.
    #[allow(clippy::option_option)]
    fn past_body(&mut self) -> Option<Option<usize>> {
        loop {
            let at = self.at;
            let kind = self.tokens.get(at)?.kind;
            self.at += 1;
            if kind == Kind::Punct(b';') {
                return Some(None);
            }
            if kind == Kind::Group(b'{')
                && !self.is(self.at, Kind::Punct(b'>'))
                && !self.is(self.at, Kind::Punct(b','))
            {
                return Some(Some(at));
            }
        }
    }

    /// Past the macro call here: its path, `!`, the name a `macro_rules!`
    /// takes, its arguments and the `;` after ones not in braces.
    fn macro_call(&mut self) -> Option<(Item, usize, Option<usize>)> {
        let at = self.at;
        while !self.is(self.at, Kind::Punct(b'!')) {
            if !self.is_name(self.at) && !self.is(self.at, Kind::Punct(b':')) {
                return None;
            }
            self.at += 1;
        }
        self.at += 1 + usize::from(self.is_name(self.at + 1));
        let Kind::Group(open) = self.tokens.get(self.at)?.kind else {
            return None;
        };
        self.at += 1;
        if open != b'{' {
            if !self.is(self.at, Kind::Punct(b';')) {
                return None;
            }
            self.at += 1;
        }
        Some((Item::Macro, at, None))
    }
}

/// `text` past its byte order mark, which rustc drops.
fn whole(text: &str) -> Range<usize> {
    let start = if text.starts_with('\u{feff}') { 3 } else { 0 };
    start..text.len()
}

/// Whether the file `text` may declare a module, which one without the word `mod` does not.
/// The `#!` line of a script is no tokens: `true` for a file that has one.
pub fn names_modules(text: &str) -> bool {
    let range = whole(text);
    text[range.clone()].starts_with("#!/") || lexer::holds_module(text, range)
}

/// What the collector reads off one file.
pub(super) struct Scan {
    /// The file with the items its facts are read off alone: its own inner
    /// attributes, its `mod`s (what an inline one holds reduced the same way),
    /// its fns as `fn name() {}` with their attributes, the inner ones of the
    /// body included.
    pub(super) items: syn::File,
    /// The names it binds.
    pub(super) names: Names,
    /// Where its types and fns sit; `None` for a file only the parser could read.
    pub(super) places: Option<Places>,
}

/// The [`Scan`] of a file's `content`; `None` when it does not parse. A file
/// the walk gives up on is parsed (its fn bodies left out), so its items are
/// the same ones and more.
pub(super) fn scan(content: &str) -> Option<Scan> {
    let mut reduced = String::new();
    let mut places = places::Collect::new(content, whole(content).start);
    let scanned = reduce(content, whole(content), &mut reduced, &mut places)
        .and_then(|()| syn::parse_file(&reduced).ok());
    if let Some(items) = scanned {
        let (places, names) = places.finish();
        return Some(Scan {
            items,
            names,
            places: Some(places),
        });
    }
    file_cache::parse_content_shallow(content).map(|items| Scan {
        names: Names::of(&items.items),
        items,
        places: None,
    })
}

/// Writes the [`Scan::items`] of what `text` holds in `range` to `out`, and
/// notes its types, its fns and the names it binds in `places`.
fn reduce(
    text: &str,
    range: Range<usize>,
    out: &mut String,
    places: &mut places::Collect<'_>,
) -> Option<()> {
    let found = Items::of(text, range)?;
    out.push_str(text.get(found.inner)?);
    // Every piece starts a line: the one before may end in a comment.
    for item in &found.items {
        let attributes = text.get(item.start..item.head)?;
        match (item.item, item.body.clone()) {
            (Item::Mod, body) => {
                let name = text.get(item.name.start..item.name.end)?;
                for part in ["\n", attributes, "\nmod ", name] {
                    out.push_str(part);
                }
                let Some(body) = body else {
                    out.push(';');
                    continue;
                };
                out.push('{');
                let inner = text.get(inner_attributes(text, body.clone())?)?;
                let outer = places.enter(name, [attributes, inner], body.start);
                reduce(text, body.clone(), out, places)?;
                places.leave(outer, body.end);
                out.push_str("\n}");
            }
            (Item::Fn { .. }, Some(body)) => {
                let name = text.get(item.name.start..item.name.end)?;
                let head = item.head..body.start;
                let inner = text.get(inner_attributes(text, body)?)?;
                places.function([attributes, inner], name, item.name.start, head);
                for part in ["\n", attributes, "\nfn ", name, "(){", inner, "\n}"] {
                    out.push_str(part);
                }
            }
            // A `fn` without a body: whether that parses is up to `syn`.
            (Item::Fn { .. }, None) => return None,
            (Item::Use, _) => places.import(text, item.name.end..item.end - 1),
            (Item::Struct | Item::Enum, _) => {
                places.declares(text.get(item.name.start..item.name.end)?);
                let name = item.name.start..item.name.start;
                places.item(attributes, name, SpotKind::Type);
            }
            (Item::Macro, _) => {
                let defines = text.get(item.name.start..item.name.end) == Some("macro_rules");
                let kind = if defines {
                    SpotKind::MacroRules
                } else {
                    SpotKind::MacroCall
                };
                places.item(attributes, item.head..item.end, kind);
            }
            (Item::Alias, _) => places.alias(text.get(item.name.start..item.name.end)?),
            (Item::Union | Item::ExternCrate | Item::Impl | Item::Trait | Item::Other, _) => {}
        }
    }
    Some(())
}

/// The leading inner attributes of the body in `range`: they are attributes of
/// the fn or module (`fn f() { #![cfg(test)] .. }`), for rustc and for `syn`
/// alike.
fn inner_attributes(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let mut lexer = Lexer::new(text, range.clone());
    let mut found = range.start..range.start;
    while let Some(token) = lexer.tree()? {
        let last = match token.kind {
            Kind::Doc { inner: true } => token,
            Kind::Punct(b'#') => match (lexer.tree()?, lexer.tree()?) {
                (Some(bang), Some(group))
                    if bang.kind == Kind::Punct(b'!') && group.kind == Kind::Group(b'[') =>
                {
                    group
                }
                _ => break,
            },
            _ => break,
        };
        found.end = last.end;
    }
    Some(found)
}

/// Whom a file is cut for, which decides what is left out of it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reader {
    /// The key of the route cache ([`document_hash`]).
    Key,
    /// The collector and the generator ([`route_file`]).
    Routes,
    /// The cron walk ([`job_file`]).
    Jobs,
    /// The facets of a file ([`facet_text`]).
    Facets,
}

/// The route file `content` as the readers of its handlers see it: parsed
/// without the bodies [`document_hash`] leaves out, the fields of its types and
/// what its `impl`s and traits hold, all of them left empty. No reader opens
/// one of those, and whoever did would read what the key of the route cache
/// does not cover.
pub fn route_file(content: &str) -> Option<syn::File> {
    parse_for(content, Reader::Routes)
}

/// A file's `content` parsed for the cron walk: its `use`s, its `mod`s and its
/// fns without their bodies. A file or an inline module the walk cannot cut
/// has all of its items.
pub fn job_file(content: &str) -> Option<syn::File> {
    parse_for(content, Reader::Jobs)
}

/// `content` parsed without what is left out for `reader`.
fn parse_for(content: &str, reader: Reader) -> Option<syn::File> {
    let mut cuts = Vec::new();
    left_out(content, whole(content), false, reader, &mut cuts);
    let mut kept = String::with_capacity(content.len());
    let mut at = 0;
    for cut in cuts {
        kept.push_str(content.get(at..cut.start)?);
        // What is kept before it may end in a comment.
        kept.push('\n');
        at = cut.end;
    }
    kept.push_str(content.get(at..)?);
    syn::parse_file(&kept).ok()
}

/// `content` for the one parse that gives a file its `file_cache::facets`: what none of
/// them reads is a comment, which costs no token, and every other byte is where it was, so
/// each token has the line, the column and the bytes it has in the file.
///
/// They read no field of a struct, and of a fn the items in it, whether it takes an argument
/// and, where it may be the one a `#[serde(default = "..")]` names (see [`document_hash`]),
/// what it returns.
pub fn facet_text(content: &str) -> String {
    let mut cuts = Vec::new();
    left_out(content, whole(content), false, Reader::Facets, &mut cuts);
    let mut text = String::with_capacity(content.len());
    for cut in cuts {
        // Only the arguments of a fn follow a `(`: it still takes one.
        let arguments = content.as_bytes()[cut.start - 1] == b'(';
        let opening = if arguments { "_:u8/* " } else { "/* " };
        if let Some(kept) = commentable(content, cut, opening.len()) {
            text.push_str(&content[text.len()..kept.start - opening.len()]);
            text.push_str(opening);
            text.push_str(&content[kept.start..kept.end]);
            text.push_str(" */");
        }
    }
    text.push_str(&content[text.len()..]);
    text
}

/// What is left inside a comment that what `text` holds in `range`, without the space around
/// it, is made by writing over its first `opening` and its last three bytes; `None` where that
/// moves something or ends too early: those bytes must be ASCII, one column each, with no line
/// end among them, and nothing between them may start or end a comment.
fn commentable(text: &str, range: Range<usize>, opening: usize) -> Option<Range<usize>> {
    let start = range.end - text.get(range.clone())?.trim_start().len();
    let end = start + text.get(start..range.end)?.trim_end().len();
    let inside = start + opening..end.checked_sub(3)?;
    let plain = |part: Range<usize>| {
        let part = text.get(part);
        part.is_some_and(|part| part.bytes().all(|byte| matches!(byte, b' '..=b'~')))
    };
    let body = text.get(inside.clone())?;
    let marks = |(at, _)| {
        let bytes = body.as_bytes();
        bytes.get(at + 1) == Some(&b'*') || (at > 0 && bytes[at - 1] == b'*')
    };
    let free = plain(start..inside.start) && plain(inside.end..end);
    (free && !body.match_indices('/').any(marks)).then_some(inside)
}

/// The hash of everything the document and the router may read off the route
/// file `content`: its tokens without the fn bodies no reader opens. Comments
/// and whitespace are not tokens, so an edit of a handler's body, of a comment
/// or of the layout keeps it.
///
/// A body is left out when its fn is `async`, takes an argument, is a `#[test]`
/// or sits in a `#[cfg(test)]` module. What is left of the others may be the
/// function a `#[serde(default = "..")]` names, whose value the document shows:
/// serde calls it with no argument and without `.await`, and a type that is
/// documented does not name one that only a test build has. The inner attributes
/// of a body stay, they are the fn's own. What the walk cannot cut is hashed
/// whole, a text that does not lex byte by byte.
pub fn document_hash(content: &str) -> u64 {
    let mut cuts = Vec::new();
    left_out(content, whole(content), false, Reader::Key, &mut cuts);
    lexer::token_hash(content, &cuts)
        .unwrap_or_else(|| crate::trust::content_hash(content.as_bytes()))
}

/// Collects, in order, what is left out for `reader` of the items `text` holds
/// in `range` (the body of a `#[cfg(test)]` module when `tests`); nothing where
/// it cannot be cut.
fn left_out(
    text: &str,
    range: Range<usize>,
    tests: bool,
    reader: Reader,
    cuts: &mut Vec<Range<usize>>,
) {
    let Some(found) = Items::of(text, range) else {
        return;
    };
    for item in &found.items {
        match (item.item, item.body.clone()) {
            (Item::Fn { is_async }, Some(body)) => {
                let facets = reader == Reader::Facets;
                let unread = (tests && !facets)
                    || is_async
                    || item.arguments.is_some()
                    || reader == Reader::Jobs
                    || has_attribute(text, item, "test");
                if unread && let Some(inner) = inner_attributes(text, body.clone()) {
                    let mut cut = |part: Range<usize>| {
                        if !facets || !lexer::holds_gated_item(text, part.clone()) {
                            cuts.push(part);
                        }
                    };
                    if facets && let Some(arguments) = item.arguments.clone() {
                        // The rest of the head: `-> T where ..`.
                        let rest = arguments.end + 1..body.start - 1;
                        cut(arguments);
                        cut(rest);
                    }
                    cut(inner.end..body.end);
                }
            }
            (Item::Mod, Some(body)) => {
                let tests = tests || has_attribute(text, item, "cfg(test)");
                left_out(text, body, tests, reader, cuts);
            }
            (Item::Fn { .. } | Item::Mod | Item::Use, _) => {}
            _ if reader == Reader::Jobs => cuts.push(item.start..item.end),
            (kind, Some(body))
                if reader == Reader::Routes && (kind.is_type() || kind.is_block()) =>
            {
                cuts.push(body);
            }
            // The variants of an enum have names a glob import brings in.
            (Item::Struct, Some(body))
                if reader == Reader::Facets && !lexer::holds_gated_item(text, body.clone()) =>
            {
                cuts.push(body);
            }
            (kind, Some(body)) if kind.is_block() => {
                let tests = tests || has_attribute(text, item, "cfg(test)");
                left_out(text, body, tests, reader, cuts);
            }
            _ => {}
        }
    }
}

/// Whether `item` carries exactly `#[attribute]`.
fn has_attribute(text: &str, item: &Found, attribute: &str) -> bool {
    let attributes = Lexer::new(text, item.start..item.head).trees();
    attributes.is_some_and(|attributes| {
        attributes.iter().any(|token| {
            token.kind == Kind::Group(b'[') && text.get(token.inside()) == Some(attribute)
        })
    })
}

#[cfg(test)]
mod tests;
