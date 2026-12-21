//! Flagged error wires: [`super::panic_error_wire`] (`"panicked":"true"`)
//! and [`super::handler_ran_error_wire`] (`"handler_ran":"true"`).

/// The header JSON (as a string) and the body of a wire response.
fn split(wire: &[u8]) -> (String, Vec<u8>) {
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header = std::str::from_utf8(&wire[4..4 + len]).unwrap().to_owned();
    (header, wire[4 + len..].to_vec())
}

#[test]
fn panic_error_wire_flags_metadata_and_keeps_the_error_wire_shape() {
    let (header, body) = split(&crate::wire::panic_error_wire("panic in Rust engine"));
    assert_eq!(
        header,
        format!(
            r#"{{"v":1,"status":500,"headers":{{"content-type":"text/plain; charset=utf-8"}},"metadata":{{"version":"{}","panicked":"true"}}}}"#,
            env!("CARGO_PKG_VERSION")
        )
    );
    assert_eq!(body, b"panic in Rust engine");
    // Same header + body as a plain error_wire apart from the metadata flag.
    let (plain_header, _) = split(&crate::wire::error_wire(500, "panic in Rust engine"));
    assert_eq!(header.replace(r#","panicked":"true""#, ""), plain_header);
}

#[rstest::rstest]
#[case(500, 500)]
#[case(503, 503)]
#[case(42, 500)]
#[case(u16::MAX, 500)]
fn handler_ran_error_wire_flags_metadata_and_keeps_the_error_wire_shape(
    #[case] status: u16,
    #[case] expected: u16,
) {
    let msg = "the request was executed but its response could not be kept";
    let (header, body) = split(&crate::wire::handler_ran_error_wire(status, msg));
    assert_eq!(
        header,
        format!(
            r#"{{"v":1,"status":{expected},"headers":{{"content-type":"text/plain; charset=utf-8"}},"metadata":{{"version":"{}","handler_ran":"true"}}}}"#,
            env!("CARGO_PKG_VERSION")
        )
    );
    assert_eq!(body, msg.as_bytes());
    let (plain_header, _) = split(&crate::wire::error_wire(status, msg));
    assert_eq!(header.replace(r#","handler_ran":"true""#, ""), plain_header);
    // The flag stays inside the string -> string metadata map.
    let parsed: serde_json::Value = serde_json::from_str(&header).expect("valid JSON");
    assert_eq!(parsed["metadata"]["handler_ran"], "true");
}
