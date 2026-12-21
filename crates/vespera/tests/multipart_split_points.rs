//! `NamedTempFile` uploads are byte-exact wherever the request body is cut
//! into frames.
//!
//! The temp-file writer collects the chunks multer yields into batches
//! (bounded by 256 KiB and by 1024 chunks) and writes one batch at a time on
//! the blocking pool while it collects the next.  What reaches the file must
//! not depend on where the frames end: inside the part headers, inside the
//! delimiter, between the two bytes of a CRLF, at a batch edge, or after every
//! single byte.  The payloads carry bytes that look like a delimiter without
//! being one, so a parser or a batch that drops, repeats or reorders a chunk
//! around them is caught.

#![cfg(feature = "multipart")]

use std::convert::Infallible;
use std::io::Read;

use futures_util::StreamExt;
use tower::ServiceExt;
use vespera::Multipart;
use vespera::axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::DefaultBodyLimit,
    http::{Request, StatusCode},
    routing::post,
};
use vespera::multipart::{FieldData, TypedMultipart};
use vespera::tempfile::NamedTempFile;

const BOUNDARY: &str = "----VesperaSplitBoundary7MA4YWxk";

#[derive(Multipart)]
struct Upload {
    note: String,
    #[form_data(limit = "unlimited")]
    first: FieldData<NamedTempFile>,
    #[form_data(limit = "unlimited")]
    second: FieldData<NamedTempFile>,
}

/// FNV-1a: enough to tell two byte strings apart in an answer line.
fn digest(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn describe(note: &str, first: &[u8], second: &[u8]) -> String {
    format!(
        "{}:{:x}|{}:{:x}|{}:{:x}",
        note.len(),
        digest(note.as_bytes()),
        first.len(),
        digest(first),
        second.len(),
        digest(second)
    )
}

fn read_back(file: &NamedTempFile) -> Vec<u8> {
    let mut bytes = Vec::new();
    file.reopen()
        .expect("reopen")
        .read_to_end(&mut bytes)
        .expect("read back");
    bytes
}

async fn upload(TypedMultipart(upload): TypedMultipart<Upload>) -> String {
    describe(
        &upload.note,
        &read_back(&upload.first.contents),
        &read_back(&upload.second.contents),
    )
}

/// xorshift64: fixed seeds, so a failure names a reproducible case.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % bound as u64).unwrap()
    }
}

/// `len` bytes of noise salted with fragments that look like the delimiter
/// (`CRLF "--" boundary`) but are not: a truncated boundary, one without its
/// CR, one without its CRLF, bare CRLFs and dashes.
fn payload(random: &mut Random, len: usize) -> Vec<u8> {
    let near_miss = format!("\r\n--{}X", &BOUNDARY[..BOUNDARY.len() - 1]);
    let no_cr = format!("z\n--{BOUNDARY}");
    let no_crlf = format!("z--{BOUNDARY}--");
    let fragments: [&[u8]; 7] = [
        near_miss.as_bytes(),
        no_cr.as_bytes(),
        no_crlf.as_bytes(),
        b"\r\n--",
        b"\r\n",
        b"\r",
        b"--",
    ];
    let mut bytes = Vec::with_capacity(len + 64);
    while bytes.len() < len {
        if random.below(6) == 0 {
            bytes.extend_from_slice(fragments[random.below(fragments.len())]);
        } else {
            for _ in 0..=random.below(40) {
                bytes.push(random.next().to_be_bytes()[0]);
            }
        }
    }
    bytes.truncate(len);
    // A payload ending in CR would only be a part of the delimiter's CRLF.
    assert!(
        !bytes
            .windows(BOUNDARY.len() + 4)
            .any(|window| window == format!("\r\n--{BOUNDARY}").as_bytes()),
        "the payload must not hold a real delimiter"
    );
    bytes
}

fn body_of(note: &str, first: &[u8], second: &[u8]) -> Vec<u8> {
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\n{note}\r\n\
         --{BOUNDARY}\r\nContent-Disposition: form-data; name=\"first\"; filename=\"a.bin\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(first);
    body.extend_from_slice(
        format!(
            "\r\n--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"second\"; \
             filename=\"b.bin\"\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(second);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}

/// Send `body` cut at `cuts` (ascending offsets), one frame per poll like a
/// slow socket, and return the handler's answer.
async fn send(body: &Bytes, cuts: Vec<usize>) -> String {
    let mut ends = cuts;
    ends.push(body.len());
    let frames = {
        let body = body.clone();
        let mut start = 0;
        futures_util::stream::iter(ends).then(move |end| {
            let frame = body.slice(start..end);
            start = end;
            async move {
                tokio::task::yield_now().await;
                Ok::<_, Infallible>(frame)
            }
        })
    };
    let app = Router::new()
        .route("/upload", post(upload))
        .layer(DefaultBodyLimit::disable());
    let request = Request::post("/upload")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from_stream(frames))
        .expect("request");
    let response = app.oneshot(request).await.expect("infallible");
    let status = response.status();
    let answer = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let answer = String::from_utf8(answer.to_vec()).expect("utf-8");
    assert_eq!(status, StatusCode::OK, "{answer}");
    answer
}

/// A small upload cut in two at EVERY offset of the body: part headers, both
/// payloads (delimiter look-alikes included), every delimiter and the closing
/// one.
#[tokio::test]
async fn every_two_frame_cut_of_a_small_upload_is_byte_exact() {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let note = "a note\r\n--not-a-boundary";
    let first = payload(&mut random, 160);
    let second = payload(&mut random, 90);
    let expected = describe(note, &first, &second);
    let body = Bytes::from(body_of(note, &first, &second));
    // One frame that arrives after a `Pending` poll, the end right behind
    // it: the shape multer 3.1 rejects as incomplete without `EofGuard`.
    assert_eq!(send(&body, Vec::new()).await, expected, "one frame");
    for cut in 1..body.len() {
        assert_eq!(send(&body, vec![cut]).await, expected, "cut at {cut}");
    }
}

/// One-byte frames, with the first file sized around the chunk budget of a
/// batch (1024 chunks) and a multiple of it, and an empty second file.
#[tokio::test]
async fn one_byte_frames_around_the_chunk_budget_are_byte_exact() {
    let mut random = Random(0xd1b5_4a32_d192_ed03);
    for len in [0, 1, 1023, 1024, 1025, 2048, 2049, 3100] {
        let first = payload(&mut random, len);
        let second = payload(&mut random, len % 7);
        let expected = describe("n", &first, &second);
        let body = Bytes::from(body_of("n", &first, &second));
        let cuts = (1..body.len()).collect();
        assert_eq!(send(&body, cuts).await, expected, "first file of {len} B");
    }
}

/// Random frame lengths, from one byte to more than a whole batch, over
/// files sized around the byte budget of a batch (256 KiB).
#[tokio::test]
async fn random_cuts_around_the_byte_budget_are_byte_exact() {
    const BATCH: usize = 256 * 1024;
    const FRAME_LENGTHS: [usize; 8] = [1, 2, 3, 17, 1024, 4096, 65_536, 300_000];
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    for (case, len) in [BATCH - 1, BATCH, BATCH + 1, 2 * BATCH + 5, 700_000]
        .into_iter()
        .enumerate()
    {
        let first = payload(&mut random, len);
        let second_len = random.below(5000);
        let second = payload(&mut random, second_len);
        let expected = describe("random cuts", &first, &second);
        let body = Bytes::from(body_of("random cuts", &first, &second));
        for round in 0..3 {
            let mut cuts = Vec::new();
            let mut at = 0;
            loop {
                // Short frames come in runs, so a run crosses a batch edge
                // in single bytes without the whole upload being dribbled.
                let length = FRAME_LENGTHS[random.below(FRAME_LENGTHS.len())];
                let run = if length < 20 {
                    1 + random.below(400)
                } else {
                    1
                };
                for _ in 0..run {
                    at += length;
                    if at < body.len() {
                        cuts.push(at);
                    }
                }
                if at >= body.len() {
                    break;
                }
            }
            assert_eq!(
                send(&body, cuts).await,
                expected,
                "case {case} ({len} B), round {round}"
            );
        }
    }
}

#[derive(Multipart)]
struct Form {
    note: String,
    tag: String,
}

async fn form(TypedMultipart(form): TypedMultipart<Form>) -> String {
    format!("{}|{}", form.note, form.tag)
}

/// A fully buffered body (every in-process request, any upload the server
/// had read whole) is parsed without a single `Pending`: the request is
/// answered by ONE poll.  The guard against multer's first-boundary race
/// withholds the end of the body for one poll of the BODY, which must never
/// become a `Pending` of the handler: that would cost every such request a
/// trip through the executor, and turn a poll-first dispatch (answered inline
/// when its first poll is ready) into a spawned one.
#[test]
fn a_buffered_form_is_answered_by_one_poll() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    let body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\nhello\r\n\
         --{BOUNDARY}\r\nContent-Disposition: form-data; name=\"tag\"\r\n\r\nworld\r\n\
         --{BOUNDARY}--\r\n"
    );
    let request = Request::post("/form")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .expect("request");
    let app = Router::new().route("/form", post(form));
    let mut answered = std::pin::pin!(async {
        let response = app.oneshot(request).await.expect("infallible");
        let status = response.status();
        let answer = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, String::from_utf8(answer.to_vec()).expect("utf-8"))
    });
    let polled = answered
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()));
    assert_eq!(
        polled,
        Poll::Ready((StatusCode::OK, "hello|world".to_owned())),
        "one poll answers a buffered form"
    );
}
