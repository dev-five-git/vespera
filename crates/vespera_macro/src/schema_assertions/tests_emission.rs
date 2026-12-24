//! The shape of the leaf assertions: one item per type, a function per field, a bound per
//! leaf, and the source position each of its tokens carries.

use super::tests::{asserted, assertions, checked};
use super::*;

/// The leaves of one type are asserted in one `const _` item, each field's by one function
/// with a bound per leaf; a type with no asserted leaf emits no item. What a container
/// attribute names comes before the fields.
#[rstest::rstest]
#[case::fields("struct S { a: Wire, b: Vec<Other>, c: String }", 2, &["Wire", "Other"])]
#[case::a_leaf_named_twice("struct S { a: Wire, b: Wire }", 2, &["Wire", "Wire"])]
#[case::a_tuple("struct S { a: (Wire, Other) }", 1, &["Wire", "Other"])]
#[case::a_tuple_among_fields(
    "struct S { a: Third, b: (Wire, Other), c: u8, d: Third }",
    3,
    &["Third", "Wire", "Other", "Third"]
)]
#[case::builtins("struct S { c: String }", 0, &[])]
#[case::a_container_type_and_the_fields(
    r#"#[serde(into = "Out")] struct S { a: Wire, b: Other }"#,
    3,
    &["Out", "Wire", "Other"]
)]
fn a_field_has_one_function_and_a_type_one_item(
    #[case] src: &str,
    #[case] functions: usize,
    #[case] leaves: &[&str],
) {
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    let out = assertions(&input);
    let items = usize::from(functions > 0);
    assert_eq!(out.matches("const _ : () =").count(), items, "{out}");
    assert_eq!(out.matches("const fn").count(), functions, "{out}");
    assert_eq!(asserted(&out), leaves, "{out}");
}

/// Where each token of an assertion comes from: a bound and the function's name carry the
/// field's span (a note about the bound prints the line of the name too) and a leaf its own,
/// so an error about one shows the field and no other line; the rest is the derive's.
#[test]
fn an_assertion_points_at_the_field_of_its_leaf() {
    let src = "struct S {\n    #[serde(default)]\n    pub a: Wire,\n    pub(crate) b: Other,\n    c: Third,\n    pub d: Fourth,\n}";
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    let emitted = emit_field_assertions(&input, &checked(&input), &ScopeFacts::default());
    let mut spans = Vec::new();
    collect_spans(emitted, &mut spans);
    let at = |name: &str| -> Vec<((usize, usize), (usize, usize))> {
        let mut found: Vec<_> = spans
            .iter()
            .filter(|(text, ..)| text == name)
            .map(|(_, start, end)| (*start, *end))
            .collect();
        found.dedup();
        found
    };
    let fields = [
        ((2, 4), (3, 15)),
        ((4, 4), (4, 23)),
        ((5, 4), (5, 12)),
        ((6, 4), (6, 17)),
    ];
    assert_eq!(at("Schema"), fields);
    assert_eq!(at("__vespera_assert_schema"), fields);
    assert_eq!(at("Wire"), [((3, 11), (3, 15))]);
    let unlocated = ((1, 0), (1, 0));
    for token in ["const", "fn", "T0", "where", "let", "_"] {
        assert_eq!(at(token), [unlocated], "{token}");
    }
}

/// An identifier with the (line, column) its span starts and ends at.
type Spanned = (String, (usize, usize), (usize, usize));

/// Every identifier of `tokens`.
fn collect_spans(tokens: TokenStream, spans: &mut Vec<Spanned>) {
    for token in tokens {
        match token {
            proc_macro2::TokenTree::Group(group) => collect_spans(group.stream(), spans),
            proc_macro2::TokenTree::Ident(ident) => {
                let (start, end) = (ident.span().start(), ident.span().end());
                spans.push((
                    ident.to_string(),
                    (start.line, start.column),
                    (end.line, end.column),
                ));
            }
            _ => {}
        }
    }
}
