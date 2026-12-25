//! Every `#[serde(..)]` key of one container, field or variant, read in ONE
//! walk over its lists.
//!
//! Each single-key extractor (`extract_flatten`, `extract_default`, ...) parses
//! the whole list again for its one key. The conversion asks for most keys of
//! every field in both views, so it reads them together ([`SerdeKeys::of`]).
//!
//! The single-key extractors stay the definition of what a list means: the walk
//! here answers only for lists of plain `key`, `key = value` and `key(..)`
//! entries whose values are of the kind serde takes. Any other list (one that
//! does not parse, a path or raw key, a value of another kind, a rename set
//! twice) is read by the extractors, key by key ([`SerdeKeys::by_key`]).

use super::{
    FieldCodec, SerdeSide, SerdeSkipFlags,
    codec::{
        extract_container_conversion, extract_field_codec, names_option_is_none,
        skips_none_on_output,
    },
    common::extract_transparent,
    enum_repr::{SerdeEnumRepr, enum_repr, extract_content, extract_tag, extract_untagged},
    extract::{
        extract_aliases, extract_default, extract_deny_unknown_fields, extract_flatten,
        extract_form_data_field_name, extract_serde_skip_flags, extract_sided_key,
        multipart_rename_all, skip_payload,
    },
};
use crate::tree_walk::nested_meta;
use syn::meta::ParseNestedMeta;

/// A key whose value may differ per direction (`rename`, `rename_all`,
/// `rename_all_fields`).
#[derive(Default)]
pub enum Sided {
    /// The key is absent.
    #[default]
    None,
    /// `key = "x"`.
    Both(String),
    /// `key(serialize = "a", deserialize = "b")`: a side the list does not
    /// name has no value.
    Each {
        serialize: Option<String>,
        deserialize: Option<String>,
    },
}

impl Sided {
    /// The key's value for `side`.
    pub fn get(&self, side: SerdeSide) -> Option<&str> {
        match (self, side) {
            (Self::None, _) => None,
            (Self::Both(value), _) => Some(value),
            (Self::Each { serialize, .. }, SerdeSide::Serialize) => serialize.as_deref(),
            (Self::Each { deserialize, .. }, SerdeSide::Deserialize) => deserialize.as_deref(),
        }
    }

    /// The two directions have different values.
    pub fn differs(&self) -> bool {
        self.get(SerdeSide::Serialize) != self.get(SerdeSide::Deserialize)
    }

    fn read(&mut self, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
        if !matches!(self, Self::None) {
            return Err(meta.error("set twice"));
        }
        if meta.input.peek(syn::Token![=]) {
            *self = Self::Both(meta.value()?.parse::<syn::LitStr>()?.value());
        } else if meta.input.peek(syn::token::Paren) {
            let (mut serialize, mut deserialize) = (None, None);
            meta.parse_nested_meta(|inner| {
                let value = inner.value()?.parse::<syn::LitStr>()?;
                if inner.path.is_ident(SerdeSide::Serialize.key()) {
                    serialize = Some(value.value());
                } else if inner.path.is_ident(SerdeSide::Deserialize.key()) {
                    deserialize = Some(value.value());
                }
                Ok(())
            })?;
            *self = Self::Each {
                serialize,
                deserialize,
            };
        }
        Ok(())
    }

    fn by_key(attrs: &[syn::Attribute], key: &str) -> Self {
        Self::Each {
            serialize: extract_sided_key(attrs, key, SerdeSide::Serialize),
            deserialize: extract_sided_key(attrs, key, SerdeSide::Deserialize),
        }
    }
}

/// See the module docs. Each field holds what its extractor (named in
/// [`Self::by_key`]) returns.
#[allow(clippy::struct_excessive_bools)]
#[derive(Default)]
pub struct SerdeKeys {
    pub skip: SerdeSkipFlags,
    pub flatten: bool,
    pub untagged: bool,
    pub transparent: bool,
    pub deny_unknown_fields: bool,
    pub skips_none: bool,
    pub codec: FieldCodec,
    #[allow(clippy::option_option)]
    pub default: Option<Option<String>>,
    pub aliases: Vec<String>,
    pub rename: Sided,
    rename_all: Sided,
    pub rename_all_fields: Sided,
    pub tag: Option<String>,
    content: Option<String>,
    into: Option<Box<syn::Type>>,
    from: Option<Box<syn::Type>>,
    /// `#[form_data(field_name = "..")]` (see [`Self::field_rename`]).
    form_field_name: Option<String>,
    /// `#[try_from_multipart(rename_all = "..")]` (see [`Self::rename_all`]).
    multipart_rename_all: Option<String>,
}

impl SerdeKeys {
    /// The keys of `attrs`.
    pub fn of(attrs: &[syn::Attribute]) -> Self {
        let mut keys = Self::default();
        let (mut plain, mut multipart) = (true, false);
        for attr in attrs {
            let path = attr.path();
            if path.is_ident("serde") {
                #[cfg(test)]
                super::extract::LIST_WALKS.set(super::extract::LIST_WALKS.get() + 1);
                plain &= nested_meta(attr, &mut |meta| keys.read(&meta)).is_ok();
            } else {
                multipart |= path.is_ident("form_data") || path.is_ident("try_from_multipart");
            }
        }
        if !plain {
            keys = Self::by_key(attrs);
        }
        if multipart {
            keys.form_field_name = extract_form_data_field_name(attrs);
            keys.multipart_rename_all = multipart_rename_all(attrs);
        }
        keys
    }

    /// Record the entry `meta`; an error leaves the lists to [`Self::by_key`].
    fn read(&mut self, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
        let Some(key) = meta.path.get_ident().map(ToString::to_string) else {
            return Err(meta.error("path key"));
        };
        match key.as_str() {
            "skip" => self.skip.skip = true,
            "skip_serializing" => self.skip.skip_serializing = true,
            "skip_deserializing" => self.skip.skip_deserializing = true,
            "other" => self.skip.other = true,
            "flatten" => self.flatten = true,
            "untagged" => self.untagged = true,
            "transparent" => self.transparent = true,
            "deny_unknown_fields" => self.deny_unknown_fields = true,
            "with" => {
                self.codec.serialize = true;
                self.codec.deserialize = true;
            }
            "serialize_with" => self.codec.serialize = true,
            "deserialize_with" => self.codec.deserialize = true,
            "skip_serializing_if" => {
                self.skip.skip_serializing_if = true;
                let predicate = meta.value()?.parse::<syn::LitStr>()?;
                self.skips_none |= names_option_is_none(&predicate)?;
                return Ok(());
            }
            "alias" => {
                let alias = meta.value()?.parse::<syn::LitStr>()?;
                self.aliases.push(alias.value());
                return Ok(());
            }
            "default" => {
                let function = if meta.input.peek(syn::Token![=]) {
                    Some(meta.value()?.parse::<syn::LitStr>()?.value())
                } else {
                    None
                };
                self.default.get_or_insert(function);
            }
            "rename" => return self.rename.read(meta),
            "rename_all" => return self.rename_all.read(meta),
            "rename_all_fields" => return self.rename_all_fields.read(meta),
            "tag" => return first_string(&mut self.tag, meta),
            "content" => return first_string(&mut self.content, meta),
            "into" => return first_type(&mut self.into, meta),
            "from" | "try_from" => return first_type(&mut self.from, meta),
            raw if raw.starts_with("r#") => return Err(meta.error("raw key")),
            _ => {}
        }
        skip_payload(meta)
    }

    /// The keys of `attrs`, each through its own extractor.
    fn by_key(attrs: &[syn::Attribute]) -> Self {
        Self {
            skip: extract_serde_skip_flags(attrs),
            flatten: extract_flatten(attrs),
            untagged: extract_untagged(attrs),
            transparent: extract_transparent(attrs),
            deny_unknown_fields: extract_deny_unknown_fields(attrs),
            skips_none: skips_none_on_output(attrs),
            codec: extract_field_codec(attrs),
            default: extract_default(attrs),
            aliases: extract_aliases(attrs),
            rename: Sided::by_key(attrs, "rename"),
            rename_all: Sided::by_key(attrs, "rename_all"),
            rename_all_fields: Sided::by_key(attrs, "rename_all_fields"),
            tag: extract_tag(attrs),
            content: extract_content(attrs),
            into: extract_container_conversion(attrs, SerdeSide::Serialize).map(Box::new),
            from: extract_container_conversion(attrs, SerdeSide::Deserialize).map(Box::new),
            form_field_name: None,
            multipart_rename_all: None,
        }
    }
}

impl SerdeKeys {
    /// The name `rename` gives a field on `side`; see
    /// [`extract_field_rename_owned`](super::extract_field_rename_owned) for
    /// `owner_serializes` and the place of the form field name.
    pub fn field_rename(&self, side: SerdeSide, owner_serializes: bool) -> Option<&str> {
        let form = self.form_field_name.as_deref();
        let serde = self.rename.get(side);
        match side {
            SerdeSide::Deserialize => form.or(serde),
            SerdeSide::Serialize if owner_serializes => serde,
            SerdeSide::Serialize => serde.or(form),
        }
    }

    /// The container's `rename_all` rule for `side`, a `try_from_multipart` one
    /// included (see [`extract_rename_all_for`](super::extract_rename_all_for)).
    pub fn rename_all(&self, side: SerdeSide) -> Option<&str> {
        self.serde_rename_all(side)
            .or(self.multipart_rename_all.as_deref())
    }

    /// serde's own container `rename_all` rule for `side`.
    pub fn serde_rename_all(&self, side: SerdeSide) -> Option<&str> {
        self.rename_all.get(side)
    }

    /// The representation of an enum with these container keys.
    pub fn enum_repr(&self) -> SerdeEnumRepr {
        enum_repr(self.tag.clone(), self.content.clone(), self.untagged)
    }

    /// The type a container with these keys is converted through on `side`
    /// (see [`extract_container_conversion`]).
    pub fn conversion(&self, side: SerdeSide) -> Option<&syn::Type> {
        match side {
            SerdeSide::Serialize => self.into.as_deref(),
            SerdeSide::Deserialize => self.from.as_deref(),
        }
    }
}

/// `= "x"`, kept when it is the key's first value.
fn first_string(slot: &mut Option<String>, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
    let value = meta.value()?.parse::<syn::LitStr>()?;
    slot.get_or_insert_with(|| value.value());
    Ok(())
}

/// `= "T"`, kept when it is the key's first type.
fn first_type(slot: &mut Option<Box<syn::Type>>, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
    let ty = meta.value()?.parse::<syn::LitStr>()?.parse::<syn::Type>()?;
    slot.get_or_insert_with(|| Box::new(ty));
    Ok(())
}

#[cfg(test)]
mod tests {
    use quote::ToTokens;
    use rstest::rstest;

    use super::*;
    use crate::parser::{
        schema::serde_attrs::{
            extract::{LIST_WALKS, extract_field_rename_owned, extract_serde_rename_all},
            extract_rename_all_for,
        },
        test_support::literals_in_groups,
    };

    const SIDES: [SerdeSide; 2] = [SerdeSide::Serialize, SerdeSide::Deserialize];

    /// Entries of a `#[serde(..)]` list: every key read here in every form serde
    /// takes, keys it leaves alone, and entries only the extractors define (a
    /// value of another kind, a path or raw key, a list that does not parse).
    const ENTRIES: &[&str] = &[
        "skip",
        "skip_serializing",
        "skip_deserializing",
        "skip_serializing_if = \"Option::is_none\"",
        "skip_serializing_if = \"std::option::Option::<u8>::is_none\"",
        "skip_serializing_if = \"Vec::is_empty\"",
        "skip_serializing_if = \"is_none\"",
        "other",
        "flatten",
        "untagged",
        "transparent",
        "deny_unknown_fields",
        "with = \"codec\"",
        "serialize_with = \"codec::f\"",
        "deserialize_with = \"codec::f\"",
        "default",
        "default = \"make::it\"",
        "alias = \"other_name\"",
        "alias = \"flatten\"",
        "rename = \"both\"",
        "rename(serialize = \"out\")",
        "rename(deserialize = \"in\")",
        "rename(serialize = \"out\", deserialize = \"in\")",
        "rename_all = \"camelCase\"",
        "rename_all(serialize = \"lowercase\", deserialize = \"UPPERCASE\")",
        "rename_all_fields = \"camelCase\"",
        "rename_all_fields(deserialize = \"UPPERCASE\")",
        "tag = \"kind\"",
        "content = \"data\"",
        "into = \"Wire\"",
        "from = \"Vec<u8>\"",
        "try_from = \"Wire\"",
        "bound = \"T: Tag\"",
        "bound(serialize = \"T: Tag\")",
        "crate = \"krate\"",
        "borrow",
        "expecting = \"a default\"",
        "default = 3",
        "default = make",
        "default(\"x\")",
        "rename",
        "rename = 3",
        "rename(serialize)",
        "rename(serialize = 3, deserialize = \"in\")",
        "alias",
        "tag",
        "tag = 3",
        "content = kind",
        "into = \"not a type\"",
        "from",
        "skip_serializing_if",
        "skip_serializing_if = \"not a is_none path\"",
        "with",
        "serde::flatten",
        "serde::rename = \"path\"",
        "r#default",
        "r#rename = \"raw\"",
        "skip flatten",
        "flatten =",
    ];

    fn attrs(src: &str) -> Vec<syn::Attribute> {
        syn::parse_str::<syn::ItemStruct>(&format!("{src} struct S;"))
            .unwrap()
            .attrs
    }

    /// Every value read off `src` is the one its own extractor returns, also when
    /// the values in it are fragments of a macro.
    fn agrees_with_the_extractors(src: &str) {
        let attrs = attrs(src);
        let mut fragments = attrs.clone();
        for attr in &mut fragments {
            if let syn::Meta::List(list) = &mut attr.meta {
                list.tokens = literals_in_groups(list.tokens.clone(), true);
            }
        }
        agree(src, &SerdeKeys::of(&attrs), &attrs);
        agree(src, &SerdeKeys::of(&attrs), &fragments);
        agree(src, &SerdeKeys::of(&fragments), &fragments);
    }

    fn agree(src: &str, keys: &SerdeKeys, attrs: &[syn::Attribute]) {
        assert_eq!(keys.skip, extract_serde_skip_flags(attrs), "{src}");
        assert_eq!(keys.flatten, extract_flatten(attrs), "{src}");
        assert_eq!(keys.untagged, extract_untagged(attrs), "{src}");
        assert_eq!(keys.transparent, extract_transparent(attrs), "{src}");
        assert_eq!(
            keys.deny_unknown_fields,
            extract_deny_unknown_fields(attrs),
            "{src}"
        );
        assert_eq!(keys.skips_none, skips_none_on_output(attrs), "{src}");
        assert_eq!(keys.codec, extract_field_codec(attrs), "{src}");
        assert_eq!(keys.default, extract_default(attrs), "{src}");
        assert_eq!(keys.aliases, extract_aliases(attrs), "{src}");
        assert_eq!(keys.tag, extract_tag(attrs), "{src}");
        assert_eq!(
            keys.enum_repr(),
            enum_repr(
                extract_tag(attrs),
                extract_content(attrs),
                extract_untagged(attrs)
            ),
            "{src}"
        );
        for side in SIDES {
            for owner_serializes in [false, true] {
                assert_eq!(
                    keys.field_rename(side, owner_serializes),
                    extract_field_rename_owned(attrs, side, owner_serializes).as_deref(),
                    "{src} {side:?} {owner_serializes}"
                );
            }
            assert_eq!(
                keys.rename_all(side),
                extract_rename_all_for(attrs, side).as_deref(),
                "{src} {side:?}"
            );
            assert_eq!(
                keys.rename_all_fields.get(side),
                extract_sided_key(attrs, "rename_all_fields", side).as_deref(),
                "{src} {side:?}"
            );
            assert_eq!(
                keys.conversion(side)
                    .map(|ty| ty.to_token_stream().to_string()),
                extract_container_conversion(attrs, side)
                    .map(|ty| ty.to_token_stream().to_string()),
                "{src} {side:?}"
            );
        }
        assert_eq!(
            keys.serde_rename_all(SerdeSide::Serialize),
            extract_serde_rename_all(attrs).as_deref(),
            "{src}"
        );
    }

    /// Every pair of entries, in one list and in two, with and without a form
    /// field name.
    #[test]
    fn one_walk_reads_what_every_extractor_reads() {
        agrees_with_the_extractors("");
        agrees_with_the_extractors("#[serde] #[doc = \"skip\"]");
        for first in ENTRIES {
            agrees_with_the_extractors(&format!("#[serde({first})]"));
            for second in ENTRIES {
                agrees_with_the_extractors(&format!("#[serde({first}, {second})]"));
                agrees_with_the_extractors(&format!(
                    "#[serde({first})] #[form_data(field_name = \"part\")] \
                     #[try_from_multipart(rename_all = \"kebab-case\")] #[serde({second})]"
                ));
            }
        }
    }

    /// The lists real types carry are parsed once, whatever is asked; one the
    /// walk cannot answer costs the extractors' walks on top.
    #[rstest]
    #[case::none("#[doc = \"x\"] #[schema(minimum = 1)]", 0)]
    #[case::one_list(
        "#[serde(rename = \"a\", default, skip_serializing_if = \"Vec::is_empty\")]",
        1
    )]
    #[case::two_lists("#[serde(rename(serialize = \"a\"))] #[serde(alias = \"b\")]", 2)]
    fn a_plain_list_is_parsed_once(#[case] src: &str, #[case] walks: usize) {
        let attrs = attrs(src);
        let before = LIST_WALKS.get();
        let _keys = SerdeKeys::of(&attrs);
        assert_eq!(LIST_WALKS.get() - before, walks);
    }

    #[test]
    fn sides_are_told_apart() {
        let differs = |src: &str| SerdeKeys::of(&attrs(src)).rename.differs();
        assert!(!differs("#[serde(rename = \"a\")]"));
        assert!(!differs(
            "#[serde(rename(serialize = \"a\", deserialize = \"a\"))]"
        ));
        assert!(differs("#[serde(rename(deserialize = \"a\"))]"));
    }
}
