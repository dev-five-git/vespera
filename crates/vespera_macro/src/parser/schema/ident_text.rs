//! Ident text in ONE `to_string`.
//!
//! Under a real rustc a `proc_macro2::Ident` is a handle into the compiler:
//! `ident.to_string()` and `ident == "str"` each cross the proc-macro bridge
//! (and allocate the text), and `syn`'s `unraw()` calls `to_string()` once
//! more. So `ident.unraw() == "X"` and `ident.unraw().to_string()` cost two
//! round trips each; these helpers cost one. The result is the same text:
//! a raw `r#name` reads as `name` (what `unraw()` yields).

use proc_macro2::Ident;

/// The text of `ident` with a raw `r#` prefix removed (= `ident.unraw().to_string()`).
#[must_use]
pub fn ident_text(ident: &Ident) -> String {
    let mut text = ident.to_string();
    if text.starts_with("r#") {
        text.drain(..2);
    }
    text
}

/// Whether `ident`, with a raw `r#` prefix removed, reads `expected`
/// (= `ident.unraw() == expected`).
#[must_use]
pub fn ident_is(ident: &Ident, expected: &str) -> bool {
    let text = ident.to_string();
    text.strip_prefix("r#").unwrap_or(&text) == expected
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use syn::ext::IdentExt;

    use super::*;

    #[rstest]
    #[case::plain("String", "String")]
    #[case::raw("r#type", "type")]
    #[case::raw_ident_named_like_prefix("r#r", "r")]
    fn text_matches_unraw(#[case] source: &str, #[case] expected: &str) {
        let ident: Ident = syn::parse_str(source).unwrap();
        assert_eq!(ident_text(&ident), expected);
        assert_eq!(ident_text(&ident), ident.unraw().to_string());
        assert!(ident_is(&ident, expected));
        assert_eq!(ident.unraw(), expected);
        assert!(!ident_is(&ident, "other"));
        // The written `r#` spelling never matches (as for `unraw()`).
        assert_eq!(ident_is(&ident, source), source == expected);
    }
}
