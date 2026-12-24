//! The three dispatch entry points of the C ABI give one answer: for the same
//! request, valid or damaged, the same wire bytes, or the size of them when
//! they do not fit (seeded random requests).
#![cfg(feature = "ffi")]
#![allow(unsafe_code)]

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::sync::mpsc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::any;
use serde_json::{Map, Value, json};
use vespera_inprocess::MIN_DIRECT_OUT_BYTES;
use vespera_inprocess::ffi::{
    VESPERA_OK, VESPERA_OVERFLOW, vespera_dispatch, vespera_dispatch_async, vespera_dispatch_into,
    vespera_free,
};

/// The request again, with the status it asks for.
async fn echo(mut headers: HeaderMap, body: Bytes) -> (StatusCode, HeaderMap, Bytes) {
    let status = headers.remove("x-status");
    let status = status.and_then(|status| StatusCode::from_bytes(status.as_bytes()).ok());
    headers.remove("content-length");
    (status.unwrap_or(StatusCode::OK), headers, body)
}

/// A `422` whose errors are hoisted into the header while the body is small
/// enough, sized by the request.
async fn invalid(body: Bytes) -> (StatusCode, String) {
    let message = "m".repeat(body.len());
    let errors = json!({"errors": [{"path": "a", "message": message}, 7]});
    (StatusCode::UNPROCESSABLE_ENTITY, errors.to_string())
}

async fn boom() {
    std::panic::panic_any("a payload");
}

fn app() -> Router {
    Router::new()
        .route("/echo", any(echo))
        .route("/invalid", any(invalid))
        .route("/boom", any(boom))
}

vespera_inprocess::ffi_app!(app);

const ROUNDS: usize = 300;

/// xorshift64*.
struct Rng(u64);

impl Rng {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let next = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32;
        usize::try_from(next).unwrap() % end
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

const METHODS: [&str; 7] = ["GET", "POST", "PUT", "HEAD", "OPTIONS", "BREW", "B REW"];
const PATHS: [&str; 9] = [
    "/echo",
    "/echo?a=1",
    "/invalid",
    "/invalid",
    "/boom",
    "/missing",
    "no slash",
    "/echo#part",
    "",
];
const HEADERS: [(&str, &str); 9] = [
    ("content-type", "text/plain"),
    ("content-type", "text/event-streams"),
    ("x-status", "204"),
    ("x-status", "304"),
    ("x-status", "422"),
    ("x-status", "503"),
    ("x-latin", "caf\u{e9} \"quoted\" \\"),
    ("x-empty", ""),
    ("x bad", "name"),
];
/// Around the buffer sizes, the smallest `out` and the hoist bound (64 KiB).
const BODIES: [usize; 11] = [
    0, 1, 200, 900, 990, 4096, 65_400, 65_480, 65_536, 65_600, 300_000,
];

fn request(rng: &mut Rng) -> Vec<u8> {
    let mut headers = Map::new();
    for _ in 0..rng.below(4) {
        let (name, value) = rng.pick(&HEADERS);
        headers.insert(name.to_owned(), json!(value));
    }
    let mut header = json!({
        "v": 1,
        "method": rng.pick(&METHODS),
        "path": rng.pick(&PATHS),
        "headers": headers,
    });
    if rng.below(8) == 0 {
        header["app"] = json!(rng.pick(&["_default", "other", "bad name"]));
    }
    let header = header.to_string();
    let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    wire.extend_from_slice(header.as_bytes());
    let body = rng.pick(&BODIES) + rng.below(40);
    wire.resize(wire.len() + body, b'b');
    match rng.below(12) {
        0 => wire.truncate(rng.below(4 + header.len())),
        1 => {
            let at = rng.below(4 + header.len());
            wire[at] = u8::try_from(rng.below(256)).unwrap();
        }
        _ => {}
    }
    wire
}

fn dispatch(request: &[u8]) -> Vec<u8> {
    let (mut out, mut len) = (std::ptr::null_mut(), 0);
    // SAFETY: a live request; the response is copied and freed once.
    unsafe {
        let code = vespera_dispatch(request.as_ptr(), request.len(), &raw mut out, &raw mut len);
        assert_eq!(code, VESPERA_OK);
        let wire = std::slice::from_raw_parts(out, len).to_vec();
        vespera_free(out, len);
        wire
    }
}

fn dispatch_async(request: &[u8]) -> Vec<u8> {
    unsafe extern "C" fn deliver(sender: *mut c_void, response: *mut u8, len: usize) {
        // SAFETY: the sender `dispatch_async` leaked for this one call; the
        // response is copied and freed once.
        unsafe {
            let sender = Box::from_raw(sender.cast::<mpsc::Sender<Vec<u8>>>());
            let _ = sender.send(std::slice::from_raw_parts(response, len).to_vec());
            vespera_free(response, len);
        }
    }
    let (sender, response) = mpsc::channel::<Vec<u8>>();
    let sender = Box::into_raw(Box::new(sender)).cast();
    // SAFETY: a live request; the callback takes the sender back.
    let code =
        unsafe { vespera_dispatch_async(request.as_ptr(), request.len(), Some(deliver), sender) };
    assert_eq!(code, VESPERA_OK);
    response
        .recv_timeout(Duration::from_secs(60))
        .expect("the callback runs")
}

fn status_of(wire: &[u8]) -> u64 {
    let header = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header: Value = serde_json::from_slice(&wire[4..4 + header]).unwrap();
    header["status"].as_u64().unwrap()
}

fn dispatch_into(request: &[u8], out: &mut [u8]) -> (i32, usize) {
    let mut written = 0;
    // SAFETY: disjoint, live buffers of the stated sizes.
    let code = unsafe {
        vespera_dispatch_into(
            request.as_ptr(),
            request.len(),
            out.as_mut_ptr(),
            out.len(),
            &raw mut written,
        )
    };
    (code, written)
}

#[test]
fn the_dispatch_entry_points_give_one_answer() {
    std::panic::set_hook(Box::new(|info| {
        if info.payload().downcast_ref() != Some(&"a payload") {
            eprintln!("{info}");
        }
    }));
    assert_eq!(vespera_init(), VESPERA_OK);
    let mut rng = Rng(0x5EED);
    let mut statuses = BTreeSet::new();
    for round in 0..ROUNDS {
        let request = request(&mut rng);
        let shown = || {
            format!(
                "round {round}: {}",
                request[..request.len().min(400)].escape_ascii()
            )
        };
        let expected = dispatch(&request);
        statuses.insert(status_of(&expected));
        assert!(dispatch_async(&request) == expected, "async, {}", shown());
        for capacity in [
            expected.len() - 1,
            expected.len(),
            expected.len() + 1,
            MIN_DIRECT_OUT_BYTES,
            1 << 20,
        ] {
            let mut out = vec![0xAA; capacity.max(MIN_DIRECT_OUT_BYTES)];
            let answer = dispatch_into(&request, &mut out);
            if out.len() < expected.len() {
                assert_eq!(answer, (VESPERA_OVERFLOW, expected.len()), "{}", shown());
            } else {
                assert_eq!(answer, (VESPERA_OK, expected.len()), "{}", shown());
                assert!(out[..expected.len()] == expected, "into, {}", shown());
            }
        }
    }
    // The requests reach every kind of answer.
    let all = [200, 204, 304, 400, 404, 422, 500, 503];
    assert!(statuses.is_superset(&all.into()), "{statuses:?}");
}
