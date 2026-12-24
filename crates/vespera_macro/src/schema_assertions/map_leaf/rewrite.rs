//! The one walk that rewrites an item's type paths to what its file binds them to
//! (sidecar of `map_leaf`): the crate and `std` aliases, and the bare `Map` / `JsonValue`
//! (R100-SCOPE-1, R101-SCOPE-3) and renamed spellings stored as a full path.

use crate::gather::Gather as _;
use std::borrow::Cow;

use quote::ToTokens;
use syn::Type;

use super::{is_std_item_path, resolve_root};
use crate::parser::schema::rewrite_attribute_types;
use crate::tree_walk::{NodeMut, Rewriter, walk_mut};

/// Replaces the aliased root of every type path, and every bare name of `targets` (a single
/// segment) by its full path, keeping its generic arguments. The caller leaves out the names
/// a generic parameter of the item shadows (see `site::unshadowed`).
#[derive(Clone, Copy)]
pub(super) struct PathRewriter<'a> {
    /// The aliased roots, `(alias, crate or std item)`.
    pub(super) aliases: &'a [(String, String)],
    /// The bare names, and the full path each becomes.
    pub(super) targets: &'a [(String, String)],
}

impl PathRewriter<'_> {
    /// The text of `input` rewritten.
    ///
    /// With no name to rewrite only the attribute lists change: they are stored re-spelled
    /// (their tokens one by one, a type as the parsed type prints), so that the text of an
    /// item depends neither on whether its file has an alias nor on how its lists are
    /// formatted. The lists of nearly every item are spelled so already, which its printed
    /// text tells.
    pub(super) fn text(mut self, input: &mut syn::DeriveInput) -> String {
        if self.aliases.is_empty() && self.targets.is_empty() {
            let text = input.to_token_stream().to_string();
            if is_plainly_spelled(&text) {
                return text;
            }
        }
        self.rewrite(NodeMut::DeriveInput(input));
        input.to_token_stream().to_string()
    }

    /// The full path a bare name of `targets` stands for, `None` for any other path.
    fn bare_target(self, type_path: &syn::TypePath) -> Option<syn::Path> {
        let path = &type_path.path;
        if self.targets.is_empty()
            || type_path.qself.is_some()
            || path.leading_colon.is_some()
            || path.segments.len() != 1
        {
            return None;
        }
        let segment = &path.segments[0];
        let name = segment.ident.to_string();
        let (_, target) = self.targets.iter().find(|(bare, _)| *bare == name)?;
        let mut path: syn::Path = syn::parse_str(target).ok()?;
        path.segments.last_mut()?.arguments = segment.arguments.clone();
        Some(path)
    }
}

impl Rewriter for PathRewriter<'_> {
    fn rewrite(&mut self, mut node: NodeMut<'_>) {
        match &mut node {
            NodeMut::Type(Type::Path(type_path)) => {
                if let Some(resolved) = resolve_root(&type_path.path, self.aliases) {
                    // `<T as sj::Tr>::X`: `position` counts the trait path's segments, so
                    // a root that grew into more segments moves it along (never shrinks:
                    // a target has at least one segment).
                    let grown = resolved.segments.len() - type_path.path.segments.len();
                    if let Some(qself) = type_path.qself.as_mut() {
                        qself.position += grown;
                    }
                    type_path.path = resolved;
                } else if let Some(target) = self.bare_target(type_path) {
                    type_path.path = target;
                }
            }
            // A trait bound's path (`T: sj::Trait`, `dyn sj::Trait`, `impl sj::Trait`)
            // is not a `TypePath`, so it is resolved here; its generic arguments stand
            // below it, and each type there is rewritten once.
            NodeMut::TraitBound(bound) => {
                if let Some(resolved) = resolve_root(&bound.path, self.aliases) {
                    bound.path = resolved;
                }
            }
            // The types a `#[schema(..)]` / `#[serde(..)]` list carries
            // (`value_type = sj::Value`, `into = "sj::Dto"`) are stored as tokens the
            // `vespera!` expansion re-parses, so they are rewritten like the type tree.
            NodeMut::Attribute(attr) => {
                let rewriter = *self;
                rewrite_attribute_types(std::slice::from_mut(attr), &|ty: &Type| {
                    let mut ty = ty.clone();
                    let mut rewriter = rewriter;
                    rewriter.rewrite(NodeMut::Type(&mut ty));
                    ty
                });
                return;
            }
            _ => {}
        }
        walk_mut(self, node);
    }
}

/// The aliases of `aliases` that name a `std` / `core` item (`use
/// std::collections::HashMap as Map;`), not a crate.
pub(in crate::schema_assertions) fn std_aliases(
    aliases: &[(String, String)],
) -> Vec<(String, String)> {
    aliases
        .iter()
        .filter(|(_, target)| is_std_item_path(target))
        .cloned()
        .into_list()
}

/// `ty` as the derive classifies its leaves: every root that aliases a `std` / `core` item
/// (one of `std_items`, see [`std_aliases`]) is that item's path, so the leaf walker and the
/// builtin / phantom checks read the std type (`Map<String, u8>` with `use
/// std::collections::HashMap as Map;` is walked as `HashMap<String, u8>`), and every bare
/// name of `targets` is its full path, as the stored text has it
/// (`ItemSite::name_the_files_items`). Crate aliases stay as written.
pub(in crate::schema_assertions) fn named_by_the_file<'t>(
    ty: &'t Type,
    std_items: &[(String, String)],
    targets: &[(String, String)],
) -> Cow<'t, Type> {
    if std_items.is_empty() && targets.is_empty() {
        return Cow::Borrowed(ty);
    }
    let mut named = ty.clone();
    PathRewriter {
        aliases: std_items,
        targets,
    }
    .rewrite(NodeMut::Type(&mut named));
    Cow::Owned(named)
}

/// Whether every `#[serde(..)]` and `#[schema(..)]` list in `text`, an item as the compiler
/// prints it, stands there as the walk of [`PathRewriter`] leaves it: it names no type, and
/// has the spaces of tokens written one by one.
///
/// The compiler prints a list with the spaces of the file (`rename="x"`), and the text is
/// part of the key of the build cache, which an item that was only formatted must not miss.
/// So the answer is no for whatever this does not read: the walk is right for every list.
fn is_plainly_spelled(text: &str) -> bool {
    text.match_indices('#').all(|(at, _)| {
        let list = match &text.as_bytes()[at + 1..] {
            [b'[', b's', b'e', b'r', b'd', b'e', list @ ..]
            | [b'[', b's', b'c', b'h', b'e', b'm', b'a', list @ ..] => list,
            // The print of proc-macro2 itself (`# [serde (default)]`).
            [b' ', b'[', ..] => return false,
            _ => return true,
        };
        match list {
            [b'(', list @ ..] => plain_list(list).is_some(),
            // A longer name: `#[serde_as(..)]`.
            _ => word_len(list) > 0,
        }
    })
}

/// [`is_plainly_spelled`] for one list, read from behind its `(`: `word`,
/// `word = literal` and `rename(..)`, with a space behind a `,` and around a `=` and no
/// other. The compiler may break a line at a space.
fn plain_list(mut list: &[u8]) -> Option<()> {
    let mut open = 1;
    loop {
        let (key, rest) = list.split_at(word_len(list));
        // The keys that name a type (`parser::schema::attribute_types`).
        if matches!(key, b"" | b"value_type" | b"into" | b"from" | b"try_from") {
            return None;
        }
        // A keyword has a space before its `(`.
        if let [b'(', nested @ ..] = rest {
            matches!(key, b"rename" | b"rename_all" | b"bound").then_some(())?;
            (open, list) = (open + 1, nested);
            continue;
        }
        list = match after_space(rest) {
            Some(assigned) => after_literal(after_space(assigned.strip_prefix(b"=")?)?)?,
            None => rest,
        };
        if list.starts_with(b",)") {
            list = &list[1..];
        }
        while let [b')', rest @ ..] = list {
            (open, list) = (open - 1, rest);
            if open == 0 {
                return Some(());
            }
        }
        list = after_space(list.strip_prefix(b",")?)?;
    }
}

/// What follows the string, number or word `text` starts with.
fn after_literal(text: &[u8]) -> Option<&[u8]> {
    if let [b'"', rest @ ..] | [b'r', b'"', rest @ ..] = text {
        let raw = text[0] == b'r';
        let mut at = 0;
        while *rest.get(at)? != b'"' {
            at += if rest[at] == b'\\' && !raw { 2 } else { 1 };
        }
        return Some(&rest[at + 1..]);
    }
    let mut len = word_len(text);
    if let [b'.', fraction @ ..] = &text[len..]
        && text[0].is_ascii_digit()
        && fraction.first().is_some_and(u8::is_ascii_digit)
    {
        len += 1 + word_len(fraction);
    }
    (len > 0).then(|| &text[len..])
}

/// What follows the space at the start of `text`, `None` when there is none.
fn after_space(text: &[u8]) -> Option<&[u8]> {
    let rest = text.trim_ascii_start();
    (rest.len() < text.len()).then_some(rest)
}

/// The length of the word `text` starts with.
fn word_len(text: &[u8]) -> usize {
    let mut len = 0;
    while len < text.len()
        && matches!(text[len], b'0'..=b'9' | b'A'..=b'Z' | b'_' | b'a'..=b'z' | 0x80..)
    {
        len += 1;
    }
    len
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// Without a name to rewrite, [`PathRewriter::text`] is what the full walk leaves: the
    /// types a list names are printed again in every place one can stand.
    #[rstest]
    #[case::structure(
        "#[schema(value_type=sj::Dto<T>)] #[serde(into=\"Dto<T>\")] #[doc=\"x\"] pub struct S<#[serde(from=\"A<u8>\")] 'a, #[schema(value_type=B<u8>)] T: Clone, #[serde(from=\"C<u8>\")] const N: usize> where T: sj::Tr { #[serde(try_from=\"D<u8>\",default)] a: Map<T>, #[schema(min_length=3)] pub b: &'a [u8; N] }"
    )]
    #[case::tuple("struct S(#[serde(from=\"A<u8>\")] u8, #[garde(from=\"B<u8>\")] u8);")]
    #[case::unit("#[serde(from=\"A<u8>\")] struct S;")]
    #[case::enumeration(
        "#[serde(tag=\"t\")] enum E { #[serde(from=\"A<u8>\")] A, B(#[schema(value_type=B<u8>)] u8), C { #[serde(from=\"C<u8>\")] c: u8 } }"
    )]
    #[case::union_type("#[serde(from=\"A<u8>\")] union U { #[serde(from=\"C<u8>\")] c: u8 }")]
    fn an_item_without_a_name_to_rewrite_is_what_the_full_walk_leaves(#[case] src: &str) {
        let written: syn::DeriveInput = syn::parse_str(src).unwrap();
        let none = PathRewriter {
            aliases: &[],
            targets: &[],
        };
        let text = none.text(&mut written.clone());
        let mut walked = written.clone();
        let mut walk = none;
        walk.rewrite(NodeMut::DeriveInput(&mut walked));
        assert_eq!(text, walked.to_token_stream().to_string());
        assert_ne!(text, written.to_token_stream().to_string());
    }

    /// An item whose attributes name no type is its own text (proc-macro2 prints a list in
    /// one way), whatever its lists say and whether its file has an alias or not: two
    /// modules may declare one definition under one name, and only one of them have the
    /// alias.
    #[rstest]
    #[case::no_list("pub struct S<T> { a: Vec<T>, b: &'static [u8; 2] }")]
    #[case::other_keys(
        "#[serde(rename_all=\"camelCase\",default)] struct S { #[serde(default=\"now\",skip_serializing_if=\"none\")] #[schema(minimum=-1,example=\"from = a\")] a: i32 }"
    )]
    #[case::words_of_a_comment(
        "/// Converted from = into value_type.\nstruct S { from: u8, into: u8 }"
    )]
    #[case::no_type("struct S { #[serde(with=\"m\",into=\"not a type\")] a: u8 }")]
    fn an_item_that_names_no_type_is_its_own_text(#[case] src: &str) {
        let written: syn::DeriveInput = syn::parse_str(src).unwrap();
        let alias = [("sj".to_owned(), "serde_json".to_owned())];
        for aliases in [&[][..], &alias] {
            let targets = &[];
            let text = PathRewriter { aliases, targets }.text(&mut written.clone());
            assert_eq!(text, written.to_token_stream().to_string());
        }
    }

    /// What the compiler prints of a formatted list without a type is what the walk leaves.
    #[rstest]
    #[case::no_list("#[doc = \" # Errors\"] #[garde(length(min=1))] struct S { r#type: u8 }")]
    #[case::longer_name("#[serde_as(as=\"A\")] struct S;")]
    #[case::words("#[serde(default)] #[serde(flatten, skip)] struct S;")]
    #[case::literals(
        "#[schema(minimum = 1, maximum = 2.5, nullable = true, example = \"a\\\", b\", pattern = r\"^\\\")]"
    )]
    #[case::typed_words_as_values("#[serde(rename = \"from\", tag = \"into\")]")]
    #[case::nested("#[serde(rename(serialize = \"a\", deserialize = \"b\"), default)]")]
    #[case::last_nested("#[serde(default, rename_all(serialize = \"a\"))]")]
    #[case::last_comma("#[schema(minimum = 1, maximum = 2,)] #[serde(bound(serialize = \"a\",))]")]
    #[case::broken_line("#[schema(minimum = 1,\n    maximum\n    =\n    2)]")]
    fn a_formatted_list_is_plain(#[case] text: &str) {
        assert!(is_plainly_spelled(text));
    }

    /// Another spelling of a list, and one with something else in it, is left to the walk.
    #[rstest]
    #[case::typed("#[schema(value_type = Wire)]")]
    #[case::into("#[serde(default, into = \"A\")]")]
    #[case::from("#[serde(from = \"A\")]")]
    #[case::try_from("#[serde(try_from = \"A\")]")]
    #[case::second_list("#[serde(default)] #[serde(from = \"A\")]")]
    #[case::no_space("#[serde(rename=\"a\")]")]
    #[case::no_space_before("#[serde(rename= \"a\")]")]
    #[case::no_space_behind("#[serde(rename =\"a\")]")]
    #[case::no_space_between("#[serde(default,flatten)]")]
    #[case::space_before_a_comma("#[serde(default , flatten)]")]
    #[case::space_inside("#[serde( default)]")]
    #[case::space_at_the_end("#[serde(default )]")]
    #[case::space_before_a_list("#[serde(rename (serialize = \"a\"))]")]
    #[case::another_list("#[schema(crate(a))]")]
    #[case::empty("#[serde()]")]
    #[case::no_list("#[serde = \"a\"]")]
    #[case::negative("#[schema(minimum = -1)]")]
    #[case::range("#[schema(example = 1..5)]")]
    #[case::field("#[schema(example = a.b)]")]
    #[case::path("#[schema(example = a::b)]")]
    #[case::hashes("#[schema(pattern = r#\"a\"#)]")]
    #[case::no_value("#[schema(minimum = )]")]
    #[case::no_end("#[serde(rename = \"a\\")]
    #[case::own_print("# [serde (default)]")]
    fn any_other_list_is_not_plain(#[case] text: &str) {
        assert!(!is_plainly_spelled(text));
    }
}
