use syn::ext::IdentExt;
use syn::{Type, TypePath};

pub enum KeywordType {
    HeaderMap,
    StatusCode,
    CookieJar,
    Result,
}

impl KeywordType {
    pub const fn as_str(&self) -> &str {
        match self {
            Self::HeaderMap => "HeaderMap",
            Self::StatusCode => "StatusCode",
            Self::CookieJar => "CookieJar",
            Self::Result => "Result",
        }
    }
}

pub fn is_keyword_type(ty: &Type, keyword: &KeywordType) -> bool {
    if let Type::Path(type_path) = ty {
        is_keyword_type_by_type_path(type_path, keyword)
    } else {
        false
    }
}

pub fn is_keyword_type_by_type_path(ty: &TypePath, keyword: &KeywordType) -> bool {
    // A path with no segments cannot name a keyword type; treat it as "not a match"
    // rather than panicking (a proc-macro panic has no span, so it surfaces as an
    // opaque "proc macro panicked" instead of a diagnostic).
    let Some(segment) = ty.path.segments.last() else {
        return false;
    };
    segment.ident.unraw() == keyword.as_str()
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use syn::parse_str;

    use super::*;

    fn syn_type(ty: &str) -> Type {
        parse_str::<Type>(ty).expect("Failed to parse type")
    }

    #[rstest]
    #[case("HeaderMap", KeywordType::HeaderMap, true)]
    #[case("StatusCode", KeywordType::StatusCode, true)]
    #[case("CookieJar", KeywordType::CookieJar, true)]
    #[case("String", KeywordType::HeaderMap, false)]
    #[case("axum::http::HeaderMap", KeywordType::HeaderMap, true)]
    #[case("axum::http::StatusCode", KeywordType::StatusCode, true)]
    #[case("axum_extra::extract::cookie::CookieJar", KeywordType::CookieJar, true)]
    #[case("Result", KeywordType::Result, true)]
    #[case("Result<String, String>", KeywordType::Result, true)]
    #[case("!", KeywordType::Result, false)]
    fn test_is_keyword_type(
        #[case] ty_str: &str,
        #[case] keyword: KeywordType,
        #[case] expected: bool,
    ) {
        let ty = syn_type(ty_str);
        assert_eq!(is_keyword_type(&ty, &keyword), expected);
    }

    #[test]
    fn segment_less_path_is_not_a_keyword_type() {
        // `syn` cannot parse an empty path, so build one directly - this is the
        // malformed-AST input the segment guard exists for.
        let ty = TypePath {
            attrs: Vec::new(),
            qself: None,
            path: syn::Path {
                leading_colon: None,
                segments: syn::punctuated::Punctuated::new(),
            },
        };

        assert!(!is_keyword_type_by_type_path(&ty, &KeywordType::Result));
    }
}
