//! The shape of the leaf assertions: one constant per type, a `let` per leaf, and the source
//! position each of its tokens carries.

use super::tests::{asserted, assertions, checked, named_types};
use super::*;

/// The leaves of the types an attribute of the container names come first, then those of each
/// field in turn; a type with no asserted leaf emits no item.
#[rstest::rstest]
#[case::fields("struct S { a: Wire, b: Vec<Other>, c: String }", &["Wire", "Other"])]
#[case::a_leaf_named_twice("struct S { a: Wire, b: Wire }", &["Wire", "Wire"])]
#[case::a_tuple("struct S { a: (Wire, Other) }", &["Wire", "Other"])]
#[case::a_tuple_among_fields(
    "struct S { a: Third, b: (Wire, Other), c: u8, d: Third }",
    &["Third", "Wire", "Other", "Third"]
)]
#[case::builtins("struct S { c: String }", &[])]
#[case::a_container_type_and_the_fields(
    r#"#[serde(into = "Out")] struct S { a: Wire, b: Other }"#,
    &["Out", "Wire", "Other"]
)]
#[case::a_type_an_attribute_of_a_field_names(
    "struct S { a: Wire, #[schema(value_type = (Out, Vec<Third>))] b: Other }",
    &["Wire", "Out", "Third"]
)]
#[case::only_types_attributes_name(
    r#"#[serde(into = "Out", from = "In")] struct S { a: Wire }"#,
    &["Out", "In"]
)]
#[case::a_generic_type(
    "struct Page<'a, T: Clone, const N: usize = 3> where T: Send { items: &'a [T; N], total: Wire, by: Other<'static, 2> }",
    &["Wire", "Other<'static,2>"]
)]
fn a_type_has_one_constant_with_a_let_per_leaf(#[case] src: &str, #[case] leaves: &[&str]) {
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    let out = assertions(&input);
    assert_eq!(out.is_empty(), leaves.is_empty(), "{out}");
    assert_eq!(asserted(&out), leaves, "{out}");
}

/// Where the compiler finds the type of a `let`, which is what an error about it points at:
/// from the first token of the leaf to its last. The names in it are the derive's, so no lint
/// takes the path for one of the user's.
#[test]
fn an_assertion_stands_at_its_leaf() {
    let src = "struct S {\n    a: Vec<Wire>,\n    b: api::Page<u8, Other>,\n    #[serde(default)]\n    pub c: ::api::Item,\n}";
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    let emitted = emit_field_assertions(&input, &checked(&input), &ItemSite::default());
    let word = |line: usize, from: usize, to: usize| [(line, from), (line, to)];
    assert_eq!(
        places(emitted),
        [
            [word(2, 11, 15), word(2, 11, 15)],
            [word(3, 7, 10), word(3, 26, 27)],
            [word(5, 11, 12), word(5, 18, 22)],
        ]
    );
}

/// The (line, column) a token starts and ends at.
type Token = [(usize, usize); 2];

/// The first and the last token of the type each `let` of `emitted` names.
pub(super) fn places(emitted: TokenStream) -> Vec<[Token; 2]> {
    let at = |span: Span| {
        let (start, end) = (span.start(), span.end());
        [(start.line, start.column), (end.line, end.column)]
    };
    let place = |path: syn::Path| {
        let segment = &path.segments[1];
        let PathArguments::AngleBracketed(leaf) = &segment.arguments else {
            panic!("a leaf")
        };
        let derive = at(Span::call_site());
        assert_eq!(at(path.segments[0].ident.span()), derive);
        assert_eq!(at(segment.ident.span()), derive);
        let first = path.leading_colon.unwrap().spans[0];
        [at(first), at(leaf.gt_token.span)]
    };
    named_types(emitted).into_iter().map(place).collect()
}
