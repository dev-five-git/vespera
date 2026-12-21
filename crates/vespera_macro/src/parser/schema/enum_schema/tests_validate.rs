//! `validate_enum_for_schema`: which internally tagged newtype payloads are
//! rejected at `#[derive(Schema)]` time.

use rstest::rstest;

use super::*;

/// L5: a payload converted by a custom serde codec (field- or variant-level
/// `with` / `serialize_with` / `deserialize_with`) has an unknown wire shape,
/// so its declared type proves nothing; `#[schema(value_type = T)]` documents
/// the payload as `T`, which is what gets classified.
#[rstest]
#[case::field_with(r#"Data(#[serde(with = "codec")] String)"#, false)]
#[case::field_serialize_with(r#"Data(#[serde(serialize_with = "f")] Vec<u8>)"#, false)]
#[case::field_deserialize_with(r#"Data(#[serde(deserialize_with = "f")] u64)"#, false)]
#[case::variant_with(r#"#[serde(with = "codec")] Data(String)"#, false)]
#[case::value_type_object("Data(#[schema(value_type = Payload)] String)", false)]
#[case::value_type_non_object("Data(#[schema(value_type = String)] Payload)", true)]
#[case::other_attribute(r#"Data(#[serde(rename = "x")] String)"#, true)]
fn codec_and_value_type_payloads(#[case] variant: &str, #[case] is_error: bool) {
    let enum_item: syn::ItemEnum = syn::parse_str(&format!(
        r#"#[serde(tag = "type")] enum Event {{ Ping, {variant} }}"#
    ))
    .unwrap();
    assert_eq!(
        validate_enum_for_schema(&enum_item).is_err(),
        is_error,
        "{variant}"
    );
}

/// Only syntactically unambiguous non-object payloads are rejected for an
/// internally tagged newtype variant; path types that may be user structs
/// (or map-serialized std types like `Duration`) are accepted.
#[rstest]
#[case::string("String", true)]
#[case::integer("u64", true)]
#[case::str_ref("&'static str", true)]
#[case::std_string("std::string::String", true)]
#[case::vec("Vec<i32>", true)]
#[case::set("std::collections::BTreeSet<u8>", true)]
#[case::array("[u8; 4]", true)]
#[case::tuple("(i32, i32)", true)]
#[case::option_primitive("Option<bool>", true)]
#[case::boxed_string("Box<String>", true)]
#[case::unit("()", false)]
#[case::user_struct("Payload", false)]
#[case::uuid("Uuid", false)]
#[case::date("Date", false)]
#[case::time("chrono::NaiveTime", false)]
#[case::std_duration("std::time::Duration", false)]
#[case::decimal("rust_decimal::Decimal", false)]
#[case::user_vec("my::Vec<i32>", false)]
#[case::option_struct("Option<Payload>", false)]
#[case::map("std::collections::HashMap<String, i32>", false)]
#[case::parenthesized("(String)", true)]
#[case::option_str_ref("Option<&'static str>", true)]
#[case::option_parenthesized("Option<(u8)>", true)]
#[case::option_array("Option<[u8; 2]>", true)]
// `None` / a sequence / a map cannot be an internally tagged newtype payload
// either: an `Option` wrapping any of them is rejected like the bare type.
#[case::option_vec("Option<Vec<i32>>", true)]
#[case::qualified_self("<T as Trait>::Output", false)]
#[case::fn_pointer("fn() -> i32", false)]
// `Cow<T>` serializes as `T`: a string payload is rejected, a user type is
// left to serde (it may be an object).
#[case::cow_str("std::borrow::Cow<'static, str>", true)]
#[case::cow_user("std::borrow::Cow<'static, Payload>", false)]
fn internally_tagged_newtype_payload_classification(#[case] inner: &str, #[case] is_error: bool) {
    let inner: syn::Type = syn::parse_str(inner).unwrap();
    let enum_item: syn::ItemEnum = syn::parse_quote! {
        #[serde(tag = "type")]
        enum Event { Ping, Data(#inner) }
    };
    assert_eq!(
        validate_enum_for_schema(&enum_item).is_err(),
        is_error,
        "{}",
        quote::quote!(#inner)
    );
}

/// `macro_rules!`-generated enums carry `$t:ty` payloads as invisible
/// `Type::Group`s; classification must look through them.
#[test]
fn invisible_type_groups_are_classified_by_their_contents() {
    let group = |elem: syn::Type| -> syn::Type {
        let tokens = proc_macro2::Group::new(proc_macro2::Delimiter::None, quote::quote!(#elem));
        let ty = syn::parse2(proc_macro2::TokenTree::Group(tokens).into()).unwrap();
        assert!(
            matches!(ty, syn::Type::Group(_)),
            "None-delimited group parses as Type::Group"
        );
        ty
    };
    let none = |_: &str| false;
    assert!(is_unambiguous_non_object(
        &group(syn::parse_quote!(String)),
        &none
    ));
    assert!(!is_unambiguous_non_object(
        &group(syn::parse_quote!(Payload)),
        &none
    ));
    let option_of_group: syn::Type = {
        let inner = group(syn::parse_quote!(u32));
        syn::parse_quote!(Option<#inner>)
    };
    assert!(is_unambiguous_non_object(&option_of_group, &none));
}

/// A bare payload name the source file rebinds (`use graph::LinkedList;`, a
/// local `struct Vec`, an inline module's `use`) is that user type, which
/// serde may serialize as an object: it is not rejected. A std item imported
/// under its own name, or a qualified std path, keeps the std classification.
#[rstest]
#[case::user_use("use graph::LinkedList;", "LinkedList", false)]
#[case::user_use_vec("use graph::Vec;", "Vec<i32>", false)]
#[case::user_use_option("use graph::Option;", "Option<bool>", false)]
#[case::local_struct("struct VecDeque;", "VecDeque<u8>", false)]
#[case::inline_module("mod inner { use graph::Box; }", "Box<String>", false)]
#[case::renamed_std_item("use std::collections::HashMap as LinkedList;", "LinkedList", false)]
#[case::std_import_kept("use std::collections::LinkedList;", "LinkedList", true)]
#[case::std_import_group(
    "use std::{collections::BinaryHeap, vec::Vec};",
    "BinaryHeap<u8>",
    true
)]
#[case::qualified_std_not_shadowed("use graph::Vec;", "std::vec::Vec<i32>", true)]
#[case::unrelated_use("use graph::Other;", "Vec<i32>", true)]
// A `cfg(test)`-only shadow is absent from the documented (non-test) build.
#[case::cfg_test_use_does_not_shadow("#[cfg(test)] use graph::Vec;", "Vec<u8>", true)]
#[case::cfg_test_module_does_not_shadow(
    "#[cfg(test)] mod t { use graph::Box; }",
    "Box<String>",
    true
)]
#[case::no_file("", "Vec<i32>", true)]
fn payload_names_rebound_by_the_source_file(
    #[case] file_src: &str,
    #[case] payload: &str,
    #[case] is_error: bool,
) {
    let file: syn::File = syn::parse_str(file_src).unwrap();
    let enum_item: syn::ItemEnum = syn::parse_str(&format!(
        r#"#[serde(tag = "type")] enum Event {{ Ping, Data({payload}) }}"#
    ))
    .unwrap();
    let result = validate_enum_with_file(&enum_item, || file_shadows::shadowed_names(&file.items));
    assert_eq!(result.is_err(), is_error, "{file_src} / {payload}");
}

/// The source file is read only when a bare name the check can classify (a
/// std sequence, wrapper or primitive) has to be told from a user type: a
/// user payload, a qualified std path or an array never reads it.
#[rstest]
#[case::user_payload("Payload", false)]
#[case::qualified_std("std::vec::Vec<u8>", false)]
#[case::array("[u8; 4]", false)]
#[case::bare_std("Vec<u8>", true)]
#[case::bare_primitive("String", true)]
fn source_file_is_read_only_for_bare_std_names(#[case] payload: &str, #[case] reads: bool) {
    let enum_item: syn::ItemEnum = syn::parse_str(&format!(
        r#"#[serde(tag = "type")] enum Event {{ Ping, Data({payload}) }}"#
    ))
    .unwrap();
    let read = std::cell::Cell::new(false);
    let _ = validate_enum_with_file(&enum_item, || {
        read.set(true);
        HashSet::new()
    });
    assert_eq!(read.get(), reads, "{payload}");
}

/// A variant only one direction skips is still validated: its payload reaches
/// the other view. Only a variant skipped both ways is exempt.
#[rstest]
#[case::skip_serializing_only("#[serde(skip_serializing)]", true)]
#[case::skip_deserializing_only("#[serde(skip_deserializing)]", true)]
#[case::skip_both_ways("#[serde(skip_serializing, skip_deserializing)]", false)]
#[case::skip("#[serde(skip)]", false)]
fn one_sided_skip_is_still_validated(#[case] attr: &str, #[case] is_error: bool) {
    let enum_item: syn::ItemEnum = syn::parse_str(&format!(
        r#"#[serde(tag = "type")] enum Event {{ Ping, {attr} Data(String) }}"#
    ))
    .unwrap();
    assert_eq!(
        validate_enum_for_schema(&enum_item).is_err(),
        is_error,
        "{attr}"
    );
}

/// Multi-field tuple variants are a serde compile error under
/// `#[serde(tag = ...)]`; the schema check leaves that diagnosis to serde.
#[test]
fn internally_tagged_multi_field_tuple_variant_is_left_to_serde() {
    let enum_item: syn::ItemEnum = syn::parse_quote! {
        #[serde(tag = "type")]
        enum Event { Ping, Pair(String, String) }
    };
    assert!(validate_enum_for_schema(&enum_item).is_ok());
}

/// M1: a container documented as another type on both sides (`value_type`,
/// serde `into` + `from` / `try_from`) never uses the tagged layout, so its
/// newtype payloads are not checked; one overridden side still is.
#[rstest]
#[case::value_type("#[schema(value_type = String)]", false)]
#[case::into_try_from(r#"#[serde(into = "String", try_from = "String")]"#, false)]
#[case::into_from(r#"#[serde(into = "String", from = "String")]"#, false)]
#[case::into_only(r#"#[serde(into = "String")]"#, true)]
#[case::from_only(r#"#[serde(from = "String")]"#, true)]
fn container_override_skips_the_tagged_layout(#[case] attrs: &str, #[case] is_error: bool) {
    let enum_item: syn::ItemEnum = syn::parse_str(&format!(
        r#"{attrs} #[serde(tag = "t")] enum E {{ A(u8) }}"#
    ))
    .unwrap();
    assert_eq!(
        validate_enum_for_schema(&enum_item).is_err(),
        is_error,
        "{attrs}"
    );
}

/// serde itself accepts the M1 enum: the tag never reaches the wire.
#[test]
fn serde_converts_an_overridden_internally_tagged_enum() {
    #[derive(Clone, serde::Serialize, serde::Deserialize)]
    #[serde(tag = "t", into = "String", try_from = "String")]
    enum E {
        A(u8),
    }
    impl From<E> for String {
        fn from(E::A(n): E) -> Self {
            n.to_string()
        }
    }
    impl TryFrom<String> for E {
        type Error = std::num::ParseIntError;
        fn try_from(s: String) -> Result<Self, Self::Error> {
            s.parse().map(Self::A)
        }
    }
    assert_eq!(serde_json::to_string(&E::A(3)).unwrap(), r#""3""#);
    assert!(matches!(serde_json::from_str::<E>(r#""4""#), Ok(E::A(4))));
}

/// A newtype whose field is skipped on both sides is a unit variant (serde_derive's
/// `effective_style`): it has no payload to tag. One side only still leaves the
/// payload on the other side, so it is validated as before.
#[rstest]
#[case::field_skip_both_ways("Data(#[serde(skip)] String)", false)]
#[case::field_skip_serializing_only("Data(#[serde(skip_serializing)] String)", true)]
#[case::field_skip_deserializing_only("Data(#[serde(skip_deserializing)] String)", true)]
fn skipped_newtype_payload_is_validated_per_side(#[case] variant: &str, #[case] is_error: bool) {
    let enum_item: syn::ItemEnum = syn::parse_str(&format!(
        r#"#[serde(tag = "type")] enum Event {{ Ping, {variant} }}"#
    ))
    .unwrap();
    assert_eq!(
        validate_enum_for_schema(&enum_item).is_err(),
        is_error,
        "{variant}"
    );
}
