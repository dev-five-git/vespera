//! What the checks of a derive input read off its attributes, once for every later step.
//!
//! Each `#[serde(..)]` question of the derive (is there a default, a codec, a skip?) parses
//! every list of the attributes it is asked about, for every field, and nearly always the
//! answer is no. [`SerdeKeys`] reads the top-level tokens of the lists once and says which
//! questions can have an answer at all; the others are not asked.

use proc_macro2::{TokenStream, TokenTree};
use syn::ext::IdentExt;

use crate::parser::schema::schema_attrs::{SchemaConstraints, try_extract_schema_constraints};
use crate::parser::schema::wire_override::container_override_type;
use crate::parser::schema::{SerdeSide, extract_field_codec, extract_skip};

/// The serde keys an attribute list may name, as a set of the constants below.
///
/// An absent key is not in the lists; a present one may still be none of theirs (a list with
/// a group in it counts as naming every key: the raw-token fallbacks of the extractors look
/// inside groups when a list does not parse). So `has` decides whether to ask an extractor,
/// never what it would answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SerdeKeys(u8);

/// The [`SerdeKeys`] of `attrs`, and whether one of the lists allows the item it stands on to
/// name what is deprecated (`#[allow(deprecated)]`, `#[expect(deprecated)]`).
fn read_lists(attrs: &[syn::Attribute]) -> (SerdeKeys, bool) {
    let mut keys = SerdeKeys::default();
    let mut allows_deprecated = false;
    for attr in attrs {
        if let syn::Meta::List(list) = &attr.meta
            && let Some(name) = list.path.get_ident()
        {
            // As one string: every comparison of an identifier makes it anew.
            match name.to_string().as_str() {
                "serde" => keys = keys.union(SerdeKeys::in_list(list.tokens.clone())),
                "form_data" | "try_from_multipart" => keys = keys.union(SerdeKeys::RENAME),
                "allow" | "expect" => {
                    allows_deprecated |= list.tokens.clone().into_iter().any(
                        |tree| matches!(&tree, TokenTree::Ident(lint) if lint == "deprecated"),
                    );
                }
                _ => {}
            }
        }
    }
    (keys, allows_deprecated)
}

impl SerdeKeys {
    /// `default`.
    pub const DEFAULT: Self = Self(1);
    /// `skip`, `skip_serializing`, `skip_deserializing`.
    pub const SKIP: Self = Self(1 << 1);
    /// `with`, `serialize_with`, `deserialize_with`.
    pub const CODEC: Self = Self(1 << 2);
    /// `into`, `from`, `try_from`.
    pub const CONVERSION: Self = Self(1 << 3);
    /// `tag`.
    pub const TAG: Self = Self(1 << 4);
    /// `rename` and `rename_all`, also as the names `#[form_data(..)]` and
    /// `#[try_from_multipart(..)]` give (any such list).
    pub const RENAME: Self = Self(1 << 5);
    /// `flatten`.
    pub const FLATTEN: Self = Self(1 << 6);
    /// `transparent`.
    pub const TRANSPARENT: Self = Self(1 << 7);

    /// The keys the `#[serde(..)]` lists of `attrs` may name.
    pub fn of(attrs: &[syn::Attribute]) -> Self {
        read_lists(attrs).0
    }

    fn in_list(tokens: TokenStream) -> Self {
        tokens.into_iter().fold(Self::default(), |keys, tree| {
            keys.union(match tree {
                TokenTree::Ident(ident) => match ident.unraw().to_string().as_str() {
                    "default" => Self::DEFAULT,
                    "skip" | "skip_serializing" | "skip_deserializing" => Self::SKIP,
                    "with" | "serialize_with" | "deserialize_with" => Self::CODEC,
                    "into" | "from" | "try_from" => Self::CONVERSION,
                    "tag" => Self::TAG,
                    "rename" | "rename_all" => Self::RENAME,
                    "flatten" => Self::FLATTEN,
                    "transparent" => Self::TRANSPARENT,
                    _ => Self::default(),
                },
                TokenTree::Group(_) => Self(u8::MAX),
                TokenTree::Punct(_) | TokenTree::Literal(_) => Self::default(),
            })
        })
    }

    /// The keys of both.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether the lists may name one of `keys`.
    pub const fn has(self, keys: Self) -> bool {
        self.0 & keys.0 != 0
    }
}

/// The `#[schema(..)]` constraints and serde keys of a derive input.
#[derive(Default)]
pub struct Checked {
    /// The constraints of each named struct field, in declaration order (none for any other
    /// input).
    pub fields: Vec<SchemaConstraints>,
    /// The serde keys of each named struct field, in the same order.
    pub keys: Vec<SerdeKeys>,
    /// The constraints of the container.
    pub container: SchemaConstraints,
    /// The serde keys of the container.
    pub container_keys: SerdeKeys,
    /// Whether some field, a tuple or variant field included, may have a serde codec.
    pub has_codec: bool,
    /// Whether what the derive writes names something deprecated the user may name there: the
    /// type itself, or the type of a field that allows it (`#[allow(deprecated)]` on the field
    /// or the container).
    pub names_deprecated: bool,
}

impl Checked {
    /// Reads every `#[schema(..)]` the schema parser reads, the container's, a tuple
    /// position's and a variant field's included: a malformed recognized key would otherwise
    /// silently drop every constraint of its attribute.
    pub fn read(input: &syn::DeriveInput) -> syn::Result<Self> {
        let mut checked = Self::default();
        let mut positional: Vec<&syn::Field> = Vec::new();
        match &input.data {
            syn::Data::Struct(data) => {
                if let syn::Fields::Named(named) = &data.fields {
                    checked.fields.reserve(named.named.len());
                    checked.keys.reserve(named.named.len());
                    for field in &named.named {
                        checked
                            .fields
                            .push(try_extract_schema_constraints(&field.attrs)?);
                        let (keys, allows_deprecated) = read_lists(&field.attrs);
                        checked.has_codec |= keys.has(SerdeKeys::CODEC);
                        checked.names_deprecated |= allows_deprecated;
                        checked.keys.push(keys);
                    }
                } else {
                    positional.extend(&data.fields);
                }
            }
            syn::Data::Enum(data) => {
                positional.extend(data.variants.iter().flat_map(|variant| &variant.fields));
            }
            syn::Data::Union(_) => {}
        }
        checked.container = try_extract_schema_constraints(&input.attrs)?;
        let (container_keys, allows_deprecated) = read_lists(&input.attrs);
        checked.container_keys = container_keys;
        checked.names_deprecated |= allows_deprecated
            || input
                .attrs
                .iter()
                .any(|attr| attr.path().is_ident("deprecated"));
        for field in positional {
            try_extract_schema_constraints(&field.attrs)?;
            checked.has_codec |= SerdeKeys::of(&field.attrs).has(SerdeKeys::CODEC);
        }
        Ok(checked)
    }

    /// The type the container `attrs` is documented as on `side` instead of its own fields
    /// (see `wire_override::container_override_type`).
    pub fn container_override(
        &self,
        attrs: &[syn::Attribute],
        side: SerdeSide,
    ) -> Option<syn::Type> {
        match &self.container.value_type {
            Some(value_type) => Some(value_type.0.clone()),
            None if self.container_keys.has(SerdeKeys::CONVERSION) => {
                container_override_type(attrs, side)
            }
            None => None,
        }
    }
}

/// The type a field is documented by: its `#[schema(value_type = ..)]`, else its own. `None`
/// when no type documents it: a `#[serde(skip)]`-ped field, `#[schema(any)]`, and a serde
/// codec on both sides (documented as any value).
pub fn documented_type<'f>(
    field: &'f syn::Field,
    constraints: &'f SchemaConstraints,
    keys: SerdeKeys,
) -> Option<&'f syn::Type> {
    if constraints.any_decides() || (keys.has(SerdeKeys::SKIP) && extract_skip(&field.attrs)) {
        return None;
    }
    if let Some(value_type) = &constraints.value_type {
        return Some(&value_type.0);
    }
    if keys.has(SerdeKeys::CODEC) {
        let codec = extract_field_codec(&field.attrs);
        if codec.serialize && codec.deserialize {
            return None;
        }
    }
    Some(&field.ty)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::parser::schema::{
        extract_default, extract_field_rename_for, extract_flatten, extract_rename_all_for,
        extract_serde_skip_flags, extract_transparent,
    };

    const NONE: SerdeKeys = SerdeKeys(0);
    const EVERY: SerdeKeys = SerdeKeys(u8::MAX);

    fn attrs(lists: &str) -> Vec<syn::Attribute> {
        syn::parse_str::<syn::DeriveInput>(&format!("{lists} enum E {{ A }}"))
            .unwrap()
            .attrs
    }

    #[rstest]
    #[case::no_attribute("", NONE)]
    #[case::other_attributes("#[doc = \"default\"] #[schema(default = 1)] #[garde(skip)]", NONE)]
    #[case::no_list("#[serde] #[serde = \"default\"]", NONE)]
    #[case::other_keys("#[serde(alias = \"default\", deny_unknown_fields)]", NONE)]
    #[case::skip_if("#[serde(skip_serializing_if = \"Option::is_none\")]", NONE)]
    #[case::default_key("#[serde(alias = \"a\", default)]", SerdeKeys::DEFAULT)]
    #[case::default_fn("#[serde(default = \"f\")]", SerdeKeys::DEFAULT)]
    #[case::raw_default("#[serde(r#default)]", SerdeKeys::DEFAULT)]
    #[case::qualified_default("#[serde(serde::default)]", SerdeKeys::DEFAULT)]
    #[case::skip("#[serde(skip)]", SerdeKeys::SKIP)]
    #[case::one_side("#[serde(skip_deserializing)]", SerdeKeys::SKIP)]
    #[case::with("#[serde(with = \"m\")]", SerdeKeys::CODEC)]
    #[case::one_codec("#[serde(serialize_with = \"f\")]", SerdeKeys::CODEC)]
    #[case::into("#[serde(into = \"T\")]", SerdeKeys::CONVERSION)]
    #[case::try_from("#[serde(try_from = \"T\")]", SerdeKeys::CONVERSION)]
    #[case::tag("#[serde(tag = \"t\", content = \"c\")]", SerdeKeys::TAG)]
    #[case::rename("#[serde(rename = \"default\")]", SerdeKeys::RENAME)]
    #[case::rename_all("#[serde(rename_all = \"camelCase\")]", SerdeKeys::RENAME)]
    #[case::form_name("#[form_data(field_name = \"a\")]", SerdeKeys::RENAME)]
    #[case::form_case("#[try_from_multipart(rename_all = \"camelCase\")]", SerdeKeys::RENAME)]
    #[case::flatten("#[serde(flatten)]", SerdeKeys::FLATTEN)]
    #[case::transparent("#[serde(transparent)]", SerdeKeys::TRANSPARENT)]
    #[case::lists_add_up(
        "#[serde(skip)] #[doc = \"x\"] #[serde(default)]",
        SerdeKeys::SKIP.union(SerdeKeys::DEFAULT)
    )]
    #[case::a_group_may_name_any("#[serde(rename(serialize = \"a\"))]", EVERY)]
    fn the_keys_of_the_lists(#[case] lists: &str, #[case] expected: SerdeKeys) {
        assert_eq!(SerdeKeys::of(&attrs(lists)), expected);
    }

    /// A key the set does not hold is one its extractor does not find, in a list that parses
    /// and in one only the extractors' raw-token fallbacks read.
    #[rstest]
    fn an_absent_key_is_never_found(
        #[values(
            "",
            "default",
            "default = \"f\"",
            "r#default",
            "a::default",
            "rename = \"default\"",
            "skip",
            "r#skip",
            "a::skip",
            "skip_serializing, skip_deserializing",
            "skip_serializing_if = \"skip\"",
            "with = \"m\"",
            "serialize_with = \"f\", deserialize_with = \"g\"",
            "into = \"T\"",
            "from = \"T\"",
            "try_from = \"T\"",
            "tag = \"t\"",
            "rename = \"r\"",
            "rename_all = \"camelCase\"",
            "flatten",
            "a::flatten",
            "transparent",
            "rename = \"flatten transparent\"",
            "rename(serialize = \"default\")",
            "rename(deserialize = \"flatten\")",
            "bound(deserialize = \"T: Default\")"
        )]
        key: &str,
        #[values("", "x = ,", "= =", "(skip)", "[default]", "1 2", "'a'")] broken: &str,
        #[values(false, true)] first: bool,
    ) {
        let list = if first {
            format!("#[serde({broken} {key})]")
        } else {
            format!("#[serde({key} {broken})]")
        };
        let attrs = attrs(&list);
        let keys = SerdeKeys::of(&attrs);
        let skips = extract_serde_skip_flags(&attrs);
        let codec = extract_field_codec(&attrs);
        let converted = [SerdeSide::Serialize, SerdeSide::Deserialize]
            .into_iter()
            .any(|side| container_override_type(&attrs, side).is_some());
        let found = [
            (SerdeKeys::DEFAULT, extract_default(&attrs).is_some()),
            (
                SerdeKeys::SKIP,
                skips.skip || skips.skip_serializing || skips.skip_deserializing,
            ),
            (SerdeKeys::CODEC, codec.serialize || codec.deserialize),
            (SerdeKeys::CONVERSION, converted),
            (
                SerdeKeys::RENAME,
                extract_field_rename_for(&attrs, SerdeSide::Deserialize).is_some()
                    || extract_rename_all_for(&attrs, SerdeSide::Deserialize).is_some(),
            ),
            (SerdeKeys::FLATTEN, extract_flatten(&attrs)),
            (SerdeKeys::TRANSPARENT, extract_transparent(&attrs)),
            // Only an internally tagged enum has a shape serde refuses.
            (
                SerdeKeys::TAG,
                syn::parse_str(&format!("{list} enum E {{ A(u8) }}"))
                    .is_ok_and(|item| crate::parser::validate_enum_for_schema(&item).is_err()),
            ),
        ];
        for (key, found) in found {
            assert!(keys.has(key) || !found, "{list}: {key:?}");
        }
    }

    #[rstest]
    #[case::own_type("a: u8", Some("u8"))]
    #[case::value_type("#[schema(value_type = Wire)] a: u8", Some("Wire"))]
    #[case::any("#[schema(any)] a: u8", None)]
    #[case::any_yields_to_a_value_type("#[schema(any, value_type = Wire)] a: u8", Some("Wire"))]
    #[case::skipped("#[serde(skip)] a: u8", None)]
    #[case::skipped_on_one_side("#[serde(skip_serializing)] a: u8", Some("u8"))]
    #[case::codec_on_both_sides("#[serde(with = \"m\")] a: u8", None)]
    #[case::codec_on_one_side("#[serde(serialize_with = \"f\")] a: u8", Some("u8"))]
    #[case::codec_with_a_value_type(
        "#[serde(with = \"m\")] #[schema(value_type = Wire)] a: u8",
        Some("Wire")
    )]
    fn the_type_a_field_is_documented_by(#[case] field: &str, #[case] expected: Option<&str>) {
        let input: syn::DeriveInput = syn::parse_str(&format!("struct S {{ {field} }}")).unwrap();
        let checked = Checked::read(&input).unwrap();
        let syn::Data::Struct(data) = &input.data else {
            unreachable!()
        };
        let field = data.fields.iter().next().unwrap();
        let documented = documented_type(field, &checked.fields[0], checked.keys[0])
            .map(|ty| quote::quote!(#ty).to_string());
        assert_eq!(documented.as_deref(), expected);
    }

    /// The type a container is documented as on each side: `container_override_type`'s.
    #[rstest]
    fn the_container_override_is_the_schema_parsers(
        #[values(
            "",
            "#[schema(value_type = Wire)]",
            "#[serde(into = \"A\", from = \"B\")]",
            "#[serde(try_from = \"B\")]",
            "#[schema(value_type = Wire)] #[serde(into = \"A\")]"
        )]
        lists: &str,
    ) {
        let input: syn::DeriveInput = syn::parse_str(&format!("{lists} struct S;")).unwrap();
        let checked = Checked::read(&input).unwrap();
        for side in [SerdeSide::Serialize, SerdeSide::Deserialize] {
            assert_eq!(
                checked.container_override(&input.attrs, side),
                container_override_type(&input.attrs, side),
                "{lists} {side:?}"
            );
        }
    }

    #[rstest]
    #[case::structure("struct S { #[serde(with = \"m\")] a: u8 }", true)]
    #[case::tuple("struct S(#[serde(with = \"m\")] u8);", true)]
    #[case::variant("enum E { A { #[serde(with = \"m\")] a: u8 } }", true)]
    #[case::none("struct S { #[serde(default)] a: u8 }", false)]
    #[case::union_type("union U { a: u8 }", false)]
    fn a_codec_is_seen_in_every_field(#[case] item: &str, #[case] has_codec: bool) {
        let input: syn::DeriveInput = syn::parse_str(item).unwrap();
        assert_eq!(Checked::read(&input).unwrap().has_codec, has_codec);
    }

    /// A `deprecated` field or variant is not named by what the derive writes, and a list the
    /// lint is not in says nothing about it: an `allow` for those would be refused (E0453)
    /// where the crate forbids the lint.
    #[rstest]
    #[case::plain("struct S { a: u8 }", false)]
    #[case::container("#[deprecated] struct S { a: u8 }", true)]
    #[case::container_with_a_note("#[deprecated(note = \"n\")] enum E { A }", true)]
    #[case::container_with_a_value("#[deprecated = \"n\"] struct S(u8);", true)]
    #[case::allowed_on_the_container("#[allow(dead_code, deprecated)] struct S { a: Old }", true)]
    #[case::expected_on_the_container("#[expect(deprecated)] struct S { a: Old }", true)]
    #[case::allowed_on_a_field("struct S { a: u8, #[allow(deprecated)] b: Old }", true)]
    #[case::expected_on_a_field(
        "struct S { #[serde(skip)] #[expect(deprecated, reason = \"r\")] a: Old }",
        true
    )]
    #[case::field("struct S { #[deprecated(note = \"n\")] a: u8 }", false)]
    #[case::variant("enum E { #[deprecated] A }", false)]
    #[case::another_lint("#[allow(dead_code)] struct S { #[expect(unused)] a: u8 }", false)]
    #[case::the_word_elsewhere(
        "/** deprecated */ #[serde(rename(serialize = \"deprecated\"))] struct S { a: u8 }",
        false
    )]
    #[case::denied("#[deny(deprecated)] struct S { a: u8 }", false)]
    fn a_derive_that_names_something_deprecated(#[case] item: &str, #[case] expected: bool) {
        let input: syn::DeriveInput = syn::parse_str(item).unwrap();
        assert_eq!(Checked::read(&input).unwrap().names_deprecated, expected);
    }

    #[rstest]
    #[case::named("struct S { #[schema(min_length = \"x\")] a: u8 }")]
    #[case::container("#[schema(value_type)] struct S { a: u8 }")]
    #[case::tuple("struct S(#[schema(min_length = \"x\")] u8);")]
    #[case::variant("enum E { A(#[schema(min_length = \"x\")] u8) }")]
    fn a_malformed_schema_list_is_refused_wherever_it_stands(#[case] item: &str) {
        let input: syn::DeriveInput = syn::parse_str(item).unwrap();
        assert!(Checked::read(&input).is_err());
    }
}
