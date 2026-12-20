//! A `HeaderValue` / `Uri` a handler keeps from a request with a large body
//! does not pin the request's input allocation (header + body, up to the
//! request cap): past `SHARE_HEADER_MAX_BODY` the owned wire paths copy the
//! header region before slicing the zero-copy URI and header values out of
//! it.  A small body keeps the in-place sharing (no extra allocation).

use std::sync::Mutex;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, Uri};
use axum::routing::post;
use rstest::rstest;
use vespera_inprocess::{Router, dispatch_from_bytes_async, register_app_named};

const APP: &str = "large_body_header_detach";

/// What each handler run kept from its request, by body length (the rstest
/// cases run in parallel).
static KEPT: Mutex<Vec<(usize, HeaderValue, Uri)>> = Mutex::new(Vec::new());

async fn keep(headers: HeaderMap, uri: Uri, body: Bytes) -> String {
    let probe = headers.get("x-probe").expect("probe header").clone();
    KEPT.lock().unwrap().push((body.len(), probe, uri));
    body.len().to_string()
}

fn wire(body_len: usize) -> Vec<u8> {
    let header = format!(
        r#"{{"v":1,"method":"POST","path":"/keep","app":"{APP}","headers":{{"x-probe":"kept-value","content-type":"application/octet-stream"}}}}"#
    );
    let mut out = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(header.as_bytes());
    out.resize(out.len() + body_len, 0xA5);
    out
}

#[rstest]
#[case::large_body_is_not_pinned(1024 * 1024, false)]
#[case::small_body_shares_in_place(16, true)]
#[tokio::test]
async fn kept_header_value_shares_the_input_only_for_a_small_body(
    #[case] body_len: usize,
    #[case] shared: bool,
) {
    register_app_named(APP, || Router::new().route("/keep", post(keep)));
    let input = wire(body_len);
    // `Bytes::from(Vec)` keeps the allocation, so this is the range every
    // zero-copy view of the request points into.
    let range = input.as_ptr() as usize..input.as_ptr() as usize + input.len();
    let response = dispatch_from_bytes_async(input).await;
    let len = u32::from_be_bytes(response[..4].try_into().unwrap()) as usize;
    assert_eq!(&response[4 + len..], body_len.to_string().as_bytes());

    let (value, uri) = {
        let mut kept = KEPT.lock().unwrap();
        let at = kept
            .iter()
            .position(|k| k.0 == body_len)
            .expect("handler ran");
        let (_, value, uri) = kept.swap_remove(at);
        (value, uri)
    };
    assert_eq!(value, "kept-value");
    assert_eq!(uri.path(), "/keep");
    // While `value` / `uri` are alive their bytes are alive too, so a pointer
    // inside the input range means they still share (and pin) the input.
    assert_eq!(
        range.contains(&(value.as_bytes().as_ptr() as usize)),
        shared
    );
    assert_eq!(range.contains(&(uri.path().as_ptr() as usize)), shared);
}
