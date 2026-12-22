//! Round-2 audit hypotheses on the literal-default comparison (`literal_kind`).

use super::*;

/// `f32` / `f64` by name only: bare, or under `std::primitive` / `core::primitive`.
/// A user type of the same name is compared as text, not as a float.
#[test]
fn literal_kind_is_float_only_for_the_primitive_names() {
    for (source, float) in [
        ("f64", true),
        ("f32", true),
        ("r#f64", true),
        ("std::primitive::f64", true),
        ("core::primitive::f32", true),
        ("units::f64", false),
        ("crate::f64", false),
        ("std::f64", false),
        ("u64", false),
    ] {
        let ty: syn::Type = syn::parse_str(source).expect("type parses");
        assert_eq!(
            matches!(literal_kind(&ty), LiteralKind::Float),
            float,
            "{source}"
        );
    }
}
