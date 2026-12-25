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
//! payload names is merged in, through any number of definitions) or names a type,
//! or a parameter of its own, in the keys of a map (what they are in JSON is read
//! off it).
//!
//! The document reads a name before the conversion does: one several types have
//! is the one its module means, and a `type` alias or a renaming import is the
//! type it stands for (`SharedIdents`). So are the names of the definitions
//! taken here ([`resolved_types`]). What an alias stands for is in no
//! definition, so a definition that holds the name of one takes every type.
//!
//! Taking a type nobody asks about changes nothing, so every rule here may be
//! wider than the conversion's. A narrower one is a wrong schema: a conversion
//! that starts to look into another definition needs its rule here
//! (`tests::reachable_types_answer_as_the_whole_storage` compares the two,
//! `tests::a_schema_is_the_component_of_the_document` the schema and the document).

use crate::gather::Gather as _;
use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

use quote::ToTokens as _;

use crate::collector::{AliasNames, alias_names};
use crate::metadata::{CollectedMetadata, StructMetadata};
use crate::openapi_generator::SharedIdents;
use crate::parser::schema::{is_builtin_openapi_type, wire_override::CODEC_TABLE};
use crate::schema_macro::call_site_module;
use crate::schema_macro::crate_layout::{call_site_file, crate_layout};
use crate::schema_macro::module_scope::inline_chain_in;
use crate::schema_macro::type_utils::{capitalize_first, snake_to_pascal_case};

/// The [`reachable_types`], each name of their definitions written as the document
/// reads it in the module that declares the type, and `ty` with its arguments
/// written so for the module of the call (`None`: it stays as it is).
///
/// A name the document refuses stays as it is written: `vespera!` reports it.
pub fn resolved_types(
    requested: &StructMetadata,
    ty: &syn::Type,
    storage: &HashMap<String, StructMetadata>,
) -> (CollectedMetadata, Option<syn::Type>) {
    let text = ty.to_token_stream().to_string();
    read_by_the_document(reachable_types(requested, &text, storage), &text)
}

/// What [`resolved_types`] makes of `types` and of the type `text` of the call.
fn read_by_the_document(
    mut types: CollectedMetadata,
    text: &str,
) -> (CollectedMetadata, Option<syn::Type>) {
    // The arguments are one more text of the document, written where the call is.
    let site = || call_site_file().zip(call_site_module());
    let site = text.contains('<').then(site).flatten();
    let call = site.as_ref().map(|(file, _)| {
        let identity = format!("{}::schema!@1:0", file.display());
        StructMetadata::new("schema!".to_string(), text.to_string()).with_source_identity(identity)
    });
    let shared = SharedIdents::of_crate(types.structs.iter().chain(&call), None, &[]);
    if shared.is_empty() {
        return (types, None);
    }
    for entry in &mut types.structs {
        if let (Some(definition), _) = shared.resolve_definition(entry) {
            entry.definition = definition;
        }
    }
    let ty = site.and_then(|(_, module)| {
        let ty = shared.qualify_type(text, &module).ok()??;
        syn::parse_str(&ty).ok()
    });
    (types, ty)
}

/// What the aliases and renames of the crate that declares `entry` are called. None
/// for a type of no known file, and for a crate that is not the one being compiled
/// (a unit test's).
fn names_passed_on(entry: &StructMetadata) -> Rc<AliasNames> {
    let file = source_file(entry).zip(crate_layout());
    if file.is_some_and(|(file, layout)| layout.contains(Path::new(file))) {
        alias_names()
    } else {
        Rc::default()
    }
}

/// The types of `storage` the schema of `requested`, named `ty` by the call
/// (`Page<User>`), can depend on, sorted by name: the lookups never depend on
/// the storage's order. The one of the name of `requested` is `requested`.
pub fn reachable_types<'a>(
    requested: &'a StructMetadata,
    ty: &str,
    storage: &'a HashMap<String, StructMetadata>,
) -> CollectedMetadata {
    let names = names_passed_on(requested);
    let mut reach = Reach::new(storage, &names);
    reach.found.insert(&requested.name, requested);
    for (_, wire) in CODEC_TABLE {
        reach.read(wire, "");
    }
    // What the call names in front of its arguments is `requested`.
    let arguments = ty.split_once('<').map_or("", |(_, arguments)| arguments);
    reach.read(arguments, "");
    reach.read(&requested.definition, rust_ident(requested));
    // Reading a definition costs a third of what a type left out saves: a walk
    // through a good part of the crate ends, and takes the rest unread.
    for _ in 0..64 + storage.len() / 8 {
        let Some(entry) = reach.unread.pop() else {
            break;
        };
        reach.read(&entry.definition, rust_ident(entry));
    }
    if !reach.unread.is_empty() {
        reach.take_all();
    }
    // The storage may hold another module's type of that name.
    reach.found.insert(&requested.name, requested);
    let mut types = CollectedMetadata::new();
    types.structs = reach.found.into_values().cloned().into_list();
    types
}

/// The types found so far, and the definitions still to be read.
struct Reach<'a> {
    storage: &'a HashMap<String, StructMetadata>,
    /// The types whose schema name is not their Rust name, by both.
    renamed: Vec<Renamed<'a>>,
    /// The names of the crate's `type` aliases, and the ones a `use` gives.
    passed_on: HashSet<&'a str>,
    /// The first bytes of every name and of every word [`Reach::read`] looks
    /// for: most words of a definition start with none of them.
    initials: [bool; 256],
    found: BTreeMap<&'a str, &'a StructMetadata>,
    unread: Vec<&'a StructMetadata>,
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
    fn new(storage: &'a HashMap<String, StructMetadata>, names: &'a AliasNames) -> Self {
        let mut renamed: Vec<Renamed<'a>> = storage
            .values()
            .filter_map(|entry| {
                Some(Renamed {
                    ident: entry.rust_ident.as_deref()?,
                    entry,
                    module: OnceCell::new(),
                })
            })
            .into_list();
        renamed.sort_unstable_by_key(|renamed| (renamed.ident, renamed.entry.name.as_str()));
        let given = names.renamed.iter().map(|(_, name)| name);
        let passed_on: HashSet<&str> = names.declared.keys().chain(given).map(|n| &**n).collect();
        let mut initials = [false; 256];
        let idents = renamed.iter().map(|renamed| renamed.ident);
        let read = [
            "flatten", "enum", "HashMap", "BTreeMap", "Schema", "Entity", "into",
        ];
        let read = read.into_iter().chain(passed_on.iter().copied());
        for name in storage.keys().map(String::as_str).chain(idents).chain(read) {
            initials[usize::from(name.as_bytes().first().copied().unwrap_or_default())] = true;
        }
        Self {
            storage,
            renamed,
            passed_on,
            initials,
            found: BTreeMap::new(),
            unread: Vec::new(),
            opens_all: false,
        }
    }

    /// Asks about every name of `text`, a type or an opened definition. `own` is
    /// the Rust name of that definition: alone, it means the type itself.
    fn read(&mut self, text: &str, own: &str) {
        let initials = self.initials;
        for (module, word, after) in words(text, &initials) {
            if module.is_empty() && word == own {
                continue;
            }
            match word {
                "flatten" | "enum" => self.open_all(),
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
                _ if self.passed_on.contains(word) => self.take_all(),
                "HashMap" | "BTreeMap" => {
                    let keys = first_argument(after);
                    if self.names_a_type(keys) || names_a_parameter(keys, text, own) {
                        self.open_all();
                    }
                }
                _ => {}
            }
            self.ask(module, word);
        }
    }

    /// Every type found, and every one that will be, is opened.
    fn open_all(&mut self) {
        if !std::mem::replace(&mut self.opens_all, true) {
            let closed = self.found.values().filter(|entry| !is_generic(entry));
            self.unread.extend(closed);
        }
    }

    /// Whether a word of `text` is the name of a type, of its schema or in Rust.
    fn names_a_type(&self, text: &str) -> bool {
        words(text, &self.initials).any(|(_, word, _)| {
            let by_ident = |renamed: &Renamed<'_>| renamed.ident.cmp(word);
            self.storage.contains_key(word) || self.renamed.binary_search_by(by_ident).is_ok()
        })
    }

    fn take_all(&mut self) {
        let all = self.storage.values();
        self.found.extend(all.map(|entry| (&*entry.name, entry)));
        // Nothing is left to be found.
        self.unread.clear();
    }

    /// Takes every type `ident`, written after the path segment `module`
    /// (empty: none), can name: the schema of that name, the type of that Rust
    /// name (a second one when it has one: two are named by neither), and each one
    /// a module named `module` declares. All of that Rust name when no such module
    /// declares one: the module of the text means one of them, or `module` passes
    /// one on.
    fn ask(&mut self, module: &str, ident: &str) {
        self.ask_as_declared(module, ident, true);
    }

    /// [`Self::ask`], where `all` says what becomes of a name no `module` declares.
    fn ask_as_declared(&mut self, module: &str, ident: &str, all: bool) {
        let first = self
            .renamed
            .partition_point(|renamed| renamed.ident < ident);
        let of_that_name = self.renamed[first..].iter();
        let of_that_name = of_that_name.take_while(|renamed| renamed.ident == ident);
        let all = all && !of_that_name.clone().any(|one| one.is_declared_in(module));
        let of_that_name = of_that_name
            .enumerate()
            .filter(|(index, renamed)| all || *index < 2 || renamed.is_declared_in(module))
            .map(|(_, renamed)| renamed.entry);
        for entry in self.storage.get(ident).into_iter().chain(of_that_name) {
            let new = self.found.insert(&entry.name, entry).is_none();
            if new && (self.opens_all || is_generic(entry)) {
                self.unread.push(entry);
            }
        }
    }

    /// The names of the schema of `module`, for its `Schema` or its `Entity`
    /// (`type_schema::conversion`, `serde_attrs::entity_candidates`).
    fn ask_by_convention(&mut self, module: &str) {
        self.ask_as_declared(module, "Schema", false);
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

/// The file `entry` is declared in, as its source identity spells it.
fn source_file(entry: &StructMetadata) -> Option<&str> {
    let (item, _) = entry.source_identity.as_deref()?.rsplit_once('@')?;
    Some(item.rsplit_once("::")?.0)
}

/// The innermost module `entry` is declared in, as the lookups place it
/// (`rust_scope::crate_path`): an inline `mod` around it, else its file's.
/// `None` without a source position.
fn declaring_module(entry: &StructMetadata) -> Option<String> {
    let file = Path::new(source_file(entry)?);
    let (_, position) = entry.source_identity.as_deref()?.rsplit_once('@')?;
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

/// The Rust name of `entry`.
fn rust_ident(entry: &StructMetadata) -> &str {
    entry.rust_ident.as_ref().unwrap_or(&entry.name)
}

/// Whether `entry` has type parameters.
fn is_generic(entry: &StructMetadata) -> bool {
    has_parameters(&entry.definition, rust_ident(entry))
}

/// Whether `own` has type parameters in its `definition`: a `<` follows it.
fn has_parameters(definition: &str, own: &str) -> bool {
    let mut after = definition.split(own).skip(1);
    after.any(|text| text.trim_start().starts_with('<'))
}

/// Whether the `keys` of a map in the `definition` of `own` may be what a parameter
/// of it stands for: a name that is no type the conversion knows.
fn names_a_parameter(keys: &str, definition: &str, own: &str) -> bool {
    has_parameters(definition, own)
        && words(keys, &[true; 256]).any(|(_, word, _)| !is_builtin_openapi_type(word))
}

/// The text of the first argument of a type, `after` its name: ` < K ` of
/// ` < K , V >`. More than that, when it has none.
fn first_argument(after: &str) -> &str {
    let mut depth = 0_i32;
    for (at, byte) in after.bytes().enumerate() {
        match byte {
            b'<' | b'(' | b'[' => depth += 1,
            b'>' | b')' | b']' => depth -= 1,
            b',' if depth <= 1 => return &after[..at],
            _ => {}
        }
    }
    after
}

/// Every word of `text` (an identifier without its `r#`, a keyword, a number)
/// that starts with one of `initials`, each with the path segment written
/// before it, empty for none, and the text after it: `Vec < b :: Foo >` is
/// `Vec`, `b`, and `Foo` after `b`. A string literal is text like any other:
/// attributes name types in one.
///
/// Byte by byte, since a macro crate is built without optimisations, where
/// `str`'s searches for a `char` take several times as long.
fn words<'a>(
    text: &'a str,
    initials: &[bool; 256],
) -> impl Iterator<Item = (&'a str, &'a str, &'a str)> {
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
                let segment = if colons == 2 { segment } else { "" };
                found = Some((segment, word, &text[at..]));
            }
        }
        found
    })
}

#[cfg(test)]
mod tests;
