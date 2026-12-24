//! Unit tests of `dispatch.rs` (a sidecar: the module is near the line cap).

use super::*;

/// [`dispatch`] writes what `serde_json` makes of the typed envelope, whether
/// the handler answered or this crate did.
#[tokio::test]
async fn the_text_dispatch_is_the_typed_one_as_json() {
    async fn cookies() -> impl axum::response::IntoResponse {
        let cookies = ["a=1", "b=\"2\""].map(|cookie| (http::header::SET_COOKIE, cookie));
        (axum::response::AppendHeaders(cookies), r#"{"ok":"é"}"#)
    }
    async fn broken() -> Body {
        Body::from_stream(futures_util::stream::iter([Err::<Bytes, _>(
            std::io::Error::other("boom"),
        )]))
    }
    let router = Router::new()
        .route("/cookies", axum::routing::get(cookies))
        .route("/broken", axum::routing::get(broken));
    for (method, path, status) in [
        ("GET", "/cookies", 200),
        ("GET", "/missing", 404),
        ("GET", "/broken", 500),
        ("\"\"", "/cookies", 405),
    ] {
        let envelope = RequestEnvelope {
            method: method.to_owned(),
            path: path.to_owned(),
            ..RequestEnvelope::default()
        };
        let typed = dispatch_typed(router.clone(), &envelope).await;
        assert_eq!(typed.status, status, "{method} {path}");
        let text = dispatch(router.clone(), &envelope).await;
        assert_eq!(text, serde_json::to_string(&typed).unwrap());
    }
}

fn request_wire(header: &[u8]) -> Vec<u8> {
    let mut wire = u32::try_from(header.len())
        .expect("test header fits u32")
        .to_be_bytes()
        .to_vec();
    wire.extend_from_slice(header);
    wire
}

fn response_status(wire: &[u8]) -> u64 {
    let header_len = u32::from_be_bytes(wire[..4].try_into().expect("wire prefix")) as usize;
    let header: serde_json::Value =
        serde_json::from_slice(&wire[4..4 + header_len]).expect("response header JSON");
    header["status"].as_u64().expect("numeric response status")
}

#[tokio::test]
async fn borrowed_direct_write_surfaces_parse_and_dispatch_errors() {
    crate::register_app_named("dispatch_unit_edges", crate::Router::new);
    let mut out = vec![0u8; 1024];

    let malformed = request_wire(br#"{"v":1,"method":}"#);
    let DirectWriteResult::Complete(n) = dispatch_into_async_borrowed(&malformed, &mut out).await
    else {
        panic!("malformed-input error wire must fit");
    };
    assert_eq!(response_status(&out[..n]), 400);

    let invalid_method =
        request_wire(br#"{"v":1,"method":"BAD METHOD","path":"/","app":"dispatch_unit_edges"}"#);
    let DirectWriteResult::Complete(n) =
        dispatch_into_async_borrowed(&invalid_method, &mut out).await
    else {
        panic!("invalid-method error wire must fit");
    };
    assert_eq!(response_status(&out[..n]), 405);
}

#[test]
fn assembled_wire_copy_reports_exact_overflow() {
    let mut out = [0u8; 2];
    assert_eq!(
        write_wire_into(&mut out, b"three"),
        DirectWriteResult::Overflow(5)
    );
}
