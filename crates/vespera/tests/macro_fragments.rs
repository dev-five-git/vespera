//! What an attribute or a macro of vespera takes written by hand, it takes from the
//! fragments of a `macro_rules!` too. rustc hands a `$x:literal`, `$x:expr`, `$x:path`
//! or `$x:ty` on inside an invisible group, which the readers of numbers, examples,
//! lists and sizes took for no value: `#[schema(minimum = $n)]` did not compile.

#![cfg(all(feature = "validation", feature = "multipart"))]

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower::ServiceExt;
use vespera::Schema;
use vespera::axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    routing::post,
};
use vespera::multipart::TypedMultipart;

fn filled() -> u8 {
    7
}

/// What the route `kept` answers a missing item with.
#[derive(Clone, Debug, Deserialize, Serialize, Schema)]
pub struct Missing {
    id: u8,
}

/// One module per kind of fragment, of the same items: every argument of an
/// attribute and of a macro is a fragment of the kind `$kind`, or `$ty` for a type.
macro_rules! items_of {
    (
        $d:tt $module:ident: $kind:ident, $ty:ident;
        $limits:ident $tagged:ident $upload:ident $picked:ident $renamed:ident $ruled:ident
        $component:literal
    ) => {
        mod $module {
            // (The macros by their full paths: rustc resolves the imports of a module
            // a macro writes after it, and expands what they name in reverse, while
            // `schema!` knows the types expanded before it.)
            use serde_json::Value;
            use vespera::__validation::garde::Validate;

            use super::{Missing, Router, TypedMultipart, filled, post};

            macro_rules! items {
                (
                    $d number:$kind, $d float:$kind, $d count:$kind, $d flag:$kind,
                    $d text:$kind, $d name:$kind, $d rule:$kind, $d format:$kind,
                    $d case:$kind, $d function:$kind, $d size:$kind, $d path:$kind,
                    $d code:$kind, $d error:$kind, $d component:$kind, $d wire:$ty, $d error_body:$ty
                ) => {
                    #[doc = $d text]
                    #[derive(Debug, ::serde::Deserialize, ::serde::Serialize, ::vespera::Schema)]
                    #[serde(rename_all = $d case)]
                    pub struct $limits {
                        #[schema(minimum = -$d number, maximum = $d float, multiple_of = $d float)]
                        pub at_least: f64,
                        #[schema(maximum = $d number, exclusive_maximum = $d flag, example = $d number)]
                        pub at_most: u64,
                        #[schema(example = -$d float)]
                        pub below_zero: f64,
                        #[schema(min_length = $d count, pattern = $d rule, format = $d format)]
                        #[schema(example = $d text)]
                        #[serde(rename = $d name)]
                        pub text: String,
                        #[schema(min_items = $d count, unique_items = $d flag, example = $d flag)]
                        pub list: Vec<u8>,
                        #[schema(value_type = $d wire)]
                        pub wire: String,
                        #[schema(value_type = Option<$d wire>)]
                        pub wire_or_null: String,
                        #[serde(default = $d function)]
                        pub filled: u8,
                        #[schema(any = $d flag)]
                        pub any: Vec<Missing>,
                    }

                    #[derive(::serde::Deserialize, ::serde::Serialize, ::vespera::Schema)]
                    #[serde(tag = $d name, content = $d format)]
                    pub enum $tagged {
                        One(u8),
                    }

                    #[derive(::vespera::Multipart, ::vespera::Schema)]
                    #[try_from_multipart(strict = $d flag)]
                    pub struct $upload {
                        #[form_data(limit = $d size, field_name = $d name)]
                        pub text: String,
                        #[form_data(default = $d flag)]
                        pub note: String,
                    }

                    #[derive(::serde::Deserialize, ::vespera::Schema, ::garde::Validate)]
                    pub struct $ruled {
                        #[garde(length(chars, min = $d count), pattern($d rule))]
                        pub text: String,
                        #[garde(range(min = -$d float, max = $d float))]
                        pub number: f64,
                        #[garde(required, inner(length(min = $d count)))]
                        pub list: Option<Vec<u8>>,
                    }

                    ::vespera::schema_type!(
                        $renamed from $limits, omit = [$d name], rename = [("filled", $d format)],
                        name = $d component
                    );

                    ::vespera::schema_type!(
                        $picked from $limits, pick = [$d name, "filled"], partial = ["filled"],
                        add = [("wire": $d wire)], rename_all = $d case, clone = $d flag
                    );

                    #[::vespera::route(
                        post, path = $d path, status = $d code, error_status = [$d error],
                        responses = [($d code, $d error_body)], tags = [$d text, $d name],
                        security = [$d name, ($d text, [$d format]), [$d name, $d format]],
                        headers = [{ name = $d name, required = $d flag, description = $d text }],
                        operation_id = $d name, summary = $d text, description = $d text,
                        request_example = $d text, response_example = $d text
                    )]
                    pub async fn kept() -> &'static str {
                        $d text
                    }
                };
            }
            items!(
                5, 2.5, 3, true, "a text", "name", "^[a-z]+$", "hostname", "camelCase", "filled",
                "2KiB", "/kept", 201, 404, $component, u16, Missing
            );

            pub fn schemas() -> [Value; 6] {
                [
                    serde_json::to_value(::vespera::schema!($limits)).unwrap(),
                    serde_json::to_value(::vespera::schema!($upload)).unwrap(),
                    serde_json::to_value(::vespera::schema!($picked)).unwrap(),
                    serde_json::to_value(::vespera::schema!($renamed)).unwrap(),
                    serde_json::to_value(::vespera::schema!($ruled)).unwrap(),
                    serde_json::to_value(::vespera::schema!($limits, omit = ["any"])).unwrap(),
                ]
            }

            pub fn is_valid(limits: Value) -> bool {
                serde_json::from_value::<$limits>(limits).unwrap().validate().is_ok()
            }

            pub fn is_ruled(ruled: Value) -> bool {
                serde_json::from_value::<$ruled>(ruled).unwrap().validate().is_ok()
            }

            pub fn tagged() -> Value {
                serde_json::to_value($tagged::One(1)).unwrap()
            }

            pub fn router() -> Router {
                let upload = async |TypedMultipart(form): TypedMultipart<$upload>| {
                    format!("{}:{}", form.text.len(), form.note)
                };
                Router::new().route("/kept", post(kept)).route("/upload", post(upload))
            }
        }
    };
}
// The tokens as they are written, no group around them.
items_of!($ by_token: tt, tt; Limits Tagged Upload Picked Renamed Ruled "ByToken");
items_of!($ by_literal: literal, ty; LiteralLimits LiteralTagged LiteralUpload LiteralPicked LiteralRenamed LiteralRuled "ByLiteral");
items_of!($ by_expression: expr, path; ExprLimits ExprTagged ExprUpload ExprPicked ExprRenamed ExprRuled "ByExpression");

#[test]
fn fragments_document_what_their_tokens_do() {
    let written = by_token::schemas();
    let properties = &written[0]["properties"];
    assert_eq!(
        properties["atLeast"],
        json!({"type": "number", "format": "double", "minimum": -5, "maximum": 2.5, "multipleOf": 2.5})
    );
    assert_eq!(properties["wire"]["type"], "integer", "{properties}");
    assert_eq!(by_literal::schemas(), written);
    assert_eq!(by_expression::schemas(), written);
}

/// The rules garde runs are those of the tokens too.
#[test]
fn fragments_are_the_rules_their_tokens_are() {
    let limits = |name: &str, value: Value| {
        let mut limits = json!({
            "atLeast": -5, "atMost": 5, "belowZero": 0, "name": "abc", "list": [1, 2, 3],
            "wire": "", "wireOrNull": "", "any": []
        });
        limits[name] = value;
        limits
    };
    for is_valid in [
        by_token::is_valid,
        by_literal::is_valid,
        by_expression::is_valid,
    ] {
        assert!(is_valid(limits("filled", json!(1))));
        assert!(!is_valid(limits("atLeast", json!(-5.5))));
        assert!(!is_valid(limits("atLeast", json!(2.75))));
        assert!(!is_valid(limits("atMost", json!(6))));
        assert!(!is_valid(limits("name", json!("ab"))));
        assert!(!is_valid(limits("name", json!("ABC"))));
        assert!(!is_valid(limits("list", json!([1, 2]))));
    }
    for is_ruled in [
        by_token::is_ruled,
        by_literal::is_ruled,
        by_expression::is_ruled,
    ] {
        assert!(is_ruled(
            json!({ "text": "abc", "number": 2.5, "list": [1, 2, 3] })
        ));
        assert!(!is_ruled(
            json!({ "text": "ab", "number": 2.5, "list": [1, 2, 3] })
        ));
        assert!(!is_ruled(
            json!({ "text": "abc", "number": 2.75, "list": [1, 2, 3] })
        ));
        assert!(!is_ruled(
            json!({ "text": "abc", "number": 2.5, "list": null })
        ));
    }
    let tagged = json!({ "name": "One", "hostname": 1 });
    assert_eq!(by_literal::tagged(), tagged);
    assert_eq!(by_expression::tagged(), tagged);
    assert_eq!(by_token::tagged(), tagged);
}

/// A name, a size limit, a flag and a default of a form.
#[tokio::test]
async fn a_form_is_read_as_its_fragments_say() {
    let part = |name: &str, text: &str| {
        format!("--B\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{text}\r\n")
    };
    for app in [
        by_token::router(),
        by_literal::router(),
        by_expression::router(),
    ] {
        let answers = [
            (part("name", "abc"), StatusCode::OK, "3:"),
            (
                part("name", "abc") + &part("note", "n"),
                StatusCode::OK,
                "3:n",
            ),
            (
                part("name", &"a".repeat(2049)),
                StatusCode::PAYLOAD_TOO_LARGE,
                "",
            ),
            (part("text", "abc"), StatusCode::BAD_REQUEST, ""),
        ];
        for (parts, status, answer) in answers {
            let request = Request::post("/upload")
                .header("content-type", "multipart/form-data; boundary=B")
                .body(Body::from(parts + "--B--\r\n"))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), status);
            if status == StatusCode::OK {
                let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                assert_eq!(body, answer);
            }
        }
        let kept = Request::post("/kept").body(Body::empty()).unwrap();
        let kept = app.oneshot(kept).await.unwrap();
        assert_eq!(kept.status(), StatusCode::OK);
    }
}
