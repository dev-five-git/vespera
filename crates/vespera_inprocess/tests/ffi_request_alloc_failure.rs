//! A request that `vespera_dispatch` / `vespera_dispatch_async` cannot copy,
//! because the memory for it is not there, answers `413` instead of aborting
//! the host process.
//!
//! Own test binary: its global allocator refuses one size.
#![cfg(feature = "ffi")]
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::c_void;
use std::sync::mpsc;
use std::time::Duration;

use vespera_inprocess::ffi::{VESPERA_OK, vespera_dispatch, vespera_dispatch_async, vespera_free};

/// Length of the request below, a size nothing else asks for.
const REFUSED: usize = 1_234_567;

struct RefusesOneSize;

// SAFETY: hands every other request to `System`; NULL is how `alloc` reports
// a failure.
unsafe impl GlobalAlloc for RefusesOneSize {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() == REFUSED {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract; `ptr` came from `System`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: RefusesOneSize = RefusesOneSize;

fn app() -> axum::Router {
    axum::Router::new().route("/", axum::routing::post(|| async { "ran" }))
}

vespera_inprocess::ffi_app!(app);

/// Hands the response to the test; the sender lives as long as the process.
unsafe extern "C" fn on_response(user_data: *mut c_void, response: *mut u8, len: usize) {
    // SAFETY: `user_data` is the leaked sender of the test; the response is
    // this callback's, copied and freed once.
    unsafe {
        let sender = &*user_data.cast::<mpsc::Sender<Vec<u8>>>();
        let _ = sender.send(std::slice::from_raw_parts(response, len).to_vec());
        vespera_free(response, len);
    }
}

/// Status and body of a wire response.
fn parse(wire: &[u8]) -> (u64, String) {
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header: serde_json::Value = serde_json::from_slice(&wire[4..4 + len]).unwrap();
    let body = String::from_utf8(wire[4 + len..].to_vec()).unwrap();
    (header["status"].as_u64().unwrap(), body)
}

#[test]
fn a_request_that_cannot_be_copied_answers_413() {
    assert_eq!(vespera_init(), VESPERA_OK);
    let header = br#"{"v":1,"method":"POST","path":"/"}"#;
    // One byte longer than what is sent, so that this copy can be had.
    let mut request = Vec::with_capacity(REFUSED + 1);
    request.extend_from_slice(&u32::try_from(header.len()).unwrap().to_be_bytes());
    request.extend_from_slice(header);
    request.resize(REFUSED, b'x');
    let expected = (
        413,
        format!("request body of {REFUSED} bytes could not be allocated"),
    );

    let (sender, responses) = mpsc::channel::<Vec<u8>>();
    let user_data = Box::into_raw(Box::new(sender)).cast::<c_void>();
    // SAFETY: a live request; the leaked sender outlives the callback.
    let code =
        unsafe { vespera_dispatch_async(request.as_ptr(), REFUSED, Some(on_response), user_data) };
    assert_eq!(code, VESPERA_OK);
    let response = responses.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(parse(&response), expected);

    let (mut out, mut out_len) = (std::ptr::null_mut(), 0);
    // SAFETY: a live request; the response is copied and freed once.
    let mut dispatch = |len| unsafe {
        let code = vespera_dispatch(request.as_ptr(), len, &raw mut out, &raw mut out_len);
        assert_eq!(code, VESPERA_OK);
        let response = std::slice::from_raw_parts(out, out_len).to_vec();
        vespera_free(out, out_len);
        parse(&response)
    };
    assert_eq!(dispatch(REFUSED), expected);
    // The next request finds its memory.
    assert_eq!(dispatch(REFUSED - 1), (200, "ran".to_owned()));
}
