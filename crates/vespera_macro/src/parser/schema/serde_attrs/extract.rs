use crate::schema_macro::cfg_eval::{Predicate, statically_false};
use crate::tree_walk::nested_meta;
use syn::ext::IdentExt;

use super::fallback::{
    contains_standalone_word, quoted_value_after_key, scan_default_from_raw_tokens,
};

/// Which half of serde a (possibly side-specific) name is read for:
/// `rename(serialize = "a", deserialize = "b")` / `rename_all(serialize = ..,
/// deserialize = ..)` name a member differently per direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SerdeSide {
    /// Output (response bodies, and schemas shared by both directions).
    Serialize,
    /// Input only (query / path parameters).
    Deserialize,
}

impl SerdeSide {
    pub(super) const fn key(self) -> &'static str {
        match self {
            Self::Serialize => "serialize",
            Self::Deserialize => "deserialize",
        }
    }
}

/// The value of a `key = "x"` / `key(serialize = "a", deserialize = "b")`
/// serde key for `side`. A side the list does not name yields `None` (serde
/// then keeps the default name for that side — the other side's value never
/// leaks in).
fn sided_value(
    meta: &syn::meta::ParseNestedMeta<'_>,
    side: SerdeSide,
) -> syn::Result<Option<String>> {
    if meta.input.peek(syn::Token![=]) {
        return Ok(Some(meta.value()?.parse::<syn::LitStr>()?.value()));
    }
    let mut found = None;
    if meta.input.peek(syn::token::Paren) {
        meta.parse_nested_meta(|inner| {
            let value = inner.value()?.parse::<syn::LitStr>()?;
            if inner.path.is_ident(side.key()) {
                found = Some(value.value());
            }
            Ok(())
        })?;
    }
    Ok(found)
}

/// First value of the serde key whose last path segment is `key`, for
/// `side`; the raw-token scan runs only when a `#[serde]` list failed to
/// parse (see [`quoted_value_after_key`], which never reads a side list).
pub(super) fn extract_sided_key(
    attrs: &[syn::Attribute],
    key: &str,
    side: SerdeSide,
) -> Option<String> {
    let mut found = None;
    let parsed = walk_serde_keys(attrs, |meta| {
        if meta
            .path
            .segments
            .last()
            .is_none_or(|seg| seg.ident.unraw() != key)
        {
            return Ok(false);
        }
        if let Some(value) = sided_value(meta, side)? {
            found.get_or_insert(value);
        }
        Ok(true)
    });
    if found.is_some() || parsed {
        return found;
    }
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("serde"))
        .filter_map(|attr| attr.meta.require_list().ok())
        .find_map(|list| quoted_value_after_key(&list.tokens.to_string(), key))
}

/// Container `rename_all` rule read with [`SerdeSide::Serialize`] and the
/// multipart-aware fallback: serde's own `rename_all` first, then
/// `#[try_from_multipart(rename_all)]`. That is not the pure serialize-side rule;
/// an owner that derives `Serialize` takes [`extract_serde_rename_all`].
pub fn extract_rename_all(attrs: &[syn::Attribute]) -> Option<String> {
    extract_rename_all_for(attrs, SerdeSide::Serialize)
}

/// Container `rename_all` rule for `side`: serde's own `rename_all` first, then
/// the `#[try_from_multipart(rename_all = "...")]` fallback. That fallback
/// names form fields, so an owner that derives `Serialize` must not use it on
/// the serialize side (see [`extract_serde_rename_all`]).
pub fn extract_rename_all_for(attrs: &[syn::Attribute], side: SerdeSide) -> Option<String> {
    extract_sided_key(attrs, "rename_all", side).or_else(|| multipart_rename_all(attrs))
}

/// `#[try_from_multipart(rename_all = "...")]`.
pub(super) fn multipart_rename_all(attrs: &[syn::Attribute]) -> Option<String> {
    string_attr_value(attrs, "try_from_multipart", "rename_all")
}

/// Container `rename_all` that serde's `Serialize` writes: only serde's own
/// `rename_all` (no `try_from_multipart` fallback). For an owner that derives
/// `Serialize`, the response view documents the names serde writes.
pub fn extract_serde_rename_all(attrs: &[syn::Attribute]) -> Option<String> {
    extract_sided_key(attrs, "rename_all", SerdeSide::Serialize)
}

/// The string value of `key` in the first `#[attr(...)]` list carrying it;
/// other `key = value` entries are skipped instead of aborting the walk.
fn string_attr_value(attrs: &[syn::Attribute], attr: &str, key: &str) -> Option<String> {
    let mut found = None;
    walk_attr_keys(attrs, attr, &mut |meta| {
        if !meta.path.is_ident(key) {
            return Ok(false);
        }
        found.get_or_insert(meta.value()?.parse::<syn::LitStr>()?.value());
        Ok(true)
    });
    found
}

/// Field / variant `rename` (the serialize side). Schemas are shared by
/// request and response bodies, so they use the serialized name; an input-only
/// `rename(deserialize = "..")` leaves it at the default.
///
/// No production caller left after round 27 (`schema!` / `schema_type!` read
/// the owner-aware [`extract_field_rename_owned`]); kept for its tests.
#[allow(dead_code)]
pub fn extract_field_rename(attrs: &[syn::Attribute]) -> Option<String> {
    extract_field_rename_for(attrs, SerdeSide::Serialize)
}

/// Field / variant `rename` for `side`, for an owner that does NOT derive
/// `Serialize`; see [`extract_field_rename_owned`].
pub fn extract_field_rename_for(attrs: &[syn::Attribute], side: SerdeSide) -> Option<String> {
    extract_field_rename_owned(attrs, side, false)
}

/// Field rename for `side`, where `owner_serializes` says whether the struct
/// (or enum) owning the field derives `serde::Serialize` ([`derives_serialize`]).
///
/// On the read side `form_data(field_name)` comes FIRST: the `Multipart`
/// derive (its only reader) parses a form field by that name before any serde
/// rename, so the request view documents what the parser accepts.
///
/// The write side keeps serde's rename when it sets one. With none, an owner
/// that does NOT derive `Serialize` (a multipart-only struct) writes nothing
/// serde-named, so its response view documents the form field name (the
/// `struct_schema` tests `multipart_field_names` pin this): the field is
/// documented under `form_data(field_name)` on both sides. An owner that
/// derives `Serialize` writes the Rust name (or `rename_all`) instead, so its
/// response view documents that name while the request view keeps the form
/// field name.
pub fn extract_field_rename_owned(
    attrs: &[syn::Attribute],
    side: SerdeSide,
    owner_serializes: bool,
) -> Option<String> {
    match side {
        SerdeSide::Deserialize => {
            extract_form_data_field_name(attrs).or_else(|| extract_sided_key(attrs, "rename", side))
        }
        SerdeSide::Serialize => extract_sided_key(attrs, "rename", side).or_else(|| {
            if owner_serializes {
                None
            } else {
                extract_form_data_field_name(attrs)
            }
        }),
    }
}

/// Whether the item's `#[derive(..)]` lists serde's `Serialize`, by its last
/// path segment (`Serialize`, `serde::Serialize`, `::serde::Serialize`), also
/// inside a `#[cfg_attr(predicate, derive(..))]` whose predicate is not known
/// to be false (see [`cfg_attr_derives_serialize`]).
pub fn derives_serialize(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if attr.path().is_ident("derive") {
            derive_lists_serialize(attr)
        } else {
            attr.path().is_ident("cfg_attr") && cfg_attr_derives_serialize(attr)
        }
    })
}

/// Whether a `#[derive(..)]` attribute lists `Serialize`: read off its text,
/// a list of paths and nothing else (every view of a struct asks, and a parse
/// of the list allocates some forty times).
fn derive_lists_serialize(attr: &syn::Attribute) -> bool {
    let syn::Meta::List(list) = &attr.meta else {
        return false;
    };
    list.tokens.to_string().split(',').any(|path| {
        let name = path.rsplit(':').next().unwrap_or(path).trim();
        name.strip_prefix("r#").unwrap_or(name) == "Serialize"
    })
}

/// Whether a `#[cfg_attr(predicate, derive(..), ..)]` lists `Serialize` while
/// its predicate is not known to be false. An undecidable predicate (`unix`,
/// `test`, a feature outside rustc) counts as active: the derive may be
/// compiled in. The active reading is the conservative one for the response
/// view: where the derive is compiled in, serde writes the Rust (or serde
/// renamed) field name, never a `form_data` rename, so that name is what
/// the response documents on this path (see `extract_field_rename_owned`).
fn cfg_attr_derives_serialize(attr: &syn::Attribute) -> bool {
    let parsed = attr.parse_args_with(|input: syn::parse::ParseStream<'_>| {
        let predicate: Predicate = input.parse()?;
        input.parse::<syn::Token![,]>()?;
        let metas =
            syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated(input)?;
        Ok((predicate, metas))
    });
    let Ok((predicate, metas)) = parsed else {
        return false;
    };
    !statically_false(&predicate)
        && metas.iter().any(|meta| match meta {
            syn::Meta::List(list) if list.path.is_ident("derive") => list
                .parse_args_with(
                    syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
                )
                .is_ok_and(|paths| {
                    paths.iter().any(|path| {
                        path.segments
                            .last()
                            .is_some_and(|seg| seg.ident.unraw() == "Serialize")
                    })
                }),
            _ => false,
        })
}

/// `#[form_data(field_name = "...")]`.
pub(super) fn extract_form_data_field_name(attrs: &[syn::Attribute]) -> Option<String> {
    string_attr_value(attrs, "form_data", "field_name")
}

/// `#[serde(alias = "...")]` names of a field / variant, in declaration
/// order. serde's `Deserialize` also accepts each of them in place of the
/// (deserialize-side) name; `Serialize` never writes them.
pub fn extract_aliases(attrs: &[syn::Attribute]) -> Vec<String> {
    let mut aliases = Vec::new();
    walk_serde_keys(attrs, |meta| {
        if !meta.path.is_ident("alias") {
            return Ok(false);
        }
        aliases.push(meta.value()?.parse::<syn::LitStr>()?.value());
        Ok(true)
    });
    aliases
}

/// Extract skip attribute from field attributes.
/// Returns true if the field never reaches the wire: `#[serde(skip)]`, or
/// both `skip_serializing` and `skip_deserializing` (across every
/// `#[serde(..)]` list, as serde merges them).
pub fn extract_skip(attrs: &[syn::Attribute]) -> bool {
    extract_serde_skip_flags(attrs).fully_skipped()
}

// Presence flags for the serde skip/other keywords on a field or variant.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SerdeSkipFlags {
    pub skip: bool,
    pub skip_serializing: bool,
    pub skip_deserializing: bool,
    pub skip_serializing_if: bool,
    pub other: bool,
}

impl SerdeSkipFlags {
    /// The member never appears on the wire in either direction.
    #[must_use]
    pub const fn fully_skipped(self) -> bool {
        self.skip || (self.skip_serializing && self.skip_deserializing)
    }

    /// The member is neither written nor read on `side`.
    #[must_use]
    pub const fn skipped_on(self, side: SerdeSide) -> bool {
        self.skip
            || match side {
                SerdeSide::Serialize => self.skip_serializing,
                SerdeSide::Deserialize => self.skip_deserializing,
            }
    }
}

/// Collect [`SerdeSkipFlags`] from `#[serde(...)]` attributes.
///
/// Unlike the single-keyword extractors, this consumes `key = value` and
/// `key(...)` payloads so an unrelated `skip_serializing_if = "..."` or
/// `rename(serialize = "..")` never aborts the walk; the raw-token fallback
/// still covers anything the structured walk cannot parse.
pub fn extract_serde_skip_flags(attrs: &[syn::Attribute]) -> SerdeSkipFlags {
    let mut flags = SerdeSkipFlags::default();
    for attr in attrs {
        if !attr.path().is_ident("serde") {
            continue;
        }
        let mut local = SerdeSkipFlags::default();
        #[cfg(test)]
        LIST_WALKS.set(LIST_WALKS.get() + 1);
        let parsed = nested_meta(attr, &mut |meta| {
            if let Some(ident) = meta.path.segments.last().map(|seg| &seg.ident) {
                if ident == "skip" {
                    local.skip = true;
                } else if ident == "skip_serializing" {
                    local.skip_serializing = true;
                } else if ident == "skip_deserializing" {
                    local.skip_deserializing = true;
                } else if ident == "skip_serializing_if" {
                    local.skip_serializing_if = true;
                } else if ident == "other" {
                    local.other = true;
                }
            }
            if meta.input.peek(syn::Token![=]) {
                meta.value()?.parse::<syn::Expr>()?;
            } else if meta.input.peek(syn::token::Paren) {
                meta.input.parse::<proc_macro2::Group>()?;
            }
            Ok(())
        });
        if parsed.is_err()
            && let syn::Meta::List(meta_list) = &attr.meta
        {
            let tokens = meta_list.tokens.to_string();
            local.skip |= contains_standalone_word(&tokens, "skip");
            local.skip_serializing |= contains_standalone_word(&tokens, "skip_serializing");
            local.skip_deserializing |= contains_standalone_word(&tokens, "skip_deserializing");
            local.skip_serializing_if |= contains_standalone_word(&tokens, "skip_serializing_if");
            local.other |= contains_standalone_word(&tokens, "other");
        }
        flags.skip |= local.skip;
        flags.skip_serializing |= local.skip_serializing;
        flags.skip_deserializing |= local.skip_deserializing;
        flags.skip_serializing_if |= local.skip_serializing_if;
        flags.other |= local.other;
    }
    flags
}

/// Walk every `#[serde(...)]` key, calling `on_key(meta)` for each one and
/// consuming any `= value` / `(...)` payload the callback left unread (it
/// returns `false`), so an unrelated key never aborts the walk.
///
/// Returns `false` when any `#[serde(...)]` list failed to parse.
pub(super) fn walk_serde_keys(
    attrs: &[syn::Attribute],
    mut on_key: impl FnMut(&syn::meta::ParseNestedMeta<'_>) -> syn::Result<bool>,
) -> bool {
    walk_attr_keys(attrs, "serde", &mut on_key)
}

#[cfg(test)]
thread_local! {
    /// Test probe: the attribute lists this thread has parsed (every walk over
    /// one builds a token buffer and parses each key's path and value again).
    pub static LIST_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`walk_serde_keys`] over the `#[name(...)]` attributes.
pub(super) fn walk_attr_keys(
    attrs: &[syn::Attribute],
    name: &str,
    on_key: &mut dyn FnMut(&syn::meta::ParseNestedMeta<'_>) -> syn::Result<bool>,
) -> bool {
    let mut all_parsed = true;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident(name)) {
        #[cfg(test)]
        LIST_WALKS.set(LIST_WALKS.get() + 1);
        let parsed = nested_meta(attr, &mut |meta| {
            if !on_key(&meta)? {
                skip_payload(&meta)?;
            }
            Ok(())
        });
        all_parsed &= parsed.is_ok();
    }
    all_parsed
}

/// Consume the `= value` / `(...)` payload of a key, if it has one.
pub(super) fn skip_payload(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<()> {
    if meta.input.peek(syn::Token![=]) {
        meta.value()?.parse::<syn::Expr>()?;
    } else if meta.input.peek(syn::token::Paren) {
        meta.input.parse::<proc_macro2::Group>()?;
    }
    Ok(())
}

/// `#[serde(deny_unknown_fields)]` is present on the container.
pub fn extract_deny_unknown_fields(attrs: &[syn::Attribute]) -> bool {
    let mut found = false;
    walk_serde_keys(attrs, |meta| {
        found |= meta.path.is_ident("deny_unknown_fields");
        Ok(false)
    });
    found
}

/// Whether the serde key `meta` names `key` by its LAST path segment, so a
/// qualified `module::key` is recognised by the structured walk itself.
fn last_segment_is(meta: &syn::meta::ParseNestedMeta<'_>, key: &str) -> bool {
    meta.path
        .segments
        .last()
        .is_some_and(|seg| seg.ident.unraw() == key)
}

/// The token strings of every `#[serde(...)]` list, for the raw-token
/// fallbacks that run only when a structured walk failed to parse.
fn serde_list_tokens(attrs: &[syn::Attribute]) -> impl Iterator<Item = String> + '_ {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("serde"))
        .filter_map(|attr| attr.meta.require_list().ok())
        .map(|list| list.tokens.to_string())
}

/// Extract flatten attribute from field attributes
/// Returns true if #[serde(flatten)] is present
///
/// Every other key's `= value` / `(...)` payload is consumed by
/// [`walk_serde_keys`], so `with = "helpers::flatten_opt"` never aborts the
/// walk into the raw-token fallback (which ignores string literals anyway).
pub fn extract_flatten(attrs: &[syn::Attribute]) -> bool {
    let mut found = false;
    let parsed = walk_serde_keys(attrs, |meta| {
        found |= last_segment_is(meta, "flatten");
        Ok(false)
    });
    found
        || (!parsed
            && serde_list_tokens(attrs).any(|tokens| contains_standalone_word(&tokens, "flatten")))
}

/// Extract default attribute from field attributes
/// Returns:
/// - Some(None) if #[serde(default)] is present (no function)
/// - `Some(Some(function_name))` if #[serde(default = "`function_name`")] is present
/// - None if no default attribute is present
///
/// Keys before `default` (`rename = "defaultValue", default`) are consumed by
/// [`walk_serde_keys`], so they never hide it.
#[allow(clippy::option_option)]
pub fn extract_default(attrs: &[syn::Attribute]) -> Option<Option<String>> {
    let mut found: Option<Option<String>> = None;
    let parsed = walk_serde_keys(attrs, |meta| {
        if !last_segment_is(meta, "default") {
            return Ok(false);
        }
        if meta.input.peek(syn::Token![=]) {
            // `default = "path"`; any other value is not a serde default.
            if let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) = crate::parser::parse_value(meta.value()?)?
            {
                found.get_or_insert(Some(s.value()));
            }
            return Ok(true);
        }
        found.get_or_insert(None);
        Ok(false)
    });
    // Fallback ONLY when structured parsing FAILED: a successful walk already
    // determined whether `default` is present.
    if found.is_none() && !parsed {
        found = serde_list_tokens(attrs).find_map(|tokens| scan_default_from_raw_tokens(&tokens));
    }
    found
}

#[cfg(test)]
mod tests {
    #![allow(clippy::option_option)]
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case(
        r#"#[serde(rename_all_fields = "camelCase")] enum E {}"#,
        Some("camelCase")
    )]
    #[case(
        r#"#[serde(rename_all = "snake_case", rename_all_fields = "kebab-case")] enum E {}"#,
        Some("kebab-case")
    )]
    #[case(
        r#"#[serde(rename_all_fields = "lowercase")] #[serde(rename_all_fields = "UPPERCASE")] enum E {}"#,
        Some("lowercase")
    )]
    #[case(
        r#"#[serde(rename_all_fields(serialize = "camelCase"))] enum E {}"#,
        Some("camelCase")
    )]
    #[case(
        r#"#[serde(rename_all_fields(deserialize = "camelCase"))] enum E {}"#,
        None
    )]
    #[case(r"#[serde(rename_all_fields = 1)] enum E {}", None)]
    #[case(r#"#[other(rename_all_fields = "camelCase")] enum E {}"#, None)]
    #[case(r"enum E {}", None)]
    fn rename_all_fields_cases(#[case] src: &str, #[case] expected: Option<&str>) {
        let item: syn::ItemEnum = syn::parse_str(src).unwrap();
        assert_eq!(
            extract_sided_key(&item.attrs, "rename_all_fields", SerdeSide::Serialize).as_deref(),
            expected
        );
    }

    #[rstest]
    #[case(r"#[serde(deny_unknown_fields)] struct S;", true)]
    #[case(
        r#"#[serde(rename_all = "camelCase", deny_unknown_fields)] struct S;"#,
        true
    )]
    #[case(r"#[serde(default)] struct S;", false)]
    #[case(r"struct S;", false)]
    fn deny_unknown_fields_cases(#[case] src: &str, #[case] expected: bool) {
        let item: syn::ItemStruct = syn::parse_str(src).unwrap();
        assert_eq!(extract_deny_unknown_fields(&item.attrs), expected);
    }
    #[rstest]
    #[case(r#"#[serde(rename_all = "camelCase")] struct Foo;"#, Some("camelCase"))]
    #[case(
        r#"#[serde(rename_all = "snake_case")] struct Foo;"#,
        Some("snake_case")
    )]
    #[case(
        r#"#[serde(rename_all = "kebab-case")] struct Foo;"#,
        Some("kebab-case")
    )]
    #[case(
        r#"#[serde(rename_all = "PascalCase")] struct Foo;"#,
        Some("PascalCase")
    )]
    // Multiple attributes - this is the bug case
    #[case(
        r#"#[serde(rename_all = "camelCase", default)] struct Foo;"#,
        Some("camelCase")
    )]
    #[case(
        r#"#[serde(default, rename_all = "snake_case")] struct Foo;"#,
        Some("snake_case")
    )]
    #[case(
    r#"#[serde(rename_all = "kebab-case", skip_serializing_if = "Option::is_none")] struct Foo;"#,
    Some("kebab-case")
)]
    // No rename_all
    #[case(r"#[serde(default)] struct Foo;", None)]
    #[case(r"#[derive(Debug)] struct Foo;", None)]
    fn test_extract_rename_all(#[case] item_src: &str, #[case] expected: Option<&str>) {
        let item: syn::ItemStruct = syn::parse_str(item_src).unwrap();
        let result = extract_rename_all(&item.attrs);
        assert_eq!(result.as_deref(), expected);
    }

    #[test]
    fn test_extract_rename_all_enum_with_deny_unknown_fields() {
        let enum_item: syn::ItemEnum = syn::parse_str(
            r#"
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            enum Foo { A, B }
        "#,
        )
        .unwrap();
        let result = extract_rename_all(&enum_item.attrs);
        assert_eq!(result.as_deref(), Some("camelCase"));
    }

    // Tests for extract_field_rename function
    #[rstest]
    #[case(r#"#[serde(rename = "custom_name")] field: i32"#, Some("custom_name"))]
    #[case(r#"#[serde(rename = "userId")] field: i32"#, Some("userId"))]
    #[case(r#"#[serde(rename = "ID")] field: i32"#, Some("ID"))]
    #[case(r"#[serde(default)] field: i32", None)]
    #[case(r"#[serde(skip)] field: i32", None)]
    #[case(r"field: i32", None)]
    // rename_all should NOT be extracted as rename
    #[case(r#"#[serde(rename_all = "camelCase")] field: i32"#, None)]
    // Multiple attributes
    #[case(r#"#[serde(rename = "custom", default)] field: i32"#, Some("custom"))]
    #[case(
        r#"#[serde(default, rename = "my_field")] field: i32"#,
        Some("my_field")
    )]
    fn test_extract_field_rename(#[case] field_src: &str, #[case] expected: Option<&str>) {
        // Parse field from struct context
        let struct_src = format!("struct Foo {{ {field_src} }}");
        let item: syn::ItemStruct = syn::parse_str(&struct_src).unwrap();
        let syn::Fields::Named(fields) = &item.fields else {
            unreachable!("test input must contain named fields");
        };
        let field = fields.named.first().unwrap();
        let result = extract_field_rename(&field.attrs);
        assert_eq!(result.as_deref(), expected, "Failed for: {field_src}");
    }

    // Tests for extract_skip function
    #[rstest]
    #[case(r"#[serde(skip)] field: i32", true)]
    #[case(
        r#"#[serde(skip, skip_serializing_if = "Option::is_none")] field: Option<String>"#,
        true
    )]
    #[case(r"#[serde(skip_serializing, skip_deserializing)] field: String", true)]
    #[case(r"#[serde(default)] field: i32", false)]
    #[case(r#"#[serde(rename = "x")] field: i32"#, false)]
    #[case(r"field: i32", false)]
    // skip_serializing_if should NOT be treated as skip
    #[case(
        r#"#[serde(skip_serializing_if = "Option::is_none")] field: i32"#,
        false
    )]
    // skip_deserializing should NOT be treated as skip
    #[case(r"#[serde(skip_deserializing)] field: i32", false)]
    // Combined attributes
    #[case(r"#[serde(skip, default)] field: i32", true)]
    #[case(r"#[serde(default, skip)] field: i32", true)]
    fn test_extract_skip(#[case] field_src: &str, #[case] expected: bool) {
        let struct_src = format!("struct Foo {{ {field_src} }}");
        let item: syn::ItemStruct = syn::parse_str(&struct_src).unwrap();
        let syn::Fields::Named(fields) = &item.fields else {
            unreachable!("test input must contain named fields");
        };
        let field = fields.named.first().unwrap();
        let result = extract_skip(&field.attrs);
        assert_eq!(result, expected, "Failed for: {field_src}");
    }

    #[test]
    fn extract_skip_fallback_handles_qualified_key_after_parse_error() {
        use proc_macro2::{Span, TokenStream};

        let tokens: TokenStream = "@broken, module::skip".parse().expect("tokens");
        let attr = syn::Attribute {
            pound_token: syn::token::Pound::default(),
            style: syn::AttrStyle::Outer,
            bracket_token: syn::token::Bracket::default(),
            meta: syn::Meta::List(syn::MetaList {
                path: syn::Path::from(syn::Ident::new("serde", Span::call_site())),
                delimiter: syn::MacroDelimiter::Paren(syn::token::Paren::default()),
                tokens,
            }),
        };
        assert!(extract_skip(&[attr]));
    }

    // Tests for extract_flatten function
    #[rstest]
    #[case(r"#[serde(flatten)] field: i32", true)]
    #[case(r"#[serde(default)] field: i32", false)]
    #[case(r#"#[serde(rename = "x")] field: i32"#, false)]
    #[case(r"field: i32", false)]
    // Combined attributes
    #[case(r"#[serde(flatten, default)] field: i32", true)]
    #[case(r"#[serde(default, flatten)] field: i32", true)]
    fn test_extract_flatten(#[case] field_src: &str, #[case] expected: bool) {
        let struct_src = format!("struct Foo {{ {field_src} }}");
        let item: syn::ItemStruct = syn::parse_str(&struct_src).unwrap();
        let syn::Fields::Named(fields) = &item.fields else {
            unreachable!("test input must contain named fields");
        };
        let field = fields.named.first().unwrap();
        let result = extract_flatten(&field.attrs);
        assert_eq!(result, expected, "Failed for: {field_src}");
    }

    // Tests for extract_default function
    #[rstest]
    // Simple default (no function)
    #[case(r"#[serde(default)] field: i32", Some(None))]
    // Default with function name
    #[case(
        r#"#[serde(default = "default_value")] field: i32"#,
        Some(Some("default_value"))
    )]
    #[case(
        r#"#[serde(default = "Default::default")] field: i32"#,
        Some(Some("Default::default"))
    )]
    // No default
    #[case(r"#[serde(skip)] field: i32", None)]
    #[case(r#"#[serde(rename = "x")] field: i32"#, None)]
    #[case(r"field: i32", None)]
    // Combined attributes
    #[case(
        r#"#[serde(default, skip_serializing_if = "Option::is_none")] field: i32"#,
        Some(None)
    )]
    #[case(
        r#"#[serde(skip_serializing_if = "Option::is_none", default = "my_default")] field: i32"#,
        Some(Some("my_default"))
    )]
    fn test_extract_default(
        #[case] field_src: &str,
        #[case]
        #[allow(clippy::option_option)]
        expected: Option<Option<&str>>,
    ) {
        let struct_src = format!("struct Foo {{ {field_src} }}");
        let item: syn::ItemStruct = syn::parse_str(&struct_src).unwrap();
        let syn::Fields::Named(fields) = &item.fields else {
            unreachable!("test input must contain named fields");
        };
        let field = fields.named.first().unwrap();
        let result = extract_default(&field.attrs);
        let expected_owned = expected.map(|o| o.map(std::string::ToString::to_string));
        assert_eq!(result, expected_owned, "Failed for: {field_src}");
    }

    #[test]
    fn rename_all_fallback_recovers_after_unconsumed_value() {
        let attrs: Vec<syn::Attribute> = syn::parse_quote! {
            #[serde(@broken, rename_all = "camelCase")]
        };

        assert_eq!(extract_rename_all(&attrs).as_deref(), Some("camelCase"));
    }

    /// `rename(serialize = .., deserialize = ..)` names each direction
    /// separately; a side the list does not name keeps the default, and the
    /// raw-token fallback never reads a side list for both directions.
    #[rstest]
    #[case::plain(r#"#[serde(rename = "both")]"#, Some("both"), Some("both"))]
    #[case::both_sides(
        r#"#[serde(rename(serialize = "out", deserialize = "in"))]"#,
        Some("out"),
        Some("in")
    )]
    #[case::deserialize_only(r#"#[serde(rename(deserialize = "in"))]"#, None, Some("in"))]
    #[case::serialize_only(r#"#[serde(rename(serialize = "out"), default)]"#, Some("out"), None)]
    #[case::broken_list_never_mixes(r#"#[serde(@broken, rename(serialize = "out"))]"#, None, None)]
    #[case::non_literal_side(r"#[serde(rename(serialize = 1))]", None, None)]
    fn sided_field_rename(
        #[case] attr_src: &str,
        #[case] serialize: Option<&str>,
        #[case] deserialize: Option<&str>,
    ) {
        let item: syn::ItemStruct = syn::parse_str(&format!("{attr_src} struct Foo;")).unwrap();
        assert_eq!(
            extract_field_rename_for(&item.attrs, SerdeSide::Serialize).as_deref(),
            serialize
        );
        assert_eq!(
            extract_field_rename_for(&item.attrs, SerdeSide::Deserialize).as_deref(),
            deserialize
        );
    }

    #[test]
    fn sided_rename_all() {
        let attrs: Vec<syn::Attribute> = syn::parse_quote! {
            #[serde(rename_all(serialize = "camelCase", deserialize = "kebab-case"))]
        };
        assert_eq!(extract_rename_all(&attrs).as_deref(), Some("camelCase"));
        assert_eq!(
            extract_rename_all_for(&attrs, SerdeSide::Deserialize).as_deref(),
            Some("kebab-case")
        );
    }

    #[test]
    fn multipart_rename_all_is_returned() {
        let attrs: Vec<syn::Attribute> = syn::parse_quote! {
            #[try_from_multipart(rename_all = "snake_case", @broken)]
        };

        assert_eq!(extract_rename_all(&attrs).as_deref(), Some("snake_case"));
    }

    /// Keys before the wanted one (`strict`, `x = 1`) never abort the walk.
    #[rstest]
    #[case::multipart_after_key(
        r#"#[try_from_multipart(strict, rename_all = "camelCase")]"#,
        Some("camelCase")
    )]
    #[case::multipart_after_value(
        r#"#[try_from_multipart(limit = "1MiB", rename_all = "camelCase")]"#,
        Some("camelCase")
    )]
    #[case::multipart_non_string("#[try_from_multipart(rename_all = 1)]", None)]
    fn multipart_rename_all_after_any_key(#[case] src: &str, #[case] expected: Option<&str>) {
        let item: syn::ItemStruct = syn::parse_str(&format!("{src} struct S;")).unwrap();
        assert_eq!(extract_rename_all(&item.attrs).as_deref(), expected);
    }

    #[rstest]
    #[case::after_limit(r#"#[form_data(limit = "1MiB", field_name = "f")]"#, Some("f"))]
    #[case::alone(r#"#[form_data(field_name = "f")]"#, Some("f"))]
    #[case::none(r#"#[form_data(limit = "1MiB")]"#, None)]
    fn form_data_field_name_after_any_key(#[case] src: &str, #[case] expected: Option<&str>) {
        let item: syn::ItemStruct = syn::parse_str(&format!("struct S {{ {src} x: u8 }}")).unwrap();
        let field = item.fields.iter().next().unwrap();
        assert_eq!(
            extract_field_rename_for(&field.attrs, SerdeSide::Deserialize).as_deref(),
            expected
        );
    }

    #[rstest]
    #[case::none(r#"#[serde(rename = "a")]"#, &[])]
    #[case::one(r#"#[serde(alias = "a")]"#, &["a"])]
    #[case::many(r#"#[serde(alias = "a", default, alias = "b")] #[serde(alias = "c")]"#, &["a", "b", "c"])]
    #[case::non_string("#[serde(alias = 1)]", &[])]
    fn aliases(#[case] src: &str, #[case] expected: &[&str]) {
        let item: syn::ItemStruct = syn::parse_str(&format!("struct S {{ {src} x: u8 }}")).unwrap();
        let field = item.fields.iter().next().unwrap();
        assert_eq!(extract_aliases(&field.attrs), expected);
    }

    #[test]
    fn field_rename_fallback_recovers_after_unconsumed_value() {
        let attrs: Vec<syn::Attribute> = syn::parse_quote! {
            #[serde(@broken, rename = "userId")]
        };

        assert_eq!(extract_field_rename(&attrs).as_deref(), Some("userId"));
    }

    /// Without a serde rename, a owner that does not derive `Serialize`
    /// documents the form field name on both sides (see
    /// `extract_field_rename_owned`). A `Serialize` owner writes the Rust name
    /// instead, while the read side keeps the form field name.
    #[test]
    fn form_data_field_name_is_returned() {
        let attrs: Vec<syn::Attribute> = syn::parse_quote! {
            #[form_data(field_name = "upload", @broken)]
        };

        assert_eq!(extract_field_rename(&attrs).as_deref(), Some("upload"));
        assert_eq!(
            extract_field_rename_owned(&attrs, SerdeSide::Serialize, false).as_deref(),
            Some("upload")
        );
        assert_eq!(
            extract_field_rename_owned(&attrs, SerdeSide::Serialize, true),
            None
        );
        assert_eq!(
            extract_field_rename_owned(&attrs, SerdeSide::Deserialize, true).as_deref(),
            Some("upload")
        );
    }

    #[rstest]
    #[case::plain("#[derive(Debug, Serialize)] struct S;", true)]
    #[case::qualified("#[derive(serde::Serialize)] struct S;", true)]
    #[case::absolute("#[derive(::serde::Serialize)] struct S;", true)]
    #[case::raw("#[derive(Debug, r#Serialize,)] struct S;", true)]
    #[case::own_module("#[derive(Serialize::Other)] struct S;", false)]
    #[case::not_a_derive_list("#[derive] struct S;", false)]
    #[case::deserialize_only("#[derive(Deserialize)] struct S;", false)]
    #[case::serialize_repr("#[derive(Serialize_repr)] struct S;", false)]
    #[case::no_derive("struct S;", false)]
    #[case::cfg_attr_true("#[cfg_attr(all(), derive(serde::Serialize))] struct S;", true)]
    #[case::cfg_attr_false("#[cfg_attr(any(), derive(serde::Serialize))] struct S;", false)]
    #[case::cfg_attr_undecided("#[cfg_attr(unix, derive(serde::Serialize))] struct S;", true)]
    #[case::cfg_attr_other_derive(
        "#[cfg_attr(all(), derive(Debug, Deserialize))] struct S;",
        false
    )]
    #[case::cfg_attr_multiple_lists(
        "#[cfg_attr(all(), derive(Debug), derive(Serialize),)] struct S;",
        true
    )]
    #[case::cfg_attr_not_a_list("#[cfg_attr(all(), allow(dead_code))] struct S;", false)]
    #[case::cfg_attr_malformed("#[cfg_attr(all())] struct S;", false)]
    fn derives_serialize_reads_derive_lists(#[case] source: &str, #[case] expected: bool) {
        let item: syn::ItemStruct = syn::parse_str(source).unwrap();
        assert_eq!(derives_serialize(&item.attrs), expected);
    }

    #[test]
    fn skip_fallback_ignores_non_list_then_recovers_from_parse_error() {
        let attrs: Vec<syn::Attribute> = syn::parse_quote! {
            #[serde]
            #[serde(@broken, skip)]
        };

        assert!(extract_skip(&attrs));
    }

    #[test]
    fn flatten_fallback_recovers_after_unconsumed_value() {
        let attrs: Vec<syn::Attribute> = syn::parse_quote! {
            #[serde(@broken, flatten)]
        };

        assert!(extract_flatten(&attrs));
    }

    #[test]
    fn qualified_default_is_detected() {
        let attrs: Vec<syn::Attribute> = syn::parse_quote! {
            #[serde(module::default)]
        };
        assert_eq!(extract_default(&attrs), Some(None));
    }

    #[rstest]
    #[case(r"#[try_from_multipart(rename_all = 42)] struct Foo;")]
    #[case(r"#[try_from_multipart(strict)] struct Foo;")]
    fn multipart_rename_all_invalid_or_missing(#[case] source: &str) {
        let item: syn::ItemStruct = syn::parse_str(source).unwrap();
        assert_eq!(extract_rename_all(&item.attrs), None);
    }

    #[rstest]
    #[case(r#"#[form_data(limit = "10MiB")] field: i32"#)]
    #[case(r"#[form_data(field_name = 42)] field: i32")]
    fn form_data_field_name_invalid_or_missing(#[case] field_source: &str) {
        let item: syn::ItemStruct =
            syn::parse_str(&format!("struct Foo {{ {field_source} }}")).unwrap();
        let syn::Fields::Named(fields) = &item.fields else {
            unreachable!("test input must contain named fields");
        };
        assert_eq!(extract_field_rename(&fields.named[0].attrs), None);
    }

    #[rstest]
    #[case::none("#[doc = \"x\"]", SerdeSkipFlags::default())]
    #[case::skip("#[serde(skip)]", SerdeSkipFlags { skip: true, ..SerdeSkipFlags::default() })]
    #[case::skip_serializing_if(
        "#[serde(skip_serializing_if = \"Vec::is_empty\", default)]",
        SerdeSkipFlags { skip_serializing_if: true, ..SerdeSkipFlags::default() }
    )]
    #[case::skip_ser_only(
        "#[serde(rename(serialize = \"a\"), skip_serializing)]",
        SerdeSkipFlags { skip_serializing: true, ..SerdeSkipFlags::default() }
    )]
    #[case::both_directions(
        "#[serde(skip_serializing)] #[serde(skip_deserializing)]",
        SerdeSkipFlags {
            skip_serializing: true,
            skip_deserializing: true,
            ..SerdeSkipFlags::default()
        }
    )]
    #[case::other("#[serde(other)]", SerdeSkipFlags { other: true, ..SerdeSkipFlags::default() })]
    fn serde_skip_flags_cases(#[case] attrs_src: &str, #[case] expected: SerdeSkipFlags) {
        let item: syn::ItemStruct =
            syn::parse_str(&format!("struct Foo {{ {attrs_src} field: i32 }}")).unwrap();
        let syn::Fields::Named(fields) = &item.fields else {
            unreachable!("named fields");
        };
        assert_eq!(extract_serde_skip_flags(&fields.named[0].attrs), expected);
    }

    #[test]
    fn serde_skip_flags_helpers() {
        let only_ser = SerdeSkipFlags {
            skip_serializing: true,
            ..SerdeSkipFlags::default()
        };
        assert!(!only_ser.fully_skipped());
        let both = SerdeSkipFlags {
            skip_deserializing: true,
            ..only_ser
        };
        assert!(both.fully_skipped());
        assert!(!SerdeSkipFlags::default().fully_skipped());
    }

    #[test]
    fn serde_skip_flags_fallback_after_parse_error() {
        // `skip_serializing_if` followed by an unparsable payload aborts the
        // structured walk; the raw-token fallback still finds the keyword.
        let attr: syn::Attribute = syn::parse_quote!(#[serde(skip_serializing_if = , other)]);
        let flags = extract_serde_skip_flags(&[attr]);
        assert!(flags.skip_serializing_if);
        assert!(flags.other);
    }
}
