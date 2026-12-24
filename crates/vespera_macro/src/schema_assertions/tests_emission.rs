//! The shape of the leaf assertions: one impl per type, a clause per leaf, and the source
//! position each of its tokens carries.

use super::tests::{asserted, assertions, checked};
use super::*;

/// The leaves of the fields are asserted by the clauses of one impl, those of a type an
/// attribute names in the body of one constant, which comes first; a type with no asserted
/// leaf emits no item.
#[rstest::rstest]
#[case::fields("struct S { a: Wire, b: Vec<Other>, c: String }", [0, 1], &["Wire", "Other"])]
#[case::a_leaf_named_twice("struct S { a: Wire, b: Wire }", [0, 1], &["Wire", "Wire"])]
#[case::a_tuple("struct S { a: (Wire, Other) }", [0, 1], &["Wire", "Other"])]
#[case::a_tuple_among_fields(
    "struct S { a: Third, b: (Wire, Other), c: u8, d: Third }",
    [0, 1],
    &["Third", "Wire", "Other", "Third"]
)]
#[case::builtins("struct S { c: String }", [0, 0], &[])]
#[case::a_container_type_and_the_fields(
    r#"#[serde(into = "Out")] struct S { a: Wire, b: Other }"#,
    [1, 1],
    &["Out", "Wire", "Other"]
)]
#[case::a_type_an_attribute_of_a_field_names(
    "struct S { a: Wire, #[schema(value_type = (Out, Vec<Third>))] b: Other }",
    [1, 1],
    &["Out", "Third", "Wire"]
)]
#[case::only_types_attributes_name(
    r#"#[serde(into = "Out", from = "In")] struct S { a: Wire }"#,
    [1, 0],
    &["Out", "In"]
)]
fn a_type_has_one_impl_with_a_clause_per_leaf(
    #[case] src: &str,
    #[case] items: [usize; 2],
    #[case] leaves: &[&str],
) {
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    let out = assertions(&input);
    let counted = ["const _ : () =", "impl"].map(|item| out.matches(item).count());
    assert_eq!(counted, items, "{out}");
    assert_eq!(asserted(&out), leaves, "{out}");
}

/// The impl stands for the type: with its generics and the clauses it has of its own.
#[test]
fn the_impl_has_the_generics_of_the_type() {
    let input: syn::DeriveInput = syn::parse_str(
        "struct Page<'a, T: Clone, const N: usize = 3> where T: Send, { items: &'a [T; N], total: Wire, by: Other<'static, 2> }",
    )
    .unwrap();
    let file = syn::parse_file(&assertions(&input)).unwrap();
    insta::assert_snapshot!("a_generic_type", prettyplease::unparse(&file));
}

/// Where the compiler finds the type of a clause, which is what an error about it points at:
/// from the first token of the leaf to its last. The names in it are the derive's, so no lint
/// takes the path for one of the user's.
#[test]
fn a_clause_stands_at_its_leaf() {
    let src = "struct S {\n    a: Vec<Wire>,\n    b: api::Page<u8, Other>,\n    #[serde(default)]\n    pub c: ::api::Item,\n}";
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    let emitted = emit_field_assertions(&input, &checked(&input), &ItemSite::default());
    let word = |line: usize, from: usize, to: usize| [(line, from), (line, to)];
    assert_eq!(
        clause_places(emitted),
        [
            [word(2, 11, 15), word(2, 11, 15)],
            [word(3, 7, 10), word(3, 26, 27)],
            [word(5, 11, 12), word(5, 18, 22)],
        ]
    );
}

/// The (line, column) a token starts and ends at.
type Token = [(usize, usize); 2];

/// The first and the last token of the type each clause of `emitted` is about.
pub(super) fn clause_places(emitted: TokenStream) -> Vec<[Token; 2]> {
    let at = |span: Span| {
        let (start, end) = (span.start(), span.end());
        [(start.line, start.column), (end.line, end.column)]
    };
    let item: syn::ItemImpl = syn::parse2(emitted).unwrap();
    let mut places = Vec::new();
    for clause in item.generics.where_clause.unwrap().predicates {
        let syn::WherePredicate::Type(syn::PredicateType {
            bounded_ty: Type::Path(syn::TypePath { path, .. }),
            ..
        }) = clause
        else {
            panic!("a path")
        };
        let segment = &path.segments[1];
        let PathArguments::AngleBracketed(leaf) = &segment.arguments else {
            panic!("a leaf")
        };
        let derive = at(Span::call_site());
        assert_eq!(at(path.segments[0].ident.span()), derive);
        assert_eq!(at(segment.ident.span()), derive);
        let first = path.leading_colon.unwrap().spans[0];
        places.push([at(first), at(leaf.gt_token.span)]);
    }
    places
}
