//! Field transformation logic for `schema_type`! macro.
//!
//! This module contains functions for building the partial and rename maps,
//! rebuilding serde attributes, and deciding whether `omit` / `pick` skip a
//! field (R28-SM4-L3: there are no filter-set builders any more).
//!
//! # Overview
//!
//! The `schema_type`! macro applies transformations to the source struct to create a new schema type.
//! This module provides utilities to:
//! - Construct rename maps for field renaming
//! - Track which fields should be made optional (partial)
//! - Apply serde rename strategies (camelCase, `snake_case`, etc.)
//! - Decide per field whether `omit` / `pick` keep it
//!
//! # Key Functions
//!
//! - [`should_skip_field`] - Whether omit / pick drop a field (Rust identifiers;
//!   the names are resolved by `validation::resolve_filter_names`)
//! - [`build_partial_config`] - Determine optional field configuration
//! - [`build_rename_map`] - Create field name mapping for renames
//! - [`container_serde_attrs`] / [`field_serde_attrs`] - Rebuild serde attributes for the generated struct
//!
//! # Example
//!
//! ```ignore
//! let (partial_all, partial_set) = build_partial_config(&partial_mode);
//! ```

use crate::gather::Gather as _;
use std::collections::{HashMap, HashSet};

use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use syn::punctuated::Punctuated;

use super::cfg_eval::{cfg_attr_metas, statically_false};
use super::file_lookup::{call_site_module, is_extern_crate};
use super::generate_type::helper_key::generated_beside;
use super::input::PartialMode;
use super::module_scope::{
    Namespace, Resolved, module_scope, path_tokens, readable_through, resolve_name,
    resolve_value_name,
};
use super::type_utils::{external_glob, is_prelude_name, is_std_resolved, several_external_globs};
use crate::parser::extract_rename_all_for;
use crate::parser::schema::{SerdeSide, extract_field_rename_for, rename_field};

mod camel_case;
pub use camel_case::camel_case_pin;

/// Builds the partial set based on partial mode.
///
/// Returns (`partial_all`, `partial_set`) where:
/// - `partial_all` is true if all fields should be made optional
/// - `partial_set` contains specific fields to make optional (empty if `partial_all`)
#[allow(clippy::ref_option)]
pub fn build_partial_config(partial: &Option<PartialMode>) -> (bool, HashSet<String>) {
    let partial_all = matches!(partial, Some(PartialMode::All));
    let partial_set: HashSet<String> = match partial {
        Some(PartialMode::Fields(fields)) => fields.iter().cloned().collect(),
        _ => HashSet::new(),
    };
    (partial_all, partial_set)
}

/// Builds the rename map from input without cloning the source Vec.
pub fn build_rename_map(rename: Option<&Vec<(String, String)>>) -> HashMap<String, String> {
    rename.into_iter().flatten().cloned().collect()
}

/// Container serde keys that are never copied onto the generated struct:
/// `rename_all` is re-emitted from the effective strategy, `from` /
/// `try_from` / `into` / `default` require impls (`From`, `TryFrom`, `Into`,
/// `Default`) the generated type does not have, and `bound` names type
/// parameters it does not have (a generic source is instantiated); `remote`
/// turns the derives into inherent fns for another type (L6, round 18: the
/// DTO lost its `Serialize` / `Deserialize` impls).
const CONTAINER_STRIPPED_KEYS: &[&str] = &[
    "rename_all",
    "from",
    "try_from",
    "into",
    "default",
    "bound",
    "remote",
];

/// Name of a serde list item (`rename`, `default`, `with`, ...).
pub(super) fn serde_key(meta: &syn::Meta) -> String {
    meta.path()
        .segments
        .last()
        .map(|seg| seg.ident.to_string())
        .unwrap_or_default()
}

/// Rebuilds `#[serde(...)]` attributes item by item, keeping only the items
/// `keep` accepts. An attribute left without items is dropped; one whose list
/// does not parse as `syn::Meta` items is kept verbatim so serde itself
/// reports the problem.
pub fn rebuild_serde_attrs<'a>(
    attrs: impl IntoIterator<Item = &'a syn::Attribute>,
    keep: impl FnMut(&syn::Meta) -> bool,
) -> Vec<TokenStream> {
    rebuild_rooted_serde_attrs(attrs, None, keep)
}

/// [`rebuild_serde_attrs`] with the function paths of every item re-rooted at
/// `module_path` first ([`reroot_serde_metas`]; `None`: they already are).
fn rebuild_rooted_serde_attrs<'a>(
    attrs: impl IntoIterator<Item = &'a syn::Attribute>,
    module_path: Option<&[String]>,
    mut keep: impl FnMut(&syn::Meta) -> bool,
) -> Vec<TokenStream> {
    let mut out = Vec::new();
    for attr in attrs {
        if !attr.path().is_ident("serde") {
            continue;
        }
        let Ok(mut items) =
            attr.parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
        else {
            out.push(quote! { #attr });
            continue;
        };
        if let Some(module_path) = module_path {
            reroot_serde_metas(items.iter_mut(), module_path);
        }
        let kept: Vec<&syn::Meta> = items.iter().filter(|meta| keep(meta)).into_list();
        if !kept.is_empty() {
            out.push(quote! { #[serde(#(#kept),*)] });
        }
    }
    out
}

/// Container serde attributes for the generated struct: every source key
/// except [`CONTAINER_STRIPPED_KEYS`], rebuilt key by key so e.g.
/// `deny_unknown_fields` survives next to a stripped `rename_all`.
///
/// A struct `#[serde(tag = "...")]` writes the container's serde name as the
/// tag value, which defaults to the Rust ident. When the source has a `tag`
/// but no container `rename`, the DTO gets `#[serde(rename = "<Source>")]`
/// so the tag value stays the source's (a source `rename` is copied as is;
/// a one-sided `rename(serialize = "..")` gets the other side,
/// `rename(deserialize = "<Source>")`, and vice versa). Only the serialize
/// side writes the tag: serde never reads a struct's internal tag on input,
/// so the deserialize side merely keeps the container name serde hands the
/// deserializer (`deserialize_struct`) the source's.
pub fn container_serde_attrs(attrs: &[syn::Attribute], source_ident: &str) -> Vec<TokenStream> {
    let mut has_tag = false;
    let (mut ser_renamed, mut de_renamed) = (false, false);
    let mut out = rebuild_serde_attrs(attrs, |meta| {
        let key = serde_key(meta);
        has_tag |= key == "tag";
        if key == "rename" {
            let (ser, de) = rename_sides(meta);
            ser_renamed |= ser;
            de_renamed |= de;
        }
        !CONTAINER_STRIPPED_KEYS.contains(&key.as_str())
    });
    if has_tag {
        match (ser_renamed, de_renamed) {
            (false, false) => out.push(quote! { #[serde(rename = #source_ident)] }),
            (true, false) => out.push(quote! { #[serde(rename(deserialize = #source_ident))] }),
            (false, true) => out.push(quote! { #[serde(rename(serialize = #source_ident))] }),
            (true, true) => {}
        }
    }
    out
}

/// Which sides a container `rename` names: `rename = ".."` both,
/// `rename(serialize = "..")` / `rename(deserialize = "..")` one.
fn rename_sides(meta: &syn::Meta) -> (bool, bool) {
    let syn::Meta::List(list) = meta else {
        return (true, true);
    };
    let Ok(items) = list.parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
    else {
        return (true, true);
    };
    let names = |side: &str| items.iter().any(|item| item.path().is_ident(side));
    (names("serialize"), names("deserialize"))
}

/// A field `partial` wrapped into `Option<T>`: the context needed to keep a
/// custom serde codec (`with` / `serialize_with` / `deserialize_with`) on it.
pub struct OptionWrap<'a> {
    /// Prefix of the generated adapter fns (`__vespera_<Struct>_<field>`).
    pub adapter_prefix: &'a str,
    /// The unwrapped field type `T`.
    pub inner_ty: &'a TokenStream,
}

/// Field serde attributes for the generated struct, plus the adapter fns a
/// `partial` field with a custom codec needs (empty otherwise).
///
/// - `strip_rename`: drop `rename` (the caller emits the wire name itself).
/// - `wrap`: the field type became `Option<T>` (`partial`), so the keys
///   typed against `T` cannot be copied verbatim:
///   - `default = "path"` is dropped (a missing `Option` field already
///     deserializes to `None`);
///   - `skip_serializing_if` becomes `skip_serializing_if =
///     "Option::is_none"`, so an unset field stays absent from the output;
///   - `with` / `serialize_with` / `deserialize_with` are routed through
///     generated adapters over `Option<T>` (`Some` goes through the source
///     fn, `None` serializes as none), so the field keeps the source's wire
///     format. Such a field also gets `default` (serde requires it for a
///     missing field read by a custom fn) and `skip_serializing_if =
///     "Option::is_none"`.
///
/// Every serde function path is re-rooted at `module_path`, the module the
/// field is written in (`None`: it already is; see [`reroot_serde_paths`]).
pub fn field_serde_attrs(
    attrs: &[syn::Attribute],
    module_path: Option<&[String]>,
    wrap: Option<&OptionWrap<'_>>,
    strip_rename: bool,
) -> (Vec<TokenStream>, TokenStream) {
    let mut dropped_skip_if = false;
    let mut kept_default = false;
    let mut ser_fn: Option<syn::ExprPath> = None;
    let mut de_fn: Option<syn::ExprPath> = None;
    let mut out = rebuild_rooted_serde_attrs(attrs, module_path, |meta| {
        let key = serde_key(meta);
        // `bound` names type parameters the (instantiated) DTO lacks.
        if (strip_rename && key == "rename") || key == "bound" {
            return false;
        }
        if wrap.is_none() {
            return true;
        }
        match key.as_str() {
            "skip_serializing_if" => {
                dropped_skip_if = true;
                false
            }
            "with" | "serialize_with" | "deserialize_with" => {
                if let Some(path) = codec_path(meta) {
                    match key.as_str() {
                        "with" => {
                            ser_fn = Some(append_segment(&path, "serialize"));
                            de_fn = Some(append_segment(&path, "deserialize"));
                        }
                        "serialize_with" => ser_fn = Some(path),
                        _ => de_fn = Some(path),
                    }
                }
                false
            }
            "default" => {
                let bare = matches!(meta, syn::Meta::Path(_));
                kept_default |= bare;
                bare
            }
            _ => true,
        }
    });
    let Some(wrap) = wrap else {
        return (out, TokenStream::new());
    };
    let inner = wrap.inner_ty;
    let mut keys: Vec<TokenStream> = Vec::new();
    let mut adapters = TokenStream::new();
    if de_fn.is_some() && !kept_default {
        keys.push(quote! { default });
    }
    if let Some(ser) = &ser_fn {
        let name = format!("{}_ser", wrap.adapter_prefix);
        let ident = syn::Ident::new(&name, proc_macro2::Span::call_site());
        keys.push(quote! { serialize_with = #name });
        adapters.extend(quote! {
            #[doc(hidden)]
            #[allow(non_snake_case, clippy::ref_option)]
            pub(crate) fn #ident<__S: serde::Serializer>(
                value: &Option<#inner>,
                serializer: __S,
            ) -> ::core::result::Result<__S::Ok, __S::Error> {
                match value {
                    Some(inner) => #ser(inner, serializer),
                    None => serializer.serialize_none(),
                }
            }
        });
    }
    if let Some(de) = &de_fn {
        let name = format!("{}_de", wrap.adapter_prefix);
        let ident = syn::Ident::new(&name, proc_macro2::Span::call_site());
        keys.push(quote! { deserialize_with = #name });
        adapters.extend(quote! {
            #[doc(hidden)]
            #[allow(non_snake_case)]
            pub(crate) fn #ident<'de, __D: serde::Deserializer<'de>>(
                deserializer: __D,
            ) -> ::core::result::Result<Option<#inner>, __D::Error> {
                #de(deserializer).map(Some)
            }
        });
    }
    if dropped_skip_if || ser_fn.is_some() || de_fn.is_some() {
        keys.push(quote! { skip_serializing_if = "Option::is_none" });
    }
    if !keys.is_empty() {
        out.push(quote! { #[serde(#(#keys),*)] });
    }
    (out, adapters)
}

/// Serde keys whose string value is a function / module path.
const SERDE_PATH_KEYS: &[&str] = &[
    "default",
    "skip_serializing_if",
    "with",
    "serialize_with",
    "deserialize_with",
];

/// The source field's attributes with every serde function path
/// (`default = "path"`, `skip_serializing_if`, `with`, `serialize_with`,
/// `deserialize_with`) re-rooted at the SOURCE module: the DTO is emitted
/// at the `schema_type!` call site, where `default_name` /
/// `codecs::as_string` of another module did not resolve. Paths the source
/// module does not define or import (`Option::is_none`, `String::is_empty`)
/// are kept as written; a name only an external glob import supplies is that
/// glob's (R66-SM4-L3).
pub fn reroot_serde_paths<'a>(
    attrs: impl IntoIterator<Item = &'a syn::Attribute>,
    module_path: &[String],
) -> Vec<syn::Attribute> {
    let mut rerooted: Vec<syn::Attribute> = attrs.into_iter().cloned().into_list();
    for attr in &mut rerooted {
        if attr.path().is_ident("serde")
            && let Ok(mut items) =
                attr.parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
            && let syn::Meta::List(list) = &mut attr.meta
        {
            reroot_serde_metas(items.iter_mut(), module_path);
            list.tokens = quote! { #items };
        }
    }
    rerooted
}

/// [`reroot_serde_paths`] for the items of one `serde(..)` list.
pub fn reroot_serde_metas<'a>(
    items: impl IntoIterator<Item = &'a mut syn::Meta>,
    module_path: &[String],
) {
    for meta in items {
        if let syn::Meta::NameValue(nv) = meta
            && SERDE_PATH_KEYS.contains(&serde_key_of(&nv.path).as_str())
            && let ns = serde_path_namespace(&serde_key_of(&nv.path))
            && let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(lit),
                ..
            }) = &mut nv.value
            && let Some(rerooted) = reroot_path(&lit.value(), module_path, ns)
        {
            *lit = syn::LitStr::new(&rerooted, lit.span());
        }
    }
}

/// The namespace of a serde path's last segment: `with = ".."` names a module
/// (its `serialize` / `deserialize`), every other key names a fn, a value
/// (R71-SM4-L1).
pub(super) fn serde_path_namespace(key: &str) -> Namespace {
    if key == "with" {
        Namespace::Type
    } else {
        Namespace::Value
    }
}

fn serde_key_of(path: &syn::Path) -> String {
    path.get_ident()
        .map(ToString::to_string)
        .unwrap_or_default()
}

/// `path` resolved in `module_path` (`None` when it is not a path or not
/// known there), its last segment in `ns` (R71-SM4-L1).
pub(super) fn reroot_path(path: &str, module_path: &[String], ns: Namespace) -> Option<String> {
    let path: syn::Path = syn::parse_str(path).ok()?;
    Some(path_text(&reroot_syn_path(&path, module_path, ns)?))
}

/// `path` as a serde path string: `a::b::f`, the spaces generic arguments
/// need (`&'a str`, `dyn Trait`) kept.
fn path_text(path: &syn::Path) -> String {
    let text = path.to_token_stream().to_string();
    if path.segments.iter().all(|seg| seg.arguments.is_none()) {
        text.replace(' ', "")
    } else {
        text.replace(" :: ", "::")
    }
}

/// The path a name only one external glob import of `module_path` can supply
/// names: the glob's base followed by `segments` (`use shared_utils::*;`
/// supplies `helper`, R66-SM4-L3). A prelude or path-root name, and a module
/// with several external globs (which one supplies the name is a guess), give
/// `None`: the path stays as written.
pub(super) fn glob_supplied(segments: &[String], module_path: &[String]) -> Option<Vec<String>> {
    let first = segments.first()?;
    // A std-resolved root (`Default::default`, `std::u32::MAX`, `Some`) or a
    // `--extern` crate root (`codec_crate::as_hex`) names the same item in every
    // module, so no glob supplies it (R67-SM4-1; the type side agrees).
    if is_prelude_name(first)
        || is_std_resolved(first)
        || is_extern_crate(first)
        || matches!(first.as_str(), "crate" | "self" | "super" | "Self")
    {
        return None;
    }
    let scope = module_scope(module_path)?;
    let glob = external_glob(&scope)?;
    (!several_external_globs(&scope)).then(|| glob.iter().chain(segments).cloned().into_list())
}

/// `path` resolved in `module_path` (`None` when it has a leading `::` or
/// the module does not know it). `ns` is the namespace of its last segment: a
/// value (a fn, a const) for a serde / garde expression path, a type or module
/// otherwise, so a same-named item of the other namespace is not the one named
/// (R71-SM4-L1). Generic arguments (`Limit::<u8>::get`, or
/// `Page::<User>::size` from a `Self::` of an instantiated source) stay on
/// their segment as written: the resolution replaces the leading
/// segment(s) only, so the written segments keep their place at the end.
pub(super) fn reroot_syn_path(
    path: &syn::Path,
    module_path: &[String],
    ns: Namespace,
) -> Option<syn::Path> {
    if path.leading_colon.is_some() {
        return None;
    }
    let segments: Vec<String> = path
        .segments
        .iter()
        // Unraw, like every scope key: `r#type::de` names the `type` module.
        .map(|segment| crate::parser::strip_raw_prefix_owned(segment.ident.to_string()))
        .into_list();
    let resolved = match ns {
        Namespace::Type => resolve_name(&segments, module_path),
        Namespace::Value => resolve_value_name(&segments, module_path),
    };
    let resolved = match resolved {
        Resolved::Path(mut resolved) => {
            // What the call site cannot read by any path is refused where the DTO is
            // checked ([`unreadable_serde_path`]).
            let private = readable_through(&resolved, ns, call_site_module().as_deref());
            resolved.drain(private.unwrap_or_default());
            resolved
        }
        Resolved::Unknown => generated_beside(&segments, module_path)
            .or_else(|| glob_supplied(&segments, module_path))?,
    };
    // Keyword segments (`r#type`) are raw again on output.
    let mut rerooted: syn::Path = syn::parse2(path_tokens(&resolved)).ok()?;
    // Counted from the end: `self::` / `super::` (never generic) collapse,
    // an import expands the first segment into several.
    let (written, total) = (path.segments.len(), rerooted.segments.len());
    for (index, segment) in path.segments.iter().enumerate() {
        if !segment.arguments.is_none() {
            let target = (total + index).checked_sub(written)?;
            rerooted.segments[target].arguments = segment.arguments.clone();
        }
    }
    Some(rerooted)
}

/// `Self` in the serde function paths (`"Self::f"`) and the `#[garde(..)]`
/// rules (`custom(Self::check)`) of `item` (its fields' and its own
/// attributes, also inside a `cfg_attr`) spelled `self_path`: the source
/// struct's name, with the instantiated type arguments of a generic source
/// (`Page::<User>`, E0282 without them). The attributes are emitted on the
/// DTO, where `Self` is the DTO (E0599: no `f` there); [`reroot_path`] /
/// [`reroot_syn_path`] then root the name at the source module.
pub fn name_self_in_paths(item: &mut syn::ItemStruct, self_path: &syn::Path) {
    let name = SelfName {
        tokens: quote!(#self_path),
        text: path_text(self_path),
    };
    let field_attrs = item.fields.iter_mut().flat_map(|field| &mut field.attrs);
    for attr in item.attrs.iter_mut().chain(field_attrs) {
        let mode = SelfMode::of(attr.path().get_ident());
        if (mode != SelfMode::Other || attr.path().is_ident("cfg_attr"))
            && let syn::Meta::List(list) = &mut attr.meta
        {
            list.tokens = name_self(std::mem::take(&mut list.tokens), &name, mode);
        }
    }
}

/// What `Self` becomes in [`name_self_in_paths`].
struct SelfName {
    tokens: TokenStream,
    text: String,
}

/// The attribute list a token list belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SelfMode {
    Serde,
    Garde,
    /// Neither (a `cfg_attr` list, a predicate).
    Other,
}

impl SelfMode {
    fn of(ident: Option<&proc_macro2::Ident>) -> Self {
        match ident {
            Some(ident) if ident == "serde" => Self::Serde,
            Some(ident) if ident == "garde" => Self::Garde,
            _ => Self::Other,
        }
    }
}

/// [`name_self_in_paths`] over one token list of `mode`.
fn name_self(tokens: TokenStream, name: &SelfName, mode: SelfMode) -> TokenStream {
    use proc_macro2::TokenTree;
    let mut out: Vec<TokenTree> = Vec::new();
    for tree in tokens {
        match tree {
            TokenTree::Group(group) => {
                // A `serde(..)` / `garde(..)` list nested in a `cfg_attr(..)`.
                let mode = match out.last() {
                    Some(TokenTree::Ident(ident)) if mode == SelfMode::Other => {
                        SelfMode::of(Some(ident))
                    }
                    _ => mode,
                };
                let stream = name_self(group.stream(), name, mode);
                let mut renamed = proc_macro2::Group::new(group.delimiter(), stream);
                renamed.set_span(group.span());
                out.push(TokenTree::Group(renamed));
            }
            TokenTree::Literal(lit) if mode == SelfMode::Serde && follows_path_key(&out) => {
                out.push(self_named_literal(&lit, &name.text).unwrap_or(TokenTree::Literal(lit)));
            }
            // The `Self` of a garde rule's `Self::..` path.
            TokenTree::Punct(colon)
                if mode == SelfMode::Garde
                    && colon.as_char() == ':'
                    && matches!(out.last(), Some(TokenTree::Ident(ident)) if ident == "Self") =>
            {
                out.pop();
                out.extend(name.tokens.clone());
                out.push(TokenTree::Punct(colon));
            }
            // The `Self` of a garde rule's qualified path (`<Self as T>::f`):
            // the source struct, not the DTO (R81-SM4-L1).
            TokenTree::Ident(ident)
                if mode == SelfMode::Garde
                    && ident == "Self"
                    && matches!(out.last(), Some(TokenTree::Punct(lt)) if lt.as_char() == '<') =>
            {
                out.extend(name.tokens.clone());
            }
            other => out.push(other),
        }
    }
    out.into_iter().collect()
}

/// `out` ends with `<serde path key> =`.
fn follows_path_key(out: &[proc_macro2::TokenTree]) -> bool {
    use proc_macro2::TokenTree;
    matches!(out, [.., TokenTree::Ident(key), TokenTree::Punct(eq)]
        if eq.as_char() == '=' && SERDE_PATH_KEYS.contains(&key.to_string().as_str()))
}

/// The string literal `"Self::f"` as `"Name::f"` (`None` for any other
/// literal).
fn self_named_literal(lit: &proc_macro2::Literal, name: &str) -> Option<proc_macro2::TokenTree> {
    let value = syn::parse2::<syn::LitStr>(proc_macro2::TokenTree::Literal(lit.clone()).into())
        .ok()?
        .value();
    let rest = value.strip_prefix("Self::")?;
    let renamed = syn::LitStr::new(&format!("{name}::{rest}"), lit.span());
    Some(proc_macro2::TokenTree::Literal(renamed.token()))
}

/// The function / module path of a `with = "..."`-style key (`None` when it
/// is not a string path; the key is then dropped).
fn codec_path(meta: &syn::Meta) -> Option<syn::ExprPath> {
    let syn::Meta::NameValue(nv) = meta else {
        return None;
    };
    let syn::Expr::Lit(syn::ExprLit {
        lit: syn::Lit::Str(lit),
        ..
    }) = &nv.value
    else {
        return None;
    };
    lit.parse().ok()
}

/// `module` + `serialize` -> `module::serialize` (serde's `with` expansion).
fn append_segment(path: &syn::ExprPath, segment: &str) -> syn::ExprPath {
    let mut path = path.clone();
    path.path
        .segments
        .push(syn::PathSegment::from(syn::Ident::new(
            segment,
            proc_macro2::Span::call_site(),
        )));
    path
}

/// Wire name of a field the `rename` parameter renamed: the Rust field
/// changes, the JSON key does not. It is the source field's explicit serde
/// `rename` (per side), else `rename_all` applied to the SOURCE field name.
pub fn renamed_field_serde_rename(
    attrs: &[syn::Attribute],
    source_field_name: &str,
    rename_all: &RenameAll,
) -> TokenStream {
    let serde_only: Vec<syn::Attribute> = attrs
        .iter()
        .filter(|attr| attr.path().is_ident("serde"))
        .cloned()
        .into_list();
    let ser = extract_field_rename_for(&serde_only, SerdeSide::Serialize)
        .unwrap_or_else(|| rename_field(source_field_name, rename_all.serialize.as_deref()));
    let de = extract_field_rename_for(&serde_only, SerdeSide::Deserialize)
        .unwrap_or_else(|| rename_field(source_field_name, rename_all.deserialize.as_deref()));
    if ser == de {
        quote! { #[serde(rename = #ser)] }
    } else {
        quote! { #[serde(rename(serialize = #ser, deserialize = #de))] }
    }
}

/// Multipart twin of [`renamed_field_serde_rename`]: pins the form field name
/// of a generated field to the source's with `#[form_data(field_name =
/// "...")]`, resolved in the `Multipart` derive's order:
///
/// 1. the source's `#[form_data(field_name)]` -> `None` (copied as is);
/// 2. the source's deserialize-side `#[serde(rename)]` (multipart mode does not copy serde
///    attributes, so it is pinned for renamed AND kept fields);
/// 3. `renamed` only: `rename_all` applied to the SOURCE field name (the
///    Rust field changed, the form field must not).
pub fn field_form_name(
    attrs: &[syn::Attribute],
    source_field_name: &str,
    rename_all: &str,
    renamed: bool,
) -> Option<TokenStream> {
    let only = |name: &str| -> Vec<syn::Attribute> {
        attrs
            .iter()
            .filter(|attr| attr.path().is_ident(name))
            .cloned()
            .into_list()
    };
    if extract_field_rename_for(&only("form_data"), SerdeSide::Serialize).is_some() {
        return None;
    }
    let name = match extract_field_rename_for(&only("serde"), SerdeSide::Deserialize) {
        Some(name) => name,
        None if renamed => rename_field(source_field_name, Some(rename_all)),
        None => return None,
    };
    Some(quote! { #[form_data(field_name = #name)] })
}

/// Extracts doc attributes from a struct or field.
pub fn extract_doc_attrs(attrs: &[syn::Attribute]) -> Vec<&syn::Attribute> {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .into_list()
}

/// The DTO's `rename_all` per serde side. A source with
/// `#[serde(rename_all(serialize = "..", deserialize = ".."))]` keeps both
/// sides (it used to collapse to the serialize side); `None` = no renaming.
#[derive(Debug, PartialEq, Eq)]
pub struct RenameAll {
    pub serialize: Option<String>,
    pub deserialize: Option<String>,
}

impl RenameAll {
    /// `rule` on both sides.
    pub fn both(rule: &str) -> Self {
        Self {
            serialize: Some(rule.to_string()),
            deserialize: Some(rule.to_string()),
        }
    }

    /// The container attribute: `rename_all = ".."`, or the per-side list.
    pub fn attr(&self) -> TokenStream {
        match (&self.serialize, &self.deserialize) {
            (Some(ser), Some(de)) if ser == de => quote! { #[serde(rename_all = #ser)] },
            (ser, de) => {
                let ser = ser.iter().map(|ser| quote! { serialize = #ser });
                let de = de.iter().map(|de| quote! { deserialize = #de });
                quote! { #[serde(rename_all(#(#ser,)* #(#de),*))] }
            }
        }
    }
}

/// serde's `rename_all` rules (`serde_derive::internals::case::RULES`).
const RENAME_RULES: [&str; 8] = [
    "lowercase",
    "UPPERCASE",
    "PascalCase",
    "camelCase",
    "snake_case",
    "SCREAMING_SNAKE_CASE",
    "kebab-case",
    "SCREAMING-KEBAB-CASE",
];

/// The `rename_all = ".."` parameter's rule, checked against serde's list:
/// a `multipart` DTO derives no serde, so a typo used to be accepted and
/// silently rename nothing.
pub fn rename_rule(lit: &syn::LitStr) -> syn::Result<String> {
    let rule = lit.value();
    if RENAME_RULES.contains(&rule.as_str()) {
        return Ok(rule);
    }
    let expected = RENAME_RULES.map(|rule| format!("{rule:?}")).join(", ");
    Err(syn::Error::new(
        lit.span(),
        format!("unknown rename rule `rename_all = {rule:?}`, expected one of {expected}"),
    ))
}

/// How a `schema_type!` DTO renames its fields.
pub struct DtoRenaming {
    /// The rule the DTO's serde / Multipart derive is read with (`""` when
    /// [`Self::raw_names`]: the empty rule is the identity for `rename_field`).
    pub effective: String,
    /// The container's `rename_all` attribute source.
    pub rename_all: RenameAll,
    /// A `multipart` DTO whose source has no deserialize-side `rename_all`
    /// keeps the RAW Rust field names, which the source's `Multipart` derive
    /// reads; the camelCase default would read other form fields (R23-CJ1-M1).
    pub raw_names: bool,
}

/// The source's attributes without its `#[try_from_multipart(..)]` items: the
/// serde view of the container (`extract_rename_all_for` then reads serde's
/// own `rename_all` only).
pub fn serde_only_attrs(attrs: &[syn::Attribute]) -> Vec<syn::Attribute> {
    attrs
        .iter()
        .filter(|attr| !attr.path().is_ident("try_from_multipart"))
        .cloned()
        .into_list()
}

/// The [`DtoRenaming`] of a DTO built from a source with `source_attrs`: the
/// `rename_all` parameter, else the source's own rule (both of its sides when
/// they differ), else "camelCase". `side` is the one [`DtoRenaming::effective`]
/// reads: `multipart` mode takes the deserialize side, like the `Multipart`
/// derive of the source (it used the serialize side, so a source with
/// `rename_all(serialize = .., deserialize = ..)` expected other form
/// field names).
pub fn dto_renaming(
    input_rename_all: Option<&String>,
    multipart: bool,
    source_attrs: &[syn::Attribute],
    side: SerdeSide,
) -> DtoRenaming {
    // The parameter overrides the source on both sides: nothing of it is read.
    if let Some(rule) = input_rename_all {
        return DtoRenaming {
            effective: rule.clone(),
            rename_all: RenameAll::both(rule),
            raw_names: false,
        };
    }
    // A non-multipart DTO is read by serde, which never reads the source's
    // `try_from_multipart(rename_all)` (it names form fields): only serde's own
    // rule applies to it (R24-SM4-M1).
    let form_rule = |attr: &syn::Attribute| attr.path().is_ident("try_from_multipart");
    let source_attrs: std::borrow::Cow<'_, [syn::Attribute]> =
        if multipart || !source_attrs.iter().any(form_rule) {
            std::borrow::Cow::Borrowed(source_attrs)
        } else {
            std::borrow::Cow::Owned(serde_only_attrs(source_attrs))
        };
    let serialize = extract_rename_all_for(&source_attrs, SerdeSide::Serialize);
    let deserialize = extract_rename_all_for(&source_attrs, SerdeSide::Deserialize);
    if multipart && deserialize.is_none() {
        return DtoRenaming {
            effective: String::new(),
            rename_all: RenameAll {
                serialize: None,
                deserialize: None,
            },
            raw_names: true,
        };
    }
    let own = match side {
        SerdeSide::Serialize => &serialize,
        SerdeSide::Deserialize => &deserialize,
    };
    let effective = own.clone().unwrap_or_else(|| "camelCase".to_string());
    let rename_all = if serialize == deserialize {
        RenameAll::both(&effective)
    } else {
        RenameAll {
            serialize,
            deserialize,
        }
    };
    DtoRenaming {
        effective,
        rename_all,
        raw_names: false,
    }
}

/// Extracts `#[form_data(...)]` attributes from a field.
///
/// Used in multipart mode to preserve `form_data` attributes from the source struct
/// on generated fields (e.g., `#[form_data(limit = "10MiB")]`).
pub fn extract_form_data_attrs(attrs: &[syn::Attribute]) -> Vec<&syn::Attribute> {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("form_data"))
        .into_list()
}

/// Checks if a field should be filtered out based on omit/pick rules.
///
/// Returns true if the field should be skipped.
pub fn should_skip_field(
    field_name: &str,
    omit_set: &HashSet<String>,
    pick_set: &HashSet<String>,
) -> bool {
    // Apply omit filter
    if !omit_set.is_empty() && omit_set.contains(field_name) {
        return true;
    }
    // Apply pick filter
    if !pick_set.is_empty() && !pick_set.contains(field_name) {
        return true;
    }
    false
}

/// Checks if a field should be wrapped in Option for partial mode.
pub fn should_wrap_in_option(
    field_name: &str,
    partial_all: bool,
    partial_set: &HashSet<String>,
    is_already_option: bool,
    is_relation: bool,
) -> bool {
    (partial_all || partial_set.contains(field_name)) && !is_already_option && !is_relation
}

/// The serde items of `attrs` a DTO carrying them keeps: the plain
/// `serde(..)` ones and, when `conditional`, those of a `cfg_attr(p,
/// serde(..))` whose predicate is not statically false (a field's DTO keeps
/// that `cfg_attr`, so rustc may read the item; R57-SM3-L1). A container's
/// DTO keeps no `cfg_attr` serde item (`container_serde_attrs`).
fn serde_items(attrs: &[syn::Attribute], conditional: bool) -> Vec<syn::Meta> {
    let serde_list = |meta: &syn::Meta| {
        meta.require_list()
            .ok()
            .filter(|list| list.path.is_ident("serde"))
            .and_then(|list| {
                list.parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
                    .ok()
            })
            .unwrap_or_default()
    };
    let plain = attrs
        .iter()
        .filter(|attr| attr.path().is_ident("serde"))
        .flat_map(|attr| serde_list(&attr.meta));
    let conditional_items = cfg_attr_metas(attrs)
        .into_iter()
        .filter(|(predicate, _)| conditional && !statically_false(predicate))
        .flat_map(|(_, meta)| serde_list(&meta));
    plain.chain(conditional_items).into_list()
}

/// The first serde function path of a field's `attrs` (`default = "f"`,
/// `with = "m::f"`, ...) naming an item the call site cannot read: the DTO
/// carrying the attribute is emitted there, where a private `f` of
/// `module_path` is `E0603`. `cfg_attr` items count unless statically false.
pub fn unreadable_serde_path(
    attrs: &[syn::Attribute],
    module_path: &[String],
    call_site: Option<&[String]>,
) -> Option<syn::Error> {
    unreadable_serde_item(&serde_items(attrs, true), module_path, call_site, false)
}

/// [`unreadable_serde_path`] for a field `partial` wraps in `Option`: its
/// `default = "f"` and `skip_serializing_if = "f"` are dropped from the DTO
/// ([`field_serde_attrs`]), so only the codec paths still name an item there
/// (R65-SM2-M1).
pub fn unreadable_wrapped_serde_path(
    attrs: &[syn::Attribute],
    module_path: &[String],
    call_site: Option<&[String]>,
) -> Option<syn::Error> {
    unreadable_serde_item(&serde_items(attrs, true), module_path, call_site, true)
}

/// [`unreadable_serde_path`] for a container: only its plain `serde(..)` items
/// are judged, since the DTO emits no container `cfg_attr` serde item.
pub fn unreadable_container_serde_path(
    attrs: &[syn::Attribute],
    module_path: &[String],
    call_site: Option<&[String]>,
) -> Option<syn::Error> {
    unreadable_serde_item(&serde_items(attrs, false), module_path, call_site, false)
}

fn unreadable_serde_item(
    items: &[syn::Meta],
    module_path: &[String],
    call_site: Option<&[String]>,
    wrapped: bool,
) -> Option<syn::Error> {
    items.iter().find_map(|meta| {
        let syn::Meta::NameValue(nv) = meta else {
            return None;
        };
        let syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(lit),
            ..
        }) = &nv.value
        else {
            return None;
        };
        let key = serde_key_of(&nv.path);
        if !SERDE_PATH_KEYS.contains(&key.as_str())
            || (wrapped && matches!(key.as_str(), "default" | "skip_serializing_if"))
        {
            return None;
        }
        let path: syn::Path = syn::parse_str(&lit.value()).ok()?;
        if path.leading_colon.is_some() {
            return None;
        }
        let names: Vec<String> = path
            .segments
            .iter()
            .map(|segment| crate::parser::strip_raw_prefix_owned(segment.ident.to_string()))
            .into_list();
        // The same namespace the reroot resolves this key in (R71-SM4-L1): a
        // `with` module is a type, the other keys are values.
        let ns = serde_path_namespace(&key);
        let resolved = match ns {
            Namespace::Type => resolve_name(&names, module_path),
            Namespace::Value => resolve_value_name(&names, module_path),
        };
        let Resolved::Path(resolved) = resolved else {
            return None;
        };
        readable_through(&resolved, ns, call_site).err().map(|_| {
            syn::Error::new_spanned(
                lit,
                format!(
                    "serde path `{}` names an item private to its module: make it `pub(crate)`, or declare the DTO in that module",
                    lit.value()
                ),
            )
        })
    })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod schema_type_option_tests;
#[cfg(test)]
mod tests_round57;
#[cfg(test)]
mod tests_round66;
#[cfg(test)]
mod tests_round71;
