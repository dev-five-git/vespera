//! A non-merging `vespera!` serves its `spec_url` document gzip-compressed at
//! compile time to a client that accepts gzip — byte-exact after inflating —
//! and identity to everyone else, including the in-process (JNI / FFI)
//! dispatch, which sends no `Accept-Encoding`.

use rust_jni_demo::{admin_app, create_app};
use testkit::TestServer;
use vespera::axum::http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, ETAG, VARY};
use vespera::inprocess::{RequestEnvelope, dispatch_typed};

fn inflate(member: &[u8]) -> Vec<u8> {
    assert_eq!(member[..3], [0x1f, 0x8b, 8], "a gzip member");
    miniz_oxide::inflate::decompress_to_vec(&member[10..member.len() - 8]).unwrap()
}

#[tokio::test]
async fn spec_is_served_precompressed_to_gzip_clients_only() {
    for app in [create_app, admin_app] {
        let server = TestServer::new(app());
        let plain = server.get("/openapi.json").await;
        plain.assert_status_ok();
        assert!(plain.headers().get(CONTENT_ENCODING).is_none());
        assert_eq!(plain.headers()[VARY], "accept-encoding");

        let gzipped = server
            .get("/openapi.json")
            .add_header(ACCEPT_ENCODING, "gzip, deflate, br")
            .await;
        gzipped.assert_status_ok();
        assert_eq!(gzipped.headers()[CONTENT_ENCODING], "gzip");
        assert_ne!(gzipped.headers()[ETAG], plain.headers()[ETAG]);
        assert!(gzipped.bytes().len() < plain.bytes().len());
        assert_eq!(inflate(gzipped.bytes()), plain.bytes().to_vec());

        // The in-process text-envelope dispatch (no `Accept-Encoding`).
        let envelope = RequestEnvelope {
            method: "GET".to_owned(),
            path: "/openapi.json".to_owned(),
            ..RequestEnvelope::default()
        };
        let response = dispatch_typed(app(), &envelope).await;
        assert_eq!(response.status, 200);
        assert_eq!(response.body.as_bytes(), plain.bytes().as_ref());
    }
}
