//! The types a request can reach, read off the source text.
//!
//! A type's request view (`{Name}Input`, see `request_view`) documents a
//! handler's parameters and body. Most types of a crate are only returned:
//! naming, building and comparing a request view for each of them, to drop it
//! once the document is built (`prune_unreferenced_inputs`), was most of the
//! work of a generation (500 routes, 3632 types: 334 request views kept).
//!
//! The types are found before anything is parsed: every identifier the
//! parameters of the handlers are written with, then every identifier of the
//! definitions those name, and so on. What an identifier is there (a type, a
//! field, a word of a string or a doc comment) is not asked, so the answer may
//! hold a type too many, never one too few: the conversion looks a component up
//! by the last segment of a written path, by the component a
//! `<module>::Entity` / `<module>::Schema` path stands for ([`conventional`]),
//! or by the declaration an import renames or the type a `type` alias stands for
//! (`SharedIdents`). The component a
//! `#[schema(ref = "..")]` names is referenced as it is, never as its request
//! view: it needs none for that ([`names_a_view`] is the exception).

use crate::gather::Gather as _;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use quote::ToTokens;

use super::shared_idents::{SharedIdents, declared_ident};
use crate::metadata::CollectedMetadata;
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::type_utils::{capitalize_first, snake_to_pascal_case};

/// The identifier-like words of a text: runs of ASCII letters, digits and `_`,
/// and of any character that is not ASCII.
pub struct Words<'a>(pub &'a str);

pub(super) const fn is_word(byte: u8) -> bool {
    matches!(byte, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | 0x80..)
}

impl<'a> Iterator for Words<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let bytes = self.0.as_bytes();
        let mut start = 0;
        while !is_word(*bytes.get(start)?) {
            start += 1;
        }
        let mut end = start;
        while end < bytes.len() && is_word(bytes[end]) {
            end += 1;
        }
        let word = &self.0[start..end];
        self.0 = &self.0[end..];
        Some(word)
    }
}

/// The components `module` names in front of `::Entity` or `::Schema`: a
/// relation's (`serde_attrs::entity_candidates`; its `Schema` may be registered
/// under its own ident) and the `{Module}Schema` / `{module}Schema` convention
/// of the type conversion.
fn conventional(module: &str) -> [String; 6] {
    let capitalized = capitalize_first(module);
    let pascal = snake_to_pascal_case(&capitalized);
    [
        "Schema".to_string(),
        format!("{pascal}Schema"),
        pascal,
        format!("{capitalized}Schema"),
        capitalized,
        format!("{module}Schema"),
    ]
}

/// `signature` up to its last `->`, unless that arrow stands among the
/// parameters (`State<fn() -> u8>`): their list is then closed after it. What is
/// left holds every parameter, and at worst a part of the return type.
pub fn before_return(signature: &str) -> &str {
    let Some(arrow) = signature.rfind("->") else {
        return signature;
    };
    let mut open = 0_usize;
    for byte in &signature.as_bytes()[arrow..] {
        match byte {
            b'(' => open += 1,
            b')' if open == 0 => return signature,
            b')' => open -= 1,
            _ => {}
        }
    }
    &signature[..arrow]
}

/// The parameters of every handler of the document, as text: those of the
/// stored signatures (`#[route]`), and those of the functions of `file_cache`
/// named like a route (a handler no `#[route]` stored, or a production twin).
///
/// A stored signature is taken without its return type.
pub(in crate::openapi_generator) fn handler_parameters<'a>(
    metadata: &CollectedMetadata,
    file_cache: &HashMap<String, syn::File>,
    route_storage: &'a [StoredRouteInfo],
) -> Vec<Cow<'a, str>> {
    let stored = route_storage.iter();
    let mut parameters: Vec<Cow<'a, str>> = stored
        .map(|route| Cow::Borrowed(before_return(&route.fn_sig_str)))
        .into_list();
    if !file_cache.is_empty() {
        let routes = metadata.routes.iter();
        let handlers: HashSet<&str> = routes.map(|route| route.function_name.as_str()).collect();
        for item in file_cache.values().flat_map(|file| &file.items) {
            if let syn::Item::Fn(function) = item
                && handlers.contains(function.sig.ident.to_string().as_str())
            {
                let inputs = function.sig.inputs.to_token_stream();
                parameters.push(Cow::Owned(inputs.to_string()));
            }
        }
    }
    parameters
}

/// Whether a type stands for a request view by its name (`#[schema(ref =
/// "PageInput")]` beside a `Page`, where no type is called `PageInput`). The name
/// does not tell whose view it is (`InputNames` avoids a taken one), so then every
/// type is given one.
fn names_a_view(metadata: &CollectedMetadata, declared: &HashMap<&str, Vec<usize>>) -> bool {
    let overriding = metadata
        .structs
        .iter()
        .filter(|meta| !meta.include_in_openapi);
    overriding
        .flat_map(|meta| meta.definition.split("ref").skip(1))
        .filter_map(|after| {
            let value = after.trim_start().strip_prefix('=')?.trim_start();
            value.strip_prefix('"')?.split('"').next()
        })
        .any(|name| name.contains("Input") && !declared.contains_key(name))
}

/// For each of `metadata.structs`, whether `parameters` (see
/// [`handler_parameters`]) can reach it (see the module docs).
pub(in crate::openapi_generator) fn request_types(
    metadata: &CollectedMetadata,
    parameters: &[Cow<'_, str>],
    shared: &SharedIdents,
) -> Vec<bool> {
    #[cfg(test)]
    if EVERY_TYPE.with(std::cell::Cell::get) {
        return vec![true; metadata.structs.len()];
    }
    // Every type by its schema name and by its Rust ident: several types may
    // answer to one of them, and each may be the one meant.
    let mut declared: HashMap<&str, Vec<usize>> = HashMap::with_capacity(metadata.structs.len());
    for (index, meta) in metadata.structs.iter().enumerate() {
        declared.entry(&meta.name).or_default().push(index);
        let ident = declared_ident(meta);
        if ident != meta.name {
            declared.entry(ident).or_default().push(index);
        }
    }
    if names_a_view(metadata, &declared) {
        return vec![true; metadata.structs.len()];
    }
    let mut reached = vec![false; metadata.structs.len()];
    let mut pending: Vec<&str> = parameters.iter().map(AsRef::as_ref).into_list();
    // A shared or renamed ident stands for one of these declarations.
    pending.extend(shared.declarations());
    let mut aliases = HashSet::new();
    while let Some(text) = pending.pop() {
        let mut reach = |word: &str| {
            for &index in declared.get(word).into_iter().flatten() {
                if !std::mem::replace(&mut reached[index], true) {
                    pending.push(&metadata.structs[index].definition);
                }
            }
        };
        let mut previous = "";
        let mut targets = Vec::new();
        for word in Words(text) {
            if matches!(word, "Entity" | "Schema") {
                for name in conventional(previous) {
                    reach(&name);
                }
            }
            reach(word);
            // A parameter is read as written: the definitions name no alias any more.
            let stands_for = shared.alias(word);
            if !stands_for.is_empty() && aliases.insert(word) {
                targets.extend(stands_for.iter().map(String::as_str));
            }
            previous = word;
        }
        pending.extend(targets);
    }
    reached
}

#[cfg(test)]
thread_local! {
    /// Test switch: every type counts as reached, as before this module (the
    /// oracle of the differential tests).
    static EVERY_TYPE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod tests;
