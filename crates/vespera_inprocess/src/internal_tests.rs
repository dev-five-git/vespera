use super::*;

#[test]
fn non_ascii_header_value_maps_latin1_chars_back_to_bytes() {
    let owner = Bytes::from_static("r\u{c3}\u{a9}sum\u{c3}\u{a9}".as_bytes());
    let value = header_value_from_owner("r\u{c3}\u{a9}sum\u{c3}\u{a9}", Some(&owner)).unwrap();
    assert_eq!(value.as_bytes(), "r\u{e9}sum\u{e9}".as_bytes());

    let wide = header_value_from_owner("\u{d55c}\u{ae00}", None).unwrap();
    assert_eq!(wide.as_bytes(), "\u{d55c}\u{ae00}".as_bytes());
}

#[test]
fn non_ascii_response_header_survives_envelope_conversion() {
    let value = http::HeaderValue::from_bytes(b"caf\xe9").unwrap();
    assert_eq!(header_value_to_owned(&value), "caf\u{e9}");
}

#[test]
fn header_value_falls_back_to_copy_when_value_is_outside_owner() {
    let owner = Bytes::from_static(b"wire-owned-value");

    let value = header_value_from_owner("external-value", Some(&owner)).unwrap();

    assert_eq!(value.as_bytes(), b"external-value");
}

/// A wire `path` that cannot be parsed into an [`http::Uri`] (a raw
/// space is illegal) must surface as an `Err((4xx, _))` the caller
/// turns into a wire response — never a panic.  Guards the
/// "all failure modes return a valid wire response" contract for
/// every `request_builder` call site.
#[test]
fn malformed_path_returns_error_not_panic() {
    let result = build_request_from_bytes(
        &mut Request::new(Body::empty()),
        "GET",
        "bad path with spaces",
        "",
        std::iter::empty(),
        false,
    );
    assert!(
        matches!(result, Err((400, _))),
        "build_request_from_bytes must reject a malformed path with 400"
    );
}

#[test]
fn malformed_path_split_returns_error_not_panic() {
    let result = build_split_request(
        &mut Request::new(Body::empty()),
        "GET",
        "bad path with spaces",
        "",
        None,
        std::iter::empty(),
        None,
        false,
        ConnectionInfo::default(),
    );
    assert!(
        matches!(result, Err((400, _))),
        "build_split_request must reject a malformed path with 400"
    );
}

#[rstest::rstest]
#[case::ipv4(
    Some("10.1.2.3:8443"),
    Some("https"),
    Some("10.1.2.3:8443"),
    Some(Scheme::HTTPS)
)]
#[case::ipv6_upper_scheme(Some(" [::1]:80 "), Some("HTTP"), Some("[::1]:80"), Some(Scheme::HTTP))]
#[case::unparseable(Some("fe80::1%eth0"), Some("ftp"), None, None)]
#[case::absent(None, None, None, None)]
fn connection_info_parses_or_ignores_wire_values(
    #[case] remote_addr: Option<&str>,
    #[case] scheme: Option<&str>,
    #[case] expected_addr: Option<&str>,
    #[case] expected_scheme: Option<Scheme>,
) {
    let info = ConnectionInfo::parse(remote_addr, scheme);
    assert_eq!(
        info.remote_addr,
        expected_addr.map(|a| a.parse().expect("valid test addr"))
    );
    assert_eq!(info.scheme, expected_scheme);

    let mut extensions = http::Extensions::new();
    info.clone().apply_to(&mut extensions);
    #[cfg(feature = "connect-info")]
    assert_eq!(
        extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0),
        info.remote_addr
    );
    assert_eq!(extensions.get::<Scheme>(), info.scheme.as_ref());
}

#[rstest::rstest]
#[case::no_content_length(&[("content-type", "text/plain")], None)]
#[case::zero(&[("content-length", "0")], Some(0))]
#[case::zero_padded_mixed_case(&[("Content-Length", " 00\t")], Some(0))]
#[case::non_zero(&[("content-length", "10")], Some(10))]
#[case::blank(&[("content-length", " ")], None)]
#[case::signed(&[("content-length", "+5")], None)]
#[case::list_value(&[("content-length", "5, 5")], None)]
#[case::overflowing(&[("content-length", "99999999999999999999999")], None)]
#[case::duplicate_zeros(&[("content-length", "0"), ("content-length", "0")], Some(0))]
#[case::duplicates_agree(&[("content-length", "7"), ("x", "y"), ("CONTENT-LENGTH", "07")], Some(7))]
#[case::zero_then_non_zero(&[("content-length", "0"), ("content-length", "1")], None)]
#[case::valid_then_malformed(&[("content-length", "3"), ("content-length", "x")], None)]
fn declared_body_len_needs_every_content_length_to_agree(
    #[case] headers: &[(&str, &str)],
    #[case] expected: Option<u64>,
) {
    assert_eq!(
        declared_body_len(headers.iter().map(|&(n, v)| (n, v))),
        expected
    );
}

#[test]
fn bench_request_builders_cover_query_headers_and_json_default() {
    let headers = [("x-a", "abc"), ("content-type", "text/plain")];
    let body = Bytes::from_static(b"{}");

    assert_eq!(
        bench_build_request_new("POST", "/items", "x=1", &headers, body.clone()),
        41
    );
    assert_eq!(
        bench_build_request_old("POST", "/items", "x=1", &headers, body.clone()),
        41
    );
    assert_eq!(bench_build_request_old("POST", "/x", "", &[], body), 34);
}

/// The map is sized for the headers alone and asked for the type once it is
/// filled: the default comes exactly with a body that has none, whether the map
/// is full by then or not.
#[test]
fn a_body_without_a_content_type_is_given_one_at_every_header_count() {
    let names: Vec<String> = (0..26).map(|n| format!("x-{n}")).collect();
    for n in 0..=names.len() {
        for (typed, has_body) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut headers: Vec<_> = names[..n].iter().map(|name| (name.as_str(), "v")).collect();
            if typed {
                headers.insert(n / 2, ("Content-TYPE", "text/plain"));
            }
            let mut request = Request::new(Body::empty());
            let sent = headers.iter().copied();
            build_request_from_bytes(&mut request, "POST", "/", "", sent, has_body).unwrap();
            let types: Vec<_> = request.headers().get_all(CONTENT_TYPE).iter().collect();
            let expected = match (typed, has_body) {
                (true, _) => vec!["text/plain"],
                (false, true) => vec!["application/json"],
                (false, false) => vec![],
            };
            assert_eq!(types, expected, "{n} other headers");
            assert_eq!(request.headers().len(), n + expected.len());
        }
    }
}

/// Round 44 (IP1-L1): the bench twin honours the `default_json_content_type`
/// decision like production. Passed explicitly: the knob is process-wide.
#[test]
fn bench_twin_gates_the_json_default_on_the_knob() {
    let body = Bytes::from_static(b"{}");
    let len = |on: bool| {
        build_request_from_bytes_builder_old_with(
            "POST",
            "/x",
            "",
            std::iter::empty(),
            body.clone(),
            on,
        )
        .map_or(usize::MAX, |req| request_field_len_sum(&req))
    };
    // Knob on: `content-type: application/json` (28 bytes) is counted.
    assert_eq!(len(true), 34);
    // Knob off: the untyped body is sent without a content-type.
    assert_eq!(len(false), 6);
}

#[test]
fn bench_builders_agree_on_non_ascii_header_bytes() {
    // `caf\u{e9}` is 4 wire bytes (Latin-1), 5 UTF-8 bytes: both twins
    // must count the wire bytes, as the production path does.
    let headers = [("x-n", "caf\u{e9}")];
    assert_eq!(
        bench_build_request_new("GET", "/", "", &headers, Bytes::new()),
        11
    );
    assert_eq!(
        bench_build_request_old("GET", "/", "", &headers, Bytes::new()),
        11
    );
}

#[test]
fn old_bench_builder_maps_invalid_method_header_and_uri_to_sentinel() {
    assert_eq!(
        bench_build_request_old("BAD METHOD", "/", "", &[], Bytes::new()),
        usize::MAX
    );
    assert_eq!(
        bench_build_request_old("GET", "/", "", &[("bad header", "value")], Bytes::new(),),
        usize::MAX
    );
    assert_eq!(
        bench_build_request_old("GET", "bad path", "", &[], Bytes::new()),
        usize::MAX
    );
}

/// The wire dispatch futures do not carry the parsed `WireRequestHeader`
/// (inline header slots, principal, borrowed `Cow`s), the header `Bytes`,
/// the borrowed request-line / header iterators, or a router + request pair
/// across the router await: the request is built and routed synchronously
/// first, and only axum's route future is held (in a plain struct, not an
/// `async` block that would keep a second copy).  Neither do they hold the
/// response's headers and body twice: the tails are `async` blocks, which use
/// their captured arguments in place, not `async fn`s, which move them into
/// locals and keep both (rust-lang/rust#62958).  Measured on x86_64
/// Windows, all features (= `tracing`) / default features, in bytes:
/// `dispatch_from_bytes_async` 624 / 440, `dispatch_into_async` 688 / 488,
/// `dispatch_into_async_borrowed` 656 / 472, `dispatch_streaming_async`
/// 712 / 528, `dispatch_streaming_with_header_async` 624 / 440,
/// `dispatch_bidirectional_streaming` 1104 / 896 (with `async fn` tails, and
/// with `obs::instrument` taking the future instead of making it: 1296 / 568,
/// 1760 / 792, 1720 / 776, 1424 / 648, 1072 / 456, 1936 / 928).  The rest of
/// a response that did not fit `out`, `PendingDirectResponse::stream`: 544 /
/// 416 (1280 / 568 with an `async fn` for its body part).
/// Each bound leaves ~10% room for dependency growth, and more with an `http`
/// before 1.6, whose header map is twice as large.  The futures are only
/// constructed, never polled.
#[test]
fn dispatch_futures_do_not_carry_the_parsed_header() {
    use std::ops::ControlFlow;

    // `Send`: a host may spawn any of them.
    fn size(future: &(impl Future + Send)) -> usize {
        size_of_val(future)
    }

    // `(tracing, default)`: a `tracing` future holds its span and its start.
    let older_http = 4 * size_of::<http::HeaderMap>().saturating_sub(48);
    let bound = |tracing: usize, default: usize| {
        let bound = if cfg!(feature = "tracing") {
            tracing
        } else {
            default
        };
        bound + older_http
    };

    let mut out = [0u8; 1024];
    let borrowed = [0u8; 8];
    let wire = crate::error_wire(500, "kept");
    let crate::ResumableDirectWrite::Overflow(pending) = crate::resumable_from_wire(&mut [], wire)
    else {
        panic!("nothing fits an empty buffer");
    };
    let sizes = [
        (
            "dispatch_from_bytes_async",
            size(&crate::dispatch_from_bytes_async(Vec::new())),
            bound(688, 484),
        ),
        (
            "dispatch_into_async",
            size(&crate::dispatch_into_async(Vec::new(), &mut out)),
            bound(760, 540),
        ),
        (
            "dispatch_into_async_borrowed",
            size(&crate::dispatch_into_async_borrowed(
                &borrowed,
                &mut [0u8; 1024],
            )),
            bound(724, 520),
        ),
        (
            "PendingDirectResponse::stream",
            size(&pending.stream(|_: &[u8]| {}, |_: &[u8]| ControlFlow::Continue(()))),
            bound(600, 460),
        ),
        (
            "dispatch_streaming_async",
            size(&crate::dispatch_streaming_async(
                Vec::new(),
                |_: &[u8]| ControlFlow::Continue(()),
            )),
            bound(784, 584),
        ),
        (
            "dispatch_streaming_with_header_async",
            size(&crate::dispatch_streaming_with_header_async(
                Vec::new(),
                |_: &[u8]| {},
                |_: &[u8]| ControlFlow::Continue(()),
            )),
            bound(688, 484),
        ),
        (
            "dispatch_bidirectional_streaming",
            size(&crate::dispatch_bidirectional_streaming(
                Vec::new(),
                || crate::RequestChunk::End,
                |_: &[u8]| ControlFlow::Continue(()),
            )),
            bound(1216, 992),
        ),
    ];
    for (name, size, bound) in sizes {
        eprintln!("{name}: {size} bytes (bound {bound})");
        assert!(size <= bound, "{name}: {size}-byte future exceeds {bound}");
    }
}
