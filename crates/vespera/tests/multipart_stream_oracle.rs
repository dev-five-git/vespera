//! Hand-made multipart streams are answered alike however they arrive.
//!
//! The table holds well-formed oddities (preamble, padding, zero-length parts,
//! nameless parts) and malformed bodies (no terminator, cut headers, bare line
//! feeds), each with the answer the whole body must get.  The same bytes are
//! then cut in two at EVERY offset, and into single bytes, and delivered in
//! three rhythms: all frames ready at once, one wait before each frame, and one
//! wait before all of them.  The parser under the extractor works on what has
//! arrived so far, so a boundary, a header or the end of the body met half-way
//! is where an answer could change.  The size and count limits are checked the
//! same way, one below, at and one above the limit.

#![cfg(feature = "multipart")]

use std::convert::Infallible;
use std::fmt::Write as _;
use std::io::Read;

use futures_util::StreamExt;
use rstest::rstest;
use tower::ServiceExt;
use vespera::Multipart;
use vespera::axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{Request, StatusCode},
    routing::post,
};
use vespera::multipart::{
    FieldData, MeteredField, TryFromFieldWithState, TypedMultipart, TypedMultipartError,
    TypedMultipartWithLimits,
};
use vespera::tempfile::NamedTempFile;

#[derive(Multipart)]
struct Form {
    text: Option<String>,
    n: Option<u32>,
    tag: Vec<String>,
}

async fn form(TypedMultipart(form): TypedMultipart<Form>) -> String {
    format!("text={:?} n={:?} tag={:?}", form.text, form.n, form.tag)
}

#[derive(Multipart)]
struct Limited {
    #[form_data(limit = "8B")]
    text: Option<String>,
    n: Option<u32>,
    #[form_data(limit = "8B")]
    file: Option<FieldData<NamedTempFile>>,
}

impl Limited {
    fn answer(self) -> String {
        let file = self.file.map(|file| {
            let mut content = String::new();
            // Read from the handed-over handle itself: it stands at the start.
            file.contents
                .as_file()
                .read_to_string(&mut content)
                .expect("read back");
            content
        });
        format!("text={:?} n={:?} file={file:?}", self.text, self.n)
    }
}

async fn limited(TypedMultipart(form): TypedMultipart<Limited>) -> String {
    form.answer()
}

/// At most 16 bytes over at most 3 parts.
async fn capped(
    TypedMultipartWithLimits(form): TypedMultipartWithLimits<Limited, 16, 3>,
) -> String {
    form.answer()
}

/// A field whose parser takes the first chunk itself, then reads the rest.
struct Peeked(Vec<u8>);

impl<S: Send + Sync> TryFromFieldWithState<S> for Peeked {
    async fn try_from_field_with_state(
        mut field: MeteredField<'_>,
        _limit_bytes: Option<usize>,
        _state: &S,
    ) -> Result<Self, TypedMultipartError> {
        let mut all = field.chunk().await?.unwrap_or_default().to_vec();
        all.extend_from_slice(&field.bytes().await?);
        Ok(Self(all))
    }
}

#[derive(Multipart)]
struct Custom {
    peeked: Peeked,
}

async fn custom(TypedMultipart(form): TypedMultipart<Custom>) -> Vec<u8> {
    form.peeked.0
}

fn app() -> Router {
    Router::new()
        .route("/form", post(form))
        .route("/limited", post(limited))
        .route("/capped", post(capped))
        .route("/custom", post(custom))
}

/// When the frames of a body become ready.
#[derive(Clone, Copy, Debug)]
enum Rhythm {
    /// All of them, and the end, at once.
    Ready,
    /// One wait before each frame, none before the end.
    WaitEach,
    /// One wait, then all of them and the end.
    WaitOnce,
}

async fn send(app: &Router, path: &str, frames: Vec<Bytes>, rhythm: Rhythm) -> (u16, String) {
    let stream = futures_util::stream::iter(frames.into_iter().enumerate()).then(
        move |(at, frame)| async move {
            if match rhythm {
                Rhythm::Ready => false,
                Rhythm::WaitEach => true,
                Rhythm::WaitOnce => at == 0,
            } {
                tokio::task::yield_now().await;
            }
            Ok::<_, Infallible>(frame)
        },
    );
    let request = Request::post(path)
        .header("content-type", "multipart/form-data; boundary=B")
        .body(Body::from_stream(stream))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("infallible");
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    // The text of an error may name the step the parser was at; its status and
    // the shape of its body may not change.
    let body = if status == StatusCode::OK {
        String::from_utf8(body.to_vec()).expect("utf-8")
    } else {
        let body: serde_json::Value = serde_json::from_slice(&body).expect("the JSON envelope");
        assert!(body["errors"][0]["message"].is_string(), "{body}");
        String::new()
    };
    (status.as_u16(), body)
}

/// Assert that `body` is answered with `expected` in every cut and rhythm.
async fn assert_answer(path: &str, body: &[u8], expected: (u16, &str)) {
    let app = app();
    let body = Bytes::copy_from_slice(body);
    let expected = (expected.0, expected.1.to_owned());
    for rhythm in [Rhythm::Ready, Rhythm::WaitEach, Rhythm::WaitOnce] {
        let whole = send(&app, path, vec![body.clone()], rhythm).await;
        assert_eq!(whole, expected, "one frame, {rhythm:?}");
        for cut in 1..body.len() {
            let frames = vec![body.slice(..cut), body.slice(cut..)];
            let answer = send(&app, path, frames, rhythm).await;
            assert_eq!(answer, expected, "cut at {cut}, {rhythm:?}");
        }
        let bytes = (0..body.len()).map(|at| body.slice(at..=at)).collect();
        let answer = send(&app, path, bytes, rhythm).await;
        assert_eq!(answer, expected, "single bytes, {rhythm:?}");
    }
}

const NONE: &str = "text=None n=None tag=[]";

#[rstest]
#[case::plain(
    b"--B\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nhi\r\n--B\r\nContent-Disposition: form-data; name=\"n\"\r\n\r\n7\r\n--B--\r\n",
    200, "text=Some(\"hi\") n=Some(7) tag=[]"
)]
#[case::no_line_break_after_the_end(
    b"--B\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nhi\r\n--B--",
    200,
    "text=Some(\"hi\") n=None tag=[]"
)]
#[case::preamble_padding_and_epilogue(
    b"ignore me\r\n--B \t\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nhi\r\n--B--\r\nand me\r\n--B\r\n",
    200, "text=Some(\"hi\") n=None tag=[]"
)]
#[case::zero_length_parts(
    b"--B\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\n\r\n--B\r\nContent-Disposition: form-data; name=\"tag\"\r\n\r\n\r\n--B--\r\n",
    200, "text=Some(\"\") n=None tag=[\"\"]"
)]
#[case::line_breaks_and_dashes_in_a_value(
    b"--B\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\n\r\n\r\n--\r\n-B\r\r\n\r\n--B--\r\n",
    200, "text=Some(\"\\r\\n\\r\\n--\\r\\n-B\\r\\r\\n\") n=None tag=[]"
)]
#[case::repeated_values_keep_their_order(
    b"--B\r\nContent-Disposition: form-data; name=\"tag\"\r\n\r\na\r\n--B\r\nContent-Disposition: form-data; name=\"tag\"\r\n\r\nb\r\n--B--\r\n",
    200, "text=None n=None tag=[\"a\", \"b\"]"
)]
#[case::no_parts(b"--B--\r\n", 200, NONE)]
#[case::nameless_and_unknown_parts_are_ignored(
    b"--B\r\nX-A: 1\r\n\r\nzz\r\n--B\r\nContent-Disposition: form-data; name=\"\xff\"\r\n\r\nzz\r\n--B\r\nContent-Disposition: form-data; name=\"else\"\r\n\r\nzz\r\n--B--\r\n",
    200, NONE
)]
#[case::value_is_not_utf8(
    b"--B\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\n\xff\xfe\r\n--B--\r\n",
    422,
    ""
)]
#[case::not_a_number(
    b"--B\r\nContent-Disposition: form-data; name=\"n\"\r\n\r\n7x\r\n--B--\r\n",
    422,
    ""
)]
#[case::empty_body(b"", 400, "")]
#[case::no_boundary(b"just some text\r\n\r\nand more", 400, "")]
#[case::other_boundary(
    b"--A\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nhi\r\n--A--\r\n",
    400,
    ""
)]
#[case::ends_after_the_boundary(b"--B", 400, "")]
#[case::ends_in_the_headers(b"--B\r\nContent-Disposition: form-data; name=\"text\"\r\n", 400, "")]
#[case::ends_in_a_value(
    b"--B\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nhi",
    400,
    ""
)]
#[case::ends_in_the_last_boundary(
    b"--B\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nhi\r\n--B-",
    400,
    ""
)]
#[case::ends_in_an_ignored_part(b"--B\r\nX-A: 1\r\n\r\nzz", 400, "")]
#[case::bare_line_feeds(
    b"--B\nContent-Disposition: form-data; name=\"text\"\n\nhi\n--B--\n",
    400,
    ""
)]
#[case::header_without_a_colon(b"--B\r\nnonsense\r\n\r\nhi\r\n--B--\r\n", 400, "")]
#[tokio::test]
async fn an_answer_does_not_depend_on_how_the_body_arrives(
    #[case] body: &[u8],
    #[case] status: u16,
    #[case] answer: &str,
) {
    assert_answer("/form", body, (status, answer)).await;
}

fn parts(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut body = String::new();
    for (name, value) in parts {
        write!(
            body,
            "--B\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
        .expect("written to memory");
    }
    body += "--B--\r\n";
    body.into_bytes()
}

/// Limits hold to the byte and to the part: at the limit a value is taken
/// whole, one byte (or part) more is a `413`, wherever the body is cut.
#[rstest]
#[case::text_below("/limited", &[("text", "1234567")], 200, "text=Some(\"1234567\") n=None file=None")]
#[case::text_at("/limited", &[("text", "12345678")], 200, "text=Some(\"12345678\") n=None file=None")]
#[case::text_above("/limited", &[("text", "123456789")], 413, "")]
#[case::file_empty("/limited", &[("file", "")], 200, "text=None n=None file=Some(\"\")")]
#[case::file_at("/limited", &[("file", "12345678")], 200, "text=None n=None file=Some(\"12345678\")")]
#[case::file_above("/limited", &[("file", "123456789")], 413, "")]
#[case::total_below("/capped", &[("text", "1234567"), ("file", "12345678")], 200, "text=Some(\"1234567\") n=None file=Some(\"12345678\")")]
#[case::total_at("/capped", &[("text", "12345678"), ("file", "12345678")], 200, "text=Some(\"12345678\") n=None file=Some(\"12345678\")")]
#[case::total_above("/capped", &[("text", "12345678"), ("n", "1"), ("file", "12345678")], 413, "")]
#[case::ignored_bytes_count("/capped", &[("else", "12345678901234567")], 413, "")]
#[case::parts_at("/capped", &[("else", ""), ("else", ""), ("n", "1")], 200, "text=None n=Some(1) file=None")]
#[case::parts_above("/capped", &[("else", ""), ("else", ""), ("else", ""), ("n", "1")], 413, "")]
#[tokio::test]
async fn limits_hold_to_the_byte(
    #[case] path: &str,
    #[case] of: &[(&str, &str)],
    #[case] status: u16,
    #[case] answer: &str,
) {
    assert_answer(path, &parts(of), (status, answer)).await;
}

/// A custom parser that took a chunk itself gets what is left of the field from
/// `bytes()`: nothing, when that was the only one.
#[rstest]
#[case::empty("")]
#[case::cut_anywhere("a value to cut")]
#[tokio::test]
async fn a_parser_reads_on_after_a_chunk_of_its_own(#[case] value: &str) {
    assert_answer("/custom", &parts(&[("peeked", value)]), (200, value)).await;
}

/// The built-in 256-byte cap of a number, met with leading zeros.
#[rstest]
#[case::at(256, 200)]
#[case::above(257, 413)]
#[tokio::test]
async fn an_unannotated_number_is_capped(#[case] len: usize, #[case] status: u16) {
    let value = format!("{}7", "0".repeat(len - 1));
    let answer = if status == 200 {
        "text=None n=Some(7) tag=[]"
    } else {
        ""
    };
    assert_answer("/form", &parts(&[("n", &value)]), (status, answer)).await;
}
