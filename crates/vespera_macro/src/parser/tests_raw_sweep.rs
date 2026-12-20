//! Raw-identifier spellings of the extractor and keyword names the parser
//! matches (`r#Validated`, `r#ValidatedWith`, `r#Result`) read as their plain
//! names (sidecar of `parser`; `use super::*` semantics preserved).

use rstest::rstest;
use syn::Type;

use super::extractors::is_validated_type;
use super::is_keyword_type::{KeywordType, is_keyword_type_by_type_path};

/// Whether a raw first segment (`r#Validated<User>`) is the extractor the plain
/// spelling is (R59 raw-identifier sweep of the parser's name comparisons).
#[rstest]
#[case::validated("Validated<User>", "r#Validated<User>")]
#[case::validated_with("ValidatedWith<Ctx, User>", "r#ValidatedWith<Ctx, User>")]
fn raw_extractor_names_are_the_validation_wrappers(#[case] plain: &str, #[case] raw: &str) {
    let plain: Type = syn::parse_str(plain).unwrap();
    let raw: Type = syn::parse_str(raw).unwrap();
    assert!(is_validated_type(&plain));
    assert_eq!(is_validated_type(&raw), is_validated_type(&plain));
}

/// `r#Result<T, E>` is the `Result` keyword type the plain spelling is.
#[rstest]
#[case::plain("Result<u8, E>", true)]
#[case::raw("r#Result<u8, E>", true)]
#[case::other_name("Option<u8>", false)]
fn raw_keyword_names_match_their_plain_spelling(#[case] src: &str, #[case] expected: bool) {
    let syn::Type::Path(path) = syn::parse_str::<Type>(src).unwrap() else {
        panic!("a path type: {src}");
    };
    assert_eq!(
        is_keyword_type_by_type_path(&path, &KeywordType::Result),
        expected
    );
}

/// The one-`to_string` ident helpers read a raw ident without its `r#`.
#[test]
fn ident_helpers_unraw() {
    let raw: proc_macro2::Ident = syn::parse_quote!(r#match);
    let plain: proc_macro2::Ident = syn::parse_quote!(Json);
    assert_eq!(super::ident_text(&raw), "match");
    assert_eq!(super::ident_text(&plain), "Json");
    assert!(super::ident_is(&raw, "match"));
    assert!(super::ident_is(&plain, "Json"));
    assert!(!super::ident_is(&plain, "Form"));
}
