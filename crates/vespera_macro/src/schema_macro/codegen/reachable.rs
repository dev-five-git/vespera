//! The stored types one `schema!` call can ask about.
//!
//! `schema!(User)` converts one definition with the lookups a document is built
//! with ([`crate::openapi_generator::with_schema_lookups`]). Made of every type
//! of the crate, they cost each call a copy of the whole storage and the module
//! path of every type (its file read and indexed). Here they are made of the
//! types the conversion can ask about, and answer it as the full ones do.
//!
//! The conversion names types by their text only, so what it asks is read off
//! the definitions it opens ([`Reach::read`]):
//!
//! - every identifier: the schema of that name, the type of that Rust name
//!   (`#[schema(name = "..")]` renames it) and, after a path segment (`b::Foo`),
//!   the one module `b` declares. Types that claim one key are taken together:
//!   the lookups decide between them, or against all of them.
//! - `<module>::Schema` and `<module>::Entity` also by the name a module's
//!   schema has (`UserSchema`).
//! - what a well-known codec writes ([`CODEC_TABLE`]).
//!
//! A type that is only referenced is not opened: its component is, by
//! `vespera!`. Opened are the requested definition, a generic one (its fields
//! are inlined for the arguments), and every type found once a text has a
//! `#[serde(flatten)]` field or is an enum (what a flattened field or a tagged
//! payload names is merged in, through any number of definitions).
//!
//! Taking a type nobody asks about changes nothing, so every rule here may be
//! wider than the conversion's. A narrower one is a wrong schema: a conversion
//! that starts to look into another definition needs its rule here
//! (`tests::reachable_types_answer_as_the_whole_storage` compares the two).

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use crate::metadata::{CollectedMetadata, StructMetadata};
use crate::parser::schema::wire_override::CODEC_TABLE;
use crate::schema_macro::module_scope::inline_chain_in;
use crate::schema_macro::type_utils::{capitalize_first, snake_to_pascal_case};

/// The types of `storage` the schema of `requested`, named `ty` by the call
/// (`Page<User>`), can depend on, sorted by name: the lookups never depend on
/// the storage's order.
pub fn reachable_types(
    requested: &StructMetadata,
    ty: &str,
    storage: &HashMap<String, StructMetadata>,
) -> CollectedMetadata {
    let mut reach = Reach::new(storage);
    reach.ask("", &requested.name);
    let written_by_codecs = CODEC_TABLE.iter().map(|(_, wire)| *wire);
    for text in written_by_codecs.chain([ty, &requested.definition]) {
        reach.read(text);
    }
    // Reading a definition costs a third of what a type left out saves: a walk
    // through a good part of the crate ends, and takes the rest unread.
    for _ in 0..64 + storage.len() / 8 {
        let Some(definition) = reach.unread.pop() else {
            break;
        };
        reach.read(definition);
    }
    if !reach.unread.is_empty() {
        reach.take_all();
    }
    let mut types = CollectedMetadata::new();
    types.structs = reach.found.into_values().cloned().collect();
    types
}

/// The types found so far, and the definitions still to be read.
struct Reach<'a> {
    storage: &'a HashMap<String, StructMetadata>,
    /// The types whose schema name is not their Rust name, by both.
    renamed: Vec<Renamed<'a>>,
    /// The first bytes of every name and of every word [`Reach::read`] looks
    /// for: most words of a definition start with none of them.
    initials: [bool; 256],
    found: BTreeMap<&'a str, &'a StructMetadata>,
    unread: Vec<&'a str>,
    /// Every type found is opened, not only a generic one.
    opens_all: bool,
}

/// A `#[schema(name = "..")]` type.
struct Renamed<'a> {
    ident: &'a str,
    entry: &'a StructMetadata,
    /// The innermost module it is declared in, read when a path first asks.
    module: OnceCell<Option<String>>,
}

impl<'a> Reach<'a> {
    fn new(storage: &'a HashMap<String, StructMetadata>) -> Self {
        let mut renamed: Vec<Renamed<'a>> = storage
            .values()
            .filter_map(|entry| {
                Some(Renamed {
                    ident: entry.rust_ident.as_deref()?,
                    entry,
                    module: OnceCell::new(),
                })
            })
            .collect();
        renamed.sort_unstable_by_key(|renamed| (renamed.ident, renamed.entry.name.as_str()));
        let mut initials = [false; 256];
        let idents = renamed.iter().map(|renamed| renamed.ident);
        let read = ["flatten", "enum", "Schema", "Entity", "into"].into_iter();
        for name in storage.keys().map(String::as_str).chain(idents).chain(read) {
            initials[usize::from(name.as_bytes().first().copied().unwrap_or_default())] = true;
        }
        Self {
            storage,
            renamed,
            initials,
            found: BTreeMap::new(),
            unread: Vec::new(),
            opens_all: false,
        }
    }

    /// Asks about every name of `text`, a type or an opened definition.
    fn read(&mut self, text: &str) {
        let initials = self.initials;
        for (module, word) in words(text, &initials) {
            match word {
                "flatten" | "enum" if !self.opens_all => {
                    self.opens_all = true;
                    let closed = self.found.values().filter(|entry| !is_generic(entry));
                    self.unread
                        .extend(closed.map(|entry| entry.definition.as_str()));
                }
                "Schema" | "Entity" if !module.is_empty() => self.ask_by_convention(module),
                // `#[serde(into = "\u{55}ser")]`: an escape can spell a letter,
                // or stand for nothing inside a name (a line's end).
                "into"
                    if ["\\x", "\\u", "\\\n", "\\\r"]
                        .iter()
                        .any(|esc| text.contains(esc)) =>
                {
                    self.take_all();
                }
                _ => {}
            }
            self.ask(module, word);
        }
    }

    fn take_all(&mut self) {
        let all = self.storage.values();
        self.found.extend(all.map(|entry| (&*entry.name, entry)));
    }

    /// Takes every type `ident`, written after the path segment `module`
    /// (empty: none), can name: the schema of that name, the type of that Rust
    /// name (a second one when it has one: two are named by neither), and each one
    /// a module named `module` declares.
    fn ask(&mut self, module: &str, ident: &str) {
        let first = self
            .renamed
            .partition_point(|renamed| renamed.ident < ident);
        let of_that_name = self.renamed[first..]
            .iter()
            .take_while(|renamed| renamed.ident == ident)
            .enumerate()
            .filter(|(index, renamed)| *index < 2 || renamed.is_declared_in(module))
            .map(|(_, renamed)| renamed.entry);
        for entry in self.storage.get(ident).into_iter().chain(of_that_name) {
            let new = self.found.insert(&entry.name, entry).is_none();
            if new && (self.opens_all || is_generic(entry)) {
                self.unread.push(&entry.definition);
            }
        }
    }

    /// The names of the schema of `module`, for its `Schema` or its `Entity`
    /// (`type_schema::conversion`, `serde_attrs::entity_candidates`).
    fn ask_by_convention(&mut self, module: &str) {
        self.ask(module, "Schema");
        let capitalized = capitalize_first(module);
        let pascal = snake_to_pascal_case(&capitalized);
        for stem in [&pascal, &capitalized, module] {
            self.ask("", stem);
            self.ask("", &format!("{stem}Schema"));
        }
    }
}

impl Renamed<'_> {
    /// Whether a module named `module` may declare the type. The crate root
    /// (`crate::Foo`) has no name in a path of its own: every type may be there.
    fn is_declared_in(&self, module: &str) -> bool {
        let declared_in = || declaring_module(self.entry);
        module == "crate"
            || !module.is_empty() && self.module.get_or_init(declared_in).as_deref() == Some(module)
    }
}

/// The innermost module `entry` is declared in, as the lookups place it
/// (`rust_scope::crate_path`): an inline `mod` around it, else its file's.
/// `None` without a source position.
fn declaring_module(entry: &StructMetadata) -> Option<String> {
    let (item, position) = entry.source_identity.as_deref()?.rsplit_once('@')?;
    let file = Path::new(item.rsplit_once("::")?.0);
    let line = position.split_once(':')?.0.parse().ok()?;
    let inline = inline_chain_in(file, line)?.pop();
    inline.or_else(|| {
        let own = file.with_extension("");
        let named = if own.ends_with("mod") {
            own.parent()?
        } else {
            &own
        };
        named.file_name()?.to_str().map(str::to_owned)
    })
}

/// Whether `entry` has type parameters: its Rust name is followed by a `<`.
fn is_generic(entry: &StructMetadata) -> bool {
    let ident = entry.rust_ident.as_ref().unwrap_or(&entry.name);
    let mut after = entry.definition.split(ident.as_str()).skip(1);
    after.any(|text| text.trim_start().starts_with('<'))
}

/// Every word of `text` (an identifier without its `r#`, a keyword, a number)
/// that starts with one of `initials`, each with the path segment written
/// before it, empty for none: `Vec < b :: Foo >` is `Vec`, `b`, and `Foo` after
/// `b`. A string literal is text like any other: attributes name types in one.
///
/// Byte by byte, since a macro crate is built without optimisations, where
/// `str`'s searches for a `char` take several times as long.
fn words<'a>(text: &'a str, initials: &[bool; 256]) -> impl Iterator<Item = (&'a str, &'a str)> {
    let bytes = text.as_bytes();
    let in_word = |at: usize| {
        at < bytes.len()
            && matches!(bytes[at], b'0'..=b'9' | b'A'..=b'Z' | b'_' | b'a'..=b'z' | 0x80..)
    };
    let (mut at, mut last) = (0, "");
    std::iter::from_fn(move || {
        let mut found = None;
        while found.is_none() && at < bytes.len() {
            // Only a `::` between two words makes the first the second's segment.
            let mut colons = 0;
            while at < bytes.len() && !in_word(at) {
                match bytes[at] {
                    b':' => colons += 1,
                    b' ' | b'\n' | b'\r' => {}
                    _ => colons = 3,
                }
                at += 1;
            }
            if bytes[at..].starts_with(b"r#") && in_word(at + 2) {
                at += 2;
            }
            let start = at;
            while in_word(at) {
                at += 1;
            }
            let word = &text[start..at];
            let segment = std::mem::replace(&mut last, word);
            if !word.is_empty() && initials[usize::from(bytes[start])] {
                found = Some((if colons == 2 { segment } else { "" }, word));
            }
        }
        found
    })
}

#[cfg(test)]
mod tests;
